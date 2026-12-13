//! The set panel lists the set's folder: its scores and, under a fold, the
//! tapes recorded from it. A score is open on the strip, or it is only a
//! file until Enter opens it. ^B docks the panel beside the editor, on the
//! side the settings choose, until ^B again. On a terminal too narrow for
//! a dock, the panel is a sheet with the same list.
//!
//! The panel reads the folder rather than a list of its own: a score is
//! in the set because its file is in the folder, and closing a tab (^W)
//! leaves the file where it is, to be opened again from here.

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::KeyCode;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
};

use super::metadata::ScoreMeta;
use super::scenes::{SceneId, SceneSet, SetFile};
use super::theme::Theme;
use rustel_runtime::product;

/// Default, minimum and maximum column widths, including the rule.
pub const SIDEBAR_WIDTH: u16 = 40;
pub const SIDEBAR_MIN_WIDTH: u16 = 24;
pub const SIDEBAR_MAX_WIDTH: u16 = 80;
/// Two clicks on the same row this close together open it.
const DOUBLE_CLICK_MS: u128 = 500;

/// One tape of the set, as the panel lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TapeRow {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// The tape being written right now.
    pub recording: bool,
    /// When it was recorded, ISO 8601 UTC from the tape's header, or its
    /// file's modification time when the header cannot be read.
    pub recorded: String,
}

/// One line of the list: a score of the folder, the sessions fold, or a
/// tape under it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetLine {
    File(usize),
    Sessions,
    Tape(usize),
}

/// A score as the panel shows it: the folder's file, and where it is on
/// the strip when it is open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileRow {
    pub name: String,
    pub path: PathBuf,
    pub open: Option<SceneId>,
    /// Its number on the strip, from one, when it is open.
    pub strip: Option<usize>,
    pub current: bool,
    pub dirty: bool,
    /// Nothing but whitespace: the open scene's text when it is open,
    /// the file's otherwise.
    pub empty: bool,
    /// What its leading comments say about it, read off the file.
    pub meta: ScoreMeta,
    /// When it was last saved, as the details block shows it. Read with
    /// the folder, not on each redraw: a stat per redraw is invisible on
    /// local disk and slow on a synced or network folder, where it lands
    /// on every search keypress.
    pub saved: Option<String>,
}

/// How many rows the details block at the panel's foot holds. Longer
/// detail is cut, with a count of what did not fit.
const DETAIL_ROWS: usize = 6;

/// A shared room a scene is in, as the details block shows it: the
/// platform and how the connection stands, the link the others join by,
/// and everyone in it with their colour.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomDetails {
    /// `<server> · connected · pane 1`.
    pub summary: String,
    pub link: String,
    pub people: Vec<RoomPerson>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoomPerson {
    pub name: String,
    pub colour: ratatui::style::Color,
    /// This Studio's own person.
    pub you: bool,
}

/// The `/` filter: what it holds, and whether the box still has the
/// keyboard. While it stands, the list hides the scores it does not
/// answer. The sessions fold and the tapes under it are not filtered:
/// the question is about scores.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Search {
    /// What the player typed.
    pub query: String,
    /// The box has the keyboard. Enter, or a move, leaves the filter
    /// standing and gives the rows back. Esc drops it whole.
    pub typing: bool,
}

#[derive(Clone, Debug)]
pub struct SetPanel {
    /// The set's name: its folder's.
    pub set_name: String,
    pub files: Vec<FileRow>,
    /// The set's tapes, newest first.
    pub tapes: Vec<TapeRow>,
    pub lines: Vec<SetLine>,
    pub selected: usize,
    /// The tapes sit under a fold, shut until opened.
    pub sessions_open: bool,
    /// A delete waiting for its second press, by line - one press asks,
    /// the next confirms, anything else calls it off.
    pub deleting: Option<usize>,
    /// The score that could not be saved while the set was asked to go.
    /// Enter retries, Del leaves without it, Esc keeps the set.
    pub unsaved: Option<String>,
    /// What the last verb refused, shown under the list.
    pub error: Option<String>,
    /// The `/` filter, while one stands.
    pub search: Option<Search>,
    /// Whether the search box is in Vim's Insert mode, the way every
    /// text surface keeps its own word for it.
    pub vim_insert: bool,
    /// The last click, for the second of a double click.
    last_click: Option<(usize, Instant)>,
    /// Lines scrolled past the top, so the selection stays in view with a
    /// margin of lines around it; see [`super::scroll`].
    pub scroll: usize,
    /// The selection was last put there by a click. Until a key or the wheel
    /// moves it the list scrolls only to keep it on screen, so the line
    /// clicked stays under the pointer for the second click of a double.
    pub hold_scroll: bool,
    /// Docked at the right of the editor rather than the left: the rule
    /// is on the panel's left edge then.
    pub on_right: bool,
    /// Preferred width, retained even when the terminal cannot fit it.
    pub width: u16,
}

impl SetPanel {
    /// The panel over `set`, opened on its current scene, its tapes read
    /// from `sessions`; `recording` is the tape being written, when one is.
    pub fn open(set: &SceneSet, sessions: &Path, recording: Option<&Path>) -> Self {
        let mut panel = Self {
            set_name: set.name(),
            files: Vec::new(),
            tapes: Vec::new(),
            lines: Vec::new(),
            selected: 0,
            sessions_open: false,
            deleting: None,
            unsaved: None,
            error: None,
            search: None,
            vim_insert: false,
            last_click: None,
            hold_scroll: false,
            scroll: 0,
            on_right: false,
            width: SIDEBAR_WIDTH,
        };
        panel.refresh(set, sessions, recording, None);
        panel
    }

    /// Resize in four-column steps, like a visuals column.
    pub fn resize(&mut self, grow: bool) -> bool {
        let next = if grow {
            self.width.saturating_add(4)
        } else {
            self.width.saturating_sub(4)
        }
        .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        let changed = self.width != next;
        self.width = next;
        changed
    }

    /// Read the folders again, keeping the selection on `keep` - a file
    /// or a tape - or on the current scene.
    pub fn refresh(
        &mut self,
        set: &SceneSet,
        sessions: &Path,
        recording: Option<&Path>,
        keep: Option<&Path>,
    ) {
        self.set_name = set.name();
        let current = set.current().id;
        let files: Vec<FileRow> = set
            .folder_files()
            .into_iter()
            .map(|file: SetFile| {
                let scene = file.open.and_then(|id| set.get(id));
                FileRow {
                    strip: file
                        .open
                        .and_then(|id| set.scores().position(|scene| scene.id == id))
                        .map(|index| index + 1),
                    current: file.open == Some(current),
                    dirty: scene.is_some_and(|scene| scene.dirty),
                    empty: scene
                        .map_or_else(|| blank_on_disk(&file.path), |scene| scene.is_blank()),
                    name: file.name,
                    path: file.path.clone(),
                    meta: ScoreMeta::read(&file.path),

                    saved: saved_at(&file.path),
                    open: file.open,
                }
            })
            .collect();
        let tapes = scan_tapes(sessions, recording);
        let wanted = keep.and_then(|path| {
            files
                .iter()
                .position(|file| file.path == path)
                .map(SetLine::File)
                .or_else(|| {
                    tapes
                        .iter()
                        .position(|tape| tape.path == path)
                        .map(SetLine::Tape)
                })
        });
        if matches!(wanted, Some(SetLine::Tape(_))) {
            self.sessions_open = true;
        }
        let wanted = wanted.or_else(|| {
            files
                .iter()
                .position(|file| file.current)
                .map(SetLine::File)
        });
        self.files = files;
        self.tapes = tapes;
        self.rebuild();
        self.selected = wanted
            .and_then(|line| self.lines.iter().position(|candidate| *candidate == line))
            .unwrap_or(0)
            .min(self.lines.len().saturating_sub(1));
        self.deleting = None;
        self.unsaved = None;
    }

    /// Where the cursor goes after a row is deleted: the row that took
    /// its place - the next tape, or the last one when the end went -
    /// rather than the top of the list, which is nowhere near what was
    /// being worked on.
    pub fn select_after_delete(&mut self, gone: SetLine) {
        let same_or_last = |index: usize, count: usize| (count > 0).then(|| index.min(count - 1));
        let wanted = match gone {
            SetLine::Tape(index) => same_or_last(index, self.tapes.len())
                .map(SetLine::Tape)
                .unwrap_or(SetLine::Sessions),
            SetLine::File(index) => same_or_last(index, self.files.len())
                .map(SetLine::File)
                .unwrap_or(SetLine::Sessions),
            SetLine::Sessions => SetLine::Sessions,
        };
        self.selected = self
            .lines
            .iter()
            .position(|line| *line == wanted)
            .unwrap_or(0);
    }

    /// What changes without the folder changing: which scene is on
    /// screen, which are edited. Cheap enough for every frame.
    pub fn sync_marks(&mut self, set: &SceneSet) {
        let current = set.current().id;
        for file in &mut self.files {
            let scene = file.open.and_then(|id| set.get(id));
            file.current = file.open == Some(current);
            file.dirty = scene.is_some_and(|scene| scene.dirty);
            if let Some(scene) = scene {
                file.empty = scene.is_blank();
            }
        }
    }

    /// The lines: the scores the filter still shows - all of them when
    /// no filter stands - then the fold and, open, the tapes under it.
    /// The fold and the tapes are never filtered: the question is about
    /// scores.
    fn rebuild(&mut self) {
        let query = self
            .search
            .as_ref()
            .map(|search| search.query.as_str())
            .filter(|query| !query.is_empty());
        let mut lines: Vec<SetLine> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| query.is_none_or(|query| score_answers(file, query)))
            .map(|(index, _)| SetLine::File(index))
            .collect();
        lines.push(SetLine::Sessions);
        if self.sessions_open {
            lines.extend((0..self.tapes.len()).map(SetLine::Tape));
        }
        self.lines = lines;
        self.selected = self.selected.min(self.lines.len().saturating_sub(1));
        // A delete is armed by line, and the line can name another row now.
        self.deleting = None;
    }

    pub fn move_by(&mut self, delta: isize) {
        let count = self.lines.len();
        if count == 0 {
            return;
        }
        self.selected = ((self.selected as isize + delta).rem_euclid(count as isize)) as usize;
        self.deleting = None;
        self.unsaved = None;
        self.error = None;
        self.hold_scroll = false;
    }

    /// Move without wrapping: what the wheel and the page keys do.
    pub fn step(&mut self, delta: isize) {
        let count = self.lines.len();
        if count == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, count as isize - 1) as usize;
        self.deleting = None;
        self.unsaved = None;
        self.error = None;
        self.hold_scroll = false;
    }

    pub fn selected_line(&self) -> Option<SetLine> {
        self.lines.get(self.selected).copied()
    }

    /// The score on the chosen line, if it is one.
    pub fn selected_file(&self) -> Option<&FileRow> {
        match self.selected_line()? {
            SetLine::File(index) => self.files.get(index),
            _ => None,
        }
    }

    /// The tape on the chosen line, if it is one.
    pub fn selected_tape(&self) -> Option<&TapeRow> {
        match self.selected_line()? {
            SetLine::Tape(index) => self.tapes.get(index),
            _ => None,
        }
    }

    /// The selected line's details, as the panel's foot shows them: one
    /// row each. A score's name, its language and where it stands on the
    /// strip, what its
    /// leading comments say about it, and when the file was last saved;
    /// a tape's name and recording time; the sessions fold's count. The
    /// block follows the selection with no key of its own.
    pub fn detail_rows(&self) -> Vec<String> {
        match self.selected_line() {
            Some(SetLine::File(index)) => self
                .files
                .get(index)
                .map(|file| {
                    let mut rows = vec![file.name.clone()];
                    let language = crate::scenes::scene_language(&file.path).unwrap_or_default();
                    let mut state = match file.strip {
                        Some(strip) => format!("{} · open · strip {strip}", language.extension()),
                        None => format!("{} · not open", language.extension()),
                    };
                    if file.current {
                        state.push_str(" · on screen");
                    }
                    if file.empty {
                        state.push_str(" · empty");
                    }
                    if file.dirty {
                        state.push_str(" · unsaved");
                    }
                    rows.push(state);
                    rows.extend(
                        file.meta
                            .fields()
                            .iter()
                            .map(|(key, value)| format!("@{key} {value}").trim_end().to_owned()),
                    );
                    if let Some(saved) = &file.saved {
                        rows.push(format!("saved {saved}"));
                    }
                    rows
                })
                .unwrap_or_default(),
            Some(SetLine::Tape(index)) => self
                .tapes
                .get(index)
                .map(|tape| {
                    let note = if tape.recording {
                        "recording".to_owned()
                    } else {
                        size_label(tape.bytes)
                    };
                    vec![
                        tape_label(&tape.name),
                        format!("recorded {} · {note}", tape.recorded),
                    ]
                })
                .unwrap_or_default(),
            Some(SetLine::Sessions) => vec![format!("{} tapes", self.tapes.len())],
            None => Vec::new(),
        }
    }

    /// The details as the foot has room for: the first rows, then a
    /// count of the rest when the block cannot hold them all.
    pub fn foot_detail_rows(&self) -> Vec<String> {
        let rows = self.detail_rows();
        if rows.len() <= DETAIL_ROWS {
            return rows;
        }
        let more = rows.len() - (DETAIL_ROWS - 1);
        let mut held = rows[..DETAIL_ROWS - 1].to_vec();
        held.push(format!("+{more} more"));
        held
    }

    /// Whether the search box holds the keyboard: the box typing, or the
    /// panel's Insert mode over it in vim.
    pub fn search_typing(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.typing || self.vim_insert)
    }

    /// `/` opens the search box, which takes the keyboard and reads the
    /// query into the list as it grows.
    pub fn open_search(&mut self) {
        self.search = Some(Search {
            query: String::new(),
            typing: true,
        });
    }

    /// Backspace over a filter standing: the box takes the keyboard back
    /// and the key deletes from the query, as it does while typing - the
    /// one key that must never reach the files under the panel.
    pub fn resume_search(&mut self) {
        if let Some(search) = self.search.as_mut() {
            search.typing = true;
            search.query.pop();
        }
        self.error = None;
        self.refilter();
    }

    /// The list, read against the filter again: the query changed.
    pub fn refilter(&mut self) {
        self.rebuild();
    }

    /// The search box's keys, while it holds the keyboard. Every letter
    /// builds the query, and the list hides what does not answer as the
    /// query grows. Enter leaves the filter standing and moves the
    /// selection to the first score it kept. Up and Down leave it
    /// standing and move. Esc drops the filter whole, and the list is
    /// the folder's again. Each stand-down closes the box's Vim Insert
    /// with it. Anything else is the box's silence.
    pub fn search_key(&mut self, code: KeyCode) {
        let mut refilter = false;
        match code {
            KeyCode::Char(character) if !character.is_control() => {
                if let Some(search) = self.search.as_mut() {
                    search.query.push(character);
                    self.error = None;
                    refilter = true;
                }
            }
            KeyCode::Backspace | KeyCode::Delete => {
                if let Some(search) = self.search.as_mut() {
                    search.query.pop();
                    self.error = None;
                    refilter = true;
                }
            }
            KeyCode::Enter => {
                if let Some(search) = self.search.as_mut() {
                    search.typing = false;
                }
                self.vim_insert = false;
                // Enter reads as "go there": the cursor lands on the
                // first score the filter kept.
                if let Some(first) = self
                    .lines
                    .iter()
                    .position(|line| matches!(line, SetLine::File(_)))
                {
                    self.selected = first;
                }
            }
            KeyCode::Up | KeyCode::Down => {
                if let Some(search) = self.search.as_mut() {
                    search.typing = false;
                }
                self.vim_insert = false;
                self.move_by(if code == KeyCode::Up { -1 } else { 1 });
            }
            KeyCode::Esc => {
                self.search = None;
                self.vim_insert = false;
                refilter = true;
            }
            _ => {}
        }
        if refilter {
            self.rebuild();
        }
    }

    /// Open or shut the fold the tapes sit under.
    pub fn toggle_sessions(&mut self) {
        self.sessions_open = !self.sessions_open;
        self.rebuild();
        if !self.sessions_open
            && let Some(fold) = self
                .lines
                .iter()
                .position(|line| *line == SetLine::Sessions)
        {
            self.selected = self.selected.min(fold);
        }
        self.deleting = None;
        self.unsaved = None;
        self.error = None;
    }

    /// A click on a line chooses it; a second click on the same line
    /// within half a second is the double click that opens it. Returns
    /// whether this was the second.
    pub fn click(&mut self, line: usize, now: Instant) -> bool {
        let double = self.last_click.is_some_and(|(last, at)| {
            last == line && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
        });
        self.selected = line.min(self.lines.len().saturating_sub(1));
        self.deleting = None;
        self.unsaved = None;
        self.error = None;
        self.last_click = if double { None } else { Some((line, now)) };
        self.hold_scroll = true;
        double
    }

    /// Keep the selection inside a list this tall, with a margin of lines
    /// around it when a key or the wheel put it there.
    pub fn ensure_visible(&mut self, height: u16) {
        let height = usize::from(height.max(1));
        // A click keeps no margin and does not pull the list in from its end
        // either: folding the tapes by click must not move the lines under
        // the pointer.
        let (margin, total) = if self.hold_scroll {
            (0, usize::MAX)
        } else {
            (super::scroll::margin(height), self.lines.len())
        };
        self.scroll = super::scroll::follow(self.scroll, self.selected, height, total, margin);
    }

    /// The panel's docked place: the sidebar, when the layout gave it one.
    /// The rows are the title, the list, the details block under its own
    /// rule, the error line and two hint rows; the column on the editor's
    /// side is the rule between the two.
    pub fn docked_parts(sidebar: Rect, on_right: bool) -> Option<DockedParts> {
        if sidebar.is_empty() || sidebar.height < 5 || sidebar.width < 8 {
            return None;
        }
        let inner_width = sidebar.width.saturating_sub(2);
        let inner_x = if on_right {
            sidebar.x + 2
        } else {
            sidebar.x + 1
        };
        let title = Rect::new(inner_x, sidebar.y, inner_width, 1);
        let hints = 2u16.min(sidebar.height.saturating_sub(3));
        // Between the list and the error line, the details block takes
        // what it can: the list keeps one row, the block caps at a rule
        // plus DETAIL_ROWS, and a short panel drops the block first - a
        // rule over nothing is not a block.
        let flex = sidebar
            .height
            .saturating_sub(1)
            .saturating_sub(1)
            .saturating_sub(hints);
        let details = u16::try_from(DETAIL_ROWS)
            .expect("the cap is small")
            .saturating_add(1)
            .min(flex.saturating_sub(1));
        let details = u16::from(details > 1) * details;
        let list_height = flex - details;
        let list = Rect::new(inner_x, sidebar.y + 1, inner_width, list_height);
        let details = Rect::new(inner_x, list.bottom(), inner_width, details);
        let error = Rect::new(inner_x, details.bottom(), inner_width, 1);
        let hint = Rect::new(inner_x, error.bottom(), inner_width, hints);
        let rule_x = if on_right {
            sidebar.x
        } else {
            sidebar.right().saturating_sub(1)
        };
        let rule = Rect::new(rule_x, sidebar.y, 1, sidebar.height);
        Some(DockedParts {
            title,
            list,
            details,
            error,
            hint,
            rule,
        })
    }

    /// The sheet form's place: bottom-right like the other sheets, a row
    /// per line up to a screenful, the details block under the list.
    pub fn sheet_geometry(&self, available: Rect) -> Option<(Rect, Rect)> {
        let rows = (self.lines.len() as u16).clamp(1, 16);
        // Title, the list, the details block under its own rule, an error
        // line, two hint lines, borders.
        let height = rows + 7 + u16::try_from(DETAIL_ROWS).expect("the cap is small");
        let width = self
            .width
            .saturating_add(4)
            .min(available.width.saturating_sub(2));
        if width < SIDEBAR_MIN_WIDTH || available.height < height + 1 {
            return None;
        }
        let area = Rect::new(
            available.right().saturating_sub(width + 1),
            available.bottom().saturating_sub(height + 1),
            width,
            height,
        );
        let list = Rect::new(area.x + 2, area.y + 2, area.width.saturating_sub(4), rows);
        Some((area, list))
    }

    /// Where the list is drawn: in the sidebar when the layout has one,
    /// else in the sheet.
    pub fn list_area(&self, sidebar: Rect, available: Rect) -> Option<Rect> {
        match Self::docked_parts(sidebar, self.on_right) {
            Some(parts) => Some(parts.list),
            None => self.sheet_geometry(available).map(|(_, list)| list),
        }
    }

    /// The line under a point of the list, if any.
    pub fn row_at(&self, sidebar: Rect, available: Rect, x: u16, y: u16) -> Option<usize> {
        let list = self.list_area(sidebar, available)?;
        if x < list.x || x >= list.right() || y < list.y || y >= list.bottom() {
            return None;
        }
        let index = self.scroll + usize::from(y - list.y);
        (index < self.lines.len()).then_some(index)
    }

    /// Whether the point is over the panel at all.
    pub fn contains(&self, sidebar: Rect, available: Rect, x: u16, y: u16) -> bool {
        match Self::docked_parts(sidebar, self.on_right) {
            Some(_) => sidebar.contains((x, y).into()),
            None => self
                .sheet_geometry(available)
                .is_some_and(|(area, _)| area.contains((x, y).into())),
        }
    }
}

/// The docked panel's rows.
#[derive(Clone, Copy, Debug)]
pub struct DockedParts {
    pub title: Rect,
    pub list: Rect,
    pub details: Rect,
    pub error: Rect,
    pub hint: Rect,
    pub rule: Rect,
}

/// The tapes in a set's sessions folder, newest first by when each says
/// it was recorded.
pub fn scan_tapes(directory: &Path, recording: Option<&Path>) -> Vec<TapeRow> {
    let mut tapes: Vec<TapeRow> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .ends_with(product::SESSION_FILE_SUFFIX)
                })
        })
        .map(|path| {
            let name = super::scenes::replay_name(&path);
            let recorded = recorded_at(&path)
                .or_else(|| modified_at(&path))
                .unwrap_or_default();
            TapeRow {
                recorded,
                bytes: std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0),
                recording: recording.is_some_and(|current| current == path),
                name,
                path,
            }
        })
        .collect();
    tapes.sort_by(|a, b| b.recorded.cmp(&a.recorded).then(b.name.cmp(&a.name)));
    tapes
}

/// When a tape says it was recorded: the `recorded` field of its first
/// line, which every tape rustel writes begins with.
fn recorded_at(path: &Path) -> Option<String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(file).read_line(&mut first).ok()?;
    let header: serde_json::Value = serde_json::from_str(first.trim()).ok()?;
    header
        .get("recorded")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// When a tape was last written, in UTC like the header, so a tape whose
/// header cannot be read still sorts among the rest. Its name holds local
/// time and would not compare with them.
fn modified_at(path: &Path) -> Option<String> {
    modified_seconds(path).map(rustel_runtime::session_log::iso8601_utc)
}

/// Shorten only generated timestamp names, leaving user names untouched.
fn tape_label(name: &str) -> String {
    let Some(stamp) = name.get(..19) else {
        return name.to_owned();
    };
    let bytes = stamp.as_bytes();
    if !bytes.iter().enumerate().all(|(i, byte)| match i {
        4 | 7 | 13 | 16 => *byte == b'-',
        10 => *byte == b'T',
        _ => byte.is_ascii_digit(),
    }) {
        return name.to_owned();
    }
    let suffix = &name[19..];
    if !suffix.is_empty()
        && !suffix
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return name.to_owned();
    }
    match readable_stamp(stamp) {
        Some(readable) if suffix.is_empty() => readable,
        Some(readable) => format!("{readable}{suffix}"),
        None => name.to_owned(),
    }
}

/// A dashed timestamp, `2026-09-24T03-15-30`, as it reads beside the
/// list: `Sep 24 03:15:30`. None when the month is not a month.
fn readable_stamp(stamp: &str) -> Option<String> {
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = stamp[5..7].parse::<usize>().unwrap_or(0);
    let month = month.checked_sub(1).and_then(|number| months.get(number))?;
    Some(format!(
        "{month} {} {}",
        &stamp[8..10],
        stamp[11..].replace('-', ":")
    ))
}

/// Whether a score file holds nothing but whitespace. A file too big to
/// be blank by any honest measure is not read.
fn blank_on_disk(path: &Path) -> bool {
    const LARGEST_BLANK: u64 = 4096;
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() == 0 => true,
        Ok(metadata) if metadata.len() <= LARGEST_BLANK => {
            std::fs::read_to_string(path).is_ok_and(|text| text.chars().all(char::is_whitespace))
        }
        _ => false,
    }
}

/// When the file was last saved, read off its mtime when the panel
/// reads the folder: `Sep 24 03:15:30`. None when the file cannot be asked.
fn saved_at(path: &Path) -> Option<String> {
    readable_stamp(&rustel_runtime::session_log::dashed_timestamp(
        modified_seconds(path)?,
    ))
}

/// The file's mtime in Unix seconds. None when the file cannot be asked.
fn modified_seconds(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs() as i64,
    )
}

/// Whether a score's row answers the filter: its name, or any value its
/// leading `@` fields carry.
fn score_answers(file: &FileRow, query: &str) -> bool {
    let aliases: Vec<String> = file
        .meta
        .fields()
        .iter()
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty())
        .collect();
    super::fuzzy::score(query, &file.name, &aliases, "").is_some()
}

/// Clip by terminal columns so a wide custom name cannot displace its size.
fn fit_tape_label(name: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let clipped = name.width() > width;
    let room = width.saturating_sub(usize::from(clipped));
    let mut result = String::new();
    let mut used = 0;
    for glyph in name.graphemes(true) {
        let columns = glyph.width();
        if used + columns > room {
            break;
        }
        result.push_str(glyph);
        used += columns;
    }
    if clipped && width > 0 {
        result.push('…');
        used += 1;
    }
    result.extend(std::iter::repeat_n(' ', width.saturating_sub(used)));
    result
}

fn size_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// A room's details under the rule: its summary and link, then one row a
/// person with a dot in their colour, the last row counting who did not fit.
fn draw_room(buffer: &mut Buffer, details: Rect, room: &RoomDetails, theme: &Theme) {
    let width = usize::from(details.width);
    let rows = usize::from(details.height).saturating_sub(1);
    let muted = Style::default().fg(theme.muted);
    let mut lines: Vec<(Option<ratatui::style::Color>, String, Style)> = vec![
        (
            None,
            room.summary.clone(),
            Style::default().fg(theme.foreground),
        ),
        (None, room.link.clone(), muted),
    ];
    let room_for_people = rows.saturating_sub(lines.len());
    let shown = if room.people.len() > room_for_people {
        room_for_people.saturating_sub(1)
    } else {
        room.people.len()
    };
    for person in room.people.iter().take(shown) {
        let name = if person.you {
            format!("{} (you)", person.name)
        } else {
            person.name.clone()
        };
        lines.push((
            Some(person.colour),
            name,
            Style::default().fg(theme.foreground),
        ));
    }
    if shown < room.people.len() {
        lines.push((None, format!("+{} more", room.people.len() - shown), muted));
    }
    for (row, (dot, text, style)) in lines.into_iter().take(rows).enumerate() {
        let y = details.y + 1 + row as u16;
        match dot {
            Some(colour) => {
                buffer.set_stringn(details.x, y, "●", 1, Style::default().fg(colour));
                buffer.set_stringn(details.x + 2, y, &text, width.saturating_sub(2), style);
            }
            None => {
                buffer.set_stringn(details.x, y, &text, width, style);
            }
        }
    }
}

pub struct SetPanelView<'a> {
    pub panel: &'a SetPanel,
    pub theme: &'a Theme,
    /// The sidebar the layout gave the panel; empty for the sheet form.
    pub sidebar: Rect,
    /// The panel docks at the right of the editor.
    pub on_right: bool,
    pub focused: bool,
    pub keybinds: &'a super::keybinds::Keybinds,
    /// Whether the studio's caret is lit this frame: the search box's
    /// caret blinks in step with it, and a query with no match blinks
    /// with it too, so the panel moves the way the rest of the studio
    /// does.
    pub caret_lit: bool,
    /// The room the selected score is in, which its details show.
    pub room: Option<&'a RoomDetails>,
}

impl ratatui::widgets::Widget for SetPanelView<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let theme = self.theme;
        let bold = Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD);
        let (title, list, details, error, hint) =
            match SetPanel::docked_parts(self.sidebar, self.on_right) {
                Some(parts) => {
                    // Docked, the panel stands on the theme's own ground, so a
                    // theme's picture runs under it at the interface opacity
                    // as it does under the header; the sheet form is a sheet.
                    super::view::clear_surface(
                        buffer,
                        self.sidebar,
                        Style::default().bg(theme.background).fg(theme.foreground),
                    );
                    let rule = Style::default().fg(theme.rule);
                    for y in parts.rule.y..parts.rule.bottom() {
                        buffer.set_stringn(parts.rule.x, y, "│", 1, rule);
                    }
                    (
                        parts.title,
                        parts.list,
                        parts.details,
                        parts.error,
                        parts.hint,
                    )
                }
                None => {
                    let Some((sheet, list)) = self.panel.sheet_geometry(area) else {
                        return;
                    };
                    super::view::draw_sheet(buffer, sheet, theme);
                    let title = Rect::new(sheet.x + 2, sheet.y, sheet.width.saturating_sub(4), 1);
                    let details = Rect::new(
                        list.x,
                        list.bottom(),
                        list.width,
                        u16::try_from(DETAIL_ROWS)
                            .expect("the cap is small")
                            .saturating_add(1),
                    );
                    let error = Rect::new(list.x, details.bottom(), list.width, 1);
                    let hint = Rect::new(list.x, error.bottom(), list.width, 2);
                    (title, list, details, error, hint)
                }
            };
        let name = format!(" {} ", self.panel.set_name);
        buffer.set_stringn(
            title.x,
            title.y,
            &name,
            usize::from(title.width),
            if self.focused {
                bold
            } else {
                bold.remove_modifier(Modifier::BOLD)
            },
        );
        let width = usize::from(list.width);
        for (offset, line) in self
            .panel
            .lines
            .iter()
            .skip(self.panel.scroll)
            .take(usize::from(list.height))
            .enumerate()
        {
            let index = self.panel.scroll + offset;
            let selected = index == self.panel.selected;
            let y = list.y + offset as u16;
            // Every row's first cell is the selection marker, shown while
            // the panel has the keyboard.
            let marker = if selected && self.focused {
                crate::terminal::symbol("▸")
            } else {
                " "
            };
            let (text, base) = match line {
                SetLine::File(file) => {
                    let Some(file) = self.panel.files.get(*file) else {
                        continue;
                    };
                    let number = match file.strip {
                        Some(number) => format!("{number:>2}"),
                        None => " ·".to_owned(),
                    };
                    let notes = if file.dirty { " ●" } else { "" };
                    let room = width.saturating_sub(5 + notes.chars().count());
                    let name: String = file.name.chars().take(room).collect();
                    let style = if file.current {
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else if file.open.is_some() {
                        Style::default().fg(theme.foreground)
                    } else {
                        Style::default().fg(theme.muted)
                    };
                    (format!("{marker}{number} {name}{notes}"), style)
                }
                SetLine::Sessions => {
                    let fold = if self.panel.sessions_open {
                        crate::terminal::symbol("▾")
                    } else {
                        crate::terminal::symbol("▸")
                    };
                    (
                        format!("{marker}{fold} sessions ({})", self.panel.tapes.len()),
                        Style::default().fg(theme.foreground),
                    )
                }
                SetLine::Tape(tape) => {
                    let Some(tape) = self.panel.tapes.get(*tape) else {
                        continue;
                    };
                    let note = if tape.recording {
                        "● rec".to_owned()
                    } else {
                        size_label(tape.bytes)
                    };
                    let room = width.saturating_sub(5 + note.chars().count());
                    let name = fit_tape_label(&tape_label(&tape.name), room);
                    let style = if tape.recording {
                        Style::default().fg(theme.error)
                    } else {
                        Style::default().fg(theme.muted)
                    };
                    (format!("{marker}   {name} {note}"), style)
                }
            };
            let style = if selected {
                Style::default()
                    .fg(theme.selection_text)
                    .bg(theme.selection)
                    .add_modifier(Modifier::BOLD)
            } else {
                base
            };
            let padded = format!("{text:<width$}");
            buffer.set_stringn(list.x, y, &padded, width, style);
        }
        // The selected line's details, standing at the foot the way a
        // file manager's pane does: the block follows the selection,
        // with no key of its own. A rule heads the block, the first
        // row under it names the thing, the rest is what the panel
        // knows about it.
        if !details.is_empty() {
            let rule = "─".repeat(usize::from(details.width));
            buffer.set_stringn(
                details.x,
                details.y,
                &rule,
                usize::from(details.width),
                Style::default().fg(theme.rule),
            );
        }
        if let Some(room) = self.room {
            draw_room(buffer, details, room, theme);
        }
        for (row, text) in self
            .panel
            .foot_detail_rows()
            .iter()
            .take(usize::from(details.height).saturating_sub(1))
            .enumerate()
            .filter(|_| self.room.is_none())
        {
            buffer.set_stringn(
                details.x,
                details.y + 1 + row as u16,
                text,
                usize::from(details.width),
                Style::default().fg(if row == 0 {
                    theme.foreground
                } else {
                    theme.muted
                }),
            );
        }
        if let Some(message) = &self.panel.error {
            buffer.set_stringn(
                error.x,
                error.y,
                message,
                usize::from(error.width),
                Style::default().fg(theme.error),
            );
        } else if let Some(name) = &self.panel.unsaved {
            buffer.set_stringn(
                error.x,
                error.y,
                format!("could not save {name}"),
                usize::from(error.width),
                Style::default().fg(theme.error),
            );
        } else if let Some(line) = self
            .panel
            .deleting
            .and_then(|index| self.panel.lines.get(index))
        {
            let what = match line {
                SetLine::File(file) => self.panel.files.get(*file).map(|file| file.name.clone()),
                SetLine::Tape(tape) => self.panel.tapes.get(*tape).map(|tape| tape.name.clone()),
                SetLine::Sessions => None,
            };
            if let Some(what) = what {
                buffer.set_stringn(
                    error.x,
                    error.y,
                    format!("delete {what}? Enter deletes · Esc keeps"),
                    usize::from(error.width),
                    Style::default().fg(theme.error),
                );
            }
        } else if let Some(search) = &self.panel.search {
            // The search row, in the reference panel's look: what the
            // filter holds, with a caret while it types the way the
            // picker's field does. A query with no match says so in the
            // find bar's words, and blinks with the studio's caret, so a
            // forgotten filter is not mistaken for an empty folder.
            use unicode_width::UnicodeWidthStr;
            let answers = self
                .panel
                .lines
                .iter()
                .any(|line| matches!(line, SetLine::File(_)));
            let row = if answers {
                format!("search: {}", search.query)
            } else {
                format!("search: {} · no match", search.query)
            };
            let caret = "search: ".len() + search.query.width();
            let room = usize::from(error.width);
            buffer.set_stringn(
                error.x,
                error.y,
                &row,
                room,
                Style::default().fg(if answers {
                    theme.foreground
                } else if self.caret_lit {
                    theme.error
                } else {
                    theme.muted
                }),
            );
            if self.panel.search_typing() && caret < room {
                // The caret as a reversed cell, over the character it
                // stands before - or the space after the text, as the
                // picker's field draws it.
                buffer.set_style(
                    Rect::new(error.x + caret as u16, error.y, 1, 1),
                    Style::default().add_modifier(Modifier::REVERSED),
                );
            }
        }
        if self.panel.error.is_none()
            && self.panel.deleting.is_none()
            && self.panel.unsaved.is_none()
            && self.panel.search.is_none()
            && let Some(tape) = self.panel.selected_tape()
        {
            let recorded = tape.recorded.replace('T', " ");
            let recorded = recorded
                .strip_suffix('Z')
                .map_or_else(|| recorded.clone(), |stamp| format!("{stamp} UTC"));
            buffer.set_stringn(
                error.x,
                error.y,
                recorded,
                usize::from(error.width),
                Style::default().fg(theme.muted),
            );
        }
        use super::keybinds::BindAction;
        let rename = self.keybinds.hint(BindAction::RenameFile);
        let reveal = self.keybinds.hint(BindAction::ShowFile);
        let rename_hint = format!("{rename} rename · Enter open");
        let reveal_hint = format!("{reveal} reveal · Del delete · +/- size");
        let live_tape_hint = format!("{reveal} reveal · n new first");
        let folder_hint = format!("{reveal} reveal · +/- size");
        let hints = if self.panel.search_typing() {
            if self.panel.vim_insert {
                ["Enter keeps the filter", "Esc leaves insert"]
            } else {
                ["Enter keeps the filter", "Esc clears the filter"]
            }
        } else if self.panel.unsaved.is_some() {
            ["Enter retry · Del leave", "Esc keep the set"]
        } else if let Some(tape) = self.panel.selected_tape() {
            [
                rename_hint.as_str(),
                if tape.recording {
                    live_tape_hint.as_str()
                } else {
                    reveal_hint.as_str()
                },
            ]
        } else if self.panel.selected_file().is_some() {
            ["Enter · 1-9 open · / filter · n new", reveal_hint.as_str()]
        } else {
            [
                "←/→ fold · 1-9 open · / filter · n new",
                folder_hint.as_str(),
            ]
        };
        for (row, text) in hints.iter().enumerate().take(usize::from(hint.height)) {
            super::view::draw_hint_line(
                buffer,
                hint,
                hint.y + row as u16,
                text.split(super::view::HINT_GAP),
                theme,
            );
        }
    }
}

#[cfg(test)]
mod selection_tests {
    //! The selected row's marker and the new-session hint, as drawn.

    use super::tests::{rendered_rows, set_in};
    use super::*;

    const AREA: Rect = Rect::new(0, 0, SIDEBAR_WIDTH, 20);

    /// A panel over a set of three scores and one tape.
    fn panel_with_a_tape(directory: &Path) -> SetPanel {
        let set = set_in(directory);
        let sessions = set.sessions_directory();
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("session-2026-09-24T03-15-30.rustel-session"),
            "{\"recorded\":\"2026-09-24T03:15:30Z\"}\n",
        )
        .unwrap();
        SetPanel::open(&set, &sessions, None)
    }

    /// The list's first cell on the row that shows `label`.
    fn marker(panel: &SetPanel, focused: bool, label: &str) -> char {
        let first = usize::from(SetPanel::docked_parts(AREA, true).unwrap().list.x);
        let rows = rendered_rows(panel, AREA, focused);
        let row = rows.iter().find(|row| row.contains(label)).expect(label);
        row.chars().nth(first).unwrap()
    }

    #[test]
    fn the_selected_row_is_marked_while_the_panel_has_the_keyboard() {
        let directory = tempfile::tempdir().unwrap();
        let mut panel = panel_with_a_tape(directory.path());
        for (selected, label) in [(0, "drop"), (panel.files.len(), "sessions")] {
            panel.selected = selected;
            assert_eq!(marker(&panel, true, label), '▸', "{label}");
            assert_eq!(marker(&panel, false, label), ' ', "{label}");
        }
        assert_eq!(marker(&panel, true, "drop"), ' ', "only the selected row");
        panel.toggle_sessions();
        panel.move_by(1);
        assert_eq!(marker(&panel, true, "Sep 24 03:15:30"), '▸');
        assert_eq!(marker(&panel, false, "Sep 24 03:15:30"), ' ');
    }

    #[test]
    fn a_filter_hides_the_scores_that_do_not_answer() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("night.strudel"),
            "/*\n@title night drive\n*/\n$: s(\"bd\")\n",
        )
        .unwrap();
        let mut panel = panel_with_a_tape(directory.path());
        panel.toggle_sessions();
        let names = |panel: &SetPanel| {
            panel
                .lines
                .iter()
                .filter_map(|line| match line {
                    SetLine::File(index) => panel.files.get(*index).map(|file| file.name.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        panel.open_search();
        panel.search_key(KeyCode::Char('d'));
        // The name `drop` answers, and so does the title of `night`.
        assert_eq!(names(&panel), ["drop", "night"]);
        assert!(
            panel.lines.contains(&SetLine::Sessions),
            "the fold is never filtered"
        );
        assert!(
            panel.lines.contains(&SetLine::Tape(0)),
            "the tapes under it are never filtered"
        );
        panel.search_key(KeyCode::Char('r'));
        panel.search_key(KeyCode::Char('o'));
        assert_eq!(names(&panel), ["drop"], "the title stopped answering");
        panel.search_key(KeyCode::Esc);
        assert_eq!(
            names(&panel),
            ["drop", "intro", "night", "spare"],
            "Esc restores the folder"
        );
        assert!(
            panel.search.is_none(),
            "Esc drops the filter whole, not just the typing"
        );
    }

    /// The box's keys: Enter leaves the filter standing and lands the
    /// cursor on the first score it kept, a move leaves it standing and
    /// walks the rows the filter kept, Esc drops it whole and keeps the
    /// cursor where the row it names went.
    #[test]
    fn the_search_box_keeps_drops_and_hands_the_rows_back() {
        let directory = tempfile::tempdir().unwrap();
        let mut panel = panel_with_a_tape(directory.path());
        panel.open_search();
        for character in "in".chars() {
            panel.search_key(KeyCode::Char(character));
        }
        panel.search_key(KeyCode::Enter);
        assert!(
            !panel.search.as_ref().expect("the filter stands").typing,
            "Enter ends the typing"
        );
        assert_eq!(
            panel.selected_file().map(|file| file.name.as_str()),
            Some("intro"),
            "the cursor lands on the first score the filter kept"
        );
        panel.search_key(KeyCode::Down);
        assert_eq!(
            panel.selected_line(),
            Some(SetLine::Sessions),
            "a move leaves the filter standing and walks the kept rows"
        );
        panel.search_key(KeyCode::Esc);
        assert_eq!(
            panel.selected_file().map(|file| file.name.as_str()),
            Some("intro"),
            "Esc keeps the cursor where the row it names went"
        );
    }

    /// The search row shows the query in the reference panel's look,
    /// with the box's own hints under it, and gives way to an error when
    /// one comes.
    #[test]
    fn the_search_row_shows_the_query_and_yields_to_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let mut panel = panel_with_a_tape(directory.path());
        panel.open_search();
        for character in "dr".chars() {
            panel.search_key(KeyCode::Char(character));
        }
        let rows = rendered_rows(&panel, AREA, true);
        assert!(
            rows.iter().any(|row| row.contains("search: dr")),
            "the row shows the query:\n{}",
            rows.join("\n")
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("Enter keeps the filter")),
            "the box's hints stand in for the row hints:\n{}",
            rows.join("\n")
        );
        panel.vim_insert = true;
        let rows = rendered_rows(&panel, AREA, true);
        assert!(
            rows.iter().any(|row| row.contains("Esc leaves insert")),
            "in Insert the hints say what the first Esc does:\n{}",
            rows.join("\n")
        );
        panel.vim_insert = false;
        let rows = rendered_rows(&panel, AREA, true);
        assert!(
            rows.iter().any(|row| row.contains("Esc clears the filter")),
            "out of Insert the hints say what the second Esc does:\n{}",
            rows.join("\n")
        );
        panel.search_key(KeyCode::Enter);
        panel.error = Some("could not open the score".to_owned());
        let rows = rendered_rows(&panel, AREA, true);
        assert!(rows.iter().all(|row| !row.contains("search: ")));
        assert!(rows.iter().any(|row| row.contains("could not open")));
    }

    /// The search row says when a query matches nothing, in the find
    /// bar's words, and moves with the studio: the row blinks between
    /// the error and muted colours with the caret's phase, so a
    /// forgotten filter cannot read as an empty folder, and while the
    /// box types a reversed cell stands where the next character lands,
    /// the way the picker's field draws it.
    #[test]
    fn the_search_row_blinks_with_no_match_and_shows_a_caret() {
        use ratatui::widgets::Widget;
        let directory = tempfile::tempdir().unwrap();
        let mut panel = panel_with_a_tape(directory.path());
        panel.open_search();
        for character in "zz".chars() {
            panel.search_key(KeyCode::Char(character));
        }
        assert!(
            !panel
                .lines
                .iter()
                .any(|line| matches!(line, SetLine::File(_))),
            "the query answers nothing the folder holds"
        );

        let theme = Theme::built_in_default();
        let draw = |panel: &SetPanel, caret_lit: bool| {
            let mut buffer = Buffer::empty(AREA);
            SetPanelView {
                panel,
                theme: &theme,
                sidebar: AREA,
                on_right: true,
                focused: true,
                keybinds: &crate::keybinds::Keybinds::default(),
                caret_lit,
                room: None,
            }
            .render(AREA, &mut buffer);
            let texts: Vec<String> = (0..AREA.height)
                .map(|y| (0..AREA.width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let row = texts
                .iter()
                .position(|row| row.contains("search: zz"))
                .expect("the search row");
            // `find` hands back a byte offset, and the rule's "│" is three
            // bytes wide, so count characters for the cell column.
            let byte = texts[row]
                .find("search")
                .expect("where the row's text starts");
            let start = texts[row][..byte].chars().count();
            let cells: Vec<_> = (0..AREA.width)
                .map(|x| buffer[(x, row as u16)].clone())
                .collect();
            (texts[row].clone(), start, cells)
        };

        // The box typing: the row says no match, blinks between
        // the colours, and the caret cell is reversed at the caret's
        // place - just past the query.
        let (row, start, cells) = draw(&panel, true);
        assert!(row.contains("no match"), "{row}");
        assert!(
            cells[start].style().fg == Some(theme.error),
            "the lit phase shows the row in the error colour"
        );
        let (_, _, cells) = draw(&panel, false);
        assert!(
            cells[start].style().fg == Some(theme.muted),
            "the dark phase rests the row in the muted colour"
        );
        let (_, _, cells) = draw(&panel, true);
        let caret = start + "search: ".len() + "zz".len();
        assert!(
            cells[caret]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED),
            "the caret stands just past the query: row {row}"
        );

        // The filter standing: the row keeps blinking, the caret rests.
        panel.search_key(KeyCode::Enter);
        let (row, start, cells) = draw(&panel, true);
        assert!(row.contains("no match"), "{row}");
        assert!(cells[start].style().fg == Some(theme.error));
        assert!(
            cells.iter().all(|cell| !cell
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)),
            "nothing is reversed while the box does not type"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn set_in(directory: &Path) -> SceneSet {
        std::fs::write(directory.join("intro.strudel"), "// intro").unwrap();
        std::fs::write(directory.join("drop.strudel"), "// drop").unwrap();
        std::fs::write(directory.join("spare.strudel"), "// spare").unwrap();
        SceneSet::open(directory, "starter").unwrap()
    }

    /// The panel docked at the right of `area`, drawn, one string per row.
    pub(super) fn rendered_rows(panel: &SetPanel, area: Rect, focused: bool) -> Vec<String> {
        use ratatui::widgets::Widget;
        let theme = Theme::built_in_default();
        let mut buffer = Buffer::empty(area);
        SetPanelView {
            panel,
            theme: &theme,
            sidebar: area,
            on_right: true,
            focused,
            keybinds: &crate::keybinds::Keybinds::default(),
            caret_lit: true,
            room: None,
        }
        .render(area, &mut buffer);
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    /// The details block at the foot carries the selected score's name,
    /// its language, its @fields and its saved time, with no key to open: it follows
    /// the selection. The fold says its count, a tape its recording
    /// time, and long detail is cut with a count of what did not fit.
    #[test]
    fn details_carry_the_name_the_comments_and_the_saved_time() {
        let directory = tempfile::tempdir().unwrap();
        let mut set = set_in(directory.path());
        std::fs::write(
            directory.path().join("spare.tidal"),
            "-- @title night drive\n-- @by you\nd1 $ s \"bd\"\n",
        )
        .unwrap();
        set.select(2);
        set.close_current().unwrap();
        let sessions = set.sessions_directory();
        std::fs::create_dir_all(&sessions).unwrap();
        let mut panel = SetPanel::open(&set, &sessions, None);

        // The fold is not a score's row: its detail is its count.
        panel.selected = panel.files.len();
        assert_eq!(panel.detail_rows(), ["0 tapes".to_string()]);

        let spare = panel
            .lines
            .iter()
            .position(|line| match line {
                SetLine::File(index) => panel.files[*index].path.ends_with("spare.tidal"),
                _ => false,
            })
            .expect("spare is listed");
        panel.selected = spare;
        let rows = panel.detail_rows();
        assert_eq!(
            rows[..4],
            ["spare", "tidal · not open", "@title night drive", "@by you"]
        );
        assert!(
            rows[4].starts_with("saved "),
            "the saved time is there: {:?}",
            rows[4]
        );

        // A tape's detail is its name and its recording time.
        std::fs::write(
            sessions.join("session-2026-09-24T03-15-30.rustel-session"),
            "{\"recorded\":\"2026-09-24T03:15:30Z\"}\n",
        )
        .unwrap();
        panel.refresh(&set, &sessions, None, None);
        panel.toggle_sessions();
        let tape = panel
            .lines
            .iter()
            .position(|line| matches!(line, SetLine::Tape(_)))
            .expect("a tape is listed");
        panel.selected = tape;
        let rows = panel.detail_rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1], "recorded 2026-09-24T03:15:30Z · 36 B");
    }

    /// A tape whose header cannot be read sorts by when its file was
    /// written, in UTC like the headers beside it, not by the local time
    /// in its name.
    #[test]
    fn a_tape_without_a_header_sorts_by_its_modification_time() {
        let directory = tempfile::tempdir().unwrap();
        let header = directory
            .path()
            .join("session-2026-09-24T03-15-30.rustel-session");
        std::fs::write(&header, "{\"recorded\":\"2026-09-24T03:15:30Z\"}\n").unwrap();
        // Its name reads earlier than the other tape's header; its file was
        // written later.
        let broken = directory
            .path()
            .join("session-2026-09-24T00-00-00.rustel-session");
        std::fs::write(&broken, "not a header\n").unwrap();
        let written = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_300_000);
        std::fs::File::options()
            .write(true)
            .open(&broken)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(written))
            .unwrap();
        let tapes = scan_tapes(directory.path(), None);
        assert_eq!(tapes[0].path, broken, "{tapes:?}");
        assert_eq!(
            tapes[0].recorded,
            rustel_runtime::session_log::iso8601_utc(1_790_300_000)
        );
        assert_eq!(tapes[1].path, header);
    }

    /// An open score's detail says which strip it is on, when it is the
    /// one on screen, and when it holds edits the file does not have
    /// yet.
    #[test]
    fn details_name_the_strip_the_screen_and_the_unsaved_edits() {
        let directory = tempfile::tempdir().unwrap();
        let set = set_in(directory.path());
        let sessions = set.sessions_directory();
        std::fs::create_dir_all(&sessions).unwrap();
        let mut panel = SetPanel::open(&set, &sessions, None);
        let current = panel
            .files
            .iter()
            .position(|file| file.current)
            .expect("a current score");
        panel.files[current].dirty = true;
        panel.selected = panel
            .lines
            .iter()
            .position(|line| *line == SetLine::File(current))
            .expect("the current score's line");
        let file = &panel.files[current];
        let rows = panel.detail_rows();
        assert_eq!(rows[0], file.name);
        assert_eq!(
            rows[1],
            format!(
                "strudel · open · strip {} · on screen · unsaved",
                file.strip.unwrap()
            )
        );
    }

    /// Detail longer than the block is cut, and the last row counts what
    /// did not fit.
    #[test]
    fn long_detail_is_cut_with_a_count_of_the_rest() {
        let directory = tempfile::tempdir().unwrap();
        let mut set = set_in(directory.path());
        std::fs::write(
            directory.path().join("tagged.strudel"),
            concat!(
                "/*\n@title many tags\n",
                "@tag one\n@tag two\n@tag three\n@tag four\n@tag five\n",
                "*/\n$: s(\"bd\")\n",
            ),
        )
        .unwrap();
        set.select(2);
        set.close_current().unwrap();
        let sessions = set.sessions_directory();
        std::fs::create_dir_all(&sessions).unwrap();
        let mut panel = SetPanel::open(&set, &sessions, None);
        let tagged = panel
            .lines
            .iter()
            .position(|line| match line {
                SetLine::File(index) => panel.files[*index].name == "tagged",
                _ => false,
            })
            .expect("tagged is listed");
        panel.selected = tagged;
        let rows = panel.foot_detail_rows();
        // name, state, title and two tags shown; the last row counts the
        // three tags and the saved time that did not fit.
        assert_eq!(
            rows[..5],
            [
                "tagged",
                "strudel · not open",
                "@title many tags",
                "@tag one",
                "@tag two"
            ]
        );
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert_eq!(rows.last(), Some(&"+4 more".to_owned()), "{rows:?}");
    }

    #[test]
    fn generated_session_names_fit_beside_sizes_without_renaming_files() {
        use unicode_width::UnicodeWidthStr;
        let directory = tempfile::tempdir().unwrap();
        let set = set_in(directory.path());
        let sessions = set.sessions_directory();
        std::fs::create_dir_all(&sessions).unwrap();
        let name = "2026-09-24T03-15-30";
        let path = sessions.join(format!("session-{name}.rustel-session"));
        std::fs::write(&path, "{\"recorded\":\"2026-09-24T03:15:30Z\"}\n").unwrap();
        let mut panel = SetPanel::open(&set, &sessions, None);
        panel.selected = 3;
        panel.toggle_sessions();
        panel.move_by(1);
        let rows = rendered_rows(&panel, Rect::new(0, 0, 30, 16), true);
        let row = rows
            .iter()
            .find(|r| r.contains("Sep 24 03:15:30"))
            .expect("compact date");
        assert!(
            row.contains(&size_label(std::fs::metadata(&path).unwrap().len())),
            "{row}"
        );
        assert!(rows.iter().any(|r| r.contains("2026-09-24 03:15:30 UTC")));
        assert_eq!(panel.selected_tape().unwrap().name, name);
        assert!(path.exists());
        assert_eq!(tape_label("2026-09-24T03-15-30-2"), "Sep 24 03:15:30-2");
        assert_eq!(tape_label("my favourite take"), "my favourite take");
        let clipped = fit_tape_label("演奏🎹 session", 6);
        assert_eq!(clipped.width(), 6);
        assert!(clipped.trim_end().ends_with('…'));
    }

    /// A second click on the same line within half a second is a double
    /// click; a click elsewhere, or a slow one, is not.
    #[test]
    fn two_quick_clicks_on_a_line_are_a_double_click() {
        let directory = tempfile::tempdir().unwrap();
        let set = set_in(directory.path());
        let mut panel = SetPanel::open(&set, &set.sessions_directory(), None);
        let now = Instant::now();
        assert!(!panel.click(1, now));
        assert_eq!(panel.selected, 1);
        assert!(!panel.click(2, now + std::time::Duration::from_millis(10)));
        assert!(
            panel.click(2, now + std::time::Duration::from_millis(200)),
            "the same line, quickly"
        );
        assert!(
            !panel.click(2, now + std::time::Duration::from_millis(300)),
            "a double click is spent"
        );
        assert!(!panel.click(2, now + std::time::Duration::from_millis(2000)));
    }

    /// Walking by keys keeps lines in sight past the selection, a click
    /// selects without scrolling so its double click lands on the same line,
    /// and the next key brings the margin back.
    #[test]
    fn keys_keep_a_margin_of_lines_and_a_click_holds_the_list() {
        let directory = tempfile::tempdir().unwrap();
        let set = set_in(directory.path());
        let mut panel = SetPanel::open(&set, &set.sessions_directory(), None);
        let line = panel.lines[0];
        panel.lines = vec![line; 30];
        let height: u16 = 10;
        for _ in 0..9 {
            panel.move_by(1);
            panel.ensure_visible(height);
        }
        assert_eq!(panel.selected, 9);
        assert_eq!(panel.scroll, 2, "two lines stay in sight below");

        let now = Instant::now();
        panel.click(panel.scroll + 9, now);
        panel.ensure_visible(height);
        assert_eq!(panel.scroll, 2, "the clicked line stays under the pointer");
        assert!(
            panel.click(11, now + std::time::Duration::from_millis(100)),
            "the second click lands on the same line"
        );

        panel.move_by(1);
        panel.ensure_visible(height);
        assert_eq!(panel.scroll, 5, "the key keeps two lines below 12");
        panel.step(100);
        panel.ensure_visible(height);
        assert_eq!(panel.scroll, 20, "the last line may reach the bottom");
    }

    /// A click that folds lines away does not pull the list in from its
    /// end: the line clicked stays on the row it was clicked on.
    #[test]
    fn a_click_that_folds_lines_leaves_the_list_where_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let set = set_in(directory.path());
        let mut panel = SetPanel::open(&set, &set.sessions_directory(), None);
        let line = panel.lines[0];
        panel.lines = vec![line; 26];
        panel.scroll = 5;
        panel.click(5, Instant::now());
        // The fold shuts: twenty lines below the clicked one go.
        panel.lines.truncate(6);
        panel.ensure_visible(10);
        assert_eq!(panel.scroll, 5, "the clicked line is still on the top row");
    }
}
