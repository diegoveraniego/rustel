use super::*;

impl Session {
    /// Start the manifest-verified default sample library.
    ///
    /// Construction does no network I/O. Pinned manifests are queued on the
    /// library's bounded loader and failures surface through the normal
    /// loud-once sample failure channel; this only returns an error when the
    /// compiled manifest metadata or loader construction itself is invalid.
    pub fn enable_default_samples(&mut self) -> Result<(), RuntimeError> {
        self.default_samples_on_demand = DefaultSamplesOnDemand::Off;
        if self.samples.is_none() {
            let library = crate::samples::SampleLibrary::load_default_async_for_session()
                .map_err(RuntimeError::Message)?;
            library.set_direct_diagnostic_logging(self.direct_diagnostic_logging);
            library.set_render_rate(self.config.sample_rate);
            let set_read = self
                .config
                .set_folder
                .as_deref()
                .map(|folder| library.adopt_set_folder(folder));
            self.samples = Some(std::sync::Arc::new(library));
            if let Some(Err(error)) = set_read {
                let message = format!("this set's folder was not read for samples: {error}");
                self.report_diagnostic(
                    "set-samples",
                    message.clone(),
                    serde_json::json!({ "set_samples": { "status": "unread", "message": message } }),
                );
            }
            self.sync_sample_duration_lookup();
            self.sync_soundfont_loader();
        }
        Ok(())
    }

    /// Arm the default sample library for offline renders without starting its
    /// manifest loader unless the rendered onsets actually request a sample.
    pub fn enable_default_samples_on_demand(&mut self) {
        if self.samples.is_none() {
            self.default_samples_on_demand = DefaultSamplesOnDemand::Sounds;
        }
    }

    /// Arm the default sample library for a command that plays no sample:
    /// it starts only for a score that asks a sample's duration.
    pub fn enable_default_samples_for_durations(&mut self) {
        if self.samples.is_none() {
            self.default_samples_on_demand = DefaultSamplesOnDemand::Durations;
        }
    }

    pub fn sample_library(&self) -> Option<&std::sync::Arc<crate::samples::SampleLibrary>> {
        self.samples.as_ref()
    }

    /// The sample library's settled epoch ([`crate::samples::SampleLibrary::settled_epoch`]):
    /// unchanged since a window was refused as still loading means that
    /// window would be refused again. Zero without a library, where nothing
    /// loads.
    #[cfg(feature = "device-audio")]
    pub(crate) fn sample_settled_epoch(&self) -> u64 {
        self.samples
            .as_ref()
            .map_or(0, |library| library.settled_epoch())
    }

    /// Tell live conversion which channels an open input can provide. Without
    /// an open input, `in` remains a silent source; the native channel ceiling
    /// is still enforced by voice conversion regardless of this observation.
    pub fn set_audio_input_channels(&mut self, channels: Option<usize>) {
        let channels = channels
            .filter(|channels| *channels > 0)
            .map(|channels| channels.min(rustel_audio::input::MAX_INPUT_CHANNELS));
        if channels != self.audio_input_channels {
            // Another input: what it lacks is news again.
            self.input_warnings_reported.clear();
        }
        self.audio_input_channels = channels;
    }

    /// A voice on an input channel the open input does not have plays
    /// silence, because the ring reads nothing past its channels, as
    /// `s("in")` does with no input open. The warning is reported once. It
    /// is not a refusal: a refusal would reject the whole replacement, and
    /// the rollback would fail too when the last audible score reads the
    /// same channel, for example after a microphone is swapped for a mono
    /// one under a running score.
    pub(super) fn input_channel_warning(&self, event: &rustel_audio::AudioEvent) -> Option<String> {
        let channels = self.audio_input_channels?;
        let Some(rustel_audio::SynthSource::Input { channel }) = event.synth else {
            return None;
        };
        (usize::from(channel) >= channels).then(|| {
            format!(
                "in:{channel} is unavailable: the open input provides channels 0..{} - it plays silence",
                channels - 1
            )
        })
    }

    #[cfg(all(any(test, feature = "test-support"), feature = "device-audio"))]
    #[doc(hidden)]
    pub fn set_sample_library_for_test(&mut self, library: Arc<crate::samples::SampleLibrary>) {
        self.samples = Some(library);
    }

    /// Fetch the map of a `samples("…")` a score names, ahead of the score
    /// being evaluated, under the same grant an evaluation would use. See
    /// [`crate::samples::SampleLibrary::look_up_samples_source`].
    pub fn look_up_samples_source(&mut self, spec: &str) -> Result<(), RuntimeError> {
        self.look_up_samples_source_for(spec, self.next_origin)
    }

    /// Fetch the map of a `samples("…")` a score names under the policy of `origin`.
    pub fn look_up_samples_source_for(
        &mut self,
        spec: &str,
        origin: ScoreOrigin,
    ) -> Result<(), RuntimeError> {
        if self.samples.is_none() {
            self.enable_default_samples()?;
        }
        let access = self.score_sample_access_for(origin);
        let Some(library) = self.samples.clone() else {
            return Ok(());
        };
        library
            .look_up_samples_source(spec, &access)
            .map_err(RuntimeError::Message)
    }

    /// Start loading every sound that a saved score's text names, without
    /// waiting.
    ///
    /// A watch-save is on disk one debounce before it installs. Until then
    /// the pattern in the Session is the outgoing one, so a query would warm
    /// the score being replaced. Reading the saved text starts the decode
    /// early. Otherwise a sound that the save introduces (`hh:0`) begins
    /// decoding at the first onset that asks for it, and that onset is
    /// skipped as "still loading".
    ///
    /// The call is asynchronous and runs no query, so it does not spend the
    /// producer's turn. A miss is not an error: the first hits are skipped
    /// and the sound enters later.
    pub fn warm_sounds_in_source(&mut self, source: &str) -> usize {
        let names = crate::sounds::to_warm(source, self.prebake_selects_variants);
        if names.is_empty() {
            return 0;
        }
        // Whatever the library already is: enabling one here would put a
        // default manifest fetch on the producer's thread, and a session
        // with no library has nothing to warm anyway.
        let Some(library) = self.samples.clone() else {
            return 0;
        };
        let access = self.score_sample_access_for(self.next_origin);
        let files = match library.warm_score_sounds_async(&names, &access) {
            Ok(crate::samples::PrefetchStatus::Requested(files)) => files,
            Ok(crate::samples::PrefetchStatus::Deferred)
            | Ok(crate::samples::PrefetchStatus::Unknown) => 0,
            // A save that names something unfetchable is not worth a word:
            // the install behind it reports whatever is actually wrong, and
            // this ran before anyone asked for a sound.
            Err(_) => 0,
        };
        self.preload_requested = self.preload_requested.saturating_add(files);
        files
    }

    /// Start loading these sound names, whatever the score is doing with them.
    ///
    /// Returns how many files could be requested immediately. If a pending
    /// manifest may redefine a name, its request is queued behind that
    /// manifest and is not included in the immediate count.
    pub fn prefetch_sounds(&mut self, names: &[String]) -> usize {
        match self.prefetch_sounds_checked(names) {
            Ok(files) => files,
            Err(error) => {
                self.report_diagnostic(
                    "samples-failed",
                    error.to_string(),
                    serde_json::json!({ "samples_failed": { "message": error.to_string() } }),
                );
                0
            }
        }
    }

    /// Checked form of [`Self::prefetch_sounds`] for clients that own their
    /// diagnostic surface and must not write behind a full-screen UI.
    pub fn prefetch_sounds_checked(&mut self, names: &[String]) -> Result<usize, RuntimeError> {
        if names.is_empty() {
            return Ok(0);
        }
        if self.samples.is_none() {
            self.enable_default_samples()?;
        }
        let Some(library) = self.samples.clone() else {
            return Ok(0);
        };
        let files = match library.register_score_batch_async_for_session(
            Vec::new(),
            names,
            &self.config.score_sample_access,
        ) {
            Ok(crate::samples::PrefetchStatus::Requested(files)) => files,
            Ok(crate::samples::PrefetchStatus::Deferred)
            | Ok(crate::samples::PrefetchStatus::Unknown) => 0,
            Err(error) => return Err(RuntimeError::Message(error)),
        };
        self.preload_requested = self.preload_requested.saturating_add(files);
        Ok(files)
    }

    /// Prepare a live score without downloading unused GM variants.
    /// Actual queried events go first; source-only guesses stay behind them
    /// and behind any manifest that may redefine their sound names.
    ///
    /// Answers the sounds the queried window resolved, as
    /// [`Self::kick_sample_loads_within`] does, and the warm's refusal, if
    /// any, beside them.
    pub fn warm_live_samples_checked(
        &mut self,
        names: &[String],
        from_cycle: f64,
        query_budget: Duration,
    ) -> (
        Vec<(String, crate::sounds::Variants)>,
        Result<(), RuntimeError>,
    ) {
        if let Err(error) = self.enable_default_samples() {
            return (Vec::new(), Err(error));
        }
        let window = self.kick_sample_loads_within(from_cycle, 4.0, query_budget);
        let library = self.samples.as_ref().expect("enabled sample library");
        let files = match library.warm_score_sounds_async(names, &self.config.score_sample_access) {
            Ok(crate::samples::PrefetchStatus::Requested(files)) => files,
            Ok(crate::samples::PrefetchStatus::Deferred)
            | Ok(crate::samples::PrefetchStatus::Unknown) => 0,
            Err(error) => return (window, Err(RuntimeError::Message(error))),
        };
        self.preload_requested = self.preload_requested.saturating_add(files);
        (window, Ok(()))
    }

    /// Hold until the sounds this set is about to play have arrived.
    ///
    /// Startup only, and not conditional on `preload`: a score written for
    /// strudel.cc has no preload line and must play correctly without one.
    /// The caller warms what the opening cycles ask for, an explicit
    /// `preload` adds what the opening does not reveal, and this waits for
    /// both.
    ///
    /// During a live set the producer never blocks on a network. The
    /// studio's load mode decides what waits instead: in wait, a start holds
    /// its downbeat and an edit keeps the last score playing until their
    /// sounds have loaded; in async, both land at once and a late note is
    /// skipped.
    ///
    /// Returns (files an explicit `preload` asked for, whether the deadline
    /// passed). A deadline that passes is not an error: the set starts and
    /// the late hits play when their samples arrive.
    pub fn wait_for_sample_loads(&mut self, deadline: Duration) -> (usize, bool) {
        self.wait_for_sample_loads_until(deadline, || false)
    }

    /// [`Self::wait_for_sample_loads`] that also returns once `stop` gives
    /// true, as for an export that ends before its first frame.
    pub fn wait_for_sample_loads_until(
        &mut self,
        deadline: Duration,
        stop: impl Fn() -> bool,
    ) -> (usize, bool) {
        let requested = std::mem::take(&mut self.preload_requested);
        let Some(library) = self.samples.clone() else {
            return (requested, false);
        };
        let started = Instant::now();
        library.wait_until_idle_cancellable(deadline, stop);
        (requested, started.elapsed() >= deadline)
    }

    /// Apply one accepted evaluation's `samples(...)`, `aliasBank(...)`, and
    /// `preload(...)` requests as one ordered loader transaction.
    ///
    /// Registration failures are loud per-call logs, never evaluation
    /// errors - strudel.cc logs and plays on. A score that defines sounds
    /// creates the library even when the host had not enabled defaults yet.
    pub(super) fn apply_sample_effects(
        &mut self,
        mut effects: rustel_jsruntime::SamplesEffects,
        bank_aliases: rustel_jsruntime::BankAliasEffects,
        names: Vec<String>,
        origin: ScoreOrigin,
    ) {
        if effects.is_empty() && bank_aliases.is_empty() && names.is_empty() {
            return;
        }
        let access = self.score_sample_access_for(origin);
        if !effects.is_empty() && access.is_denied() {
            let message =
                "setup/score samples() cannot access files or the network without a host grant";
            self.report_diagnostic(
                "samples-failed",
                message,
                serde_json::json!({
                    "samples_failed": {
                        "message": message
                    }
                }),
            );
            effects.clear();
            if bank_aliases.is_empty() && names.is_empty() {
                return;
            }
        }
        if self.samples.is_none()
            && let Err(error) = self.enable_default_samples()
        {
            self.report_diagnostic(
                "samples-failed",
                error.to_string(),
                serde_json::json!({ "samples_failed": { "message": error.to_string() } }),
            );
            return;
        }
        let Some(library) = self.samples.clone() else {
            return;
        };
        if !bank_aliases.is_empty()
            && let Err(error) = library.register_score_bank_aliases(&bank_aliases, &access)
        {
            self.report_diagnostic(
                "samples-failed",
                error.clone(),
                serde_json::json!({ "samples_failed": { "message": &error } }),
            );
        }
        if effects.is_empty() && names.is_empty() {
            return;
        }
        let requested =
            match library.register_score_batch_async_for_session(effects, &names, &access) {
                Ok(crate::samples::PrefetchStatus::Requested(files)) => files,
                Ok(crate::samples::PrefetchStatus::Deferred)
                | Ok(crate::samples::PrefetchStatus::Unknown) => 0,
                Err(error) => {
                    self.report_diagnostic(
                        "samples-failed",
                        error.clone(),
                        serde_json::json!({ "samples_failed": { "message": &error } }),
                    );
                    0
                }
            };
        self.preload_requested = self.preload_requested.saturating_add(requested);
    }

    /// Connect `JsRuntime`'s `getDuration(s, n?)` / `getDur(s, n?)` host lookup
    /// to this Session's sample library and score access policy.
    pub(super) fn sync_sample_duration_lookup(&self) {
        Self::install_sample_duration_lookup(
            self.own_js(),
            self.samples.clone(),
            self.config.score_sample_access.clone(),
        );
        if self.is_shared_js_active() {
            Self::install_sample_duration_lookup(
                &self.js,
                self.samples.clone(),
                self.config.score_sample_access.for_shared(),
            );
        }
    }

    pub(super) fn install_sample_duration_lookup(
        js: &JsRuntime,
        library: Option<std::sync::Arc<crate::samples::SampleLibrary>>,
        access: crate::ScoreSampleAccess,
    ) {
        js.set_sample_duration_lookup(Some(std::rc::Rc::new(
            move |sound, index, staged_samples, staged_aliases| {
                // Enforce host policy before touching any staged sources.
                if !staged_samples.is_empty() && access.is_denied() {
                    return Err(
                        "setup/score samples() cannot access files or the network without a host grant"
                            .to_owned(),
                    );
                }
                let deadline = std::time::Duration::from_secs(5);
                if let Some(lib) = library.as_ref() {
                    for (map_json, base) in staged_samples {
                        lib.register_score_custom(map_json, base.as_deref(), &access)?;
                    }
                    if !staged_aliases.is_empty() {
                        lib.register_score_bank_aliases(staged_aliases, &access)?;
                    }
                    return lib.sample_duration_blocking(sound, index, deadline);
                }
                // Even without a full SampleLibrary (e.g. offline default session),
                // bundled samples (`bd`, `sd`, `hh`, etc.) still resolve immediately.
                if let rustel_voice::SampleResolution::Found { duration_secs, .. } =
                    rustel_voice::SampleLookup::resolve(
                        &rustel_voice::BundledOnly,
                        sound,
                        index as f64,
                        36.0,
                    )
                {
                    return Ok(duration_secs);
                }
                // If staged samples exist on a Session whose library hasn't started
                // yet, spin up an isolated library respecting `access` so
                // `samples('local:'); await getDuration('clip')` works on first run.
                if !staged_samples.is_empty() || !staged_aliases.is_empty() {
                    let temp = crate::samples::SampleLibrary::load_default_sources_async(Some(&[]))?;
                    for (map_json, base) in staged_samples {
                        temp.register_score_custom(map_json, base.as_deref(), &access)?;
                    }
                    if !staged_aliases.is_empty() {
                        temp.register_score_bank_aliases(staged_aliases, &access)?;
                    }
                    return temp.sample_duration_blocking(sound, index, deadline);
                }
                Err(format!("getDuration(): unknown sample {sound:?}"))
            },
        )));
    }

    /// Connect `JsRuntime`'s `loadSoundfont(url)` host callback to this
    /// Session's sample library and `ScoreSampleAccess` policy.
    pub(super) fn sync_soundfont_loader(&self) {
        let library = self.samples.clone();
        let access = self.config.score_sample_access.clone();
        self.own_js()
            .set_soundfont_loader(Some(std::rc::Rc::new(move |url| {
                let Some(lib) = library.as_ref() else {
                    return Err(
                        "loadSoundfont() requires a sample library (enable samples first)"
                            .to_owned(),
                    );
                };
                lib.load_custom_soundfont(url, &access)
            })));
        if self.is_shared_js_active() {
            self.js.set_soundfont_loader(None);
        }
    }

    /// Start the default sample library that waits for its first use before
    /// a score that asks `getDuration` or `getDur` runs, as its first sound
    /// would after it, so each command reads the same durations. Without a
    /// library the lookup knows only the bundled `bd`.
    pub(super) fn ensure_sample_library_for_durations(&mut self, source: &str) {
        if self.default_samples_on_demand != DefaultSamplesOnDemand::Off
            && self.samples.is_none()
            && source.contains("getDur")
        {
            self.start_default_samples_on_demand();
        }
    }

    /// Lazily attach an empty sample library when a score calls
    /// `loadSoundfont(...)` on a session that has not enabled default samples.
    pub(super) fn ensure_sample_library_for_soundfont(&mut self) {
        if self.default_samples_on_demand == DefaultSamplesOnDemand::Sounds
            && self.samples.is_none()
        {
            self.start_default_samples_on_demand();
            return;
        }
        if self.samples.is_none()
            && let Ok(library) =
                crate::samples::SampleLibrary::load_default_sources_async(Some(&[]))
        {
            library.set_direct_diagnostic_logging(self.direct_diagnostic_logging);
            library.set_render_rate(self.config.sample_rate);
            self.samples = Some(std::sync::Arc::new(library));
            self.sync_sample_duration_lookup();
            self.sync_soundfont_loader();
        }
    }

    // Only the device-audio play path consults this today; keep it compiling
    // (not warning) in feature-less builds.
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(super) fn sample_lookup(&self) -> &dyn rustel_voice::SampleLookup {
        match &self.samples {
            Some(library) => library.as_ref(),
            None => &rustel_voice::BundledOnly,
        }
    }

    /// Kick loads for every sample the score references in its first
    /// `cycles`, then wait (bounded) for the library to settle. Called once
    /// before the live transport starts so the first bar is not missing its
    /// drums; NEVER called during a running set (loads stay async there).
    pub fn prefetch_samples(&mut self, cycles: f64, deadline: std::time::Duration) {
        let started = Instant::now();
        self.kick_sample_loads(cycles);
        if let Some(library) = self.samples.clone() {
            library.wait_until_idle(deadline);
            // The first query may have happened while the default/custom
            // manifest was still pending. Once the map exists, resolve the
            // opening window again so its PCM enters the ordinary loader,
            // without granting either phase a fresh deadline.
            if let Some(remaining) = deadline.checked_sub(started.elapsed()) {
                self.kick_sample_loads(cycles);
                library.wait_until_idle(remaining);
            }
        }
        self.log_sample_failures();
    }

    /// Start fetches for the current graph's samples without waiting. A
    /// watch-save that introduces `hh:4` must not wait until the first
    /// converted onset to begin decoding - that onset is skipped as
    /// "still loading". The live loop still delivers via `take_ready`.
    pub fn kick_sample_loads(&mut self, cycles: f64) {
        self.kick_sample_loads_from(0.0, cycles);
    }

    /// Warm the sounds a span of the score will ask for, starting at
    /// `from_cycle`.
    ///
    /// Pass the cycle where the music is, and enough cycles to reach every
    /// name in an alternation such as `<clap:1 clap:6>`, and the next section.
    /// A span fixed at cycle zero misses those sounds, and the artist hears
    /// the later download as a dropped beat.
    ///
    /// Bounded by a wall clock because this runs on the producer thread: a
    /// partial warm-up is fine (the next install warms the rest), a stalled
    /// producer is not.
    pub fn kick_sample_loads_from(&mut self, from_cycle: f64, cycles: f64) {
        self.kick_sample_loads_within(from_cycle, cycles, Duration::from_millis(15));
    }

    /// [`Self::kick_sample_loads_from`] with an explicit query ceiling.
    ///
    /// The 15 ms default exists because a mid-set warm-up runs on the producer
    /// thread, where a long query is a dropout. At STARTUP there is no music to
    /// protect and the opposite is true: a ceiling that refuses the query
    /// resolves no names at all, so nothing is warmed and the set opens on the
    /// downloads it was supposed to avoid. A dense score can then spend about
    /// 15 ms in the query while warming nothing.
    ///
    /// Answers each sound the window resolved, banked spelling included,
    /// with the variants its onsets pick there: what the score is about to
    /// play, names it builds in JavaScript among them. Empty when the query
    /// did not finish.
    pub fn kick_sample_loads_within(
        &mut self,
        from_cycle: f64,
        cycles: f64,
        ceiling: Duration,
    ) -> Vec<(String, crate::sounds::Variants)> {
        let Some(library) = self.samples.clone() else {
            return Vec::new();
        };
        let haps = self.window_haps(from_cycle, cycles, ceiling);
        let mut resolved: std::collections::BTreeMap<String, std::collections::BTreeSet<i64>> =
            std::collections::BTreeMap::new();
        // A dense window plays one sound at many onsets. A name that misses
        // its exact spelling scans every bank, and one scan per onset held
        // the engine past a live edit's takeover. Look each sound up once.
        let mut seen = std::collections::HashSet::new();
        for sound in Self::sounds_in(&haps) {
            if !seen.insert((
                sound.s.clone(),
                sound.banked.clone(),
                sound.n.to_bits(),
                sound.midi.to_bits(),
            )) {
                continue;
            }
            // `.bank("tr909")` makes the sound `tr909_bd`. Warming only `bd`
            // fetches a different bank's files, and the lane's first hit is
            // refused. Warm the banked spelling too, as the voice looks it up.
            let variant = crate::sounds::Variants::index(sound.n);
            for name in sound
                .banked
                .as_deref()
                .into_iter()
                .chain([sound.s.as_str()])
            {
                // A synth has no file to load or keep. `one` and `blue` play
                // a sample when a bank has one, so they are warmed.
                if rustel_voice::is_synth_only_sound(name) {
                    continue;
                }
                let _ = rustel_voice::SampleLookup::resolve(
                    library.as_ref(),
                    name,
                    sound.n,
                    sound.midi,
                );
                resolved.entry(name.to_owned()).or_default().insert(variant);
            }
        }
        resolved
            .into_iter()
            .map(|(name, variants)| (name, crate::sounds::Variants::Only(variants)))
            .collect()
    }

    /// The sound of every onset the active score has from `from_cycle` for
    /// `cycles`, with the `n` and note it plays; empty when the query does
    /// not finish within `ceiling`. Nothing is loaded.
    pub fn window_sounds(
        &self,
        from_cycle: f64,
        cycles: f64,
        ceiling: Duration,
    ) -> Vec<WindowSound> {
        Self::sounds_in(&self.window_haps(from_cycle, cycles, ceiling))
    }

    /// The plugin copies the notes of the score need from `from_cycle` for
    /// `cycles` that are not ready, at the rate of the output. A copy the
    /// output holds on its slot is ready. A start that waits for its sounds
    /// waits while the count is above 0, and the caller decides how long.
    /// The call makes the host build each copy it counts, and waits for
    /// nothing. The copies of the lanes that do not play load too, after
    /// the others, and do not count. A call less than [`PLUGIN_LOOK_EVERY`]
    /// after the look of the same score gives the count of that look. A
    /// session with no live output waits for no copy: the count is 0, with
    /// no call to the plugin host.
    ///
    /// The latency of the copies the call sees raises the lead of the
    /// plugin chains, so a start moves its cycle zero by that lead: see
    /// [`Self::plugin_lead`]. The copies of the lanes that do not play raise
    /// the lead the cover keeps room for. The call gives no copy a new try:
    /// see [`Self::plugins_pending_with_tries`].
    #[cfg(feature = "vst")]
    pub fn plugins_pending(&mut self, from_cycle: f64, cycles: f64, ceiling: Duration) -> usize {
        self.look_at_plugins(from_cycle, cycles, ceiling, false)
    }

    /// [`Self::plugins_pending`] for the first look of a start, which gives
    /// each copy of the window that did not start, or that faulted, one new
    /// try in the background, after the copies of the window and the loads:
    /// see [`crate::vst::Host::retry`]. The call never gives the count of the
    /// look before. A copy in its try gives no line, and the count has the
    /// new copy of a copy that faulted, so a start that waits holds for it.
    #[cfg(feature = "vst")]
    pub fn plugins_pending_with_tries(
        &mut self,
        from_cycle: f64,
        cycles: f64,
        ceiling: Duration,
    ) -> usize {
        self.look_at_plugins(from_cycle, cycles, ceiling, true)
    }

    /// The look of [`Self::plugins_pending`], with the tries of
    /// [`Self::plugins_pending_with_tries`] when `tries` is true.
    #[cfg(feature = "vst")]
    fn look_at_plugins(
        &mut self,
        from_cycle: f64,
        cycles: f64,
        ceiling: Duration,
        tries: bool,
    ) -> usize {
        // A shared session's score builds no plugin copy.
        if !self.plugins_live() || !self.score_in_play_reaches_host() {
            return 0;
        }
        let now = Instant::now();
        let generation = self.generation();
        if let Some((looked, of, pending)) = self.plugin_look
            && !tries
            && of == generation
            && now.duration_since(looked) < PLUGIN_LOOK_EVERY
        {
            return pending;
        }
        // The notes of a look do not play now, so their console lines go.
        // The lanes that do not play get the rest of the time.
        let haps = self
            .js
            .with_logs_dropped(|| self.window_haps(from_cycle, cycles, ceiling));
        let (begin, end) = Self::window(from_cycle, cycles);
        let shadow = self.shadow_haps(begin, end, now + ceiling);
        let shadow = shadow.unwrap_or_default();
        let wants = crate::vst::wants(self.chains(), &self.lanes, self.csound(), &haps, &shadow);
        let pending = if tries {
            let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
            let (mut pending, mut lines) = crate::vst::ensure(&wants, rate);
            self.load_ran_plugins();
            // The tries join the line of the plugin thread behind the copies
            // and the loads of the look.
            if crate::vst::retry_wants(&wants, rate) > 0 {
                (pending, lines) = crate::vst::ensure(&wants, rate);
            }
            self.report_plugin_lines(lines);
            pending.len()
        } else {
            self.ensure_wants(&wants).len()
        };
        let (lead, shadow_lead) = self.leads_of(&wants);
        self.raise_plugin_lead(lead);
        self.raise_cover_lead(shadow_lead);
        self.plugin_look = Some((now, generation, pending));
        pending
    }

    /// The plugin copies a close of the live output sent home that the
    /// chains of this session still want, at the rate of the output: see
    /// [`crate::vst::Host::returning`]. A caller that holds the first window
    /// of a new output, or a start, counts them. The call queries no score,
    /// and starts the retune of a copy that waits at another rate. Chains
    /// that want no copy ask the host nothing. A session with no live output
    /// waits for no copy: the count is 0, with no call to the plugin host.
    #[cfg(feature = "vst")]
    pub fn plugins_returning(&self) -> usize {
        if !self.plugins_live() {
            return 0;
        }
        let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
        crate::vst::returning(self.chains(), rate)
    }

    /// The leads of the plugin chains of `wants` at the rate of the output,
    /// in seconds: of the lanes that play, and of the lanes that do not play
    /// now. The wants of the lanes that play come first. See
    /// [`crate::vst::lead`].
    #[cfg(feature = "vst")]
    pub(super) fn leads_of(&self, wants: &[crate::vst::Want]) -> (f64, f64) {
        let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
        let playing = wants.iter().take_while(|want| want.sounds()).count();
        let (playing, shadow) = wants.split_at(playing);
        (
            crate::vst::lead(playing, rate),
            crate::vst::lead(shadow, rate),
        )
    }

    /// Makes the plugin host build each copy in `wants` that is not ready,
    /// at the rate of the output: see [`crate::vst::ensure`]. Each copy the
    /// host cannot make gives its reason as a plugin line, also for a lane
    /// that does not play. Then the plugins the last evaluation ran start
    /// their load, after these copies. Gives the copies of lanes that play
    /// and that are not ready.
    #[cfg(feature = "vst")]
    pub(super) fn ensure_wants<'a>(
        &mut self,
        wants: &'a [crate::vst::Want],
    ) -> Vec<&'a crate::vst::Want> {
        let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
        let (pending, lines) = crate::vst::ensure(wants, rate);
        self.report_plugin_lines(lines);
        self.load_ran_plugins();
        pending
    }

    /// The haps the active score has from `from_cycle` for `cycles`. Empty
    /// when the query does not finish within `ceiling`.
    fn window_haps(&self, from_cycle: f64, cycles: f64, ceiling: Duration) -> Vec<crate::HapJson> {
        let (begin, end) = Self::window(from_cycle, cycles);
        let ceiling = Instant::now() + ceiling;
        rustel_core::with_query_deadline(ceiling, || self.query_report(begin, end))
            .map(|report| report.haps)
            .unwrap_or_default()
    }

    /// The haps of the lanes of the active score that do not play now, its
    /// muted lanes and the lanes a solo drops, from `begin` to `end`. Each
    /// hap has the lane and the plugins it has when it plays: see
    /// [`JsRuntime::query_shadow`]. `None` when the query does not end
    /// before `deadline`, or when it passes the hap cap: see
    /// [`Self::set_query_hap_budget`].
    #[cfg(feature = "vst")]
    pub(super) fn shadow_haps(
        &self,
        begin: Fraction,
        end: Fraction,
        deadline: Instant,
    ) -> Option<Vec<crate::HapJson>> {
        // A score of a session with no plugin call in an evaluation has no
        // shadow: such a session asks the score nothing here.
        if !self.ran_plugin_calls {
            return Some(Vec::new());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let shadow = rustel_core::with_query_deadline(deadline, || {
            self.query_bounded(|cancellation| {
                let cap = self.scheduler.query_hap_budget();
                self.js.query_shadow(begin, end, left, cap, cancellation)
            })
        });
        shadow.ok().map(|haps| haps_to_json(&haps))
    }

    /// The cycles from `from_cycle` for `cycles`: one cycle at least, from
    /// cycle 0 at the earliest.
    fn window(from_cycle: f64, cycles: f64) -> (Fraction, Fraction) {
        let begin = Fraction::from_f64(from_cycle.max(0.0)).unwrap_or(Fraction::ZERO);
        let span = Fraction::from_f64(cycles.max(1.0)).unwrap_or(Fraction::int(2));
        (begin, begin.add(span))
    }

    fn sounds_in(haps: &[crate::HapJson]) -> Vec<WindowSound> {
        let mut sounds = Vec::new();
        for hap in haps {
            let crate::ValueJson::Raw(serde_json::Value::Object(object)) = &hap.value else {
                continue;
            };
            // `s("808")` is the number 808: name it as the voice does.
            let spelled;
            let s = match object.get("s") {
                Some(serde_json::Value::String(s)) => s.as_str(),
                Some(serde_json::Value::Number(number)) => {
                    spelled = rustel_voice::js_number_spelling(number);
                    spelled.as_str()
                }
                _ => continue,
            };
            let n = object.get("n").and_then(|n| n.as_f64()).unwrap_or(0.0);
            let midi = match object.get("note") {
                Some(serde_json::Value::String(note)) => {
                    rustel_core::util::note_to_midi(note, 3).unwrap_or(36.0)
                }
                Some(serde_json::Value::Number(note)) => note.as_f64().unwrap_or(36.0),
                _ => 36.0,
            };
            sounds.push(WindowSound {
                s: s.to_owned(),
                banked: rustel_voice::bank_prefixed(object, s).ok().flatten(),
                n,
                midi,
            });
        }
        sounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(test)]
    mod sample_queue_tests {
        //! A score's `samples()` and warm-ups behind a busy manifest loader.

        use super::*;
        use crate::session::test_support::session_with_sample_origin;

        /// Updates made while the loader is busy install at once and say nothing
        /// about the wait. Their `samples()` registrations, a warm-up and a blocking
        /// registrant's map wait in line and land once the loader is free.
        #[test]
        fn samples_behind_a_busy_loader_register_without_a_word() {
            let mut session = session_with_sample_origin("http://127.0.0.1:9");
            session.set_direct_diagnostic_logging(false);
            let library = Arc::new(crate::samples::SampleLibrary::empty());
            session.samples = Some(Arc::clone(&library));
            let hold = library.hold_manifest_worker_for_test();
            let blocking = std::thread::spawn({
                let library = Arc::clone(&library);
                move || {
                    library.register_trusted_custom(
                        r#"{"blocked":"http://127.0.0.1:9/blocked.wav"}"#,
                        None,
                    )
                }
            });

            let started = Instant::now();
            let names = ["one", "two", "three"];
            for name in names {
                session
                    .evaluate(&format!(
                        "samples({{ {name}: ['http://127.0.0.1:9/{name}.wav'] }}); note('c4')"
                    ))
                    .expect("the update installs");
            }
            let (_, warmed) = session.warm_live_samples_checked(
                &["three".to_owned()],
                0.0,
                std::time::Duration::from_millis(50),
            );
            let elapsed = started.elapsed();
            drop(hold);

            warmed.expect("a warm-up waits in line too");
            assert!(
                elapsed < std::time::Duration::from_secs(1),
                "an update waited on the loader: {elapsed:?}"
            );
            let diagnostics = session.take_diagnostics();
            assert!(
                diagnostics
                    .iter()
                    .all(|diagnostic| diagnostic.kind != "samples-failed"),
                "{diagnostics:?}"
            );
            blocking
                .join()
                .expect("the blocking registrant")
                .expect("its map lands");
            library.wait_until_idle(std::time::Duration::from_secs(15));
            for name in names.into_iter().chain(["blocked"]) {
                assert!(library.knows(name), "{name}");
            }
        }

        /// A wait for the samples behind a busy loader returns on its stop,
        /// before its deadline, as for an export that ends before its first
        /// frame.
        #[test]
        fn a_sample_wait_behind_a_busy_loader_returns_on_its_stop() {
            let mut session = Session::new().expect("session");
            let library = Arc::new(crate::samples::SampleLibrary::empty());
            session.samples = Some(Arc::clone(&library));
            let hold = library.hold_manifest_worker_for_test();
            let stop = Arc::new(AtomicBool::new(false));
            let entered = crate::samples::wait_tests::watch_next_wait();
            let stopper = std::thread::spawn({
                let stop = Arc::clone(&stop);
                move || {
                    entered
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .expect("the wait started");
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let started = Instant::now();
            let (_, timed_out) = session
                .wait_for_sample_loads_until(std::time::Duration::from_secs(30), || {
                    stop.load(std::sync::atomic::Ordering::Relaxed)
                });
            let elapsed = started.elapsed();
            let pending = library.manifests_pending();
            drop(hold);
            stopper.join().expect("the stopper");
            assert!(!timed_out);
            assert!(
                elapsed < std::time::Duration::from_secs(5),
                "the wait ran on after its stop: {elapsed:?}"
            );
            assert!(
                pending > 0,
                "the wait returned while the loader held its job"
            );
        }
    }

    #[test]
    fn score_sample_effects_have_no_io_capability_by_default() {
        let mut session = Session::new().expect("session");
        session
            .evaluate(r#"samples('http://127.0.0.1:9/strudel.json'); s('bd')"#)
            .expect("the pattern remains usable when registration is denied");
        assert!(
            session.sample_library().is_none(),
            "a denied score-level samples() call initialized an I/O subsystem"
        );
    }

    /// A warm loads the samples a window plays and passes over its synths.
    #[test]
    fn a_dense_window_warms_its_samples_and_not_its_synths() {
        let mut session = Session::new().expect("session");
        let library = Arc::new(crate::samples::SampleLibrary::with_unasked_banks_for_test(
            &["hh", "one"],
        ));
        session.samples = Some(Arc::clone(&library));
        session
            .evaluate(r#"stack(note("c d e f").fast(16).s("sawtooth"), s("hh*16 one"))"#)
            .expect("the score installs");

        let window = session.kick_sample_loads_within(0.0, 4.0, std::time::Duration::from_secs(5));

        assert_eq!(
            window,
            [
                ("hh".to_owned(), crate::sounds::Variants::first()),
                ("one".to_owned(), crate::sounds::Variants::first()),
            ]
        );
        assert_eq!(
            library.queued_loads_for_test(),
            (2, 0),
            "one load each for hh and one"
        );
    }

    /// `s("808")` is a number in mini-notation, and its bank still warms.
    #[test]
    fn a_bank_named_by_digits_is_a_window_sound() {
        let session = crate::session::test_support::quiet_session("s(\"808 bd\")");
        let sounds: Vec<_> = session
            .window_sounds(0.0, 1.0, Duration::from_secs(5))
            .into_iter()
            .map(|sound| sound.s)
            .collect();
        assert_eq!(sounds, ["808", "bd"]);
    }
}
