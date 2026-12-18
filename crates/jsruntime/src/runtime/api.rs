use super::*;
use std::sync::Arc;

struct QueryTurnGuard<'runtime, 'flag> {
    rt: &'runtime JsRuntime,
    previous_depth: usize,
    previous_millis: Option<u64>,
    previous_cancel: Option<*const std::sync::atomic::AtomicBool>,
    print_calls: u32,
    _cancellation: &'flag std::sync::atomic::AtomicBool,
}

impl Drop for QueryTurnGuard<'_, '_> {
    fn drop(&mut self) {
        // Cleanup never executes jobs or JavaScript and is therefore
        // safe after a deadline/cancellation interrupt and on unwind.
        self.rt.discard_jobs();
        self.rt.bridge().cancel_flag.set(self.previous_cancel);
        self.rt.query_limit_millis.set(self.previous_millis);
        self.rt.query_turn_depth.set(self.previous_depth);
        // A callback numbers its `print()` calls after those of the
        // score, and each query numbers them the same.
        self.rt.bridge().print_calls.set(self.print_calls);
    }
}

/// The state of a query over `[begin, end)` with the scheduler controls it
/// carries, such as `_cps`.
fn query_state(begin: Fraction, end: Fraction, controls: &[(&str, f64)]) -> State {
    let mut state = State::new(rustel_core::TimeSpan::new(begin, end));
    for (key, value) in controls {
        state.controls.push(((*key).to_owned(), Value::F64(*value)));
    }
    state
}

impl JsRuntime {
    /// A runtime with its script engine started.
    pub fn new() -> rquickjs::Result<Self> {
        Self::started(None)
    }

    fn started(pointer: Option<rustel_core::host_value::Pointer>) -> rquickjs::Result<Self> {
        let runtime = Self::deferred(pointer);
        let realm = Realm::start(&runtime)?;
        // The cell of a new runtime is empty, so it takes the realm.
        let _ = runtime.realm.set(realm);
        Ok(runtime)
    }

    /// A runtime whose script engine starts at the first use that needs
    /// it. `pointer` is what `mousex` and `mousey` read at query time, as
    /// for [`Self::with_pointer`].
    pub fn deferred(pointer: Option<rustel_core::host_value::Pointer>) -> Self {
        Self {
            realm: OnceCell::new(),
            core_settings: rustel_core::settings::RuntimeSettings::default(),
            plain_settings_extras: OnceCell::new(),
            ids: OnceCell::new(),
            logs: OnceCell::new(),
            contained_query_errors_unlogged: Cell::new(false),
            bridge: OnceCell::new(),
            cycle_time_init: Cell::new(0.0),
            cps_init: Cell::new(0.5),
            heap_limit_init: Cell::new(DEFAULT_JS_MEMORY_LIMIT),
            effect_policy_init: Cell::new(EffectPolicy::NONE),
            shared_score: Cell::new(false),
            loaded_imports: OnceCell::new(),
            import_surface: RefCell::default(),
            timeline_state: OnceCell::new(),
            midi_in: OnceCell::new(),
            #[cfg(feature = "hydra")]
            hydra_chains: OnceCell::new(),
            hap_budget: Cell::new(rustel_core::DEFAULT_HAP_BUDGET),
            query_threw: RefCell::new(None),
            query_threw_some: Cell::new(false),
            callback_ir: OnceCell::new(),
            native_tier: Cell::new(true),
            evaluated_natively: Cell::new(false),
            bindings_installed: Cell::new(false),
            voicings_installed: Cell::new(false),
            compat_standins: RefCell::default(),
            pending_surface_capture: RefCell::default(),
            query_turn_depth: Cell::new(0),
            effect_query_depth: Cell::new(0),
            heap_boundary_depth: Cell::new(0),
            query_limit_millis: Cell::new(None),
            native_memo: RefCell::default(),
            pending_source: RefCell::default(),
            native_left: Cell::new(None),
            native_staged: RefCell::new(None),
            native_active: RefCell::new(None),
            native_active_query_class: Cell::new(0),
            native_last_good: RefCell::new(None),
            last_good_active: RefCell::new(None),
            last_good_timeline: RefCell::new(None),
            pointer,
            websocket_bus: OnceCell::new(),
            script_may_have_run: Cell::new(true),
            lane_tagging: Cell::new(false),
            sample_duration_lookup_init: RefCell::new(None),
            soundfont_loader_init: RefCell::new(None),
        }
    }

    /// Install or clear the host callback backing `getDuration(s, n?)` / `getDur(s, n?)`.
    pub fn set_sample_duration_lookup(&self, lookup: Option<Rc<SampleDurationLookup>>) {
        *self.sample_duration_lookup_init.borrow_mut() = lookup.clone();
        if let Some(bridge) = self.bridge.get() {
            *bridge.sample_duration_lookup.borrow_mut() = lookup;
        }
    }

    /// Install or clear the host callback backing `loadSoundfont(url)`.
    pub fn set_soundfont_loader(&self, loader: Option<Rc<SoundfontLoader>>) {
        *self.soundfont_loader_init.borrow_mut() = loader.clone();
        if let Some(bridge) = self.bridge.get() {
            *bridge.soundfont_loader.borrow_mut() = loader;
        }
    }

    /// Bind or clear the host's live held-key table backing `keyDown`,
    /// `_keyDown`, and `whenKey`.
    pub fn set_held_keys(&self, keys: Option<rustel_core::host_value::HeldKeys>) {
        self.core_settings.with(|| {
            rustel_core::settings::set_held_keys(keys);
        });
    }

    /// Invoke any user-assigned Hydra `update` / `afterUpdate` render-loop
    /// hooks under `EffectPolicy::NONE` and `budget`.
    #[cfg(feature = "hydra")]
    pub fn run_hydra_hooks(&self, budget: std::time::Duration) -> Vec<String> {
        crate::install::run_hydra_hooks(self, budget)
    }

    /// Invoke `.onSchedule()`, `.onTrigger()`, or `.onTriggerTime()` callbacks
    /// for one accepted onset under `EffectPolicy::NONE` and a strict per-hook
    /// wall-clock deadline.
    ///
    /// Exceptions and budget overruns are returned as diagnostic messages
    /// rather than failing playback. Any `console.log()` / `logger()` lines
    /// emitted by callbacks remain in the runtime's log buffer for the caller
    /// to drain.
    pub fn invoke_schedule_hooks(
        &self,
        hooks: &[rustel_core::ScheduleHook],
        hap: &Hap,
        target_time: f64,
        current_time: f64,
        cps: f64,
        per_hook_budget: std::time::Duration,
    ) -> Vec<String> {
        if hooks.is_empty() || self.realm.get().is_none() {
            return Vec::new();
        }
        let _settings = self.core_settings.bind();
        let previous_policy = self.replace_effect_policy(EffectPolicy::NONE);
        let scope = match QueryScope::push_active_native(self) {
            Ok(scope) => scope,
            Err(_) => {
                self.replace_effect_policy(previous_policy);
                return Vec::new();
            }
        };
        let errors = with_ctx(self, |ctx| {
            let frame = BridgeFrame::new(Rc::clone(self.callback_ids()));
            let _bridge = BridgeScope::push(&frame);
            let mut errors = Vec::new();
            let js_hap = match callback_hap(&ctx, hap) {
                Ok(value) => value,
                Err(error) => {
                    errors.push(format!("schedule hook hap conversion failed: {error}"));
                    return errors;
                }
            };
            let bridge = self.bridge();
            let prev_deadline = bridge.deadline.get();
            let prev_interrupted = bridge.interrupted.get();
            for &hook in hooks {
                bridge
                    .deadline
                    .set(Some(std::time::Instant::now() + per_hook_budget));
                bridge.interrupted.set(false);
                let result = Self::with_callback(&ctx, hook.callback, |function| {
                    let call_result: rquickjs::Result<()> = match hook.kind {
                        rustel_core::ScheduleHookKind::Schedule => {
                            function.call((js_hap.clone(), target_time, cps))
                        }
                        rustel_core::ScheduleHookKind::Trigger => {
                            function.call((js_hap.clone(), current_time, cps, target_time))
                        }
                        rustel_core::ScheduleHookKind::TriggerTime => {
                            function.call((js_hap.clone(),))
                        }
                    };
                    call_result.map_err(|error| describe_js_error(&ctx, error))
                });
                bridge.deadline.set(prev_deadline);
                bridge.interrupted.set(prev_interrupted);
                if let Err(message) = result {
                    errors.push(message);
                }
            }
            errors
        });
        drop(scope);
        self.replace_effect_policy(previous_policy);
        errors
    }

    /// Enable or disable attaching lane ids to haps produced by subsequent
    /// evaluations. Clears native evaluation memoization when toggled so the
    /// next evaluation rebuilds with the updated setting.
    pub fn set_lane_tagging(&self, enabled: bool) {
        if self.lane_tagging.replace(enabled) != enabled {
            *self.native_memo.borrow_mut() = native::Memo::default();
        }
    }

    /// Whether score evaluations currently tag haps with their lane id.
    pub fn lane_tagging(&self) -> bool {
        self.lane_tagging.get()
    }

    /// The lazy QuickJS bridge cells, initialized on first JavaScript use.
    pub(crate) fn bridge(&self) -> &JsBridge {
        self.bridge.get_or_init(|| JsBridge {
            cycle_time: Rc::new(Cell::new(self.cycle_time_init.get())),
            cps: Rc::new(Cell::new(self.cps_init.get())),
            print_calls: Rc::new(Cell::new(0)),
            effect_transaction: Rc::default(),
            effect_policy: Rc::new(Cell::new(self.effect_policy_init.get())),
            heap: Rc::new(alloc::HeapBudget::new(self.heap_limit_init.get())),
            deadline: Rc::new(Cell::new(None)),
            interrupted: Rc::new(Cell::new(false)),
            cancel_flag: Rc::new(Cell::new(None)),
            cancelled: Rc::new(Cell::new(false)),
            effect_policy_refusal: Rc::new(RefCell::new(None)),
            effect_policy_owner_depth: Rc::new(Cell::new(0)),
            sample_duration_lookup: Rc::new(RefCell::new(
                self.sample_duration_lookup_init.borrow().clone(),
            )),
            soundfont_loader: Rc::new(RefCell::new(self.soundfont_loader_init.borrow().clone())),
        })
    }

    /// Current effect policy without initializing the QuickJS bridge.
    pub(super) fn effect_policy(&self) -> EffectPolicy {
        match self.bridge.get() {
            Some(bridge) => bridge.effect_policy.get(),
            None => self.effect_policy_init.get(),
        }
    }

    /// Evaluate the next scores as text from a shared session, or as the
    /// performer's own again: see [`EffectPolicy::SHARED`].
    pub fn set_shared_score(&self, shared: bool) {
        self.shared_score.set(shared);
    }

    /// The effects a score evaluation may stage.
    pub(super) fn score_policy(&self) -> EffectPolicy {
        if self.shared_score.get() {
            EffectPolicy::SHARED
        } else {
            EffectPolicy::SCORE
        }
    }

    /// Replace the effect policy without initializing the QuickJS bridge.
    pub(crate) fn replace_effect_policy(&self, policy: EffectPolicy) -> EffectPolicy {
        let previous = self.effect_policy_init.replace(policy);
        match self.bridge.get() {
            Some(bridge) => bridge.effect_policy.replace(policy),
            None => previous,
        }
    }

    /// A realm whose `mousex`/`mouseX` and `mousey`/`mouseY` read `pointer`
    /// at query time.
    pub fn with_pointer(pointer: rustel_core::host_value::Pointer) -> rquickjs::Result<Self> {
        Self::started(Some(pointer))
    }

    /// Whether the script engine started. A runtime made with
    /// [`Self::deferred`] starts it at the first score, prelude or import
    /// that the native tier does not evaluate.
    pub fn script_engine_started(&self) -> bool {
        self.realm.get().is_some()
    }

    /// Collect the script heap, when the script engine started.
    pub fn run_gc(&self) {
        if let Some(realm) = self.realm.get() {
            realm.rt.run_gc();
        }
    }

    /// Install the semantic surface and the voicing globals, once. Every
    /// entry that runs score text calls this first.
    pub fn ensure_surface(&self) -> Result<(), String> {
        if !self.bindings_installed.get() {
            self.install_semantic_bindings()?;
        }
        if !self.voicings_installed.get() {
            self.install_voicings_prebake()?;
        }
        Ok(())
    }

    /// Names installed as no-op compatibility stand-ins on this runtime because
    /// no native binding claimed them.
    pub fn compat_standin_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self.compat_standins.borrow().iter().copied().collect();
        names.sort_unstable();
        names
    }

    /// Snapshot current surface property descriptors before a prebake runs.
    pub fn begin_surface_write_capture(&self) {
        if !self.script_engine_started() {
            return;
        }
        let previous = self.pending_surface_capture.borrow_mut().take();
        let next = with_ctx(self, |ctx| {
            drop(previous);
            import_surface::snapshot_saved(&ctx).ok()
        });
        *self.pending_surface_capture.borrow_mut() = next;
    }

    /// Finish a prebake surface capture and return every non-internal name
    /// added or updated on `globalThis`, `Pattern.prototype`, or `rustelScope`,
    /// together with names recorded for any already-loaded `shared_imports`.
    pub fn finish_surface_write_capture(&self, shared_imports: &[String]) -> Vec<String> {
        let saved = self.pending_surface_capture.borrow_mut().take();
        let mut names = if self.script_engine_started() {
            with_ctx(self, |ctx| {
                let names = saved
                    .as_ref()
                    .map(|before| import_surface::diff_saved(&ctx, before))
                    .unwrap_or_default();
                drop(saved);
                names
            })
        } else {
            Vec::new()
        };
        if !shared_imports.is_empty() {
            names.extend(
                self.import_surface
                    .borrow()
                    .names_for_imports(shared_imports),
            );
            names.sort();
            names.dedup();
        }
        names
    }

    /// Drop any in-progress prebake surface capture on error or cancellation.
    pub fn cancel_surface_write_capture(&self) {
        let saved = self.pending_surface_capture.borrow_mut().take();
        if let Some(saved) = saved
            && self.script_engine_started()
        {
            with_ctx(self, |_ctx| {
                drop(saved);
            });
        }
    }

    /// Let scores the native tier proves skip JavaScript, or send every
    /// score to JavaScript, for tests and same-machine A/B.
    #[doc(hidden)]
    pub fn set_native_tier(&self, enabled: bool) {
        self.native_tier.set(enabled);
    }

    /// Whether the native evaluation tier is enabled.
    #[doc(hidden)]
    pub fn native_tier(&self) -> bool {
        self.native_tier.get()
    }

    /// Whether the last evaluated score ran on the native tier.
    #[doc(hidden)]
    pub fn evaluated_natively(&self) -> bool {
        self.evaluated_natively.get()
    }

    /// The byte of the text of the last evaluated score where the native
    /// tier stopped: the end of the innermost call that it does not take.
    /// `None` for a score that ran on the native tier, for one that its
    /// reader did not read, and where the tier names no call.
    pub fn native_left(&self) -> Option<u32> {
        self.native_left.get()
    }

    /// The text the memo of the last native build holds, when one kept a
    /// text. The session that replays the same text shares this handle.
    #[doc(hidden)]
    pub fn native_source_text(&self) -> Option<Arc<str>> {
        self.native_memo.borrow().source.clone()
    }

    /// Return a shared handle for `source`, reusing the memo's handle when
    /// byte-identical or allocating one `Arc<str>` for the upcoming build.
    #[doc(hidden)]
    pub fn share_source_text(&self, source: &str) -> Arc<str> {
        if let Some(kept) = &self.native_memo.borrow().source
            && **kept == *source
        {
            return Arc::clone(kept);
        }
        let shared: Arc<str> = Arc::from(source);
        *self.pending_source.borrow_mut() = Some(Arc::clone(&shared));
        shared
    }

    /// The callback-IR state, made at the first use. A runtime that lowers
    /// no callback, and whose realm never started, holds none.
    pub(super) fn callback_ir(&self) -> &Rc<CallbackIr> {
        self.callback_ir.get_or_init(|| Rc::new(CallbackIr::new()))
    }

    /// Select callback-IR execution policy for tests and same-machine A/B.
    /// Callbacks bridged before the change keep the representation they were
    /// bridged with. See [`PatternTransformIrMode`].
    #[doc(hidden)]
    pub fn set_pattern_transform_ir_mode(&self, mode: PatternTransformIrMode) {
        self.callback_ir().mode.set(mode);
    }

    #[doc(hidden)]
    pub fn pattern_transform_ir_mode(&self) -> PatternTransformIrMode {
        // A read makes no state: a runtime with none runs the default mode.
        self.callback_ir
            .get()
            .map_or(PatternTransformIrMode::Auto, |ir| ir.mode.get())
    }

    /// Snapshot bounded producer-side callback-IR counters.
    #[doc(hidden)]
    pub fn pattern_transform_ir_stats(&self) -> PatternTransformIrStats {
        self.callback_ir
            .get()
            .map_or_else(PatternTransformIrStats::default, |ir| ir.stats.get())
    }

    #[doc(hidden)]
    pub fn reset_pattern_transform_ir_stats(&self) {
        if let Some(ir) = self.callback_ir.get() {
            ir.stats.set(PatternTransformIrStats::default());
        }
    }

    /// The console buffer, made at the first writer.
    pub(crate) fn logs(&self) -> &Rc<RefCell<Vec<String>>> {
        self.logs.get_or_init(Rc::default)
    }

    pub fn take_logs(&self) -> Vec<String> {
        match self.logs.get() {
            Some(logs) => mem::take(&mut logs.borrow_mut()),
            None => Vec::new(),
        }
    }

    /// Run `f`, and drop the console lines it writes: the lines of a query
    /// whose notes do not play now.
    pub fn with_logs_dropped<R>(&self, f: impl FnOnce() -> R) -> R {
        // The buffer may not exist yet, and `f` may make it and write to it.
        let kept = self.logs.get().map_or(0, |logs| logs.borrow().len());
        let result = f();
        if let Some(logs) = self.logs.get() {
            logs.borrow_mut().truncate(kept);
        }
        result
    }

    /// Set the cycle that `getTime()` returns. The host calls it with the
    /// start of each scheduling window.
    pub fn set_cycle_time(&self, cycle: f64) {
        self.cycle_time_init.set(cycle);
        if let Some(bridge) = self.bridge.get() {
            bridge.cycle_time.set(cycle);
        }
    }

    /// Set the tempo, in cycles per second, that `getCps()` returns. The
    /// host calls it before each evaluation and each scheduling window.
    pub fn set_cps(&self, cps: f64) {
        self.cps_init.set(cps);
        if let Some(bridge) = self.bridge.get() {
            bridge.cps.set(cps);
        }
    }

    /// Run `f` without logging the query errors a stack contains. A caller
    /// that reports such an error itself keeps it out of the console.
    pub fn with_contained_query_errors_unlogged<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let flag = &self.contained_query_errors_unlogged;
        let _restore = Restore(flag, flag.replace(true));
        f()
    }

    /// Run native pattern work with this runtime's module settings selected.
    pub fn with_runtime_settings<R>(&self, f: impl FnOnce() -> R) -> R {
        self.core_settings.with(f)
    }

    /// Snapshot the ambient native module settings into this runtime.
    ///
    /// This is the compatibility bridge for a Rust `Pattern` configured with
    /// the public `rustel-core` setters before Session takes ownership of it.
    pub fn inherit_current_runtime_settings(&self) {
        self.core_settings.inherit_current();
    }

    /// Capture ambient settings without changing this runtime.
    #[doc(hidden)]
    pub fn snapshot_ambient_runtime_settings(&self) -> rustel_core::settings::RuntimeSettings {
        rustel_core::settings::RuntimeSettings::snapshot_current()
    }

    /// Publish an accepted native candidate's settings to this runtime.
    #[doc(hidden)]
    pub fn adopt_runtime_settings(&self, settings: &rustel_core::settings::RuntimeSettings) {
        self.core_settings.replace_with(settings);
    }

    /// Snapshot this runtime's published settings without selecting them.
    #[doc(hidden)]
    pub fn snapshot_published_runtime_settings(&self) -> rustel_core::settings::RuntimeSettings {
        self.core_settings.detached_from(&self.core_settings)
    }

    /// Lock-free check for whether this runtime still holds untouched default
    /// core settings.
    #[doc(hidden)]
    #[inline]
    pub fn core_settings_is_fresh_default(&self) -> bool {
        self.core_settings.is_fresh_default()
    }

    /// Allocation-free snapshot of this runtime's published settings state for
    /// panic-recovery checkpoints.
    #[doc(hidden)]
    #[inline]
    pub fn snapshot_published_runtime_settings_state(
        &self,
    ) -> rustel_core::settings::RuntimeSettingsSnapshot {
        self.core_settings.snapshot_state()
    }

    /// Reusable plain `runtime_settings` extras handle for this runtime.
    #[inline]
    pub(super) fn plain_settings_extras(&self) -> &rustel_core::PatternSharedExtras {
        self.plain_settings_extras.get_or_init(|| {
            rustel_core::PatternSharedExtras::for_runtime_settings(self.core_settings.clone())
        })
    }

    /// Create an unpublished candidate in this runtime from a retained seed.
    #[doc(hidden)]
    pub fn seeded_candidate_runtime_settings(
        &self,
        seed: &rustel_core::settings::RuntimeSettings,
    ) -> rustel_core::settings::RuntimeSettings {
        self.core_settings.detached_from(seed)
    }

    /// Attach or detach the WebSocket provider used by `websocket(url)`.
    pub fn set_websocket_bus(&self, bus: Option<rustel_core::host_value::WebSocketBus>) {
        if bus.is_none() && self.websocket_bus.get().is_none() {
            return;
        }
        let slot = self
            .websocket_bus
            .get_or_init(|| Arc::new(std::sync::RwLock::new(None)));
        *slot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = bus;
    }

    /// Take over `bus` as this realm's MIDI input bus, with its ports and
    /// their controller values. Call it before the semantic bindings
    /// install: they open the score's ports on the bus held then.
    pub fn adopt_midi_input_bus(&mut self, bus: Arc<rustel_core::midi_in::InputBus>) {
        // The host bus replaces a bus made at a first use, and the handles
        // stay. Call it before an opener takes the bus of the runtime.
        let handles = self
            .midi_in
            .take()
            .map_or_else(Rc::default, |midi| midi.handles);
        self.midi_in = OnceCell::from(MidiInput { bus, handles });
    }

    /// The MIDI bus and its handle state, made when a score or the host
    /// first asks for either.
    fn midi(&self) -> &MidiInput {
        self.midi_in.get_or_init(|| MidiInput {
            // The launch-pad words of a fresh bus cost their Vec alone.
            bus: Arc::new(rustel_core::midi_in::InputBus::new()),
            handles: Rc::default(),
        })
    }

    /// The handle state of this runtime's MIDI inputs.
    pub(crate) fn midi_handles(&self) -> &Rc<RefCell<MidiInputHandles>> {
        &self.midi().handles
    }

    /// Whether this runtime made its MIDI input bus: a hidden probe for
    /// the rule that a score with no input makes none.
    #[doc(hidden)]
    pub fn midi_bus_made(&self) -> bool {
        self.midi_in.get().is_some()
    }

    /// Clear the MIDI key ring, when a bus was made: a score that named no
    /// input has no keys to clear.
    pub fn clear_midi_keys(&self) {
        if let Some(midi) = self.midi_in.get() {
            midi.bus.clear_keys();
        }
    }

    /// Retire the MIDI key backlog, when a bus was made: see
    /// [`rustel_core::midi_in::InputBus::retire_key_backlog`].
    pub fn retire_midi_key_backlog(&self, takeover_cycle: f64) {
        if let Some(midi) = self.midi_in.get() {
            midi.bus.retire_key_backlog(takeover_cycle);
        }
    }

    /// The MIDI-input tables this runtime's scores have named.
    ///
    /// The host attaches listeners to these; evaluation only ever interns a
    /// name into them, which is why opening a device cannot stall a score.
    pub fn midi_input_bus(&self) -> Arc<rustel_core::midi_in::InputBus> {
        Arc::clone(&self.midi().bus)
    }

    /// Publish a successful score evaluation's complete MIDI-input set.
    ///
    /// Evaluation itself only allocates provisional local handles. The shared
    /// input bus changes here, after Session has accepted the graph and knows
    /// its generation, so a throw, timeout, failed live probe, or rollback
    /// cannot consume input capacity or disconnect the sounding score.
    pub fn commit_midi_input_effects(
        &self,
        effects: &mut ScoreEffects,
        generation: u64,
    ) -> Result<(), String> {
        let bindings = &effects.midi_inputs.bindings;
        // A score that named no input, on a runtime that made no bus and no
        // handle, commits the state a fresh bus already holds.
        if bindings.is_empty()
            && effects.midi_inputs.provisional_handles.is_empty()
            && self.midi_in.get().is_none()
        {
            effects.midi_inputs.resolved = true;
            return Ok(());
        }
        let ports: Vec<Arc<rustel_core::midi_in::InputPort>> = {
            let handles = self.midi_handles().borrow();
            bindings
                .iter()
                .map(|binding| {
                    handles.ports.get(&binding.handle).cloned().ok_or_else(|| {
                        format!(
                            "MIDI input handle {} for \"{}\" was not retained",
                            binding.handle, binding.selector
                        )
                    })
                })
                .collect::<Result<_, _>>()?
        };

        // The bus validates the entire candidate before replacing either of
        // its retained generations.
        self.midi()
            .bus
            .commit_generation(generation, ports.clone())?;

        let mut handles = self.midi_handles().borrow_mut();
        let active: BTreeMap<String, u64> = bindings
            .iter()
            .map(|binding| (binding.selector.clone(), binding.handle))
            .collect();
        for (binding, port) in bindings.iter().zip(ports) {
            handles.ports.insert(binding.handle, port);
        }
        for handle in &effects.midi_inputs.provisional_handles {
            handles.provisional.remove(handle);
        }
        handles.active = active;
        let active_handles: BTreeSet<u64> = handles.active.values().copied().collect();
        let provisional = handles.provisional.clone();
        handles
            .ports
            .retain(|handle, _| active_handles.contains(handle) || provisional.contains(handle));
        effects.midi_inputs.resolved = true;
        Ok(())
    }

    /// Publish a generation for a score that named no MIDI inputs.
    pub fn commit_empty_midi_input_generation(&self, generation: u64) -> Result<(), String> {
        let mut effects = ScoreEffects::default();
        self.commit_midi_input_effects(&mut effects, generation)
    }

    /// Install `__gc()`, which collects from INSIDE JavaScript.
    ///
    /// Opt-in test support: nothing installs it automatically, so no product
    /// surface exposes `__gc`/`__cellsLive`. It is `pub` rather than
    /// `#[cfg(test)]` because the callers are integration tests in other
    /// crates, which compile against the ordinary library. The ownership
    /// hazard is reachable only mid-query: a bind callback can return a graph
    /// whose cell no JavaScript value references while Rust still holds its
    /// opaque `CallbackId`. Collecting between two callback invocations would
    /// sweep that cell unless the active query roots it.
    ///
    /// `run_gc` from Rust cannot reproduce that window: by the time the query
    /// returns, the dangerous frame has already closed.
    pub fn install_gc_binding(&self) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<(), String> {
            // `Ctx::run_gc`, not `Runtime::run_gc`: the latter takes the
            // runtime lock, which is already held while JavaScript is running,
            // and re-entering it aborts.
            let f = Function::new(ctx.clone(), |ctx: Ctx<'_>| ctx.run_gc())
                .map_err(|e| e.to_string())?;
            set_host_global(&ctx, "__gc", f).map_err(|e| e.to_string())?;
            // `__cellsLive()` reports the live callback-cell count from INSIDE
            // JavaScript. Reading it after a scheduling loop has finished says
            // nothing - the frame is torn down by then, so a leak and a
            // correctly-scoped frame look identical. The question "does this
            // grow without bound while playback continues?" can only be asked
            // during the loop, which means asking from a callback.
            let live =
                Function::new(ctx.clone(), || cells_live() as f64).map_err(|e| e.to_string())?;
            set_host_global(&ctx, "__cellsLive", live).map_err(|e| e.to_string())
        })
    }

    /// Run `f` under a CPU deadline enforced by QuickJS's interrupt handler.
    ///
    /// The budget covers one runnable JavaScript turn: synchronous setup plus
    /// every queued microtask driven before the queue becomes quiescent. It is
    /// not elapsed-time support for host-I/O promises. A root Promise that is
    /// still pending when QuickJS has no runnable job is refused explicitly.
    ///
    /// **Partial side effects persist.** There is one JS context and
    /// evaluation mutates live globals in place; if it throws halfway, what
    /// already happened stays. Rolling it back would change the language contract.
    pub fn with_deadline<R>(&self, budget: std::time::Duration, f: impl FnOnce() -> R) -> R {
        struct Guard(
            std::rc::Rc<Cell<Option<std::time::Instant>>>,
            Option<std::time::Instant>,
        );
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let bridge = self.bridge();
        let prev = bridge.deadline.get();
        bridge.interrupted.set(false);
        // A NESTED bounded run must never buy more time than the one that
        // contains it. `chop(32).slow(0.001)` re-enters queryArc ~1000× per
        // cycle from a JS callback; with a fresh budget each time the
        // a fresh budget each time would multiply the allowed work. Inheriting
        // the tighter deadline keeps one save bounded by one budget.
        let now = std::time::Instant::now();
        let deadline = match prev {
            Some(outer) => (now + budget).min(outer),
            None => now + budget,
        };
        bridge.deadline.set(Some(deadline));
        let _g = Guard(bridge.deadline.clone(), prev);
        // The same deadline bounds NATIVE query recursion: QuickJS's
        // interrupt handler only fires while JavaScript runs, and a
        // pattern can spend minutes in Rust below every hap budget.
        // A query turn binds the settings of this runtime before it comes
        // here, and binds them one time.
        self.core_settings
            .with(|| rustel_core::with_query_deadline_from(now, deadline, f))
    }

    /// Whether the last deadline-bounded run was interrupted.
    pub fn was_interrupted(&self) -> bool {
        self.bridge
            .get()
            .is_some_and(|bridge| bridge.interrupted.get())
    }

    /// Refresh the structural reason for a bounded evaluation to stop even
    /// while Rust is validating the returned wrapper between QuickJS calls.
    /// The engine interrupt handler checks the same two inputs while executing
    /// JavaScript; this exit check makes the deadline cover validation through
    /// the final active-graph publication as well.
    pub(super) fn bounded_evaluation_interrupted(&self) -> bool {
        let Some(bridge) = self.bridge.get() else {
            return false;
        };
        let cancellation_requested = bridge.cancel_flag.get().is_some_and(|pointer| {
            // SAFETY: a pointer is installed only while the public bounded
            // evaluator owns the borrowed AtomicBool, under an RAII guard.
            unsafe { &*pointer }.load(std::sync::atomic::Ordering::Relaxed)
        });
        if cancellation_requested {
            bridge.cancelled.set(true);
            return true;
        }
        if bridge
            .deadline
            .get()
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            bridge.interrupted.set(true);
            return true;
        }
        false
    }

    /// Discard the jobs that the script engine holds, and give their count.
    /// The discard runs no job and no score code. A runtime with no realm
    /// holds no job.
    pub(super) fn discard_jobs(&self) -> usize {
        match self.realm.get() {
            Some(_) => with_ctx_running_no_script(self, |ctx| discard_pending_jobs(&ctx)),
            None => 0,
        }
    }

    pub fn jobs_pending(&self) -> bool {
        self.realm
            .get()
            .is_some_and(|realm| realm.rt.is_job_pending())
    }

    /// Evaluate arbitrary JS source. Used by tests and by prebake.
    pub fn eval(&self, src: &str) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let _effect_transaction =
            EffectTransactionOwner::enter(self, EffectPolicy::NONE).map_err(|e| e.to_string())?;
        self.record_surface_writes(&rustel_transpiler::surface_writes(src));
        let result = with_ctx(self, |ctx| {
            ctx.eval::<rquickjs::Value, _>(src)
                .map(|_| ())
                .map_err(|error| describe_js_error(&ctx, error))
        });
        self.check_lowered_surface();
        let policy = effect_policy_owner.policy();
        match (result, policy) {
            (_, Some(policy)) => Err(policy),
            (result, None) => result,
        }
    }

    /// Read a global as a string - for asserting on descriptors and identity.
    pub fn get_string(&self, name: &str) -> Option<String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| ctx.globals().get::<_, String>(name).ok())
    }

    /// Read a global as an f64 - for asserting on partial side effects.
    pub fn get_number(&self, name: &str) -> Option<f64> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| ctx.globals().get::<_, f64>(name).ok())
    }

    /// The bounded native MIDI-map registry as deterministic JSON, or `None`
    /// when no map has been registered.
    ///
    /// This is part of the public host API. The native settings registry is
    /// the source of truth, so control keys in this view use their canonical
    /// names and entries use the complete `{ccn,min,max,exp}` shape.
    pub fn midi_maps_json(&self) -> Option<String> {
        let _settings = self.core_settings.bind();
        rustel_core::midimap::midi_maps_json()
    }

    /// Replace one already-registered slider cell without evaluating score
    /// text. The private rooted object cannot be redirected by replacing the
    /// public `sliderValues` compatibility global, and only plain writable
    /// finite-number data properties accept a host write. Anything else - an
    /// unknown id, or an accessor/exotic cell planted by the score - is
    /// reported as absent, so host writes never execute score JavaScript.
    pub fn set_slider_value(&self, id: &str, value: f64) -> Result<bool, String> {
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
        {
            return Err("slider id is invalid".into());
        }
        if !value.is_finite() {
            return Err("slider value must be finite".into());
        }
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<bool, String> {
            let sets = host_slider_sets(&ctx).map_err(|error| error.to_string())?;
            let values: rquickjs::Object = sets
                .get(0)
                .map_err(|error| describe_js_error(&ctx, error))?;
            if !slider_cell_is_plain_number(&ctx, &values, id)? {
                return Ok(false);
            }
            values
                .set(id, value)
                .map_err(|error| describe_js_error(&ctx, error))?;
            Ok(true)
        })
    }

    /// Raise a native panic that score JavaScript caught as an exception.
    ///
    /// QuickJS hands such a panic back only when the next exception reaches
    /// the host, which can be any later call. A recovery boundary calls this
    /// before it returns, so the panic surfaces where it can be recovered.
    ///
    /// Only score JavaScript can catch such a panic, so with no script run
    /// since the last call there is nothing to raise.
    pub fn raise_caught_native_panic(&self) {
        // A runtime with no realm ran no script.
        if self.realm.get().is_none() || !self.script_may_have_run.replace(false) {
            return;
        }
        with_ctx_running_no_script(self, |ctx| {
            if ctx.eval::<(), _>("throw 0").is_err() {
                let _ = ctx.catch();
            }
        });
    }

    /// Every active slider cell holding a plain finite number, read without
    /// invoking score code.
    pub fn slider_values(&self) -> Result<Vec<(String, f64)>, String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<Vec<(String, f64)>, String> {
            let sets = host_slider_sets(&ctx).map_err(|error| error.to_string())?;
            let values: rquickjs::Object = sets
                .get(0)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let mut cells = Vec::new();
            for id in values.keys::<String>() {
                let id = id.map_err(|error| describe_js_error(&ctx, error))?;
                if !slider_cell_is_plain_number(&ctx, &values, &id)? {
                    continue;
                }
                let value = values
                    .get::<_, f64>(id.as_str())
                    .map_err(|error| describe_js_error(&ctx, error))?;
                if value.is_finite() {
                    cells.push((id, value));
                }
            }
            Ok(cells)
        })
    }

    /// Read one active query-time slider cell without invoking score code.
    ///
    /// Only plain writable finite-number data properties are read; accessor
    /// cells planted by the score read as `None` instead of executing their
    /// getters.
    pub fn slider_value(&self, id: &str) -> Result<Option<f64>, String> {
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
        {
            return Err("slider id is invalid".into());
        }
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<Option<f64>, String> {
            let sets = host_slider_sets(&ctx).map_err(|error| error.to_string())?;
            let values: rquickjs::Object = sets
                .get(0)
                .map_err(|error| describe_js_error(&ctx, error))?;
            if !slider_cell_is_plain_number(&ctx, &values, id)? {
                return Ok(None);
            }
            let value = values
                .get::<_, f64>(id)
                .map_err(|error| describe_js_error(&ctx, error))?;
            value
                .is_finite()
                .then_some(Some(value))
                .ok_or_else(|| "slider cell is not finite".into())
        })
    }

    /// Opaque audio binding for a plain numeric cell in the active score.
    /// Neither this lookup nor its validation can invoke score getters.
    pub fn slider_binding(&self, id: &str) -> Option<u64> {
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
        {
            return None;
        }
        with_ctx(self, |ctx| {
            let sets = host_slider_sets(&ctx).ok()?;
            let values: rquickjs::Object = sets.get(0).ok()?;
            if !slider_cell_is_plain_number(&ctx, &values, id).ok()? {
                return None;
            }
            let bindings: rquickjs::Object = sets.get(3).ok()?;
            bindings
                .get::<_, String>(id)
                .ok()?
                .parse::<u64>()
                .ok()
                .filter(|id| *id != 0)
        })
    }

    pub(crate) fn begin_slider_candidate(&self) -> Result<(), String> {
        // A runtime with no realm holds no slider: there is no set to fork.
        if self.realm.get().is_none() {
            return Ok(());
        }
        with_ctx(self, |ctx| -> Result<(), String> {
            let values = rquickjs::Object::new(ctx.clone()).map_err(|error| error.to_string())?;
            values
                .set_prototype(None)
                .map_err(|error| error.to_string())?;
            let bindings = rquickjs::Object::new(ctx.clone()).map_err(|error| error.to_string())?;
            bindings
                .set_prototype(None)
                .map_err(|error| error.to_string())?;
            let sets = host_slider_sets(&ctx).map_err(|error| error.to_string())?;
            sets.set(4, bindings)
                .map_err(|error| describe_js_error(&ctx, error))?;
            sets.set(1, values)
                .map_err(|error| describe_js_error(&ctx, error))
        })
    }

    pub(super) fn discard_slider_candidate(&self) {
        if self.realm.get().is_none() {
            return;
        }
        with_ctx(self, |ctx| {
            if let Ok(sets) = host_slider_sets(&ctx)
                && let Ok(active) = sets.get::<rquickjs::Value>(0)
            {
                let _ = sets.set(1, active);
                if let Ok(bindings) = sets.get::<rquickjs::Value>(3) {
                    let _ = sets.set(4, bindings);
                }
            }
        });
    }

    pub(crate) fn begin_voicing_candidate(&self) -> Result<(), String> {
        // A runtime with no realm holds no voicing registry.
        if self.realm.get().is_none() {
            return Ok(());
        }
        with_ctx(self, |ctx| -> Result<(), String> {
            let sets = host_voicing_sets(&ctx).map_err(|error| error.to_string())?;
            // Direct JsRuntime embedders may evaluate before installing the
            // optional voicings compatibility surface. There is no registry
            // mirror to isolate in that configuration.
            if sets.len() < 5 {
                return Ok(());
            }
            let fork: Function = sets
                .get(3)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let select: Function = sets
                .get(4)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let candidate: rquickjs::Value = fork
                .call(())
                .map_err(|error| describe_js_error(&ctx, error))?;
            sets.set(1, candidate.clone())
                .map_err(|error| describe_js_error(&ctx, error))?;
            if let Err(error) = select.call::<_, ()>((candidate,)) {
                let primary = describe_js_error(&ctx, error);
                let mut failures = vec![primary];
                match sets.get::<rquickjs::Value>(0) {
                    Ok(active) => {
                        if let Err(restore) = select.call::<_, ()>((active.clone(),)) {
                            failures.push(format!(
                                "active-registry reselection failed: {}",
                                describe_js_error(&ctx, restore)
                            ));
                        }
                        if let Err(restore) = sets.set(1, active) {
                            failures.push(format!("candidate-root restore failed: {restore}"));
                        }
                    }
                    Err(restore) => {
                        failures.push(format!("active-registry restore failed: {restore}"));
                    }
                }
                return Err(failures.join("; "));
            }
            Ok(())
        })
    }

    pub(super) fn discard_voicing_candidate(&self) {
        if self.realm.get().is_none() {
            return;
        }
        with_ctx(self, |ctx| {
            let Ok(sets) = host_voicing_sets(&ctx) else {
                return;
            };
            if sets.len() < 5 {
                return;
            }
            let Ok(active) = sets.get::<rquickjs::Value>(0) else {
                return;
            };
            if let Ok(select) = sets.get::<Function>(4) {
                let _ = select.call::<_, ()>((active.clone(),));
            }
            let _ = sets.set(1, active);
        });
    }

    pub(super) fn commit_score_candidates(&self) -> Result<(), String> {
        // A runtime with no realm began no candidate.
        if self.realm.get().is_none() {
            return Ok(());
        }
        self.commit_score_candidates_with_hook(|| Ok(()))
    }

    /// Publish the slider target and `voicings()` registry as one host
    /// transaction. `after_voicing` is a test seam at the exact boundary
    /// between the two root writes; production passes an infallible no-op.
    pub(crate) fn commit_score_candidates_with_hook(
        &self,
        after_voicing: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut after_voicing = Some(after_voicing);
        self.commit_score_candidates_with_hook_inner(&mut || {
            after_voicing.take().map_or(Ok(()), |hook| hook())
        })
    }

    fn commit_score_candidates_with_hook_inner(
        &self,
        after_voicing: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        with_ctx(self, |ctx| -> Result<(), String> {
            let slider_sets = host_slider_sets(&ctx).map_err(|error| error.to_string())?;
            let old_sliders: rquickjs::Value = slider_sets
                .get(0)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let candidate_sliders: rquickjs::Value = slider_sets
                .get(1)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let old_bindings: rquickjs::Value = slider_sets
                .get(3)
                .map_err(|error| describe_js_error(&ctx, error))?;
            let candidate_bindings: rquickjs::Value = slider_sets
                .get(4)
                .map_err(|error| describe_js_error(&ctx, error))?;

            let voicing_sets = host_voicing_sets(&ctx).map_err(|error| error.to_string())?;
            let voicing = if voicing_sets.len() >= 5 {
                Some((
                    voicing_sets
                        .get::<rquickjs::Value>(0)
                        .map_err(|error| describe_js_error(&ctx, error))?,
                    voicing_sets
                        .get::<rquickjs::Value>(1)
                        .map_err(|error| describe_js_error(&ctx, error))?,
                    voicing_sets
                        .get::<Function>(4)
                        .map_err(|error| describe_js_error(&ctx, error))?,
                ))
            } else {
                None
            };

            let rollback = || -> Result<(), String> {
                let mut failures = Vec::new();
                if let Err(error) = slider_sets.set(0, old_sliders.clone()) {
                    failures.push(format!("slider active root: {error}"));
                }
                if let Err(error) = slider_sets.set(1, old_sliders.clone()) {
                    failures.push(format!("slider candidate root: {error}"));
                }
                for slot in [3, 4] {
                    if let Err(error) = slider_sets.set(slot, old_bindings.clone()) {
                        failures.push(format!("slider binding root {slot}: {error}"));
                    }
                }
                if let Some((old_registry, _, select)) = &voicing {
                    if let Err(error) = select.call::<_, ()>((old_registry.clone(),)) {
                        failures.push(format!(
                            "voicing registry selection: {}",
                            describe_js_error(&ctx, error)
                        ));
                    }
                    if let Err(error) = voicing_sets.set(0, old_registry.clone()) {
                        failures.push(format!("voicing active root: {error}"));
                    }
                    if let Err(error) = voicing_sets.set(1, old_registry.clone()) {
                        failures.push(format!("voicing candidate root: {error}"));
                    }
                }
                if failures.is_empty() {
                    Ok(())
                } else {
                    Err(failures.join("; "))
                }
            };
            let refuse = |primary: String| match rollback() {
                Ok(()) => Err(primary),
                Err(rollback) => Err(format!("{primary}; candidate rollback failed: {rollback}")),
            };

            if let Some((_, candidate_registry, _)) = &voicing
                && let Err(error) = voicing_sets.set(0, candidate_registry.clone())
            {
                return refuse(format!("voicing candidate publication failed: {error}"));
            }
            if let Err(error) = after_voicing() {
                return refuse(error);
            }
            if let Err(error) = slider_sets.set(0, candidate_sliders) {
                return refuse(format!("slider candidate publication failed: {error}"));
            }
            if let Err(error) = slider_sets.set(3, candidate_bindings) {
                return refuse(format!("slider binding publication failed: {error}"));
            }
            Ok(())
        })
    }

    pub(super) fn effect_policy_pending(&self) -> bool {
        self.bridge
            .get()
            .is_some_and(|bridge| bridge.effect_policy_refusal.borrow().is_some())
    }

    pub(super) fn effect_policy_message(&self) -> String {
        self.bridge
            .get()
            .and_then(|bridge| bridge.effect_policy_refusal.borrow().clone())
            .unwrap_or_else(|| "query-time host effect was refused".into())
    }

    /// Allocate a globally unique callback id.
    pub fn alloc_id(&self) -> CallbackId {
        // One allocator per runtime, shared by both wrapper families: a
        // separate counter for each would hand the same id to both, which is
        // exactly the wrong-callback invocation the identity rules prevent.
        let ids = self.callback_ids();
        let id = ids.get();
        ids.set(id + 1);
        id
    }

    /// The callback id counter, made at the first evaluation or query that
    /// bridges a callback frame.
    pub(crate) fn callback_ids(&self) -> &Rc<Cell<CallbackId>> {
        self.ids.get_or_init(Rc::default)
    }

    pub fn builder(&self) -> GraphBuilder {
        GraphBuilder::default()
    }

    pub(super) fn install(
        &self,
        slot: Slot,
        b: &GraphBuilder,
        pattern: Pattern,
    ) -> Result<usize, String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<usize, String> {
            // 1. Cells inherited from composed graphs. The new wrapper holds
            //    its own reference, so the source may be released right after.
            let mut ids: Vec<CallbackId> = Vec::new();
            let mut cells: Vec<rquickjs::Class<CallbackCell>> = Vec::new();
            for (slot, index) in &b.imports {
                let src_w = Self::wrapper_at(&ctx, *slot, *index)?;
                let bw = src_w.borrow();
                for (id, cell) in bw.ids.iter().zip(bw.cells.iter()) {
                    if !ids.contains(id) {
                        ids.push(*id);
                        cells.push(cell.clone());
                    }
                }
            }
            // 2. Evaluate this graph's own factories.
            let mut factories = Vec::with_capacity(b.sources.len());
            for (id, src) in &b.sources {
                let f = ctx
                    .eval::<Function, _>(src.as_str())
                    .map_err(|e| e.to_string())?;
                CELLS_CREATED.with(|c| c.set(c.get() + 1));
                let cell = rquickjs::Class::instance(
                    ctx.clone(),
                    CallbackCell::function(f.clone(), Some(format!("b{id}/"))),
                )
                .map_err(|e| e.to_string())?;
                ids.push(*id);
                cells.push(cell);
                factories.push(f);
            }
            let own_start = cells.len() - factories.len();

            // 3. Every id the graph can reach must have a cell. A missing one
            //    is a hard error: silently invoking the wrong callback (or
            //    none) is exactly the failure global ids exist to prevent.
            if !pattern.purity().opaque {
                for id in pattern.reachable_callbacks() {
                    if !ids.contains(id) {
                        return Err(format!(
                            "callback {id} is reachable from this graph but no cell \
                             was provided; import the wrapper that owns it"
                        ));
                    }
                }
            }

            let wrapper = rquickjs::Class::instance(
                ctx.clone(),
                PatternWrapper {
                    pattern,
                    ids,
                    cells,
                },
            )
            .map_err(|e| e.to_string())?;

            // 4. Bind each NEW callback to its own wrapper, completing the
            //    cross-heap cycle the collector must reclaim. Imported cells keep their
            //    original binding.
            {
                let own: Vec<_> = wrapper.borrow().cells[own_start..].to_vec();
                for (cell, factory) in own.iter().zip(factories.iter()) {
                    let bound: Function = factory
                        .call((wrapper.clone(),))
                        .map_err(|e| e.to_string())?;
                    cell.borrow_mut().payload = CellPayload::Function(bound);
                }
            }
            match slot {
                Slot::Active => {
                    host_active(&ctx)
                        .map_err(|error| error.to_string())?
                        .set(0, wrapper)
                        .map_err(|e| e.to_string())?;
                    // The wrapper took the place of a native graph in play.
                    self.set_native_active(None);
                    Ok(0)
                }
                Slot::Held => {
                    let arr = host_held(&ctx).map_err(|error| error.to_string())?;
                    let n = arr.len();
                    arr.set(n, wrapper).map_err(|e| e.to_string())?;
                    Ok(n)
                }
            }
        })
    }

    /// Evaluate: build a graph and make it the active one, **replacing**
    /// whatever was active before. The previous graph becomes unreachable.
    pub fn set_active(&self, b: &GraphBuilder, pattern: Pattern) -> Result<(), String> {
        // IDs are allocated by `GraphBuilder::callback` via `alloc_id`.
        // Advancing `next_id` here as well would double-count them, so
        // allocation happens in exactly one place.
        self.install(Slot::Active, b, pattern).map(|_| ())
    }

    /// Hold a graph across evaluations - `globalThis.p = s("bd")`.
    pub fn hold(&self, b: &GraphBuilder, pattern: Pattern) -> Result<usize, String> {
        self.install(Slot::Held, b, pattern)
    }

    /// Reassign a held slot - `globalThis.p = <something else>`.
    ///
    /// The previous wrapper becomes unreachable, so its cells, functions and
    /// Rust nodes are all collectable. Without this the held array is
    /// append-only, i.e. another permanent root.
    pub fn replace_held(
        &self,
        index: usize,
        b: &GraphBuilder,
        pattern: Pattern,
    ) -> Result<(), String> {
        let idx = self.install(Slot::Held, b, pattern)?;
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<(), String> {
            let arr = host_held(&ctx).map_err(|error| error.to_string())?;
            let w: rquickjs::Value = arr.get(idx).map_err(|e| e.to_string())?;
            arr.set(index, w).map_err(|e| e.to_string())?;
            // Drop the temporary tail slot the install appended.
            arr.set(idx, rquickjs::Value::new_null(ctx.clone()))
                .map_err(|e| e.to_string())
        })
    }

    /// `delete globalThis.p` - release a held graph entirely.
    pub fn release_held(&self, index: usize) -> Result<(), String> {
        let _settings = self.core_settings.bind();
        with_ctx(self, |ctx| -> Result<(), String> {
            let arr = host_held(&ctx).map_err(|error| error.to_string())?;
            arr.set(index, rquickjs::Value::new_null(ctx.clone()))
                .map_err(|e| e.to_string())
        })
    }

    pub(super) fn wrapper_at<'js>(
        ctx: &Ctx<'js>,
        slot: Slot,
        index: usize,
    ) -> Result<rquickjs::Class<'js, PatternWrapper<'js>>, String> {
        match slot {
            Slot::Active => host_active(ctx)
                .map_err(|error| error.to_string())?
                .get(0)
                .map_err(|_| ACTIVE_SLOT_EMPTY.to_string()),
            Slot::Held => {
                let arr = host_held(ctx).map_err(|error| error.to_string())?;
                arr.get(index)
                    .map_err(|_| format!("held slot {index} is empty"))
            }
        }
    }

    /// Run `f` with the active graph's callback host, bridge frame and query
    /// stack installed.
    ///
    /// `query` sets all three up around its own `query_arc_sorted`. The
    /// scheduler instead receives a bare `Pattern` and queries it on its own
    /// clock, so callback-bearing graphs need the same scope here before they
    /// can call `host_call_*`.
    ///
    /// Scope this to ONE `Scheduler::tick` query, not to a whole scheduling
    /// loop. The frame is a GC root for every cell a query-time callback
    /// creates, so a loop-wide frame retains them all for the loop's duration -
    /// linear growth in playback length, and unbounded for a watch process that
    /// never returns. `drain_due` needs none of this: it only filters the event
    /// queue. See `scheduler_callback_cells_do_not_grow_with_playback_length`.
    ///
    /// Standalone legacy calls use [`DEFAULT_QUERY_JS_BUDGET`]. If this is
    /// reached from an already-bounded query or evaluation, it inherits that
    /// exact deadline, cancellation pointer, heap flag and job ownership.
    pub fn with_active_scope<R>(&self, f: impl FnOnce() -> R) -> Result<R, QueryError> {
        let _settings = self.core_settings.bind();
        self.with_legacy_query_turn(|| self.with_active_scope_inner(f))
    }

    pub(super) fn with_active_scope_inner<R>(
        &self,
        f: impl FnOnce() -> R,
    ) -> Result<R, QueryError> {
        self.sync_host_voicing_default()?;
        // A graph of the native tier reaches no callback of a script, so no
        // wrapper owns its query.
        if self.native_active.borrow().is_some() {
            return Ok(rustel_core::with_callback_host(self, f));
        }
        let _scope = QueryScope::push_active_native(self).map_err(QueryError::Message)?;
        Ok(with_ctx(self, |_ctx| {
            let frame = BridgeFrame::new(Rc::clone(self.callback_ids()));
            let _bridge = BridgeScope::push(&frame);
            rustel_core::with_callback_host(self, f)
        }))
    }

    /// Run one impure scheduler tick under one monotonic elapsed-time QuickJS
    /// interrupt boundary and a caller-owned cancellation flag.
    ///
    /// A callback interruption is published into core's typed refusal channel
    /// before the scheduler can advance its cursor. Query-created jobs are
    /// refused and discarded rather than executed, and reentrant queries
    /// inherit the same absolute deadline.
    pub fn with_active_scope_cancellable<R>(
        &self,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
        f: impl FnOnce() -> R,
    ) -> Result<R, QueryError> {
        let _settings = self.core_settings.bind();
        self.with_bounded_query_turn(budget, cancellation, false, || {
            self.with_active_scope_inner(f)
        })
    }

    /// Whether the active graph needs [`JsRuntime::with_active_scope`] to be
    /// queried: it is not classified pure, or a pure graph can reach a
    /// compiled callback that no longer stands for its JavaScript. See
    /// [`JsRuntime::compiled_callbacks_need_host`].
    pub fn active_needs_host(&self) -> bool {
        let _settings = self.core_settings.bind();
        rustel_core::voicings::selected_default_voicings_is_host_owned()
            || self
                .active_pattern_unwrapped()
                .is_some_and(|pattern| !pattern.is_pure())
            || self.compiled_callbacks_need_host()
    }

    pub(super) fn sync_host_voicing_default(&self) -> Result<(), QueryError> {
        if !rustel_core::voicings::selected_default_voicings_is_host_owned() {
            return Ok(());
        }
        with_ctx(self, |ctx| -> Result<(), QueryError> {
            let sets =
                host_voicing_sets(&ctx).map_err(|error| QueryError::Message(error.to_string()))?;
            if sets.len() < 6 {
                return Err(QueryError::Message(
                    "object-valued voicing default has no host sync surface".into(),
                ));
            }
            let sync: Function = sets
                .get(5)
                .map_err(|error| QueryError::Message(error.to_string()))?;
            sync.call::<_, ()>(())
                .map_err(|error| QueryError::Message(describe_js_error(&ctx, error)))
        })
    }

    /// The QuickJS heap ceiling currently in force, in bytes.
    pub fn memory_limit(&self) -> usize {
        match self.bridge.get() {
            Some(bridge) => bridge.heap.limit(),
            None => self.heap_limit_init.get(),
        }
    }

    /// Bytes currently live on the QuickJS heap, as this allocator accounts
    /// them.
    pub fn heap_live(&self) -> usize {
        self.bridge.get().map_or(0, |bridge| bridge.heap.live())
    }

    /// Lower the heap ceiling. The ceiling is monotonic: it can only go down.
    pub fn set_memory_limit(&self, bytes: usize) -> Result<(), String> {
        if let Some(bridge) = self.bridge.get() {
            bridge.heap.lower_to(bytes)
        } else {
            if bytes == 0 {
                return Err("JavaScript heap memory limit must be non-zero".into());
            }
            let current = self.heap_limit_init.get();
            if bytes > current {
                return Err(format!(
                    "JavaScript heap memory limit cannot be raised from {current} to {bytes} bytes"
                ));
            }
            self.heap_limit_init.set(bytes);
            Ok(())
        }
    }

    /// `query` with an explicit hap-count budget.
    ///
    /// Public so the budget can be exercised through the REAL host at a size
    /// that costs nothing: proving the callback-array check at the 5,000,000
    /// default would mean a JavaScript callback returning five million objects.
    /// This argument does not alter the elapsed-time policy: the call still
    /// uses [`DEFAULT_QUERY_JS_BUDGET`] or inherits an enclosing boundary.
    pub fn query_with_budget(
        &self,
        slot: Slot,
        index: usize,
        begin: Fraction,
        end: Fraction,
        budget: u64,
    ) -> Result<Vec<Hap>, QueryError> {
        let previous = self.hap_budget.replace(budget);
        let out = self.query(slot, index, begin, end);
        self.hap_budget.set(previous);
        out
    }

    /// Run one outer query or scheduler tick, clearing and then translating the
    /// allocator's flag.
    ///
    /// AN OUTER BOUNDARY. Cleared once on the way in, so a refusal left by an
    /// earlier operation cannot poison this one, and translated on the way out
    /// before `queryArc`'s error handling can turn it into silence. Bounded
    /// setup/score evaluation owns this boundary too. A nested legacy query
    /// observes that owner's flag rather than clearing it; a raw public
    /// `with_deadline` still receives the legacy query's ordinary heap owner.
    pub(super) fn with_heap_boundary<R>(
        &self,
        f: impl FnOnce() -> Result<R, QueryError>,
    ) -> Result<R, QueryError> {
        if self.heap_boundary_depth.get() > 0 {
            return f();
        }
        struct HeapBoundaryGuard<'a> {
            depth: &'a Cell<usize>,
            previous: usize,
        }
        impl Drop for HeapBoundaryGuard<'_> {
            fn drop(&mut self) {
                self.depth.set(self.previous);
            }
        }
        let previous = self.heap_boundary_depth.replace(1);
        let _guard = HeapBoundaryGuard {
            depth: &self.heap_boundary_depth,
            previous,
        };
        let _ = alloc::take_heap_exhausted();
        let out = f();
        if alloc::take_heap_exhausted() {
            // Whatever else happened, an allocation was denied: report the
            // refusal rather than an empty result or a user-throw message.
            return Err(QueryError::Limit(rustel_core::QueryLimit::HostMemory));
        }
        out
    }

    /// Give a source-compatible query entry point the default finite policy
    /// without stealing an enclosing resource boundary.
    ///
    /// Three owners can already be active while `queryHeld` reenters here:
    /// another bounded query turn, bounded setup/score evaluation (which owns
    /// the heap flag and often a cancellation pointer), or the public raw
    /// `with_deadline` helper. Only a genuinely standalone call may preflight
    /// jobs and install the default two-second turn. A raw deadline has no heap
    /// owner, so it retains the legacy query's heap boundary without replacing
    /// the earlier absolute deadline.
    pub(super) fn with_legacy_query_turn<R>(
        &self,
        f: impl FnOnce() -> Result<R, QueryError>,
    ) -> Result<R, QueryError> {
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let _effect_policy = EffectPolicyScope::enter(self, EffectPolicy::NONE);
        let _effect_query = EffectQueryScope::enter(self);
        let out = if self.query_turn_depth.get() > 0
            || self.heap_boundary_depth.get() > 0
            || self.bridge().cancel_flag.get().is_some()
        {
            f()
        } else if self.bridge().deadline.get().is_some() {
            self.with_heap_boundary(f)
        } else {
            self.with_bounded_query_turn(
                DEFAULT_QUERY_JS_BUDGET,
                &DEFAULT_QUERY_CANCELLATION,
                true,
                f,
            )
        };
        let policy = effect_policy_owner.newly_raised_policy();
        match out {
            Err(QueryError::Limit(
                rustel_core::QueryLimit::JsCpuDeadline { .. }
                | rustel_core::QueryLimit::QueryDeadline { .. },
            )) if policy.is_some() => Err(QueryError::Policy(
                policy.expect("checked host-effect policy refusal"),
            )),
            Err(QueryError::Limit(limit)) => Err(QueryError::Limit(limit)),
            _ if policy.is_some() => Err(QueryError::Policy(
                policy.expect("checked host-effect policy refusal"),
            )),
            out => out,
        }
    }

    /// Own the resource state for one OUTER synchronous query turn.
    ///
    /// `queryHeld` can reenter [`Self::query`] from inside a JavaScript
    /// callback. Such nested queries inherit this boundary: they must not
    /// clear the outer heap flag, replace its cancellation pointer, reset its
    /// deadline, or discard a job the outer callback just queued. Only depth
    /// zero performs preflight and cleanup.
    fn begin_bounded_query_turn<'flag>(
        &self,
        budget: std::time::Duration,
        cancellation: &'flag std::sync::atomic::AtomicBool,
    ) -> Result<(u64, QueryTurnGuard<'_, 'flag>), QueryError> {
        // A stale job has no attributable query owner. Always discard it, but
        // preserve caller cancellation as the dominant public reason.
        let stale_jobs = self.discard_jobs();
        if cancellation.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled));
        }
        let millis = budget.as_millis().min(u128::from(u64::MAX)) as u64;
        if budget.is_zero() {
            return Err(QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                millis,
            }));
        }
        if stale_jobs > 0 {
            return Err(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs));
        }
        let bridge = self.bridge();
        let previous_depth = self.query_turn_depth.replace(1);
        let previous_millis = self.query_limit_millis.replace(Some(millis));
        let previous_cancel = bridge
            .cancel_flag
            .replace(Some(cancellation as *const std::sync::atomic::AtomicBool));
        bridge.cancelled.set(false);
        let print_calls = bridge.print_calls.get();
        // Clear once for the whole turn. Heap classification happens in
        // `finish_bounded_query_turn`, after cancellation/deadline latches are
        // known; otherwise the generic heap wrapper can overwrite a scheduler's
        // structurally published Cancelled/JsCpuDeadline refusal with HostMemory.
        let _ = alloc::take_heap_exhausted();
        Ok((
            millis,
            QueryTurnGuard {
                rt: self,
                previous_depth,
                previous_millis,
                previous_cancel,
                print_calls,
                _cancellation: cancellation,
            },
        ))
    }

    fn finish_bounded_query_turn(
        &self,
        millis: u64,
        translate_latched: bool,
        effect_policy: Option<String>,
    ) -> Option<QueryError> {
        let heap_exhausted = alloc::take_heap_exhausted();
        // Every JS host entry publishes these reasons structurally before the
        // core query returns. These outer checks translate the same LATCHED
        // reason for direct callers; they deliberately do not inspect the
        // current clock or cancellation flag after `f`, which could
        // retroactively reject an already-committed scheduler tick.
        let jobs = self.discard_jobs();
        let bridge = self.bridge();
        if !translate_latched {
            // Scheduler ticks carry the structural refusal in `TickStatus` and
            // retain their typed reason. Let Session distinguish Stop's
            // established partial-success semantics from resource failure.
            // Direct queries have no such status value and translate below.
            if bridge.cancelled.get() || self.was_interrupted() {
                return None;
            }
            if heap_exhausted {
                return Some(QueryError::Limit(rustel_core::QueryLimit::HostMemory));
            }
            if effect_policy.is_some() && jobs > 0 {
                return Some(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs));
            }
            return effect_policy.map(QueryError::Policy);
        }
        if bridge.cancelled.get() {
            Some(QueryError::Limit(rustel_core::QueryLimit::Cancelled))
        } else if self.was_interrupted() {
            Some(QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                millis,
            }))
        } else if heap_exhausted {
            Some(QueryError::Limit(rustel_core::QueryLimit::HostMemory))
        } else if jobs > 0 {
            Some(QueryError::Limit(rustel_core::QueryLimit::JsPendingJobs))
        } else {
            effect_policy.map(QueryError::Policy)
        }
    }

    pub(super) fn with_bounded_query_turn<R>(
        &self,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
        translate_latched: bool,
        f: impl FnOnce() -> Result<R, QueryError>,
    ) -> Result<R, QueryError> {
        if self.query_turn_depth.get() > 0 {
            return f();
        }

        // Join the explicit operation tree. This query clears the latch only
        // when it is genuinely top-level; inside raw/prebake/score evaluation
        // it can report a policy but cannot consume it.
        let effect_policy_owner = EffectPolicyOwner::enter(self);
        let _effect_policy = EffectPolicyScope::enter(self, EffectPolicy::NONE);
        let _effect_query = EffectQueryScope::enter(self);

        let (millis, _turn) = self.begin_bounded_query_turn(budget, cancellation)?;

        let out = self.with_deadline(budget, || rustel_core::with_cancellation(cancellation, f));
        let effect_policy = effect_policy_owner.newly_raised_policy();
        if let Some(error) =
            self.finish_bounded_query_turn(millis, translate_latched, effect_policy)
        {
            Err(error)
        } else {
            out
        }
    }

    /// Query a rooted graph through the source-compatible finite policy.
    ///
    /// A standalone call uses [`DEFAULT_QUERY_JS_BUDGET`]. Reentrant calls
    /// inherit an enclosing query/setup/score boundary instead of resetting
    /// its absolute deadline, cancellation pointer, heap latch or job owner.
    pub fn query(
        &self,
        slot: Slot,
        index: usize,
        begin: Fraction,
        end: Fraction,
    ) -> Result<Vec<Hap>, QueryError> {
        let _settings = self.core_settings.bind();
        self.with_legacy_query_turn(|| self.query_inner(slot, index, begin, end, &[]))
    }

    /// Query under one monotonic elapsed-time QuickJS interrupt boundary and a
    /// caller-owned cancellation flag.
    ///
    /// This interrupts JavaScript callbacks and JavaScript getters reached
    /// while their returned values are materialised. It is not process CPU-time
    /// accounting or a total-query bound: pure Rust pattern work and arbitrary
    /// Rust-side container traversal are outside that claim.
    pub fn query_cancellable(
        &self,
        slot: Slot,
        index: usize,
        begin: Fraction,
        end: Fraction,
        budget: std::time::Duration,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<Hap>, QueryError> {
        self.query_cancellable_with_hap_budget(
            slot,
            index,
            begin,
            end,
            &[],
            budget,
            self.hap_budget.get(),
            cancellation,
        )
    }

    pub(super) fn set_native_active(&self, pattern: Option<Pattern>) {
        let query_class = pattern
            .as_ref()
            .map_or(0, |p| p.query_static_class_for(Some(&self.core_settings)));
        self.native_active_query_class.set(query_class);
        *self.native_active.borrow_mut() = pattern;
    }

    pub(super) fn set_query_threw(&self, threw: Option<String>) {
        self.query_threw_some.set(threw.is_some());
        *self.query_threw.borrow_mut() = threw;
    }

    /// [`Self::query_cancellable`] of a native graph. The graph reaches no
    /// callback of a script, so the turn holds what bounds native work,
    /// the deadline and the cancellation flag, and none of the state of a
    /// script turn: no job, no heap latch and no effect policy.
    #[allow(clippy::too_many_arguments)]
    fn query_native(
        &self,
        pattern: &Pattern,
        query_class: u8,
        begin: Fraction,
        end: Fraction,
        controls: &[(&str, f64)],
        budget: std::time::Duration,
        hap_budget: u64,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<Hap>, QueryError> {
        // The refusals of a bounded turn before it starts.
        if cancellation.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(QueryError::Limit(rustel_core::QueryLimit::Cancelled));
        }
        if budget.is_zero() {
            return Err(QueryError::Limit(rustel_core::QueryLimit::JsCpuDeadline {
                millis: 0,
            }));
        }
        if let Some(bridge) = self.bridge.get() {
            bridge.cancelled.set(false);
            bridge.interrupted.set(false);
        }
        let state = query_state(begin, end, controls);
        let outcome = if query_class == 3 {
            let _rt = self.core_settings.bind_runtime_ptr_fast();
            pattern.query_native_independent_sorted_bounded(
                &state,
                hap_budget,
                budget,
                cancellation,
            )?
        } else if query_class == 2
            && let Some(_fast_settings) = self.core_settings.bind_default_query_fast()
        {
            pattern.query_native_independent_sorted_bounded(
                &state,
                hap_budget,
                budget,
                cancellation,
            )?
        } else if query_class == 1
            && let Some(_fast_settings) = self.core_settings.bind_default_query_fast()
        {
            rustel_core::with_callback_host(self, || {
                pattern.query_native_data_checked_sorted_bounded(
                    &state,
                    hap_budget,
                    budget,
                    cancellation,
                )
            })?
        } else {
            let _settings = self.core_settings.bind();
            // A stack reports a lane that threw through the logger of
            // the runtime.
            rustel_core::with_callback_host(self, || {
                pattern.query_native_general_sorted_bounded(
                    &state,
                    hap_budget,
                    budget,
                    cancellation,
                )
            })?
        };
        match outcome {
            rustel_core::QueryArcOutcome::Haps(haps) => {
                if self.query_threw_some.get() {
                    self.set_query_threw(None);
                }
                Ok(haps)
            }
            rustel_core::QueryArcOutcome::Thrown(message) => {
                self.set_query_threw(Some(message));
                Ok(Vec::new())
            }
        }
    }

    /// Cancellable query with a caller-specific hap cap and the scheduler
    /// controls the query carries, such as `_cps`. The previous cap is
    /// restored so unrelated queries retain the runtime default.
    #[allow(clippy::too_many_arguments)] // Mirrors query_cancellable plus the caller's hap cap.
    pub fn query_cancellable_with_hap_budget(
        &self,
        slot: Slot,
        index: usize,
        begin: Fraction,
        end: Fraction,
        controls: &[(&str, f64)],
        budget: std::time::Duration,
        hap_budget: u64,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<Hap>, QueryError> {
        if matches!(slot, Slot::Active)
            && self.query_turn_depth.get() == 0
            && self.heap_boundary_depth.get() == 0
            && !self.core_settings.has_host_owned_voicings_fast()
        {
            let active = self.native_active.borrow();
            if let Some(pattern) = active.as_ref() {
                return self.query_native(
                    pattern,
                    self.native_active_query_class.get(),
                    begin,
                    end,
                    controls,
                    budget,
                    hap_budget,
                    cancellation,
                );
            }
        }
        let previous = self.hap_budget.replace(hap_budget);
        let _settings = self.core_settings.bind();
        let out = self.with_bounded_query_turn(budget, cancellation, true, || {
            self.query_inner(slot, index, begin, end, controls)
        });
        self.hap_budget.set(previous);
        out
    }

    pub(super) fn query_inner(
        &self,
        slot: Slot,
        index: usize,
        begin: Fraction,
        end: Fraction,
        controls: &[(&str, f64)],
    ) -> Result<Vec<Hap>, QueryError> {
        self.sync_host_voicing_default()?;
        let state = query_state(begin, end, controls);
        if matches!(slot, Slot::Active) {
            // The handle of the native graph in play, so the cell is free
            // while the query runs. Such a graph reaches no callback of a
            // script, so no wrapper owns its query.
            let held = self.native_active.borrow().clone();
            if let Some(pattern) = held {
                return rustel_core::with_callback_host(self, || {
                    self.query_sorted_recording_throw(&pattern, &state)
                })
                .map_err(QueryError::from);
            }
            if self.realm.get().is_none() {
                return Err(QueryError::Message(ACTIVE_SLOT_EMPTY.into()));
            }
            // Reading the slot runs no score code.
            let native = with_ctx_running_no_script(self, |ctx| -> Option<Pattern> {
                let value: rquickjs::Value = host_active(&ctx).ok()?.get(0).ok()?;
                let wrapper = rquickjs::Class::<NativePatternWrapper>::from_value(&value).ok()?;
                let pattern = wrapper.borrow().pattern.clone();
                Some(pattern)
            });
            if let Some(pattern) = native {
                // The native host surface builds graphs with no callback
                // cells, but not all of them are CLASSIFIED pure: a combinator
                // that consumes a pattern transformer is conservatively impure
                // in `register()`'s general path, because the argument values
                // are only known at query time. Asserting purity here would
                // reject `s("bd").every("<2 3>", rev)`, which is native
                // throughout. Query classified-pure graphs on the fast path,
                // and give the rest a host so a callback that did appear would
                // resolve rather than panic. A pure graph that can reach a
                // stale compiled callback is one of the rest.
                if pattern.is_pure() && !self.compiled_callbacks_need_host() {
                    // Typed: a refused query must not reach the caller as an
                    // empty result. See `Pattern::try_query_arc_sorted`.
                    // Pure graphs can still report contained semantic errors
                    // from stacked children through the runtime's logger.
                    return rustel_core::with_callback_host(self, || {
                        self.query_sorted_recording_throw(&pattern, &state)
                    })
                    .map_err(QueryError::from);
                }
                // Impure: the graph may reach a JS callback, so the wrapper
                // that OWNS the cells must be on the query stack while it runs,
                // and a callback host must be installed. Pushing is what makes
                // reentrancy work - a callback can query another pattern,
                // stacking a second wrapper over this one.
                let _scope = QueryScope::push_active_native(self)?;
                // A patterned transformer resolves at QUERY time and can build
                // new cells then. They belong to this query only, so the frame
                // is torn down with it rather than accumulating across queries.
                return with_ctx(self, |_ctx| {
                    let frame = BridgeFrame::new(Rc::clone(self.callback_ids()));
                    let _bridge = BridgeScope::push(&frame);
                    rustel_core::with_callback_host(self, || {
                        self.query_sorted_recording_throw(&pattern, &state)
                    })
                })
                .map_err(QueryError::from);
            }
        }
        let pattern = with_ctx(self, |ctx| -> Result<Pattern, String> {
            let w = Self::wrapper_at(&ctx, slot, index)?;
            let p = w.borrow().pattern.clone();
            Ok(p)
        })?;
        let _scope = QueryScope::push(self, slot, index)?;
        let haps = with_ctx(self, |_ctx| {
            let frame = BridgeFrame::new(Rc::clone(self.callback_ids()));
            let _bridge = BridgeScope::push(&frame);
            rustel_core::with_callback_host(self, || {
                self.query_sorted_recording_throw(&pattern, &state)
            })
        })
        .map_err(QueryError::from)?;
        Ok(haps)
    }

    /// The notes of the lanes of the active score that do not play: its
    /// muted lanes and the lanes a solo drops. Each note has the lane tag
    /// and the plugin bindings it has when it plays. A host builds the plugin
    /// copies of these notes before they play. Empty when no plugin call ran
    /// in the evaluation of the score, or when the evaluation had no time
    /// left for the shadow. `budget`, `hap_budget` and `cancellation` bound
    /// the query as in [`Self::query_cancellable_with_hap_budget`]. The
    /// console lines of the query go, and a throw in it is in no report.
    pub fn query_shadow(
        &self,
        begin: Fraction,
        end: Fraction,
        budget: std::time::Duration,
        hap_budget: u64,
        cancellation: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<Hap>, QueryError> {
        let _settings = self.core_settings.bind();
        let threw = self.take_query_throw();
        let previous = self.hap_budget.replace(hap_budget);
        let haps = self.with_logs_dropped(|| {
            self.with_bounded_query_turn(budget, cancellation, true, || {
                self.query_shadow_inner(begin, end)
            })
        });
        self.hap_budget.set(previous);
        self.set_query_threw(threw);
        let _ = rustel_core::take_query_contained_throw();
        let _ = rustel_core::take_query_callback_failure();
        haps
    }

    fn query_shadow_inner(&self, begin: Fraction, end: Fraction) -> Result<Vec<Hap>, QueryError> {
        self.sync_host_voicing_default()?;
        // A graph of the native tier has no shadow, and a runtime with no
        // realm has no wrapper.
        if self.native_active.borrow().is_some() || self.realm.get().is_none() {
            return Ok(Vec::new());
        }
        with_ctx(self, |ctx| -> Result<Vec<Hap>, QueryError> {
            let active: rquickjs::Value = host_active(&ctx)
                .map_err(|error| QueryError::Message(error.to_string()))?
                .get(0)
                .map_err(|error| QueryError::Message(error.to_string()))?;
            let shadow = rquickjs::Class::<NativePatternWrapper>::from_value(&active)
                .ok()
                .and_then(|wrapper| wrapper.borrow().shadow.clone());
            let Some(shadow) = shadow else {
                return Ok(Vec::new());
            };
            let pattern = shadow.borrow().pattern.clone();
            // The shadow owns the callbacks of its lanes.
            let _scope = WrapperQueryScope::push(&ctx, shadow)
                .map_err(|error| QueryError::Message(error.to_string()))?;
            let frame = BridgeFrame::new(Rc::clone(self.callback_ids()));
            let _bridge = BridgeScope::push(&frame);
            rustel_core::with_callback_host(self, || {
                self.query_sorted_recording_throw(&pattern, &query_state(begin, end, &[]))
            })
            .map_err(QueryError::from)
        })
    }

    /// Preserve a thrown error for the report while returning an empty window.
    /// Store the outcome after the query so an outer query replaces any nested
    /// query's outcome.
    fn query_sorted_recording_throw(
        &self,
        pattern: &Pattern,
        state: &State,
    ) -> Result<Vec<Hap>, rustel_core::QueryLimit> {
        let outcome = pattern.query_arc_outcome_sorted_with_budget(state, self.hap_budget.get())?;
        let threw = match &outcome {
            rustel_core::QueryArcOutcome::Thrown(message) => Some(message.clone()),
            rustel_core::QueryArcOutcome::Haps(_) => None,
        };
        self.set_query_threw(threw);
        match outcome {
            rustel_core::QueryArcOutcome::Haps(haps) => Ok(haps),
            rustel_core::QueryArcOutcome::Thrown(_) => Ok(Vec::new()),
        }
    }

    /// Take the last host query's error so the next report cannot reuse it.
    pub fn take_query_throw(&self) -> Option<String> {
        if !self.query_threw_some.replace(false) {
            return None;
        }
        self.query_threw.borrow_mut().take()
    }
}
