use super::*;
use std::mem;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// The runtime
// ---------------------------------------------------------------------------

/// The QuickJS heap ceiling.
///
/// The hap budget bounds what Rust converts. It cannot bound what JavaScript
/// allocated before returning, because the array already exists by then. A
/// callback doing `Array.from({length: 1e9})` takes that memory inside QuickJS
/// with nothing on the Rust side able to intervene.
///
/// The allocator installed at runtime construction enforces this: an allocation
/// past the ceiling fails, and QuickJS raises an ordinary JavaScript error
/// rather than aborting. The refusal is deterministic and catchable, and the
/// process stays alive.
///
/// 512 MiB leaves ample room for ordinary scores while refusing pathological
/// allocations before a desktop begins swapping.
///
/// A browser tab has its own heap ceiling and behavior; this limit applies to
/// the embedded runtime only.
pub const DEFAULT_JS_MEMORY_LIMIT: usize = 512 * 1024 * 1024;

/// The C stack QuickJS may spend before it refuses a call.
///
/// QuickJS records one stack pointer, in `JS_NewRuntime`, and refuses any call
/// made more than this far below it. rquickjs re-records that pointer only
/// under its `parallel` feature, which this build does not enable, so the mark
/// stays where the runtime was constructed and every native `query_node` frame
/// beneath the query boundary is charged against the budget. An unoptimised
/// `query_node` frame is about 49 KiB, so QuickJS's own 1 MiB default refused
/// the callback of a score only five ordinary layers deep with `RangeError:
/// Maximum call stack size exceeded`, and the outer boundary turned that into
/// silence. Nothing had re-entered anything: one callback, called once.
///
/// The size is the largest rquickjs passes on: it turns any limit above
/// `RQUICKJS_MAX_STACK_BYTES` into 0, which switches the check off, and then
/// a recursive score overflows the thread and aborts the process. A release
/// `query_node` frame is far smaller than a debug one, so the graph depth that
/// `MAX_PATTERN_DEPTH` admits still reaches its callbacks there.
///
/// This is a budget, not a guarantee: QuickJS refuses a call once it is this
/// far below the anchor, so a thread whose real stack is SMALLER overflows for
/// real before the refusal can fire. Every thread that builds a runtime and
/// then queries must therefore have more stack than this. `rustel-runtime`
/// spawns those threads with `QUERY_WORKER_STACK_BYTES` and asserts the
/// relation at compile time.
pub const MAX_JS_STACK_BYTES: usize = RQUICKJS_MAX_STACK_BYTES;

/// The largest stack limit `rquickjs::Runtime::set_max_stack_size` keeps.
const RQUICKJS_MAX_STACK_BYTES: usize = 1 << 24;

/// What a query of the active slot answers when no score is in play.
pub(super) const ACTIVE_SLOT_EMPTY: &str = "active slot is empty";

pub(super) const MAX_SCORE_SAMPLE_EFFECTS: usize = 64;
pub(super) const MAX_SCORE_SAMPLE_EFFECT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_PRELOAD_EFFECTS: usize = 256;
pub(super) const MAX_PRELOAD_EFFECT_BYTES: usize = 256 * 1024;
pub(super) const MAX_BUFFERED_LOGS: usize = 1024;

/// Maximum number of QuickJS jobs one setup turn may execute.
///
/// The CPU deadline bounds time spent inside JavaScript, but a program can
/// enqueue an unbounded sequence of individually cheap microtasks. Counting
/// engine jobs gives that queue churn its own deterministic bound. The limit
/// is deliberately about runnable QuickJS work; it does not claim support for
/// promises whose progress depends on host I/O.
pub const MAX_PREBAKE_JOBS: usize = 16_384;

/// Default elapsed-time ceiling for synchronous JavaScript reached through
/// the source-compatible query entry points.
///
/// Callers that need a different finite policy should use the corresponding
/// cancellable API. Pure Rust traversal and sorting are not covered by this
/// QuickJS interrupt deadline.
pub const DEFAULT_QUERY_JS_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) static DEFAULT_QUERY_CANCELLATION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// One score/setup `samples(map, base?)` call: the map as JSON, and the base
/// URL when the source gave one.
pub type SamplesEffects = Vec<(String, Option<String>)>;

/// One score/setup `aliasBank(...)` call: a JSON string (URL/source) or a JSON
/// object mapping canonical bank names to one alias or an array of aliases.
pub type BankAliasEffects = Vec<String>;

/// Host callback installed by `rustel-runtime` so `getDuration(s, n?)` and
/// `getDur(s, n?)` can resolve a sample's duration in seconds against the
/// live `SampleLibrary`, including any `samples()` / `aliasBank()` calls staged
/// earlier in the same evaluation.
pub type SampleDurationLookup =
    dyn Fn(&str, usize, &[(String, Option<String>)], &[String]) -> Result<f64, String>;

/// Preset header metadata returned to JavaScript by `loadSoundfont(url)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundfontPresetInfo {
    pub name: String,
    pub preset: u16,
    pub bank: u16,
}

/// Decoded custom SoundFont 2 (`.sf2`) descriptor returned by `loadSoundfont(url)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedSoundfont {
    pub id: String,
    pub presets: Vec<SoundfontPresetInfo>,
}

/// Host callback installed by `rustel-runtime` so `loadSoundfont(url)` can
/// fetch, validate against `ScoreSampleAccess`, decode `.sf2` bytes, and
/// install playable preset zones into the live `SampleLibrary`.
pub type SoundfontLoader = dyn Fn(&str) -> Result<LoadedSoundfont, String>;

/// An orchestra requested during score or setup evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CsoundSource {
    Code(String),
    Url(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EffectPolicy(u16);

impl EffectPolicy {
    pub(super) const NONE: Self = Self(0);
    pub(super) const SAMPLES: u16 = 1 << 0;
    pub(super) const PRELOAD: u16 = 1 << 1;
    pub(super) const TEMPO: u16 = 1 << 2;
    pub(super) const MIDI_INPUT: u16 = 1 << 3;
    /// Opening a visuals window and recording what it draws. Score-only: a
    /// setup file runs before there is anything to look at, and a query-time
    /// callback must not be able to move a window on another screen.
    #[cfg(feature = "hydra")]
    pub(super) const HYDRA: u16 = 1 << 4;
    pub(super) const GAMEPAD: u16 = 1 << 5;
    pub(super) const CSOUND: u16 = 1 << 6;
    pub(super) const THEME: u16 = 1 << 7;
    #[cfg(feature = "supercollider")]
    pub(super) const SUPERCOLLIDER: u16 = 1 << 8;
    #[cfg(not(feature = "supercollider"))]
    const SUPERCOLLIDER: u16 = 0;
    pub(super) const WEBSOCKET: u16 = 1 << 9;
    pub(super) const SOUNDFONT: u16 = 1 << 10;
    #[cfg(feature = "hydra")]
    const HYDRA_BIT: u16 = Self::HYDRA;
    #[cfg(not(feature = "hydra"))]
    const HYDRA_BIT: u16 = 0;
    /// Marks the policy of text from a shared session, so a refusal says why.
    const SHARED_MARK: u16 = 1 << 15;
    const SETUP_BITS: u16 =
        Self::SAMPLES | Self::PRELOAD | Self::CSOUND | Self::SUPERCOLLIDER | Self::SOUNDFONT;
    const SCORE_BITS: u16 = Self::SAMPLES
        | Self::PRELOAD
        | Self::TEMPO
        | Self::MIDI_INPUT
        | Self::GAMEPAD
        | Self::CSOUND
        | Self::THEME
        | Self::HYDRA_BIT
        | Self::SUPERCOLLIDER
        | Self::WEBSOCKET
        | Self::SOUNDFONT;
    pub(super) const SETUP: Self = Self(Self::SETUP_BITS);
    pub(super) const SCORE: Self = Self(Self::SCORE_BITS);
    /// A score from a shared session, which anyone in it can write: it
    /// makes sound and sets its own tempo, and every other effect refuses.
    pub(super) const SHARED: Self =
        Self(Self::SAMPLES | Self::PRELOAD | Self::TEMPO | Self::SHARED_MARK);

    pub(super) fn allows(self, effect: u16) -> bool {
        self.0 & effect != 0
    }

    /// The message of a refused effect: `scope` names where the effect may
    /// run, and a shared score hears why it may not run at all.
    pub(super) fn refusal(self, scope: &'static str) -> &'static str {
        if self.allows(Self::SHARED_MARK) {
            crate::surface::effects::SHARED_SCORE_POLICY
        } else {
            scope
        }
    }
}

/// The MIDI input bus and the handle state that goes with it. One cell holds
/// both, so no reader sees a bus without its handles.
pub(super) struct MidiInput {
    pub(super) bus: Arc<rustel_core::midi_in::InputBus>,
    /// Stable handle state. The query path reads the handle map only and never
    /// takes the bus's generation lock.
    pub(super) handles: Rc<RefCell<MidiInputHandles>>,
}

#[derive(Default)]
pub(super) struct MidiInputHandles {
    /// Never reuse a JavaScript-visible handle. Old closures may remain rooted
    /// across an evaluation even after their input is no longer active.
    pub(super) next_handle: u64,
    pub(super) ports: BTreeMap<u64, Arc<rustel_core::midi_in::InputPort>>,
    /// Complete selector -> handle set of the last committed score.
    pub(super) active: BTreeMap<String, u64>,
    /// Handles allocated by successful JavaScript evaluation but not yet
    /// committed by Session.
    pub(super) provisional: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MidiInputBinding {
    pub(super) selector: String,
    pub(super) handle: u64,
}

pub(super) struct MidiInputCandidate {
    pub(super) bindings: Vec<MidiInputBinding>,
    pub(super) provisional_handles: Vec<u64>,
    pub(super) handles: std::rc::Weak<RefCell<MidiInputHandles>>,
    pub(super) resolved: bool,
}

/// Runtime policy for a callback-IR candidate whose original JavaScript
/// callable is still retained as the compatibility fallback.
///
/// The mode applies when a callback is bridged, so it must be set before the
/// score that creates the callback is evaluated. Each call still reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PatternTransformIrMode {
    /// Compile a proven candidate to a native program that stands for the
    /// callback, including inside pure graphs.
    #[default]
    Auto,
    /// Bridge every callback as the original QuickJS callback, for
    /// same-machine comparisons.
    Compatibility,
    /// Keep every callback impure, execute both paths on each call, require
    /// the same construction, and return the compatibility result.
    DualRun,
}

/// Producer-side evidence that the callback-IR tier actually ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PatternTransformIrStats {
    pub calls: u64,
    pub native_executions: u64,
    pub compatibility_executions: u64,
    pub dual_runs: u64,
    pub mismatches: u64,
    /// Callbacks bridged with a native program.
    pub lowered: u64,
    /// Calls that ran the JavaScript callback because the program no longer
    /// stood for it.
    pub stale: u64,
}

/// Callback-IR policy, evidence and soundness state, shared by the runtime
/// and the host roots of its realm.
pub(crate) struct CallbackIr {
    pub(crate) mode: Cell<PatternTransformIrMode>,
    pub(crate) stats: Cell<PatternTransformIrStats>,
    /// What texts and host writers have closed. See [`LoweringGate`].
    pub(crate) gate: RefCell<LoweringGate>,
    /// Recognition outcomes by callback source text.
    pub(crate) cache: RefCell<PatternTransformIrCache>,
    /// Whether `setStringParser(...)` currently holds a truthy parser.
    pub(crate) string_parser_active: Cell<bool>,
}

impl CallbackIr {
    pub(super) fn new() -> Self {
        Self {
            mode: Cell::new(PatternTransformIrMode::Auto),
            stats: Cell::new(PatternTransformIrStats::default()),
            gate: RefCell::new(LoweringGate::default()),
            cache: RefCell::new(PatternTransformIrCache::default()),
            string_parser_active: Cell::new(false),
        }
    }

    /// Count one event in the stats.
    pub(crate) fn count(&self, update: impl FnOnce(&mut PatternTransformIrStats)) {
        let mut stats = self.stats.get();
        update(&mut stats);
        self.stats.set(stats);
    }
}

impl Default for MidiInputCandidate {
    fn default() -> Self {
        Self {
            bindings: Vec::new(),
            provisional_handles: Vec::new(),
            handles: std::rc::Weak::new(),
            resolved: false,
        }
    }
}

impl std::fmt::Debug for MidiInputCandidate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MidiInputCandidate")
            .field("bindings", &self.bindings)
            .field("provisional_handles", &self.provisional_handles)
            .field("resolved", &self.resolved)
            .finish_non_exhaustive()
    }
}

impl PartialEq for MidiInputCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.bindings == other.bindings
            && self.provisional_handles == other.provisional_handles
            && self.resolved == other.resolved
    }
}

impl Drop for MidiInputCandidate {
    fn drop(&mut self) {
        if self.resolved || self.provisional_handles.is_empty() {
            return;
        }
        let Some(handles) = self.handles.upgrade() else {
            return;
        };
        let mut handles = handles.borrow_mut();
        for handle in &self.provisional_handles {
            handles.provisional.remove(handle);
            if !handles.active.values().any(|active| active == handle) {
                handles.ports.remove(handle);
            }
        }
    }
}

/// Shared `Rc` state bridged into QuickJS closures and interrupt handlers.
/// Allocated lazily on first JavaScript use so native-only sessions pay zero
/// heap overhead for script-engine state.
pub(crate) struct JsBridge {
    /// The cycle that `getTime()` returns. See [`JsRuntime::set_cycle_time`].
    pub(crate) cycle_time: Rc<Cell<f64>>,
    /// The tempo that `getCps()` returns when the evaluation in progress has
    /// set none. See [`JsRuntime::set_cps`].
    pub(crate) cps: Rc<Cell<f64>>,
    /// The `print()` calls of the score in evaluation: the N of its
    /// `print(line:N)` labels. Each score counts from 1.
    pub(crate) print_calls: Rc<Cell<u32>>,
    pub(super) effect_transaction: Rc<RefCell<EffectTransaction>>,
    /// Which host effects the current operation permits.
    pub(super) effect_policy: Rc<Cell<EffectPolicy>>,
    /// Live bytes and the ceiling, shared with the allocator enforcing them.
    pub(super) heap: Rc<alloc::HeapBudget>,
    /// Shared with the interrupt handler. `Some(deadline)` while an evaluation
    /// is running under a CPU budget; `None` when unbounded.
    pub(super) deadline: Rc<Cell<Option<std::time::Instant>>>,
    /// Set once the deadline fires, so the caller can tell an interrupted
    /// evaluation from a normal error.
    pub(super) interrupted: Rc<Cell<bool>>,
    /// Atomic cancellation flag borrowed only while a bounded evaluation is
    /// running.
    pub(super) cancel_flag: Rc<Cell<Option<*const std::sync::atomic::AtomicBool>>>,
    /// Distinguishes caller cancellation from expiry of the elapsed-time
    /// interrupt deadline.
    pub(super) cancelled: Rc<Cell<bool>>,
    /// Structural host-policy refusal raised by any effect callback.
    pub(super) effect_policy_refusal: Rc<RefCell<Option<String>>>,
    /// Nesting depth of the outer operation that owns `effect_policy_refusal`.
    pub(super) effect_policy_owner_depth: Rc<Cell<usize>>,
    /// Optional host callback for `getDuration(s, n?)` / `getDur(s, n?)`.
    pub(super) sample_duration_lookup: Rc<RefCell<Option<Rc<SampleDurationLookup>>>>,
    /// Optional host callback for `loadSoundfont(url)`.
    pub(super) soundfont_loader: Rc<RefCell<Option<Rc<SoundfontLoader>>>>,
}

pub struct JsRuntime {
    /// The script engine, from the first use that needs it. The first field,
    /// so it goes before the state that its values hold.
    pub(super) realm: OnceCell<Realm>,
    /// Native module settings paired with this QuickJS realm.
    pub(super) core_settings: rustel_core::settings::RuntimeSettings,
    /// Cached plain `runtime_settings` extras handle shared by exported native
    /// patterns so repeated evaluations avoid allocating a fresh `PatternExtras`.
    pub(super) plain_settings_extras: OnceCell<rustel_core::PatternSharedExtras>,
    /// The single per-runtime callback id allocator, shared by
    /// `GraphBuilder::callback` and the host's bridge. Made at the first
    /// callback a runtime bridges.
    pub(super) ids: OnceCell<Rc<Cell<CallbackId>>>,
    /// Buffered console lines, made at the first writer: a runtime whose
    /// score never logs holds none.
    pub(super) logs: OnceCell<Rc<RefCell<Vec<String>>>>,
    /// Whether a query error a stack contains stays out of `logs`; see
    /// [`JsRuntime::with_contained_query_errors_unlogged`].
    pub(super) contained_query_errors_unlogged: Cell<bool>,
    /// Lazy `Rc` cells shared with QuickJS closures once the script engine starts.
    pub(crate) bridge: OnceCell<JsBridge>,
    /// Inline seeds mirrored into [`JsBridge`] when it is first created.
    pub(super) cycle_time_init: Cell<f64>,
    pub(super) cps_init: Cell<f64>,
    pub(super) heap_limit_init: Cell<usize>,
    pub(super) effect_policy_init: Cell<EffectPolicy>,
    /// Whether the scores evaluated now come from a shared session: see
    /// [`JsRuntime::set_shared_score`].
    pub(super) shared_score: Cell<bool>,
    pub(super) loaded_imports: OnceCell<LoadedImports>,
    /// The names of score imports. See [`JsRuntime::show_imports`].
    pub(super) import_surface: RefCell<ImportSurface>,
    pub(super) timeline_state: OnceCell<rustel_core::TimelineState>,
    /// MIDI inputs this Session's scores have named, and their live values.
    pub(super) midi_in: OnceCell<MidiInput>,
    #[cfg(feature = "hydra")]
    pub(super) hydra_chains: OnceCell<std::rc::Rc<RefCell<crate::install::HydraChains>>>,
    /// Haps one query may produce. Configurable so the limit can be tested
    /// through the real host without provoking it at full scale.
    pub(super) hap_budget: Cell<u64>,
    /// The last host query's thrown error. Queries still return an empty
    /// window; reports consume this message through `take_query_throw`.
    pub(super) query_threw: RefCell<Option<String>>,
    /// Mirrors `query_threw.borrow().is_some()` so clean queries skip borrowing
    /// `query_threw`.
    pub(super) query_threw_some: Cell<bool>,
    /// Callback-IR selection is resolved at the owning runtime rather than in
    /// a pattern hot loop. Made at the first use.
    pub(super) callback_ir: OnceCell<Rc<CallbackIr>>,
    /// Whether a score the native tier proves skips JavaScript. On by
    /// default. See [`JsRuntime::set_native_tier`].
    pub(super) native_tier: Cell<bool>,
    /// Whether the last score evaluated by the score evaluator ran on the
    /// native tier.
    pub(super) evaluated_natively: Cell<bool>,
    /// Whether the semantic surface and the voicing globals are installed.
    pub(super) bindings_installed: Cell<bool>,
    pub(super) voicings_installed: Cell<bool>,
    /// Compatibility stand-in names installed onto this realm because no native
    /// binding claimed them.
    pub(crate) compat_standins: RefCell<HashSet<&'static str>>,
    /// Surface descriptors captured before a prebake runs, dropped on finish
    /// or cancel so the prebake reports only the names it added or updated.
    pub(super) pending_surface_capture: RefCell<Option<import_surface::SavedSurface>>,
    /// Depth of the bounded synchronous query turn currently using this
    /// runtime.
    pub(super) query_turn_depth: Cell<usize>,
    /// Depth of any host query scope.
    pub(super) effect_query_depth: Cell<usize>,
    /// Depth of the generic QuickJS heap-refusal boundary.
    pub(super) heap_boundary_depth: Cell<usize>,
    /// Stable public millisecond value reported for a query-turn deadline
    /// refusal.
    pub(super) query_limit_millis: Cell<Option<u64>>,
    /// What the last native build of a score kept for the next one. See
    /// [`native::Memo`].
    native_memo: RefCell<native::Memo>,
    /// Pre-allocated shared source handle for an in-flight native evaluation so
    /// the lane table and the native memo share one `Arc<str>`.
    pending_source: RefCell<Option<Arc<str>>>,
    /// The byte of the text of the last score that the native tier left to
    /// JavaScript where it stopped, when it knows. See
    /// [`JsRuntime::native_left`].
    native_left: Cell<Option<u32>>,
    /// The graph of the native tier that an evaluation staged. No wrapper
    /// holds a native graph: it has no callback cell, no shadow and no state
    /// of a script, so the realm has no part in it.
    pub(super) native_staged: RefCell<Option<Pattern>>,
    /// The graph of the native tier in play. While it is `Some`, the active
    /// root of the realm holds no wrapper: one score is in play.
    pub(super) native_active: RefCell<Option<Pattern>>,
    /// Cached static query class for [`Self::native_active`], avoiding
    /// per-window tree scans:
    /// - `0`: general (binds `RuntimeSettings` and callback host)
    /// - `1`: pure error-free default-settings safe (lock-free fast scope when default)
    /// - `2`: fully settings-independent (zero settings bind)
    pub(super) native_active_query_class: Cell<u8>,
    /// The graph of the native tier that was in play at the last snapshot.
    /// While it is `Some`, `last_good_active` is `None`.
    pub(super) native_last_good: RefCell<Option<Pattern>>,
    /// Last successfully installed active wrapper. A live replacement that
    /// evaluates but then fails its query probe restores this exact wrapper
    /// so the sounding score keeps its Sidecar and callback roots.
    pub(super) last_good_active: RefCell<Option<rquickjs::Persistent<rquickjs::Value<'static>>>>,
    /// The timeline offsets of the last good score, from the first
    /// evaluation after its snapshot. A score that does not go in play
    /// gives them back: see [`JsRuntime::restore_last_good_active`].
    pub(super) last_good_timeline: RefCell<Option<BTreeMap<String, Fraction>>>,
    /// The host's pointer that `mousex` and `mousey` read, if it has one.
    pub(super) pointer: Option<rustel_core::host_value::Pointer>,
    /// Shared slot for the host's WebSocket provider behind `websocket(url)`.
    pub(super) websocket_bus:
        OnceCell<Arc<std::sync::RwLock<Option<rustel_core::host_value::WebSocketBus>>>>,
    /// Whether score JavaScript may have run since the last check for a
    /// native panic it caught. See [`JsRuntime::raise_caught_native_panic`].
    pub(super) script_may_have_run: Cell<bool>,
    /// Whether score evaluations tag each lane's haps with its lane id.
    /// Off by default so ordinary playback and exports pay zero overhead.
    pub(super) lane_tagging: Cell<bool>,
    /// Seed for [`JsBridge::sample_duration_lookup`] installed before QuickJS starts.
    pub(super) sample_duration_lookup_init: RefCell<Option<Rc<SampleDurationLookup>>>,
    /// Seed for [`JsBridge::soundfont_loader`] installed before QuickJS starts.
    pub(super) soundfont_loader_init: RefCell<Option<Rc<SoundfontLoader>>>,
}

/// Effects staged by a successful Session-owned JavaScript score or setup.
///
/// They are deliberately separate from the transpiler output: the caller must
/// apply them only after the owning operation succeeds. Score effects cross
/// the same commit boundary as the graph generation; setup effects cross the
/// complete setup-turn boundary.
#[derive(Debug, Default, PartialEq)]
pub struct ScoreEffects {
    pub cps: Option<f64>,
    pub samples: SamplesEffects,
    pub bank_aliases: BankAliasEffects,
    pub preload: Vec<String>,
    /// Static theme name requested by top-level `theme("...")` or `.theme("...")`.
    pub theme: Option<String>,
    /// Orchestra requests in score order, applied before Csound events play.
    pub csound: Vec<CsoundSource>,
    /// Inline SuperCollider source blocks in score order, compiled before SC SynthDef events play.
    #[cfg(feature = "supercollider")]
    pub supercollider: Vec<String>,
    /// The plugin name of each plugin call the score ran, one time each, in
    /// call order. A name in a comment, or in a branch that does not run,
    /// is not here. The host loads these plugins before a note asks.
    pub plugins: Vec<String>,
    /// Start the host's gamepad poller only if this score is committed.
    pub gamepad: bool,
    pub(super) midi_inputs: MidiInputCandidate,
    /// What this score asked a visuals window to draw.
    ///
    /// `None` means the score never mentioned Hydra; `Some` with no windows
    /// means it called `clearHydra()`. Both close whatever is open - the
    /// distinction is kept because only the second is something the score
    /// said on purpose.
    ///
    /// Boxed because a score with visuals is the exception, and an unboxed
    /// candidate makes every `ScoreEffects` - one per evaluation, on the
    /// producer thread - carry its bulk whether or not it has one.
    #[cfg(feature = "hydra")]
    pub hydra: Option<Box<crate::install::HydraCandidate>>,
}

impl ScoreEffects {
    pub(super) fn is_empty(&self) -> bool {
        #[cfg(feature = "hydra")]
        if self.hydra.is_some() {
            return false;
        }
        self.cps.is_none()
            && self.samples.is_empty()
            && self.bank_aliases.is_empty()
            && self.preload.is_empty()
            && self.theme.is_none()
            && self.csound.is_empty()
            && {
                #[cfg(feature = "supercollider")]
                {
                    self.supercollider.is_empty()
                }
                #[cfg(not(feature = "supercollider"))]
                {
                    true
                }
            }
            && !self.gamepad
            && self.midi_inputs.bindings.is_empty()
    }
}

/// RAII ownership for one host-effect-policy operation tree.
///
/// The outermost owner clears stale state on entry and exit. Nested owners may
/// inspect the same latch but cannot consume it, so a `queryHeld` result being
/// swallowed by JavaScript cannot launder a policy failure from its enclosing
/// raw/prebake/score evaluation.
pub(super) struct EffectPolicyOwner {
    depth: std::rc::Rc<Cell<usize>>,
    refusal: std::rc::Rc<RefCell<Option<String>>>,
    previous_depth: usize,
    policy_pending_on_entry: bool,
}

impl EffectPolicyOwner {
    pub(super) fn enter(runtime: &JsRuntime) -> Self {
        let bridge = runtime.bridge();
        let previous_depth = bridge.effect_policy_owner_depth.get();
        if previous_depth == 0 {
            bridge.effect_policy_refusal.borrow_mut().take();
        }
        let policy_pending_on_entry = bridge.effect_policy_refusal.borrow().is_some();
        bridge
            .effect_policy_owner_depth
            .set(previous_depth.saturating_add(1));
        Self {
            depth: bridge.effect_policy_owner_depth.clone(),
            refusal: bridge.effect_policy_refusal.clone(),
            previous_depth,
            policy_pending_on_entry,
        }
    }

    pub(super) fn policy(&self) -> Option<String> {
        self.refusal.borrow().clone()
    }

    pub(super) fn newly_raised_policy(&self) -> Option<String> {
        (!self.policy_pending_on_entry)
            .then(|| self.policy())
            .flatten()
    }
}

impl Drop for EffectPolicyOwner {
    fn drop(&mut self) {
        self.depth.set(self.previous_depth);
        if self.previous_depth == 0 {
            self.refusal.borrow_mut().take();
        }
    }
}

/// The effects of the evaluation in progress. The effects take their heap
/// room at the first write, so an evaluation that stages nothing allocates
/// none and the cell of an idle runtime stays small.
#[derive(Default)]
pub(crate) enum EffectTransaction {
    /// No evaluation owns the cell.
    #[default]
    Closed,
    /// An evaluation owns the cell and has written nothing.
    Open,
    Written(Box<ScoreEffects>),
}

impl EffectTransaction {
    pub(super) fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    pub(super) fn begin(&mut self) {
        *self = Self::Open;
    }

    /// The effects to write to, none outside a transaction.
    pub(crate) fn effects_mut(&mut self) -> Option<&mut ScoreEffects> {
        if matches!(self, Self::Open) {
            *self = Self::Written(Box::default());
        }
        match self {
            Self::Written(effects) => Some(effects),
            Self::Closed | Self::Open => None,
        }
    }

    /// The effects written so far. None before the first write, which is
    /// the same as the default effects.
    pub(crate) fn written(&self) -> Option<&ScoreEffects> {
        match self {
            Self::Written(effects) => Some(effects),
            Self::Closed | Self::Open => None,
        }
    }

    /// Closes the transaction and gives its effects. None when it was not
    /// open.
    pub(super) fn finish(&mut self) -> Option<ScoreEffects> {
        match mem::take(self) {
            Self::Closed => None,
            Self::Open => Some(ScoreEffects::default()),
            Self::Written(effects) => Some(*effects),
        }
    }

    /// Closes the transaction and drops what it holds.
    pub(super) fn abort(&mut self) {
        *self = Self::Closed;
    }
}

/// One fallible evaluation's private effect accumulator.
///
/// Dropping the owner always discards the accumulator. `finish` is the only
/// path that moves it to Session, after evaluation and policy validation have
/// both succeeded.
pub(super) struct EffectTransactionOwner {
    transaction: Rc<RefCell<EffectTransaction>>,
    policy: Rc<Cell<EffectPolicy>>,
    previous_policy: EffectPolicy,
}

impl EffectTransactionOwner {
    pub(super) fn enter(runtime: &JsRuntime, policy: EffectPolicy) -> Result<Self, QueryError> {
        let bridge = runtime.bridge();
        if runtime.effect_query_depth.get() > 0 {
            let message = "JavaScript effect transactions cannot begin during a pattern query";
            let mut refusal = bridge.effect_policy_refusal.borrow_mut();
            if refusal.is_none() {
                *refusal = Some(message.to_string());
            }
            return Err(QueryError::Policy(message.to_string()));
        }
        if bridge.effect_transaction.borrow().is_open() {
            let message = "nested JavaScript effect transactions are not supported";
            let mut refusal = bridge.effect_policy_refusal.borrow_mut();
            if refusal.is_none() {
                *refusal = Some(message.to_string());
            }
            return Err(QueryError::Policy(message.to_string()));
        }
        bridge.effect_transaction.borrow_mut().begin();
        let previous_policy = bridge.effect_policy.replace(policy);
        Ok(Self {
            transaction: bridge.effect_transaction.clone(),
            policy: bridge.effect_policy.clone(),
            previous_policy,
        })
    }

    pub(super) fn finish(self) -> ScoreEffects {
        self.transaction
            .borrow_mut()
            .finish()
            .expect("effect transaction owner lost its accumulator")
    }
}

impl Drop for EffectTransactionOwner {
    fn drop(&mut self) {
        self.transaction.borrow_mut().abort();
        self.policy.set(self.previous_policy);
    }
}

/// Temporarily narrow host effects without changing transaction ownership.
/// Query-time callbacks use this inside score/setup operations so they cannot
/// append work to the evaluation that happened to query them.
pub(super) struct EffectPolicyScope {
    policy: Rc<Cell<EffectPolicy>>,
    previous: EffectPolicy,
}

pub(super) struct EffectQueryScope<'a> {
    depth: &'a Cell<usize>,
    previous: usize,
}

impl EffectQueryScope<'_> {
    pub(super) fn enter(runtime: &JsRuntime) -> EffectQueryScope<'_> {
        let previous = runtime.effect_query_depth.get();
        runtime.effect_query_depth.set(previous.saturating_add(1));
        EffectQueryScope {
            depth: &runtime.effect_query_depth,
            previous,
        }
    }
}

impl Drop for EffectQueryScope<'_> {
    fn drop(&mut self) {
        self.depth.set(self.previous);
    }
}

impl EffectPolicyScope {
    pub(super) fn enter(runtime: &JsRuntime, policy: EffectPolicy) -> Self {
        let bridge = runtime.bridge();
        Self::enter_state(
            &EffectBoundaryState {
                policy: bridge.effect_policy.clone(),
                refusal: bridge.effect_policy_refusal.clone(),
            },
            policy,
        )
    }

    pub(super) fn enter_state(state: &EffectBoundaryState, policy: EffectPolicy) -> Self {
        let previous = state.policy.replace(policy);
        Self {
            policy: state.policy.clone(),
            previous,
        }
    }
}

impl Drop for EffectPolicyScope {
    fn drop(&mut self) {
        self.policy.set(self.previous);
    }
}

/// A graph under construction: its pattern plus the callback sources it owns.
///
/// Sources are compiled into cells only when the graph is **installed**, so
/// nothing is rooted before it has an owner.
#[derive(Default)]
pub struct GraphBuilder {
    /// `(global id, factory source)` for callbacks created by this graph.
    sources: Vec<(CallbackId, String)>,
    /// Wrappers whose cells this graph also needs, because it composes
    /// patterns that were built earlier.
    imports: Vec<(Slot, usize)>,
}

impl GraphBuilder {
    /// Import every cell owned by an existing wrapper.
    ///
    /// Required whenever this graph composes a pattern built by an earlier
    /// evaluation: the new wrapper must independently keep those callbacks
    /// alive, because the source wrapper may be released immediately after.
    pub fn import(&mut self, slot: Slot, index: usize) -> &mut Self {
        self.imports.push((slot, index));
        self
    }

    /// Register a callback **factory**, returning its opaque id.
    ///
    /// The source must evaluate to `(self) => <the callback>`, and is invoked
    /// with the graph's own `PatternWrapper` once that exists. This is how a
    /// user closure comes to capture the pattern it belongs to - the shape that
    /// forms the cross-heap cycle:
    ///
    /// ```text
    /// wrapper -> cell -> closure -> wrapper
    /// ```
    ///
    /// Registering a plain function instead would form no cycle, so it would
    /// not exercise cross-heap ownership.
    /// Ids come from the runtime and are globally unique, so a composed graph
    /// can never confuse two callbacks.
    pub fn callback(&mut self, rt: &JsRuntime, factory_src: &str) -> CallbackId {
        let id = rt.alloc_id();
        self.sources.push((id, factory_src.to_string()));
        id
    }
}

/// Why a host query failed.
///
/// Typed rather than a `String`: a resource refusal and an evaluation error
/// need different exit codes and different advice, and deciding between them by
/// matching message text is a contract nothing checks. `Session` used to do
/// exactly that.
#[derive(Debug, Clone)]
pub enum QueryError {
    /// A limit refused the work.
    Limit(rustel_core::QueryLimit),
    /// A native host policy refused JavaScript that is valid score code but
    /// cannot be applied safely in this execution context.
    ///
    /// Kept distinct from `Message`: Session may try its Mini compatibility
    /// fallback after an ordinary JavaScript/source error, but must never turn
    /// a refused side effect into a different successfully-installed score.
    Policy(String),
    /// Anything else - a missing slot, a JS exception, a broken wrapper.
    Message(String),
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit(limit) => write!(f, "{limit}"),
            Self::Policy(message) => write!(f, "{message}"),
            Self::Message(message) => write!(f, "{message}"),
        }
    }
}

impl From<String> for QueryError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<rustel_core::QueryLimit> for QueryError {
    fn from(limit: rustel_core::QueryLimit) -> Self {
        Self::Limit(limit)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Slot {
    Active,
    Held,
}

/// RAII scope for the query stack.
///
/// Pushes the wrapper being queried and pops on drop - including on unwind, so
/// a callback that throws cannot leave a wrapper rooted. Nesting is why this is
/// a stack: a join queries an inner pattern while an outer query is live, and a
/// single slot would let the inner one clobber the outer's callback table.
pub(super) struct QueryScope<'a> {
    rt: &'a JsRuntime,
}

/// Push one concrete wrapper while JavaScript calls its `.query(state)` method.
///
/// The wrapper may be a prebake-held pattern rather than the active graph. Its
/// callback sidecar is therefore the only correct table for the nested native
/// query.
pub(super) struct WrapperQueryScope<'js> {
    stack: rquickjs::Array<'js>,
}

impl<'js> WrapperQueryScope<'js> {
    pub(super) fn push(
        ctx: &Ctx<'js>,
        wrapper: rquickjs::Class<'js, NativePatternWrapper<'js>>,
    ) -> rquickjs::Result<Self> {
        let stack = host_stack(ctx)?;
        stack.set(stack.len(), wrapper)?;
        Ok(Self { stack })
    }
}

impl Drop for WrapperQueryScope<'_> {
    fn drop(&mut self) {
        let len = self.stack.len();
        if len > 0 {
            let _ = self.stack.set(
                len - 1,
                rquickjs::Value::new_undefined(self.stack.ctx().clone()),
            );
            let _ = self.stack.as_object().set("length", len - 1);
        }
    }
}

impl<'a> QueryScope<'a> {
    /// Push the active native wrapper, whose sidecar owns the callbacks a
    /// host-built graph can reach.
    pub(super) fn push_active_native(rt: &'a JsRuntime) -> Result<Self, String> {
        with_ctx(rt, |ctx| -> Result<(), String> {
            let active: rquickjs::Value = host_active(&ctx)
                .map_err(|error| error.to_string())?
                .get(0)
                .map_err(|error| error.to_string())?;
            let stack = host_stack(&ctx).map_err(|e| e.to_string())?;
            let n = stack.len();
            stack.set(n, active).map_err(|e| e.to_string())
        })?;
        Ok(QueryScope { rt })
    }

    pub(super) fn push(rt: &'a JsRuntime, slot: Slot, index: usize) -> Result<Self, String> {
        with_ctx(rt, |ctx| -> Result<(), String> {
            let w = JsRuntime::wrapper_at(&ctx, slot, index)?;
            let stack = host_stack(&ctx).map_err(|e| e.to_string())?;
            let n = stack.len();
            stack.set(n, w).map_err(|e| e.to_string())
        })?;
        Ok(QueryScope { rt })
    }
}

impl Drop for QueryScope<'_> {
    fn drop(&mut self) {
        with_ctx(self.rt, |ctx| {
            if let Ok(stack) = host_stack(&ctx) {
                let n = stack.len();
                if n > 0 {
                    // Pop WITHOUT evaluating JavaScript.
                    //
                    // Calling `(a) => { a.length-- }` through `ctx.eval` is
                    // unsafe here: after the evaluation deadline fires, the
                    // interrupt handler rejects further JavaScript execution
                    // and the stack would not unwind. Cleanup must not require
                    // JavaScript execution.
                    //
                    // Clearing the slot first drops the wrapper reference even
                    // if the length assignment is refused.
                    let _ = stack.set(n - 1, rquickjs::Value::new_undefined(ctx.clone()));
                    let _ = stack.as_object().set("length", n - 1);
                }
            }
        });
    }
}

mod api;
mod callback_host;
mod callback_query;
mod evaluation;
mod import_surface;
mod imports;
mod inspection;
mod lowering_gate;
mod native;
mod realm;
mod teardown;

pub(crate) use lowering_gate::{LoweringDependencies, LoweringGate};

pub use import_surface::ImportScope;
use import_surface::ImportSurface;
pub(crate) use realm::Realm;

#[cfg(test)]
mod caught_panic_tests {
    use super::*;

    fn runtime_with_panicking_native() -> JsRuntime {
        let runtime = JsRuntime::new().expect("runtime");
        with_ctx(&runtime, |ctx| {
            let boom = rquickjs::Function::new(ctx.clone(), || -> i32 { panic!("native boom") })
                .expect("native function");
            ctx.globals().set("boom", boom).expect("global");
        });
        runtime
    }

    #[test]
    fn a_native_panic_caught_by_score_javascript_is_raised_again() {
        let runtime = runtime_with_panicking_native();
        runtime
            .eval("try { boom(); } catch (error) {}")
            .expect("the score caught the panic as an exception");
        let raised = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.raise_caught_native_panic();
        }))
        .expect_err("the caught panic is raised again");
        assert_eq!(raised.downcast_ref::<&str>(), Some(&"native boom"));
    }
}
