//! Emacs editor keybindings for Rustel Studio (`EditorKeybindings::Emacs`).
//!
//! Modeless editing with Emacs navigation (`C-f`/`C-b`/`C-n`/`C-p`/`C-a`/`C-e`,
//! `M-f`/`M-b`, `M-<`/`M->`, `C-v`/`M-v`), mark/region (`C-Space`, `C-w`, `M-w`,
//! `C-y`, `C-k`), prefix chords (`C-x ...`, `C-c ...`), and live-coding
//! shortcuts (`C-c C-c` evaluate, `C-c C-s` stop, `C-x C-s` evaluate & save).
//! Global `M-x` (`Alt+x`) is left to the Command Palette.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::*;
use crate::editor::{Command, EditorKeybindings, Motion, Selection};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EmacsPrefix {
    CtrlX,
    CtrlC,
}

/// Clear any pending Emacs prefix (e.g. on mouse click, paste, or focus loss).
pub(super) fn cancel_pending(app: &mut App) {
    app.emacs_prefix = None;
}

/// Dispatch a key event when Emacs editor keybindings are active and the score
/// editor owns the keyboard. Returns `Ok(true)` if the key was handled.
pub(super) fn dispatch(app: &mut App, key: KeyEvent) -> Result<bool, RuntimeError> {
    if app.ui_settings.editor_keybindings != EditorKeybindings::Emacs
        || key.kind == KeyEventKind::Release
    {
        return Ok(false);
    }

    let ctrl = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let letter = match key.code {
        KeyCode::Char(c) => Some(c.to_ascii_lowercase()),
        _ => None,
    };

    // Pending `C-x` or `C-c` prefix consumes the next press.
    if let Some(prefix) = app.emacs_prefix {
        if key.kind != KeyEventKind::Press {
            return Ok(true);
        }
        app.emacs_prefix = None;
        return dispatch_prefix(app, prefix, key, ctrl, alt, letter);
    }

    // Leave `M-x` (`Alt+x`) for the global Command Palette.
    if alt && !ctrl && letter == Some('x') {
        return Ok(false);
    }

    // User-learnt keybind overrides always win over Emacs defaults.
    if app.keybinds.override_action_for(&key).is_some() {
        return Ok(false);
    }

    let scene = app.scenes.current().id;
    let mark_active = app.emacs_mark == Some(scene);

    // Prefix starters (press only, not key repeat).
    if key.kind == KeyEventKind::Press && ctrl && !alt {
        match letter {
            Some('x') => {
                app.emacs_prefix = Some(EmacsPrefix::CtrlX);
                app.status = "C-x-".into();
                app.dirty_frame = true;
                return Ok(true);
            }
            Some('c') => {
                app.emacs_prefix = Some(EmacsPrefix::CtrlC);
                app.status = "C-c-".into();
                app.dirty_frame = true;
                return Ok(true);
            }
            _ => {}
        }
    }

    // Set / toggle mark (`C-Space` or `C-@`; legacy terminals report `C-Space` as `KeyCode::Null`).
    let is_mark_key = key.kind == KeyEventKind::Press
        && !alt
        && (key.code == KeyCode::Null || (ctrl && matches!(key.code, KeyCode::Char(' ' | '@'))));
    if is_mark_key {
        if mark_active {
            deactivate_mark(app);
            app.status = "mark deactivated".into();
        } else {
            collapse_to_caret(app);
            app.emacs_mark = Some(scene);
            app.status = "mark set".into();
        }
        app.dirty_frame = true;
        return Ok(true);
    }

    // `C-g` cancels an active mark first; when no mark is active it falls
    // through to the global Stop transport binding.
    if key.kind == KeyEventKind::Press && ctrl && !alt && letter == Some('g') && mark_active {
        deactivate_mark(app);
        app.status = "mark deactivated · ^G again stops audio".into();
        app.dirty_frame = true;
        return Ok(true);
    }

    // `Esc` cancels an active mark when no panel is being dismissed.
    if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc && !ctrl && !alt && mark_active {
        deactivate_mark(app);
        app.status = "mark deactivated".into();
        app.dirty_frame = true;
        return Ok(true);
    }

    // Navigation (`C-f/b/n/p/a/e/v`, `M-f/b/v/</>`), extending selection if mark is set.
    let motion = if ctrl && !alt {
        match letter {
            Some('f') => Some(Motion::Right),
            Some('b') => Some(Motion::Left),
            Some('n') => Some(Motion::Down),
            Some('p') => Some(Motion::Up),
            Some('a') => Some(Motion::LineStart),
            Some('e') => Some(Motion::LineEnd),
            Some('v') => Some(Motion::PageDown),
            _ => None,
        }
    } else if alt && !ctrl {
        match key.code {
            KeyCode::Char('f' | 'F') => Some(Motion::GroupRight),
            KeyCode::Char('b' | 'B') => Some(Motion::GroupLeft),
            KeyCode::Char('v' | 'V') => Some(Motion::PageUp),
            KeyCode::Char('<') => Some(Motion::DocumentStart),
            KeyCode::Char('>') => Some(Motion::DocumentEnd),
            _ => None,
        }
    } else {
        None
    };
    if let Some(motion) = motion {
        app.dispatch_editor(Command::Move {
            motion,
            extend: mark_active,
        })?;
        return Ok(true);
    }

    // Editing, kill/yank, undo, comment, and incremental search.
    if ctrl && !alt {
        match key.code {
            KeyCode::Char('d' | 'D') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::DeleteForward)?;
                return Ok(true);
            }
            KeyCode::Char('h' | 'H') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::DeleteBackward)?;
                return Ok(true);
            }
            KeyCode::Char('k' | 'K') => {
                app.emacs_mark = None;
                kill_line(app)?;
                return Ok(true);
            }
            KeyCode::Char('w' | 'W') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Cut)?;
                return Ok(true);
            }
            KeyCode::Char('y' | 'Y') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Paste)?;
                return Ok(true);
            }
            KeyCode::Char('/' | '_') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Undo)?;
                return Ok(true);
            }
            KeyCode::Char('s' | 'S' | 'r' | 'R') if key.kind == KeyEventKind::Press => {
                app.emacs_mark = None;
                app.open_find();
                return Ok(true);
            }
            _ => {}
        }
    }

    if alt && !ctrl {
        match key.code {
            KeyCode::Char('d' | 'D') => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::DeleteWordForward)?;
                return Ok(true);
            }
            KeyCode::Backspace => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::DeleteWordBackward)?;
                return Ok(true);
            }
            KeyCode::Char('w' | 'W') if key.kind == KeyEventKind::Press => {
                app.dispatch_editor(Command::Copy)?;
                deactivate_mark(app);
                app.status = "copied region".into();
                app.dirty_frame = true;
                return Ok(true);
            }
            KeyCode::Char(';') if key.kind == KeyEventKind::Press => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::ToggleComment)?;
                return Ok(true);
            }
            _ => {}
        }
    }

    // Typing plain text or pressing Enter/Backspace/Delete/Tab clears an active mark
    // and lets the normal editor handler process the key.
    if mark_active
        && !ctrl
        && !alt
        && matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace | KeyCode::Delete | KeyCode::Tab
        )
    {
        app.emacs_mark = None;
    }

    Ok(false)
}

fn dispatch_prefix(
    app: &mut App,
    prefix: EmacsPrefix,
    key: KeyEvent,
    ctrl: bool,
    alt: bool,
    letter: Option<char>,
) -> Result<bool, RuntimeError> {
    if key.code == KeyCode::Esc || (ctrl && !alt && letter == Some('g')) {
        app.status = "cancelled".into();
        app.dirty_frame = true;
        return Ok(true);
    }
    match prefix {
        EmacsPrefix::CtrlC => match (ctrl, alt, letter) {
            (_, false, Some('c')) => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Evaluate)?;
            }
            (_, false, Some('s')) => {
                app.dispatch_editor(Command::Stop)?;
            }
            (_, false, Some('r')) => {
                app.emacs_mark = None;
                app.evaluate_with(LaunchRequest {
                    rewind: true,
                    ..LaunchRequest::default()
                })?;
            }
            _ => {
                app.status = "C-c sequence undefined (C-c C-c eval · C-c C-s stop · C-c C-r rewind)"
                    .into();
                app.dirty_frame = true;
            }
        },
        EmacsPrefix::CtrlX => match (ctrl, alt, key.code) {
            (true, false, KeyCode::Char('s' | 'S')) => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Evaluate)?;
            }
            (true, false, KeyCode::Char('c' | 'C')) => {
                app.request_quit();
            }
            (false, false, KeyCode::Char('2')) => {
                if app.panes.len() < 2 {
                    app.toggle_split();
                } else {
                    app.status = "already split".into();
                    app.dirty_frame = true;
                }
            }
            (false, false, KeyCode::Char('1')) => {
                app.close_split();
            }
            (false, false, KeyCode::Char('0')) => {
                if app.panes.len() > 1 {
                    app.close_split();
                } else {
                    app.close_scene();
                }
            }
            (false, false, KeyCode::Char('o' | 'O')) => {
                app.hop_pane();
            }
            (false, false, KeyCode::Char('k' | 'K')) => {
                app.close_scene();
            }
            (false, false, KeyCode::Char('b' | 'B')) => {
                app.toggle_set_panel();
            }
            (false, false, KeyCode::Char('h' | 'H')) => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::SelectAll)?;
            }
            (false, false, KeyCode::Char('u' | 'U')) => {
                app.emacs_mark = None;
                app.dispatch_editor(Command::Undo)?;
            }
            _ => {
                app.status =
                    "C-x sequence undefined (C-x C-s eval · C-x 2/1/o split · C-x b set · C-x k close)"
                        .into();
                app.dirty_frame = true;
            }
        },
    }
    Ok(true)
}

/// Emacs `kill-line` (`C-k`): cuts from caret to end of line; if already at
/// line end, deletes the trailing newline.
fn kill_line(app: &mut App) -> Result<(), RuntimeError> {
    let head_before = app.editor().primary_selection().head;
    collapse_to_caret(app);
    app.dispatch_editor(Command::Move {
        motion: Motion::LineEnd,
        extend: true,
    })?;
    let sel = app.editor().primary_selection();
    if sel.head != head_before {
        app.dispatch_editor(Command::Cut)?;
    } else {
        app.dispatch_editor(Command::DeleteForward)?;
    }
    Ok(())
}

fn collapse_to_caret(app: &mut App) {
    let head = app.editor().primary_selection().head;
    let _ = app.editor_mut().set_selection(Selection::caret(head));
}

fn deactivate_mark(app: &mut App) {
    app.emacs_mark = None;
    collapse_to_caret(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::app_over_score;

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_terminal_event(Event::Key(KeyEvent::new(code, modifiers)))
            .expect("key");
    }

    fn emacs_app(dir: &std::path::Path, score: &str) -> App {
        let mut app = app_over_score(dir, score);
        app.frame = Rect::new(0, 0, 120, 40);
        app.focus = Focus::Editor;
        app.ui_settings.editor_keybindings = EditorKeybindings::Emacs;
        app.keybinds.set_editor_keybindings(EditorKeybindings::Emacs);
        app.sync_editor_keybindings();
        app
    }

    #[test]
    fn mx_command_palette_filters_and_runs_commands_across_modes() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_over_score(dir.path(), "$: s(\"bd\")\n");
        app.frame = Rect::new(0, 0, 120, 40);
        app.focus = Focus::Editor;

        // Alt+x opens M-x in Default mode and filters live.
        press(&mut app, KeyCode::Char('x'), KeyModifiers::ALT);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::CommandPalette, _))
        ));
        for ch in "keybindings-emacs".chars() {
            press(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.set_prompt.is_none());
        assert_eq!(
            app.ui_settings.editor_keybindings,
            EditorKeybindings::Emacs,
            "M-x must switch editor keybindings to Emacs"
        );

        // Alt+x also works in Emacs mode and can run `split`.
        press(&mut app, KeyCode::Char('x'), KeyModifiers::ALT);
        assert!(matches!(
            app.set_prompt,
            Some((SetPrompt::CommandPalette, _))
        ));
        for ch in "split".chars() {
            press(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.panes.len(), 2, "M-x split must open second pane");
    }

    #[test]
    fn emacs_navigation_mark_kill_and_yank_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = emacs_app(dir.path(), "alpha beta\ngamma\n");
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(0)))
            .unwrap();

        // C-f / C-e / C-a / M-f navigation.
        press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
        assert_eq!(app.editor().primary_selection().head, ByteOffset(1));
        press(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
        assert_eq!(app.editor().primary_selection().head, ByteOffset(10));
        press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(app.editor().primary_selection().head, ByteOffset(0));

        // C-Space sets mark; M-f extends selection; M-w copies and deactivates mark.
        press(&mut app, KeyCode::Char(' '), KeyModifiers::CONTROL);
        assert_eq!(app.emacs_mark, Some(app.scenes.current().id));
        press(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
        assert_eq!(app.editor().selected_text().unwrap(), "alpha ");
        press(&mut app, KeyCode::Char('w'), KeyModifiers::ALT);
        assert_eq!(app.emacs_mark, None);

        // Move to line end and yank (`C-y`).
        press(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(app.editor().source().starts_with("alpha betaalpha \n"));

        // `C-a`, `C-k` kills to line end, `C-/` undoes.
        press(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(app.editor().source(), "\ngamma\n");
        press(&mut app, KeyCode::Char('/'), KeyModifiers::CONTROL);
        assert!(app.editor().source().starts_with("alpha betaalpha \n"));
    }

    #[test]
    fn emacs_prefix_chords_evaluate_split_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = emacs_app(dir.path(), "$: s(\"bd\")\n");

        // `C-s` opens Find instead of evaluating in Emacs mode.
        press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert!(app.editor().find_open(), "C-s must open Find in Emacs mode");
        assert!(app.inflight.is_empty());
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!app.editor().find_open());

        // `C-c C-c` evaluates the score.
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.emacs_prefix, Some(EmacsPrefix::CtrlC));
        press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.emacs_prefix, None);
        assert!(
            !app.inflight.is_empty() || app.pending_evaluation.is_some(),
            "C-c C-c must evaluate the score"
        );

        // `C-x 2`, `C-x o`, `C-x 1` manage split panes.
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('2'), KeyModifiers::NONE);
        assert_eq!(app.panes.len(), 2);
        let focused = app.focused;
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('o'), KeyModifiers::NONE);
        assert_eq!(app.focused, 1 - focused);
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('1'), KeyModifiers::NONE);
        assert_eq!(app.panes.len(), 1);

        // `C-x C-g` cancels pending prefix.
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert_eq!(app.emacs_prefix, Some(EmacsPrefix::CtrlX));
        press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert_eq!(app.emacs_prefix, None);
    }

    #[test]
    fn editor_keybindings_cycles_through_emacs_and_roundtrips() {
        let mut kb = EditorKeybindings::Default;
        kb.cycle();
        assert_eq!(kb, EditorKeybindings::Vim);
        kb.cycle();
        assert_eq!(kb, EditorKeybindings::Emacs);
        assert_eq!(EditorKeybindings::from_key(kb.key()), Some(EditorKeybindings::Emacs));
        kb.cycle();
        assert_eq!(kb, EditorKeybindings::Default);
    }
}
