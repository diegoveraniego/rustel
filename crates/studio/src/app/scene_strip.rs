//! The scene strip: the row of scene chips above the score. This file covers
//! choosing a scene for the focused pane, stepping to the previous or next
//! scene, launching a scene into the playing pane, creating, duplicating,
//! renaming and closing scenes, the per-scene rewind-on-play flag and
//! language, the keys the strip takes while a rename is being typed or a pad
//! is being learned, working out which chip is under the mouse, and what
//! every path onto a scene ends with.

use super::*;

impl App {
    /// Keys the scene strip consumes while it is renaming or learning.
    pub(super) fn handle_strip_key(&mut self, code: KeyCode, primary: bool) -> bool {
        match &mut self.strip_mode {
            SceneStripMode::Idle => false,
            SceneStripMode::Learning => {
                if code == KeyCode::Esc {
                    self.strip_mode = SceneStripMode::Idle;
                    self.status = "learn cancelled".into();
                    self.dirty_frame = true;
                    true
                } else {
                    false
                }
            }
            SceneStripMode::Renaming(draft) => {
                match code {
                    KeyCode::Esc => {
                        self.strip_mode = SceneStripMode::Idle;
                        self.status = "rename cancelled".into();
                    }
                    KeyCode::Enter => {
                        let name = draft.clone();
                        self.finish_rename(&name);
                    }
                    KeyCode::Backspace => {
                        self.rename_untouched = false;
                        draft.pop();
                    }
                    KeyCode::Char(character) if !primary && draft.chars().count() < 40 => {
                        // The old name is shown as a starting point; typing
                        // replaces it, as a selected name would be.
                        if self.rename_untouched {
                            draft.clear();
                            self.rename_untouched = false;
                        }
                        draft.push(character);
                    }
                    _ => {}
                }
                self.dirty_frame = true;
                true
            }
        }
    }

    /// Put another scene in the focused pane. Nothing about playback
    /// changes: the engine keeps sounding whatever it was given. A scene
    /// already showing in the other pane is not opened twice; the caret
    /// goes there instead.
    pub(super) fn select_scene(&mut self, index: usize) -> bool {
        // A slider armed in one scene must not catch arrows meant for
        // another.
        self.armed_slider = None;
        let Some(scene) = self.scenes.scenes().get(index) else {
            return false;
        };
        let id = scene.id;
        // A tape has the studio to itself: choosing a score leaves the
        // replay view first, and finds the score again once the tape is
        // gone from the set.
        if self.replay_view.is_some() && !self.scenes.get(id).is_some_and(|scene| scene.is_replay())
        {
            self.close_replay();
            let Some(index) = self.scenes.index_of(id) else {
                return false;
            };
            return self.select_scene(index);
        }
        if let Some(other) = self.panes.iter().position(|pane| pane.scene == id)
            && other != self.focused
        {
            self.focus_pane(other);
            return true;
        }
        if !self.scenes.select(index) {
            return false;
        }
        self.close_smart_action_on_scene_change();
        self.note_scene_visit(id);
        self.panes[self.focused].scene = id;
        self.strip_mode = SceneStripMode::Idle;
        self.invalidate_maps();
        self.end_pointer_gesture();
        self.rebuild_slider_spans();
        self.sync_reference_compat();
        self.settle_focus();
        self.lint_pending = true;
        // Which tab has the caret is part of how the set was left, so the
        // set file takes it now rather than at some tidy moment that a
        // crash or a kill would never reach.
        self.persist_manifest();
        let scene = self.scenes.current();
        self.status = format!("scene {} - {}", index + 1, scene.name());
        self.dirty_frame = true;
        true
    }

    pub(super) fn step_scene(&mut self, delta: isize) {
        if self.replay_view.is_some() {
            self.status = format!(
                "the tape has the studio to itself - {} goes back to the set",
                self.shortcut_or_menu(BindAction::CloseScene, "Scene > Close scene")
            );
            self.dirty_frame = true;
            return;
        }
        let len = self.scenes.len();
        if len < 2 {
            self.status = format!(
                "this set has one scene - {} adds another",
                self.shortcut_or_menu(BindAction::NewScene, "Scene > New scene")
            );
            self.dirty_frame = true;
            return;
        }
        // Cycling replaces only the focused pane. It skips the scene in the
        // other pane, so that pane and the musician's caret stay where they
        // were.
        let current = self.scenes.current_index() as isize;
        let next = (1..len).find_map(|offset| {
            let index =
                (current + delta.signum() * offset as isize).rem_euclid(len as isize) as usize;
            let id = self.scenes.scenes()[index].id;
            (!self.panes.iter().any(|pane| pane.scene == id)).then_some(index)
        });
        if let Some(next) = next {
            self.select_scene(next);
        } else {
            self.status = format!(
                "both scenes are already open - {} adds another",
                self.shortcut_or_menu(BindAction::NewScene, "Scene > New scene")
            );
            self.dirty_frame = true;
        }
    }

    /// Play a scene: what a pad or a Shift+click does. It lands in the pane
    /// the last update came from, so the pane you are writing in is left
    /// alone - unless nothing has played yet, in which case it is this one.
    /// It launches the way the settings say: on the next cycle line, or now
    /// when `launch on` is off.
    pub(super) fn launch_scene(&mut self, index: usize) -> Result<(), RuntimeError> {
        // A prebake is setup, not music: there is nothing here to launch.
        if let Some(scope) = self
            .scenes
            .scenes()
            .get(index)
            .and_then(super::super::scenes::Scene::prebake)
        {
            self.select_scene(index);
            self.status = format!(
                "{} is setup - {} applies it",
                scope.tab_name(),
                self.keybinds.hint(BindAction::Evaluate)
            );
            self.dirty_frame = true;
            return Ok(());
        }
        let launch = match self.ui_settings.quantise.unit_cycles() {
            Some(unit_cycles) => Launch::Quantised { unit_cycles },
            None => Launch::Now,
        };
        let target = self
            .playing_pane
            .filter(|pane| *pane < self.panes.len())
            .unwrap_or(self.focused);
        if target != self.focused {
            self.focus_pane(target);
        }
        self.select_scene(index);
        self.evaluate_with(LaunchRequest {
            launch,
            ..LaunchRequest::default()
        })
    }

    pub(super) fn new_scene(&mut self, duplicate: bool) {
        // A new scene is the set's; a tape gives the studio back first.
        if self.replay_view.is_some() && !duplicate {
            self.close_replay();
        }
        if duplicate && self.scenes.current().is_replay() {
            self.status = format!(
                "a replay is a tape, not a score - {} makes an empty scene",
                self.shortcut_or_menu(BindAction::NewScene, "Scene > New scene")
            );
            self.dirty_frame = true;
            return;
        }
        // Duplicating setup into a score would make a score of something
        // that plays nothing.
        if duplicate && let Some(scope) = self.current_prebake() {
            self.status = format!(
                "{} is setup, not a score - {} makes an empty scene",
                scope.tab_name(),
                self.shortcut_or_menu(BindAction::NewScene, "Scene > New scene")
            );
            self.dirty_frame = true;
            return;
        }
        let source = if duplicate {
            self.editor().source()
        } else {
            String::new()
        };
        let created = if duplicate {
            self.scenes.duplicate_current(&source)
        } else {
            // A new scene is written in the language of the one it follows.
            let language = self.scenes.current().language();
            self.scenes.create(&source, language)
        };
        match created {
            Ok(id) => {
                let index = self.scenes.current_index();
                self.panes[self.focused].scene = id;
                self.reconcile_panes();
                self.end_pointer_gesture();
                self.strip_mode = SceneStripMode::Idle;
                self.rebuild_slider_spans();
                self.persist_manifest();
                self.refresh_set_panel(None);
                // A new scene is there to be written, so the keyboard goes
                // to it, not to a panel that held it before.
                self.focus = Focus::Editor;
                self.settle_focus();
                self.status = format!(
                    "scene {} - {} ({}, written beside the set); {} names it",
                    index + 1,
                    self.scenes.current().name(),
                    if duplicate { "a copy" } else { "empty" },
                    self.shortcut_or_menu(BindAction::RenameScene, "Scene > Rename scene")
                );
            }
            // A full set is not a fault: it is a thing to do something
            // about, like every other refusal the status line carries. It
            // used to take the red ribbon, which is sticky, and so stayed
            // up long after scenes had been closed and the set had room
            // again. A real failure to write one still gets the ribbon.
            Err(SceneError::Full) => {
                self.status = format!("{} - close one first", SceneError::Full);
            }
            Err(error) => self.set_error(ErrorOwner::Interface, error.to_string()),
        }
        self.dirty_frame = true;
    }

    pub(super) fn begin_rename(&mut self) {
        if self.scenes.current().is_replay() {
            self.status = "a replay is named by its tape".into();
            self.dirty_frame = true;
            return;
        }
        // A prebake's name says which of the two it is. There is no third.
        if let Some(scope) = self.current_prebake() {
            self.status = format!("{} keeps its name", scope.tab_name());
            self.dirty_frame = true;
            return;
        }
        let name = self.scenes.current().name();
        self.disarm_slider();
        self.strip_mode = SceneStripMode::Renaming(name);
        self.rename_untouched = true;
        self.status = "renaming - type the new name, Enter keeps it, Esc cancels".into();
        self.dirty_frame = true;
    }

    pub(super) fn finish_rename(&mut self, name: &str) {
        let before = self.scenes.current().name();
        let scene_id = self.scenes.current().id;
        let dirty = self.scenes.current().dirty;
        let source = Arc::<str>::from(self.scenes.current().editor.source());
        match self.scenes.rename_current(name) {
            Ok(()) => {
                self.refresh_set_panel(None);
                let after = self.scenes.current().name();
                self.strip_mode = SceneStripMode::Idle;
                // An in-flight save still targets the old path. Queue a write
                // to the renamed file so the scene the strip shows is the one
                // that receives the bytes; handle_save_result ignores a
                // completion whose path no longer matches.
                if dirty || before != after {
                    self.write_scene(scene_id, source);
                }
                self.persist_manifest();
                self.status = if before == after {
                    format!("scene stays {after:?}")
                } else {
                    format!("renamed {before:?} to {after:?}")
                };
            }
            Err(error) => {
                // Restore the actual name. Keep rename mode active so the
                // next character replaces the name and leaves the score intact.
                self.strip_mode = SceneStripMode::Renaming(before.clone());
                self.rename_untouched = true;
                self.set_error(
                    ErrorOwner::Interface,
                    format!("could not rename {before:?}: {error}"),
                );
            }
        }
        self.dirty_frame = true;
    }

    /// Bring the current score's file name in line with its `@title` field,
    /// when the setting asks for it. Runs where an update saves the score,
    /// before the save is queued, so the write lands on the renamed file and
    /// no in-flight write can land beside it under the old name: a busy save
    /// worker leaves the name to the next update. A score with no `@title`,
    /// or one that already names its file, is left alone without a word.
    pub(super) fn sync_name_from_metadata(&mut self) {
        if !self.ui_settings.sync_name_from_metadata {
            return;
        }
        let scene = self.scenes.current();
        if !scene.is_score() {
            return;
        }
        let meta = crate::metadata::ScoreMeta::parse(&scene.editor.source(), scene.language());
        let (before, title) = (
            scene.name().to_owned(),
            meta.first("title").map(str::to_owned),
        );
        let Some(name) = title.as_deref().and_then(crate::scenes::sanitize_name) else {
            return;
        };
        if name == before || !self.save_worker.idle() {
            return;
        }
        match self.scenes.rename_current(&name) {
            Ok(()) => {
                let after = self.scenes.current().name();
                self.refresh_set_panel(None);
                self.persist_manifest();
                self.status = format!("renamed {before:?} to {after:?} - its @title");
            }
            // A refusal is ribboned rather than said in the status line: the
            // save that follows this update lands its own "saved" notice a
            // moment later, and a line would be gone before it was read. The
            // ribbon stays until something else is said.
            Err(error) => self.set_error(
                ErrorOwner::Interface,
                format!("could not rename {before:?} to its @title: {error}"),
            ),
        }
        self.dirty_frame = true;
    }

    /// With sync with score metadata on, bring a scene's `@lang` field in
    /// line with the language the menu gave it, as one edit: see
    /// [`crate::metadata::lang_field_edit`]. The caret keeps its place in the
    /// text.
    fn match_lang_field(&mut self, scene: SceneId, language: Language) {
        if !self.ui_settings.sync_name_from_metadata {
            return;
        }
        let Some(entry) = self.scenes.get(scene) else {
            return;
        };
        let source = entry.editor.source();
        let Some((range, text)) = crate::metadata::lang_field_edit(&source, language) else {
            return;
        };
        let caret = entry.editor.primary_selection().head.0;
        let caret = if caret >= range.end {
            caret + text.len() - range.len()
        } else {
            caret.min(range.start)
        };
        if self.replace_range_in_scene(scene, range, &text).is_some()
            && let Some(entry) = self.scenes.get_mut(scene)
        {
            let _ = entry.editor.set_selection(crate::editor::Selection::caret(
                crate::editor::ByteOffset(caret),
            ));
        }
    }

    /// The language a score's `@lang` field names for `source`, when the
    /// setting asks for it and the scene is written in another one. Mini is
    /// never named this way: a mini-notation text has no comment to hold the
    /// field.
    pub(super) fn declared_language(&self, id: SceneId, source: &str) -> Option<Language> {
        if !self.ui_settings.sync_name_from_metadata || self.scenes.current().id != id {
            return None;
        }
        let scene = self.scenes.current();
        if !scene.is_score() {
            return None;
        }
        let language = crate::metadata::declared_language(source)?;
        (crate::scenes::SCENE_LANGUAGES.contains(&language) && language != scene.language())
            .then_some(language)
    }

    /// Give the file of the scene `id` `language`. A save in flight lands
    /// first, so none writes the old name again. What sounds of the scene
    /// was read in its old language, so its next update reads the text again.
    fn write_scene_in(&mut self, id: SceneId, language: Language) -> Result<(), SceneError> {
        let changes = self
            .scenes
            .get(id)
            .is_some_and(|scene| scene.language() != language);
        if changes {
            self.wait_for_saves();
        }
        self.scenes.set_language(id, language)?;
        if changes {
            // The same text reads otherwise in another language.
            self.lint_pending = true;
            if self.audible_scene == Some(id) {
                self.installed_revision = None;
            }
        }
        Ok(())
    }

    /// Write the current score in the language its `@lang` field names: its
    /// file takes that extension. False when the file cannot take it, which
    /// is ribboned like a refused `@title`.
    pub(super) fn write_current_in_declared(&mut self, language: Language) -> bool {
        let (id, name) = {
            let scene = self.scenes.current();
            (scene.id, scene.name().to_owned())
        };
        let written = match self.write_scene_in(id, language) {
            Ok(()) => {
                self.refresh_set_panel(None);
                self.persist_manifest();
                self.status = format!("{name:?} is written in {} - its @lang", language.label());
                true
            }
            Err(error) => {
                self.set_error(
                    ErrorOwner::Interface,
                    format!(
                        "could not write {name:?} in {} - its @lang: {error}",
                        language.label()
                    ),
                );
                false
            }
        };
        self.dirty_frame = true;
        written
    }

    pub(super) fn close_scene(&mut self) {
        if let Some(scope) = self.current_prebake() {
            return self.close_prebake(scope);
        }
        if self.scenes.current().is_replay() {
            return self.close_replay();
        }
        self.close_score(self.scenes.current().id, None);
    }

    /// The close-scene chord: over the set panel it closes the selected
    /// score, elsewhere the current scene.
    pub(super) fn close_scene_here(&mut self) {
        if self.focus == Focus::Panel(PanelKind::Set) && self.set_prompt.is_none() {
            self.close_selected_set_file();
        } else {
            self.close_scene();
        }
    }

    /// Ctrl+W over the set panel: close the selected score's tab, which
    /// need not be the one on screen. The row stays selected, now closed.
    pub(super) fn close_selected_set_file(&mut self) {
        let Some(panel) = self.set_panel.as_mut() else {
            return;
        };
        // Any other key calls a pending delete off, and so does this one.
        panel.deleting = None;
        let selected = panel
            .selected_file()
            .map(|file| (file.name.clone(), file.path.clone(), file.open));
        match selected {
            Some((_, path, Some(id))) => self.close_score(id, Some(path)),
            Some((name, _, None)) => {
                self.status = format!("{name:?} is not open");
                self.dirty_frame = true;
            }
            None => {
                self.status = "select a score to close its tab".into();
                self.dirty_frame = true;
            }
        }
    }

    /// Close a score's tab, the current one or another. `keep` is the set
    /// panel row to select afterwards; `None` selects the current scene's.
    fn close_score(&mut self, id: SceneId, keep: Option<PathBuf>) {
        // Closing a scene in a room leaves the room, which the others see:
        // the first close asks, the second goes.
        if self.closing_leaves_session(id) {
            return;
        }
        // A dirty scene is written before it closes, and the file stays in
        // the folder. A scene that cannot be written stays open: its text is
        // nowhere else, and the save error says why.
        let Some(scene) = self.scenes.get(id) else {
            return;
        };
        let path = scene.path.clone();
        if scene.dirty {
            let source = Arc::<str>::from(scene.editor.source());
            self.write_scene(id, source);
            self.wait_for_saves();
            if let Some(scene) = self.scenes.get(id).filter(|scene| scene.unsaved()) {
                self.status = format!(
                    "{:?} is not closed - its text could not be saved",
                    scene.name()
                );
                self.dirty_frame = true;
                return;
            }
        }
        // The file stays as the tab leaves it, with the saves of its own.
        self.note_own_write(&path);
        if self.scenes.score_count() == 1 {
            // Keep a score available while closing the old one normally.
            let current = self.scenes.current().id;
            let language = self.scenes.get(id).map_or_else(
                || self.scenes.current().language(),
                |scene| scene.language(),
            );
            if let Err(error) = self.scenes.create("", language) {
                self.set_error(ErrorOwner::Interface, error.to_string());
                self.dirty_frame = true;
                return;
            }
            if let Some(index) = self.scenes.index_of(current) {
                self.scenes.select(index);
            }
        }
        let was_current = self.scenes.current().id == id;
        match self.scenes.close(id) {
            Ok(closed) => {
                self.forget_scene(closed.id);
                self.reconcile_panes();
                if was_current {
                    self.land_on_current_scene();
                } else {
                    self.strip_mode = SceneStripMode::Idle;
                    self.rebuild_slider_spans();
                }
                self.persist_manifest();
                // Reopening the file will not restore a pad attached to this tab.
                let pad = if closed.pad.is_some() {
                    " · its pad is forgotten"
                } else {
                    ""
                };
                self.status = format!(
                    "closed {:?} - its file stays in the set; {} lists it{pad}",
                    closed.name(),
                    self.keybinds.hint(BindAction::SetPanel)
                );
                self.refresh_set_panel(keep);
            }
            Err(error) => self.set_error(ErrorOwner::Interface, error.to_string()),
        }
        self.dirty_frame = true;
    }

    /// Flip whether this scene is played from its own cycle zero.
    ///
    /// `Scene ▸ Rewind on play`, ^⇧U, and the ⟲ the chip wears when it is
    /// on. The flag belongs to the scene and is written into the set
    /// file, so one pad mapped to one scene plays it the way that scene
    /// wants to be played - there is no second pad for the rewinding
    /// kind, and no setting that quietly changes what every key does.
    pub(super) fn toggle_scene_rewind(&mut self) {
        if !self.current_scene_capabilities().allow_eval_restart {
            self.status = "rewind on play is unavailable in strudel-subset collab sessions".into();
            self.dirty_frame = true;
            return;
        }
        if self.scenes.current().is_replay() {
            self.status = "a replay is on its own clock - there is nothing to rewind".into();
            self.dirty_frame = true;
            return;
        }
        let Some(rewinds) = self.scenes.toggle_rewind() else {
            if let Some(scope) = self.current_prebake() {
                self.status = format!("{} is setup, not a scene that plays", scope.tab_name());
                self.dirty_frame = true;
            }
            return;
        };
        self.persist_manifest();
        let name = self.scenes.current().name();
        self.status = if rewinds {
            format!("{name:?} plays from its own cycle 0 \u{21ba}")
        } else {
            format!("{name:?} joins the cycle already running")
        };
        self.dirty_frame = true;
    }

    /// Write the scene on screen in `language`: its file takes that
    /// language's extension, so the file stays the one place that says it.
    pub(super) fn set_scene_language(&mut self, language: Language) {
        self.set_language_of(self.scenes.current().id, language);
    }

    /// Write the scene `scene_id` in `language`: its file takes that
    /// extension, and the set remembers it.
    pub(super) fn set_language_of(&mut self, scene_id: SceneId, language: Language) {
        let Some(scene) = self.scenes.get(scene_id) else {
            return;
        };
        let (name, dirty) = (scene.name(), scene.dirty);
        let source = Arc::<str>::from(scene.editor.source());
        match self.write_scene_in(scene_id, language) {
            Ok(()) => {
                // The text the editor holds goes to the renamed file.
                if dirty {
                    self.write_scene(scene_id, source);
                }
                self.refresh_set_panel(None);
                self.persist_manifest();
                self.match_lang_field(scene_id, language);
                if self.scenes.current().id == scene_id
                    && self.scene_capabilities(scene_id).allow_auto_evaluate
                {
                    self.auto_evaluate_due = true;
                }
                self.status = format!("{name:?} is written in {}", language.label());
            }
            Err(error) => self.set_error(
                ErrorOwner::Interface,
                format!("could not write {name:?} in {}: {error}", language.label()),
            ),
        }
        self.dirty_frame = true;
    }

    pub(super) fn scene_chip_at(&self, x: u16, y: u16) -> Option<usize> {
        let hit = view::scene_strip_hits(self.regions.scenes, &self.scene_chips())
            .iter()
            .position(|hit| within(*hit, x, y))?;
        // Under a tape the strip holds the tape's chip alone; its scene
        // is wherever the set keeps it.
        if self.replay_view.is_some() {
            return self
                .scenes
                .scenes()
                .iter()
                .position(|scene| scene.is_replay());
        }
        Some(hit)
    }

    /// What every path onto a scene ends with: the focused pane shows the
    /// set's current scene, and everything laid out for the old one is
    /// built again for this one.
    pub(super) fn land_on_current_scene(&mut self) {
        self.close_smart_action_on_scene_change();
        let id = self.scenes.current().id;
        self.panes[self.focused].scene = id;
        // Reopening a tab from the set panel gives it a new id; count that
        // visit when ordering recently used tabs.
        self.note_scene_visit(id);
        self.strip_mode = SceneStripMode::Idle;
        self.armed_slider = None;
        self.invalidate_maps();
        self.end_pointer_gesture();
        self.rebuild_slider_spans();
        self.sync_reference_compat();
        self.settle_focus();
        self.lint_pending = true;
        self.dirty_frame = true;
    }

    /// The strip's chips, as drawn and as hit-tested.
    pub(super) fn scene_chips(&self) -> Vec<SceneChip> {
        let playing_scene = self.is_playing().then_some(self.audible_scene).flatten();
        // Under a tape the strip is the tape's alone.
        self.scenes
            .scenes()
            .iter()
            .enumerate()
            .filter(|(_, scene)| self.replay_view.is_none() || scene.is_replay())
            .map(|(index, scene)| SceneChip {
                prebake: scene.prebake(),
                replay: scene.is_replay(),
                name: scene.name(),
                current: index == self.scenes.current_index(),
                // The chip wears the colour of the pane that shows it. A click
                // on one in the other pane moves the caret there.
                pane: self.panes.iter().position(|shown| shown.scene == scene.id),
                playing: playing_scene == Some(scene.id),
                dirty: scene.dirty,
                rewind: scene.rewind && self.scene_capabilities(scene.id).allow_eval_restart,
                collab: self.collab_chip_for(scene.id),
                web_compat: self.scene_is_web_strudel_compat(scene),
                pad: scene.pad.map(Pad::label),
                errors: self.lint.get(&scene.id).is_some_and(|result| {
                    result.input_channels == self.lint_input_channels() && lint_has_problems(result)
                }),
                armed: (self.launch_arming.armed_scene() == Some(scene.id))
                    .then(|| {
                        self.snapshot
                            .as_ref()
                            .and_then(|snapshot| snapshot.launch)
                            .map(|launch| launch.cycles_left)
                    })
                    .flatten(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    mod scene_strip {
        //! Tests for `app/scene_strip.rs`.

        use crate::app::*;

        /// A new scene is written in the current scene's language: the
        /// default language in Settings only starts a new set.
        #[test]
        fn a_new_scene_takes_the_language_of_the_current_one() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.default_language = Language::Tidal;
            app.set_scene_language(Language::Mondo);
            app.new_scene(false);
            assert_eq!(app.scenes.current().language(), Language::Mondo);
            app.set_scene_language(Language::Strudel);
            app.new_scene(false);
            assert_eq!(app.scenes.current().language(), Language::Strudel);
        }

        /// Ctrl+N over an open reference gives the keyboard to the new
        /// scene, and the reference stays open.
        #[test]
        fn a_new_scene_takes_the_keyboard() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.toggle_reference_at_caret();
            assert_eq!(app.focus, Focus::Panel(PanelKind::Reference));

            crate::app::tests::support::press(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
            crate::app::tests::support::type_text(&mut app, "xy");
            assert_eq!(app.editor().source(), "xy");
            assert!(app.reference_panel.is_some());
        }

        /// A rename moves the scene file and saves its new path in the manifest.
        #[test]
        fn renaming_a_new_scene_keeps_its_file_and_manifest_in_step() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.new_scene(false);
            let old_path = directory.path().join("scene 1.strudel");
            let new_path = directory.path().join("buffy-tmp.strudel");
            assert!(old_path.exists(), "new scenes are written at once");

            app.begin_rename();
            crate::app::tests::support::type_text(&mut app, "buffy-tmp");
            crate::app::tests::support::press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(matches!(app.strip_mode, SceneStripMode::Idle));
            assert_eq!(app.scenes.current().path, new_path);
            assert!(new_path.exists(), "rename moved the empty file");
            assert!(!old_path.exists(), "the old path was left behind");

            let manifest = crate::scenes::SetManifest::load(directory.path()).expect("set file");
            assert_eq!(manifest.current.as_deref(), Some("buffy-tmp.strudel"));
            assert_eq!(manifest.scenes[1].file, "buffy-tmp.strudel");

            app.dispatch_editor(Command::InsertText("// saved after rename\n".into()))
                .expect("edit renamed scene");
            app.dispatch_editor(Command::Evaluate)
                .expect("update renamed scene");
            app.wait_for_saves();
            assert_eq!(
                std::fs::read_to_string(&new_path).unwrap(),
                "// saved after rename\n"
            );
            assert!(
                !old_path.exists(),
                "an update did not recreate the old file"
            );

            assert!(app.select_scene(0));
            assert!(app.select_scene(1));
            assert_eq!(app.scenes.current().name(), "buffy-tmp");
            let reopened =
                crate::scenes::SceneSet::open(directory.path(), "starter").expect("reopen");
            assert_eq!(reopened.current().path, new_path);
            assert_eq!(
                reopened.current().editor.source(),
                "// saved after rename\n"
            );
        }

        /// With the setting on, an update brings the score's file name in
        /// line with its `@title`: the rename lands before the save is
        /// queued, so nothing is written under the old name. A title another
        /// file holds is refused in a ribbon, and the score keeps its
        /// own name.
        #[test]
        fn an_update_renames_the_score_to_its_title_when_the_setting_is_on() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.sync_name_from_metadata = true;
            app.new_scene(false);
            let old_path = directory.path().join("scene 1.strudel");
            let titled = directory.path().join("night drive.strudel");

            // No @title: the save lands and the name stays.
            app.dispatch_editor(Command::InsertText("$: s(\"bd\")\n".into()))
                .expect("edit");
            app.dispatch_editor(Command::Evaluate).expect("update");
            app.wait_for_saves();
            assert_eq!(app.scenes.current().name(), "scene 1");
            assert!(old_path.exists());

            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::DocumentStart,
                extend: false,
            })
            .expect("top");
            app.dispatch_editor(Command::InsertText("/*\n@title night drive\n*/\n".into()))
                .expect("edit");
            app.dispatch_editor(Command::Evaluate).expect("update");
            app.wait_for_saves();
            assert_eq!(app.scenes.current().name(), "night drive");
            assert!(titled.exists(), "the file was renamed");
            assert!(!old_path.exists(), "the old name was left behind");
            assert_eq!(
                std::fs::read_to_string(&titled).unwrap(),
                "/*\n@title night drive\n*/\n$: s(\"bd\")\n",
                "the save landed on the renamed file"
            );

            // A title another file holds is ribboned, the way a refused
            // rename from the strip is: nothing failed, the title just
            // cannot have that name, and the score keeps its own.
            std::fs::write(directory.path().join("taken.strudel"), "// another file")
                .expect("occupied target");
            app.dispatch_editor(Command::Move {
                motion: crate::editor::Motion::DocumentStart,
                extend: false,
            })
            .expect("top");
            app.dispatch_editor(Command::InsertText("/*\n@title taken\n*/\n".into()))
                .expect("edit");
            app.dispatch_editor(Command::Evaluate).expect("update");
            app.wait_for_saves();
            assert_eq!(app.scenes.current().name(), "night drive", "the name stays");
            let error = app.errors.visible().expect("the refusal is reported");
            assert!(
                error.contains(
                    r#"could not rename "night drive" to its @title: "taken" is already in use"#
                ),
                "{error}"
            );
            assert_eq!(
                std::fs::read_to_string(&titled).unwrap(),
                "/*\n@title taken\n*/\n/*\n@title night drive\n*/\n$: s(\"bd\")\n"
            );
        }

        /// With the setting on, an update writes the score in the language
        /// its `@lang` field names, once the text is clean in it: the file
        /// takes the extension and the update is read in that language. A
        /// text that is not, `@lang mini` and the setting off rename nothing.
        #[test]
        fn an_update_writes_the_score_in_its_lang() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.sync_name_from_metadata = true;
            app.new_scene(false);
            let strudel = directory.path().join("scene 1.strudel");
            let mondo = directory.path().join("scene 1.mondo");
            let update = |app: &mut App, text: &str| {
                app.dispatch_editor(Command::SelectAll).expect("select all");
                app.dispatch_editor(Command::InsertText(text.into()))
                    .expect("edit");
                app.dispatch_editor(Command::Evaluate).expect("update");
                app.wait_for_saves();
            };

            // A mini-notation text cannot hold the field, so it names nothing.
            update(&mut app, "// @lang mini\n$: s(\"bd\")\n");
            assert_eq!(app.scenes.current().language(), Language::Strudel);
            assert!(strudel.exists());

            // Not clean as Mondo: refused, and the name stays.
            update(&mut app, "// @lang mondo\ns [bd\n");
            assert_eq!(app.scenes.current().language(), Language::Strudel);
            assert!(strudel.exists() && !mondo.exists());

            update(&mut app, "// @lang mondo\ns [bd sd]\n");
            assert_eq!(app.scenes.current().language(), Language::Mondo);
            assert!(!strudel.exists(), "the old name was left behind");
            assert_eq!(
                std::fs::read_to_string(&mondo).unwrap(),
                "// @lang mondo\ns [bd sd]\n",
                "the save landed on the renamed file"
            );

            update(&mut app, "// @lang strudel\n$: s(\"bd\")\n");
            assert_eq!(app.scenes.current().language(), Language::Strudel);
            assert!(strudel.exists() && !mondo.exists());

            update(&mut app, "-- @lang tidal\nd1 $ s \"bd\"\n");
            assert_eq!(app.scenes.current().language(), Language::Tidal);
            update(&mut app, "// @lang strudel\n$: s(\"bd\")\n");
            assert_eq!(app.scenes.current().language(), Language::Strudel);

            app.ui_settings.sync_name_from_metadata = false;
            update(&mut app, "// @lang mondo\ns [bd sd]\n");
            assert_eq!(app.scenes.current().language(), Language::Strudel);
        }

        /// Scene > Save writes a score in its `@lang`, and the check reads it
        /// again in that language.
        #[test]
        fn a_save_in_its_lang_checks_the_score_again() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.sync_name_from_metadata = true;
            app.new_scene(false);
            app.dispatch_editor(Command::InsertText(
                "-- @lang tidal\nd1 $ s \"bd\"\n".into(),
            ))
            .expect("edit");
            app.lint_pending = false;
            app.save_scene();
            assert_eq!(app.scenes.current().language(), Language::Tidal);
            assert!(
                app.lint_pending,
                "the Strudel verdict stays on a Tidal score"
            );
        }

        /// With the setting on, a Scene menu language rewrites the score's
        /// `@lang` field, in Tidal's comment marker for Tidal, and Mini, with
        /// no comment to hold it, drops its line, as one undoable edit. With
        /// it off, the field stays.
        #[test]
        fn the_scene_menu_rewrites_the_lang_field() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.new_scene(false);
            app.dispatch_editor(Command::InsertText("// @lang strudel\ns [bd sd]\n".into()))
                .expect("edit");

            app.set_scene_language(Language::Mondo);
            assert_eq!(app.editor().source(), "// @lang mondo\ns [bd sd]\n");

            app.set_scene_language(Language::Mini);
            assert_eq!(app.editor().source(), "s [bd sd]\n");
            app.dispatch_editor(Command::Undo).expect("undo");
            assert_eq!(app.editor().source(), "// @lang mondo\ns [bd sd]\n");

            app.set_scene_language(Language::Tidal);
            assert_eq!(app.editor().source(), "-- @lang tidal\ns [bd sd]\n");
            app.set_scene_language(Language::Strudel);
            assert_eq!(app.editor().source(), "// @lang strudel\ns [bd sd]\n");

            app.ui_settings.sync_name_from_metadata = false;
            app.set_scene_language(Language::Mondo);
            assert_eq!(app.editor().source(), "// @lang strudel\ns [bd sd]\n");
        }

        /// Ctrl+/ comments a line the way the scene's language does.
        #[test]
        fn a_comment_follows_the_scene_language() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.sync_name_from_metadata = false;
            app.new_scene(false);
            app.dispatch_editor(Command::InsertText("d1 $ s \"bd\"".into()))
                .expect("edit");

            for (language, commented) in [
                (Language::Tidal, "-- d1 $ s \"bd\""),
                (Language::Strudel, "// d1 $ s \"bd\""),
            ] {
                app.set_scene_language(language);
                app.dispatch_editor(Command::ToggleComment)
                    .expect("comment");
                assert_eq!(app.editor().source(), commented, "{language:?}");
                app.dispatch_editor(Command::ToggleComment)
                    .expect("uncomment");
                assert_eq!(app.editor().source(), "d1 $ s \"bd\"", "{language:?}");
            }
        }

        /// The setting can be turned off: with it off, a title names no
        /// file.
        #[test]
        fn a_title_names_no_file_when_the_setting_is_off() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.ui_settings.sync_name_from_metadata = false;
            app.new_scene(false);
            app.dispatch_editor(Command::InsertText(
                "/*\n@title night drive\n*/\n$: s(\"bd\")\n".into(),
            ))
            .expect("edit");
            app.dispatch_editor(Command::Evaluate).expect("update");
            app.wait_for_saves();
            assert_eq!(app.scenes.current().name(), "scene 1");
            assert!(directory.path().join("scene 1.strudel").exists());
        }

        /// A failed rename restores the actual name and keeps edits in rename mode.
        #[test]
        fn a_failed_rename_shows_the_name_the_scene_still_has() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.new_scene(false);
            let old_path = app.scenes.current().path.clone();
            std::fs::write(directory.path().join("taken.strudel"), "// another file")
                .expect("occupied target");

            app.begin_rename();
            crate::app::tests::support::type_text(&mut app, "taken");
            crate::app::tests::support::press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

            let error = app.errors.visible().expect("the refusal is reported");
            assert!(error.contains(r#"could not rename "scene 1""#), "{error}");
            assert!(
                matches!(&app.strip_mode, SceneStripMode::Renaming(draft) if draft == "scene 1")
            );
            assert_eq!(app.scenes.current().path, old_path);
            assert_eq!(app.scenes.current().name(), "scene 1");
            let manifest = crate::scenes::SetManifest::load(directory.path()).expect("set file");
            assert_eq!(manifest.current.as_deref(), Some("scene 1.strudel"));

            let score = app.editor().source();
            crate::app::tests::support::type_text(&mut app, "other");
            assert_eq!(app.editor().source(), score, "the score was edited");
            assert!(matches!(&app.strip_mode, SceneStripMode::Renaming(draft) if draft == "other"));
            crate::app::tests::support::press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.wait_for_saves();
            assert!(matches!(app.strip_mode, SceneStripMode::Idle));
            assert_eq!(app.scenes.current().name(), "other");
            assert_eq!(app.editor().source(), score);
            assert!(directory.path().join("other.strudel").exists());
            assert!(!old_path.exists());
        }

        /// A copy of a scene numbered at the top of the range takes the last number
        /// instead of overflowing past it.
        #[test]
        fn duplicating_the_highest_numbered_scene_does_not_overflow() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            let name = format!("x {}", usize::MAX - 1);
            app.finish_rename(&name);
            app.new_scene(true);
            assert_eq!(app.scenes.current().name(), format!("x {}", usize::MAX));
        }

        /// An unrelated orphan must not make the first copy generic, and a
        /// same-name orphan must be kept when later copies continue the sequence.
        #[test]
        fn duplicate_uses_the_source_name_without_replacing_an_orphan() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.finish_rename("encore");
            let source = app.editor().source();
            let unrelated_orphan = directory.path().join("scene 2.strudel");
            std::fs::write(&unrelated_orphan, "// unrelated orphan\n").expect("orphan file");

            app.new_scene(true);
            assert_eq!(app.scenes.current().name(), "encore 2");
            assert_eq!(app.editor().source(), source);
            assert_eq!(
                std::fs::read_to_string(directory.path().join("encore 2.strudel")).unwrap(),
                source
            );
            assert_eq!(
                std::fs::read_to_string(&unrelated_orphan).unwrap(),
                "// unrelated orphan\n"
            );

            app.new_scene(true);
            assert_eq!(app.scenes.current().name(), "encore 3");
            assert_eq!(app.editor().source(), source);
            let orphan = directory.path().join("encore 4.strudel");
            std::fs::write(&orphan, "// same-name orphan\n").expect("orphan file");
            app.new_scene(true);
            assert_eq!(app.scenes.current().name(), "encore 5");
            assert_eq!(
                std::fs::read_to_string(&orphan).unwrap(),
                "// same-name orphan\n"
            );
            let manifest = crate::scenes::SetManifest::load(directory.path()).expect("set file");
            assert_eq!(manifest.current.as_deref(), Some("encore 5.strudel"));
            let reopened =
                crate::scenes::SceneSet::open(directory.path(), "encore").expect("reopen");
            assert_eq!(reopened.current().name(), "encore 5");

            app.new_scene(false);
            assert_eq!(app.scenes.current().name(), "scene 1");
            assert!(app.editor().source().is_empty());
        }

        /// A full set is a thing to do something about, not a fault. It took
        /// the red ribbon, which is sticky, so it stayed on screen long after
        /// scenes had been closed and the set had room again.
        #[test]
        fn a_full_set_says_so_without_leaving_a_mark() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            while app.scenes.len() < crate::scenes::MAX_SCENES {
                app.new_scene(false);
                assert!(app.errors.visible().is_none(), "{:?}", app.errors.visible());
            }

            app.new_scene(false);
            assert_eq!(app.scenes.len(), crate::scenes::MAX_SCENES);
            assert!(
                app.status.contains("close one first"),
                "the status says what to do: {}",
                app.status
            );
            assert!(
                app.errors.visible().is_none(),
                "and nothing sticks: {:?}",
                app.errors.visible()
            );
        }

        /// No click plays a scene: no modifier, no second click, no right
        /// button. The OS or the terminal can claim Ctrl+click, the right click
        /// and Shift+click before the studio sees them. A pad, the Scene menu or
        /// an update plays a scene.
        #[test]
        fn no_click_on_a_scene_chip_plays_it() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.frame = Rect::new(0, 0, 120, 40);
            app.regions.scenes = Rect::new(0, 1, 120, 1);
            app.new_scene(false);
            let second = app.scenes.current().id;
            app.scenes.select(0);
            app.panes[0].scene = app.scenes.current().id;

            let chips = app.scene_chips();
            let hits = view::scene_strip_hits(app.regions.scenes, &chips);
            let target = hits.get(1).copied().expect("a chip for the second scene");
            let press = |kind, modifiers| MouseEvent {
                kind,
                column: target.x,
                row: target.y,
                modifiers,
            };

            for (kind, modifiers) in [
                (MouseEventKind::Down(MouseButton::Left), KeyModifiers::NONE),
                (
                    MouseEventKind::Down(MouseButton::Left),
                    KeyModifiers::CONTROL,
                ),
                (MouseEventKind::Down(MouseButton::Left), KeyModifiers::SHIFT),
                // Twice over, which is a double click at this distance and
                // inside the window a double click is counted in.
                (MouseEventKind::Down(MouseButton::Left), KeyModifiers::NONE),
                (MouseEventKind::Down(MouseButton::Right), KeyModifiers::NONE),
            ] {
                app.handle_mouse(press(kind, modifiers)).expect("click");
                assert!(
                    app.pending_evaluation.is_none() && app.inflight.is_empty(),
                    "{kind:?} with {modifiers:?} played a scene"
                );
            }

            // What a click does do: it chooses the scene it landed on.
            assert_eq!(app.scenes.current().id, second);
        }

        /// Each chip names the pane that shows its scene, so the strip can
        /// colour a tab by its pane and leave the rest plain.
        #[test]
        fn chips_name_the_pane_that_shows_them() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = crate::app::tests::support::app_over(directory.path());
            app.new_scene(false);
            app.new_scene(false);
            app.toggle_split();
            app.focus_pane(0);
            let shown = |app: &App, pane: usize| {
                app.scenes
                    .get(app.panes[pane].scene)
                    .expect("the pane's scene")
                    .name()
            };

            for focused in [0, 1] {
                app.focus_pane(focused);
                let chips = app.scene_chips();
                let named = |pane: usize| {
                    chips
                        .iter()
                        .find(|chip| chip.pane == Some(pane))
                        .map(|chip| chip.name.clone())
                };
                // A tab names its pane whichever pane has the caret.
                assert_eq!(named(0), Some(shown(&app, 0)), "caret in pane {focused}");
                assert_eq!(named(1), Some(shown(&app, 1)), "caret in pane {focused}");
                assert_eq!(
                    chips.iter().filter(|chip| chip.pane.is_none()).count(),
                    1,
                    "the scene no pane shows has no pane"
                );
            }
        }
    }
}
