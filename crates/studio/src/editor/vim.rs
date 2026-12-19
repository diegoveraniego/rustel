mod join;
mod motion;
pub(super) mod remap;
pub(super) mod repeat;
mod text_object;

use motion::motion_for;
use repeat::{InsertEntry, LastChange, NormalEdit, RepeatState, RepeatableAction, VisualEdit};
use text_object::TextObjectKind;

use std::num::NonZeroUsize;
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    ByteOffset, Edit, EditOrigin, Editor, EditorError, FindDirection, HistoryMoment, Revision,
    Selection, SelectionSet, Transaction, document::line_ending_len, normalize_paste_line_endings,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EditorKeybindings {
    #[default]
    Default,
    Vim,
    Emacs,
}

impl EditorKeybindings {
    pub fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Vim => "vim",
            Self::Emacs => "emacs",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Vim => "Vim",
            Self::Emacs => "Emacs",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "default" => Some(Self::Default),
            "vim" => Some(Self::Vim),
            "emacs" => Some(Self::Emacs),
            _ => None,
        }
    }

    pub fn cycle(&mut self) {
        *self = match self {
            Self::Default => Self::Vim,
            Self::Vim => Self::Emacs,
            Self::Emacs => Self::Default,
        };
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Normal,
    Insert,
    Visual {
        anchor: ByteOffset,
        head: ByteOffset,
        linewise: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Operator {
    Delete,
    Change,
    Yank,
    /// `gc` comments each line of the range, or uncomments them.
    Comment,
}

#[derive(Clone, Copy, Debug)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    FirstText,
    LineEnd,
    WordNext,
    WordPrevious,
    WordEnd,
    WordChange,
    FirstLine,
    LastLine,
}

/// What the keys of a Normal or Visual command have given so far.
#[derive(Clone, Debug, Default)]
struct Pending {
    /// The count typed since the last command, or since the operator.
    count: Option<NonZeroUsize>,
    /// An operator that waits for its motion or text object, and the
    /// count typed before it.
    operator: Option<(Operator, Option<NonZeroUsize>)>,
    /// A prefix that reads the next key before every other Vim rule.
    awaiting: Option<Awaiting>,
}

impl Pending {
    /// Nothing waits for a key: no count, no operator and no prefix.
    fn is_empty(&self) -> bool {
        self.count.is_none() && self.operator.is_none() && self.awaiting.is_none()
    }
}

/// A prefix that owns the next key.
#[derive(Clone, Debug)]
enum Awaiting {
    /// `g` waits for the second `g` of `gg`, the `J` of `gJ`, or the `c`
    /// of `gc`.
    G,
    /// A text object's `i` or `a` waits for the character that names it.
    TextObject(TextObjectKind),
    /// `r` waits for its replacement character, and any explicit count.
    Replace { count: Option<usize> },
    /// `:` reads its command line until Enter runs it.
    CommandLine { text: String },
}

/// A `:` command the studio answers, not the editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VimRequest {
    /// `:w` writes the score.
    Write,
    /// `:wq` and `:x` write the score and close its tab.
    WriteClose,
}

/// The Visual a studio chord left, at the revision it left it. Its band
/// stays selected for the chord to act on.
#[derive(Clone, Copy, Debug)]
struct LastVisual {
    revision: Revision,
    anchor: ByteOffset,
    head: ByteOffset,
    linewise: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct VimState {
    keybindings: EditorKeybindings,
    mode: Mode,
    pending: Pending,
    /// The next command that adopts the selection, other than `v` and `V`,
    /// takes this Visual back as it was, while its band is untouched.
    last_visual: Option<LastVisual>,
    message: Option<&'static str>,
    motion_blocked: bool,
    register: String,
    linewise_register: bool,
    /// How many times a yank, delete or put has filled the register, so
    /// the same text yanked again still counts as the newest copy.
    register_writes: u64,
    insert_moment: HistoryMoment,
    /// The indent `o`, `O` or `cc` copied, and the revision that holds it.
    autoindent: Option<(Revision, Range<ByteOffset>)>,
    last_change: Option<LastChange>,
    repeat_state: RepeatState,
    request: Option<VimRequest>,
}

impl Editor {
    pub(crate) fn set_keybindings(&mut self, keybindings: EditorKeybindings) {
        if self.vim.keybindings == keybindings {
            return;
        }
        self.vim_remap.clear_pending();
        self.vim = VimState {
            keybindings,
            register: std::mem::take(&mut self.vim.register),
            linewise_register: self.vim.linewise_register,
            register_writes: self.vim.register_writes,
            ..VimState::default()
        };
        self.close_history_group();
        if keybindings == EditorKeybindings::Vim {
            let _ = self.vim_normalize_caret();
        }
    }

    pub(crate) fn vim_is_insert(&self) -> bool {
        self.vim.keybindings != EditorKeybindings::Vim || self.vim.mode == Mode::Insert
    }

    /// Whether typed text lands at the caret now. Normal editing always
    /// takes it; a modal profile takes it only in its text mode.
    pub(crate) fn accepts_typed_text(&self) -> bool {
        self.vim_is_insert()
    }

    /// Vim is on and in Normal mode. A command can still wait for keys.
    pub(crate) fn vim_is_normal(&self) -> bool {
        self.vim.keybindings == EditorKeybindings::Vim && self.vim.mode == Mode::Normal
    }

    pub(crate) fn uses_modal_keys(&self) -> bool {
        self.vim.keybindings == EditorKeybindings::Vim
    }

    /// The find bar outside a modal profile stays open after Enter.
    pub(crate) fn find_bar_keeps_open(&self) -> bool {
        !self.uses_modal_keys()
    }

    /// Whether this key puts the unnamed register: `p` or `P` in Normal or
    /// Visual, or `.` that repeats a put, after any count.
    pub(crate) fn vim_key_puts(&self, key: &KeyEvent) -> bool {
        let pending = &self.vim.pending;
        if self.vim.keybindings != EditorKeybindings::Vim
            || key.kind != KeyEventKind::Press
            || !key.modifiers.is_empty()
            || pending.operator.is_some()
            || pending.awaiting.is_some()
            || self.find_open()
        {
            return false;
        }
        match key.code {
            KeyCode::Char('p' | 'P') => matches!(self.vim.mode, Mode::Normal | Mode::Visual { .. }),
            KeyCode::Char('.') => self.vim.mode == Mode::Normal && self.vim_last_change_is_put(),
            _ => false,
        }
    }

    /// The unnamed register, when it holds text.
    pub(crate) fn vim_register(&self) -> Option<&str> {
        (!self.vim.register.is_empty()).then_some(self.vim.register.as_str())
    }

    /// Whether the unnamed register holds whole lines.
    pub(crate) fn vim_register_is_linewise(&self) -> bool {
        self.vim.linewise_register
    }

    /// Fill the unnamed register with text yanked in another scene or
    /// copied elsewhere.
    pub(crate) fn set_vim_register(&mut self, text: String, linewise: bool) {
        self.vim.register = text;
        self.vim.linewise_register = linewise;
    }

    /// Whether text copied outside Vim puts as whole lines: it ends in a
    /// line break, as Vim reads a clipboard.
    pub(crate) fn copied_text_is_linewise(text: &str) -> bool {
        text.ends_with(['\n', '\r'])
    }

    /// Visual's two ends after `transaction`, the later one still
    /// exclusive. Both ends are inclusive in Visual: the later one is the
    /// last character the band covers, so it follows the edit as the
    /// band's own end does, and [`Self::vim_set_visual_ends`] steps it back
    /// onto its character once the edit is in. `None` when no Visual
    /// follows the edit: Vim is not in Visual, or the transaction places
    /// its own selection in place of the band.
    pub(super) fn vim_visual_through(
        &self,
        transaction: &Transaction,
    ) -> Option<(ByteOffset, ByteOffset)> {
        let Mode::Visual { anchor, head, .. } = self.vim.mode else {
            return None;
        };
        if transaction.selection_after.is_some() {
            return None;
        }
        let (first, last) = (anchor.min(head), anchor.max(head));
        let end = self.document.next_grapheme_boundary(last).unwrap_or(last);
        let first = super::map_offset(first, &transaction.edits, false);
        let end = super::map_offset(end, &transaction.edits, true);
        Some(if anchor <= head {
            (first, end)
        } else {
            (end, first)
        })
    }

    /// Put Visual on the ends [`Self::vim_visual_through`] gave. Without
    /// ends, Visual ends and drops the command it waited on. It does not
    /// close the history group.
    pub(super) fn vim_set_visual_ends(&mut self, ends: Option<(ByteOffset, ByteOffset)>) {
        let Some((anchor_end, head_end)) = ends else {
            if matches!(self.vim.mode, Mode::Visual { .. }) {
                self.vim.mode = Mode::Normal;
                self.vim.pending = Pending::default();
            }
            return;
        };
        let (first, end) = (anchor_end.min(head_end), anchor_end.max(head_end));
        let last = if end > first {
            self.document
                .previous_grapheme_boundary(end)
                .unwrap_or(first)
                .max(first)
        } else {
            first
        };
        if let Mode::Visual { anchor, head, .. } = &mut self.vim.mode {
            (*anchor, *head) = if anchor_end <= head_end {
                (first, last)
            } else {
                (last, first)
            };
        }
    }

    /// How many times Vim itself has filled the register. Text taken in
    /// from the clipboard does not count.
    /// The `:` command the studio owes an answer, taken once.
    pub(crate) fn take_vim_request(&mut self) -> Option<VimRequest> {
        self.vim.request.take()
    }

    pub(crate) fn vim_register_writes(&self) -> u64 {
        self.vim.register_writes
    }

    /// A yank, delete or put fills the register.
    fn vim_fill_register(&mut self, text: String, linewise: bool) {
        // As in Vim, an empty change or delete keeps the last yank.
        if text.is_empty() {
            return;
        }
        self.vim.register = text;
        self.vim.linewise_register = linewise;
        self.vim.register_writes = self.vim.register_writes.wrapping_add(1);
    }

    /// Show a short Vim message in the footer's editor label.
    pub(crate) fn vim_say(&mut self, message: &'static str) {
        if self.vim.keybindings == EditorKeybindings::Vim {
            self.vim.message = Some(message);
        }
    }

    pub(crate) fn vim_motion_blocked(&self) -> bool {
        self.vim.motion_blocked
    }

    pub(crate) fn vim_needs_escape(&self) -> bool {
        self.vim.keybindings == EditorKeybindings::Vim
            && (self.vim.mode != Mode::Normal || self.vim_has_pending_command())
    }

    pub(crate) fn vim_label(&self) -> Option<String> {
        if self.vim.keybindings != EditorKeybindings::Vim {
            return None;
        }
        if self.find_open() {
            return self.find_label();
        }
        if let Some(Awaiting::CommandLine { text }) = &self.vim.pending.awaiting {
            return Some(match self.vim.message {
                Some(message) => format!(":{text} \u{b7} {message}"),
                None => format!(":{text}"),
            });
        }
        if let Some(message) = self.vim.message {
            return Some(message.to_owned());
        }
        let mut label = match self.vim.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual {
                linewise: false, ..
            } => "VISUAL",
            Mode::Visual { linewise: true, .. } => "V-LINE",
        }
        .to_owned();
        if let Some((operator, count)) = self.vim.pending.operator {
            label.push(' ');
            if let Some(count) = count.filter(|count| count.get() > 1) {
                label.push_str(&count.to_string());
            }
            label.push_str(match operator {
                Operator::Delete => "d",
                Operator::Change => "c",
                Operator::Yank => "y",
                Operator::Comment => "gc",
            });
        }
        if let Some(count) = self.vim.pending.count {
            label.push(' ');
            label.push_str(&count.to_string());
        }
        match &self.vim.pending.awaiting {
            Some(Awaiting::G) => label.push_str(" g"),
            Some(Awaiting::TextObject(TextObjectKind::Inner)) => label.push_str(" i"),
            Some(Awaiting::TextObject(TextObjectKind::Around)) => label.push_str(" a"),
            Some(Awaiting::Replace { count }) => {
                label.push(' ');
                if let Some(count) = count.filter(|count| *count > 1) {
                    label.push_str(&count.to_string());
                }
                label.push('r');
            }
            Some(Awaiting::CommandLine { .. }) | None => {}
        }
        Some(label)
    }

    pub(crate) fn vim_cancel_pending(&mut self) {
        if self.vim.keybindings != EditorKeybindings::Vim {
            return;
        }
        self.vim.pending = Pending::default();
        self.vim.message = None;
        self.close_history_group();
    }

    /// Leave Visual and drop a pending command for a studio chord. The
    /// band stays selected for the chord to act on.
    pub(crate) fn interrupt_key_mode(&mut self) {
        self.find_cancel();
        self.vim_remap.clear_pending();
        self.vim_cancel_pending();
        if let Mode::Visual {
            anchor,
            head,
            linewise,
        } = self.vim.mode
        {
            self.vim.last_visual = Some(LastVisual {
                revision: self.document.revision(),
                anchor,
                head,
                linewise,
            });
            self.vim.mode = Mode::Normal;
        }
    }

    /// Leave every key mode for a prompt that searches the score. Vim
    /// searches from Normal, as its `/` does, so Insert ends the way Esc
    /// ends it, and `n` walks the matches after Enter.
    pub(crate) fn leave_key_mode_for_find(&mut self) -> Result<(), EditorError> {
        self.interrupt_key_mode();
        if self.vim.keybindings == EditorKeybindings::Vim && self.vim.mode == Mode::Insert {
            self.vim_escape()?;
        }
        Ok(())
    }

    /// A paste while `:` waits for its command types into the command
    /// line, as its keys do. `false` when no command line is open.
    pub(crate) fn vim_command_paste(&mut self, text: &str) -> bool {
        let Some(Awaiting::CommandLine { text: line }) = &mut self.vim.pending.awaiting else {
            return false;
        };
        for character in text.chars() {
            type_into_command_line(line, character);
        }
        true
    }

    /// After any input in Normal mode, the caret rests on a character, not
    /// past the end of its line. A caret that already rests on one is left
    /// alone, and so is a view the wheel scrolled away from it.
    pub(crate) fn normalize_after_input(&mut self) -> Result<(), EditorError> {
        if self.vim.keybindings == EditorKeybindings::Vim
            && self.vim.mode == Mode::Normal
            && self.selections.len() == 1
            && self.primary_selection().is_empty()
        {
            self.vim_normalize_caret()?;
        }
        Ok(())
    }

    pub(super) fn mode_history_transaction(
        &self,
        transaction: &mut Transaction,
        moment: HistoryMoment,
    ) -> HistoryMoment {
        if self.vim.keybindings == EditorKeybindings::Vim
            && self.vim.mode == Mode::Insert
            && matches!(
                transaction.origin,
                EditOrigin::Typing
                    | EditOrigin::Backspace
                    | EditOrigin::Delete
                    | EditOrigin::Newline
                    | EditOrigin::Indent
                    | EditOrigin::Paste
            )
        {
            // Insert mode keeps one undo step across pauses, line breaks
            // and pastes. A slider or knob edit between keeps its own.
            transaction.origin = EditOrigin::Insert;
            self.vim.insert_moment
        } else {
            moment
        }
    }

    pub(crate) fn vim_key(
        &mut self,
        key: KeyEvent,
        moment: HistoryMoment,
        atomic_delete_range: Option<Range<ByteOffset>>,
    ) -> Result<bool, EditorError> {
        self.vim.motion_blocked = false;
        if self.vim.keybindings != EditorKeybindings::Vim {
            return Ok(false);
        }
        if key.kind == KeyEventKind::Release {
            return Ok(true);
        }
        // Shift, Ctrl and the other modifier keys arrive as keys of their
        // own when a terminal reports every key. They change no Vim state.
        if matches!(key.code, KeyCode::Modifier(_)) {
            return Ok(true);
        }
        if self.find_open() {
            self.find_key(key);
            return Ok(true);
        }
        if key.modifiers.intersects(
            KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
        ) {
            return Ok(false);
        }
        // Esc always stays in Vim. Ctrl+[ escapes Insert, Visual, or a
        // pending command, and in clean Normal mode falls through to the
        // studio's scene shortcut.
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('[')
                && key.modifiers == KeyModifiers::CONTROL
                && self.vim_needs_escape())
        {
            self.vim_escape()?;
            return Ok(true);
        }
        // A prefix reads the key after it before every rule below. Esc
        // above cancels it.
        if let Some(awaiting) = self.vim.pending.awaiting.take() {
            return self.vim_complete(awaiting, key, moment);
        }
        // Ctrl+C leaves Insert mode, as it does in Vim. Elsewhere it keeps
        // its studio meaning: copy. Enhanced terminals report Shift too.
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && self.vim.mode == Mode::Insert
        {
            self.vim_escape()?;
            return Ok(true);
        }
        if key.code == KeyCode::Char('r') && key.modifiers == KeyModifiers::CONTROL {
            if self.vim.mode == Mode::Insert {
                self.vim.message = Some("Register insertion is not supported");
            } else if self.vim.pending.operator.is_some() {
                // Vim's Ctrl+R cancels a waiting operator and redoes nothing.
                self.vim_cancel_pending();
            } else {
                let count = self.vim_take_count();
                self.vim_escape()?;
                // A shared text's history is the room's: its depth is not known here.
                let steps = if self.history_is_shared() {
                    count.min(super::MAX_SHARED_STEPS)
                } else {
                    count.min(self.redo_depth())
                };
                for _ in 0..steps {
                    self.redo()?;
                }
                self.vim_normalize_caret()?;
            }
            return Ok(true);
        }
        if self.vim.mode == Mode::Insert {
            self.vim.message = None;
            return Ok(false);
        }
        // A mouse drag or a Shift+arrow selection is still a selection.
        // Adopt it as Visual for the commands that act on one, so d, c, y,
        // x and p use it. Other keys keep their Normal meaning: i enters
        // Insert and a motion moves instead of extending.
        let pending = self.vim_has_pending_command();
        let acts_on_selection = key.modifiers.is_empty()
            && (matches!(key.code, KeyCode::Backspace | KeyCode::Delete)
                || matches!(
                    key.code,
                    KeyCode::Char(
                        'd' | 'c' | 'y' | 'x' | 'X' | 'D' | 'C' | 'Y' | 'J' | 'p' | 'P' | 'v' | 'V'
                    )
                ));
        // `v` and `V` take any selection as character-wise Visual, so only a
        // command that acts on the band takes back the Visual a chord left.
        let entered_visual = !pending
            && acts_on_selection
            && ((!matches!(key.code, KeyCode::Char('v' | 'V')) && self.vim_resume_visual()?)
                || self.vim_selection_to_visual()?);
        if entered_visual && matches!(key.code, KeyCode::Char('v' | 'V')) {
            return Ok(true);
        }
        if !entered_visual
            && !pending
            && self.vim.mode == Mode::Normal
            && key.modifiers == KeyModifiers::SHIFT
            && let Some(motion) = selection_motion(key.code)
        {
            // The ordinary editor extends the selection exactly as it does
            // outside Vim. Visual takes it over at once.
            self.move_selection(motion, true)?;
            self.vim_selection_to_visual()?;
            return Ok(true);
        }
        if key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('d' | 'u')) {
            let count = self.vim.pending.count.take();
            if self.vim.pending.operator.is_some() {
                self.vim_cancel_pending();
                return Ok(true);
            }
            self.vim.message = None;
            self.vim_half_page(key.code == KeyCode::Char('d'), count.map(NonZeroUsize::get))?;
            return Ok(true);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(false);
        }
        self.vim.message = None;
        self.vim_normalize_caret()?;
        let character = match key.code {
            KeyCode::Char(character) => character,
            KeyCode::Left => 'h',
            // Vim's Visual backspace deletes the highlighted text, while
            // Normal backspace is the left motion.
            KeyCode::Backspace => {
                if matches!(self.vim.mode, Mode::Visual { .. }) {
                    'x'
                } else {
                    'h'
                }
            }
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            KeyCode::Home => '0',
            KeyCode::End => '$',
            KeyCode::Delete => 'x',
            KeyCode::Enter => {
                if self.vim.pending.operator.is_some() {
                    self.vim_finish_motion(Motion::Down, moment)?;
                    return Ok(true);
                }
                let count = self.vim_take_count();
                self.vim_move(Motion::Down, count)?;
                self.vim_move(Motion::FirstText, 1)?;
                return Ok(true);
            }
            KeyCode::Tab | KeyCode::BackTab => return Ok(true),
            _ => {
                self.interrupt_key_mode();
                return Ok(false);
            }
        };
        if character.is_ascii_digit() && (character != '0' || self.vim.pending.count.is_some()) {
            let count = self
                .vim
                .pending
                .count
                .map_or(0, NonZeroUsize::get)
                .saturating_mul(10)
                .saturating_add((character as u8 - b'0') as usize)
                .min(self.document.maximum_bytes());
            self.vim.pending.count = NonZeroUsize::new(count);
            return Ok(true);
        }
        if character == 'g' {
            self.vim.pending.awaiting = Some(Awaiting::G);
            return Ok(true);
        }
        if matches!(character, 'i' | 'a')
            && (self.vim.pending.operator.is_some() || matches!(self.vim.mode, Mode::Visual { .. }))
        {
            self.vim.pending.awaiting = Some(Awaiting::TextObject(if character == 'i' {
                TextObjectKind::Inner
            } else {
                TextObjectKind::Around
            }));
            return Ok(true);
        }
        if let Some(motion) = motion_for(character) {
            self.vim_finish_motion(motion, moment)?;
            return Ok(true);
        }
        let operator = match character {
            'd' => Some(Operator::Delete),
            'c' => Some(Operator::Change),
            'y' => Some(Operator::Yank),
            _ => None,
        };
        if let Some(operator) = operator {
            if let Mode::Visual { linewise, .. } = self.vim.mode {
                let range = self.primary_selection().ordered();
                let start = range.start;
                let shape = self.vim_visual_shape(range.clone(), linewise)?;
                let changed =
                    self.vim_apply_operator(operator, range, linewise, false, start, moment)?;
                if changed {
                    let edit = match operator {
                        Operator::Delete => VisualEdit::Delete,
                        Operator::Change => VisualEdit::Change,
                        Operator::Yank | Operator::Comment => {
                            unreachable!("neither makes a Visual change")
                        }
                    };
                    self.vim_record_change(RepeatableAction::Visual { edit, shape }, None);
                }
            } else if let Some((pending, before)) = self.vim.pending.operator.take() {
                // `gcc` doubles the last key of its operator, as `dd` does.
                if pending == operator
                    || (pending, operator) == (Operator::Comment, Operator::Change)
                {
                    let operator = pending;
                    let after = self.vim.pending.count.take();
                    let explicit_count = match (before, after) {
                        (Some(before), Some(after)) => Some(before.saturating_mul(after).get()),
                        (before, after) => before.or(after).map(NonZeroUsize::get),
                    };
                    let count = explicit_count.unwrap_or(1);
                    let changed = self.vim_execute_operator_lines(operator, count, moment)?;
                    if changed {
                        self.vim_record_change(
                            RepeatableAction::OperatorLines { operator },
                            explicit_count,
                        );
                    }
                } else {
                    self.vim_cancel_pending();
                }
            } else {
                self.vim.pending.operator = Some((operator, self.vim.pending.count.take()));
            }
            return Ok(true);
        }
        if self.vim.pending.operator.is_some() {
            self.vim_cancel_pending();
            return Ok(true);
        }
        let explicit_count = self.vim.pending.count.take().map(NonZeroUsize::get);
        let count = explicit_count.unwrap_or(1);
        match character {
            '.' if self.vim.mode == Mode::Normal => {
                self.vim_repeat_last_change(explicit_count, moment)?;
            }
            'i' | 'a' | 'I' | 'A' if self.vim.mode == Mode::Normal => {
                let entry = match character {
                    'a' => InsertEntry::After,
                    'I' => InsertEntry::LineStart,
                    'A' => InsertEntry::LineEnd,
                    _ => InsertEntry::Before,
                };
                self.vim_enter_insert(entry, moment)?;
                self.vim_record_change(RepeatableAction::Insert(entry), explicit_count);
            }
            'o' | 'O' if self.vim.mode == Mode::Normal => {
                let above = character == 'O';
                self.vim_open_line(above, moment)?;
                let entry = if above {
                    InsertEntry::OpenAbove
                } else {
                    InsertEntry::OpenBelow
                };
                self.vim_record_change(RepeatableAction::Insert(entry), explicit_count);
            }
            'v' | 'V' => self.vim_toggle_visual(character == 'V')?,
            'x' | 'X' | 'D' | 'C' | 'Y' => {
                let operator = match character {
                    'C' => Operator::Change,
                    'Y' => Operator::Yank,
                    _ => Operator::Delete,
                };
                let head = self.vim_head();
                let line = self.document.line_of(head)?;
                if let Mode::Visual {
                    anchor, linewise, ..
                } = self.vim.mode
                {
                    let (range, linewise) = if character == 'x' {
                        (self.primary_selection().ordered(), linewise)
                    } else {
                        // Visual D, X, Y and C take the highlighted lines
                        // whole, as in Vim.
                        let first = self.document.line_of(anchor.min(head))?;
                        let last = self.document.line_of(anchor.max(head))?;
                        (self.vim_line_range(first, last), true)
                    };
                    let start = range.start;
                    let shape = self.vim_visual_shape(range.clone(), linewise)?;
                    let changed =
                        self.vim_apply_operator(operator, range, linewise, false, start, moment)?;
                    if changed {
                        let edit = match operator {
                            Operator::Delete => VisualEdit::Delete,
                            Operator::Change => VisualEdit::Change,
                            Operator::Yank | Operator::Comment => {
                                unreachable!("neither makes a Visual change")
                            }
                        };
                        self.vim_record_change(RepeatableAction::Visual { edit, shape }, None);
                    }
                } else if character == 'Y' {
                    let range = self.vim_line_range(line, line.saturating_add(count - 1));
                    self.vim_apply_operator(operator, range, true, false, head, moment)?;
                } else {
                    let edit = match character {
                        'X' => NormalEdit::DeleteBackward,
                        'x' => NormalEdit::DeleteForward,
                        'C' => NormalEdit::ChangeToEnd,
                        _ => NormalEdit::DeleteToEnd,
                    };
                    let changed =
                        self.vim_execute_normal_edit(edit, count, atomic_delete_range, moment)?;
                    if changed {
                        self.vim_record_change(RepeatableAction::NormalEdit(edit), explicit_count);
                    }
                }
            }
            'p' | 'P' => {
                let before = character == 'P';
                let visual_shape = match self.vim.mode {
                    Mode::Visual { linewise, .. } => {
                        Some(self.vim_visual_shape(self.primary_selection().ordered(), linewise)?)
                    }
                    _ => None,
                };
                if self.vim_put(before, count, moment)? {
                    if let Some(shape) = visual_shape {
                        self.vim_record_change(
                            RepeatableAction::Visual {
                                edit: VisualEdit::Put { before },
                                shape,
                            },
                            None,
                        );
                    } else {
                        self.vim_record_change(RepeatableAction::Put { before }, explicit_count);
                    }
                }
            }
            'J' => self.vim_join(true, explicit_count, moment)?,
            'r' => {
                self.vim.pending.awaiting = Some(Awaiting::Replace {
                    count: explicit_count,
                });
            }
            'u' => {
                self.vim_escape()?;
                self.vim_undo(count)?;
            }
            '/' | '?' if self.vim.mode == Mode::Normal => {
                self.vim_escape()?;
                let direction = if character == '/' {
                    FindDirection::Forward
                } else {
                    FindDirection::Backward
                };
                self.begin_find(direction, false, count);
            }
            'n' | 'N' if self.vim.mode == Mode::Normal => {
                self.repeat_find(character == 'N', count);
            }
            ':' => {
                self.vim_escape()?;
                self.vim.pending.awaiting = Some(Awaiting::CommandLine {
                    text: String::new(),
                });
            }
            _ => {}
        }
        Ok(true)
    }

    /// Finish or cancel the prefix that owns `key`. A chord that `g` or a
    /// text object does not read cancels it and gives `false`. The studio
    /// then drops the chord, as it drops every key that ends a pending
    /// command.
    fn vim_complete(
        &mut self,
        awaiting: Awaiting,
        key: KeyEvent,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        self.vim.message = None;
        match awaiting {
            Awaiting::Replace { count } => {
                if matches!(self.vim.mode, Mode::Visual { .. }) {
                    self.vim_replace_selection(key, moment)?;
                } else {
                    self.vim_replace(count, key, moment)?;
                }
            }
            Awaiting::CommandLine { text } => return self.vim_command_key(text, key),
            Awaiting::G | Awaiting::TextObject(_)
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.vim_cancel_pending();
                return Ok(false);
            }
            Awaiting::G => {
                self.vim_normalize_caret()?;
                if key.code == KeyCode::Char('g') {
                    self.vim_finish_motion(Motion::FirstLine, moment)?;
                } else if key.code == KeyCode::Char('J') && self.vim.pending.operator.is_none() {
                    let count = self.vim.pending.count.take().map(NonZeroUsize::get);
                    self.vim_join(false, count, moment)?;
                } else if key.code == KeyCode::Char('c')
                    && self.vim.mode == Mode::Normal
                    && self.vim.pending.operator.is_none()
                {
                    let count = self.vim.pending.count.take();
                    self.vim.pending.operator = Some((Operator::Comment, count));
                } else {
                    self.vim_cancel_pending();
                }
            }
            Awaiting::TextObject(kind) => match key.code {
                KeyCode::Char(character) => self.vim_finish_text_object(kind, character, moment)?,
                _ => self.vim_cancel_pending(),
            },
        }
        Ok(true)
    }

    /// A key while `:` reads `text`. Enter runs the command, Ctrl+U clears
    /// the line as Vim's does, Ctrl+D leaves it, Ctrl+R says why it does
    /// nothing, and Backspace on an empty line closes it. Any other chord
    /// closes the line and gives `false`, as in [`Self::vim_complete`].
    fn vim_command_key(&mut self, mut text: String, key: KeyEvent) -> Result<bool, EditorError> {
        let chord = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Char('u') if chord => text.clear(),
            // Vim's Ctrl+D lists completions. The line has none to list.
            KeyCode::Char('d') if chord => {}
            KeyCode::Char('r') if chord => {
                self.vim.message = Some("Register insertion is not supported");
            }
            _ if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.vim_cancel_pending();
                return Ok(false);
            }
            KeyCode::Enter => {
                match text.trim() {
                    "u" | "undo" => self.vim_undo(1)?,
                    "red" | "redo" => {
                        self.redo()?;
                        self.vim_normalize_caret()?;
                    }
                    "$" => self.vim_move(Motion::LastLine, 0)?,
                    "w" | "write" => self.vim.request = Some(VimRequest::Write),
                    "wq" | "x" | "xit" => self.vim.request = Some(VimRequest::WriteClose),
                    "" => {}
                    number => match number.parse::<usize>() {
                        Ok(number) => self.vim_move(Motion::FirstLine, number.max(1))?,
                        Err(_) => self.vim.message = Some("Use :<line>, :w, :wq, :undo or :redo"),
                    },
                }
                return Ok(true);
            }
            KeyCode::Backspace => {
                if text.pop().is_none() {
                    return Ok(true);
                }
            }
            KeyCode::Char(character) => type_into_command_line(&mut text, character),
            _ => {}
        }
        self.vim.pending.awaiting = Some(Awaiting::CommandLine { text });
        Ok(true)
    }

    /// Undo `count` steps. An undo brings back the selection its change
    /// was made from, and Normal keeps a caret at its start, where Vim
    /// puts the cursor.
    fn vim_undo(&mut self, count: usize) -> Result<(), EditorError> {
        // A shared text's history is the room's: its depth is not known here.
        let steps = if self.history_is_shared() {
            count.min(super::MAX_SHARED_STEPS)
        } else {
            count.min(self.undo_depth())
        };
        for _ in 0..steps {
            self.undo()?;
        }
        if steps > 0 {
            self.vim_place_caret(self.primary_selection().ordered().start)?;
        }
        self.vim_normalize_caret()
    }

    fn vim_head(&self) -> ByteOffset {
        match self.vim.mode {
            Mode::Visual { head, .. } => head,
            _ => self.primary_selection().head,
        }
    }

    fn vim_take_count(&mut self) -> usize {
        self.vim.pending.count.take().map_or(1, NonZeroUsize::get)
    }

    fn vim_begin_insert(&mut self, moment: HistoryMoment) {
        self.vim_cancel_pending();
        self.vim.mode = Mode::Insert;
        self.vim.insert_moment = moment;
    }

    fn vim_escape(&mut self) -> Result<(), EditorError> {
        self.vim_drop_unused_indent()?;
        if self.vim.mode == Mode::Insert {
            self.vim_finish_insert_recording();
        }
        // Esc in Normal only cancels what is pending, as Vim's does: the
        // column j and k aim for stays.
        let leaves = self.vim.mode != Mode::Normal;
        let head = self.vim_head();
        let target = if self.vim.mode == Mode::Insert {
            let start = self.document.line_start(self.document.line_of(head)?);
            self.document.previous_grapheme_boundary(head)?.max(start)
        } else {
            head
        };
        self.vim.mode = Mode::Normal;
        self.vim.last_visual = None;
        self.vim_cancel_pending();
        // Esc moves the caret out of Insert or Visual. A caret already in
        // place stays, and so does a view the wheel scrolled away from it.
        let selection = self.primary_selection();
        if self.selections.len() > 1 || selection.anchor != target || selection.head != target {
            self.vim_place_caret(target)?;
        } else if leaves {
            // Out of Insert or Visual, the column j and k aim for is where
            // the caret rests now, as after a move.
            self.selections.set_single(Selection::caret(target));
        }
        self.vim_normalize_caret()
    }

    /// Rest the caret on a character, and bring it into view when that
    /// moved it. A caret that did not move leaves the view where it is.
    fn vim_normalize_caret(&mut self) -> Result<(), EditorError> {
        if matches!(self.vim.mode, Mode::Visual { .. }) {
            return Ok(());
        }
        let head = self.primary_selection().head;
        let range = self
            .document
            .line_content_range(self.document.line_of(head)?);
        let target = if head >= range.end && range.end > range.start {
            self.document.previous_grapheme_boundary(range.end)?
        } else {
            head
        };
        let goal = self.primary_selection().goal_column;
        self.selections.set_single(Selection {
            anchor: target,
            head: target,
            goal_column: goal,
        });
        if target != head {
            self.ensure_primary_visible();
        }
        Ok(())
    }

    fn vim_place_caret(&mut self, head: ByteOffset) -> Result<(), EditorError> {
        self.set_selection(Selection::caret(head))?;
        self.ensure_primary_visible();
        Ok(())
    }

    fn vim_toggle_visual(&mut self, linewise: bool) -> Result<(), EditorError> {
        match self.vim.mode {
            Mode::Visual {
                linewise: current, ..
            } if current == linewise => self.vim_escape(),
            Mode::Visual { anchor, head, .. } => self.vim_select_visual(anchor, head, linewise),
            _ => {
                let head = self.vim_head();
                self.vim_select_visual(head, head, linewise)
            }
        }
    }

    /// A selection made with the mouse or with Shift+arrows is still a
    /// selection. Adopt it as Visual before the next command, so d, c, y,
    /// x and p act on it instead of collapsing it. `true` when a Normal
    /// mode selection became Visual.
    fn vim_selection_to_visual(&mut self) -> Result<bool, EditorError> {
        if !matches!(self.vim.mode, Mode::Normal | Mode::Visual { .. })
            || matches!(self.vim.mode, Mode::Visual { linewise: true, .. })
        {
            return Ok(false);
        }
        let selection = self.primary_selection();
        if selection.is_empty() {
            return Ok(false);
        }
        let was_normal = self.vim.mode == Mode::Normal;
        let (anchor, head) = if selection.anchor <= selection.head {
            (
                selection.anchor,
                self.document
                    .previous_grapheme_boundary(selection.head)?
                    .max(selection.anchor),
            )
        } else {
            (
                self.document.previous_grapheme_boundary(selection.anchor)?,
                selection.head,
            )
        };
        self.vim_select_visual(anchor, head, false)?;
        Ok(was_normal)
    }

    /// Take a released pointer selection into Visual, and a plain click
    /// back to Normal. Drag updates stay untouched until the release.
    pub(super) fn sync_selection_mode(&mut self) -> Result<(), EditorError> {
        if self.vim.keybindings != EditorKeybindings::Vim {
            return Ok(());
        }
        if self.primary_selection().is_empty() {
            if matches!(self.vim.mode, Mode::Visual { .. }) {
                self.vim.mode = Mode::Normal;
            }
            return Ok(());
        }
        // The pointer picked characters, not lines. V-LINE gives way, or
        // its whole lines would stand for a range it never selected.
        if matches!(self.vim.mode, Mode::Visual { linewise: true, .. }) {
            self.vim.mode = Mode::Normal;
        }
        self.vim_selection_to_visual()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn vim_is_visual(&self) -> bool {
        matches!(self.vim.mode, Mode::Visual { .. })
    }

    /// Take back the Visual a studio chord left, as it was, while nothing
    /// has changed its band or the text. `true` when Visual came back.
    fn vim_resume_visual(&mut self) -> Result<bool, EditorError> {
        let Some(LastVisual {
            revision,
            anchor,
            head,
            linewise,
        }) = self.vim.last_visual.take()
        else {
            return Ok(false);
        };
        if self.vim.mode != Mode::Normal
            || revision != self.document.revision()
            || self.selections.len() > 1
        {
            return Ok(false);
        }
        let band = self.vim_band(anchor, head, linewise)?;
        let selection = self.primary_selection();
        if (band.anchor, band.head) != (selection.anchor, selection.head) {
            return Ok(false);
        }
        self.vim_select_visual(anchor, head, linewise)?;
        Ok(true)
    }

    /// The caret as the player sees it. After a chord leaves Visual, the
    /// band it left can end past the caret, on the next line.
    pub(crate) fn visible_caret(&self) -> ByteOffset {
        let selection = self.primary_selection();
        self.vim
            .last_visual
            .as_ref()
            .filter(|last| last.revision == self.document.revision())
            .filter(|last| {
                self.vim_band(last.anchor, last.head, last.linewise)
                    .is_ok_and(|band| {
                        (band.anchor, band.head) == (selection.anchor, selection.head)
                    })
            })
            .map_or_else(|| self.vim_head(), |last| last.head)
    }

    /// The selection Visual draws from `anchor` to `head`.
    fn vim_band(
        &self,
        anchor: ByteOffset,
        head: ByteOffset,
        linewise: bool,
    ) -> Result<Selection, EditorError> {
        Ok(if linewise {
            let first = self.document.line_of(anchor.min(head))?;
            let last = self.document.line_of(anchor.max(head))?;
            let range = self.vim_line_range(first, last);
            if head >= anchor {
                Selection::range(range.start, range.end)
            } else {
                Selection::range(range.end, range.start)
            }
        } else if head >= anchor {
            Selection::range(anchor, self.document.next_grapheme_boundary(head)?)
        } else {
            Selection::range(self.document.next_grapheme_boundary(anchor)?, head)
        })
    }

    fn vim_select_visual(
        &mut self,
        anchor: ByteOffset,
        head: ByteOffset,
        linewise: bool,
    ) -> Result<(), EditorError> {
        let selection = self.vim_band(anchor, head, linewise)?;
        self.set_selection(selection)?;
        self.vim.mode = Mode::Visual {
            anchor,
            head,
            linewise,
        };
        self.vim.last_visual = None;
        self.ensure_primary_visible();
        Ok(())
    }

    fn vim_execute_operator_lines(
        &mut self,
        operator: Operator,
        count: usize,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        let head = self.vim_head();
        let line = self.document.line_of(head)?;
        let range = self.vim_line_range(line, line.saturating_add(count - 1));
        self.vim_apply_operator(operator, range, true, false, head, moment)
    }

    fn vim_execute_normal_edit(
        &mut self,
        edit: NormalEdit,
        count: usize,
        atomic_delete_range: Option<Range<ByteOffset>>,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        let operator = match edit {
            NormalEdit::ChangeToEnd => Operator::Change,
            NormalEdit::DeleteForward | NormalEdit::DeleteBackward | NormalEdit::DeleteToEnd => {
                Operator::Delete
            }
        };
        let head = self.vim_head();
        let range = if edit == NormalEdit::DeleteForward
            && let Some(range) = atomic_delete_range.filter(|range| range.start == head)
        {
            let line_end = self
                .document
                .line_content_range(self.document.line_of(range.end)?)
                .end;
            let tail = self.document.slice(range.end..line_end)?;
            let extra = tail
                .grapheme_indices(true)
                .nth(count - 1)
                .map_or(tail.len(), |(offset, _)| offset);
            range.start..ByteOffset(range.end.0 + extra)
        } else {
            let motion = match edit {
                NormalEdit::DeleteBackward => Motion::Left,
                NormalEdit::DeleteForward => Motion::Right,
                NormalEdit::DeleteToEnd | NormalEdit::ChangeToEnd => Motion::LineEnd,
            };
            let target = self.vim_motion_target(motion, count, true)?.0;
            head.min(target)..head.max(target)
        };
        let start = range.start;
        // D and C run to an inclusive $, and x and X stay on their
        // line, so none of them is an exclusive range.
        self.vim_apply_operator(operator, range, false, false, start, moment)
    }

    fn vim_enter_insert(
        &mut self,
        entry: InsertEntry,
        moment: HistoryMoment,
    ) -> Result<(), EditorError> {
        let head = self.vim_head();
        let line = self.document.line_of(head)?;
        let range = self.document.line_content_range(line);
        let target = match entry {
            InsertEntry::After => self.document.next_grapheme_boundary(head)?.min(range.end),
            InsertEntry::LineStart => self.document.indent_end(line),
            InsertEntry::LineEnd => range.end,
            InsertEntry::Before | InsertEntry::OpenBelow | InsertEntry::OpenAbove => head,
        };
        self.vim_place_caret(target)?;
        self.vim_begin_insert(moment);
        Ok(())
    }

    /// Run `operator` over `range`. A yank leaves the caret at `start`: where
    /// a motion back ended, the start of a Visual range, or the caret itself
    /// for a text object or on the first line of a linewise command. An
    /// `exclusive` range follows [`Self::vim_exclusive_range`]. Returns `true`
    /// when the command deleted text or entered Insert for a change.
    fn vim_apply_operator(
        &mut self,
        operator: Operator,
        range: Range<ByteOffset>,
        linewise: bool,
        exclusive: bool,
        start: ByteOffset,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        self.vim_cancel_pending();
        let (mut range, linewise) =
            if linewise || !exclusive || matches!(self.vim.mode, Mode::Visual { .. }) {
                (range, linewise)
            } else {
                self.vim_exclusive_range(range)?
            };
        let mut register = self.document.slice(range.clone())?;
        let ending = self.preferred_line_ending();
        let has_line_ending = range.start < range.end
            && range.end == self.document.line_start(self.document.line_of(range.end)?);
        if linewise && !has_line_ending {
            register.push_str(&ending);
        }
        self.vim.mode = Mode::Normal;
        if (range.is_empty() && !linewise || self.document.len_bytes() == 0)
            && operator != Operator::Change
        {
            self.vim_place_caret(start)?;
            self.vim_normalize_caret()?;
            return Ok(false);
        }
        // An empty line range comes from the drawn line past a final line
        // break, which is no Vim line: the command takes nothing and keeps
        // the register.
        if linewise && range.is_empty() {
            self.vim_place_caret(start)?;
            if operator == Operator::Change {
                self.vim_begin_insert(moment);
                return Ok(true);
            }
            self.vim_normalize_caret()?;
            return Ok(false);
        }
        if operator == Operator::Comment {
            let lines = self.lines_in(&range)?.collect();
            let changed = self.toggle_comment_lines(lines, moment)?;
            self.vim_normalize_caret()?;
            return Ok(changed);
        }
        if operator == Operator::Yank {
            self.vim_fill_register(register, linewise);
            self.vim_place_caret(start)?;
            self.vim_normalize_caret()?;
            return Ok(false);
        }
        let mut replacement = String::new();
        let mut indent_bytes = 0;
        if linewise && operator == Operator::Change {
            replacement = self
                .document
                .line_content(self.document.line_of(range.start)?)
                .chars()
                .take_while(|character| matches!(character, ' ' | '\t'))
                .collect();
            indent_bytes = replacement.len();
            if range.end.0 < self.document.len_bytes() || has_line_ending {
                replacement.push_str(&ending);
            }
        } else if linewise
            && range.end.0 == self.document.len_bytes()
            && range.start > ByteOffset::ZERO
            && !has_line_ending
        {
            let first = self.document.line_of(range.start)?;
            range.start = self.document.line_content_range(first - 1).end;
        }
        let target = ByteOffset(range.start.0 + indent_bytes);
        if operator == Operator::Change {
            self.vim_begin_insert(moment);
        }
        self.apply_transaction(
            Transaction::new(EditOrigin::Typing)
                .replace(Edit::new(range, replacement))
                .with_selection(SelectionSet::single(target)),
            moment,
        )?;
        self.vim_fill_register(register, linewise);
        if operator == Operator::Change {
            self.vim_note_autoindent(indent_bytes);
        } else {
            if linewise {
                let line = self
                    .document
                    .line_of(self.vim_head())?
                    .min(self.vim_last_line());
                self.vim_place_caret(self.document.indent_end(line))?;
            }
            self.vim_normalize_caret()?;
        }
        Ok(true)
    }

    /// An exclusive range that ends where a later line starts stops at the
    /// end of the line before. One that begins at or before the text of its
    /// first line takes those lines whole instead, as Vim's `:h exclusive`
    /// says. So `dw` on an empty line deletes the line.
    fn vim_exclusive_range(
        &self,
        range: Range<ByteOffset>,
    ) -> Result<(Range<ByteOffset>, bool), EditorError> {
        let first = self.document.line_of(range.start)?;
        let last = self.document.line_of(range.end)?;
        if last == first || range.end != self.document.line_start(last) {
            Ok((range, false))
        } else if range.start <= self.document.indent_end(first) {
            Ok((self.vim_line_range(first, last - 1), true))
        } else {
            Ok((
                range.start..self.document.line_content_range(last - 1).end,
                false,
            ))
        }
    }

    /// Remember the indent of `indent` bytes just copied before the caret.
    fn vim_note_autoindent(&mut self, indent: usize) {
        let head = self.primary_selection().head;
        self.vim.autoindent =
            (indent > 0).then(|| (self.document.revision(), ByteOffset(head.0 - indent)..head));
    }

    /// Take back the indent `o`, `O` or `cc` copied when nothing was typed
    /// after it, as Vim drops an unused autoindent. Nothing has changed
    /// since that command, so the drop joins its undo step even after a
    /// click or a chord closed it, and one undo takes the line with it.
    fn vim_drop_unused_indent(&mut self) -> Result<(), EditorError> {
        match self.vim.autoindent.take() {
            Some((revision, indent)) if revision == self.document.revision() => self
                .apply_transaction_into_last_step(
                    Transaction::new(EditOrigin::Insert).replace(Edit::new(indent, String::new())),
                    self.vim.insert_moment,
                ),
            _ => Ok(()),
        }
    }

    fn vim_open_line(&mut self, above: bool, moment: HistoryMoment) -> Result<(), EditorError> {
        let line = self.document.line_of(self.vim_head())?;
        let content = self.document.line_content(line);
        let indent = content
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .collect::<String>();
        let ending = self.preferred_line_ending();
        let (at, text, target) = if above {
            let at = self.document.line_start(line);
            (
                at,
                format!("{indent}{ending}"),
                ByteOffset(at.0 + indent.len()),
            )
        } else {
            let at = self.document.line_content_range(line).end;
            (
                at,
                format!("{ending}{indent}"),
                ByteOffset(at.0 + ending.len() + indent.len()),
            )
        };
        self.vim_begin_insert(moment);
        self.apply_transaction(
            Transaction::new(EditOrigin::Typing)
                .replace(Edit::new(at..at, text))
                .with_selection(SelectionSet::single(target)),
            moment,
        )?;
        self.vim_note_autoindent(indent.len());
        Ok(())
    }

    /// `r{char}`: replace one character, or a count of them, without
    /// entering Insert. A count that runs past the line changes nothing,
    /// as Vim does.
    fn vim_replace(
        &mut self,
        explicit_count: Option<usize>,
        key: KeyEvent,
        moment: HistoryMoment,
    ) -> Result<(), EditorError> {
        let character = match key.code {
            KeyCode::Char(character)
                if !character.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) =>
            {
                character
            }
            _ => {
                self.vim_cancel_pending();
                return Ok(());
            }
        };
        self.vim_cancel_pending();
        if self.vim_replace_char(explicit_count.unwrap_or(1), character, moment)? {
            self.vim_record_change(RepeatableAction::Replace { character }, explicit_count);
        }
        Ok(())
    }

    fn vim_replace_char(
        &mut self,
        count: usize,
        character: char,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        let head = self.vim_head();
        let line_end = self
            .document
            .line_content_range(self.document.line_of(head)?)
            .end;
        let mut end = head;
        for _ in 0..count {
            if end >= line_end {
                return Ok(false);
            }
            end = self.document.next_grapheme_boundary(end)?;
        }
        let text = character.to_string().repeat(count);
        let target = ByteOffset(head.0 + (count - 1) * character.len_utf8());
        self.apply_transaction(
            Transaction::new(EditOrigin::Typing)
                .replace(Edit::new(head..end, text))
                .with_selection(SelectionSet::single(target)),
            moment,
        )?;
        self.vim_normalize_caret()?;
        Ok(true)
    }

    /// Visual `r`: every selected character becomes the typed character.
    /// Line breaks stay, so a linewise selection keeps its lines.
    fn vim_replace_selection(
        &mut self,
        key: KeyEvent,
        moment: HistoryMoment,
    ) -> Result<(), EditorError> {
        let character = match key.code {
            KeyCode::Char(character)
                if !character.is_control()
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                    ) =>
            {
                character
            }
            _ => {
                self.vim_cancel_pending();
                return Ok(());
            }
        };
        let range = self.primary_selection().ordered();
        if range.is_empty() {
            self.vim_cancel_pending();
            return Ok(());
        }
        let linewise = matches!(self.vim.mode, Mode::Visual { linewise: true, .. });
        let shape = self.vim_visual_shape(range.clone(), linewise)?;
        self.vim.mode = Mode::Normal;
        self.vim_cancel_pending();
        self.vim_replace_range(range, character, moment)?;
        self.vim_record_change(
            RepeatableAction::Visual {
                edit: VisualEdit::Replace(character),
                shape,
            },
            None,
        );
        Ok(())
    }

    fn vim_replace_range(
        &mut self,
        range: Range<ByteOffset>,
        character: char,
        moment: HistoryMoment,
    ) -> Result<(), EditorError> {
        if range.is_empty() {
            return Ok(());
        }
        let selected = self.document.slice(range.clone())?;
        let replacement = character.to_string();
        let text: String = selected
            .graphemes(true)
            .map(|cluster| match cluster {
                "\n" | "\r\n" | "\r" => cluster.to_owned(),
                _ => replacement.clone(),
            })
            .collect();
        self.apply_transaction(
            Transaction::new(EditOrigin::Typing)
                .replace(Edit::new(range.clone(), text))
                .with_selection(SelectionSet::single(range.start)),
            moment,
        )?;
        self.vim_normalize_caret()?;
        Ok(())
    }

    fn vim_put(
        &mut self,
        before: bool,
        count: usize,
        moment: HistoryMoment,
    ) -> Result<bool, EditorError> {
        if self.vim.register.is_empty() {
            return Ok(false);
        }
        let ending = self.preferred_line_ending();
        let register = normalize_paste_line_endings(&self.vim.register, &ending);
        let bytes = register.len().saturating_mul(count);
        let visual = match self.vim.mode {
            Mode::Visual { linewise, .. } => Some((self.primary_selection().ordered(), linewise)),
            _ => None,
        };
        let removed_bytes = visual
            .as_ref()
            .map_or(0, |(range, _)| range.end.0 - range.start.0);
        if bytes
            > self
                .document
                .maximum_bytes()
                .saturating_sub(self.document.len_bytes() - removed_bytes)
        {
            return Err(super::DocumentError::DocumentTooLarge {
                attempted: (self.document.len_bytes() - removed_bytes).saturating_add(bytes),
                maximum: self.document.maximum_bytes(),
            }
            .into());
        }
        let mut text = register.repeat(count);
        let head = self.vim_head();
        let line = self.document.line_of(head)?;
        let linewise_put =
            self.vim.linewise_register || visual.as_ref().is_some_and(|(_, linewise)| *linewise);
        let mut replaced_register = None;
        let (range, target) = if let Some((range, linewise)) = visual {
            let mut removed = self.document.slice(range.clone())?;
            let has_line_ending = range.start < range.end
                && range.end == self.document.line_start(self.document.line_of(range.end)?);
            if linewise && !has_line_ending {
                removed.push_str(&ending);
            }
            if !before {
                replaced_register = Some((removed, linewise));
            }
            let target = if linewise {
                if !self.vim.linewise_register && has_line_ending {
                    text.push_str(&ending);
                } else if self.vim.linewise_register && !has_line_ending {
                    text.truncate(text.len() - line_ending_len(&text));
                }
                range.start
            } else if self.vim.linewise_register {
                text.insert_str(0, &ending);
                ByteOffset(range.start.0 + ending.len())
            } else {
                ByteOffset(range.start.0 + text.len())
            };
            (range, target)
        } else if self.vim.linewise_register {
            let line = line.min(self.vim_last_line());
            let (at, prefix) = if self.document.len_bytes() == 0 {
                text.truncate(text.len() - line_ending_len(&text));
                (ByteOffset::ZERO, 0)
            } else if before {
                (self.document.line_start(line), 0)
            } else if line + 1 < self.document.line_count() {
                (self.document.line_start(line + 1), 0)
            } else {
                text.truncate(text.len() - line_ending_len(&text));
                text.insert_str(0, &ending);
                (ByteOffset(self.document.len_bytes()), ending.len())
            };
            (at..at, ByteOffset(at.0 + prefix))
        } else {
            let at = if before {
                head
            } else {
                self.document
                    .next_grapheme_boundary(head)?
                    .min(self.document.line_content_range(line).end)
            };
            (at..at, ByteOffset(at.0 + text.len()))
        };
        self.vim.mode = Mode::Normal;
        self.close_history_group();
        self.apply_transaction(
            Transaction::new(EditOrigin::Paste)
                .replace(Edit::new(range, text))
                .with_selection(SelectionSet::single(target)),
            moment,
        )?;
        if linewise_put {
            let line = self.document.line_of(target)?;
            self.vim_place_caret(self.document.indent_end(line))?;
        } else if target > ByteOffset::ZERO {
            self.vim_place_caret(self.document.previous_grapheme_boundary(target)?)?;
        }
        if let Some((register, linewise)) = replaced_register {
            self.vim_fill_register(register, linewise);
        }
        self.vim_normalize_caret()?;
        Ok(true)
    }
}

/// The `:` line takes a typed character while it holds fewer than 64
/// bytes. It never takes a control character.
fn type_into_command_line(line: &mut String, character: char) {
    if line.len() < 64 && !character.is_control() {
        line.push(character);
    }
}

/// The ordinary editor motion a Shift+arrow asks for.
fn selection_motion(code: KeyCode) -> Option<super::Motion> {
    Some(match code {
        KeyCode::Left => super::Motion::Left,
        KeyCode::Right => super::Motion::Right,
        KeyCode::Up => super::Motion::Up,
        KeyCode::Down => super::Motion::Down,
        KeyCode::Home => super::Motion::LineStart,
        KeyCode::End => super::Motion::LineEnd,
        KeyCode::PageUp => super::Motion::PageUp,
        KeyCode::PageDown => super::Motion::PageDown,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn editor() -> Editor {
        let source = "a\n".repeat(12);
        let mut editor = Editor::new(&source).expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor.set_page_rows(6);
        editor
    }

    fn press(editor: &mut Editor, code: KeyCode, modifiers: KeyModifiers) {
        editor
            .vim_key(KeyEvent::new(code, modifiers), HistoryMoment(0), None)
            .expect("key");
    }

    fn line(editor: &Editor) -> usize {
        editor
            .document
            .line_of(editor.primary_selection().head)
            .expect("line")
    }

    /// A Vim editor on `source` with the caret at `caret`, after `keys`.
    fn typed(source: &str, caret: usize, keys: &str) -> Editor {
        let mut editor = Editor::new(source).expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::caret(ByteOffset(caret)))
            .expect("caret");
        type_keys(&mut editor, keys);
        editor
    }

    fn type_keys(editor: &mut Editor, keys: &str) {
        for character in keys.chars() {
            press(editor, KeyCode::Char(character), KeyModifiers::NONE);
        }
    }

    fn head(editor: &Editor) -> usize {
        editor.primary_selection().head.0
    }

    /// A line command made from the drawn line after a final line break
    /// takes nothing. It once took the line above, the whole score when
    /// that was its only line, and then the final line break.
    #[test]
    fn line_commands_from_the_line_past_the_end_keep_the_lines_above() {
        for (source, caret) in [("ab\ncd\n", 6), ("ab\n", 3)] {
            for keys in ["dd", "cc", "Vd", "yyp"] {
                let editor = typed(source, caret, keys);
                assert_eq!(editor.source(), source, "{keys} on {source:?}");
                assert_eq!(editor.vim_register(), None, "{keys} on {source:?}");
            }
        }
        // An empty line above the end is a Vim line, and goes.
        for keys in ["dd", "Vd"] {
            assert_eq!(typed("a\n\nb\n", 2, keys).source(), "a\nb\n", "{keys}");
        }
    }

    /// A count on a quote object stays on that one string. `2di"` deletes
    /// the inside, as `di"` does, and `2da"` still takes the quotes.
    #[test]
    fn a_count_on_a_quote_stays_on_one_string() {
        let source = "s(\"bd\")\n";
        assert_eq!(typed(source, 3, "di\"").source(), "s(\"\")\n");
        assert_eq!(typed(source, 3, "2di\"").source(), "s(\"\")\n");
        assert_eq!(typed(source, 3, "d2i\"").source(), "s(\"\")\n");
        assert_eq!(typed(source, 3, "da\"").source(), "s()\n");
        assert_eq!(typed(source, 3, "2da\"").source(), "s()\n");
    }

    /// `$` is inclusive, so a count that ends on an empty line takes it.
    #[test]
    fn a_counted_dollar_takes_an_empty_last_line() {
        let source = "abc\n\nxyz\n";
        assert_eq!(typed(source, 1, "2D").source(), "a\nxyz\n");
        assert_eq!(typed(source, 1, "d2$").source(), "a\nxyz\n");
        assert_eq!(typed(source, 0, "2C").source(), "\nxyz\n");
        assert!(!typed(source, 0, "y2$").vim.linewise_register);
    }

    /// `p` puts a linewise register that ends in a Unicode line break. The
    /// break was cut by its byte count and split inside the character.
    #[test]
    fn p_puts_lines_that_end_in_a_unicode_line_break() {
        for separator in ['\u{2028}', '\u{0085}', '\u{2029}'] {
            let source = format!("a{separator}b\nc");
            let put = typed(&source, 0, "yyGp");
            assert_eq!(put.source(), format!("{source}\na"), "{separator:?}");
            let replaced = typed(&source, 0, "yyGVp");
            assert_eq!(
                replaced.source(),
                format!("a{separator}b\na"),
                "{separator:?}"
            );
            let alone = typed(&format!("a{separator}"), 0, "ddp");
            assert_eq!(alone.source(), "a", "{separator:?}");
        }
    }

    /// `dw` and `cw` stop at the end of the line where their last word ends,
    /// as in Vim. They once took the line break and the next line's start.
    #[test]
    fn dw_and_cw_stop_at_the_end_of_the_line() {
        assert_eq!(typed("foo   \nbar", 3, "dw").source(), "foo\nbar");
        assert_eq!(typed("\n\n\nbar", 0, "dw").source(), "\n\nbar");
        assert_eq!(typed("foo bar\nbaz", 0, "2dw").source(), "\nbaz");
        let mut editor = typed("\nbar", 0, "cw");
        assert!(editor.vim_is_insert());
        editor
            .dispatch(
                super::super::Command::InsertText("x".into()),
                HistoryMoment(0),
                &mut super::super::MemoryClipboard::default(),
            )
            .expect("type");
        assert_eq!(editor.source(), "x\nbar");
    }

    /// `di(` and `ci(` on a block of whole lines take the lines inside it.
    /// The line break after the opening bracket and the indent before the
    /// closing one stay, so `ci(` leaves a line to type on.
    #[test]
    fn inner_blocks_over_whole_lines_take_the_lines_inside() {
        let source = "stack(\n  s(\"bd\"),\n  s(\"hh\")\n)\n";
        assert_eq!(typed(source, 7, "di(").source(), "stack(\n)\n");
        let changed = typed(source, 7, "ci(");
        assert_eq!(changed.source(), "stack(\n  \n)\n");
        assert!(changed.vim_is_insert());
        assert_eq!(head(&changed), 9, "the caret waits after the indent");
        let yanked = typed("{\n  a\n}", 2, "yi{");
        assert_eq!(yanked.vim_register(), Some("  a\n"));
        assert!(yanked.vim.linewise_register);
    }

    /// A counted `cw` from the last character of a word changes through the
    /// words after it. Only the first word stops short, as in Vim.
    #[test]
    fn a_counted_cw_from_a_word_end_changes_every_word() {
        assert_eq!(typed("a b c", 0, "2cw").source(), " c");
        assert_eq!(typed("a b c", 0, "c2w").source(), " c");
        assert_eq!(typed("ab cd ef", 1, "2cw").source(), "a ef");
    }

    /// Character Visual `D`, `X`, `Y` and `C` take the highlighted lines
    /// whole, as Vim's do.
    #[test]
    fn visual_capital_commands_take_whole_lines() {
        for keys in ["vlD", "vlX"] {
            assert_eq!(typed("abc\ndef\n", 0, keys).source(), "def\n", "{keys}");
        }
        let yanked = typed("abc\ndef\n", 0, "vlY");
        assert_eq!(yanked.vim_register(), Some("abc\n"));
        assert!(yanked.vim.linewise_register);
        let changed = typed("abc\ndef\n", 0, "vlC");
        assert_eq!(changed.source(), "\ndef\n");
        assert!(changed.vim_is_insert());
    }

    /// `k` on the first line and `j` on the last fail, and the operator
    /// waiting for them does nothing. It once took the caret's own line.
    #[test]
    fn an_operator_with_a_blocked_j_or_k_does_nothing() {
        for (caret, keys) in [(0, "dk"), (0, "ck"), (2, "dj"), (2, "cj")] {
            let editor = typed("a\nb", caret, keys);
            assert_eq!(editor.source(), "a\nb", "{keys}");
            assert!(editor.vim_is_normal(), "{keys}");
        }
        for (caret, keys) in [(0, "yk"), (2, "yj")] {
            assert_eq!(typed("a\nb", caret, keys).vim_register(), None, "{keys}");
        }
    }

    /// The empty line after a final line break is drawn, but Vim's motions
    /// and operators end on the line before it, as Vim has no such line.
    #[test]
    fn the_line_after_a_final_line_break_is_not_a_vim_line() {
        assert_eq!(head(&typed("a\nb\n", 0, "G")), 2);
        assert_eq!(head(&typed("a\nb\n", 0, "j")), 2);
        assert_eq!(head(&typed("a\nb\n", 2, "j")), 2);
        assert_eq!(head(&typed("a\nbc\n", 2, "w")), 3);
        assert_eq!(typed("a\nb\n", 0, "Gdd").source(), "a\n");
        assert_eq!(typed("a\nb\n", 2, "dj").source(), "a\nb\n");
        assert_eq!(typed("a\nb\n", 2, "ddp").source(), "a\nb\n");
    }

    /// `$` keeps `j` and `k` at the end of each line, as Vim's goal column
    /// past the line end does.
    #[test]
    fn dollar_keeps_j_and_k_at_the_line_end() {
        let mut editor = typed("ab\nabcdef\nabc\n", 0, "$j");
        assert_eq!(head(&editor), 8);
        type_keys(&mut editor, "j");
        assert_eq!(head(&editor), 12);
        type_keys(&mut editor, "kk");
        assert_eq!(head(&editor), 1);
    }

    /// `w` and `b` stop on an empty line, as Vim counts it as a word.
    #[test]
    fn w_and_b_stop_on_an_empty_line() {
        assert_eq!(head(&typed("foo\n\nbar", 0, "w")), 4);
        assert_eq!(head(&typed("foo\n\nbar", 5, "b")), 4);
        assert_eq!(head(&typed("foo\n\n\nbar", 0, "2w")), 5);
    }

    /// A yank leaves the caret where the yanked text starts, so a yank
    /// backward moves it there, as Vim's does.
    #[test]
    fn a_yank_leaves_the_caret_at_the_start_of_the_text() {
        for (source, caret, keys, start) in [
            ("foo bar", 4, "yb", 0),
            ("foo bar", 4, "yh", 3),
            ("foo bar", 4, "y0", 0),
            ("ab\ncd", 4, "yk", 1),
            ("ab\ncd", 4, "ygg", 0),
            ("ab\ncd", 1, "yj", 1),
            ("ab\ncd", 1, "yy", 1),
        ] {
            assert_eq!(
                head(&typed(source, caret, keys)),
                start,
                "{keys} in {source:?}"
            );
        }
    }

    /// On a line of only spaces, `^` rests on the last space and `I`
    /// inserts after them all, as Vim's do.
    #[test]
    fn caret_and_capital_i_on_a_line_of_only_spaces() {
        assert_eq!(head(&typed("    ", 0, "^")), 3);
        let editor = typed("    ", 0, "I");
        assert!(editor.vim_is_insert());
        assert_eq!(head(&editor), 4);
    }

    /// `o` copies the line's indent. Leaving Insert with nothing typed takes
    /// it away again, as Vim drops an unused autoindent.
    #[test]
    fn escape_after_o_drops_the_unused_indent() {
        let mut editor = typed("  foo\n", 0, "o");
        assert_eq!(editor.source(), "  foo\n  \n");
        press(&mut editor, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(editor.source(), "  foo\n\n");
        assert_eq!(head(&editor), 6);
        type_keys(&mut editor, "u");
        assert_eq!(editor.source(), "  foo\n", "one undo takes the whole line");

        let mut typed_on = typed("  foo\n", 0, "o");
        typed_on
            .dispatch(
                super::super::Command::InsertText("x".into()),
                HistoryMoment(0),
                &mut super::super::MemoryClipboard::default(),
            )
            .expect("type");
        press(&mut typed_on, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(typed_on.source(), "  foo\n  x\n", "a used indent stays");

        // A chord, a click or Find between closes the undo step. The indent
        // still goes, and one undo still takes the whole line.
        let mut interrupted = typed("  foo\n", 0, "o");
        interrupted.interrupt_key_mode();
        press(&mut interrupted, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(interrupted.source(), "  foo\n\n", "the indent went");
        type_keys(&mut interrupted, "u");
        assert_eq!(
            interrupted.source(),
            "  foo\n",
            "one undo after an interrupt"
        );

        // Find leaves Insert as Esc does, so the indent goes there too.
        let mut found = typed("  foo\n", 0, "o");
        found.leave_key_mode_for_find().expect("find");
        assert_eq!(found.source(), "  foo\n\n", "Find took the indent back");
        type_keys(&mut found, "u");
        assert_eq!(found.source(), "  foo\n", "one undo after Find");
    }

    /// Esc resets the column j and k aim for even when the caret does not
    /// move, so j from an empty line lands at the start of the next one.
    #[test]
    fn escape_resets_the_column_j_aims_for() {
        let mut editor = typed("abcdef\n\nabcdefgh\n", 0, "A");
        // Insert hands ↓ to the editor's own command, as the studio does.
        let down = editor
            .vim_insert_command(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .expect("↓ in Insert");
        editor
            .dispatch(
                down,
                HistoryMoment(0),
                &mut super::super::MemoryClipboard::default(),
            )
            .expect("down");
        assert_eq!(head(&editor), 7, "↓ reached the empty line");
        press(&mut editor, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut editor, "j");
        assert_eq!(head(&editor), 8, "j kept the column from before Esc");
    }

    /// Esc in Normal cancels a pending operator and keeps the column j
    /// and k aim for, as Vim's does.
    #[test]
    fn escape_in_normal_keeps_the_column_j_aims_for() {
        let mut editor = typed("abcdef\nab\nabcdef\n", 4, "jd");
        assert_eq!(head(&editor), 8, "j rests on the short line's end");
        press(&mut editor, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut editor, "j");
        assert_eq!(head(&editor), 14, "j aims for column 4 again");
        assert_eq!(editor.source(), "abcdef\nab\nabcdef\n", "Esc took the d");
        let mut editor = typed("ab\nabcdef\n", 0, "$");
        press(&mut editor, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut editor, "j");
        assert_eq!(head(&editor), 8, "j after $ stays at the line end");
    }

    #[test]
    fn a_selection_outside_visual_is_adopted() {
        let mut editor = Editor::new("hello world\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::range(ByteOffset(0), ByteOffset(5)))
            .expect("selection");
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::NONE);
        assert_eq!(editor.source(), " world\n");
        assert_eq!(editor.vim.mode, Mode::Normal);
    }

    #[test]
    fn i_with_a_selection_still_enters_insert() {
        let mut editor = Editor::new("hello world\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::range(ByteOffset(0), ByteOffset(5)))
            .expect("selection");
        press(&mut editor, KeyCode::Char('i'), KeyModifiers::NONE);
        assert!(editor.vim_is_insert());
    }

    #[test]
    fn a_control_chord_does_not_adopt_a_selection() {
        let mut editor = Editor::new("hello world\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::range(ByteOffset(0), ByteOffset(5)))
            .expect("selection");
        press(&mut editor, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(editor.vim_is_normal(), "Ctrl+C keeps the Normal mode");
        assert_eq!(
            editor.primary_selection().ordered(),
            ByteOffset(0)..ByteOffset(5),
            "the copy chord leaves the band for the editor to copy"
        );
    }

    #[test]
    fn visual_r_replaces_every_selected_character_and_keeps_line_breaks() {
        let mut editor = Editor::new("ab\ncd\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::range(ByteOffset(0), ByteOffset(5)))
            .expect("selection");
        press(&mut editor, KeyCode::Char('v'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('r'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(editor.source(), "xx\nxx\n");
        assert_eq!(editor.vim.mode, Mode::Normal);
    }

    #[test]
    fn backspace_deletes_a_selection() {
        let mut editor = Editor::new("hello world\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::range(ByteOffset(0), ByteOffset(5)))
            .expect("selection");
        press(&mut editor, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(editor.source(), " world\n");
        assert_eq!(editor.vim.mode, Mode::Normal);
    }

    #[test]
    fn backspace_without_a_selection_still_moves_left() {
        let mut editor = Editor::new("hello world\n").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor
            .set_selection(Selection::caret(ByteOffset(5)))
            .expect("caret");
        press(&mut editor, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(editor.primary_selection().head, ByteOffset(4));
    }

    #[test]
    fn ctrl_d_moves_half_a_page_and_ctrl_u_returns() {
        let mut editor = editor();
        assert_eq!(editor.viewport().page_rows, 6);
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(line(&editor), 3, "half of six rows");
        assert_eq!(editor.viewport().top_row, 3, "the view scrolls too");
        press(&mut editor, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(line(&editor), 0);
        assert_eq!(editor.viewport().top_row, 0);
    }

    #[test]
    fn a_count_moves_that_many_lines() {
        let mut editor = editor();
        press(&mut editor, KeyCode::Char('2'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(line(&editor), 2);
        assert_eq!(editor.viewport().top_row, 2);
    }

    #[test]
    fn ctrl_d_extends_a_visual_selection() {
        let mut editor = editor();
        press(&mut editor, KeyCode::Char('v'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        let selection = editor.primary_selection();
        assert_eq!(selection.anchor, ByteOffset(0));
        assert_eq!(line(&editor), 3, "the selection reaches the third line");
        assert!(selection.head.0 >= 6);
    }

    #[test]
    fn j_and_d_continue_from_where_ctrl_d_took_the_visual_head() {
        let mut editor = editor();
        press(&mut editor, KeyCode::Char('V'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        press(&mut editor, KeyCode::Char('j'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::NONE);
        assert_eq!(
            editor.source(),
            "a\n".repeat(7),
            "V, Ctrl+D and j cover five lines"
        );
    }

    #[test]
    fn ctrl_shift_arrows_are_left_to_the_studio() {
        let mut editor = editor();
        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
        ] {
            let handled = editor
                .vim_key(
                    KeyEvent::new(code, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
                    HistoryMoment(0),
                    None,
                )
                .expect("key");
            assert!(!handled, "Ctrl+Shift+{code:?} reaches the studio's chords");
            assert!(editor.vim_is_normal(), "Ctrl+Shift+{code:?} left Normal");
            assert!(
                editor.primary_selection().is_empty(),
                "Ctrl+Shift+{code:?} made a selection"
            );
        }
    }

    /// Esc and the function keys move no caret, so a view the wheel
    /// scrolled stays where it is. Both once pulled it back to the caret.
    /// A motion still brings the caret into view.
    #[test]
    fn keys_that_move_no_caret_keep_a_wheel_scrolled_view() {
        use crossterm::event::{MouseEvent, MouseEventKind};
        let mut editor = editor();
        let area = crate::editor::GridRect::new(0, 0, 20, 6);
        for _ in 0..2 {
            let map = editor.screen_map(area).expect("map");
            editor
                .mouse_event(
                    MouseEvent {
                        kind: MouseEventKind::ScrollDown,
                        column: 0,
                        row: 0,
                        modifiers: KeyModifiers::NONE,
                    },
                    &map,
                    HistoryMoment(0),
                )
                .expect("wheel");
            editor.normalize_after_input().expect("normalize");
        }
        let top = editor.viewport().top_row;
        assert!(top > 0, "the wheel scrolled");
        for code in [KeyCode::F(5), KeyCode::F(8), KeyCode::Esc] {
            press(&mut editor, code, KeyModifiers::NONE);
            editor.normalize_after_input().expect("normalize");
            assert_eq!(editor.viewport().top_row, top, "{code:?} moved the view");
        }
        press(&mut editor, KeyCode::Char('j'), KeyModifiers::NONE);
        let view = editor.viewport();
        assert_eq!(line(&editor), 1);
        assert!(
            view.top_row <= 1 && 1 < view.top_row + view.page_rows,
            "a motion brings the caret into view"
        );
    }

    /// A mouse selection made in V-LINE covers the characters it covers,
    /// and Visual becomes character-wise to match. V-LINE once stayed on,
    /// so `d` mixed the mouse's range with whole lines: it deleted the
    /// wrong text, or overflowed on a last line with no line break.
    #[test]
    fn a_mouse_selection_in_visual_line_becomes_character_wise() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        for (source, from, to, left, register) in [
            ("abc\ndef", 1, 7, "a", "bc\ndef"),
            ("abc\ndef\n", 5, 6, "abc\ndf\n", "e"),
        ] {
            let mut editor = Editor::new(source).expect("editor");
            editor.set_keybindings(EditorKeybindings::Vim);
            editor.set_page_rows(6);
            press(&mut editor, KeyCode::Char('V'), KeyModifiers::NONE);
            let area = crate::editor::GridRect::new(0, 0, 20, 6);
            for (kind, offset) in [
                (MouseEventKind::Down(MouseButton::Left), from),
                (MouseEventKind::Drag(MouseButton::Left), to),
                (MouseEventKind::Up(MouseButton::Left), to),
            ] {
                let map = editor.screen_map(area).expect("map");
                let cell = map.cell_for_offset(ByteOffset(offset)).expect("cell");
                editor
                    .mouse_event(
                        MouseEvent {
                            kind,
                            column: cell.x,
                            row: cell.y,
                            modifiers: KeyModifiers::NONE,
                        },
                        &map,
                        HistoryMoment(0),
                    )
                    .expect("mouse");
            }
            assert_eq!(
                editor.vim_label().as_deref(),
                Some("VISUAL"),
                "{source:?}: the mode matches the selection"
            );
            press(&mut editor, KeyCode::Char('d'), KeyModifiers::NONE);
            assert_eq!(editor.source(), left, "{source:?}");
            assert_eq!(editor.vim.register, register, "{source:?}");
            assert!(!editor.vim.linewise_register, "{source:?}");
        }
    }

    /// `u` after a Visual change puts the caret where the change began,
    /// as Vim does, and so does `:undo`. Both once left it at the end of
    /// the old selection.
    #[test]
    fn a_shared_text_hands_vim_undo_and_redo_to_its_room() {
        use crate::editor::SharedStep;
        let mut editor = Editor::new("abc def").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        editor.share_history(true);
        for character in ['d', 'w'] {
            press(&mut editor, KeyCode::Char(character), KeyModifiers::NONE);
        }
        press(&mut editor, KeyCode::Char('2'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('u'), KeyModifiers::NONE);
        press(&mut editor, KeyCode::Char('r'), KeyModifiers::CONTROL);
        // The text stays as typed: the room undoes, then sends the change.
        assert_eq!(editor.source(), "def");
        assert_eq!(
            editor.take_shared_steps(),
            [SharedStep::Undo, SharedStep::Undo, SharedStep::Redo]
        );
    }

    #[test]
    fn undo_after_a_visual_change_puts_the_caret_at_its_start() {
        let mut editor = Editor::new("abc def").expect("editor");
        editor.set_keybindings(EditorKeybindings::Vim);
        for character in ['v', 'e', 'd'] {
            press(&mut editor, KeyCode::Char(character), KeyModifiers::NONE);
        }
        assert_eq!(editor.source(), " def");
        press(&mut editor, KeyCode::Char('u'), KeyModifiers::NONE);
        assert_eq!(editor.source(), "abc def");
        assert_eq!(editor.primary_selection(), Selection::caret(ByteOffset(0)));
        press(&mut editor, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(editor.source(), " def");
        for character in [':', 'u'] {
            press(&mut editor, KeyCode::Char(character), KeyModifiers::NONE);
        }
        press(&mut editor, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(editor.source(), "abc def");
        assert_eq!(editor.primary_selection(), Selection::caret(ByteOffset(0)));
    }

    /// A count of 1 before an operator is a count, so `1dG` deletes up to
    /// the first line, as `d1G` does, and not to the last line.
    #[test]
    fn a_count_of_one_before_an_operator_is_a_count() {
        let source: String = (0..10).map(|line| format!("{line}\n")).collect();
        for keys in ["1dG", "d1G"] {
            assert_eq!(
                typed(&source, 8, keys).source(),
                "5\n6\n7\n8\n9\n",
                "{keys}"
            );
        }
    }

    /// The key after `g` or a text object's `i` belongs to that prefix. A
    /// key it does not wait for cancels it: Ctrl+D does not scroll, a digit
    /// is no count, and the next `g` waits again.
    #[test]
    fn a_prefix_owns_the_key_after_it() {
        for (code, modifiers) in [
            (KeyCode::Char('d'), KeyModifiers::CONTROL),
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
            (KeyCode::Char('2'), KeyModifiers::NONE),
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::NONE),
        ] {
            let mut editor = editor();
            type_keys(&mut editor, "3jg");
            press(&mut editor, code, modifiers);
            type_keys(&mut editor, "g");
            assert_eq!(line(&editor), 3, "{code:?} moved the caret");
            assert_eq!(editor.viewport().top_row, 0, "{code:?} scrolled");
            assert_eq!(editor.vim_label().as_deref(), Some("NORMAL g"), "{code:?}");
        }
        let mut editor = typed("f(\nab\ncd\n)\n", 3, "vi");
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        type_keys(&mut editor, "(");
        assert_eq!(
            editor.primary_selection().ordered(),
            ByteOffset(3)..ByteOffset(4),
            "Ctrl+D cancelled the i, so ( selected nothing"
        );
    }

    /// Ctrl+R while an operator or a prefix waits cancels it and redoes
    /// nothing, as in Vim.
    #[test]
    fn ctrl_r_cancels_a_waiting_command_without_a_redo() {
        for keys in ["d", "2d", "g", "di"] {
            let mut editor = typed("abc\n", 0, "xu");
            type_keys(&mut editor, keys);
            press(&mut editor, KeyCode::Char('r'), KeyModifiers::CONTROL);
            assert_eq!(editor.source(), "abc\n", "{keys} then Ctrl+R");
            assert_eq!(editor.vim_label().as_deref(), Some("NORMAL"), "{keys}");
        }
    }

    /// Ctrl+U clears the `:` line, as Vim's does, and Ctrl+D leaves it.
    /// Neither scrolls the score behind it.
    #[test]
    fn the_command_line_takes_ctrl_u_and_ctrl_d() {
        let mut editor = editor();
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        type_keys(&mut editor, ":12");
        press(&mut editor, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(editor.vim_label().as_deref(), Some(":12"));
        press(&mut editor, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(editor.vim_label().as_deref(), Some(":"));
        assert_eq!(line(&editor), 3, "the caret stays");
        assert_eq!(editor.viewport().top_row, 3, "the view stays");
    }

    /// Ctrl+R on the `:` line shows why it does nothing beside the line.
    #[test]
    fn ctrl_r_on_the_command_line_shows_its_message() {
        let mut editor = editor();
        type_keys(&mut editor, ":1");
        press(&mut editor, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(
            editor.vim_label().as_deref(),
            Some(":1 \u{b7} Register insertion is not supported")
        );
        type_keys(&mut editor, "2");
        assert_eq!(editor.vim_label().as_deref(), Some(":12"));
    }

    /// The footer shows an `r` that waits for its character, with its
    /// count, as it shows a waiting operator.
    #[test]
    fn a_waiting_r_shows_in_the_label() {
        let mut editor = editor();
        type_keys(&mut editor, "r");
        assert_eq!(editor.vim_label().as_deref(), Some("NORMAL r"));
        type_keys(&mut editor, "x3r");
        assert_eq!(editor.vim_label().as_deref(), Some("NORMAL 3r"));
    }

    /// A studio chord leaves V-LINE and keeps its band for the chord. The
    /// next `y` or `d` takes the band back as whole lines, so `p` puts a
    /// line below and does not split one.
    #[test]
    fn a_line_band_left_by_a_chord_stays_linewise() {
        for (keys, put) in [("yp", "ab\nab\ncd\n"), ("dp", "cd\nab\n")] {
            let mut editor = typed("ab\ncd\n", 0, "V");
            editor.interrupt_key_mode();
            assert!(editor.vim_is_normal(), "the chord left Visual");
            type_keys(&mut editor, keys);
            assert_eq!(editor.source(), put, "{keys}");
        }
    }

    /// After a studio chord leaves V-LINE, `v` and `V` take its band as
    /// character-wise Visual, as they take any other selection.
    #[test]
    fn v_takes_a_band_left_by_a_chord_as_characters() {
        for key in ['v', 'V'] {
            let mut editor = typed("ab\ncd\nef\n", 0, "Vj");
            editor.interrupt_key_mode();
            press(&mut editor, KeyCode::Char(key), KeyModifiers::NONE);
            assert_eq!(editor.vim_label().as_deref(), Some("VISUAL"), "{key}");
        }
    }

    /// An edit that ends Visual also drops the command Visual waited on:
    /// a count, a `g`, a text object's `i` or an `r`. The next key starts
    /// a new command, so the `r` replaces nothing.
    #[test]
    fn an_edit_that_ends_visual_drops_its_waiting_command() {
        for keys in ["vl2", "vlg", "vli", "vlr"] {
            let mut editor = typed("abc\n", 0, keys);
            editor
                .dispatch(
                    super::super::Command::InsertText("x".into()),
                    HistoryMoment(0),
                    &mut super::super::MemoryClipboard::default(),
                )
                .expect("type");
            assert_eq!(editor.vim_label().as_deref(), Some("NORMAL"), "{keys}");
            type_keys(&mut editor, "z");
            assert_eq!(editor.source(), "xc\n", "{keys}");
        }
    }

    /// A remote arrow reaches the editor as a move, not as a Vim key. It
    /// ends Visual, so the next `x` deletes at the caret.
    #[test]
    fn a_move_from_outside_vim_ends_visual() {
        let mut editor = typed("abc\n", 0, "vl");
        editor
            .dispatch(
                super::super::Command::Move {
                    motion: super::super::Motion::Right,
                    extend: false,
                },
                HistoryMoment(0),
                &mut super::super::MemoryClipboard::default(),
            )
            .expect("move");
        assert_eq!(editor.vim_label().as_deref(), Some("NORMAL"));
        type_keys(&mut editor, "x");
        assert_eq!(editor.source(), "ab\n");
    }

    fn insert_text(editor: &mut Editor, text: &str) {
        let mut clipboard = super::super::MemoryClipboard::default();
        editor
            .dispatch(
                super::super::Command::InsertText(text.to_owned()),
                HistoryMoment(0),
                &mut clipboard,
            )
            .expect("insert");
    }

    /// Paragraph text objects `ip` and `ap` work linewise with `d`, `c`, `y`,
    /// `v`, counts, blank-line blocks, and trailing/leading blank lines.
    #[test]
    fn paragraph_text_objects_cover_inner_and_around_paragraphs() {
        let two = "aaa\nbbb\n\nccc\n";
        assert_eq!(typed(two, 0, "dip").source(), "\nccc\n");
        assert_eq!(typed(two, 4, "dip").source(), "\nccc\n");
        assert_eq!(typed(two, 0, "dap").source(), "ccc\n");
        let yanked = typed(two, 0, "yip");
        assert_eq!(yanked.vim_register(), Some("aaa\nbbb\n"));
        assert!(yanked.vim.linewise_register);
        let yanked_around = typed(two, 0, "yap");
        assert_eq!(yanked_around.vim_register(), Some("aaa\nbbb\n\n"));
        assert!(yanked_around.vim.linewise_register);

        // Last paragraph with no trailing blank lines includes preceding blank lines for `ap`.
        let last = "aaa\n\nbbb\nccc\n";
        assert_eq!(typed(last, 5, "dip").source(), "aaa\n\n");
        assert_eq!(typed(last, 5, "dap").source(), "aaa\n");
        // Without a trailing newline, `dap` still removes the preceding blank line cleanly.
        assert_eq!(typed("aaa\n\nbbb\nccc", 5, "dap").source(), "aaa");

        // Single paragraph without blank lines.
        assert_eq!(typed("aaa\nbbb\n", 0, "dip").source(), "");
        assert_eq!(typed("aaa\nbbb\n", 0, "dap").source(), "");

        // Blank-line blocks (including whitespace-only blank lines).
        let blanks = "aaa\n\n   \nbbb\n\nccc\n";
        assert_eq!(typed(blanks, 4, "dip").source(), "aaa\nbbb\n\nccc\n");
        assert_eq!(typed(blanks, 4, "dap").source(), "aaa\n\nccc\n");

        // Counts alternate blocks for `ip` and take paragraph+blank pairs for `ap`.
        let three = "a\n\nb\n\nc\n";
        assert_eq!(typed(three, 0, "2dip").source(), "b\n\nc\n");
        assert_eq!(typed(three, 0, "3dip").source(), "\nc\n");
        assert_eq!(typed(three, 0, "2dap").source(), "c\n");

        // `cip` keeps the first line's indent and enters Insert mode.
        let changed = typed("  aaa\n  bbb\n\nccc\n", 2, "cip");
        assert_eq!(changed.source(), "  \n\nccc\n");
        assert!(changed.vim_is_insert());
        assert_eq!(head(&changed), 2);

        // `vip` and `vap` select linewise in Visual mode and `vipip` extends.
        let vis = typed(two, 1, "vip");
        assert_eq!(vis.vim_label().as_deref(), Some("V-LINE"));
        assert_eq!(
            vis.primary_selection().ordered(),
            ByteOffset(0)..ByteOffset(8)
        );
        assert_eq!(typed(two, 1, "vipd").source(), "\nccc\n");
        assert_eq!(typed(two, 1, "vapd").source(), "ccc\n");
        assert_eq!(typed(two, 1, "vipipd").source(), "ccc\n");
    }

    /// Dot-repeat (`.`) replays deletes, changes, inserts, replaces, puts,
    /// text objects, visual edits, and count overrides as a single undo step.
    #[test]
    fn dot_repeats_the_last_vim_change() {
        // Motions and counts.
        assert_eq!(typed("one two three", 0, "dw.").source(), "three");
        assert_eq!(typed("a b c d e", 0, "2dw.").source(), "e");
        assert_eq!(typed("a\nb\nc\nd\n", 0, "dd.").source(), "c\nd\n");
        assert_eq!(typed("a\nb\nc\nd\ne\n", 0, "2dd.").source(), "e\n");
        assert_eq!(typed("a\nb\nc\nd\ne\n", 0, "dd3.").source(), "e\n");
        assert_eq!(typed("a\nb\nc\nd\ne\n", 0, "dd2..").source(), "e\n");
        assert_eq!(typed("abcdef", 0, "x.").source(), "cdef");
        assert_eq!(typed("abcdef", 0, "x3.").source(), "ef");
        assert_eq!(typed("abcdef", 3, "X.").source(), "adef");
        assert_eq!(typed("abc\ndef\n", 1, "Dj.").source(), "a\n\n");
        assert_eq!(typed("abc\ndef\n", 1, "Djl.").source(), "a\nd\n");
        assert_eq!(typed("abc\ndef\nghi\n", 0, "dG").source(), "");
        let mut dg = typed("a\nb\nc\nd\n", 4, "dG");
        assert_eq!(dg.source(), "a\nb\n");
        type_keys(&mut dg, "ggj.");
        assert_eq!(dg.source(), "a\n");

        // Paragraph and delimiter text objects.
        assert_eq!(typed("a\nb\n\nc\nd\n\ne\n", 0, "dap.").source(), "e\n");
        assert_eq!(typed("a\nb\n\nc\nd\n\ne\n", 0, "dipj.").source(), "\n\ne\n");

        // Replace and put.
        assert_eq!(typed("abcd", 0, "rXl.").source(), "XXcd");
        assert_eq!(typed("abcdef", 0, "rXl3.").source(), "XXXXef");
        assert_eq!(typed("ab\n", 0, "yyp.").source(), "ab\nab\nab\n");

        // Yank and failed commands do not overwrite the last change.
        assert_eq!(typed("a\nb\nc\n", 0, "ddyy.").source(), "c\n");
        assert_eq!(typed("a\nb\nc\n", 0, "dddi(.").source(), "c\n");

        // Change + Insert replay and atomic single-step undo.
        let mut cw = typed("foo bar baz", 0, "cw");
        insert_text(&mut cw, "qux");
        press(&mut cw, KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(cw.source(), "qux bar baz");
        type_keys(&mut cw, "w.");
        assert_eq!(cw.source(), "qux qux baz");
        assert!(cw.vim_is_normal());
        type_keys(&mut cw, "u");
        assert_eq!(
            cw.source(),
            "qux bar baz",
            "one undo reverses the dot-repeat"
        );

        // `ci"` + Insert replay.
        let mut quote = typed("s(\"bd\") s(\"sd\")", 3, "ci\"");
        insert_text(&mut quote, "hh");
        press(&mut quote, KeyCode::Esc, KeyModifiers::NONE);
        quote
            .set_selection(Selection::caret(ByteOffset(11)))
            .expect("caret inside second string");
        type_keys(&mut quote, ".");
        assert_eq!(quote.source(), "s(\"hh\") s(\"hh\")");

        // `A` and `o` + Insert replay.
        let mut append = typed("s(\"bd\")\ns(\"sd\")\n", 0, "A");
        insert_text(&mut append, ".gain(0.5)");
        press(&mut append, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut append, "j.");
        assert_eq!(
            append.source(),
            "s(\"bd\").gain(0.5)\ns(\"sd\").gain(0.5)\n"
        );

        let mut open = typed("a\n", 0, "o");
        insert_text(&mut open, "b");
        press(&mut open, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut open, ".");
        assert_eq!(open.source(), "a\nb\nb\n");

        // Visual delete and replace repeat over the same shape.
        assert_eq!(typed("abcdef", 0, "vld.").source(), "ef");
        assert_eq!(typed("a\nb\nc\nd\ne\n", 0, "Vjd.").source(), "e\n");
        assert_eq!(typed("abcdef", 0, "vlrX2l.").source(), "XXXXef");

        // Insert with Backspace replays the edit sequence cleanly.
        let mut bs = typed("aa bb", 0, "i");
        insert_text(&mut bs, "xy");
        let mut clipboard = super::super::MemoryClipboard::default();
        bs.dispatch(
            super::super::Command::DeleteBackward,
            HistoryMoment(0),
            &mut clipboard,
        )
        .expect("backspace");
        insert_text(&mut bs, "z");
        press(&mut bs, KeyCode::Esc, KeyModifiers::NONE);
        type_keys(&mut bs, "w.");
        assert_eq!(bs.source(), "xzaa xzbb");
    }

    /// `Ctrl+[` leaves Insert, Visual, or a pending command, and falls through
    /// to the studio in clean Normal mode.
    #[test]
    fn ctrl_left_bracket_escapes_active_modes_and_falls_through_in_normal() {
        let ctrl_bracket = KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL);
        let mut editor = typed("hello\n", 0, "");
        assert!(!editor.claims_key(&ctrl_bracket));
        assert!(
            !editor
                .vim_key(ctrl_bracket, HistoryMoment(0), None)
                .expect("key")
        );

        // In Insert mode, Ctrl+[ escapes to Normal.
        type_keys(&mut editor, "i");
        assert!(editor.claims_key(&ctrl_bracket));
        assert!(
            editor
                .vim_key(ctrl_bracket, HistoryMoment(0), None)
                .expect("key")
        );
        assert!(editor.vim_is_normal());
        assert!(!editor.claims_key(&ctrl_bracket));

        // In Visual mode, Ctrl+[ escapes to Normal.
        type_keys(&mut editor, "v");
        assert!(editor.claims_key(&ctrl_bracket));
        assert!(
            editor
                .vim_key(ctrl_bracket, HistoryMoment(0), None)
                .expect("key")
        );
        assert!(editor.vim_is_normal());

        // With a pending operator, Ctrl+[ cancels it.
        type_keys(&mut editor, "d");
        assert!(editor.claims_key(&ctrl_bracket));
        assert!(
            editor
                .vim_key(ctrl_bracket, HistoryMoment(0), None)
                .expect("key")
        );
        assert!(!editor.vim_has_pending_command());
    }

    #[test]
    fn capital_j_joins_lines_as_vim_does() {
        for (source, caret, keys, joined, landed) in [
            ("ab\n  cd\nef", 0, "J", "ab cd\nef", 2),
            ("ab\ncd\nef", 0, "3J", "ab cd ef", 5),
            ("ab\ncd\nef", 0, "9J", "ab cd ef", 5),
            ("ab\ncd", 0, "1J", "ab cd", 2),
            ("ab \ncd", 0, "J", "ab cd", 3),
            ("f(\n)", 0, "J", "f()", 2),
            ("ab\n\ncd", 0, "J", "ab\ncd", 1),
            ("\n  cd", 0, "J", "cd", 0),
            ("ab\n  cd", 0, "gJ", "ab  cd", 2),
            ("ab\ncd\nef\ngh", 0, "VjJ", "ab cd\nef\ngh", 2),
            ("ab\ncd\nef", 0, "vjjgJ", "abcdef", 4),
            ("ab\ncd\n", 0, "J", "ab cd\n", 2),
        ] {
            let editor = typed(source, caret, keys);
            assert_eq!(editor.source(), joined, "{keys} on {source:?}");
            assert_eq!(head(&editor), landed, "{keys} on {source:?}");
            assert!(editor.vim_is_normal(), "{keys} on {source:?}");
        }
        // The last line has nothing below to join.
        for (source, caret) in [("ab", 0), ("ab\ncd\n", 3)] {
            assert_eq!(typed(source, caret, "J").source(), source, "{source:?}");
        }
    }

    #[test]
    fn a_join_repeats_and_undoes_as_one_change() {
        let mut editor = typed("a\nb\nc\nd\ne", 0, "3J");
        assert_eq!(editor.source(), "a b c\nd\ne");
        type_keys(&mut editor, "j.");
        assert_eq!(editor.source(), "a b c\nd e");
        type_keys(&mut editor, "u");
        assert_eq!(editor.source(), "a b c\nd\ne");
        type_keys(&mut editor, "u");
        assert_eq!(editor.source(), "a\nb\nc\nd\ne");
    }

    /// Yanking a text object fills the register and leaves the caret where it
    /// started. Delete, change, and Visual mode keep their own caret rules.
    #[test]
    fn a_yank_over_a_text_object_keeps_the_caret() {
        for (source, caret, keys, register, linewise) in [
            ("aaa\nbbb\n\nccc\n", 5, "yap", "aaa\nbbb\n\n", true),
            ("aaa\nbbb\n\nccc\n", 5, "yip", "aaa\nbbb\n", true),
            ("aaa\n\nbbb\nccc\n", 10, "yap", "\nbbb\nccc\n", true),
            ("f(ab)", 3, "yi(", "ab", false),
            ("f(ab)", 3, "ya(", "(ab)", false),
            ("x \"ab\"", 4, "ya\"", " \"ab\"", false),
            ("{\n  ab\n  cd\n}", 9, "yi{", "  ab\n  cd\n", true),
        ] {
            let editor = typed(source, caret, keys);
            assert_eq!(head(&editor), caret, "{keys} in {source:?}");
            assert_eq!(
                editor.vim_register(),
                Some(register),
                "{keys} in {source:?}"
            );
            assert_eq!(
                editor.vim.linewise_register, linewise,
                "{keys} in {source:?}"
            );
        }

        // An empty text object ahead of the caret also keeps the caret.
        let empty = typed("f()", 0, "yi(");
        assert_eq!(head(&empty), 0);
        assert_eq!(empty.vim_register(), None);

        // Delete, change, and Visual yank keep their existing caret behavior.
        let deleted = typed("f(ab)", 3, "di(");
        assert_eq!(deleted.source(), "f()");
        assert_eq!(head(&deleted), 2);
        let changed = typed("f(ab)", 3, "ci(");
        assert_eq!(changed.source(), "f()");
        assert!(changed.vim_is_insert());
        assert_eq!(head(&changed), 2);
        let visual = typed("aaa\nbbb\n\nccc\n", 5, "vipy");
        assert_eq!(head(&visual), 0);
        assert_eq!(visual.vim_register(), Some("aaa\nbbb\n"));
    }
}
