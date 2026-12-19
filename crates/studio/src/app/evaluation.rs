//! Sending the score to the engine and handling what comes back: refusing
//! text the check does not pass, queueing and flushing evaluations, draining
//! engine control events (layouts, diagnostics, snapshots, stops), applying an
//! evaluation's outcome, and resetting state when the engine worker
//! disconnects. It also keeps the cache of evaluated revisions, places the
//! inline visual rows a layout asks for under their calls, and turns nested
//! engine refusals into the short error line shown in the footer.

use super::*;
use rustel_transpiler::Language;

pub(super) const MAX_EVALUATION_REVISIONS: usize = 16;

/// What a refused update says on the footer, as opposed to in the log.
///
/// The engine nests its reasons: the rollback wraps the conversion's
/// refusal, which wraps the voice's own complaint. Written out in full
/// that is
///
/// > the new score could not be played (scalar audio refused every onset
/// > of the replacement's first window (unison 100 exceeds the native
/// > supersaw's 32-voice ceiling)); the last audible score keeps playing
///
/// which is a fine thing to find in `studio.log` afterwards and no use at
/// all on one line under a set. Only two parts of it are the player's: the
/// innermost clause, which is the thing they can go and change, and the
/// tail, which is what happened to the sound. The rest names the parts of
/// the engine that passed the complaint along.
///
/// Anything that is not shaped like one of these is left exactly as it is.
pub(super) fn player_facing_error(message: &str) -> String {
    const OPENING: &str = "the new score could not be played (";
    let Some(rest) = message.strip_prefix(OPENING) else {
        return concise_evaluation_error(message);
    };
    // The deepest balanced group is the original complaint. Depth starts at
    // one because the prefix took the first bracket with it.
    let (mut depth, mut deepest, mut start, mut inner) = (1usize, 0usize, 0usize, None);
    let mut closed = None;
    for (at, character) in rest.char_indices() {
        match character {
            '(' => {
                depth += 1;
                if depth > deepest {
                    deepest = depth;
                    start = at + character.len_utf8();
                }
            }
            ')' => {
                if depth == deepest && inner.is_none() {
                    inner = Some(&rest[start..at]);
                }
                depth -= 1;
                if depth == 0 {
                    closed = Some(at + character.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let reason = match inner {
        // No nesting at all: the whole bracket is the reason.
        None => match closed {
            Some(end) => &rest[..end - 1],
            None => return message.to_owned(),
        },
        Some(inner) => inner,
    };
    let tail = closed
        .map(|end| rest[end..].trim_start_matches([';', '.', ' ']).trim())
        .filter(|tail| !tail.is_empty());
    concise_evaluation_error(&match tail {
        Some(tail) => format!("{reason} - {tail}"),
        None => reason.to_owned(),
    })
}

/// Remove engine routing from an evaluation error while retaining the cause
/// and its source location. The full message is still written to Studio Log.
fn concise_evaluation_error(message: &str) -> String {
    let mut reason = message.trim();
    // These are typed elsewhere; on the footer they merely repeat that the
    // red line is an evaluation error.
    loop {
        let stripped = ["evaluation: ", "javascript: "]
            .into_iter()
            .find_map(|prefix| reason.strip_prefix(prefix));
        let Some(stripped) = stripped else { break };
        reason = stripped;
    }

    const REPLACEMENT: &str = "replacement query failed; last-good score kept (";
    if let Some(inner) = reason
        .strip_prefix(REPLACEMENT)
        .and_then(|rest| rest.strip_suffix(')'))
    {
        reason = inner;
    }

    // Callback IDs help correlate engine internals in the log, but the score
    // location after the cause is what lets a musician fix the line.
    if let Some(rest) = reason.strip_prefix("pattern callback ")
        && let Some((id, cause)) = rest.split_once(" failed: ")
        && !id.is_empty()
        && id.chars().all(|character| character.is_ascii_digit())
    {
        reason = cause;
    }

    for class in [
        "TypeError: ",
        "ReferenceError: ",
        "SyntaxError: ",
        "RangeError: ",
        "EvalError: ",
        "Error: ",
    ] {
        if let Some(cause) = reason.strip_prefix(class) {
            reason = cause;
            break;
        }
    }
    reason.to_owned()
}

#[derive(Clone)]
pub(super) struct PendingEvaluation {
    pub(super) request_id: u64,
    /// The scene whose text went out, at `editor_revision`.
    pub(super) scene: SceneId,
    pub(super) editor_revision: Revision,
    /// Whether this source actually belongs to the named editor revision.
    pub(super) editor_attached: bool,
    pub(super) source: Arc<str>,
    pub(super) launch: Launch,
    /// Whether the score starts from its own cycle zero when it lands.
    pub(super) rewind: bool,
    /// Whether this install belongs on the tape.
    ///
    /// Every evaluate somebody asked for does. The one that does not is the
    /// re-install a prebake triggers: the artist changed no score, and a
    /// tape saying they did would replay a gesture that never happened.
    pub(super) record: bool,
    /// Whether this evaluation is an in-place live-number reinstall of the
    /// already playing score rather than a newer score update.
    pub(super) live_reinstall: bool,
    /// Whether it carries a snippet preview, which leaves the score in play.
    pub(super) preview: bool,
    /// Whose text this evaluation runs.
    pub(super) origin: rustel_runtime::ScoreOrigin,
    /// The live numbers carried atomically into the engine with this
    /// evaluation, when the scene has live numbers.
    pub(super) live_numbers: Option<Arc<[rustel_runtime::ui_events::LiveNumber]>>,
}

impl PendingEvaluation {
    fn editor_owner(&self) -> Option<(SceneId, Revision)> {
        self.editor_attached
            .then_some((self.scene, self.editor_revision))
    }
}

/// The launch options of the next queued evaluation. A gesture sets them
/// for the evaluation it dispatches, and that evaluation takes them.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LaunchRequest {
    pub(super) launch: Launch,
    /// The score starts from its own cycle zero.
    pub(super) rewind: bool,
    /// The install sounds as the score playing does, so it lands at once:
    /// no launch line is waited for, whatever the launch setting says.
    pub(super) in_place: bool,
    /// Whether this request is a live-number reinstall of `evaluated_source`.
    pub(super) live_reinstall: bool,
    /// The live numbers already prepared for a `live_reinstall` request.
    pub(super) live_numbers: Option<Arc<[rustel_runtime::ui_events::LiveNumber]>>,
    /// An approved room snapshot differs from the text currently on screen.
    pub(super) detached_snapshot: bool,
}

impl Default for LaunchRequest {
    /// An ordinary update: now, and into the cycle already running.
    fn default() -> Self {
        Self {
            launch: Launch::Now,
            rewind: false,
            in_place: false,
            live_reinstall: false,
            live_numbers: None,
            detached_snapshot: false,
        }
    }
}

/// A block's identity survives switching editors, including between tapes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ReplayBlock {
    pub(super) path: PathBuf,
    pub(super) index: usize,
}

/// The footer while an update is with the engine.
const EVALUATING: &str = "evaluating on the native engine…";
/// The footer once the engine refuses that update.
pub(super) const UPDATE_REFUSED: &str = "update refused - the last good score keeps playing";
/// The footer while an installed update waits for its cutover.
pub(super) const UPDATE_SWAPS_IN: &str = "updated - swaps in on the next cycle";
/// The footer once that update is the one playing.
const UPDATE_PLAYING: &str = "updated - playing";
/// How the producer begins the line for a replacement it refused.
const REPLACEMENT_REFUSED: &str = "the new score could not be played";

/// An installed update the device has not played yet.
#[derive(Clone, Copy, Debug)]
pub(super) struct AwaitedSwap {
    generation: u64,
    text: Option<(SceneId, Revision)>,
    /// The request of a score update, for a re-run a permit can owe.
    request: Option<u64>,
}

impl App {
    /// Keep the evaluated revision and any live-control revisions mappable in
    /// the scene's edit trail however many edits follow - a held slider key
    /// or pixel drag is one revision per step, and layout anchors, slider
    /// spans and live numbers all map forward from their pinned revisions.
    pub(super) fn sync_scene_pins(&mut self, scene: SceneId) {
        let mut pins = Vec::with_capacity(4);
        if let Some((pinned_scene, revision)) = self.visual_pin
            && pinned_scene == scene
        {
            pins.push(revision);
        }
        if self.audible_scene == Some(scene)
            && let Some(revision) = self.sliders_revision
        {
            pins.push(revision);
        }
        if let Some(revision) = self.live_numbers_revision(scene) {
            pins.push(revision);
        }
        if let Some(set) = self.live_sliders.get(&scene) {
            pins.push(set.revision);
        }
        if let Some(entry) = self.scenes.get_mut(scene) {
            entry.editor.set_pinned_revisions(&pins);
        }
    }

    pub(super) fn pin_visual_revision(&mut self) {
        let previous = self.visual_pin.take().map(|(scene, _)| scene);
        if let (Some(scene), Some(revision)) = (self.audible_scene, self.visual_revision) {
            self.visual_pin = Some((scene, revision));
            self.sync_scene_pins(scene);
        }
        if let Some(previous) = previous
            && Some(previous) != self.audible_scene
        {
            self.sync_scene_pins(previous);
        }
    }

    /// Place the layout's inline widgets in the audible scene, following
    /// each anchor through any edits made since the score was evaluated.
    /// Rows whose call has since been deleted or commented out are simply
    /// not placed.
    pub(super) fn install_virtual_rows(&mut self, revision: Revision) {
        let Some(audible) = self.audible_scene else {
            return;
        };
        let Some(layout) = self.visual.layout() else {
            return;
        };
        let Some(editor) = self.audible_editor() else {
            return;
        };
        let current = editor.revision();
        let evaluated = self.evaluated_source.as_deref();
        let rows = if self.ui_settings.animation {
            match virtual_rows_for(
                layout,
                |offset| editor.map_offset_since(revision, offset),
                |visual| visual_is_alive(editor, revision, evaluated, visual),
            ) {
                Ok(rows) => rows,
                Err(error) => {
                    self.set_error(ErrorOwner::Interface, error);
                    return;
                }
            }
        } else {
            // Visualizers are off: their rows collapse and the code takes
            // the space back, until the switch flips again.
            Vec::new()
        };
        if rows == editor.virtual_rows() {
            return;
        }
        let Some(scene) = self.scenes.get_mut(audible) else {
            return;
        };
        match scene.editor.set_virtual_rows(current, rows) {
            Ok(()) => {
                self.clear_error(ErrorOwner::Interface);
                self.invalidate_maps();
                self.dirty_frame = true;
            }
            Err(error) => self.set_error(ErrorOwner::Interface, error.to_string()),
        }
    }

    /// Check the tab on screen and refuse it if it does not check out,
    /// leaving the findings where the underline and the footer read them.
    ///
    /// True when the text was refused. Shared by the score path and the
    /// prebake path, which differ only in what the checker is told the text
    /// is and in what the message says was not taken.
    pub(super) fn refuse_unclean(&mut self, revision: Revision, source: &Arc<str>) -> bool {
        let scene = self.scenes.current();
        let (id, language) = (scene.id, scene.language());
        self.refuse_unclean_for(id, revision, source, language, true)
    }

    /// Whether `source` is refused for `id`, read in `language`.
    pub(super) fn refuse_unclean_for(
        &mut self,
        id: SceneId,
        revision: Revision,
        source: &Arc<str>,
        language: Language,
        editor_attached: bool,
    ) -> bool {
        // An import whose failure has rested a few seconds is asked for
        // again. This update is still refused for it; the next one is not,
        // once it is in.
        self.retry_failed_imports(id, false);
        let Some(scene) = self.scenes.get(id) else {
            return false;
        };
        let prebake = scene.prebake();
        let context = self.lint_context_for(scene);
        let library = self.worker.library();
        let diagnostics = lint_with(source, language, library.as_deref(), &context);
        let Some(reason) = rejection_of(source, &diagnostics) else {
            // A remedy outside the text, such as a preset file put in place,
            // clears a kept verdict for the same revision: the header must
            // not count a problem this check no longer finds.
            if editor_attached
                && self.lint.get(&id).is_some_and(|kept| {
                    kept.revision == revision && super::readiness::lint_has_problems(kept)
                })
            {
                self.absorb_lint(LintResult {
                    scene: id,
                    revision,
                    input_channels: context.input_channels,
                    diagnostics,
                });
            }
            return false;
        };
        // Where it was refused is marked in the editor unless the syntax
        // check is off. The log and the footer say why whatever the mode: an
        // error that keeps a score from playing is never kept quiet.
        if editor_attached && self.ui_settings.syntax_check != SyntaxCheck::Off {
            self.lint.insert(
                id,
                LintResult {
                    scene: id,
                    revision,
                    input_channels: context.input_channels,
                    diagnostics,
                },
            );
        }
        let refused = match prebake {
            Some(scope) => format!("{} refused - {reason}", scope.tab_name()),
            None => format!("refused - {reason}"),
        };
        if editor_attached {
            self.log
                .push_alert(LogLevel::Warn, "check", refused, lint_alert(id));
        } else {
            self.log.push(LogLevel::Warn, "session", refused);
        }
        #[cfg(feature = "supercollider")]
        if language == Language::SuperCollider {
            self.push_supercollider_post_line(format!("ERROR: {reason}"));
        }
        self.status = match prebake {
            Some(_) => format!("refused - {reason} · the setup was not applied"),
            None => format!("refused - {reason} · the last good score keeps playing"),
        };
        if editor_attached {
            self.update_failure = Some((id, revision));
        }
        true
    }

    /// Evaluate the focused tab with the launch options of a gesture. The
    /// options last for this dispatch only: a dispatch that queues no
    /// evaluation leaves none of them for a later one.
    pub(super) fn evaluate_with(&mut self, request: LaunchRequest) -> Result<(), RuntimeError> {
        if request.rewind && !self.current_scene_capabilities().allow_eval_restart {
            self.status = "rewind update is unavailable in strudel-subset collab sessions".into();
            self.dirty_frame = true;
            return Ok(());
        }
        self.next_evaluation = request;
        let dispatched = self.dispatch_editor(Command::Evaluate);
        self.next_evaluation = LaunchRequest::default();
        dispatched
    }

    #[cfg(test)]
    pub(super) fn queue_evaluation(&mut self, revision: Revision, source: Arc<str>) {
        // The score alone replaces the preview's composite, so nothing is
        // owed a restore.
        #[cfg(feature = "hydra")]
        self.end_snippet_audition();
        let scene = self.scenes.current().id;
        self.queue_evaluation_for(scene, revision, source, true);
    }

    /// Apply the focused score without a keypress, once typing has paused.
    ///
    /// The launch row names the line the edit lands on, the same line an
    /// update waits for. Only while the set plays: starting the transport
    /// is a decision the studio does not make on its own. The
    /// text owes everything an update owes - the check, the write - and a
    /// refusal leaves the last good score playing, said in the footer the
    /// same way. What it never owes is the flash: that confirms a press,
    /// and nobody pressed anything.
    pub(super) fn auto_evaluate(&mut self) {
        self.apply_paused_edit(false);
    }

    /// Apply a score another program saved into the open file. The watch
    /// mode is the decision to play, so this runs while the transport is
    /// stopped too. A stop already under way still wins.
    pub(super) fn apply_external_change(&mut self) {
        self.apply_paused_edit(true);
    }

    /// `external` names the caller that asked: a typed pause waits for the
    /// set to play, a watched file does not.
    fn apply_paused_edit(&mut self, external: bool) {
        let formatted = self.formatted.take();
        // The snapshot trails a Stop press by up to 100 ms, so the local
        // flag holds the apply until it catches up.
        if (!external && !self.ui_settings.auto_evaluate)
            || (!external && !self.is_playing())
            || self.is_stopping()
            || self.stop_requested
            || self.current_prebake().is_some()
            || self.current_replay().is_some()
        {
            return;
        }
        let scene = self.scenes.current();
        if !scene.is_score() {
            return;
        }
        // Shared sessions evaluate only on explicit update presses so live
        // typing never auto-evaluates half-typed edits or spams the room.
        if !self.scene_capabilities(scene.id).allow_auto_evaluate {
            return;
        }
        // While another score plays, the typing pause applies nothing: an
        // edit of a score the set is not playing stays in its file until
        // the player asks for it with the evaluate key. The score that key
        // sent last, held for its sounds or armed for its line, is the one
        // the set is about to play.
        if !external
            && !self.evaluation_on_its_way(scene.id)
            && self
                .audible_scene
                .is_some_and(|playing| playing != scene.id)
        {
            self.status = format!(
                "another score is playing - {} runs this one",
                self.keybinds.hint(BindAction::Evaluate)
            );
            self.dirty_frame = true;
            return;
        }
        let (id, revision) = (scene.id, scene.editor.revision());
        let language = scene.language();
        let source: Arc<str> = Arc::from(scene.editor.source());
        let prebake_changed = self.has_unapplied_prebake();
        // What is playing is already this text, byte for byte. An auto
        // apply has nothing to say about it, unlike a press, which is owed
        // an answer for the gesture alone.
        if !prebake_changed && self.install_would_be_redundant(id, &source) {
            self.rebind_unchanged_score(id, revision, Arc::clone(&source));
            // An undo the skip below wrote can leave the file on other text
            // than plays. A format back to what plays is still owed its save.
            if formatted == Some((id, revision)) {
                self.write_scene(id, source);
            }
            return;
        }
        // A paused edit that adds no instruction is not an update: the set
        // keeps playing as it was, so a lane that fires on each update -
        // `oneshot` - does not fire for a label half typed. The text is
        // still the player's words, so the file takes it. A watched file,
        // or a press, is a decision made on purpose and always applies. A
        // byte-identical text is the install check's to answer, not this
        // one: what it knows about the installed revision, this cannot.
        // And while any evaluation of this scene is unsent or unanswered -
        // a launch armed for its line, or an edit the worker holds until
        // its sounds are ready - the skip stands down: that edit is a
        // decision this one must supersede, not land over. A format is asked
        // for too, and never adds an instruction, so it always applies.
        // Only a Strudel text is compared: the comparison reads JavaScript.
        if !external
            && formatted != Some((id, revision))
            && !prebake_changed
            && language == Language::Strudel
            && !self.launch_arming.is_armed()
            && self.pending_evaluation.is_none()
            && self.inflight.is_empty()
            && matches!(self.next_evaluation.launch, Launch::Now)
            && self.is_playing()
            && !self.is_stopping()
            && self.audible_scene == Some(id)
            && !self.controls_diverged_from(&source)
            && self.evaluated_source.as_deref().is_some_and(|playing| {
                playing != source.as_ref() && rustel_transpiler::same_instructions(playing, &source)
            })
        {
            self.log.push(
                LogLevel::Debug,
                "transport",
                "auto update skipped - the edit adds no instruction".to_owned(),
            );
            self.write_scene(id, Arc::clone(&source));
            self.bind_live_sliders(id, revision, &source);
            return;
        }
        // Already armed for its line: pressing again would only cancel and
        // re-arm it on the same line, and applying again is the same
        // non-press twice over.
        if !prebake_changed && self.launch_arming.armed_with(id, &source_revision(&source)) {
            return;
        }
        let update = DeferredScoreUpdate {
            scene: id,
            revision,
            source,
            request: std::mem::take(&mut self.next_evaluation),
            explicit: false,
            is_replay: false,
            write_scene: !external,
            source_kind: if external {
                "external update"
            } else {
                "auto update"
            },
        };
        match self.prepare_prebakes_for_score(update) {
            PrebakePreparation::Ready(update) => {
                self.finish_score_update(update, false);
            }
            PrebakePreparation::Queued | PrebakePreparation::Refused => {}
        }
    }

    /// Complete a score update, either directly or after changed prebakes have
    /// finished applying.
    pub(super) fn finish_score_update(&mut self, update: DeferredScoreUpdate, after_prebake: bool) {
        let Some(scene_name) = self
            .scenes
            .get(update.scene)
            .map(|scene| scene.name().to_owned())
        else {
            if update.explicit {
                self.finish_evaluation_feedback(false);
            }
            return;
        };
        // Audio dropped into the open set plays from this update, so the set
        // is read again before the score's sound names are judged.
        self.refresh_set_samples();
        // A score that names something that does not exist is refused before
        // it plays, like a syntax error: the last good score keeps sounding.
        // There is no pressing through it - a set on stage must never take a
        // score the engine will refuse, and the engine's own refusal is a
        // rollback anyway.
        // A score whose `@lang` names another language is read in that one,
        // and its file takes the language only once the text is clean in it:
        // the evaluation that follows reads the language off the file.
        let from_room = update.source_kind == collab::FROM_THE_ROOM;
        let declared = (update.write_scene
            && !update.is_replay
            && !from_room
            && !self.collab_sessions.contains_key(&update.scene))
        .then(|| self.declared_language(update.scene, &update.source))
        .flatten();
        let language = declared.unwrap_or_else(|| {
            self.scenes
                .get(update.scene)
                .map(|scene| scene.language())
                .unwrap_or_default()
        });
        if self.refuse_unclean_for(
            update.scene,
            update.revision,
            &update.source,
            language,
            !update.request.detached_snapshot,
        ) || declared.is_some_and(|language| !self.write_current_in_declared(language))
        {
            if update.explicit {
                self.finish_evaluation_feedback(false);
            }
            self.dirty_frame = true;
            return;
        }
        if !from_room && self.is_lan_scene(update.scene) {
            if update.explicit {
                let _ = self.request_lan_evaluation(update.scene, &update.source);
                if update.write_scene {
                    if self.scenes.current().id == update.scene {
                        self.sync_name_from_metadata();
                    }
                    self.write_scene(update.scene, Arc::clone(&update.source));
                }
                self.finish_evaluation_feedback(false);
            }
            return;
        }
        self.silence_preview();
        // Update is the save: the file is what you hear. The write and the
        // evaluate leave together; a rejected score is still the score on
        // disk, exactly as a watched set behaves. A file that already holds
        // the text is left alone, so playing a set you only opened does not
        // touch it.
        let scene = update.scene;
        if let Some(pane) = self
            .panes
            .get(self.focused)
            .is_some_and(|pane| pane.scene == scene)
            .then_some(self.focused)
            .or_else(|| self.panes.iter().position(|pane| pane.scene == scene))
        {
            self.playing_pane = Some(pane);
        }
        // A replay tab's text is one block. Updates save normal tapes; live
        // recorder and debug tapes keep edits in the tab. On a replay ^S also
        // starts the chosen block - when its recorded time is up the next
        // block loads and plays - and the run starts whether or not the engine
        // has to change.
        if update.is_replay {
            if let Some(tab) = self.replays.get_mut(&scene) {
                let chosen = tab.selected;
                let refused = tab.set_source(chosen, &update.source).err();
                tab.start(chosen, Instant::now());
                if let Some(error) = refused {
                    self.set_error(ErrorOwner::Interface, error);
                }
            }
            self.save_replay_tab(scene);
        } else if update.write_scene && !from_room {
            // The file this write lands on may be about to take its name from
            // the score's `@title`, which is why the name is settled first:
            // the rename must never leave a save in flight to the path the
            // file just left.
            if self.scenes.current().id == scene {
                self.sync_name_from_metadata();
            }
            self.write_scene(scene, Arc::clone(&update.source));
        }
        // After the save: an `@title` the save took renames the scene.
        let scene_name = self
            .scenes
            .get(scene)
            .map_or(scene_name, |scene| scene.name().to_owned());
        self.log.push(
            LogLevel::Debug,
            "transport",
            format!(
                "{} - {} ({} bytes)",
                update.source_kind,
                scene_name,
                update.source.len()
            ),
        );
        // A room plays every press, even one that changes nothing here. A
        // typing pause or a watched file stays here: nobody pressed anything.
        if update.explicit {
            self.share_evaluation(scene, &update.source, update.source_kind);
        }
        if update.explicit && !after_prebake {
            // Nothing to install: the sounding score is already this one, byte
            // for byte. Said rather than silently dropped, because pressing
            // update is a deliberate gesture - and it is still a save, which
            // the write above has already done.
            //
            // Only while playing. Stopped, update is how you start, and the
            // text being unchanged is beside the point. A tape is played from
            // a block, and pressing play means play it: the text matching what
            // already sounds is no reason to leave the set's music where it is.
            //
            // A rewind is the exception: restarting the score is the gesture,
            // so the same bytes are exactly what it is for. Refusing it would
            // mean "stop first to restart it" - the thing a rewind update
            // exists to save you from.
            let caps = self.scene_capabilities(scene);
            let rewinding = caps.allow_eval_restart
                && (update.request.rewind
                    || self
                        .scenes
                        .get(scene)
                        .is_some_and(|scene| scene.rewind && scene.is_score()));
            // In a shared session, another peer may already have evaluated this
            // exact text; an explicit press here still runs and plays locally
            // rather than being blocked as unchanged.
            if !update.is_replay
                && !rewinding
                && matches!(update.request.launch, Launch::Now)
                && !caps.in_room
                && (self.layout_generation.is_none() || self.evaluated_origin == caps.origin)
                && self.install_would_be_redundant(scene, &update.source)
            {
                self.rebind_unchanged_score(scene, update.revision, Arc::clone(&update.source));
                self.finish_evaluation_feedback(true);
                // A plugin row with a fault: the press asks for the new tries,
                // and still evaluates nothing.
                #[cfg(feature = "vst")]
                let retried = self.retry_plugin_faults();
                #[cfg(not(feature = "vst"))]
                let retried = false;
                self.status = if retried {
                    "unchanged - already playing · new tries asked for the plugin faults"
                } else {
                    "unchanged - already playing (stop first to restart it)"
                }
                .into();
                self.dirty_frame = true;
                return;
            }
            // The text that is already armed is waiting for its line. Pressing
            // the same kind of launch again would cancel it and take the next
            // line. A rewind still replaces a join: starting from the top is a
            // different launch.
            if !caps.in_room
                && self
                    .launch_arming
                    .armed_with(scene, &source_revision(&update.source))
                && (!rewinding || self.launch_arming.starts_from_zero())
            {
                if !update.is_replay {
                    self.rebind_unchanged_score(scene, update.revision, Arc::clone(&update.source));
                }
                self.finish_evaluation_feedback(true);
                self.status = "already armed - waiting for its cycle line".into();
                self.dirty_frame = true;
                return;
            }
        }
        if after_prebake
            && update.explicit
            && let Some(feedback) = &mut self.evaluation_feedback
        {
            feedback.last_request = self.next_request_id;
        }
        self.next_evaluation = update.request;
        #[cfg(feature = "hydra")]
        self.end_snippet_audition();
        self.queue_evaluation_for(scene, update.revision, update.source, true);
    }

    /// Run the update a permission just unblocked, without a keypress: the
    /// score or setup that was refused runs again by itself, so permitting
    /// is the whole walk, not half of one.
    ///
    /// Like the auto apply, it owes no flash - nobody pressed anything. And
    /// it runs only what is still the refused text, on screen: an edit since
    /// the refusal owns the next run, and so does a tab the player has
    /// moved to.
    pub(super) fn retry_refused_update(&mut self) {
        if self.current_replay().is_some() {
            return;
        }
        // A refused setup re-runs the way its tab presses Ctrl+S - its own
        // check, keep, and chain - when the refused text is still the one
        // in front of the player.
        if let Some(scope) = self.current_prebake() {
            let scene = self.scenes.current();
            let source: Arc<str> = Arc::from(scene.editor.source());
            let refused = self.prebake_rejected[scope.index()].as_deref()
                == Some(source_revision(&source).as_str());
            let revision = scene.editor.revision();
            if refused {
                self.update_prebake(scope, revision, source);
            }
            return;
        }
        let Some((scene, revision)) = self.update_failure else {
            return;
        };
        // The refused score is the buffer, unchanged since, and still in
        // front of the player. Anything else already has an owner: the next
        // edit, the next press, or the tab the player moved to.
        let current = self.scenes.current();
        let refused =
            current.id == scene && current.is_score() && current.editor.revision() == revision;
        if !refused {
            return;
        }
        let source: Arc<str> = Arc::from(current.editor.source());
        let update = DeferredScoreUpdate {
            scene,
            revision,
            source,
            request: std::mem::take(&mut self.next_evaluation),
            explicit: false,
            is_replay: false,
            write_scene: true,
            source_kind: "re-running the refused update",
        };
        match self.prepare_prebakes_for_score(update) {
            PrebakePreparation::Ready(update) => {
                self.finish_score_update(update, false);
            }
            PrebakePreparation::Queued | PrebakePreparation::Refused => {}
        }
    }

    /// Queue an evaluation against a named scene rather than the focused
    /// one, and say whether it belongs on the tape. Both matter for the
    /// re-install a prebake triggers: it lands on whatever is SOUNDING,
    /// which may not be on screen, and nobody typed it.
    ///
    /// A snippet preview stays. A caller that installs a new text ends the
    /// audition first.
    pub(super) fn queue_evaluation_for(
        &mut self,
        scene: SceneId,
        revision: Revision,
        source: Arc<str>,
        record: bool,
    ) {
        let origin = self.origin_for(scene);
        self.queue_score(scene, revision, source, record, origin);
    }

    /// Reusing a score keeps both its original restrictions and those of its scene.
    pub(super) fn queue_installed_score(
        &mut self,
        scene: SceneId,
        revision: Revision,
        source: Arc<str>,
        installed_origin: rustel_runtime::ScoreOrigin,
    ) {
        use rustel_runtime::ScoreOrigin;

        let origin = if self.origin_for(scene) == ScoreOrigin::Shared {
            ScoreOrigin::Shared
        } else {
            installed_origin
        };
        self.queue_score(scene, revision, source, false, origin);
    }

    fn queue_score(
        &mut self,
        scene: SceneId,
        revision: Revision,
        source: Arc<str>,
        record: bool,
        origin: rustel_runtime::ScoreOrigin,
    ) {
        // Taken whatever happens next, so none of a gesture's options
        // reaches a later evaluation.
        let request = std::mem::take(&mut self.next_evaluation);
        // A tape plays on its own clock. The launch setting is about the
        // set - a line to land a change on - and a re-enactment has no use
        // for it: a block waiting on a cycle line leaves the set's music
        // playing over the tape, and the next block, due a second later,
        // cancels the wait before it lands. So a replay takes the transport
        // at once, whatever the setting says.
        let replaying = self.replays.contains_key(&scene);
        let mut launch = request.launch;
        if replaying {
            self.launch_arming.disarm();
            launch = Launch::Now;
        }
        // The launch setting is the default for every way of playing, not a
        // modifier-key privilege: an ordinary Ctrl+S while the set plays
        // waits for the same cycle line a pad does, with the same countdown.
        // Stopped, there is no line to wait for - updates play now.
        // A preview is the exception, for the same reason a replay is: it
        // takes the transport at once. Waiting for a cycle line would
        // leave the snippet it replaces playing over the one that was
        // asked for.
        #[cfg(feature = "hydra")]
        let auditioning = self.snippet_preview.is_some();
        #[cfg(not(feature = "hydra"))]
        let auditioning = false;
        if !replaying
            && !auditioning
            && !request.in_place
            && matches!(launch, Launch::Now)
            && self.is_playing()
            && !self.is_stopping()
            && let Some(unit_cycles) = self.ui_settings.quantise.unit_cycles()
        {
            launch = Launch::Quantised { unit_cycles };
        }
        // Something is being installed, so the set is not on its way out
        // any more, whatever the last snapshot still says.
        self.stop_requested = false;
        // Nothing played from the replay view goes on a tape: a run is
        // the tape being heard again, and a save in the tab is an edit
        // of a block, not a new one - so a tape never grows for being
        // replayed.
        let record = record && !self.replays.contains_key(&scene);
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        let revision_hash = source_revision(&source);
        let replay_block = self.replays.get(&scene).and_then(|tab| {
            tab.playing().map(|index| ReplayBlock {
                path: tab.path.clone(),
                index,
            })
        });
        self.evaluation_revisions.remember(
            revision_hash.clone(),
            (!request.detached_snapshot).then_some(revision),
            Arc::clone(&source),
            scene,
            replay_block,
        );
        let live_numbers = if request.detached_snapshot {
            self.live_sliders.remove(&scene);
            self.sync_scene_pins(scene);
            None
        } else if request.live_reinstall {
            request.live_numbers
        } else {
            self.bind_live_sliders(scene, revision, &source);
            self.prepare_live_numbers_for_eval(scene, revision, &revision_hash)
        };
        // From zero, or joining the cycle already running.
        //
        // A replay is on its own clock and is not rewound here. What is
        // left is the scene's own answer - the ⟲ on its chip - and ^⇧S,
        // which asks for one rewind whatever the scene says.
        //
        // The scene carries it rather than the gesture because it is a
        // property of the score: a one-cycle loop does not care where it
        // joins, and an `<a b>` is heard from its second half when it
        // joins wherever the clock happened to stand. One pad mapped to
        // one scene therefore does the right thing without a second pad
        // for the rewinding kind.
        let allow_restart = self.scene_capabilities(scene).allow_eval_restart;
        let flagged = allow_restart
            && self
                .scenes
                .get(scene)
                .is_some_and(|scene| scene.rewind && scene.is_score());
        // A preview that wants its beginning plants the flag itself before
        // calling; the gate must not swallow it - a restart sent ahead of
        // the install cannot say which install it is for, so the flag on
        // the install is the only way a snippet reliably starts at its
        // start. The scene's ⟲ stays a property of the set: a preview
        // under a score joins the set's cycle and must not yank its clock.
        let rewind = !replaying && ((allow_restart && request.rewind) || (!auditioning && flagged));
        // Armed only when there is a line to wait for: stopped, the engine
        // plays a quantised request at once, and an arming here would be a
        // countdown to nothing.
        if let Launch::Quantised { unit_cycles } = launch
            && self.is_playing()
            && !self.is_stopping()
        {
            let name = self.scenes.get(scene).map(|scene| scene.name().to_owned());
            self.launch_arming
                .arm(scene, request_id, revision_hash.clone(), name);
            if rewind {
                self.launch_arming.mark_from_zero();
            }
            self.log.push(
                LogLevel::Info,
                "launch",
                format!("armed for the next line of {unit_cycles} cycles"),
            );
        }
        #[cfg(feature = "hydra")]
        let preview = self
            .snippet_preview
            .as_ref()
            .is_some_and(|preview| Arc::ptr_eq(&preview.source, &source));
        #[cfg(not(feature = "hydra"))]
        let preview = false;
        self.discard_pending_evaluation();
        self.pending_evaluation = Some(PendingEvaluation {
            request_id,
            scene,
            editor_revision: revision,
            editor_attached: !request.detached_snapshot,
            source,
            launch,
            rewind,
            record,
            live_reinstall: request.live_reinstall,
            preview,
            origin,
            live_numbers,
        });
        if !request.live_reinstall {
            self.refused_swap = None;
            self.status = EVALUATING.into();
        }
        self.flush_pending_evaluation();
    }

    /// Bind an evaluated text's sliders to its editor revision.
    fn bind_live_sliders(&mut self, scene: SceneId, revision: Revision, source: &str) {
        // The sliders of the score being evaluated become its controls:
        // from here on the engine knows them, so a drag has something to
        // move. Their spans follow the text from this revision forward.
        // Not while a snippet is playing under the score: the sliders of
        // the two texts together would put spans where the editor has no
        // text for them. Only a Strudel text is read for sliders: they are
        // JavaScript calls.
        #[cfg(feature = "hydra")]
        let plain = self.snippet_preview.is_none();
        #[cfg(not(feature = "hydra"))]
        let plain = true;
        let strudel = self
            .scenes
            .get(scene)
            .is_some_and(|scene| scene.language() == Language::Strudel);
        if strudel && plain {
            self.live_sliders.insert(
                scene,
                LiveSliderSet {
                    revision,
                    sliders: rustel_runtime::ui_events::literal_sliders(source),
                },
            );
            self.sync_scene_pins(scene);
        }
    }

    /// Identical text can have a new revision after a replacement. Keep the
    /// installed evaluation, but bind its controls to that text again.
    pub(super) fn rebind_unchanged_score(
        &mut self,
        scene: SceneId,
        revision: Revision,
        source: Arc<str>,
    ) {
        let hash = source_revision(&source);
        // An identical-source launch can already be queued for another
        // scene or replay. Its next layout must retain that ownership.
        if self
            .evaluation_revisions
            .get(&hash)
            .is_none_or(|entry| entry.scene == scene && entry.replay_block.is_none())
        {
            self.evaluation_revisions
                .remember(hash, revision, Arc::clone(&source), scene, None);
        }
        self.bind_live_sliders(scene, revision, &source);
        if self.audible_scene == Some(scene)
            && self.visual_replay_block.is_none()
            && self.evaluated_source.as_deref() == Some(source.as_ref())
        {
            self.visual_revision = Some(revision);
            self.pin_visual_revision();
            self.install_virtual_rows(revision);
            self.rebuild_slider_spans();
            self.refresh_decorations();
        }
        self.invalidate_maps();
    }

    pub(super) fn discard_pending_evaluation(&mut self) {
        // An unsent request receives no worker reply to clear its arming or feedback.
        if let Some(pending) = self.pending_evaluation.take() {
            self.launch_arming.dropped_unsent(pending.request_id);
            self.finish_evaluation_request(pending.request_id, None);
        }
    }

    pub(super) fn flush_pending_evaluation(&mut self) {
        if !self.engine_connected {
            self.finish_evaluation_feedback(false);
            self.pending_evaluation = None;
            return;
        }
        self.pending_withdrawals
            .retain(|id| self.inflight.contains_key(id) && !self.worker.try_cancel_launch(*id));
        // A score never overtakes a setup it may depend on. The engine
        // takes commands in order, so only what is still waiting here can
        // get ahead: hold it one turn.
        if !self.prebake_queue.is_empty() {
            return;
        }
        let Some(pending) = self.pending_evaluation.take() else {
            return;
        };
        let (preview, document) = self.install_mark(&pending);
        // A snippet preview is Strudel text, alone or over a Strudel score.
        let language = if preview {
            Language::Strudel
        } else {
            self.scenes
                .get(pending.scene)
                .map(|scene| scene.language())
                .unwrap_or_default()
        };
        let send_result = if preview {
            self.worker.try_evaluate_snippet_preview(
                pending.request_id,
                pending.editor_revision.0,
                Arc::clone(&pending.source),
                language,
                pending.launch,
                pending.rewind,
                document,
                pending.origin,
            )
        } else {
            self.worker.try_evaluate_document_with_live_numbers(
                pending.request_id,
                pending.editor_revision.0,
                Arc::clone(&pending.source),
                language,
                pending.launch,
                pending.rewind,
                document,
                pending.origin,
                pending.live_numbers.clone(),
            )
        };
        match send_result {
            Ok(()) => {
                self.inflight.insert(pending.request_id, pending);
            }
            Err(EvaluationSendError::Full(source)) => {
                self.pending_evaluation = Some(PendingEvaluation { source, ..pending });
            }
            Err(EvaluationSendError::Disconnected(_)) => {
                self.mark_engine_disconnected();
            }
        }
    }

    /// Whether `pending` is a snippet preview, and the document of its text:
    /// see [`StudioWorker::try_evaluate_document`].
    pub(super) fn install_mark(&self, pending: &PendingEvaluation) -> (bool, u64) {
        // A snippet previewed under the set is removed when the score is
        // restored. Its install must be marked as a preview in the engine.
        #[cfg(feature = "hydra")]
        let snippet = self
            .snippet_preview
            .as_ref()
            .filter(|preview| preview.source == pending.source);
        #[cfg(feature = "hydra")]
        let (preview, alone) = (
            snippet.is_some(),
            snippet.is_some_and(|preview| preview.restore.is_none()),
        );
        #[cfg(not(feature = "hydra"))]
        let (preview, alone) = (false, false);
        // The text is of the scene it went out for. A snippet previewed
        // under the set is a part of that scene, and a snippet heard alone
        // is of no scene.
        let document = if alone {
            rustel_runtime::PREVIEW_DOCUMENT
        } else {
            pending.scene.0
        };
        (preview, document)
    }

    pub(super) fn drain_engine(&mut self) {
        for _ in 0..MAX_EVENTS_PER_TURN {
            match self.worker.try_recv_control() {
                Ok(event) => self.handle_control(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.mark_engine_disconnected();
                    break;
                }
            }
        }
        for _ in 0..MAX_EVENTS_PER_TURN {
            match self.worker.try_recv_trace() {
                Ok(request) => match self.visual.install_trace_request(request) {
                    Ok(installed) => self.dirty_frame |= installed,
                    Err(error) => self.set_error(ErrorOwner::Interface, error.to_string()),
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if let Some((metadata, analysis)) = self.worker.take_latest_audio() {
            self.dirty_frame |= self.visual.install_audio(metadata, analysis);
        }
    }

    pub(super) fn handle_control(&mut self, event: StudioControlEvent) {
        let input_channels_before = self.lint_input_channels();
        match event {
            StudioControlEvent::Evaluation(outcome) => self.handle_evaluation(outcome),
            StudioControlEvent::Prebake(outcome) => self.handle_prebake(outcome),
            StudioControlEvent::Recording(outcome) => self.handle_recording(outcome),
            StudioControlEvent::SampleRecording(outcome) => self.handle_sample_recording(outcome),
            StudioControlEvent::Layout(layout, origin) => {
                let hash = layout.ui_layout.source_revision.clone();
                // What the engine has taken as the running score: a layout
                // arrives once the source is evaluated and observed, which can
                // run ahead of the device cutover by a prefill. Everything
                // below follows the layout, not the sound - the tab marked as
                // playing and the inline widget rows move to the evaluated
                // scene while the previous one is still audible. The engine
                // also installs `silence` for a preview or a take with no
                // evaluation at all, which is why this is not recorded at
                // evaluation time.
                self.installed_revision = Some(hash.clone());
                let generation = layout.ui_layout.generation;
                self.layout_generation = Some(generation);
                if self.layout_due.is_some_and(|due| due <= generation) {
                    self.layout_due = None;
                    self.layout_due_is_live_reinstall = false;
                }
                let evaluated = self.evaluation_revisions.get(&hash);
                match &evaluated {
                    Some(entry) => self
                        .visual
                        .install_layout_of(layout, Arc::clone(&entry.source)),
                    None => self.visual.install_layout(layout),
                }
                match evaluated {
                    Some(entry) => {
                        // Widgets leave a scene that stopped being the
                        // audible one, so switching back to it does not show
                        // rows for music that is no longer playing.
                        if self.audible_scene != Some(entry.scene) {
                            if let Some(previous) =
                                self.audible_scene.and_then(|id| self.scenes.get_mut(id))
                            {
                                previous.editor.clear_virtual_rows();
                            }
                            self.sliders.clear();
                            self.sliders_revision = None;
                        }
                        self.visual_revision = entry.revision;
                        self.visual_replay_block = entry.replay_block;
                        self.evaluated_source = Some(entry.source);
                        self.evaluated_origin = origin;
                        self.audible_scene = Some(entry.scene);
                        self.pin_visual_revision();
                        if let Some(revision) = entry.revision {
                            self.install_virtual_rows(revision);
                        } else if let Some(scene) = self.scenes.get_mut(entry.scene) {
                            scene.editor.clear_virtual_rows();
                        }
                        self.accept_live_numbers_layout(entry.scene, &hash, entry.revision);
                    }
                    None => {
                        self.visual_revision = None;
                        self.visual_replay_block = None;
                        self.evaluated_source = None;
                        self.evaluated_origin = rustel_runtime::ScoreOrigin::Shared;
                        self.audible_scene = None;
                    }
                }
                self.moved_slider_values.clear();
                self.rebuild_slider_spans();
                self.sync_live_numbers();
                self.invalidate_maps();
                self.dirty_frame = true;
            }
            StudioControlEvent::Diagnostic(mut diagnostic) => {
                self.note_csound_refused_in(&diagnostic.message);
                let alert = match diagnostic.alert.take() {
                    Some(DiagnosticAlert::Resolve(key)) => {
                        self.dirty_frame |= self.log.resolve_alert(&key) > 0;
                        return;
                    }
                    Some(DiagnosticAlert::Raise(key)) => Some(key),
                    None => None,
                };
                match (diagnostic.level, diagnostic.recoverable) {
                    // The sounds a load skipped, said once when it is over:
                    // the log keeps the line and the status line stays on
                    // the music. The header's loading line said the rest.
                    (StudioDiagnosticLevel::Warning, _)
                        if diagnostic.kind == rustel_runtime::SAMPLE_LOADING_DIAGNOSTIC =>
                    {
                        self.log.push_with(
                            LogLevel::Warn,
                            &diagnostic.kind,
                            diagnostic.message,
                            alert,
                        );
                    }
                    (StudioDiagnosticLevel::Error, true) => {
                        let source_error =
                            matches!(diagnostic.kind.as_str(), "evaluation" | "mini");
                        let owner = if source_error {
                            self.audible_text().or_else(|| {
                                // A stopped score has no installed identity. An
                                // unknown audible revision must not borrow editor text.
                                self.audible_scene.is_none().then(|| {
                                    let scene = self.scenes.current();
                                    (scene.id, scene.editor.revision())
                                })
                            })
                        } else {
                            None
                        };
                        let alert = alert.or_else(|| {
                            owner.and_then(|(scene, revision)| {
                                self.evaluation_alert(scene, revision)
                            })
                        });
                        // The log takes the message whole; the footer takes
                        // the part of it a player can act on.
                        self.log.push_with(
                            LogLevel::Error,
                            &diagnostic.kind,
                            diagnostic.message.clone(),
                            alert,
                        );
                        self.errors.set(
                            ErrorOwner::Evaluation,
                            player_facing_error(&diagnostic.message),
                        );
                        #[cfg(feature = "supercollider")]
                        if owner
                            .and_then(|(scene, _)| self.scenes.get(scene))
                            .is_some_and(|s| {
                                s.language() == rustel_runtime::Language::SuperCollider
                            })
                        {
                            self.push_supercollider_post_line(format!(
                                "ERROR: {}",
                                player_facing_error(&diagnostic.message)
                            ));
                        }
                        self.update_failure = owner;
                        // It can arrive before the install's own answer,
                        // which then clears the footer: see `settle_swap`.
                        if diagnostic.kind == "live-error"
                            && diagnostic.message.starts_with(REPLACEMENT_REFUSED)
                        {
                            self.refused_swap = Some(player_facing_error(&diagnostic.message));
                        }
                    }
                    (StudioDiagnosticLevel::Error, false) => {
                        // Not `set_error`: that logs the same text it shows,
                        // and here those are deliberately different - the
                        // whole message under the part that spoke, the
                        // player's half on the footer.
                        self.log.push_with(
                            LogLevel::Error,
                            &diagnostic.kind,
                            diagnostic.message.clone(),
                            alert,
                        );
                        self.errors
                            .set(ErrorOwner::Engine, player_facing_error(&diagnostic.message));
                    }
                    (StudioDiagnosticLevel::Warning, _) => {
                        self.log.push_with(
                            LogLevel::Warn,
                            &diagnostic.kind,
                            diagnostic.message.clone(),
                            alert,
                        );
                        if diagnostic.kind == "gamepad" {
                            self.toast(diagnostic.message.clone());
                        }
                        if diagnostic.kind == "preview" {
                            self.end_failed_preview(&diagnostic.message);
                        }
                        self.status = if diagnostic.kind == "sample-failed" {
                            status_sample_failure(
                                &diagnostic.message,
                                self.ui_settings.show_full_paths,
                            )
                        } else {
                            diagnostic.message
                        };
                    }
                    (StudioDiagnosticLevel::Info, _) => {
                        self.log.push_with(
                            LogLevel::Info,
                            &diagnostic.kind,
                            diagnostic.message.clone(),
                            alert,
                        );
                        // A `.log()` line is one per sounding note: news for
                        // the log panel it lands in, but a footer that
                        // echoed each one would flicker through every hap.
                        if diagnostic.kind != "log" {
                            // A device coming or going is news wherever the
                            // eyes are, not only on the status line under
                            // everything.
                            if diagnostic.kind == "gamepad" || diagnostic.kind == "input" {
                                self.toast(diagnostic.message.clone());
                            }
                            self.status = diagnostic.message;
                        }
                    }
                    // The log keeps it; the footer stays on the music. The
                    // stream facts arrive beside an install, and a fact that
                    // took the status line replaced "playing from the top".
                    (StudioDiagnosticLevel::Note, _) => {
                        self.log.push_with(
                            LogLevel::Info,
                            &diagnostic.kind,
                            diagnostic.message,
                            alert,
                        );
                    }
                    (StudioDiagnosticLevel::Trace, _) => {
                        self.log.push_with(
                            LogLevel::Debug,
                            &diagnostic.kind,
                            diagnostic.message,
                            alert,
                        );
                    }
                }
                self.dirty_frame = true;
            }
            StudioControlEvent::Snapshot(snapshot) => {
                let now = Instant::now();
                self.dirty_frame |= if self.stop_requested {
                    self.audio_advisory.reset() | self.power_advisory.reset()
                } else {
                    self.audio_advisory.observe(&snapshot, now)
                        | self.power_advisory.observe(&snapshot, now)
                };
                // A score can finish draining while the keyboard keeps the
                // device open. There is no device-stop acknowledgement in
                // that case; the snapshot confirms the score has finished.
                if self.stop_requested && !snapshot.playing {
                    self.settle_stopped_transport();
                    self.status = "score stopped".into();
                }
                // Snapshots also arrive while the engine is stopped. Clear
                // an engine failure only after playback has resumed.
                if snapshot.playing && !snapshot.stopping {
                    self.clear_error(ErrorOwner::Engine);
                }
                self.input_meter.observe(
                    rustel_audio::MasterLevels {
                        peak: snapshot.input_peak,
                        lufs: f32::NEG_INFINITY,
                        clipped_blocks: 0,
                        // The input's own meter: the limiter is on the
                        // output, so nothing here is reduced.
                        reduction: 1.0,
                    },
                    Instant::now(),
                );
                self.dirty_frame |= self.visual.install_snapshot_clock(&snapshot);
                // A closed tap can still have an unfinished writer. Only its
                // structural final reply releases the capture identity.
                if self.snapshot.as_ref() != Some(&*snapshot) {
                    // The light is held from here, not read off the
                    // current peak at paint time: a live microphone
                    // crosses the threshold several times a second, and a
                    // chip lit from the instantaneous value strobed at the
                    // frame rate for as long as anyone sat near it.
                    if snapshot.input_peak > INPUT_LIGHT_PEAK {
                        self.input_lit_at = Some(Instant::now());
                    }
                    if let Some(device) = snapshot.device.as_ref() {
                        self.resting_output = Some(device.name().to_owned());
                    }
                    let last = self.snapshot.take();
                    self.follow_preview_loading(
                        last.as_ref()
                            .and_then(|last| last.audition_loading.as_deref()),
                        snapshot.audition_loading.as_deref(),
                    );
                    self.snapshot = Some(*snapshot);
                    self.poll_score_theme();
                    #[cfg(feature = "supercollider")]
                    self.poll_supercollider_post();
                    self.dirty_frame = true;
                }
            }
            StudioControlEvent::Stopped(stop) => {
                self.settle_stopped_transport();
                self.status = if stop.acknowledged {
                    "audio stopped cleanly".into()
                } else {
                    "audio stopped; the device did not acknowledge before the deadline".into()
                };
                self.snapshot = None;
            }
            StudioControlEvent::EngineFailure(failure) => {
                if failure.playback_stopped {
                    // A Stop still draining ends here too. The status says
                    // so now, because no later snapshot finds a stop to
                    // settle.
                    if self.stop_requested {
                        self.status = "score stopped".into();
                    }
                    self.end_playback();
                    self.snapshot = None;
                }
                self.set_error(ErrorOwner::Engine, Self::failure_line(&failure));
            }
            StudioControlEvent::LinkRefused => {
                self.link = LinkFollow::Off;
                self.status = "link session not joined".into();
                self.dirty_frame = true;
            }
        }
        self.refresh_input_lint(input_channels_before);
    }

    pub(super) fn handle_evaluation(&mut self, outcome: EvaluationOutcome) {
        let sent = self.inflight.remove(&outcome.request_id);
        if sent.is_some() {
            self.finish_evaluation_request(outcome.request_id, outcome_success(&outcome.result));
        }
        // Only the armed request's own outcome ends the arming. A newer
        // launch makes the worker answer the OLD request with a cancel
        // after the new one is already armed here; that answer is about
        // the old one.
        self.launch_arming.answered(outcome.request_id);
        match outcome.result {
            Ok(install) if install.answered_repeat => {
                // A repeat launch press answered with the launch already
                // playing (or about to): nothing new was installed. The
                // save is still recorded - the request carried it - but the
                // log gets no second "installed" line, and the visuals keep
                // the look-ahead a restart would throw away.
                if let Some(sent) = &sent.as_ref().filter(|sent| sent.record) {
                    self.record_save(SaveStatus::Installed, &sent.source, None, None);
                }
                self.status = "already playing from the top".to_owned();
                if let Some(sent) = &sent {
                    if let Some((scene, revision)) = sent.editor_owner() {
                        self.resolve_evaluation_alert(scene, revision);
                    }
                    self.retire_other_scene_failure(sent.scene);
                }
                // Successful installs clear unowned runtime footers. Their
                // log alerts retain their separate lifetime.
                if self.update_failure.is_none() {
                    self.clear_error(ErrorOwner::Evaluation);
                }
            }
            Ok(install) => {
                self.visual.start();
                let is_live_reinstall = sent.as_ref().is_some_and(|sent| sent.live_reinstall);
                // A held update can land its layout before this answer:
                // then nothing is due. Generations, not hashes: a reinstall
                // of the same text still owes its own layout.
                if self
                    .layout_generation
                    .is_none_or(|landed| landed < install.generation)
                {
                    self.layout_due = Some(install.generation);
                    self.layout_due_is_live_reinstall = is_live_reinstall;
                } else {
                    self.layout_due = None;
                    self.layout_due_is_live_reinstall = false;
                }
                if let Some(sent) = &sent.as_ref().filter(|sent| sent.record) {
                    self.record_save(SaveStatus::Installed, &sent.source, None, None);
                }
                if !is_live_reinstall {
                    // The status line is read mid-set, over the music, by someone
                    // whose hands are busy. It says what happened, not how it was
                    // arranged: "prefetched" and "cuts over atomically" describe a
                    // guarantee the engine owes itself, and the log below keeps
                    // that wording for anyone debugging.
                    self.awaited_swap = install.pending_cutover.then(|| AwaitedSwap {
                        generation: install.generation,
                        text: sent.as_ref().and_then(PendingEvaluation::editor_owner),
                        request: sent
                            .as_ref()
                            .filter(|sent| !sent.preview)
                            .map(|sent| sent.request_id),
                    });
                    let stage = if install.pending_cutover {
                        UPDATE_SWAPS_IN
                    } else {
                        "playing from the top"
                    };
                    // A preview keeps its own word, so the footer still says
                    // what sounds over the score.
                    if !sent.as_ref().is_some_and(|sent| sent.preview) {
                        self.status = stage.to_owned();
                        if let Some(clock) = self.snapshot.as_ref().map(|snapshot| &snapshot.clock)
                        {
                            let source = clock.in_port.clone();
                            if let Some(source) = source {
                                self.status = format!("updated - following {source} for tempo");
                            }
                        }
                    }
                    self.log.push(
                        LogLevel::Info,
                        "update",
                        format!(
                            "generation {} installed - {}",
                            install.generation,
                            if install.pending_cutover {
                                "replacement prefetched; audio cuts over atomically"
                            } else {
                                "playback started at cycle zero"
                            }
                        ),
                    );
                    if let Some(sent) = &sent {
                        if let Some((scene, revision)) = sent.editor_owner() {
                            self.resolve_evaluation_alert(scene, revision);
                        }
                        self.retire_other_scene_failure(sent.scene);
                    }
                    if self.update_failure.is_none() {
                        self.clear_error(ErrorOwner::Evaluation);
                    }
                }
            }
            Err(failure) => {
                if failure.kind == "cancelled" {
                    self.clear_error(ErrorOwner::Evaluation);
                    self.status = failure.message;
                } else {
                    let full = Self::failure_line(&failure);
                    if let Some(sent) = &sent.as_ref().filter(|sent| sent.record) {
                        self.record_save(SaveStatus::Rejected, &sent.source, Some(&full), None);
                    }
                    // The log keeps the complete route through replacement
                    // probing and callback dispatch. The footer keeps the
                    // actionable cause and source location.
                    let alert = sent
                        .as_ref()
                        .and_then(PendingEvaluation::editor_owner)
                        .and_then(|(scene, revision)| self.evaluation_alert(scene, revision));
                    self.log.push_with(LogLevel::Error, "update", full, alert);
                    #[cfg(feature = "supercollider")]
                    if sent
                        .as_ref()
                        .and_then(|sent| self.scenes.get(sent.scene))
                        .is_some_and(|s| s.language() == rustel_runtime::Language::SuperCollider)
                    {
                        self.push_supercollider_post_line(format!(
                            "ERROR: {}",
                            player_facing_error(&failure.message)
                        ));
                    }
                    let footer = self
                        .note_untrusted_import(&failure)
                        .or_else(|| self.note_csound_refusal(&failure))
                        .unwrap_or_else(|| player_facing_error(&failure.message));
                    self.errors.set(ErrorOwner::Evaluation, footer);
                    // A refused preview owes no re-run of the score.
                    self.update_refused(
                        sent.as_ref().and_then(PendingEvaluation::editor_owner),
                        sent.as_ref()
                            .filter(|sent| !sent.preview)
                            .map(|sent| sent.request_id),
                    );
                    // The line that said the update was on its way is over.
                    // A status another message has already replaced stays.
                    if self.status == EVALUATING {
                        self.status = UPDATE_REFUSED.into();
                    }
                }
            }
        }
        self.dirty_frame = true;
    }

    #[cfg(feature = "supercollider")]
    fn poll_supercollider_post(&mut self) {
        let Some(snap) = self.snapshot.as_ref() else {
            return;
        };
        let generation = snap.session_generation;
        if self.sc_post_generation == Some(generation) {
            return;
        }
        let lines = Arc::clone(&snap.supercollider_post);
        let presets = Arc::clone(&snap.supercollider_presets);
        self.sc_post_generation = Some(generation);
        self.sc_post_presets = presets;
        for line in lines.iter() {
            self.log.push(LogLevel::Info, "sc", line.clone());
            self.push_supercollider_post_line(line.clone());
        }
    }

    #[cfg(feature = "supercollider")]
    fn push_supercollider_post_line(&mut self, line: String) {
        const MAX_POST_HISTORY: usize = 200;
        if line.starts_with("ERROR:") && self.sc_post_log.back().is_some_and(|prev| prev == &line) {
            return;
        }
        self.sc_post_log.push_back(line);
        while self.sc_post_log.len() > MAX_POST_HISTORY {
            self.sc_post_log.pop_front();
        }
    }

    /// End the line that promised a swap: the update plays, or the engine
    /// refused it and the last score keeps playing. A refused generation
    /// never publishes, so one that plays was not the one refused.
    pub(super) fn settle_swap(&mut self) {
        let Some(awaited) = self.awaited_swap else {
            return;
        };
        let audible = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.audible_generation);
        let refused = self.refused_swap.take();
        let line = if audible == Some(awaited.generation) {
            UPDATE_PLAYING
        } else if let Some(footer) = refused {
            self.errors.set(ErrorOwner::Evaluation, footer);
            self.update_refused(awaited.text, awaited.request);
            UPDATE_REFUSED
        } else if audible.is_some_and(|audible| audible > awaited.generation) {
            UPDATE_PLAYING
        } else {
            return;
        };
        self.awaited_swap = None;
        if self.status == UPDATE_SWAPS_IN {
            self.status = line.to_owned();
        }
        self.dirty_frame = true;
    }

    fn evaluation_alert(&mut self, scene: SceneId, revision: Revision) -> Option<String> {
        // Closed scenes cannot add entries. Prune their old entries to keep
        // ownership bounded by the open scenes, even across repeated closes.
        self.evaluation_alerts
            .retain(|scene, _| self.scenes.get(*scene).is_some());
        self.scenes.get(scene)?;
        self.evaluation_alerts
            .entry(scene)
            .and_modify(|refused| *refused = (*refused).max(revision))
            .or_insert(revision);
        Some(format!("evaluation:{scene:?}"))
    }

    pub(super) fn resolve_evaluation_alert(&mut self, scene: SceneId, revision: Revision) {
        if self
            .evaluation_alerts
            .get(&scene)
            .is_some_and(|refused| revision >= *refused)
        {
            self.evaluation_alerts.remove(&scene);
            self.dirty_frame |= self.log.resolve_alert(&format!("evaluation:{scene:?}")) > 0;
        }
        // A failure whose scene was closed has no later update to resolve it.
        if self.update_failure.is_some_and(|(about, refused)| {
            self.scenes.get(about).is_none() || (about == scene && revision >= refused)
        }) {
            self.update_failure = None;
            self.clear_error(ErrorOwner::Evaluation);
        }
    }

    /// An install from `scene` retires the footer failure of any other
    /// scene: the footer reports the latest update, and that one worked. The
    /// other scene's log alert stays open until its own text is accepted.
    fn retire_other_scene_failure(&mut self, scene: SceneId) {
        if self.update_failure.is_some_and(|(about, _)| about != scene) {
            self.update_failure = None;
            self.clear_error(ErrorOwner::Evaluation);
        }
    }

    /// The audible scene and the revision installed in the engine. The
    /// editor can already contain newer text when a callback failure arrives.
    pub(super) fn audible_text(&self) -> Option<(SceneId, Revision)> {
        let scene = self.audible_scene?;
        self.scenes.get(scene)?;
        Some((scene, self.visual_revision?))
    }

    pub(super) fn mark_engine_disconnected(&mut self) {
        self.finish_evaluation_feedback(false);
        let input_channels_before = self.lint_input_channels();
        if self.engine_connected {
            self.engine_connected = false;
            self.end_playback();
            self.pending_evaluation = None;
            self.inflight.clear();
            self.pending_withdrawals.clear();
            self.prebake_queue.clear();
            self.prebake_inflight = None;
            self.deferred_score_update = None;
            self.snapshot = None;
            self.set_error(
                ErrorOwner::Engine,
                "studio engine worker disconnected".into(),
            );
        }
        self.refresh_input_lint(input_channels_before);
    }

    /// An engine failure as one line: its kind, then what it says.
    ///
    /// Without the guard the line said `audio: audio: audio output ...
    /// failed`, because the error's own Display already opens with the
    /// kind the failure carries beside it.
    fn failure_line(failure: &super::super::EngineFailure) -> String {
        if failure
            .message
            .strip_prefix(&failure.kind)
            .is_some_and(|rest| rest.starts_with(": "))
        {
            return failure.message.clone();
        }
        format!("{}: {}", failure.kind, failure.message)
    }
}

/// One evaluation the studio sent: where its text came from.
#[derive(Clone)]
pub(super) struct EvaluatedRevision {
    /// None while a replay editor displays a different block.
    pub(super) revision: Option<Revision>,
    pub(super) source: Arc<str>,
    pub(super) scene: SceneId,
    pub(super) replay_block: Option<ReplayBlock>,
}

/// The editor revisions (and their text and scene) that were sent for
/// evaluation, keyed by source hash, so a layout coming back from the engine
/// can be placed in the coordinates it was written for.
#[derive(Default)]
pub(super) struct RevisionCache {
    pub(super) entries: HashMap<String, EvaluatedRevision>,
    pub(super) order: VecDeque<String>,
}

impl RevisionCache {
    pub(super) fn remember(
        &mut self,
        hash: String,
        revision: impl Into<Option<Revision>>,
        source: Arc<str>,
        scene: SceneId,
        replay_block: Option<ReplayBlock>,
    ) {
        if self.entries.contains_key(&hash) {
            self.order.retain(|candidate| candidate != &hash);
        }
        self.entries.insert(
            hash.clone(),
            EvaluatedRevision {
                revision: revision.into(),
                source,
                scene,
                replay_block,
            },
        );
        self.order.push_back(hash);
        while self.order.len() > MAX_EVALUATION_REVISIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    pub(super) fn get(&self, hash: &str) -> Option<EvaluatedRevision> {
        self.entries.get(hash).cloned()
    }
}

/// Whether a visual's call is still in the text: its range survived the
/// edits since evaluation, still names the painter, and its line has not
/// been commented out. Anything else releases the rows it was given.
///
/// A range that was deleted outright cannot be followed back through an
/// undo - both of its ends collapsed onto one offset - so the evaluated
/// text is consulted as well: if the call is sitting on the line its start
/// maps to, it is back.
pub(super) fn visual_is_alive(
    editor: &Editor,
    revision: Revision,
    evaluated_source: Option<&str>,
    visual: &UiVisual,
) -> bool {
    let document = editor.document();
    let names_painter = |range: &std::ops::Range<usize>| {
        document
            .slice(ByteOffset(range.start)..ByteOffset(range.end))
            .is_ok_and(|text| text.contains(visual.kind.as_str()))
    };
    let followed = editor
        .map_range_since(revision, visual.from..visual.to)
        .filter(names_painter);
    let range = match followed {
        Some(range) => range,
        None => {
            // The trail cannot grow a range back after a deletion, so look
            // for the evaluated call text on the line its start maps to.
            let Some(call) = evaluated_source.and_then(|source| source.get(visual.from..visual.to))
            else {
                return false;
            };
            let Some(start) = editor.map_offset_since(revision, visual.from) else {
                return false;
            };
            let Ok(line) = document.line_of(ByteOffset(start)) else {
                return false;
            };
            let content = document.line_content_range(line);
            let Ok(text) = document.slice(content.clone()) else {
                return false;
            };
            let Some(found) = text.find(call) else {
                return false;
            };
            content.start.0 + found..content.start.0 + found + call.len()
        }
    };
    let Ok(line) = document.line_of(ByteOffset(range.start)) else {
        return false;
    };
    let line_start = document.line_start(line).0;
    let Ok(prefix) = document.slice(ByteOffset(line_start)..ByteOffset(range.start)) else {
        return false;
    };
    !prefix.trim_start().starts_with("//")
}

/// Rows each widget of a layout occupies, anchored after the line of its
/// call. Every painter is inline in the studio: `.pianoroll()` and
/// `._pianoroll()` alike draw beneath the line that asked for them.
pub(super) fn virtual_rows_for(
    layout: &UiLayout,
    anchor: impl Fn(usize) -> Option<usize>,
    alive: impl Fn(&UiVisual) -> bool,
) -> Result<Vec<VirtualRowSpec>, String> {
    layout
        .visuals
        .iter()
        // A plain `pianoroll()` is global: it paints on the stage behind
        // the score (see `paint_stage`), and takes no rows. Its `_`
        // twin is the inline one.
        .filter(|visual| visual.kind != "markcss" && visual.inline)
        .filter_map(|visual| {
            // A round widget needs room to be round; a time-axis widget does
            // not, and stealing twelve rows for a scope would push the score
            // off a laptop screen.
            let height = match visual.kind.as_str() {
                "pianoroll" | "punchcard" => 8,
                // On its side the roll needs the height it gave to time.
                "wordfall" => 12,
                "scope" | "tscope" | "fscope" | "spectrum" | "print" => 6,
                "spiral" => 12,
                "pitchwheel" => 10,
                // A small window on the clip: enough rows for its shape,
                // not so many that a lane of videos eats the score.
                "video" => 8,
                other => return Some(Err(format!("unknown inline visual kind {other:?}"))),
            };
            if !alive(visual) {
                return None;
            }
            let at = anchor(visual.to)?;
            Some(Ok(VirtualRowSpec::new(
                Arc::<str>::from(visual.id.as_str()),
                ByteOffset(at),
                height,
            )))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    mod auto_evaluate {
        //! Tests for the auto evaluate path in `app/evaluation.rs`.

        use crate::app::tests::support::*;
        use crate::app::*;

        /// A studio playing one scene, with auto evaluate on or off. The
        /// scene keeps the score `app_over` opened, "$: s(\"bd\")".
        fn playing_app(directory: &std::path::Path, auto: bool) -> (App, SceneId) {
            let mut app = app_over(directory);
            app.ui_settings.auto_evaluate = auto;
            app.snapshot = Some(sounding(true, false));
            let scene = app.scenes.current().id;
            (app, scene)
        }

        /// The evaluations one auto apply queued, pending or in flight.
        fn queued_by(app: &App, scene: SceneId) -> Vec<PendingEvaluation> {
            app.pending_evaluation
                .iter()
                .chain(app.inflight.values())
                .filter(|pending| pending.scene == scene)
                .cloned()
                .collect()
        }

        fn clear_queued(app: &mut App) {
            app.pending_evaluation = None;
            app.inflight.clear();
        }

        /// Off is the default for a reason: nothing applies itself, and the
        /// press stays the only way an edit becomes sound.
        #[test]
        fn off_leaves_the_updates_to_the_press() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), false);
            app.auto_evaluate();
            assert!(
                queued_by(&app, scene).is_empty(),
                "no evaluation left without a press"
            );
        }

        /// A stopped set is not started by typing. Update is how playback
        /// starts, and the studio does not make that decision alone.
        #[test]
        fn a_paused_edit_does_not_start_a_stopped_set() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = plain_app(directory.path(), "$: s(\"bd\")\n");
            app.ui_settings.auto_evaluate = true;
            app.snapshot = None;
            app.auto_evaluate();
            assert!(
                queued_by(&app, scene).is_empty(),
                "a stopped set stays put until update starts it"
            );
        }

        /// A pause that ends just after Stop must not start the set again.
        #[test]
        fn a_paused_edit_does_not_restart_a_set_being_stopped() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            app.stop_requested = true;
            app.auto_evaluate();
            assert!(
                queued_by(&app, scene).is_empty(),
                "the stop holds while the snapshot still says playing"
            );
        }

        /// The apply itself: queued while the set plays, and no flash, because
        /// a flash confirms a press and nobody pressed anything. The launch
        /// row is off by default, so the edit lands at once. The edit is of
        /// its scene.
        #[test]
        fn a_paused_edit_applies_itself_without_a_flash() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            app.auto_evaluate();
            let queued = queued_by(&app, scene);
            assert_eq!(queued.len(), 1, "the paused edit was queued");
            assert_eq!(&*queued[0].source, "$: s(\"bd\")\n");
            assert_eq!(queued[0].launch, Launch::Now);
            assert_eq!(
                app.install_mark(&queued[0]),
                (false, scene.0),
                "the edit is of its scene"
            );
            assert!(
                app.evaluation_feedback.is_none(),
                "an auto apply begins no flash"
            );
            clear_queued(&mut app);
        }

        /// The launch row owns the line an applied edit lands on, the same
        /// line an update waits for: off plays it at once, beat and cycle
        /// hold it for the line the row names.
        #[test]
        fn the_launch_row_names_the_line_its_edits_land_on() {
            for (quantise, launch) in [
                (settings::Quantise::Off, Launch::Now),
                (
                    settings::Quantise::Beat,
                    Launch::Quantised { unit_cycles: 0.25 },
                ),
                (
                    settings::Quantise::Cycle,
                    Launch::Quantised { unit_cycles: 1.0 },
                ),
            ] {
                let directory = tempfile::tempdir().expect("temp dir");
                let (mut app, scene) = playing_app(directory.path(), true);
                app.ui_settings.quantise = quantise;
                app.auto_evaluate();
                let queued = queued_by(&app, scene);
                assert_eq!(queued.len(), 1, "{quantise:?} queued its edit");
                assert_eq!(
                    queued[0].launch, launch,
                    "{quantise:?} lands where the launch row says"
                );
                clear_queued(&mut app);
            }
        }

        /// The typing pause gates the apply: a pump inside the pause holds it,
        /// and the pump after it applies. The flag is spent either way, so a
        /// pause that elapsed while the set was stopped never fires when
        /// playback later starts.
        #[test]
        fn the_typing_pause_gates_the_apply() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            app.dispatch_editor(Command::PasteText("$: s(\"hh\")\n".into()))
                .expect("edit the score");
            assert!(app.auto_evaluate_due, "the edit armed the apply");
            app.pump_turn();
            assert!(
                queued_by(&app, scene).is_empty(),
                "inside the pause nothing applies"
            );
            assert!(
                app.auto_evaluate_due,
                "the apply waits inside the pause, it is not lost"
            );
            let elapsed =
                app.ui_settings.typing_pause.duration() + std::time::Duration::from_millis(50);
            app.last_edit_at = std::time::Instant::now()
                .checked_sub(elapsed)
                .expect("backdate the edit");
            // An idle worker still says stopped every 100 ms, and the drain
            // at a pump's head is read before the apply at its end: a word
            // landed between the two spends the pause on a set that reads
            // stopped. Put the playing picture back, owe the pause again,
            // and pump at once - nothing new arrives between two pumps run
            // back to back, so the next one runs clean through.
            let mut applied = false;
            for _ in 0..50 {
                app.snapshot = Some(sounding(true, false));
                app.pump_turn();
                if !app.auto_evaluate_due && !queued_by(&app, scene).is_empty() {
                    applied = true;
                    break;
                }
                app.auto_evaluate_due = true;
            }
            assert!(applied, "past the pause the edit applies");
            clear_queued(&mut app);

            // A pause that elapsed while stopped buys nothing later.
            app.auto_evaluate_due = true;
            app.snapshot = None;
            app.last_edit_at = std::time::Instant::now()
                .checked_sub(elapsed)
                .expect("backdate the edit");
            app.pump_turn();
            assert!(
                !app.auto_evaluate_due,
                "the elapsed pause is spent stopped, not saved up"
            );
        }

        /// While one score plays, the typing pause applies an edit of that
        /// score alone: an edit of another score stays in its file, the pause
        /// says why, and the evaluate key is the one that runs it.
        #[test]
        fn the_pause_stays_on_the_playing_score() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            playing_this(&mut app, scene, "$: s(\"bd\")\n");

            // An edit of the playing score still applies by itself.
            app.dispatch_editor(Command::PasteText("$: s(\"bd\")\n$: s(\"hh\")\n".into()))
                .expect("edit the playing score");
            app.auto_evaluate();
            assert!(
                !queued_by(&app, scene).is_empty(),
                "the playing score keeps its auto apply"
            );
            clear_queued(&mut app);

            // A second scene: an edit of it sends nothing, and the pause says
            // why. The playing score is left alone.
            app.new_scene(false);
            let other = app.scenes.current().id;
            app.dispatch_editor(Command::PasteText("$: s(\"cp\")\n".into()))
                .expect("edit the other score");
            app.auto_evaluate();
            assert!(
                queued_by(&app, other).is_empty(),
                "the pause sent nothing for the other score"
            );
            assert!(
                queued_by(&app, scene).is_empty(),
                "the pause sent nothing for the playing score either"
            );
            assert!(
                app.status.contains("another score is playing"),
                "the pause says why: {}",
                app.status
            );

            // The press runs the edited score.
            app.dispatch_editor(Command::Evaluate).expect("the press");
            assert!(
                !queued_by(&app, other).is_empty(),
                "the evaluate key runs the edited score"
            );

            // Until it lands, the pressed score is the one the set is about
            // to play, and an edit of it applies by itself.
            app.dispatch_editor(Command::PasteText("$: s(\"hh\")\n".into()))
                .expect("edit the score on its way");
            app.auto_evaluate();
            assert!(
                queued_by(&app, other)
                    .iter()
                    .any(|pending| pending.source.contains("hh")),
                "the score on its way takes the pause"
            );

            // A newer press of a third score is the one that lands, so an
            // edit of the earlier one waits for a press of its own.
            app.new_scene(false);
            app.dispatch_editor(Command::PasteText("$: s(\"cp*2\")\n".into()))
                .expect("a third score");
            app.dispatch_editor(Command::Evaluate)
                .expect("the newer press");
            let earlier = app.scenes.index_of(other).expect("the earlier score");
            app.select_scene(earlier);
            app.dispatch_editor(Command::PasteText("$: s(\"bd*2\")\n".into()))
                .expect("edit the earlier score");
            app.auto_evaluate();
            assert!(
                !queued_by(&app, other)
                    .iter()
                    .any(|pending| pending.source.contains("bd*2")),
                "the earlier score waits for its press"
            );
        }

        /// A studio that is playing this text, as an install would leave it.
        fn playing_this(app: &mut App, scene: SceneId, score: &str) {
            app.snapshot = Some(sounding(true, false));
            app.audible_scene = Some(scene);
            app.installed_revision = Some(source_revision(score));
            app.evaluated_source = Some(std::sync::Arc::from(score));
        }

        /// Run the typing pause out and pump until `done` observes what the
        /// apply left - the worker of an idle studio keeps reporting the set
        /// stopped, and a pause spent that way has to be owed again.
        fn past_the_pause(app: &mut App, done: impl Fn(&App) -> bool) {
            let elapsed =
                app.ui_settings.typing_pause.duration() + std::time::Duration::from_millis(50);
            app.last_edit_at = std::time::Instant::now()
                .checked_sub(elapsed)
                .expect("backdate the edit");
            for _ in 0..200 {
                app.snapshot = Some(sounding(true, false));
                app.pump_turn();
                if done(app) {
                    return;
                }
                app.auto_evaluate_due = true;
            }
            panic!("the apply never landed");
        }

        /// A playing scene whose language changes is read again on its next
        /// update, though its text is the same.
        #[test]
        fn a_language_change_is_not_a_repeat_of_what_plays() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            let score = app.editor().source();
            playing_this(&mut app, scene, &score);
            assert!(app.install_would_be_redundant(scene, &score));

            app.set_scene_language(Language::Tidal);
            assert!(!app.install_would_be_redundant(scene, &score));
        }

        /// A paused edit that adds no instruction sends nothing to the
        /// engine: a lane that fires on each update, such as `oneshot`,
        /// does not fire for a label half typed. The file still takes the
        /// words, and a press of the same text still applies - the player
        /// asked for that one.
        #[test]
        fn a_paused_edit_with_no_new_instruction_sends_nothing() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            playing_this(&mut app, scene, "$: s(\"bd\")\n");

            app.scenes.current_mut().editor =
                Editor::new("$: s(\"bd\")\n$:").expect("type the label");
            app.auto_evaluate_due = true;
            let skipped = |app: &App| {
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.text.contains("auto update skipped"))
            };
            past_the_pause(&mut app, skipped);
            assert!(
                queued_by(&app, scene).is_empty(),
                "no update left for a label half typed"
            );
            let file = directory.path().join("first.strudel");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::fs::read_to_string(&file).ok().as_deref() != Some("$: s(\"bd\")\n$:") {
                app.pump_turn();
                assert!(
                    std::time::Instant::now() < deadline,
                    "the file never took the words"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }

            let request_id = app.next_request_id;
            let pressed = app.editor().source();
            app.handle_editor_effect(EditorEffect::Evaluate {
                revision: app.editor().revision(),
                source: ropey::Rope::from_str(&pressed),
            })
            .expect("press the same text");
            assert_eq!(
                app.next_request_id,
                request_id + 1,
                "a press is owed its update, whatever the text"
            );
        }

        /// A format adds no instruction either, but it was asked for: the
        /// pause after it applies the formatted text.
        #[test]
        fn a_format_is_applied_after_the_pause() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            let source = "$: s( \"bd\" )\n";
            playing_this(&mut app, scene, source);
            app.scenes.current_mut().editor = Editor::new(source).expect("editor");

            app.format_current_selection();
            assert_eq!(app.status, "formatted");
            assert!(app.auto_evaluate_due, "the format armed the apply");
            app.auto_evaluate();
            let queued = queued_by(&app, scene);
            assert_eq!(queued.len(), 1, "the format is applied");
            assert_eq!(queued[0].source.as_ref(), "$: s(\"bd\")\n");
            assert!(app.formatted.is_none(), "and only once");
        }

        /// An undo back to what plays, while an edit waits for its line,
        /// replaces that edit. Skipped, the edit would land.
        #[test]
        fn an_undo_to_what_plays_replaces_an_armed_edit() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            let source = "$: s(\"bd\")\n";
            playing_this(&mut app, scene, source);
            app.scenes.current_mut().editor = Editor::new(source).expect("editor");
            app.launch_arming
                .arm(scene, 1, source_revision("$: s(\"sd\")\n"), None);

            app.auto_evaluate_due = true;
            past_the_pause(&mut app, |app| !queued_by(app, scene).is_empty());
            assert_eq!(queued_by(&app, scene)[0].source.as_ref(), source);
        }

        /// Save leaves the sound as it is, so its format is not applied.
        #[test]
        fn a_save_that_formats_sends_nothing() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            let source = "$: s( \"bd\" )\n";
            playing_this(&mut app, scene, source);
            app.scenes.current_mut().editor = Editor::new(source).expect("editor");
            app.ui_settings.format.format_on_save = true;
            app.save_scene();
            assert_eq!(app.editor().source(), "$: s(\"bd\")\n");
            app.auto_evaluate();
            assert!(queued_by(&app, scene).is_empty(), "the sound is left alone");
        }

        /// A format that lands on the text already playing sends nothing,
        /// but the file still takes it.
        #[test]
        fn a_format_back_to_what_plays_is_saved() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            playing_this(&mut app, scene, "$: s(\"bd\")\n");
            let untidy = "$: s( \"bd\" )\n";
            app.scenes.current_mut().editor = Editor::new(untidy).expect("editor");
            app.write_scene(scene, std::sync::Arc::from(untidy));
            app.wait_for_saves();

            app.format_current_selection();
            app.auto_evaluate();
            app.wait_for_saves();
            assert!(queued_by(&app, scene).is_empty(), "it already plays");
            let file = std::fs::read_to_string(&app.scenes.current().path).expect("file");
            assert_eq!(file, "$: s(\"bd\")\n");
        }

        /// While a launch waits armed for its line, the skip stands down:
        /// the armed score is a decision the edit must supersede, not land
        /// over.
        #[test]
        fn a_paused_edit_while_another_score_is_armed_still_applies() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            playing_this(&mut app, scene, "$: s(\"bd\")\n");
            app.launch_arming
                .arm(scene, 1, source_revision("$: s(\"cp\")\n"), None);

            app.scenes.current_mut().editor =
                Editor::new("$: s(\"bd\")\n$:").expect("type the label");
            app.auto_evaluate_due = true;
            past_the_pause(&mut app, |app| !queued_by(app, scene).is_empty());
            assert!(
                !queued_by(&app, scene).is_empty(),
                "an armed launch must be superseded, not landed over"
            );
        }

        /// An edit the worker holds until its sounds are ready is the same
        /// decision: while it is in flight, the skip stands down.
        #[test]
        fn a_paused_edit_while_an_update_is_held_still_applies() {
            let directory = tempfile::tempdir().expect("temp dir");
            let (mut app, scene) = playing_app(directory.path(), true);
            playing_this(&mut app, scene, "$: s(\"bd\")\n");
            app.inflight.insert(
                app.next_request_id,
                PendingEvaluation {
                    request_id: app.next_request_id,
                    scene,
                    editor_revision: Revision(7),
                    editor_attached: true,
                    source: std::sync::Arc::from("$: s(\"cp\")\n"),
                    launch: Launch::Now,
                    rewind: false,
                    record: true,
                    live_reinstall: false,
                    preview: false,
                    origin: rustel_runtime::ScoreOrigin::Own,
                    live_numbers: None,
                },
            );

            app.scenes.current_mut().editor =
                Editor::new("$: s(\"bd\")\n$:").expect("type the label");
            app.auto_evaluate_due = true;
            past_the_pause(&mut app, |app| !queued_by(app, scene).is_empty());
            assert!(
                !queued_by(&app, scene).is_empty(),
                "a held update must be superseded, not landed over"
            );
        }
    }

    mod evaluation {
        //! Tests for `app/evaluation.rs`.

        use crate::app::evaluation::*;
        use crate::app::tests::support::*;
        use crate::editor::{MemoryClipboard, Selection};

        /// A kept problem the update check no longer finds, as after a
        /// missing preset file is put in place, leaves the header count.
        #[test]
        fn a_clean_update_check_clears_a_kept_problem_of_its_revision() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let (scene, revision) = (app.scenes.current().id, app.editor().revision());
            app.absorb_lint(crate::lint::LintResult {
                scene,
                revision,
                input_channels: app.lint_input_channels(),
                diagnostics: vec![rustel_runtime::lint::Diagnostic {
                    level: rustel_runtime::lint::Level::Value,
                    message: "no preset".into(),
                    from: 0,
                    to: 1,
                }],
            });
            assert!(super::super::readiness::lint_has_problems(
                &app.lint[&scene]
            ));
            let source: std::sync::Arc<str> = app.editor().source().into();
            assert!(!app.refuse_unclean(revision, &source));
            assert!(!super::super::readiness::lint_has_problems(
                &app.lint[&scene]
            ));
        }

        #[test]
        fn only_the_underscored_painters_take_rows_the_plain_ones_are_the_stage() {
            let layout =
                rustel_runtime::ui_events::visual_layout("$: note(60)._pianoroll().scope()", 4)
                    .unwrap()
                    .ui_layout;
            let rows = virtual_rows_for(&layout, Some, |_| true).unwrap();
            assert_eq!(
                rows.len(),
                1,
                "the plain scope() paints on the stage, not in rows"
            );
            assert_eq!(rows[0].height, 8);
            let layout =
                rustel_runtime::ui_events::visual_layout("$: note(60)._pianoroll()._scope()", 4)
                    .unwrap()
                    .ui_layout;
            let rows = virtual_rows_for(&layout, Some, |_| true).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1].height, 6);
        }

        #[test]
        fn a_deleted_or_commented_call_releases_its_rows_and_undo_restores_them() {
            let source = "$: s(\"bd\")._pianoroll()\n$: s(\"hh\")._scope()\n";
            let mut editor = Editor::new(source).unwrap();
            let revision = editor.revision();
            let layout = rustel_runtime::ui_events::visual_layout(source, 1)
                .unwrap()
                .ui_layout;
            let alive = |editor: &Editor| {
                layout
                    .visuals
                    .iter()
                    .filter(|visual| visual_is_alive(editor, revision, Some(source), visual))
                    .map(|visual| visual.kind.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(alive(&editor), ["pianoroll", "scope"]);

            // Delete `._pianoroll()` from the first line.
            let call = source.find("._pianoroll()").unwrap();
            editor
                .set_selection(Selection::range(
                    ByteOffset(call),
                    ByteOffset(call + "._pianoroll()".len()),
                ))
                .unwrap();
            editor
                .dispatch(
                    Command::DeleteForward,
                    HistoryMoment(0),
                    &mut MemoryClipboard::default(),
                )
                .unwrap();
            assert_eq!(alive(&editor), ["scope"]);

            // Comment the second line out.
            let second = editor.source().find("$: s(\"hh\")").unwrap();
            editor
                .set_selection(Selection::caret(ByteOffset(second)))
                .unwrap();
            editor
                .dispatch(
                    Command::ToggleComment,
                    HistoryMoment(1_000),
                    &mut MemoryClipboard::default(),
                )
                .unwrap();
            assert!(alive(&editor).is_empty());

            editor.undo().unwrap();
            editor.undo().unwrap();
            assert_eq!(alive(&editor), ["pianoroll", "scope"]);
        }

        #[test]
        fn revision_cache_evicts_by_age_not_hash_sort_order() {
            let mut cache = RevisionCache::default();
            for index in 0..MAX_EVALUATION_REVISIONS {
                cache.remember(
                    format!("z{index:02}"),
                    Revision(index as u64),
                    Arc::from(""),
                    SceneId(1),
                    None,
                );
            }
            cache.remember(
                "a-newest".into(),
                Revision(99),
                Arc::from("newest"),
                SceneId(2),
                None,
            );

            let newest = cache.get("a-newest").unwrap();
            assert_eq!(newest.revision, Some(Revision(99)));
            assert_eq!(newest.scene, SceneId(2));
            assert!(cache.get("z00").is_none());
            assert_eq!(cache.order.len(), MAX_EVALUATION_REVISIONS);
        }

        /// The footer shows only the innermost clause and the tail of a nested
        /// engine refusal. The log keeps the whole message.
        #[test]
        fn a_refused_update_says_on_the_footer_only_what_a_player_can_act_on() {
            let engine = "the new score could not be played (scalar audio refused every onset of the \
             replacement's first window (unison 100 exceeds the native supersaw's 32-voice \
             ceiling)); the last audible score keeps playing";
            assert_eq!(
                player_facing_error(engine),
                "unison 100 exceeds the native supersaw's 32-voice ceiling - the last audible score \
             keeps playing"
            );

            // The orbit spelling of the same fault.
            let orbit = "the new score could not be played (scalar audio refused every onset of the \
             replacement's first window (orbit 19999999 is outside the orbits 0 to 15)); \
             putting the last audible score back";
            assert_eq!(
                player_facing_error(orbit),
                "orbit 19999999 is outside the orbits 0 to 15 - putting the last audible \
             score back"
            );

            // One level of nesting: the bracket is itself the reason.
            assert_eq!(
                player_facing_error("the new score could not be played (the engine went away)"),
                "the engine went away"
            );

            // Everything else is left exactly as it is - a syntax error with
            // brackets of its own must not be taken apart.
            for other in [
                "line 2: unexpected token )",
                "sound \"abcde\" is not in the library",
                "",
                "the new score could not be played",
            ] {
                assert_eq!(player_facing_error(other), other);
            }

            let callback = "javascript: replacement query failed; last-good score kept (pattern \
            callback 14 failed: TypeError: not a function - line 28, column 90)";
            assert_eq!(
                player_facing_error(callback),
                "not a function - line 28, column 90"
            );
        }

        /// A repeat launch press answered with the launch already playing is
        /// not a second install: one "installed" line in the log, a status that
        /// says the score is already playing, and the visuals left as they are.
        #[test]
        fn an_answered_repeat_press_is_not_announced_as_a_second_install() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            for request_id in [1, 2] {
                app.inflight.insert(
                    request_id,
                    PendingEvaluation {
                        request_id,
                        scene,
                        editor_revision: app.scenes.current().editor.revision(),
                        editor_attached: true,
                        source: Arc::from("$: s(\"bd\")"),
                        launch: Launch::Quantised { unit_cycles: 1.0 },
                        rewind: true,
                        record: true,
                        live_reinstall: false,
                        preview: false,
                        origin: rustel_runtime::ScoreOrigin::Own,
                        live_numbers: None,
                    },
                );
            }
            let install = |answered_repeat| crate::StudioInstall {
                generation: 7,
                source_revision: "r".into(),
                pending_cutover: true,
                answered_repeat,
                held: false,
            };
            let installed_lines = |app: &App| {
                app.log
                    .lines()
                    .iter()
                    .filter(|line| line.text.contains("generation 7 installed"))
                    .count()
            };

            app.handle_evaluation(EvaluationOutcome {
                request_id: 1,
                editor_revision: 0,
                result: Ok(install(false)),
            });
            assert_eq!(installed_lines(&app), 1);
            assert!(app.visual.running());
            app.visual.stop();

            app.handle_evaluation(EvaluationOutcome {
                request_id: 2,
                editor_revision: 0,
                result: Ok(install(true)),
            });
            assert_eq!(installed_lines(&app), 1, "no second install line");
            assert_eq!(app.status, "already playing from the top");
            assert!(
                !app.visual.running(),
                "the answer does not restart the visuals"
            );
            assert!(!app.is_evaluating(), "both requests were answered");
        }

        /// A reinstall of the same text owes its own layout: until that
        /// layout lands, the cells the reinstall made are not known yet.
        #[test]
        fn a_reinstall_of_the_same_text_owes_its_own_layout() {
            use rustel_runtime::ui_events::{UiLayout, UiLayoutEnvelope, source_revision};
            let revision = source_revision("$: s(\"bd\")");
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let layout = |generation| {
                StudioControlEvent::local_layout(UiLayoutEnvelope::new(
                    UiLayout::new(
                        generation,
                        revision.clone(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    )
                    .expect("a layout"),
                ))
            };
            let install = |generation| crate::StudioInstall {
                generation,
                source_revision: revision.clone(),
                pending_cutover: false,
                answered_repeat: false,
                held: false,
            };
            app.handle_control(layout(1));
            app.handle_evaluation(EvaluationOutcome {
                request_id: 1,
                editor_revision: 0,
                result: Ok(install(2)),
            });
            assert_eq!(app.layout_due, Some(2), "the same text, a new generation");
            app.handle_control(layout(2));
            assert_eq!(app.layout_due, None);

            app.handle_control(layout(3));
            app.handle_evaluation(EvaluationOutcome {
                request_id: 2,
                editor_revision: 0,
                result: Ok(install(3)),
            });
            assert_eq!(app.layout_due, None, "its layout came first");
        }

        /// A live replacement can report several layers of engine routing around
        /// one JavaScript mistake. The footer names the mistake and its location;
        /// Studio Log retains the complete diagnostic for debugging.
        #[test]
        fn a_callback_failure_keeps_engine_routing_out_of_the_footer() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let message = "javascript: replacement query failed; last-good score kept (pattern \
            callback 14 failed: TypeError: not a function - line 28, column 90)";

            app.handle_evaluation(EvaluationOutcome {
                request_id: 17,
                editor_revision: 0,
                result: Err(crate::EngineFailure {
                    kind: "evaluation".into(),
                    message: message.into(),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });

            assert_eq!(
                app.errors.visible(),
                Some("not a function - line 28, column 90")
            );
            assert_eq!(
                app.log.lines().back().map(|line| line.text.as_str()),
                Some(
                    "evaluation: javascript: replacement query failed; last-good score kept (pattern \
                 callback 14 failed: TypeError: not a function - line 28, column 90)"
                )
            );
        }

        /// A refusal arrives late for an origin on the saved list. The Trust
        /// page keeps one row for this origin.
        #[test]
        fn a_stale_import_refusal_adds_no_second_row_for_a_saved_origin() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let origin = "https://scripts.invalid";
            app.prefs.import_origins.push(origin.to_owned());

            app.handle_evaluation(EvaluationOutcome {
                request_id: 17,
                editor_revision: 0,
                result: Err(crate::EngineFailure {
                    kind: "untrusted-import".into(),
                    message: format!("{origin} is not trusted for import()"),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });
            assert!(app.blocked_imports.is_empty());

            // Enter on a refused row of the same origin adds nothing.
            app.blocked_imports.push(origin.to_owned());
            let refused = app
                .permission_rows()
                .iter()
                .position(|row| {
                    matches!(
                        row,
                        crate::settings::PermissionRow::Origin { origin: named, allowed: false }
                            if named == origin
                    )
                })
                .expect("the refused row");
            app.permit_row(refused);
            assert_eq!(app.prefs.import_origins, [origin]);
            assert!(app.blocked_imports.is_empty());
        }

        #[test]
        fn an_engine_failure_alert_clears_when_playback_resumes() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let unseen_before = app.log.unseen();
            let failure = "audio output failed while playing live";

            app.handle_control(StudioControlEvent::EngineFailure(crate::EngineFailure {
                kind: "audio".into(),
                message: failure.into(),
                recoverable: true,
                playback_stopped: true,
            }));
            assert!(app.errors.get(ErrorOwner::Engine).is_some());
            assert_eq!(app.log.unseen(), unseen_before + 1);

            app.handle_control(StudioControlEvent::Snapshot(Box::new(sounding(
                false, false,
            ))));
            assert!(app.errors.get(ErrorOwner::Engine).is_some());
            assert_eq!(app.log.unseen(), unseen_before + 1);

            app.handle_control(StudioControlEvent::Snapshot(Box::new(sounding(
                true, false,
            ))));
            assert!(app.errors.get(ErrorOwner::Engine).is_none());
            assert_eq!(app.log.unseen(), unseen_before, "the header alert clears");
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.text.contains(failure) && line.resolved),
                "the failure remains in the log as resolved history"
            );

            app.handle_control(StudioControlEvent::EngineFailure(crate::EngineFailure {
                kind: "audio".into(),
                message: failure.into(),
                recoverable: true,
                playback_stopped: true,
            }));
            assert!(app.errors.get(ErrorOwner::Engine).is_some());
            assert_eq!(app.log.unseen(), unseen_before + 1);
            app.log.push(LogLevel::Warn, "other", "unrelated warning");
            app.handle_control(StudioControlEvent::Snapshot(Box::new(sounding(
                true, false,
            ))));
            assert_eq!(
                app.log.unseen(),
                unseen_before + 1,
                "an unrelated warning keeps its header alert"
            );
        }

        /// A failure that stops the set ends the snippet previewed under
        /// it. Closing the column afterwards puts no score back on the
        /// stopped engine.
        #[cfg(feature = "hydra")]
        #[test]
        fn a_failure_that_stops_the_set_ends_the_preview_under_it() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            let score = Arc::<str>::from("$: s(\"bd\")");
            app.snapshot = Some(sounding(true, false));
            app.installed_revision = Some(source_revision(&score));
            app.audible_scene = Some(scene);
            app.visual_revision = Some(app.editor().revision());
            app.evaluated_source = Some(Arc::clone(&score));
            app.preview_snippet_score("$: s(\"hh*8\")");
            app.pending_evaluation = None;
            app.inflight.clear();

            app.handle_control(StudioControlEvent::EngineFailure(crate::EngineFailure {
                kind: "audio".into(),
                message: "audio stopped while switching to Speakers".into(),
                recoverable: true,
                playback_stopped: true,
            }));
            assert!(
                app.snippet_preview.is_none(),
                "the failure ended the preview"
            );
            let next = app.next_request_id;
            app.stop_preview();
            assert_eq!(
                app.next_request_id, next,
                "closing the column started the set again: {}",
                app.status
            );
            assert!(app.pending_evaluation.is_none() && app.inflight.is_empty());
        }

        /// A worker lost between a Stop and the snapshot that confirms it
        /// leaves the header on STOPPED, not on STOPPING for the rest of
        /// the run.
        #[test]
        fn a_worker_lost_during_a_stop_leaves_the_transport_stopped() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(sounding(true, false));
            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            app.mark_engine_disconnected();

            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30))
                .expect("terminal");
            terminal
                .draw(|frame| app.paint_into(frame, Instant::now()).expect("frame paints"))
                .expect("draw");
            let buffer = terminal.backend().buffer();
            let rows = (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>();
            assert!(
                rows.iter().any(|row| row.contains("STOPPED")),
                "the header says the transport stopped: {rows:#?}"
            );
            assert!(
                rows.iter().all(|row| !row.contains("STOPPING")),
                "the header waits for a stop no worker will confirm: {rows:#?}"
            );
        }

        /// A failure that stops the set while a Stop lets the tail ring
        /// ends that stop. The status line says the score stopped, not that
        /// its tail still rings.
        #[test]
        fn a_failure_during_a_stop_says_the_score_stopped() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(sounding(true, false));
            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            assert!(app.status.starts_with("stopping"), "{}", app.status);

            app.handle_control(StudioControlEvent::EngineFailure(crate::EngineFailure {
                kind: "audio".into(),
                message: "audio stopped while switching to Speakers".into(),
                recoverable: true,
                playback_stopped: true,
            }));
            app.handle_control(StudioControlEvent::Snapshot(Box::new(sounding(
                false, false,
            ))));
            assert_eq!(app.status, "score stopped");
        }

        /// A launch still queued for its line when a failure stops the set
        /// plays at once on the stopped engine. Its outcome stays its own:
        /// the install retires the refusal it replaces.
        #[test]
        fn a_launch_queued_when_a_failure_stops_the_set_keeps_its_outcome() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(sounding(true, false));
            refuse_alert_update(&mut app, 1);
            type_text(&mut app, " ");
            let scene = app.scenes.current();
            let (id, revision) = (scene.id, scene.editor.revision());
            let source = Arc::<str>::from(scene.editor.source());
            app.inflight.insert(
                2,
                PendingEvaluation {
                    request_id: 2,
                    scene: id,
                    editor_revision: revision,
                    editor_attached: true,
                    source,
                    launch: Launch::Quantised { unit_cycles: 1.0 },
                    rewind: false,
                    record: false,
                    live_reinstall: false,
                    preview: false,
                    origin: rustel_runtime::ScoreOrigin::Own,
                    live_numbers: None,
                },
            );

            app.handle_control(StudioControlEvent::EngineFailure(crate::EngineFailure {
                kind: "audio".into(),
                message: "audio stopped while switching to Speakers".into(),
                recoverable: true,
                playback_stopped: true,
            }));
            app.handle_evaluation(EvaluationOutcome {
                request_id: 2,
                editor_revision: revision.0,
                result: Ok(alert_install(false)),
            });
            assert_eq!(app.update_failure, None, "the install kept the refusal");
            assert_eq!(app.errors.get(ErrorOwner::Evaluation), None);
        }

        /// A refused update that a permit runs again replaces the score
        /// under a preview, and so it ends the preview. Closing the column
        /// afterwards puts nothing back over the permitted update.
        #[cfg(feature = "hydra")]
        #[test]
        fn a_permitted_re_run_ends_the_preview_under_the_score() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            let score = Arc::<str>::from("$: s(\"bd\")\n");
            app.snapshot = Some(sounding(true, false));
            app.installed_revision = Some(source_revision(&score));
            app.audible_scene = Some(scene);
            app.visual_revision = Some(app.editor().revision());
            app.evaluated_source = Some(Arc::clone(&score));
            // The edit the engine refused is still in the buffer.
            let edit = "$: s(\"bd*2\")\n";
            app.scenes.current_mut().editor = Editor::new(edit).expect("editor");
            app.update_failure = Some((scene, app.editor().revision()));
            app.preview_snippet_score("$: s(\"hh*8\")");
            app.pending_evaluation = None;
            app.inflight.clear();

            app.retry_refused_update();
            assert!(
                app.pending_evaluation
                    .iter()
                    .chain(app.inflight.values())
                    .any(|sent| &*sent.source == edit),
                "the permitted update ran again"
            );
            let next = app.next_request_id;
            app.stop_preview();
            assert_eq!(
                app.next_request_id, next,
                "closing the column put the old score back: {}",
                app.status
            );
        }

        /// A setup that applies while a newer preview waits behind it
        /// installs the sounding text again and keeps that preview.
        /// Closing the column afterwards puts the score back.
        #[cfg(feature = "hydra")]
        #[test]
        fn a_setup_re_install_keeps_the_preview_waiting_behind_it() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            let score = Arc::<str>::from("$: s(\"bd\")\n");
            app.snapshot = Some(sounding(true, false));
            app.installed_revision = Some(source_revision(&score));
            app.audible_scene = Some(scene);
            app.visual_revision = Some(app.editor().revision());
            app.evaluated_source = Some(Arc::clone(&score));
            // The first example sounds under the score.
            app.preview_snippet_score("$: s(\"hh*8\")");
            let first = Arc::clone(&app.snippet_preview.as_ref().expect("a preview").source);
            app.installed_revision = Some(source_revision(&first));
            app.evaluated_source = Some(first);
            app.pending_evaluation = None;
            app.inflight.clear();
            // A setup goes out, and the second example follows it.
            app.prebake_inflight = Some(PrebakeRequest {
                request_id: 4_242,
                scope: PrebakeScope::Global,
                source: Arc::from("globalThis.g = 1"),
                reinstall_after: true,
            });
            app.preview_snippet_score("$: s(\"cp*4\")");

            app.handle_prebake(PrebakeOutcome {
                request_id: 4_242,
                scope: PrebakeScope::Global,
                result: Ok(()),
                defined_names: None,
            });
            app.pending_evaluation = None;
            app.inflight.clear();
            app.stop_preview();
            assert!(
                app.pending_evaluation
                    .iter()
                    .chain(app.inflight.values())
                    .any(|sent| sent.source == score),
                "closing the column did not put the score back: {}",
                app.status
            );
        }

        /// ^⇧S on a setup tab runs the setup and nothing else. The next
        /// ordinary update of the playing score joins the running cycle.
        /// It does not take a rewind that nobody asked it for.
        #[test]
        fn a_rewind_on_a_setup_tab_does_not_rewind_the_next_update() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let score = app.scenes.current().id;
            app.snapshot = Some(sounding(true, false));
            app.audible_scene = Some(score);
            app.open_prebake(PrebakeScope::Local);
            press(
                &mut app,
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            );

            let index = app.scenes.index_of(score).expect("the score");
            app.select_scene(index);
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            let newest = app
                .pending_evaluation
                .as_ref()
                .or_else(|| app.inflight.values().max_by_key(|sent| sent.request_id))
                .expect("the update went out");
            assert_eq!(newest.scene, score);
            assert!(!newest.rewind, "the update joins the running cycle");
        }

        #[test]
        fn unowned_engine_failures_do_not_borrow_an_editors_position() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.audible_scene = Some(app.scenes.current().id);
            app.visual_revision = None;
            app.handle_control(StudioControlEvent::Diagnostic(
                crate::engine::StudioDiagnostic {
                    kind: "evaluation".into(),
                    message: "callback failed - line 2".into(),
                    recoverable: true,
                    level: StudioDiagnosticLevel::Error,
                    alert: None,
                },
            ));
            assert_eq!(app.update_failure, None);
            assert!(app.errors.get(ErrorOwner::Evaluation).is_some());

            app.visual_revision = Some(app.editor().revision());
            app.handle_evaluation(EvaluationOutcome {
                request_id: u64::MAX,
                editor_revision: app.editor().revision().0,
                result: Err(crate::EngineFailure {
                    kind: "evaluation".into(),
                    message: "refused replacement - line 3".into(),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });
            assert_eq!(
                app.update_failure, None,
                "an unknown request does not own the audible score's source position"
            );
            assert!(app.errors.get(ErrorOwner::Evaluation).is_some());
        }

        /// A score waits behind a setup it may depend on.
        #[test]
        fn a_score_never_overtakes_a_queued_setup() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.prebake_inflight = Some(PrebakeRequest {
                request_id: 1,
                scope: PrebakeScope::Global,
                source: Arc::from("globalThis.g = 1"),
                reinstall_after: false,
            });
            app.prebake_queue.push_back(PrebakeRequest {
                request_id: 2,
                scope: PrebakeScope::Local,
                source: Arc::from("globalThis.l = 1"),
                reinstall_after: true,
            });

            app.queue_evaluation(app.editor().revision(), Arc::from("$: s(\"bd\")"));
            assert!(
                app.pending_evaluation.is_some() && app.inflight.is_empty(),
                "a score was sent ahead of a setup"
            );
        }

        /// A `.log()` line is a note that sounded: the log panel takes it at
        /// Info - where the quiet floor keeps it - and the footer's status is
        /// left alone, one hap per line.
        #[test]
        fn a_log_line_lands_in_the_panel_without_touching_the_status() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.status = "ready".to_owned();
            for message in [
                "[hap] 0/1 → 1/4: note:c s:sine",
                "[hap] 1/4 → 1/2: note:c s:sine",
            ] {
                app.handle_control(StudioControlEvent::Diagnostic(
                    crate::engine::StudioDiagnostic {
                        kind: "log".into(),
                        message: message.into(),
                        recoverable: true,
                        level: StudioDiagnosticLevel::Info,
                        alert: None,
                    },
                ));
            }
            let logged = app
                .log
                .lines()
                .iter()
                .filter(|line| line.kind.as_str() == "log")
                .collect::<Vec<_>>();
            assert_eq!(logged.len(), 2, "both lines are in the panel");
            assert!(
                logged
                    .iter()
                    .all(|line| line.level == LogLevel::Info && line.text.contains("[hap] "))
            );
            assert_eq!(app.status, "ready", "the status line keeps its own words");
        }

        /// A local sound that failed to load is named by its file on the
        /// status line, so the reason is not pushed off it. The Log and the
        /// full paths setting keep the whole URL.
        #[test]
        fn a_failed_local_sample_is_named_by_its_file_on_the_status_line() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let reason = "1335 MB is over the 128 MB video limit - raise biggest video in Settings";
            let message = format!("file:///Users/player/Downloads/long take [1].webm: {reason}");
            let failed = || {
                StudioControlEvent::Diagnostic(crate::engine::StudioDiagnostic::message(
                    "sample-failed",
                    message.clone(),
                ))
            };

            app.handle_control(failed());
            assert_eq!(app.status, format!("long take [1].webm: {reason}"));
            assert_eq!(
                app.log.lines().back().map(|line| line.text.as_str()),
                Some(message.as_str()),
                "the Log keeps the whole URL"
            );

            app.ui_settings.show_full_paths = true;
            app.handle_control(failed());
            assert_eq!(app.status, message);

            let remote = "https://host/kits/kick.wav: connection refused";
            app.ui_settings.show_full_paths = false;
            app.handle_control(StudioControlEvent::Diagnostic(
                crate::engine::StudioDiagnostic::message("sample-failed", remote),
            ));
            assert_eq!(app.status, remote, "a remote address stays whole");
        }

        fn pending_alert_update(app: &mut App, request_id: u64) -> (SceneId, Revision) {
            let scene = app.scenes.current();
            let owner = (scene.id, scene.editor.revision());
            app.inflight.insert(
                request_id,
                PendingEvaluation {
                    request_id,
                    scene: owner.0,
                    editor_revision: owner.1,
                    editor_attached: true,
                    source: Arc::from(scene.editor.source()),
                    launch: Launch::Now,
                    rewind: false,
                    record: false,
                    live_reinstall: false,
                    preview: false,
                    origin: rustel_runtime::ScoreOrigin::Own,
                    live_numbers: None,
                },
            );
            owner
        }

        fn refuse_alert_update(app: &mut App, request_id: u64) -> (SceneId, Revision) {
            let owner = pending_alert_update(app, request_id);
            app.handle_evaluation(EvaluationOutcome {
                request_id,
                editor_revision: owner.1.0,
                result: Err(crate::EngineFailure {
                    kind: "evaluation".into(),
                    message: format!("refused request {request_id}"),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });
            owner
        }

        fn refused_replacement() -> StudioControlEvent {
            StudioControlEvent::Diagnostic(crate::StudioDiagnostic {
                kind: "live-error".into(),
                message: "the new score could not be played (Csound is not permitted); \
                          the last audible score keeps playing"
                    .into(),
                recoverable: true,
                level: StudioDiagnosticLevel::Error,
                alert: None,
            })
        }

        fn swap_install(generation: u64) -> crate::StudioInstall {
            crate::StudioInstall {
                generation,
                pending_cutover: true,
                ..alert_install(false)
            }
        }

        /// The refusal can reach the app before the install's answer. The
        /// footer says the refusal, not that the update is on its way, and
        /// a permission can still run the update again.
        #[test]
        fn a_replacement_refused_before_its_answer_is_not_said_to_swap_in() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let owner = pending_alert_update(&mut app, 7);
            app.handle_control(refused_replacement());
            app.handle_evaluation(EvaluationOutcome {
                request_id: 7,
                editor_revision: owner.1.0,
                result: Ok(swap_install(9)),
            });
            assert_eq!(app.status, UPDATE_SWAPS_IN);

            app.settle_swap();
            assert_eq!(app.status, UPDATE_REFUSED);
            assert!(
                app.errors
                    .get(ErrorOwner::Evaluation)
                    .is_some_and(|footer| footer.contains("Csound is not permitted")),
                "{:?}",
                app.errors.get(ErrorOwner::Evaluation)
            );
            assert_eq!(app.update_failure, Some(owner));
        }

        /// The line that promised a swap ends when the update plays.
        #[test]
        fn the_footer_stops_promising_a_swap_once_the_update_plays() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let owner = pending_alert_update(&mut app, 7);
            app.handle_evaluation(EvaluationOutcome {
                request_id: 7,
                editor_revision: owner.1.0,
                result: Ok(swap_install(9)),
            });
            let mut snapshot = sounding(true, false);
            snapshot.audible_generation = Some(8);
            app.snapshot = Some(snapshot.clone());
            app.settle_swap();
            assert_eq!(app.status, UPDATE_SWAPS_IN, "the old score still plays");

            snapshot.audible_generation = Some(9);
            app.snapshot = Some(snapshot);
            app.settle_swap();
            assert_eq!(app.status, UPDATE_PLAYING);
            assert_eq!(app.update_failure, None);
        }

        fn alert_install(answered_repeat: bool) -> crate::StudioInstall {
            crate::StudioInstall {
                generation: 7,
                source_revision: "r".into(),
                pending_cutover: true,
                answered_repeat,
                held: false,
            }
        }

        #[test]
        fn clean_lint_resolves_its_scene_even_when_another_scene_owns_the_footer() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let unseen_before = app.log.unseen();
            let first = refuse_alert_update(&mut app, 1);
            app.new_scene(false);
            let second = refuse_alert_update(&mut app, 2);
            assert_ne!(first.0, second.0);
            assert_eq!(app.log.unseen(), unseen_before + 2);

            assert!(app.select_scene(0));
            type_text(&mut app, " ");
            app.absorb_lint(crate::lint::LintResult {
                scene: first.0,
                revision: app.editor().revision(),
                input_channels: app.lint_input_channels(),
                diagnostics: Vec::new(),
            });
            assert_eq!(app.log.unseen(), unseen_before + 1);
            assert_eq!(app.update_failure, Some(second));
            assert_eq!(
                app.errors.get(ErrorOwner::Evaluation),
                Some("refused request 2")
            );
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.text.contains("request 1") && line.resolved)
            );
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.text.contains("request 2") && !line.resolved)
            );
        }

        #[test]
        fn an_install_clears_another_scenes_footer_and_preserves_unrelated_alerts() {
            for answered_repeat in [false, true] {
                let directory = tempfile::tempdir().expect("temp dir");
                let mut app = app_over(directory.path());
                app.log.push(LogLevel::Warn, "device", "unrelated warning");
                let unseen_before = app.log.unseen();
                let first = refuse_alert_update(&mut app, 1);
                pending_alert_update(&mut app, 3);
                app.new_scene(false);
                refuse_alert_update(&mut app, 2);
                assert_eq!(app.log.unseen(), unseen_before + 2);

                app.handle_evaluation(EvaluationOutcome {
                    request_id: 3,
                    editor_revision: first.1.0,
                    result: Ok(alert_install(answered_repeat)),
                });
                assert_eq!(app.log.unseen(), unseen_before + 1);
                // The footer follows the latest install. The other scene's
                // log alert stays open.
                assert_eq!(app.update_failure, None);
                assert_eq!(app.errors.get(ErrorOwner::Evaluation), None);
                assert!(
                    app.log
                        .lines()
                        .iter()
                        .any(|line| line.text.contains("request 1") && line.resolved)
                );
                assert!(
                    app.log
                        .lines()
                        .iter()
                        .any(|line| line.text.contains("request 2") && !line.resolved)
                );
                assert!(
                    app.log
                        .lines()
                        .iter()
                        .any(|line| line.kind == "device" && !line.resolved)
                );
            }
        }

        #[test]
        fn cancelled_unowned_and_older_updates_do_not_resolve_newer_alerts() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let unseen_before = app.log.unseen();
            let old = pending_alert_update(&mut app, 1);
            type_text(&mut app, " ");
            let refused = refuse_alert_update(&mut app, 2);
            assert!(refused.1 > old.1);
            pending_alert_update(&mut app, 3);

            app.handle_evaluation(EvaluationOutcome {
                request_id: 3,
                editor_revision: refused.1.0,
                result: Err(crate::EngineFailure {
                    kind: "cancelled".into(),
                    message: "cancelled".into(),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });
            app.handle_evaluation(EvaluationOutcome {
                request_id: u64::MAX,
                editor_revision: refused.1.0,
                result: Ok(alert_install(false)),
            });
            app.handle_evaluation(EvaluationOutcome {
                request_id: 1,
                editor_revision: old.1.0,
                result: Ok(alert_install(false)),
            });
            assert_eq!(app.log.unseen(), unseen_before + 1);
            assert_eq!(app.update_failure, Some(refused));
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.text.contains("request 2") && !line.resolved)
            );
        }

        #[test]
        fn an_install_clears_an_unowned_runtime_footer_without_retiring_its_alert() {
            for answered_repeat in [false, true] {
                let directory = tempfile::tempdir().expect("temp dir");
                let mut app = app_over(directory.path());
                let unseen_before = app.log.unseen();
                let refused = refuse_alert_update(&mut app, 1);
                app.handle_control(StudioControlEvent::Diagnostic(crate::StudioDiagnostic {
                    kind: "audio".into(),
                    message: "reverb capacity reached".into(),
                    recoverable: true,
                    level: StudioDiagnosticLevel::Error,
                    alert: None,
                }));
                assert_eq!(app.log.unseen(), unseen_before + 2);

                type_text(&mut app, " ");
                app.absorb_lint(crate::lint::LintResult {
                    scene: refused.0,
                    revision: app.editor().revision(),
                    input_channels: app.lint_input_channels(),
                    diagnostics: Vec::new(),
                });
                assert_eq!(app.log.unseen(), unseen_before + 1);
                assert_eq!(
                    app.errors.get(ErrorOwner::Evaluation),
                    Some("reverb capacity reached")
                );

                let accepted = pending_alert_update(&mut app, 2);
                app.handle_evaluation(EvaluationOutcome {
                    request_id: 2,
                    editor_revision: accepted.1.0,
                    result: Ok(alert_install(answered_repeat)),
                });
                assert!(app.errors.get(ErrorOwner::Evaluation).is_none());
                assert_eq!(app.log.unseen(), unseen_before + 1);
                assert!(app.log.lines().iter().any(|line| {
                    line.kind == "audio" && line.text == "reverb capacity reached" && !line.resolved
                }));
            }
        }
    }
}
