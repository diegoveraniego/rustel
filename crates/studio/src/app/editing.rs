//! Glue between the studio and the text editor. Keys and mouse events are
//! passed to the focused score's editor here, and so is the bookkeeping after
//! an edit: marking the scene dirty, scheduling lint, refreshing virtual rows
//! and moving the caret past rendered sliders. The editor's Update and Stop
//! effects are also turned into saves, evaluations and transport stops here.

use super::*;
use rustel_transpiler::Language;

impl App {
    pub(super) fn sync_editor_keybindings(&mut self) {
        self.keybinds
            .set_editor_keybindings(self.ui_settings.editor_keybindings);
        let mappings = super::vim::mappings(self);
        for scene in self.scenes.scenes_mut() {
            scene
                .editor
                .set_keybindings(self.ui_settings.editor_keybindings);
            scene
                .editor
                .set_vim_mappings(std::sync::Arc::clone(&mappings));
        }
        self.refresh_editor_shortcut_hints();
    }

    pub(super) fn editor_cursor_shape(&self) -> super::super::terminal::CaretShape {
        use super::super::terminal::CaretShape;
        // Vim shapes follow the mode: a block in Normal and Visual, a bar
        // in Insert. The setting and its blink do not apply, so typing
        // cannot restart a blink phase on every key. A focused panel holds
        // the one caret, so its field's mode decides there, not the score's.
        if self.editor().uses_modal_keys() {
            let typing = match self.focus {
                Focus::Panel(kind) => self.panel_is_typing(kind),
                Focus::Editor | Focus::Timeline => self.editor().accepts_typed_text(),
            };
            return if typing {
                CaretShape::SteadyBar
            } else {
                CaretShape::SteadyBlock
            };
        }
        if self.editor_accepts_raw_paste() && !self.editor().accepts_typed_text() {
            CaretShape::SteadyBlock
        } else {
            self.theme.caret_shape(self.ui_settings.caret_shape)
        }
    }

    /// Typed text has a place in the editor when the editor accepts it, or
    /// when a machine sent it. A remote key is literal text in every mode.
    pub(super) fn editor_takes_typed_text(&self) -> bool {
        self.remote_key_event || self.editor().accepts_typed_text()
    }

    /// Leave any pending key mode before an action from outside the
    /// keyboard. The Vim package owns how a mode is left.
    pub(super) fn interrupt_key_input(&mut self) -> Result<(), RuntimeError> {
        super::vim::interrupt(self)
    }

    pub(super) fn forward_mouse_to_editor(
        &mut self,
        mouse: MouseEvent,
    ) -> Result<(), RuntimeError> {
        let Some(map_area) = self.focused_map().map(|map| map.area()) else {
            return Ok(());
        };
        let before = self.editor().revision();
        let viewport_before = self.editor().viewport();
        let previous_caret = self.editor().primary_selection().head.0;
        let moment = self.moment();
        let outcome = {
            let map = self.panes[self.focused]
                .last_map
                .as_ref()
                .expect("checked above");
            self.scenes
                .current_mut()
                .editor
                .mouse_event(mouse, map, moment)
        };
        let outcome = outcome.and_then(|changed| {
            self.scenes.current_mut().editor.normalize_after_input()?;
            Ok(changed)
        });
        match outcome {
            Ok(changed) => {
                self.clear_error(ErrorOwner::Editor);
                self.dirty_frame |= changed;
            }
            Err(error) => self.set_error(ErrorOwner::Editor, error.to_string()),
        }
        self.after_document_change(before, false);
        self.warp_caret_over_sliders(previous_caret);
        if self.editor().viewport() != viewport_before {
            match self.editor().screen_map(map_area) {
                Ok(map) => self.panes[self.focused].last_map = Some(map),
                Err(error) => {
                    self.invalidate_maps();
                    self.set_error(ErrorOwner::Interface, error.to_string());
                }
            }
        }
        Ok(())
    }

    pub(super) fn dispatch_editor(&mut self, command: Command) -> Result<(), RuntimeError> {
        if matches!(command, Command::Stop) {
            self.stop_lan_session();
        }
        let may_restore_savepoint = matches!(command, Command::Undo | Command::Redo);
        let before = self.editor().revision();
        let previous_caret = self.editor().primary_selection().head.0;
        let moment = self.moment();
        let outcome =
            self.scenes
                .current_mut()
                .editor
                .dispatch(command, moment, &mut *self.clipboard);
        // A client's keys use normal editing even with Vim on: Normal mode's
        // caret rule would step back onto each character a client types at
        // the end of a line, and the next would go in before it.
        let remote = self.remote_key_event;
        let outcome = outcome.and_then(|effects| {
            if !remote {
                self.scenes.current_mut().editor.normalize_after_input()?;
            }
            Ok(effects)
        });
        match outcome {
            Ok(effects) => {
                self.clear_error(ErrorOwner::Editor);
                for effect in effects {
                    self.handle_editor_effect(effect)?;
                }
            }
            Err(error) => self.set_error(ErrorOwner::Editor, error.to_string()),
        }
        self.after_document_change(before, may_restore_savepoint);
        self.warp_caret_over_sliders(previous_caret);
        self.dirty_frame = true;
        Ok(())
    }

    pub(super) fn after_document_change(&mut self, before: Revision, may_restore_savepoint: bool) {
        let scene = self.scenes.current().id;
        self.after_edit(scene, before, may_restore_savepoint);
    }

    /// A rendered control is one block: a caret that lands strictly inside
    /// its call is warped across it, in the direction it was travelling -
    /// Right from before the widget lands after it, Left the reverse, and a
    /// click takes the nearer edge. What cannot rest inside cannot silently
    /// un-render or edit the call's hidden text.
    pub(super) fn warp_caret_over_sliders(&mut self, previous: usize) {
        let scene_id = self.scenes.current().id;
        let selection = self.editor().primary_selection();
        if !selection.is_empty() {
            return;
        }
        let caret = selection.head.0;
        let Some(chip) = self
            .live_chips(scene_id)
            .into_iter()
            .find(|chip| caret > chip.call.start && caret < chip.span.from)
        else {
            return;
        };
        let target = if previous <= chip.call.start {
            chip.span.from
        } else if previous >= chip.span.from || caret - chip.call.start <= chip.span.from - caret {
            chip.call.start
        } else {
            chip.span.from
        };
        let _ = self
            .scenes
            .current_mut()
            .editor
            .set_selection(super::super::editor::Selection::caret(ByteOffset(target)));
        self.dirty_frame = true;
    }

    /// Bookkeeping after `scene`'s text may have changed.
    pub(super) fn after_edit(
        &mut self,
        scene_id: SceneId,
        before: Revision,
        may_restore_savepoint: bool,
    ) {
        let Some(scene) = self.scenes.get_mut(scene_id) else {
            return;
        };
        if scene.editor.revision() == before {
            return;
        }
        // `visual_revision` deliberately survives: it names the revision
        // the installed layout was evaluated at, and every decoration is
        // followed forward from there rather than discarded.
        if may_restore_savepoint {
            scene.refresh_dirty();
        } else {
            scene.dirty = true;
        }
        self.last_edit_at = Instant::now();
        self.lint_pending = true;
        if !self.collab_sessions.contains_key(&scene_id) {
            self.auto_evaluate_due = true;
        }
        self.readiness_due = Some((scene_id, self.last_edit_at + READINESS_SETTLE));
        self.marks_muted = Some(scene_id);
        self.invalidate_maps();
        // A widget whose call was just deleted or commented out gives
        // its rows back at once, and an undo that brings the call back
        // gets them back too.
        if Some(scene_id) == self.audible_scene
            && let Some(revision) = self.visual_revision
        {
            self.install_virtual_rows(revision);
        }
    }

    pub(super) fn handle_editor_effect(
        &mut self,
        effect: EditorEffect,
    ) -> Result<(), RuntimeError> {
        match effect {
            EditorEffect::Evaluate { revision, source } => {
                self.begin_evaluation_feedback();
                #[cfg(feature = "hydra")]
                {
                    self.generator_preview_pending = false;
                }
                // Update is also the save, so it formats as one. It sends
                // the formatted text, so the pause owes nothing for it.
                let update_owed = self.auto_evaluate_due;
                let (revision, source) = if self.format_current_for_save() {
                    let editor = self.editor();
                    (editor.revision(), Arc::<str>::from(editor.source()))
                } else {
                    (revision, Arc::<str>::from(source.to_string()))
                };
                self.auto_evaluate_due = update_owed;
                self.formatted = None;
                // Update on a prebake tab keeps the setup and runs it. It
                // installs no score, so none of what follows applies.
                if let Some(scope) = self.current_prebake() {
                    self.update_prebake(scope, revision, source);
                    return Ok(());
                }
                let update = DeferredScoreUpdate {
                    scene: self.scenes.current().id,
                    revision,
                    source,
                    request: std::mem::take(&mut self.next_evaluation),
                    explicit: true,
                    is_replay: self.current_replay().is_some(),
                    write_scene: true,
                    source_kind: "update",
                };
                match self.prepare_prebakes_for_score(update) {
                    PrebakePreparation::Ready(update) => {
                        self.finish_score_update(update, false);
                    }
                    PrebakePreparation::Queued | PrebakePreparation::Refused => {}
                }
            }
            EditorEffect::Stop => {
                self.evaluation_feedback = None;
                if self.piano.open {
                    self.silence_piano();
                }
                self.pending_evaluation = None;
                self.deferred_score_update = None;
                self.stop_replays();
                // A stop is a stop: the engine cancels the armed launch, and
                // nothing here should keep counting down to it.
                self.launch_arming.cancel();
                self.next_evaluation = LaunchRequest::default();
                // A stop for a transport already stopped has nothing to
                // stop: the engine word would only come back as a second
                // settle, which resets the advisories and discards the
                // visual update the held frame is showing - a flicker on a
                // picture at rest. An update already sent is on its way to
                // playing, and only the engine's stop cancels it.
                let mut said: Option<String> = None;
                if self.is_playing()
                    || self.is_stopping()
                    || self.stop_requested
                    || !self.inflight.is_empty()
                {
                    self.log
                        .push(LogLevel::Debug, "transport", "stop - the set goes quiet");
                    // The snapshot can trail the key by a frame. The local flag
                    // makes even two rapid presses distinct: first drain, second
                    // cut every remaining voice and effect tail now.
                    let cutting = self.stop_requested || self.is_stopping();
                    // Is what is stopping the set at all? A stop of a tape
                    // being heard again, or of a preview sounding under the
                    // score, is not an event of the set the recorder is
                    // writing, so it must not grow that tape.
                    let stopping_the_set = self.replay_view.is_none();
                    #[cfg(feature = "hydra")]
                    let stopping_the_set = stopping_the_set && self.snippet_preview.is_none();
                    // A move that played goes on the tape before the stop.
                    if stopping_the_set {
                        self.flush_tape_gestures();
                    }
                    // The worker stops on an atomic now; the snapshot that says so
                    // arrives up to 100ms later. Forgetting here means a Stop
                    // followed immediately by Update restarts, instead of the
                    // update being read as redundant against a score that is
                    // already on its way out.
                    self.installed_revision = None;
                    self.stop_requested = true;
                    // Scheduling stops on the first press even while existing
                    // voices and effects drain. Freeze the transport picture at
                    // that instant so the cycle counter and beat light do not
                    // imply that the score is still advancing through its tail.
                    self.visual.stop();
                    if cutting {
                        self.worker.force_stop();
                    } else {
                        self.worker.request_stop();
                    }
                    // What a stop installs is silence; the tape says so where
                    // it happened, so a replay goes quiet there too.
                    if !cutting && stopping_the_set && self.recorder.is_some() {
                        let at = self.recorder_started.elapsed().as_secs_f64();
                        if let Some(recorder) = self.recorder.as_mut() {
                            recorder.record_save_via(
                                at,
                                SaveStatus::Installed,
                                rustel_runtime::session_log::STOP_SOURCE,
                                None,
                                Some("stop"),
                            );
                        }
                    }
                    said = Some(if cutting {
                        "stopping now".to_owned()
                    } else {
                        format!(
                            "stopping - letting the tail ring out ({} again cuts it)",
                            self.keybinds.hint(BindAction::Stop)
                        )
                    });
                } else if self.preview_armed.is_some() {
                    // The browser's audition sounds under its own voice, not
                    // the transport: its stop still says the word, though the
                    // engine's transport has nothing to stop. The silence
                    // below is the whole of the work, and a second press
                    // finds nothing left to cut.
                    said = Some(format!(
                        "stopping - letting the tail ring out ({} again cuts it)",
                        self.keybinds.hint(BindAction::Stop)
                    ));
                }
                // The same window: a preview was playing under a score
                // that is on its way out, so there is nothing to put back
                // and nothing to hang the next one on.
                #[cfg(feature = "hydra")]
                self.end_snippet_audition();
                // A stop is a stop, and that includes the sample sounding
                // under the browser. The audition has no transport of its
                // own, so the stop silences it here. The browser draws its
                // progress from the clock that started the audition, and
                // that clock would otherwise keep counting through the
                // silence.
                self.silence_preview();
                if let Some(said) = said {
                    self.status = said;
                }
            }
        }
        Ok(())
    }

    pub(super) fn moment(&self) -> HistoryMoment {
        HistoryMoment(self.started.elapsed().as_millis() as u64)
    }

    /// Whether the focused text is Strudel: JavaScript that the formatter
    /// and the lane actions can read.
    pub(super) fn holds_strudel(&self) -> bool {
        self.scenes.current().language() == Language::Strudel
    }

    /// Format the selected line(s), expanded best-effort to their enclosing
    /// statement root, or the whole text when nothing is selected.
    ///
    /// Applies as one undoable edit that auto evaluate picks up, keeps the
    /// caret on its code and the page where it was, and refuses syntax errors
    /// without changing text.
    pub(super) fn format_current_selection(&mut self) {
        if !self.holds_strudel() {
            self.status = "cannot format: the score is not Strudel".into();
            self.dirty_frame = true;
            return;
        }
        let scene_id = self.scenes.current().id;
        let source = self.scenes.current().editor.source();
        let selection = self.scenes.current().editor.primary_selection();
        let range = if selection.is_empty() {
            0..source.len()
        } else {
            let range = selection.ordered();
            range.start.0..range.end.0
        };
        let options = self.ui_settings.format.options;
        match rustel_runtime::format_selection(&source, range, &options) {
            Ok(None) => {
                self.status = "nothing to format".into();
                self.dirty_frame = true;
            }
            Ok(Some(edit)) if source.get(edit.range.clone()) == Some(edit.replacement.as_str()) => {
                self.status = "already formatted".into();
                self.dirty_frame = true;
            }
            Ok(Some(edit)) => {
                if self.apply_format_edit(scene_id, &source, edit) {
                    self.formatted = Some((scene_id, self.editor().revision()));
                    self.status = "formatted".into();
                }
                self.dirty_frame = true;
            }
            Err(diag) => {
                self.status = format!("cannot format: {}", diag.message);
                self.dirty_frame = true;
            }
        }
    }

    /// Format the focused score or prebake before saving when `format_on_save`
    /// is enabled. Silently leaves unparseable text untouched so a syntax error
    /// never blocks saving work in progress.
    pub(super) fn format_current_for_save(&mut self) -> bool {
        if !self.ui_settings.format.format_on_save {
            return false;
        }
        let scene = self.scenes.current();
        if scene.is_replay() || !self.holds_strudel() {
            return false;
        }
        let scene_id = scene.id;
        let source = scene.editor.source();
        let options = self.ui_settings.format.options;
        let Ok(formatted) = rustel_runtime::format_score(&source, &options) else {
            return false;
        };
        if formatted == source {
            return false;
        }
        self.apply_format_edit(
            scene_id,
            &source,
            rustel_runtime::FormatEdit {
                range: 0..source.len(),
                replacement: formatted,
            },
        )
    }

    fn apply_format_edit(
        &mut self,
        scene_id: SceneId,
        previous_source: &str,
        edit: rustel_runtime::FormatEdit,
    ) -> bool {
        let moment = self.moment();
        let Some(entry) = self.scenes.get_mut(scene_id) else {
            return false;
        };
        let editor = &mut entry.editor;
        let caret = editor.visible_caret().0.min(previous_source.len());
        // The page keeps the caret's row, or its own first line when the
        // caret is off the page.
        let page = editor.viewport();
        let caret_row = editor.screen_row_of_offset(ByteOffset(caret));
        let caret_visible =
            (page.top_row..page.top_row.saturating_add(page.page_rows)).contains(&caret_row);
        let anchor = if caret_visible {
            caret
        } else {
            editor.first_visible_offset().0
        };
        let anchor_row = editor.screen_row_of_offset(ByteOffset(anchor));

        let mut updated = previous_source.to_owned();
        updated.replace_range(edit.range.clone(), &edit.replacement);
        let aligned = layout_edits(previous_source, &edit);
        let follow = |offset: usize| match &aligned {
            Some(edits) => offset_after_format(previous_source, edits, offset),
            None => {
                let (line, column) = line_and_column_at(previous_source, offset);
                offset_for_line_and_column(&updated, line, column)
            }
        };
        let (new_caret, new_anchor) = (follow(caret), follow(anchor));
        let edits = aligned.unwrap_or_else(|| {
            vec![Edit {
                range: ByteOffset(edit.range.start)..ByteOffset(edit.range.end),
                insert: edit.replacement,
            }]
        });

        let before = editor.revision();
        let mut transaction = Transaction::new(EditOrigin::Programmatic)
            .with_selection(crate::editor::SelectionSet::single(ByteOffset(new_caret)));
        transaction.edits = edits;
        if editor.apply_transaction(transaction, moment).is_err() {
            return false;
        }
        let _ = editor.normalize_after_input();
        self.after_edit(scene_id, before, false);

        // After the edit's bookkeeping, which may have moved inline widgets.
        if let Some(entry) = self.scenes.get_mut(scene_id) {
            let editor = &mut entry.editor;
            let row = editor.screen_row_of_offset(ByteOffset(new_anchor));
            let mut viewport = editor.viewport();
            viewport.top_row = (row + page.top_row).saturating_sub(anchor_row);
            viewport.left_column = page.left_column;
            editor.set_viewport(viewport);
            if caret_visible {
                editor.reveal_selection();
            }
        }
        true
    }
}

/// Whether the formatter may add or remove this character.
fn is_layout(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ',' | ';')
}

/// A format as edits of only the spacing and separators between code, so
/// everything placed in the text stays on its code. `None` when the format
/// changed more than that.
fn layout_edits(source: &str, edit: &rustel_runtime::FormatEdit) -> Option<Vec<Edit>> {
    let old = source.get(edit.range.clone())?;
    let new = edit.replacement.as_str();
    let code = |text: &str| -> Vec<(usize, char)> {
        text.char_indices()
            .filter(|(_, ch)| !is_layout(*ch))
            .collect()
    };
    let (old_code, new_code) = (code(old), code(new));
    if old_code.len() != new_code.len() {
        return None;
    }
    let mut edits = Vec::new();
    let (mut old_from, mut new_from) = (0, 0);
    let ends = std::iter::once(((old.len(), None), (new.len(), None)));
    let pairs = old_code
        .into_iter()
        .zip(new_code)
        .map(|((old_at, a), (new_at, b))| ((old_at, Some(a)), (new_at, Some(b))));
    for ((old_at, a), (new_at, b)) in pairs.chain(ends) {
        if a != b {
            return None;
        }
        if old[old_from..old_at] != new[new_from..new_at] {
            edits.push(Edit {
                range: ByteOffset(edit.range.start + old_from)
                    ..ByteOffset(edit.range.start + old_at),
                insert: new[new_from..new_at].to_owned(),
            });
        }
        let width = a.map_or(0, char::len_utf8);
        (old_from, new_from) = (old_at + width, new_at + width);
    }
    Some(edits)
}

/// Where `offset` lands after [`layout_edits`]: on the code it was on, or as
/// far into the new spacing as the old and the new agree.
fn offset_after_format(source: &str, edits: &[Edit], offset: usize) -> usize {
    let on_code = source[offset..]
        .chars()
        .next()
        .is_some_and(|ch| !is_layout(ch));
    let (mut removed, mut added) = (0, 0);
    for edit in edits {
        let (start, end) = (edit.range.start.0, edit.range.end.0);
        if offset < start {
            break;
        }
        if offset < end || (offset == end && !on_code) {
            let shared: usize = source[start..offset]
                .chars()
                .zip(edit.insert.chars())
                .take_while(|(old, new)| old == new)
                .map(|(old, _)| old.len_utf8())
                .sum();
            return start + shared + added - removed;
        }
        removed += end - start;
        added += edit.insert.len();
    }
    offset + added - removed
}

fn line_and_column_at(text: &str, offset: usize) -> (usize, usize) {
    let mut safe = offset.min(text.len());
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    let before = &text[..safe];
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let col = before[line_start..].chars().count();
    (line, col)
}

fn offset_for_line_and_column(text: &str, target_line: usize, target_col: usize) -> usize {
    let mut line_start = 0usize;
    for (current_line, segment) in text.split_inclusive('\n').enumerate() {
        if current_line == target_line {
            let line = segment.trim_end_matches(['\r', '\n']);
            let mut offset = line_start;
            for (count, ch) in line.chars().enumerate() {
                if count >= target_col {
                    break;
                }
                offset += ch.len_utf8();
            }
            return offset;
        }
        line_start += segment.len();
    }
    text.len()
}

/// Whether a command changes the document - the ones that, arriving while a
/// panel holds the keyboard, mean the score has been typed into and focus
/// belongs there again.
pub(super) fn edits_document(command: &Command) -> bool {
    matches!(
        command,
        Command::InsertText(_)
            | Command::ReplaceRange { .. }
            | Command::PasteText(_)
            | Command::Newline
            | Command::Indent
            | Command::Outdent
            | Command::DeleteBackward
            | Command::DeleteForward
            | Command::DeleteWordBackward
            | Command::DeleteWordForward
            | Command::ToggleComment
            | Command::Cut
            | Command::Paste
            | Command::Undo
            | Command::Redo
    )
}

#[cfg(test)]
mod tests {
    mod editing {
        //! Tests for `app/editing.rs`.

        use super::super::{layout_edits, offset_after_format};
        use crate::app::*;
        use crate::editor::MemoryClipboard;

        /// In Vim a panel field typing in Insert shows the bar, whatever mode
        /// the score rests in, and Command shows the block. Default editing
        /// keeps the theme's shape.
        #[test]
        fn a_panel_field_in_vim_insert_shows_the_bar_caret() {
            use crate::app::tests::support::{plain_app, press};
            use crate::terminal::CaretShape;
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "// one\n");
            app.ui_settings.caret_shape = CaretShape::BlinkingBlock;
            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
            app.sync_editor_keybindings();
            app.toggle_reference_browse();
            assert!(!app.editor().accepts_typed_text(), "the score is in Normal");
            assert_eq!(app.editor_cursor_shape(), CaretShape::SteadyBlock);

            press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE);
            assert!(app.reference_panel.as_ref().expect("panel").vim_insert());
            assert_eq!(
                app.editor_cursor_shape(),
                CaretShape::SteadyBar,
                "the search types in Insert"
            );

            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Default;
            app.sync_editor_keybindings();
            assert_eq!(
                app.editor_cursor_shape(),
                app.theme.caret_shape(CaretShape::BlinkingBlock),
                "Default keeps the theme's shape"
            );
        }

        /// A client's keys use normal editing with Vim on: what it types at the
        /// end of a line arrives in order, as with Default editing.
        #[test]
        fn a_client_types_in_order_with_vim_on() {
            use crate::app::tests::support::plain_app;
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, _scene) = plain_app(directory.path(), "ab\n");
            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
            app.sync_editor_keybindings();
            // At the end of the line, where Normal's caret rule steps back.
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(crate::editor::ByteOffset(
                    2,
                )))
                .expect("caret");
            for character in "/qq $: s".chars() {
                app.remote_key_event = true;
                let outcome = app.handle_terminal_event(Event::Key(KeyEvent::new(
                    KeyCode::Char(character),
                    KeyModifiers::NONE,
                )));
                app.remote_key_event = false;
                outcome.expect("a client key");
            }
            let source = app.editor().source();
            assert_eq!(source.lines().next(), Some("ab/qq $: s"), "{source}");
            // The next local key acts on the last character typed, as Normal
            // mode reads the caret.
            for key in [KeyCode::Char('i'), KeyCode::Char('Z')] {
                app.handle_terminal_event(Event::Key(KeyEvent::new(key, KeyModifiers::NONE)))
                    .expect("a local key");
            }
            let source = app.editor().source();
            assert_eq!(source.lines().next(), Some("ab/qq $: Zs"), "{source}");
        }

        /// A rendered control is one block: the caret warps over it instead of
        /// resting inside, where it used to silently un-render the widget and
        /// let arrows edit invisible text.
        #[test]
        fn the_caret_warps_over_a_control_instead_of_entering_it() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            let scene = app.scenes.current().id;
            let source = "$: s(\"bd\").velocity(slider(0.5, 0.1, 1))\n";
            app.editor_mut()
                .dispatch(
                    Command::PasteText(source.into()),
                    HistoryMoment(0),
                    &mut MemoryClipboard::default(),
                )
                .expect("seed the score");
            let revision = app.scenes.current().editor.revision();
            app.live_sliders.insert(
                scene,
                LiveSliderSet {
                    revision,
                    sliders: rustel_runtime::ui_events::literal_sliders(
                        &app.scenes.current().editor.source(),
                    ),
                },
            );
            let call = app
                .scenes
                .current()
                .editor
                .source()
                .find("slider(")
                .unwrap();
            // The pill covers `slider(` alone; the numbers stay text.
            let end = call + "slider(".len();

            // Stand just before the call and step Right: the caret lands after
            // the whole block, not one byte into it.
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(call)))
                .expect("place caret");
            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::Right,
                extend: false,
            })
            .expect("move");
            assert_eq!(
                app.editor().primary_selection().head.0,
                end,
                "Right warps to the far edge"
            );

            // And Left from there warps straight back.
            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::Left,
                extend: false,
            })
            .expect("move");
            assert_eq!(
                app.editor().primary_selection().head.0,
                call,
                "Left warps back to the near edge"
            );

            // At either edge the control still answers the keyboard nudge.
            assert!(app.nudge_slider_at_caret(1.0), "nudge from the near edge");
            app.editor_mut()
                .set_selection(crate::editor::Selection::caret(ByteOffset(end)))
                .expect("place caret");
            assert!(app.nudge_slider_at_caret(-1.0), "nudge from the far edge");
        }

        /// A score in another language is not formatted or stacked as
        /// JavaScript, though its text would be stacked as two lanes were it
        /// Strudel.
        #[test]
        fn only_strudel_is_formatted_or_stacked() {
            use crate::app::tests::support::plain_app;

            let initial = "$: s(\"bd\")\n$: s(\"hh\")\n";
            for language in crate::scenes::SCENE_LANGUAGES {
                let directory = tempfile::tempdir().expect("temp dir");
                let (mut app, _scene) = plain_app(directory.path(), "");
                app.scenes
                    .set_current_language(language)
                    .expect("a scene in the language");
                app.scenes.current_mut().editor =
                    crate::editor::Editor::new(initial).expect("editor");
                app.dispatch_editor(Command::SelectAll).expect("select all");
                let strudel = language == Language::Strudel;
                assert_eq!(app.smart_action_offers(), strudel, "{language:?}");
                if strudel {
                    continue;
                }
                app.ui_settings.format.format_on_save = true;
                app.dispatch_bind_action(BindAction::Format, false)
                    .expect("format");
                assert_eq!(app.status, "cannot format: the score is not Strudel");
                assert!(!app.format_current_for_save(), "{language:?}");
                assert_eq!(app.editor().source(), initial, "{language:?}");
            }
        }

        #[test]
        fn format_targets_selected_root_is_undoable_and_supports_format_on_save() {
            use crate::app::tests::support::plain_app;
            use crate::menu::MenuAction;
            use rustel_runtime::{ChainStyle, LaneSpacing};

            let directory = tempfile::tempdir().expect("temp dir");
            let initial = "$: s(\"bd*4\").gain(.8).lpf(1200)\n$: s(\"hh*8\").gain(.4)";
            let (mut app, _scene) = plain_app(directory.path(), "");
            app.scenes.current_mut().editor = crate::editor::Editor::new(initial).expect("editor");
            app.ui_settings.format.options.chain_style = ChainStyle::Multiline;
            app.ui_settings.format.options.blank_lines_between_lanes = LaneSpacing::One;
            let installs = app.next_request_id;

            // A selection in lane 1 formats ONLY lane 1, leaving lane 2 untouched.
            let select_first_lane = |app: &mut App| {
                app.editor_mut()
                    .set_selection(crate::editor::Selection::range(
                        ByteOffset(0),
                        ByteOffset(4),
                    ))
                    .expect("select in lane 1");
            };
            select_first_lane(&mut app);
            app.dispatch_menu_action(MenuAction::Format)
                .expect("format via menu");
            assert_eq!(app.status, "formatted");
            assert_eq!(
                app.next_request_id, installs,
                "formatting does not evaluate"
            );
            assert_eq!(
                app.editor().source(),
                "$: s(\"bd*4\")\n  .gain(.8)\n  .lpf(1200)\n$: s(\"hh*8\").gain(.4)"
            );

            // Second press on the same lane is a clean no-op.
            select_first_lane(&mut app);
            app.dispatch_bind_action(BindAction::Format, false)
                .expect("format via bind action");
            assert_eq!(app.status, "already formatted");

            // One Undo restores the original score verbatim.
            app.dispatch_editor(Command::Undo).expect("undo");
            assert_eq!(app.editor().source(), initial);

            // No selection formats the entire score, and so does Select All.
            let full_formatted =
                "$: s(\"bd*4\")\n  .gain(.8)\n  .lpf(1200)\n\n$: s(\"hh*8\")\n  .gain(.4)\n";
            for select_all in [false, true] {
                app.editor_mut()
                    .set_selection(crate::editor::Selection::caret(ByteOffset(0)))
                    .expect("caret on lane 1");
                if select_all {
                    app.dispatch_editor(Command::SelectAll).expect("select all");
                }
                app.dispatch_bind_action(BindAction::Format, false)
                    .expect("format full score");
                assert_eq!(app.editor().source(), full_formatted);
                app.dispatch_editor(Command::Undo).expect("undo");
                assert_eq!(app.editor().source(), initial);
            }

            // format_on_save formats the whole saved score.
            app.ui_settings.format.format_on_save = true;
            app.save_scene();
            app.wait_for_saves();
            assert_eq!(app.editor().source(), full_formatted);
            let on_disk = std::fs::read_to_string(&app.scenes.current().path).expect("read saved");
            assert_eq!(on_disk, full_formatted);

            // A selected blank line reports nothing to format.
            let with_blank = "$: s(\"bd\")\n\n$: s(\"hh\")\n";
            app.scenes.current_mut().editor =
                crate::editor::Editor::new(with_blank).expect("editor");
            let blank_at = with_blank.find("\n\n").unwrap() + 1;
            app.editor_mut()
                .set_selection(crate::editor::Selection::range(
                    ByteOffset(blank_at),
                    ByteOffset(blank_at + 1),
                ))
                .expect("select the blank line");
            app.format_current_selection();
            assert_eq!(app.status, "nothing to format");
            assert_eq!(app.editor().source(), with_blank);

            // Syntax error on the selected root is refused without modifying the buffer.
            let broken = "$: s(\"bd\"";
            app.scenes.current_mut().editor = crate::editor::Editor::new(broken).expect("editor");
            app.format_current_selection();
            assert!(app.status.starts_with("cannot format:"), "{}", app.status);
            assert_eq!(app.editor().source(), broken);
        }

        /// Many untidy lanes, so a format moves every row after the first.
        fn long_score() -> String {
            (0..30)
                .map(|lane| format!("$: s( \"bd*{lane}\" ).gain( .8 ).lpf( 1200 )\n"))
                .collect()
        }

        fn format_app(directory: &std::path::Path, text: &str, wrap: bool) -> App {
            let (mut app, _scene) = crate::app::tests::support::plain_app(directory, "");
            app.ui_settings.format.options.chain_style = rustel_runtime::ChainStyle::Multiline;
            app.ui_settings.format.options.blank_lines_between_lanes =
                rustel_runtime::LaneSpacing::One;
            let mut editor = crate::editor::Editor::new(text).expect("editor");
            editor.set_view_size(if wrap { 24 } else { 80 }, 10);
            editor.set_wrap(wrap);
            app.scenes.current_mut().editor = editor;
            app
        }

        /// How far down the page the caret is drawn.
        fn caret_page_row(app: &App) -> usize {
            let editor = app.editor();
            editor.screen_row_of_offset(editor.primary_selection().head) - editor.viewport().top_row
        }

        #[test]
        fn format_keeps_the_caret_on_its_code_and_its_row() {
            let source = long_score();
            let at = source.find("bd*15").expect("lane 15") + "bd".len();
            for (wrap, selected) in [(false, 0), (false, 8), (true, 0), (true, 8)] {
                let directory = tempfile::tempdir().expect("temp dir");
                let mut app = format_app(directory.path(), &source, wrap);
                app.editor_mut()
                    .set_selection(crate::editor::Selection::range(
                        ByteOffset(at - selected),
                        ByteOffset(at),
                    ))
                    .expect("select");
                let mut viewport = app.editor().viewport();
                viewport.top_row = app.editor().screen_row_of_offset(ByteOffset(at)) - 4;
                app.editor_mut().set_viewport(viewport);

                app.format_current_selection();
                assert_eq!(app.status, "formatted");
                let caret = app.editor().primary_selection();
                assert!(caret.is_empty());
                assert!(
                    app.editor().source()[caret.head.0..].starts_with("*15"),
                    "wrap {wrap}, selected {selected}: the caret stays on its code"
                );
                assert_eq!(
                    caret_page_row(&app),
                    4,
                    "wrap {wrap}, selected {selected}: the page stays put"
                );
            }
        }

        #[test]
        fn format_does_not_scroll_to_a_caret_off_the_page() {
            let directory = tempfile::tempdir().expect("temp dir");
            let source = long_score();
            let mut app = format_app(directory.path(), &source, false);
            // Select All leaves its caret at the end, far below the page.
            app.dispatch_editor(Command::SelectAll).expect("select all");
            let mut viewport = app.editor().viewport();
            viewport.top_row = 5;
            app.editor_mut().set_viewport(viewport);

            app.format_current_selection();
            assert_eq!(app.status, "formatted");
            let top = app.editor().first_visible_offset().0;
            assert!(
                app.editor().source()[top..].starts_with("$: s(\"bd*5\")"),
                "the same lane is still first on the page"
            );
        }

        #[test]
        fn layout_edits_leave_code_alone_and_refuse_other_changes() {
            let edit = |text: &str, replacement: &str| rustel_runtime::FormatEdit {
                range: 0..text.len(),
                replacement: replacement.to_owned(),
            };
            let source = "f( é,b ).x()";
            let formatted = "f(\n  é,\n  b,\n)\n  .x()\n";
            let edits = layout_edits(source, &edit(source, formatted)).expect("aligned");
            for code in ["f(", "é", "b", ")", ".x"] {
                assert_eq!(
                    offset_after_format(source, &edits, source.find(code).unwrap()),
                    formatted.find(code).unwrap(),
                    "{code}"
                );
            }
            // The end of the text stays on its line, not on a new last one.
            assert_eq!(
                offset_after_format(source, &edits, source.len()),
                formatted.len() - 1
            );
            assert!(layout_edits("a(1)", &edit("a(1)", "a(2)")).is_none());
        }

        /// Update is the save key, so format on save formats what it sends
        /// and writes, and not when the setting is off.
        #[test]
        fn update_formats_when_format_on_save_is_on() {
            for on in [false, true] {
                let directory = tempfile::tempdir().expect("temp dir");
                let source = "$: s( \"bd\" )\n";
                let expected = if on { "$: s(\"bd\")\n" } else { source };
                let mut app = format_app(directory.path(), source, false);
                app.ui_settings.format.format_on_save = on;
                app.dispatch_bind_action(BindAction::Evaluate, false)
                    .expect("update");
                app.wait_for_saves();
                assert_eq!(app.editor().source(), expected);
                let on_disk =
                    std::fs::read_to_string(&app.scenes.current().path).expect("read saved");
                assert_eq!(on_disk, expected);
            }
        }
    }
}
