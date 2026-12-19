//! Quitting and play state: the two-press Ctrl+Q quit (the chord itself,
//! claimed after the focused editor's Vim keys, and the press that calls an armed quit
//! off) and the immediate quit that stops audio and flushes scenes, the set
//! and prefs, plus the playing / stopping / evaluating checks, arming,
//! clean-up after playback stops, and the check that skips reinstalling an
//! identical score. It also holds the footer's per-owner error slots
//! (`ErrorOwner`, `AppErrors`) and `set_error` / `clear_error`, which show
//! an error and also write it to the log.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ErrorOwner {
    Editor,
    /// A prebake the checker or the engine refused. It outlives a score's
    /// refusal on purpose: the setup is still broken after the message that
    /// pushed it off the footer.
    Setup,
    Evaluation,
    Save,
    Preferences,
    Engine,
    Interface,
}

impl ErrorOwner {
    /// Every owner, in slot order.
    ///
    /// The footer keeps one message per owner in a fixed array indexed by
    /// this order, so the list and the enum have to agree. [`Self::slot`]
    /// is what keeps them honest: it matches exhaustively, so adding a
    /// variant without adding it here does not compile.
    pub(super) const ALL: [Self; 7] = [
        Self::Editor,
        Self::Setup,
        Self::Evaluation,
        Self::Save,
        Self::Preferences,
        Self::Engine,
        Self::Interface,
    ];

    /// Which slot this owner's message lives in.
    pub(super) const fn slot(self) -> usize {
        match self {
            Self::Editor => 0,
            Self::Setup => 1,
            Self::Evaluation => 2,
            Self::Save => 3,
            Self::Preferences => 4,
            Self::Engine => 5,
            Self::Interface => 6,
        }
    }

    /// Temporary footer errors and their header alerts share a lifetime.
    pub(super) const fn transient_alert(self) -> Option<&'static str> {
        match self {
            Self::Editor => Some("error:editor"),
            Self::Interface => Some("error:interface"),
            Self::Setup | Self::Evaluation | Self::Save | Self::Preferences | Self::Engine => None,
        }
    }

    /// Engine failures stay visible until playback recovers; unlike a
    /// transient alert, their footer message must not expire on a timer.
    pub(super) const fn log_alert(self) -> Option<&'static str> {
        match self {
            Self::Engine => Some("error:engine"),
            _ => self.transient_alert(),
        }
    }
}

pub(super) const ERROR_OWNER_COUNT: usize = ErrorOwner::ALL.len();

const TRANSIENT_MESSAGE_DURATION: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub(super) struct OwnedError {
    sequence: u64,
    message: String,
    pub(super) expires_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct AppErrors {
    pub(super) entries: [Option<OwnedError>; ERROR_OWNER_COUNT],
    next_sequence: u64,
}

impl AppErrors {
    pub(super) fn set(&mut self, owner: ErrorOwner, message: String) {
        self.set_at(owner, message, Instant::now());
    }

    pub(super) fn set_at(&mut self, owner: ErrorOwner, message: String, now: Instant) {
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.entries[owner.slot()] = Some(OwnedError {
            sequence: self.next_sequence,
            message,
            // A refused gesture or clipboard action is temporary. Broken
            // scores, saves, setup and audio keep their error until resolved.
            expires_at: owner
                .transient_alert()
                .is_some()
                .then_some(now + TRANSIENT_MESSAGE_DURATION),
        });
    }

    /// Remove expired messages, yielding their owners to retire the badges too.
    pub(super) fn expire(&mut self, now: Instant) -> impl Iterator<Item = ErrorOwner> + '_ {
        ErrorOwner::ALL.into_iter().filter(move |owner| {
            let entry = &mut self.entries[owner.slot()];
            if entry
                .as_ref()
                .and_then(|error| error.expires_at)
                .is_some_and(|deadline| now >= deadline)
            {
                *entry = None;
                true
            } else {
                false
            }
        })
    }

    pub(super) fn clear(&mut self, owner: ErrorOwner) -> bool {
        self.entries[owner.slot()].take().is_some()
    }

    /// One owner's message, whether or not it is the one on show.
    pub(super) fn get(&self, owner: ErrorOwner) -> Option<&str> {
        self.entries[owner.slot()]
            .as_ref()
            .map(|error| error.message.as_str())
    }

    pub(super) fn visible(&self) -> Option<&str> {
        self.entries
            .iter()
            .flatten()
            .max_by_key(|error| error.sequence)
            .map(|error| error.message.as_str())
    }
}

/// Where an armed launch starts the score.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LaunchStart {
    /// The score joins the cycle that is already running.
    Join,
    /// The score starts at its own cycle zero.
    FromZero,
}

/// A quantised launch that waits for its cycle line, and the name its
/// countdown shows until the line.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum LaunchArming {
    /// No launch waits, and the countdown has no name.
    #[default]
    Idle,
    /// A launch waits for its cycle line. Its request is queued or with
    /// the worker.
    Armed {
        scene: SceneId,
        /// Only the outcome of this request ends the arming. The worker
        /// answers a superseded launch with a cancel for the old request
        /// after the new one is armed here.
        request: u64,
        /// The revision hash of the armed text. A second press of the same
        /// kind keeps this launch. [`LaunchStart`] says which kind.
        revision: String,
        /// The scene's name when it was armed, for a scene closed since.
        name: Option<String>,
        /// Where the score starts when the line arrives. A second press of
        /// the same kind waits. A rewind replaces a join.
        start: LaunchStart,
    },
    /// The armed request has its outcome, or a replay took the transport.
    /// The engine fires a launch one head-room early, so the countdown
    /// still runs to the line. It keeps this name until the next arming or
    /// a stop.
    Landing { name: String },
}

impl LaunchArming {
    /// Wait for the cycle line with `request`. The launch joins the
    /// cycle that is running. [`Self::mark_from_zero`] marks a rewind.
    pub(super) fn arm(
        &mut self,
        scene: SceneId,
        request: u64,
        revision: String,
        name: Option<String>,
    ) {
        *self = Self::Armed {
            scene,
            request,
            revision,
            name,
            start: LaunchStart::Join,
        };
    }

    /// The armed launch starts the score at cycle zero.
    pub(super) fn mark_from_zero(&mut self) {
        if let Self::Armed { start, .. } = self {
            *start = LaunchStart::FromZero;
        }
    }

    /// Whether the armed launch starts the score at cycle zero.
    pub(super) fn starts_from_zero(&self) -> bool {
        matches!(
            self,
            Self::Armed {
                start: LaunchStart::FromZero,
                ..
            }
        )
    }

    /// The outcome of `request` arrived. Only the armed request's own
    /// outcome ends the arming.
    pub(super) fn answered(&mut self, request: u64) {
        if self.carries(request) {
            self.disarm();
        }
    }

    /// The arming is over, and the countdown keeps the name.
    pub(super) fn disarm(&mut self) {
        if let Self::Armed { name, .. } = self {
            *self = match name.take() {
                Some(name) => Self::Landing { name },
                None => Self::Idle,
            };
        }
    }

    /// A stop: nothing waits, and nothing counts down.
    pub(super) fn cancel(&mut self) {
        *self = Self::Idle;
    }

    /// `request` was replaced before it was sent. No outcome comes for it,
    /// so an arming it carries ends here.
    pub(super) fn dropped_unsent(&mut self, request: u64) {
        if self.carries(request) {
            *self = Self::Idle;
        }
    }

    pub(super) fn is_armed(&self) -> bool {
        matches!(self, Self::Armed { .. })
    }

    pub(super) fn armed_scene(&self) -> Option<SceneId> {
        match self {
            Self::Armed { scene, .. } => Some(*scene),
            Self::Idle | Self::Landing { .. } => None,
        }
    }

    /// Whether `scene` waits for its line with the text of `revision`.
    pub(super) fn armed_with(&self, scene: SceneId, revision: &str) -> bool {
        matches!(self, Self::Armed { scene: armed, revision: text, .. }
            if *armed == scene && text == revision)
    }

    /// The name the countdown shows: the armed scene's name now, or the
    /// name it had when it was armed if it has closed since, or, after the
    /// arming ends, the name it kept until the line.
    pub(super) fn countdown_name(&self, scenes: &SceneSet) -> Option<String> {
        match self {
            Self::Idle => None,
            Self::Armed { scene, name, .. } => scenes
                .get(*scene)
                .map(|scene| scene.name().to_owned())
                .or_else(|| name.clone()),
            Self::Landing { name } => Some(name.clone()),
        }
    }

    fn carries(&self, request: u64) -> bool {
        matches!(self, Self::Armed { request: armed, .. } if *armed == request)
    }
}

impl App {
    pub(super) fn set_notice(&mut self, message: String) {
        self.status_notice = Some((message.clone(), Instant::now() + TRANSIENT_MESSAGE_DURATION));
        self.status = message;
        self.dirty_frame = true;
    }

    /// Retire a confirmation without clearing a newer prompt or error.
    pub(super) fn expire_notice(&mut self, now: Instant) {
        let Some((message, deadline)) = &self.status_notice else {
            return;
        };
        if self.status != *message {
            self.status_notice = None;
        } else if now >= *deadline {
            self.status.clear();
            self.status_notice = None;
            self.dirty_frame = true;
        }
    }

    pub(super) fn settle_stopped_transport(&mut self) {
        // A stop word for a transport already stopped settles nothing: it
        // would reset the advisories and discard the visual update the
        // held frame is showing - a flicker on a picture at rest. The
        // snapshot trails a real stop, so its last word still says playing
        // when the word the stop owes arrives.
        if !self.stop_requested && !self.is_playing() && !self.is_stopping() {
            return;
        }
        self.end_playback();
        // A waiting launch was cancelled by the stop. Keep plain updates:
        // a stop-then-update restart still wants its evaluation outcome.
        self.inflight
            .retain(|_, pending| matches!(pending.launch, Launch::Now));
    }

    /// Retire the state that lives only while the set plays. Every end of
    /// playback comes here: the stop the engine confirms, a failure that
    /// stops the set, and a lost worker. The requests sent to the engine
    /// stay. A failure cancels none of them, and the stopped engine
    /// answers each one.
    pub(super) fn end_playback(&mut self) {
        self.audio_advisory.reset();
        self.power_advisory.reset();
        self.worker.discard_visual_updates();
        self.visual.stop();
        self.sync_score_theme(None);
        self.pending_sliders.clear();
        self.moved_slider_values.clear();
        // No layout is owed by a set that stopped.
        self.layout_due = None;
        self.layout_due_is_live_reinstall = false;
        self.layout_generation = None;
        self.launch_arming.cancel();
        #[cfg(feature = "hydra")]
        self.end_snippet_audition();
        self.stop_requested = false;
        self.dirty_frame = true;
    }

    /// Unclaimed Ctrl+Q quits - except while a keybind learn holds the
    /// Settings sheet, where the chord is refused as a shortcut instead.
    /// `true` when the press was Ctrl+Q.
    pub(super) fn quit_key(&mut self, terminal_event: &Event) -> bool {
        let ctrl_q = matches!(terminal_event, Event::Key(key)
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Char('q')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.intersects(
                KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER
            ));
        if ctrl_q && self.keybind_learn.is_some() && self.settings_sheet.is_some() {
            self.status = "^Q is reserved for quit - choose another shortcut".into();
            self.dirty_frame = true;
            return true;
        }
        if ctrl_q {
            self.close_piano_mode();
            self.request_quit();
            return true;
        }
        false
    }

    /// `^Q`: ask once, then go.
    ///
    /// Quitting is the one shortcut with nothing behind it - the set stops,
    /// the sound stops, and the terminal comes back. Every edited scene is
    /// written on the way out, and a write that fails is reported in the
    /// shell. But a live set is not something to end by a finger-slip, and
    /// `^Q` sits next to `^W` (close scene) and `^E` (split) on the same
    /// hand. The menu's Quit row is a stray click away from its neighbours
    /// too.
    ///
    /// So the first press arms and says so, and the second goes. Any other
    /// press, click or paste calls it off - the same shape as the theme
    /// picker's second `d`, and deliberately not a timer, which would decide
    /// by a number nobody can defend.
    ///
    /// The external cancellation flag (a signal, `Ctrl-C`) is a different
    /// path entirely and is never asked twice: the answer there was given
    /// outside the studio.
    pub(super) fn request_quit(&mut self) {
        if !self.quit_armed {
            self.quit_armed = true;
            self.status = format!("{} again to quit", self.keybinds.hint(BindAction::Quit));
            self.dirty_frame = true;
            return;
        }
        self.quit_now();
    }

    /// Call off a quit that is still armed after the press, click or paste
    /// that answered it. An answer that confirms has quit by then, so this
    /// answer was anything else. `status` is the line the answer found. A
    /// line that the answer wrote stays, because it can be a prompt of its
    /// own. Otherwise the line says that the quit is off.
    pub(super) fn call_off_quit(&mut self, status: &str) {
        if !self.quit_armed {
            return;
        }
        self.quit_armed = false;
        if self.status == status {
            self.status = "quit cancelled".into();
        }
        self.dirty_frame = true;
    }

    /// Quit, no questions: the menu's Quit is a choice made with the eyes
    /// on it, not a chord a hand can land on by accident, so it goes at
    /// once. Everything on screen reaches disk before the shell comes
    /// back; the save worker is joined after the terminal is restored.
    pub(super) fn quit_now(&mut self) {
        self.quit_armed = false;
        // Silence first, then the filing.
        //
        // `request_stop` is an atomic flag the audio callback reads, so the
        // sound ends on the next buffer and over the choke ramp - five
        // milliseconds, not a click. The writes that follow take longer
        // than that: a scene goes to the save worker, the set file and the
        // preferences are each an atomic write, and on the way out the
        // save worker is joined. Doing them first would let a window closed
        // mid-set go on playing after it has left the screen.
        //
        // Nothing about the saving needs the engine: the scores are the
        // editor's text, and the set file and preferences are the
        // interface's own state.
        self.worker.request_stop();
        // A limiter mode still settling is what the strip showed last, so
        // it is part of what reaches disk.
        self.settle_limiter_mode();
        self.flush_dirty_scenes();
        self.flush_manifest();
        self.flush_prefs();
        self.quit = true;
    }

    /// Whether installing this source would replace the sounding score with
    /// a byte-identical one.
    ///
    /// Known cost, accepted deliberately: re-evaluating identical text is
    /// observable - a score keeping state on `window` advances each time.
    /// Upstream always re-evaluates. Here those scores do not step on a
    /// repeat press, and the status line says to stop first, which restarts
    /// at cycle zero.
    ///
    /// The alternative is to ignore presses inside a time window. That
    /// keeps those scores stepping, but the window length is arbitrary.
    ///
    /// Only while playing and not stopping. Stopped, update is how you start,
    /// and the text being unchanged is beside the point; mid-stop, the next
    /// update is how you cut the tail short.
    ///
    /// And only from the scene that is sounding: a duplicate of it is
    /// another scene with the same text, and launching that one is how the
    /// playing mark, the highlights and the tape move over to it.
    ///
    /// And only while no other text of that scene is on its way. An undo
    /// back to what plays must replace an armed edit, or the edit lands.
    pub(super) fn install_would_be_redundant(&self, scene: SceneId, source: &str) -> bool {
        // A launch on a cycle line that a gesture asked for goes to the
        // engine even with the sounding text: the press is a launch, not a
        // repeat of the last update. (An armed scene is no reason: the same
        // text re-pressed is answered before this, and a different text is
        // a new launch.)
        if !matches!(self.next_evaluation.launch, Launch::Now) {
            return false;
        }
        self.is_playing()
            && !self.is_stopping()
            && self.audible_scene == Some(scene)
            && !self.evaluation_on_its_way(scene)
            && self
                .deferred_score_update
                .as_ref()
                .is_none_or(|update| update.scene != scene)
            && self.installed_revision.as_deref() == Some(source_revision(source).as_str())
            && !self.controls_diverged_from(source)
    }

    /// Withdraw a deleted score while its launch still waits for a line or sounds.
    pub(super) fn withdraw_launches_of(&mut self, scene: SceneId) {
        if self
            .pending_evaluation
            .as_ref()
            .is_some_and(|pending| pending.scene == scene)
        {
            self.discard_pending_evaluation();
        }
        self.withdraw_deferred_update(scene);
        for pending in self
            .inflight
            .values()
            .filter(|pending| pending.scene == scene)
        {
            if !self.worker.try_cancel_launch(pending.request_id) {
                self.pending_withdrawals.push(pending.request_id);
            }
        }
    }

    /// Setup can finish for the set after the scene withdraws its score.
    pub(super) fn withdraw_deferred_update(&mut self, scene: SceneId) {
        self.deferred_score_update
            .take_if(|update| update.scene == scene);
    }

    /// Whether the score the set is about to play is `scene`'s: the last
    /// evaluation sent, held for its sounds or unanswered, or else the
    /// launch armed for its line.
    pub(super) fn evaluation_on_its_way(&self, scene: SceneId) -> bool {
        let latest = self.pending_evaluation.as_ref().or_else(|| {
            self.inflight
                .values()
                .max_by_key(|pending| pending.request_id)
        });
        match latest {
            Some(pending) => pending.scene == scene,
            None => self.launch_arming.armed_scene() == Some(scene),
        }
    }

    /// Whether any live-number or inline-slider cell was moved away from the
    /// literal written in `source`, so evaluating `source` must still run to
    /// restore the written value in the engine.
    pub(super) fn controls_diverged_from(&self, source: &str) -> bool {
        if self.moved_slider_values.is_empty() {
            return false;
        }
        let mut inline_sliders: Option<Vec<rustel_runtime::ui_events::LiveSlider>> = None;
        self.moved_slider_values.iter().any(|(id, moved)| {
            let literal = if let Some(range) = rustel_transpiler::live_number_range(id) {
                source.get(range).and_then(|text| text.parse::<f64>().ok())
            } else {
                let sliders = inline_sliders
                    .get_or_insert_with(|| rustel_runtime::ui_events::literal_sliders(source));
                sliders
                    .iter()
                    .find(|slider| slider.slider.id == *id)
                    .map(|slider| slider.slider.value)
            };
            literal.is_none_or(|value| (*moved - value).abs() > 1e-12)
        })
    }

    pub(super) fn is_playing(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.playing)
    }

    /// Whether event ranges may be described as sounding in the score.
    /// Tails remain audible during a graceful stop, but they are no longer
    /// scheduled events and must not keep their source text highlighted.
    pub(super) fn sounding_marks_visible(&self) -> bool {
        self.is_playing() && !self.is_stopping() && !self.stop_requested
    }

    pub(super) fn is_stopping(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.stopping)
    }

    pub(super) fn is_evaluating(&self) -> bool {
        // A launch waiting for its cycle line is armed, not evaluating: the
        // header keeps PLAYING and shows the countdown beside it. An update
        // held for its sounds is the same: the loading line says so.
        let armed = self.launch_arming.is_armed()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.launch.is_some());
        let held = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.loading.as_ref())
            .is_some_and(|cue| cue.waiting);
        (!self.inflight.is_empty() && !armed && !held)
            || self.pending_evaluation.is_some()
            || self.prebake_inflight.is_some()
            || !self.prebake_queue.is_empty()
            || self.deferred_score_update.is_some()
    }

    /// Every error the footer shows is also a line in the log, where it
    /// survives being overwritten by the next one.
    pub(super) fn set_error(&mut self, owner: ErrorOwner, message: String) {
        let kind = match owner {
            ErrorOwner::Editor => "editor",
            ErrorOwner::Setup => "setup",
            ErrorOwner::Evaluation => "update",
            ErrorOwner::Save => "save",
            ErrorOwner::Preferences => "prefs",
            ErrorOwner::Engine => "engine",
            ErrorOwner::Interface => "interface",
        };
        if let Some(alert) = owner.log_alert() {
            self.log
                .push_alert(LogLevel::Error, kind, message.clone(), alert);
        } else {
            self.log.push(LogLevel::Error, kind, message.clone());
        }
        self.errors.set(owner, message);
        self.dirty_frame = true;
    }

    pub(super) fn clear_error(&mut self, owner: ErrorOwner) {
        self.dirty_frame |= self.errors.clear(owner);
        if let Some(alert) = owner.log_alert() {
            self.dirty_frame |= if owner == ErrorOwner::Engine {
                self.log.resolve_alert(alert) > 0
            } else {
                self.log.retire_alert(alert) > 0
            };
        }
    }
}

#[cfg(test)]
mod tests {
    mod transport {
        //! Tests for `app/transport.rs`.

        use crate::app::tests::support::*;
        use crate::app::transport::*;

        /// A click and a paste call an armed quit off as a key does, so the
        /// next ^Q asks again instead of quitting at once.
        #[test]
        fn a_click_or_a_paste_calls_an_armed_quit_off() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))
                .expect("test terminal");
            terminal
                .draw(|frame| app.paint_into(frame, Instant::now()).expect("frame paints"))
                .expect("draw");
            let score = app.focused_map().expect("the score is drawn").area();
            let click = |kind| {
                Event::Mouse(MouseEvent {
                    kind,
                    column: score.x + 1,
                    row: score.y,
                    modifiers: KeyModifiers::NONE,
                })
            };

            for answer in [
                vec![
                    click(MouseEventKind::Down(MouseButton::Left)),
                    click(MouseEventKind::Up(MouseButton::Left)),
                ],
                vec![Event::Paste("x".into())],
            ] {
                press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
                assert!(app.quit_armed, "^Q armed the quit");
                for event in answer.iter().cloned() {
                    app.handle_terminal_event(event).expect("event handled");
                }
                assert!(!app.quit_armed, "{answer:?} left the quit armed");
                assert_eq!(app.status, "quit cancelled");
            }
            press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            assert!(!app.quit, "a single ^Q quit the studio");
        }

        /// A key that Vim takes calls an armed quit off as any other key does,
        /// and the status line says so.
        #[test]
        fn a_key_vim_takes_calls_an_armed_quit_off() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.ui_settings.editor_keybindings = crate::editor::EditorKeybindings::Vim;
            app.sync_editor_keybindings();

            press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            assert!(app.quit_armed, "^Q armed the quit");
            press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
            assert!(!app.quit_armed, "j left the quit armed");
            assert_eq!(app.status, "quit cancelled");
        }

        /// The press that calls an armed quit off keeps a line that its own
        /// handler wrote, because that line can be a prompt of its own.
        #[test]
        fn calling_the_quit_off_keeps_the_line_the_press_wrote() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());

            press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            assert!(app.quit_armed, "^Q armed the quit");
            press(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
            assert!(!app.quit_armed, "^E left the quit armed");
            assert!(
                app.status.starts_with("split"),
                "the split's own line stays: {}",
                app.status
            );
        }

        /// A modifier key alone answers nothing. A terminal that reports every
        /// key sends Ctrl alone before the second ^Q, and that ^Q still quits.
        #[test]
        fn a_modifier_key_alone_leaves_the_quit_armed() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());

            press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            assert!(app.quit_armed, "^Q armed the quit");
            press(
                &mut app,
                KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftControl),
                KeyModifiers::CONTROL,
            );
            assert!(app.quit_armed, "Ctrl alone called the quit off");
            press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            assert!(app.quit, "the second ^Q did not quit");
        }

        #[test]
        fn transient_errors_expire_even_when_hidden_and_new_errors_get_five_seconds() {
            let now = Instant::now();
            let mut errors = AppErrors::default();
            errors.set_at(ErrorOwner::Editor, "clipboard failed".into(), now);
            errors.set_at(ErrorOwner::Interface, "last scene".into(), now);
            assert_eq!(errors.expire(now + Duration::from_secs(4)).count(), 0);
            errors.set_at(
                ErrorOwner::Interface,
                "last scene again".into(),
                now + Duration::from_secs(4),
            );
            assert_eq!(
                errors
                    .expire(now + Duration::from_secs(5))
                    .collect::<Vec<_>>(),
                [ErrorOwner::Editor]
            );
            assert!(errors.get(ErrorOwner::Editor).is_none());
            assert_eq!(errors.visible(), Some("last scene again"));
            assert_eq!(errors.expire(now + Duration::from_secs(8)).count(), 0);
            assert_eq!(
                errors
                    .expire(now + Duration::from_secs(9))
                    .collect::<Vec<_>>(),
                [ErrorOwner::Interface]
            );
            assert!(errors.visible().is_none());
        }

        #[test]
        fn theme_notices_expire_without_clearing_prompts_or_errors() {
            let directory = tempfile::tempdir().unwrap();
            let mut app = app_over(directory.path());
            app.keep_theme();
            assert!(app.status.contains("remembered in"));
            let old_deadline = Instant::now();
            app.status_notice.as_mut().unwrap().1 = old_deadline;
            app.keep_theme();
            app.expire_notice(old_deadline);
            assert!(
                !app.status.is_empty(),
                "repeating a notice renews its lifetime"
            );

            let deadline = app.status_notice.as_ref().unwrap().1;
            app.request_quit();
            let prompt = app.status.clone();
            app.expire_notice(deadline);
            assert_eq!(app.status, prompt, "the quit prompt still needs an answer");
            assert!(app.status_notice.is_none());

            app.keep_theme();
            app.set_error(ErrorOwner::Save, "save failed".into());
            let deadline = app.status_notice.as_ref().unwrap().1;
            app.expire_notice(deadline);
            assert!(app.status.is_empty(), "a hidden notice expires too");
            assert_eq!(app.errors.visible(), Some("save failed"));
        }

        #[test]
        fn transient_errors_do_not_dismiss_unresolved_score_save_or_engine_errors() {
            for owner in [
                ErrorOwner::Setup,
                ErrorOwner::Evaluation,
                ErrorOwner::Save,
                ErrorOwner::Engine,
            ] {
                let now = Instant::now();
                let mut errors = AppErrors::default();
                errors.set_at(owner, "needs attention".into(), now);
                errors.set_at(ErrorOwner::Interface, "last scene".into(), now);
                assert_eq!(errors.visible(), Some("last scene"));
                assert_eq!(errors.expire(now + Duration::from_secs(5)).count(), 1);
                assert_eq!(errors.visible(), Some("needs attention"));
                assert_eq!(errors.expire(now + Duration::from_secs(3600)).count(), 0);
            }
        }

        #[test]
        fn interface_error_clears_on_an_idle_turn_but_stays_in_the_log() {
            let directory = tempfile::tempdir().unwrap();
            let mut app = app_over(directory.path());
            assert_eq!(app.log.unseen(), 0);
            app.set_error(ErrorOwner::Interface, "could not write scene".into());
            assert_eq!(app.log.unseen(), 1);
            let error = app
                .errors
                .get(ErrorOwner::Interface)
                .expect("interface error")
                .to_owned();
            app.errors.entries[ErrorOwner::Interface.slot()]
                .as_mut()
                .unwrap()
                .expires_at = Some(Instant::now());
            app.dirty_frame = false;
            app.pump_turn();
            assert!(app.errors.get(ErrorOwner::Interface).is_none());
            assert_eq!(app.log.unseen(), 0, "the header alert expires too");
            assert!(
                app.dirty_frame,
                "expiry redraws the footer even without a keypress"
            );
            assert!(app.log.lines().iter().any(|line| line.text == error));
        }

        #[test]
        fn transient_alerts_clear_only_their_owner_and_can_be_raised_again() {
            let directory = tempfile::tempdir().unwrap();
            let mut app = app_over(directory.path());
            app.set_error(ErrorOwner::Save, "save failed".into());
            app.log.push(LogLevel::Warn, "device", "device warning");
            app.set_error(ErrorOwner::Editor, "clipboard failed".into());
            app.set_error(ErrorOwner::Interface, "last scene".into());
            app.set_error(ErrorOwner::Interface, "last scene again".into());
            assert_eq!(app.log.unseen(), 5);

            app.errors.entries[ErrorOwner::Interface.slot()]
                .as_mut()
                .unwrap()
                .expires_at = Some(Instant::now());
            app.pump_turn();
            assert_eq!(app.log.unseen(), 3, "both expired interface alerts retire");
            assert_eq!(app.errors.visible(), Some("clipboard failed"));

            app.clear_error(ErrorOwner::Editor);
            assert_eq!(app.log.unseen(), 2, "unrelated warnings stay visible");
            assert_eq!(app.errors.visible(), Some("save failed"));
            app.set_error(ErrorOwner::Interface, "last scene again".into());
            assert_eq!(app.log.unseen(), 3, "a repeated error alerts again");
            app.clear_error(ErrorOwner::Interface);
            assert_eq!(app.log.unseen(), 2);
            assert!(app.log.lines().iter().any(|line| line.text == "last scene"));
            assert!(
                app.log.lines().iter().all(|line| !line.resolved),
                "a passing message that timed out or gave way is not resolved"
            );
        }

        #[test]
        fn stopping_hides_score_marks_before_the_snapshot_catches_up() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(crate::engine::StudioSnapshot {
                playing: true,
                stopping: false,
                ..Default::default()
            });
            assert!(app.sounding_marks_visible(), "playing events are marked");

            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            assert!(
                app.snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.playing && !snapshot.stopping),
                "the deliberately stale snapshot still says playing"
            );
            assert!(
                !app.sounding_marks_visible(),
                "the local stop request hides marks while tails ring"
            );
            assert!(
                !app.visual.running(),
                "the visual canvas freezes while tails ring"
            );

            app.stop_requested = false;
            app.snapshot = Some(crate::engine::StudioSnapshot {
                playing: true,
                stopping: true,
                ..Default::default()
            });
            assert!(
                !app.sounding_marks_visible(),
                "the acknowledged draining state also hides marks"
            );
            app.snapshot = Some(crate::engine::StudioSnapshot::default());
            assert!(
                !app.sounding_marks_visible(),
                "a fully stopped score has no marks"
            );
        }

        /// Every owner has a slot. The footer keeps one message per owner in a
        /// fixed array, so an owner whose index falls outside it takes the whole
        /// studio down the first time anything reports through it. A failed
        /// widget install uses this path during every evaluation that moves an
        /// inline visual.
        #[test]
        fn every_error_owner_can_be_set_read_and_cleared() {
            let mut errors = AppErrors::default();
            for owner in ErrorOwner::ALL {
                errors.set(owner, format!("{owner:?} spoke"));
                assert_eq!(
                    errors.get(owner).unwrap_or_default(),
                    format!("{owner:?} spoke"),
                    "{owner:?} has no slot of its own"
                );
                assert!(errors.clear(owner), "{owner:?} did not clear");
                assert!(errors.get(owner).is_none());
            }
            assert_eq!(
                ErrorOwner::ALL.len(),
                ERROR_OWNER_COUNT,
                "the slots and the owners disagree"
            );
            for (index, owner) in ErrorOwner::ALL.into_iter().enumerate() {
                assert_eq!(owner.slot(), index, "{owner:?} is not at its own index");
            }
        }

        /// A duplicate is another scene with the same text: launching it is a
        /// launch, not a repeat press, and the playing mark moves over to it.
        #[test]
        fn launching_a_duplicate_of_the_sounding_scene_installs_it() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let source = "$: s(\"sine*4\")";
            let first = app.scenes.current().id;
            app.scenes.current_mut().editor = Editor::new(source).expect("editor");
            app.installed_revision = Some(source_revision(source));
            app.audible_scene = Some(first);
            app.snapshot = Some(sounding(true, false));
            assert!(app.install_would_be_redundant(first, source));

            app.new_scene(true);
            let copy = app.scenes.current().id;
            assert_ne!(copy, first);
            assert_eq!(app.scenes.current().editor.source(), source, "a copy");
            assert!(
                !app.install_would_be_redundant(copy, source),
                "the same text from another scene is a launch"
            );
            // Sent, the copy is the one the engine will answer for.
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(
                app.pending_evaluation.is_some() || !app.inflight.is_empty(),
                "the copy was evaluated rather than refused as unchanged"
            );
            assert!(!app.status.starts_with("unchanged"), "{}", app.status);
        }

        /// ^⇧S rewinds once; the scene's own ⟲ rewinds every time.
        ///
        /// The flag is the scene's rather than the gesture's, so a scene
        /// without one is an ordinary update however it is played, and a
        /// scene with one rewinds however it is played. A live edit that
        /// jumped back to the downbeat on every save would be unusable, which
        /// is why the ordinary kind is the default and stays it.
        #[test]
        fn a_rewinding_launch_starts_the_score_from_its_own_beginning() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let playing = app.scenes.current().id;
            app.scenes.current_mut().editor = Editor::new("$: s(\"sine*4\")").expect("editor");
            app.audible_scene = Some(playing);
            app.snapshot = Some(sounding(true, false));

            // The queue is two-deep and the engine may already have taken it,
            // so the newest request is looked for in both places.
            let queued = |app: &mut App| {
                let newest = app
                    .inflight
                    .keys()
                    .copied()
                    .max()
                    .and_then(|id| app.inflight.remove(&id));
                match (app.pending_evaluation.take(), newest) {
                    (Some(pending), _) => pending.rewind,
                    (None, Some(sent)) => sent.rewind,
                    (None, None) => panic!("an evaluation was queued"),
                }
            };

            // An ordinary update of the score already sounding joins the cycle
            // it is already in.
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(!queued(&mut app), "an edit stays in time");

            // ^⇧S is that update with a rewind, whatever the setting says.
            press(
                &mut app,
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            );
            assert!(queued(&mut app), "^⇧S plays from the top");
            assert!(
                !app.next_evaluation.rewind,
                "and is spent on the score it was asked for"
            );

            // The menu row is the same gesture.
            app.dispatch_menu_action(crate::menu::MenuAction::RewindUpdate)
                .expect("update from the top");
            assert!(queued(&mut app), "Transport ▸ Update from the top");

            // A scene flagged to rewind does it on every ordinary update,
            // with no second key and no setting: the flag is the scene's.
            app.new_scene(false);
            let moved_to = app.scenes.current().id;
            assert_ne!(moved_to, playing);
            app.scenes.current_mut().editor = Editor::new("$: s(\"sawtooth*8\")").expect("editor");
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(
                !queued(&mut app),
                "an unflagged scene joins the cycle already running"
            );
            press(
                &mut app,
                KeyCode::Char('u'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            );
            assert!(app.scenes.current_rewinds(), "^⇧U flags the scene");
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(queued(&mut app), "and now ^S alone rewinds it");
            // It is the scene's and not the studio's: the one that was
            // playing before still joins the running cycle.
            let back = app
                .scenes
                .scenes()
                .iter()
                .position(|scene| scene.id == playing)
                .expect("the scene that was playing");
            app.scenes.select(back);
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(!queued(&mut app), "the other scene is unchanged");
        }

        /// A pad launching a flagged scene rewinds it.
        ///
        /// This is the whole reason the flag lives on the scene: a performer
        /// has one pad per scene, and mapping a second pad to "the rewinding
        /// kind of play" would double the mapping for every scene that wants
        /// it. The pad path selects the scene and evaluates, the same as ^S,
        /// and reads the same flag.
        #[test]
        fn a_pad_launching_a_flagged_scene_rewinds_it() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let playing = app.scenes.current().id;
            app.scenes.current_mut().editor = Editor::new("$: s(\"sine*4\")").expect("editor");
            app.audible_scene = Some(playing);
            app.snapshot = Some(sounding(true, false));

            // A second scene, with a pad on it.
            app.new_scene(false);
            app.scenes.current_mut().editor = Editor::new("$: s(\"sawtooth*8\")").expect("editor");
            let pad = crate::pads::Pad {
                note: 36,
                channel: 10,
            };
            assert!(app.scenes.learn_pad(pad));
            let flagged = app.scenes.current_index();

            let rewound = |app: &mut App| {
                let newest = app
                    .inflight
                    .keys()
                    .copied()
                    .max()
                    .and_then(|id| app.inflight.remove(&id));
                match (app.pending_evaluation.take(), newest) {
                    (Some(pending), _) => pending.rewind,
                    (None, Some(sent)) => sent.rewind,
                    (None, None) => panic!("an evaluation was queued"),
                }
            };

            // Unflagged, the pad plays it into the cycle already running.
            app.launch_scene(flagged).expect("the pad launches it");
            assert!(!rewound(&mut app), "an unflagged scene joins the cycle");

            // Flagged, the same pad plays it from its own beginning - with no
            // second mapping and nothing else pressed.
            assert_eq!(app.scenes.toggle_rewind(), Some(true));
            app.launch_scene(flagged)
                .expect("the pad launches it again");
            assert!(rewound(&mut app), "the scene's ⟲ is read by the pad path");
        }

        /// A rewind plays the same text again rather than refusing it.
        ///
        /// An ordinary update of the sounding score is refused as unchanged. A
        /// rewind is that restart, so unchanged text is not a reason to drop
        /// it.
        #[test]
        fn a_rewind_replays_text_an_ordinary_update_would_refuse() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let source = "$: s(\"sine*4\")";
            let playing = app.scenes.current().id;
            app.scenes.current_mut().editor = Editor::new(source).expect("editor");
            app.installed_revision = Some(source_revision(source));
            app.audible_scene = Some(playing);
            app.snapshot = Some(sounding(true, false));
            assert!(app.install_would_be_redundant(playing, source));

            // Unchanged text, ordinary update: refused, and nothing queued.
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(app.status.starts_with("unchanged"), "{}", app.status);
            assert!(app.pending_evaluation.is_none() && app.inflight.is_empty());

            let rewound = |app: &mut App| {
                let newest = app
                    .inflight
                    .keys()
                    .copied()
                    .max()
                    .and_then(|id| app.inflight.remove(&id));
                match (app.pending_evaluation.take(), newest) {
                    (Some(pending), _) => Some(pending.rewind),
                    (None, Some(sent)) => Some(sent.rewind),
                    (None, None) => None,
                }
            };

            // ^⇧S on the same text plays it again, from the top.
            press(
                &mut app,
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            );
            assert_eq!(
                rewound(&mut app),
                Some(true),
                "a rewind update was refused as unchanged: {}",
                app.status
            );

            // And so does a scene that wears ⟲, on an ordinary ^S.
            assert_eq!(app.scenes.toggle_rewind(), Some(true));
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert_eq!(
                rewound(&mut app),
                Some(true),
                "a flagged scene was refused as unchanged: {}",
                app.status
            );
        }

        #[test]
        fn update_still_starts_a_stopped_studio_on_unchanged_text() {
            // Stopped, update is how you start; the text being unchanged is
            // beside the point. Mid-stop, the next update is how you cut the
            // tail short - neither may be swallowed.
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let source = "$: s(\"bd*4\")";
            let current = app.scenes.current().id;
            app.installed_revision = Some(source_revision(source));
            app.audible_scene = Some(current);

            app.snapshot = None;
            assert!(!app.install_would_be_redundant(current, source), "stopped");

            app.snapshot = Some(sounding(false, false));
            assert!(
                !app.install_would_be_redundant(current, source),
                "not playing"
            );

            app.snapshot = Some(sounding(true, true));
            assert!(!app.install_would_be_redundant(current, source), "stopping");
        }

        #[test]
        fn an_armed_launch_is_never_redundant() {
            // A launch on a cycle line is a press of its own, not a repeat
            // of the last update, so it is never answered as unchanged.
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let source = "$: s(\"bd*4\")";
            let current = app.scenes.current().id;
            app.installed_revision = Some(source_revision(source));
            app.audible_scene = Some(current);
            app.snapshot = Some(sounding(true, false));
            assert!(
                app.install_would_be_redundant(current, source),
                "the baseline is redundant"
            );

            app.next_evaluation.launch = Launch::Quantised { unit_cycles: 4.0 };
            assert!(
                !app.install_would_be_redundant(current, source),
                "a pending launch"
            );

            // Another text armed for this scene is on its way: the sounding
            // text must replace it, or the armed edit lands.
            app.next_evaluation.launch = Launch::Now;
            app.launch_arming.arm(current, 1, "armed".into(), None);
            assert!(
                !app.install_would_be_redundant(current, source),
                "the sounding text replaces the armed edit"
            );

            // Another scene's armed launch stays armed when refreshing the
            // unchanged sounding scene, while a deferred update for the
            // sounding scene itself is not redundant.
            app.launch_arming.cancel();
            app.new_scene(false);
            let other = app.scenes.current().id;
            app.launch_arming.arm(other, 2, "other".into(), None);
            assert!(
                app.install_would_be_redundant(current, source),
                "another scene's armed launch leaves the sounding scene redundant"
            );
            app.launch_arming.cancel();
            app.deferred_score_update = Some(crate::app::DeferredScoreUpdate {
                scene: current,
                revision: app.editor().revision(),
                source: Arc::from("$: s(\"hh\")"),
                request: crate::app::LaunchRequest::default(),
                explicit: true,
                is_replay: false,
                write_scene: false,
                source_kind: "update",
            });
            assert!(
                !app.install_would_be_redundant(current, source),
                "a deferred score update for the same scene is not redundant"
            );
        }

        /// The worker answers a superseded launch with a cancel for the old
        /// request after the new one is armed; that answer must leave the new
        /// arming - and its countdown - alone. Only the armed request's own
        /// outcome ends it.
        #[test]
        fn a_superseded_outcome_leaves_the_new_arming_alone() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            app.snapshot = Some(sounding(true, false));
            app.launch_arming
                .arm(scene, 2, "armed".into(), Some("intro".into()));
            let cancelled = |request_id| EvaluationOutcome {
                request_id,
                editor_revision: 0,
                result: Err(crate::EngineFailure {
                    kind: "cancelled".into(),
                    message: "launch was superseded".into(),
                    recoverable: true,
                    playback_stopped: false,
                }),
            };
            app.handle_evaluation(cancelled(1));
            assert_eq!(
                app.launch_arming.armed_scene(),
                Some(scene),
                "the old request's answer"
            );
            assert!(matches!(
                app.launch_arming,
                LaunchArming::Armed { request: 2, .. }
            ));
            app.handle_evaluation(cancelled(2));
            assert_eq!(
                app.launch_arming.armed_scene(),
                None,
                "its own answer ends it"
            );
            assert!(!app.launch_arming.armed_with(scene, "armed"));
        }

        /// Stop forgets the arming, drops the request that carried it, and
        /// does not leak a refused or stopped launch into the next update.
        #[test]
        fn stop_forgets_the_arming_and_the_launch_it_carried() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            app.snapshot = Some(sounding(true, false));
            app.launch_arming.arm(scene, 7, "armed".into(), None);
            app.next_evaluation.launch = Launch::Quantised { unit_cycles: 1.0 };
            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            assert_eq!(app.launch_arming, LaunchArming::Idle);
            assert!(
                matches!(app.next_evaluation.launch, Launch::Now),
                "no launch leaks"
            );

            app.launch_arming.arm(scene, 8, "armed".into(), None);
            app.inflight.insert(
                8,
                PendingEvaluation {
                    record: true,
                    request_id: 8,
                    scene,
                    editor_revision: Revision(0),
                    editor_attached: true,
                    source: Arc::from("$: s(\"bd\")"),
                    launch: Launch::Quantised { unit_cycles: 1.0 },
                    rewind: false,
                    live_reinstall: false,
                    preview: false,
                    origin: rustel_runtime::ScoreOrigin::Own,
                    live_numbers: None,
                },
            );
            app.inflight.insert(
                9,
                PendingEvaluation {
                    record: true,
                    request_id: 9,
                    scene,
                    editor_revision: Revision(0),
                    editor_attached: true,
                    source: Arc::from("$: s(\"hh\")"),
                    launch: Launch::Now,
                    rewind: false,
                    live_reinstall: false,
                    preview: false,
                    origin: rustel_runtime::ScoreOrigin::Own,
                    live_numbers: None,
                },
            );
            app.handle_control(StudioControlEvent::Stopped(Box::new(
                crate::engine::StudioStop::idle(),
            )));
            assert_eq!(app.launch_arming.armed_scene(), None);
            assert!(
                !app.inflight.contains_key(&8),
                "the quantised request is dropped"
            );
            assert!(
                app.inflight.contains_key(&9),
                "a plain update still wants its outcome"
            );
            assert!(app.is_evaluating(), "and is still being waited for");
            app.handle_evaluation(EvaluationOutcome {
                request_id: 9,
                editor_revision: 0,
                result: Err(crate::EngineFailure {
                    kind: "cancelled".into(),
                    message: "evaluation was superseded by Stop".into(),
                    recoverable: true,
                    playback_stopped: false,
                }),
            });
            assert!(!app.is_evaluating(), "nothing left to wait for");
        }

        /// A second rewind of text that is already waiting stays on that
        /// line. Re-arming inside the head-room lands a whole line later.
        #[test]
        fn a_second_rewind_of_armed_text_stays_on_its_line() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.ui_settings.quantise = crate::settings::Quantise::Cycle;
            app.snapshot = Some(sounding(true, false));
            assert_eq!(app.scenes.toggle_rewind(), Some(true));
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            let armed = app.launch_arming.clone();
            let request = app.next_request_id;
            assert!(
                app.launch_arming.starts_from_zero(),
                "the first rewind is waiting"
            );

            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert_eq!(
                app.next_request_id, request,
                "the second press queued nothing"
            );
            assert_eq!(app.launch_arming, armed);
            assert!(app.status.contains("already armed"), "{}", app.status);
        }

        /// A rewind replaces a join that is already waiting. The musician
        /// asked to start from the top, which the join would not do.
        #[test]
        fn a_rewind_replaces_an_armed_join() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.ui_settings.quantise = crate::settings::Quantise::Cycle;
            app.snapshot = Some(sounding(true, false));
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            let request = app.next_request_id;
            assert!(
                !app.launch_arming.starts_from_zero(),
                "the first press joins the cycle"
            );

            press(
                &mut app,
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            );
            assert!(
                app.next_request_id > request,
                "the rewind replaced the join"
            );
            assert!(app.launch_arming.starts_from_zero());
            let LaunchArming::Armed { request: armed, .. } = app.launch_arming else {
                panic!("the rewind is armed");
            };
            let sent = app
                .pending_evaluation
                .as_ref()
                .filter(|pending| pending.request_id == armed)
                .or_else(|| app.inflight.get(&armed))
                .expect("the rewind was queued");
            assert!(sent.rewind);
        }

        /// A duplicate of the armed scene is another scene with the same
        /// text. A press on it launches the duplicate. It is not answered
        /// as the launch that already waits.
        #[test]
        fn a_press_on_a_duplicate_of_the_armed_scene_launches_the_duplicate() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.ui_settings.quantise = crate::settings::Quantise::Cycle;
            app.snapshot = Some(sounding(true, false));
            app.scenes.current_mut().editor = Editor::new("$: s(\"sine*4\")").expect("editor");
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(
                app.pending_evaluation.is_some() || !app.inflight.is_empty(),
                "the first press went out"
            );

            app.new_scene(true);
            let copy = app.scenes.current().id;
            let before = app.next_request_id;
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(!app.status.starts_with("already armed"), "{}", app.status);
            assert_eq!(
                app.next_request_id,
                before + 1,
                "the duplicate's press went out"
            );
            let newest = app
                .pending_evaluation
                .as_ref()
                .or_else(|| app.inflight.values().max_by_key(|sent| sent.request_id))
                .expect("a queued launch");
            assert_eq!(newest.scene, copy, "the launch is the duplicate's");
        }

        /// A launch replaced before it was sent leaves nothing armed. No
        /// outcome comes for it, so a setup applied after it still installs
        /// the sounding score again.
        #[test]
        fn a_launch_replaced_before_it_was_sent_leaves_nothing_armed() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let scene = app.scenes.current().id;
            let score: Arc<str> = Arc::from("$: s(\"bd\")\n");
            app.snapshot = Some(sounding(true, false));
            app.audible_scene = Some(scene);
            app.visual_revision = Some(app.editor().revision());
            app.evaluated_source = Some(Arc::clone(&score));
            // A setup waits in the queue, and the updates wait behind it.
            let setup = app.next_request_id;
            app.next_request_id += 1;
            app.prebake_queue.push_back(PrebakeRequest {
                request_id: setup,
                scope: PrebakeScope::Local,
                source: Arc::from("globalThis.riff = 1"),
                reinstall_after: true,
            });
            app.next_evaluation.launch = Launch::Quantised { unit_cycles: 1.0 };
            app.queue_evaluation(app.editor().revision(), Arc::from("$: s(\"hh\")\n"));
            // An update that plays now takes its place before it is sent.
            app.queue_evaluation(app.editor().revision(), Arc::from("$: s(\"cp\")\n"));

            // The setup goes out and applies, and the update follows it.
            app.prebake_inflight = app.prebake_queue.pop_front();
            app.flush_pending_evaluation();
            app.handle_prebake(PrebakeOutcome {
                request_id: setup,
                scope: PrebakeScope::Local,
                result: Ok(()),
                defined_names: None,
            });
            assert!(!app.status.contains("armed launch"), "{}", app.status);
            let newest = app
                .pending_evaluation
                .as_ref()
                .or_else(|| app.inflight.values().max_by_key(|sent| sent.request_id))
                .expect("a queued install");
            assert_eq!(
                newest.source, score,
                "the sounding score takes the new setup"
            );
        }

        #[test]
        fn stopping_forgets_what_was_sounding_before_the_snapshot_catches_up() {
            // The worker stops on an atomic immediately; the snapshot saying so
            // arrives up to 100ms later. Until then the predicate would still see
            // playing=true, and a Stop followed at once by Update would be read as
            // redundant instead of restarting.
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            let source = "$: s(\"bd*4\")";
            let current = app.scenes.current().id;
            app.installed_revision = Some(source_revision(source));
            app.audible_scene = Some(current);
            app.snapshot = Some(sounding(true, false));

            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            assert!(
                app.installed_revision.is_none(),
                "a stop must forget what was sounding at once"
            );
            // The snapshot still lags, and the update is no longer redundant.
            assert!(!app.install_would_be_redundant(current, source));
        }

        /// A stop pressed before the first snapshot of a play still stops
        /// it: the update is on its way, and the engine must cancel it.
        #[test]
        fn a_stop_while_a_play_is_on_its_way_asks_the_engine() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(sounding(false, false));
            app.handle_editor_effect(EditorEffect::Evaluate {
                revision: app.editor().revision(),
                source: "$: note(60).s(\"sine\")".into(),
            })
            .expect("evaluate");
            assert!(!app.inflight.is_empty(), "the play went out");

            app.handle_editor_effect(EditorEffect::Stop).expect("stop");

            assert!(app.stop_requested, "the stop was asked of the engine");
        }

        /// The second stop word of the engine - a stray Stopped, or the
        /// snapshot after a settle - settles nothing: the advisories stay,
        /// the visual update the held frame is showing is not discarded,
        /// and no frame is redrawn for it.
        #[test]
        fn a_second_settle_for_a_settled_transport_redraws_no_frame() {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = app_over(directory.path());
            app.snapshot = Some(sounding(true, false));
            app.handle_editor_effect(EditorEffect::Stop).expect("stop");
            app.handle_control(StudioControlEvent::Stopped(Box::new(
                crate::engine::StudioStop::idle(),
            )));

            assert!(!app.stop_requested, "the settle cleared the request");
            assert!(!app.is_playing(), "the settle ended the playback");
            assert!(!app.is_stopping(), "the settle ended the stopping");

            app.dirty_frame = false;
            app.settle_stopped_transport();

            assert!(
                !app.dirty_frame,
                "the second settle redrew a picture at rest"
            );
        }
    }
}
