//! Headless Session: evaluate → query → schedule generations.
//!
//! Score evaluation and replacement live in `session/evaluation.rs`; finite
//! playback and offline rendering live in `session/playback.rs`. The wait of
//! a live edit for its plugin copies, and the look at the plugin copies of
//! the cycles ahead, live in `session/plugin_wait.rs`. This module owns the
//! shared state. Live scheduling lives in `session/scheduling.rs`.

mod assets;
mod diagnostics;
mod installation;
mod live_numbers;
mod origin;
mod output;
mod query;
mod scheduling;

mod evaluation;
mod playback;
mod recovery;

pub use recovery::{catch_score_panic, panic_is_contained};

#[cfg(any(test, feature = "test-support"))]
pub use recovery::SessionPanicPoint;

#[cfg(feature = "device-audio")]
pub(crate) mod confirmation;
#[cfg(feature = "device-audio")]
mod handover;
#[cfg(all(feature = "vst", feature = "device-audio"))]
mod plugin_wait;
#[cfg(all(feature = "vst", feature = "device-audio"))]
pub use plugin_wait::{PLUGIN_WAIT, SEAM_WAIT};

use std::cell::OnceCell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
#[cfg(feature = "vst")]
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::time::Instant;

use rustel_audio::TakeoverCut;
use rustel_core::host_value::{HeldKeys, Pointer};
use rustel_core::settings::RuntimeSettings;
use rustel_core::{Hap, Pattern, QueryArcOutcome, ScheduleHook, ScheduleHookKind, State, TimeSpan};
use rustel_fraction::Fraction;
use rustel_jsruntime::{JsRuntime, ScoreEffects, Slot};
use rustel_scheduler::{Clock, Scheduler, Transport, VirtualClock};
use rustel_transpiler::{Language, TranspileOptions};

use crate::hap_json::{
    BenchMetrics, OnsetEventJson, PlayReport, QueryReport, RenderReport, ValueJson, fraction_label,
    haps_to_json,
};
#[cfg(feature = "mqtt")]
use crate::mqtt_bridge::ScoreMqttAccess;
#[cfg(feature = "osc")]
use crate::osc_bridge::ScoreOscAccess;
#[cfg(any(feature = "device-audio", test))]
use crate::producer::{ProducerPhase, ProducerTurnRecord};
use crate::render::{RenderFormat, write_onset_dump_until, write_silent_wav};
use crate::samples::ScoreSampleAccess;
use crate::score_import::ScoreImportAccess;
use crate::websocket::ScoreWebSocketAccess;

pub use origin::ScoreOrigin;
pub const DEFAULT_CPS: f64 = 0.5;
/// The scheduling horizon a fresh session keeps ahead of the clock, in seconds.
pub const DEFAULT_HORIZON: f64 = 0.5;
pub(crate) const DEFAULT_SAMPLE_RATE: u32 = 48_000;
const DEFAULT_CHANNELS: u16 = 2;
const SCORE_CPU_BUDGET: Duration = Duration::from_secs(2);
const PREBAKE_CPU_BUDGET: Duration = Duration::from_secs(2);
/// Maximum elapsed time before QuickJS is interrupted in one top-level query
/// or scheduler tick. This is deliberately separate from score construction:
/// query-time callbacks run later, while the producer fills its scheduling
/// horizon. It is not process CPU-time accounting or a total-query bound.
const QUERY_JS_CPU_BUDGET: Duration = Duration::from_secs(2);

/// How many cycles a replacement whose first window refused every onset is
/// looked through for anything it plays before it is refused: enough for a
/// bank or sound that alternates by cycle, as `<a b c d>` does, to come
/// round to one that is loaded.
#[cfg(feature = "device-audio")]
const REPLACEMENT_LOOK_AHEAD_CYCLES: i128 = 4;

/// What a replacement's look-ahead found in the cycles ahead of its refused
/// first window. When several apply the priority is: an invalid control
/// refuses the whole replacement even beside a rendered sibling, exactly as
/// one in the first window does; then a rendered onset publishes; then a
/// sample still on its way waits.
#[cfg(feature = "device-audio")]
enum ReplacementLookAhead {
    /// An onset rendered: the replacement can play and is published.
    Renders,
    /// Nothing rendered yet, but a sample that is still loading would. The
    /// replacement is refused as retryable and the last audible score
    /// keeps playing. Publishing now would latch silence if the fetch
    /// never completes.
    Loading(String),
    /// An invalid control waits ahead. After a refused first window it
    /// refuses the whole replacement, as the same voice in the first
    /// window would. After an empty first window it refuses only when
    /// nothing else renders (`rendered` is false).
    InvalidControl { message: String, rendered: bool },
    /// Onsets wait ahead, and every one of them is refused: the last
    /// refusal says why.
    Refused(String),
    /// No onset ahead, or the query gave no answer.
    Nothing,
}

/// Keep live callback-bearing queries small enough to complete atomically
/// inside the replacement-prefill deadline. Further horizon cover is filled
/// by subsequent producer turns.
const MAX_LIVE_IMPURE_QUERY_SPAN_CYCLES: f64 = 1.0;
/// Extra future music retained for callback-bearing scores whose ordinary
/// horizon already queries whole cycles. This absorbs one cycle-cost outlier
/// without changing the query windows seen by patterns.
#[cfg(feature = "device-audio")]
const LIVE_IMPURE_BURST_RESERVE_CYCLES: f64 = 1.0;
/// Bound the reserve in wall time so a low-tempo score or large device margin
/// cannot turn producer resilience into seconds of retained event traffic.
#[cfg(feature = "device-audio")]
const LIVE_IMPURE_BURST_RESERVE_MAX: Duration = Duration::from_millis(500);
/// Leave part of each cycle for event conversion, ring transfer and ordinary
/// producer scheduling instead of letting pattern work consume all of it.
const LIVE_REPLACEMENT_QUERY_COMPUTE_SHARE: f64 = 0.75;
/// Immediate replacements keep the old generation audible for at least this
/// long while the accepted candidate fills its first scheduling runway. A
/// measured-heavy candidate grows from this floor with its bounded one-cycle
/// query budget; see [`Session::live_replacement_takeover_headroom`]. A
/// quantised launch keeps this floor past its clock read too, so a host
/// that fires a launch before its line counts it in its head-room.
#[cfg(any(feature = "device-audio", test))]
pub const LIVE_REPLACEMENT_MIN_HEADROOM: Duration = Duration::from_millis(80);
/// Smallest elapsed-time slice offered to a live impure scheduler query.
/// Smaller tokens are dominated by ordinary scheduling jitter, so a steady
/// producer that cannot afford this much fails closed before entering JS.
pub(crate) const MIN_LIVE_QUERY_JS_BUDGET: Duration = Duration::from_millis(25);

/// Set in the onset id of every preview trace - a hap read ahead for the
/// painters, never queued to the audio - so it can never collide with the
/// scheduler's dense counter, which starts at zero.
pub const PREVIEW_ONSET_ID_FLAG: u64 = 1 << 63;
/// The document of a snippet preview with no set under it, and of the
/// silence that opens the output while nothing plays. A document is the key
/// a caller gives a score text, as the scene id in Studio. This document
/// never goes to rest: a preview is no scene of the set, so the session
/// keeps none of its lanes for a later play.
pub const PREVIEW_DOCUMENT: u64 = u64::MAX;

/// The JavaScript a preview query may run. It runs on the engine thread
/// between producer steps, so a callback-bearing score gets the live
/// floor, never the inspection ceiling; over budget, the preview is
/// simply skipped this time.
const PREVIEW_QUERY_JS_BUDGET: Duration = MIN_LIVE_QUERY_JS_BUDGET;
/// Query budget when the live scheduling horizon has run out.
/// With no queued horizon left to protect, allow more than the steady-state
/// floor so a dense score can finish a window and resume playback.
pub(crate) const LIVE_QUERY_RECOVERY_BUDGET: Duration = Duration::from_millis(250);
#[cfg(feature = "device-audio")]
const LIVE_RELOAD_SHIELD_MAX_EXTRA: Duration = Duration::from_millis(2250);
static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
/// Do not execute a stable watched setup under a token deadline so small that
/// ordinary scheduling jitter turns valid code into a committed rejection.
/// Below this floor the exact file identity remains Pending and retryable.
const MIN_LIVE_PREBAKE_CPU_BUDGET: Duration = Duration::from_millis(25);
const MAX_PENDING_SESSION_DIAGNOSTICS: usize = 64;
/// The time between 2 looks at the plugin copies a start or an edit waits
/// for. Each look asks the plugin host for each copy.
#[cfg(feature = "vst")]
const PLUGIN_LOOK_EVERY: Duration = Duration::from_millis(20);
#[cfg(feature = "midi")]
const MAX_MIDI_INTENTS_PER_PASS: usize = 256;
#[cfg(feature = "midi")]
const MAX_MIDI_MESSAGES_PER_PASS: usize = 4_096;
#[cfg(feature = "midi")]
const MAX_MIDI_RETAINED_BYTES_PER_PASS: usize = 256 * 1_024;
#[cfg(feature = "midi")]
const MAX_MIDI_ROUTE_ATTEMPTS_PER_PASS: usize = 1_024;
#[cfg(feature = "osc")]
const MAX_OSC_INTENTS_PER_PASS: usize = 256;
#[cfg(feature = "osc")]
const MAX_OSC_BYTES_PER_PASS: usize = 256 * 1024;
#[cfg(feature = "osc")]
const MAX_OSC_ROUTE_ATTEMPTS_PER_PASS: usize = 1_024;
#[cfg(feature = "mqtt")]
const MAX_MQTT_INTENTS_PER_PASS: usize = 256;
#[cfg(feature = "mqtt")]
const MAX_MQTT_BYTES_PER_PASS: usize = 256 * 1024;
#[cfg(feature = "mqtt")]
const MAX_MQTT_ROUTE_ATTEMPTS_PER_PASS: usize = 1_024;
#[cfg(feature = "serial")]
const MAX_SERIAL_INTENTS_PER_PASS: usize = 256;
#[cfg(feature = "serial")]
const MAX_SERIAL_BYTES_PER_PASS: usize = 256 * 1024;
#[cfg(feature = "serial")]
const MAX_SERIAL_ROUTE_ATTEMPTS_PER_PASS: usize = 1_024;

#[cfg(feature = "osc")]
#[derive(Clone, Debug, Eq, PartialEq)]
enum ReportedOscRefusal {
    Destination(std::net::SocketAddr),
    InvalidDestination { host: String, port: u16 },
    OversizedHost,
}

#[cfg(feature = "osc")]
fn osc_refusal_key(host: &str, port: u16) -> ReportedOscRefusal {
    if host.len() > rustel_osc::MAX_OSC_HOST_BYTES {
        ReportedOscRefusal::OversizedHost
    } else if let Ok(destination) = rustel_osc::parse_osc_destination(host, port) {
        let ip = match destination.ip() {
            std::net::IpAddr::V6(ip) => ip
                .to_ipv4_mapped()
                .map(std::net::IpAddr::V4)
                .unwrap_or(std::net::IpAddr::V6(ip)),
            std::net::IpAddr::V4(ip) => std::net::IpAddr::V4(ip),
        };
        ReportedOscRefusal::Destination(std::net::SocketAddr::new(ip, destination.port()))
    } else {
        ReportedOscRefusal::InvalidDestination {
            host: host.to_owned(),
            port,
        }
    }
}

/// Presentation-neutral notice produced while a Session keeps running.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionDiagnostic {
    pub kind: String,
    pub message: String,
    pub recoverable: bool,
}

/// What evaluated a score.
///
/// A score of patterns, controls, functions, arrows and lanes needs no
/// JavaScript: the session builds its graph with no script engine. Any
/// other score runs in the script engine, which costs more time and
/// memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreEngine {
    /// The session built the score with no script engine.
    Native,
    /// The script engine ran the score. `line` is the line of the score,
    /// counted from 1, where the native route stopped, when it is known:
    /// the line holds a form or a call that only JavaScript has.
    Script { line: Option<usize> },
}

impl ScoreEngine {
    /// Name used in reports and JSON events: `"native"` or `"script"`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Script { .. } => "script",
        }
    }

    /// The 1-based line that needed the script engine, when known.
    pub const fn script_line(self) -> Option<usize> {
        match self {
            Self::Native => None,
            Self::Script { line } => line,
        }
    }
}

/// The kind of a refusal when the library has not finished loading the
/// sound.
///
/// Distinct from `voice-refused`, where the score asks for something this
/// engine cannot play. A surface matches on this kind, not on the message
/// text, so it can show a decode in progress as waiting and not as an error.
pub const SAMPLE_LOADING_DIAGNOSTIC: &str = "sample-loading";
/// The kind of a voice resolver notice: part of a voice was skipped or
/// substituted and the rest still plays. The message is one sentence for
/// people; direct logging prints the notice's JSON record instead.
pub const VOICE_NOTICE_DIAGNOSTIC: &str = "voice-notice";
/// The kind of a plugin line: a note plays with no plugin or with one value
/// less, or the plugin thread has a problem. The set plays on. A text goes
/// out one time for each evaluation.
pub const PLUGIN_DIAGNOSTIC: &str = "plugin";
/// The kind a still-loading refusal carries when its notes wait rather than
/// being skipped: a rewind's first window held whole until its samples are
/// in, or a sample just ahead that an unpublished update waits for. An edit
/// that waits for its plugin copies gives one line of this kind too: see
/// `Session::reload_live`.
pub const SAMPLE_AWAITED_DIAGNOSTIC: &str = "sample-awaited";
/// What a watched score evaluation gets when the horizon is already spent.
///
/// The floor below protects a horizon that still exists; once it is gone,
/// refusing an evaluation only guarantees the next one is refused too, and the
/// artist is left typing into a set that has stopped listening.
#[cfg(any(feature = "device-audio", test))]
const LIVE_SCORE_RECOVERY_BUDGET: Duration = Duration::from_millis(400);
/// The same floor applies to watched score JavaScript: below it, retaining the
/// stable file identity for a later attempt is safer than running ordinary
/// construction code under a deadline dominated by scheduling jitter.
#[cfg(any(feature = "device-audio", test))]
const MIN_LIVE_SCORE_CPU_BUDGET: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LivePrebakeAttempt {
    Applied,
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(any(feature = "device-audio", test))]
pub(crate) enum LiveScoreAttempt {
    Applied(u64),
    Deferred,
    /// The edit waits for its plugin copies: see [`Session::reload_live`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    Waiting,
}

/// What a live reload did: see [`Session::reload_live`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(all(feature = "vst", feature = "device-audio"))]
pub enum LiveReload {
    /// The score is in play, with this generation.
    Installed(u64),
    /// A plugin copy of the edit is not ready. The score in play plays on,
    /// and the session holds the text of the edit.
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(feature = "device-audio")]
pub(crate) enum RollbackAttempt {
    Applied,
    Deferred,
    Unavailable,
}

#[cfg(feature = "device-audio")]
pub(crate) struct LiveAudioBatch {
    /// In onset order. The target frames can be out of order: a voice can
    /// be aimed before its onset, as a stretched one is.
    pub(crate) events: Vec<rustel_audio::AudioEvent>,
    /// Immutable decoded payload selected for each converted prefill onset.
    /// Empty for steady turns, which do not create confirmation windows.
    pub(crate) sample_identities: Vec<Option<u64>>,
    /// Disjoint dispositions of this finite scheduling pass. These describe
    /// conversion/accepted external intent, not callback or external delivery.
    pub(crate) dispositions: confirmation::WindowDispositions,
    /// End of the actually queried/drained time span, not a requested horizon
    /// that an atomic query may only have filled in part.
    pub(crate) queried_through_frame: u64,
    /// A caught query exception is not evidence of intentional silence.
    pub(crate) query_threw: bool,
    /// A fresh query, converted audio, or accepted external output can finish
    /// prefill. An empty transfer from an unchanged full horizon cannot.
    pub(crate) prefill_progress: bool,
    /// Starts immediately after Scheduler accepted the tick, before draining,
    /// JSON/audio conversion, generation handoff, or ring transfer. A look
    /// at the plugin copies ahead in the turn moves it later by the time of
    /// the look.
    pub(crate) tail_started: Instant,
}

/// One onset's sound in a queried window: see [`Session::window_sounds`].
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSound {
    /// The sound as written.
    pub s: String,
    /// `{bank}_{s}` when a bank is set: the spelling the voice looks up.
    pub banked: Option<String>,
    /// The variant the onset's `n` picks.
    pub n: f64,
    /// The note, as a MIDI number: 36 when the onset has none.
    pub midi: f64,
}

#[cfg(feature = "device-audio")]
pub(crate) enum LiveAudioScheduleError {
    /// The candidate did not commit scheduler state and may be retried.
    Retryable(RuntimeError),
    /// As [`Self::Retryable`], when the sample library is still fetching
    /// what the score asks for: the same identity stays eligible and
    /// nothing is latched. A separate variant lets the engine's health
    /// telemetry tell a library that is still decoding from a machine
    /// that cannot keep up. Only the second is pressure to report, so
    /// previews played one after another do not read as an overload.
    AwaitingSamples(RuntimeError),
    /// Scheduler state may already have advanced or drained by this point.
    /// A pending device-generation cutover must not publish an unchanged retry
    /// as successful silence after this failure.
    CandidateCommitted(RuntimeError),
    /// As [`Self::CandidateCommitted`], when the score is the reason: no
    /// compiled output can render what it asks for. Examples are an orbit
    /// past the last bus, a unison past the supersaw's ceiling, and a sound
    /// with no bank behind it.
    ///
    /// The candidate is committed, the last audible score is put back, and
    /// the player is told. A separate variant lets the engine's health
    /// telemetry tell a mistake in the score from a machine that cannot
    /// keep up, without a match on the message text.
    CandidateRefusedScore(RuntimeError),
}

#[cfg(feature = "device-audio")]
impl LiveAudioScheduleError {
    /// Whether the score's own content is what turned the candidate away,
    /// rather than a limit, a full ring or a host that fell behind.
    pub(crate) fn is_refused_score(&self) -> bool {
        matches!(self, Self::CandidateRefusedScore(_))
    }

    /// Whether this refusal is the library still fetching the score's
    /// samples: waiting, not falling behind.
    pub(crate) fn is_awaiting_samples(&self) -> bool {
        matches!(self, Self::AwaitingSamples(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(any(feature = "device-audio", test))]
pub(crate) enum LiveQueryBudgetMode {
    Steady,
    InitialPrefill,
    ReplacementPrefill,
}

/// The kind of a live window, for the lead of its plugin notes: see
/// [`Session::chain_live_events`].
#[cfg(feature = "vst")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LeadWindow {
    /// A window of the score in play, or the first window of a score with
    /// no takeover.
    Steady,
    /// The first window of a takeover with a cut: a rewind. Each note takes
    /// its whole lead. The restart floor of the output sounds a note aimed
    /// behind the flip whole.
    Rewind,
    /// The first window of a takeover with no cut, on this frame, with the
    /// lead in seconds that the takeover added: an edit, a requery of the
    /// score in play, or a launch with no rewind. Only the live producer has
    /// such a window.
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    Edit(u64, f64),
}

#[allow(clippy::large_enum_variant)]
enum EvaluatedScore {
    Score {
        pattern: Pattern,
        effects: ScoreEffects,
        settings: RuntimeSettings,
        csound: Option<crate::csound::Candidate>,
        language: Language,
        source: EvaluateSource,
    },
    /// A pattern built with no score effects: a mini-notation score, or the
    /// silence of a score that names no pattern. `settings` are the runtime
    /// settings a mini-notation score parsed under before the session owned
    /// its own, which the install adopts.
    Native {
        pattern: Pattern,
        language: Language,
        settings: Option<RuntimeSettings>,
    },
}

impl EvaluatedScore {
    /// The silence of a score in `language` that names no pattern.
    fn silence(language: Language) -> Self {
        Self::Native {
            pattern: rustel_core::silence(),
            language,
            settings: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NoPatternPolicy {
    Reject,
    InstallSilence,
}

enum ScheduleAttemptError {
    Atomic(RuntimeError),
    Partial(RuntimeError),
}

struct ScheduledWindow {
    events: Vec<OnsetEventJson>,
    tail_started: Instant,
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    status: rustel_scheduler::TickStatus,
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    query_threw: bool,
}

impl ScheduleAttemptError {
    fn into_runtime_error(self) -> RuntimeError {
        match self {
            Self::Atomic(error) | Self::Partial(error) => error,
        }
    }
}

/// How source was resolved into an active pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvaluateSource {
    /// Transpiled user JS via QuickJS + native pattern host bindings.
    JavaScript,
    /// Native non-JavaScript score language frontend (no transpiler or QuickJS).
    Native,
    /// Direct `rustel_mini` compile (Rust API fallback).
    MiniRust,
    /// Explicit Pattern installed without JS.
    Pattern,
}

/// Captured source and runtime settings retained for watchdog rollback.
/// Capturing this value does not establish consumer playback.
#[cfg(feature = "device-audio")]
#[derive(Clone)]
struct AudibleSource {
    generation: u64,
    source: Arc<str>,
    language: Language,
    /// Whose text `source` is: a replay of it runs as it first ran.
    origin: ScoreOrigin,
    settings: RuntimeSettings,
    csound: crate::CsoundSnapshot,
    cps: f64,
    cycle_zero_time: f64,
    /// The cycle that `getTime()` returned while this source evaluated.
    evaluated_cycle: f64,
    /// The document of the source: see [`Session::set_plugin_document`]. A
    /// rollback and a panic replay read the source in it.
    #[cfg(feature = "vst")]
    document: u64,
}

const SCHEDULE_HOOK_BUDGET: Duration = Duration::from_millis(5);
const MAX_PENDING_TRIGGER_HOOKS: usize = 256;
const MAX_LIVE_SCHEDULE_HOOKS_PER_TURN: usize = 64;
const MAX_OFFLINE_SCHEDULE_HOOKS_PER_PLAY: usize = 1024;

struct PendingTriggerHook {
    generation: u64,
    target_time: f64,
    cps: f64,
    hap: Arc<Hap>,
    hooks: Vec<ScheduleHook>,
}

/// Settings a Session is built with; [`Session::with_config`] validates them.
///
/// Start from [`SessionConfig::default`] and change fields directly or with
/// the `with_` methods. The struct is non-exhaustive, so a new setting does
/// not break a host's construction.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SessionConfig {
    pub cps: f64,
    /// Default voice budget, unless an accepted score calls setMaxPolyphony.
    pub max_polyphony: usize,
    pub horizon: f64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Prepared engine-owned DSP kernels for offline and finite device rendering.
    /// RustFFT planning and compiler-generated SIMD remain independent.
    pub dsp_dispatch: rustel_audio::DspDispatch,
    /// Filesystem and network resources that evaluated score text may select
    /// through `samples(...)`. Empty by default.
    pub score_sample_access: ScoreSampleAccess,
    /// The origins that evaluated text may import scripts from with
    /// `import('https://...')`. Empty by default.
    pub score_import_access: ScoreImportAccess,
    /// Destinations score-chosen `oschost` values may reach. Loopback only
    /// until the host grants additional IPs.
    #[cfg(feature = "osc")]
    pub score_osc_access: ScoreOscAccess,
    #[cfg(feature = "mqtt")]
    pub score_mqtt_access: ScoreMqttAccess,
    /// `ws://` addresses that score `websocket(url)` calls may connect to.
    /// Empty by default.
    pub score_websocket_access: ScoreWebSocketAccess,
    /// The host's pointer, which the score's `mousex` and `mousey` read.
    /// Without one they read 0.
    pub pointer: Option<Pointer>,
    /// The host's live held keys, which `keyDown`, `_keyDown`, and `whenKey`
    /// read at query time. Without one every key reads as not held.
    pub held_keys: Option<HeldKeys>,
    /// A set folder whose own audio plays by name with no `samples()` call,
    /// as the open set's does in Studio. A replay of the set's tape sets it.
    pub set_folder: Option<std::path::PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            cps: DEFAULT_CPS,
            max_polyphony: rustel_audio::MAX_POLYPHONY,
            horizon: DEFAULT_HORIZON,
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: DEFAULT_CHANNELS,
            dsp_dispatch: rustel_audio::DspDispatch::automatic(),
            score_sample_access: ScoreSampleAccess::denied(),
            score_import_access: ScoreImportAccess::denied(),
            #[cfg(feature = "osc")]
            score_osc_access: ScoreOscAccess::loopback_only(),
            #[cfg(feature = "mqtt")]
            score_mqtt_access: ScoreMqttAccess::loopback_only(),
            score_websocket_access: ScoreWebSocketAccess::denied(),
            pointer: None,
            held_keys: None,
            set_folder: None,
        }
    }
}

impl SessionConfig {
    /// Set the tempo in cycles per second.
    pub fn with_cps(mut self, cps: f64) -> Self {
        self.cps = cps;
        self
    }

    /// Set the default voice budget.
    pub fn with_max_polyphony(mut self, voices: usize) -> Self {
        self.max_polyphony = voices;
        self
    }

    /// Set the scheduling horizon in seconds.
    pub fn with_horizon(mut self, seconds: f64) -> Self {
        self.horizon = seconds;
        self
    }

    /// Set the rendering sample rate in Hz.
    pub fn with_sample_rate(mut self, hz: u32) -> Self {
        self.sample_rate = hz;
        self
    }

    /// Set the output channel count.
    pub fn with_channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// Select the engine-owned DSP kernels.
    pub fn with_dsp_dispatch(mut self, dispatch: rustel_audio::DspDispatch) -> Self {
        self.dsp_dispatch = dispatch;
        self
    }

    /// Grant score text access to sample sources.
    pub fn with_score_sample_access(mut self, access: ScoreSampleAccess) -> Self {
        self.score_sample_access = access;
        self
    }

    /// Trust origins for script imports.
    pub fn with_score_import_access(mut self, access: ScoreImportAccess) -> Self {
        self.score_import_access = access;
        self
    }

    /// Grant score-chosen OSC destinations.
    #[cfg(feature = "osc")]
    pub fn with_score_osc_access(mut self, access: ScoreOscAccess) -> Self {
        self.score_osc_access = access;
        self
    }

    /// Grant score-chosen MQTT broker destinations.
    #[cfg(feature = "mqtt")]
    pub fn with_score_mqtt_access(mut self, access: ScoreMqttAccess) -> Self {
        self.score_mqtt_access = access;
        self
    }

    /// Grant `ws://` addresses for `websocket(url)`.
    pub fn with_score_websocket_access(mut self, access: ScoreWebSocketAccess) -> Self {
        self.score_websocket_access = access;
        self
    }

    /// Give the score a pointer the host writes.
    pub fn with_pointer(mut self, pointer: Pointer) -> Self {
        self.pointer = Some(pointer);
        self
    }

    /// Give the score live held keyboard keys the host writes.
    pub fn with_held_keys(mut self, held_keys: HeldKeys) -> Self {
        self.held_keys = Some(held_keys);
        self
    }
}

/// A Session failure; [`RuntimeError::kind`] names its category.
#[derive(Debug)]
#[non_exhaustive]
pub enum RuntimeError {
    Js(String),
    Mini(String),
    Io(std::io::Error),
    NoPattern,
    /// A signal asked us to stop before the work began.
    Interrupted(i32),
    /// The work was stopped part way through, at the caller's request.
    Cancelled,
    /// Score work panicked. The Session was rebuilt, or its recovery failed
    /// and it refuses further score work.
    Panic(String),
    /// A limit refused the work. The source is not at fault.
    ///
    /// A separate variant, not a `Message` recognised by its text. The CLI
    /// maps it to a distinct exit code, so a caller can retry with a shorter
    /// window instead of reporting a broken pattern.
    ResourceLimit(String),
    /// The native audio host or device rejected playback.
    Audio(String),
    /// This build omits the feature the work needs, such as `mp3-export`.
    Unsupported(String),
    /// The text imports a script from an origin that the host does not
    /// trust. Nothing was fetched.
    UntrustedImport {
        origin: String,
    },
    /// The text uses a native orchestra while the host does not permit
    /// one. Nothing ran.
    CsoundPermission,
    Message(String),
}

impl From<rustel_core::QueryLimit> for RuntimeError {
    fn from(limit: rustel_core::QueryLimit) -> Self {
        match limit {
            // A cancelled query is not a resource refusal and must not exit 3:
            // explicit cancellation has the same outcome as a signalled stop
            // mid-flight.
            rustel_core::QueryLimit::Cancelled => Self::Cancelled,
            other => Self::ResourceLimit(other.to_string()),
        }
    }
}

/// The host's failures are TYPED, so a refusal keeps its kind and exit code
/// rather than being classified by matching message text.
impl From<rustel_jsruntime::QueryError> for RuntimeError {
    fn from(error: rustel_jsruntime::QueryError) -> Self {
        match error {
            rustel_jsruntime::QueryError::Limit(limit) => limit.into(),
            rustel_jsruntime::QueryError::Message(message)
            | rustel_jsruntime::QueryError::Policy(message) => Self::Js(message),
        }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Js(e) => write!(f, "javascript: {e}"),
            Self::Mini(e) => write!(f, "mini: {e}"),
            Self::Io(e) => write!(f, "io: {e}"),
            Self::NoPattern => write!(f, "the score defines no pattern to play"),
            Self::ResourceLimit(e) => write!(f, "{e}"),
            Self::Audio(e) => write!(f, "audio: {e}"),
            Self::Unsupported(e) => write!(f, "{e}"),
            Self::UntrustedImport { origin } => write!(
                f,
                "{origin} is not trusted for import(). Trust it with --allow-import-origin {origin}"
            ),
            Self::CsoundPermission => write!(
                f,
                "Csound is not permitted. Permit native orchestras with --allow-csound, only for trusted scores"
            ),
            Self::Interrupted(signal) => {
                write!(f, "interrupted by signal {signal} before the work started")
            }
            Self::Cancelled => write!(f, "cancelled"),
            Self::Panic(message) => write!(f, "{message}"),
            Self::Message(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl RuntimeError {
    /// A stable machine-readable kind.
    ///
    /// The CLI prints this alongside the message so a caller can branch on the
    /// FAILURE rather than on prose. Every one of these strings is part of the
    /// contract: change one and a consumer's error handling silently stops
    /// matching. The CLI suite in `crates/cli/tests/cli/main.rs` asserts the
    /// kind in the JSON error that the binary prints.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ResourceLimit(_) => "resource-limit",
            Self::Audio(_) => "audio",
            Self::Unsupported(_) => "unsupported",
            Self::UntrustedImport { .. } => "untrusted-import",
            Self::CsoundPermission => "csound-permission",
            Self::Interrupted(_) => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Panic(_) => "panic",
            Self::Js(_) => "evaluation",
            Self::Mini(_) => "mini",
            Self::Io(_) => "io",
            Self::NoPattern => "no-pattern",
            Self::Message(_) => "invalid-argument",
        }
    }
}

impl From<std::io::Error> for RuntimeError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Preserve `play`'s partial-success Stop contract across both scheduler Stop
/// shapes. A signal already visible when an impure tick enters the bounded JS
/// preflight is returned as `RuntimeError::Cancelled`; one observed inside the
/// core query is `TickStatus::Refused(Cancelled)`. Both mean "stop after the
/// onsets already collected", not an evaluation failure.
fn play_tick_or_stopped(
    result: Result<rustel_scheduler::TickStatus, RuntimeError>,
) -> Result<Option<rustel_scheduler::TickStatus>, RuntimeError> {
    match result {
        Ok(rustel_scheduler::TickStatus::Stopped) | Err(RuntimeError::Cancelled) => Ok(None),
        Ok(status) => Ok(Some(status)),
        Err(error) => Err(error),
    }
}

/// The longest window `play`/`render` will schedule.
///
/// The library enforces this bound, not only the CLI argument parser: `play`
/// is public, and an embedder or a test that calls it directly does not pass
/// through the binary's validation.
const MAX_DURATION_SECS: f64 = 24.0 * 60.0 * 60.0;

/// The shortest horizon `SessionConfig` accepts: the scheduler's smallest
/// refill floor.
const MIN_HORIZON_SECS: f64 = rustel_scheduler::MIN_REFILL_FLOOR_SECS;

/// The most onsets a single `play`/`render` will accumulate.
///
/// One million is far past any musically meaningful window: a dense pattern
/// of 32 events per cycle reaches it after about 17 hours at the default
/// 0.5 cycles per second. The cap keeps the in-memory timeline and its JSON
/// bounded.
const MAX_ONSETS: usize = 1_000_000;

/// Whether a query failure is news: `true` the first time this
/// `(generation, message)` is seen, and again when either part changes.
///
/// `report_diagnostic`'s back-of-queue check suppresses only consecutive
/// repeats, and a live set interleaves other diagnostics between ticks. A
/// fatal throw and a contained callback failure (a throwing `filterValues`
/// predicate, which keeps the music playing) each keep their own record of
/// the last report.
fn query_failure_is_news(
    generation: u64,
    message: &str,
    reported: &mut Option<(u64, String)>,
) -> bool {
    if reported.as_ref() == Some(&(generation, message.to_string())) {
        return false;
    }
    *reported = Some((generation, message.to_string()));
    true
}

/// The plugin chains of a session and the flag that goes with them: the
/// flag is true while a slider of the score in play links a parameter value,
/// and the session reads it with no lock. One cell holds both, so no reader
/// sees chains without their flag.
#[cfg(feature = "vst")]
#[derive(Clone)]
struct PluginChains {
    chains: Arc<Mutex<crate::vst::Chains>>,
    slider_links: Arc<AtomicBool>,
}

#[cfg(feature = "vst")]
impl PluginChains {
    fn new() -> Self {
        let chains = Arc::new(Mutex::new(crate::vst::Chains::new()));
        let slider_links = crate::vst::slider_links(&chains);
        Self {
            chains,
            slider_links,
        }
    }
}

/// Visuals update waiting to be committed or drained by the host window.
/// `Clear` avoids boxing an empty candidate on every non-visual evaluation.
#[cfg(feature = "hydra")]
#[derive(Default)]
enum PendingHydra {
    #[default]
    None,
    Clear,
    Ready(Box<rustel_jsruntime::HydraCandidate>),
}

/// What starts a session's default sample library while it waits for its
/// first use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DefaultSamplesOnDemand {
    /// Nothing: the library starts only when a host enables it.
    #[default]
    Off,
    /// A score that asks a sample's duration, as `getDuration` does.
    Durations,
    /// That, a soundfont, and the first onset that needs a sample.
    Sounds,
}

/// One-process headless runtime: one QuickJS heap, one scheduler transport.
pub struct Session {
    js: JsRuntime,
    /// The performer's own runtime while `self.js` is swapped to a disposable
    /// shared-session runtime. `None` whenever an own score is active.
    parked_own_js: Option<JsRuntime>,
    own_core_settings_owned: bool,
    own_core_settings_initialized: bool,
    panic_guard_active: bool,
    panic_poisoned: bool,
    panic_is_query: std::cell::Cell<bool>,
    recovery_epoch: u64,
    recovery_generation: u64,
    recovered_source: Option<Arc<str>>,
    recovery_prebakes: Option<Arc<Vec<recovery::RecoveryPrebake>>>,
    #[cfg(any(test, feature = "test-support"))]
    injected_panic: std::cell::Cell<Option<SessionPanicPoint>>,
    /// Serial intents from the last scheduling pass, awaiting the live loop.
    #[cfg(feature = "serial")]
    pending_serial: Vec<(f64, crate::serial_bridge::SerialOnset)>,
    /// MIDI intents collected during the last audio scheduling pass, waiting
    /// for the live loop to convert them to wall-clock sends.
    ///
    /// Collected here rather than re-queried because `schedule_through`
    /// ADVANCES the scheduler: asking a second time for the same window would
    /// not return the same onsets, it would return the next ones.
    #[cfg(feature = "midi")]
    pending_midi: Vec<crate::midi_bridge::MidiOnset>,
    /// The visuals recording of the score that just evaluated, before anything
    /// has committed it. A candidate the replacement probe rejects is dropped
    /// here rather than reaching a window.
    #[cfg(feature = "hydra")]
    staged_hydra: PendingHydra,
    /// The visuals recording of the score that is now installed, waiting for
    /// the surface that owns the window to drain it.
    #[cfg(feature = "hydra")]
    pending_hydra: PendingHydra,
    /// Per-score diagnostic gates for bounded MIDI collection. They prevent a
    /// dense pattern from turning one refused route into producer-thread log
    /// spam while still reporting the first actionable failure.
    #[cfg(feature = "midi")]
    midi_oversized_route_reported: bool,
    #[cfg(feature = "midi")]
    midi_output_limit_reported: bool,
    /// OSC intents collected during the last audio scheduling pass, waiting
    /// for the live loop to send them.
    ///
    /// Collected there rather than re-queried because `schedule_through`
    /// ADVANCES the scheduler: asking a second time for the same window would
    /// return the next onsets, not these.
    #[cfg(feature = "osc")]
    pending_osc: Vec<(f64, crate::osc_bridge::OscOnset)>,
    /// Refused OSC destinations already reported for the active score. A
    /// dense pattern must not allocate and print the same policy failure once
    /// per onset on the live producer thread.
    #[cfg(feature = "osc")]
    reported_osc_refusals: Vec<ReportedOscRefusal>,
    #[cfg(feature = "osc")]
    osc_output_limit_reported: bool,
    #[cfg(feature = "mqtt")]
    pending_mqtt: Vec<(f64, crate::mqtt_bridge::MqttOnset)>,
    #[cfg(feature = "mqtt")]
    reported_mqtt_refusals: Vec<String>,
    #[cfg(feature = "mqtt")]
    mqtt_output_limit_reported: bool,
    /// Last mid-note `/c_set` value sent per `(destination, bus_id)` so
    /// discrete `.sdbus()` steps do not re-send identical values every tick.
    #[cfg(feature = "osc")]
    last_osc_bus_values: std::collections::HashMap<(std::net::SocketAddr, i32), u32>,
    transport: Arc<Transport>,
    scheduler: Scheduler,
    config: SessionConfig,
    /// The numbers each score text makes live: see `set_live_numbers`.
    live_numbers: live_numbers::LiveNumbers,
    /// The text of the score in play and the language it was read in. A
    /// replay of that text reads it so.
    last_source: Option<(Arc<str>, Language)>,
    /// The score of this session plays through the plugins of a live
    /// output: see [`Self::attach_plugins`].
    #[cfg(feature = "vst")]
    plugins_live: AtomicBool,
    /// The sample rate of that output, in Hz. Each plugin call of this
    /// session asks for a copy at this rate.
    #[cfg(feature = "vst")]
    plugin_rate: std::sync::atomic::AtomicU32,
    /// An evaluation of this session ran a plugin call: see
    /// [`Self::ran_plugin_calls`].
    #[cfg(feature = "vst")]
    ran_plugin_calls: bool,
    /// The plugin names of the plugin calls of the last evaluation that ran
    /// one, until a look at the plugin copies starts their load: see
    /// [`Self::load_ran_plugins`].
    #[cfg(feature = "vst")]
    plugins_to_load: Vec<String>,
    /// The plugin chains of the scores of this session, with their
    /// slider-links flag, made at the first use: a score with no plugin
    /// pays for none. The names source and the values source of the live
    /// output read the same chains.
    #[cfg(feature = "vst")]
    plugin_chains: OnceCell<PluginChains>,
    /// The lanes of the scores of this session, each with the number its
    /// plugin notes carry.
    #[cfg(feature = "vst")]
    lanes: crate::vst::LaneTable,
    /// What evaluated the last score. See [`Self::score_engine`].
    score_engine: Option<ScoreEngine>,
    /// Static Studio theme name requested by the committed score (`theme("...")`).
    score_theme: Option<String>,
    /// The last look of [`Self::plugins_pending`]: its time, the generation
    /// of the score, and the count.
    #[cfg(feature = "vst")]
    plugin_look: Option<(Instant, u64, usize)>,
    /// The looks at the cycles ahead of the score in play, for the plugin
    /// copies of their notes: see `Session::look_ahead_for_plugins`.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    plugin_ahead: plugin_wait::PluginAhead,
    /// The edit that waits for its plugin copies, while the score in play
    /// plays on: see [`Self::reload_live`]. Or the launch whose arm
    /// prepared its copies: see [`Self::prepare_reload`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    plugin_hold: Option<plugin_wait::PluginHold>,
    /// An edit waits for its plugin copies: see [`Self::set_plugin_wait`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    plugin_wait: bool,
    /// Files the most recent `preload(...)` asked for, until a caller waits.
    preload_requested: usize,
    /// Whether a setup this session ran picks sample variants: it writes an
    /// `n` or maps values through code. Its helpers can set `n` for any
    /// later score, so a score's text does not show every `n` it plays. See
    /// [`Self::prebake_selects_variants`].
    prebake_selects_variants: bool,
    /// Non-internal surface names added or updated by the most recent
    /// successful prebake evaluation.
    last_prebake_defined_names: Vec<String>,
    /// When set, a bounce ends where the music does rather than where the
    /// requested duration does.
    stop_when_silent: Option<rustel_audio::SilenceStop>,
    /// Optional master limiter for WAV/MP3 file exports.
    export_limiter: Option<rustel_audio::RenderLimiter>,
    /// The fader steps of a replayed take: see `set_export_fader`.
    export_fader: Vec<(f64, f32)>,
    /// Tick resolution and meter for a MIDI file render.
    midi_export_options: rustel_smf::SmfOptions,
    /// Whether a scalar WAV export also writes a `<name> stems` folder beside
    /// the file: `main.wav` plus one WAV a sounding orbit. See
    /// [`Self::set_stems_export`].
    stems_export: bool,
    /// The input-channel warnings already said for this score and this
    /// input: a silent voice on `in:1` is news once, not once a window.
    input_warnings_reported: std::collections::BTreeSet<String>,
    /// The voice refusals already said for this score, by kind. One install
    /// converts the same onsets over and over - a live set asks its score
    /// every window, and a held replacement re-converts its first window on
    /// every retry - so without this the log fills with the same warning and
    /// a count that climbs while nothing changes. Every install clears it -
    /// a new score's refusal is news again. Awaited and skipped are kept
    /// apart, so notes skipped after a wait are still said.
    refusals_reported: std::collections::BTreeSet<(&'static str, String)>,
    /// The plugin lines already said for this score. A note gives its line
    /// again in each window. Every install clears the set.
    plugin_lines_reported: std::collections::BTreeSet<String>,
    /// Seconds rendered past the scheduled length, for the tail: the
    /// scheduler stops at the length, the reverbs and delays ring out into
    /// the tail, and a silence stop ends it when they have.
    render_tail_secs: f64,
    /// The tempo the score asks for: the session's, or what the last
    /// install set with `setcps`. An outside clock bends the tempo that
    /// plays; this is where it goes back to when the clock lets go.
    score_cps: f64,
    /// How many installs set the score's tempo, the same one again included.
    score_tempo_sets: u64,
    /// A bounce that ends at this cycle rather than at a fixed time: a
    /// tempo lane can make its cycles longer or shorter than the session
    /// tempo says.
    render_cycles: Option<Fraction>,
    /// Rate limit for the "fell behind, resumed at the present" report: a
    /// machine that is persistently too slow would otherwise log every tick.
    /// Only the live producer can fall behind, so only that build reads it.
    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    last_gap_log: Option<Instant>,
    /// Last source selected by an exact consumer completion, not publication.
    #[cfg(feature = "device-audio")]
    audible_source: Option<AudibleSource>,
    #[cfg(feature = "device-audio")]
    audio_confirmations: Option<confirmation::RollbackConfirmations>,
    /// The latency-compensated audio events a live device can hold, so a
    /// takeover does not sound one of their onsets twice.
    #[cfg(feature = "device-audio")]
    compensated_onsets: handover::CompensatedOnsets,
    /// The lead of the plugin chains of the score in play, in seconds, with
    /// the stop count of the transport when it was set: see
    /// [`Self::plugin_lead`].
    #[cfg(feature = "vst")]
    plugin_lead: (f64, u64),
    /// The lead of the plugin copies of the lanes that do not play now and of
    /// the cycles ahead, and of a held text, in seconds, with the stop count
    /// as above. The cover of the producer keeps room for it.
    #[cfg(feature = "vst")]
    cover_lead: (f64, u64),
    /// The lead of the plan of the candidate at the commit seam, in seconds,
    /// from the seam to the commit: see `Session::plugin_seam`.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    plan_lead: Option<f64>,
    /// The lead the takeover of the newest commit or requery added to its
    /// margin, in seconds: see [`Self::takeover_lead`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    takeover_added: f64,
    /// The lead of the plugin chains in frames at the rate of the output,
    /// for the restart of a rewind: see [`Self::attach_instruments`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    restart_lead: Arc<std::sync::atomic::AtomicU32>,
    /// How far a live host has handed the OSC bundles out, so a takeover
    /// does not send an onset that is out again.
    #[cfg(all(feature = "device-audio", feature = "osc"))]
    osc_handed_out: handover::HandedOut,
    #[cfg(all(feature = "device-audio", feature = "mqtt"))]
    mqtt_handed_out: handover::HandedOut,
    /// The same for the serial writes.
    #[cfg(all(feature = "device-audio", feature = "serial"))]
    serial_handed_out: handover::HandedOut,
    /// The key presses that the live windows have placed, so the OSC and
    /// serial messages of a new press go out before the frontier too.
    #[cfg(all(
        feature = "device-audio",
        any(feature = "osc", feature = "mqtt", feature = "serial")
    ))]
    placed_presses: handover::PlacedPresses,
    /// Positive channel count from the host's currently open audio input.
    /// Unknown or disconnected inputs retain their documented silent behavior.
    audio_input_channels: Option<usize>,
    /// Device schedule lead for continuous live reloads (0 until a host
    /// reports its device's playback latency).
    schedule_lead: f64,
    /// Live-reload re-query margin (the device's consumption frontier).
    /// Falls back to `schedule_lead` when the host never measured one.
    continuity_margin: Option<f64>,
    /// Floor a host puts under a live replacement's takeover headroom, from
    /// how long its producer's turns actually take. Zero keeps the default
    /// response-time pricing (see [`Self::set_replacement_headroom_floor`]).
    #[cfg(any(feature = "device-audio", test))]
    replacement_headroom_floor: Duration,
    /// The sample rate of the last live schedule, in Hz. The producer
    /// converts a takeover time to the takeover frame at this rate, and
    /// [`Self::takeover_frame_edge`] uses the same rate. `None` until a
    /// live producer has scheduled: no device applies a takeover frame.
    live_sample_rate: Option<u32>,
    /// The time (seconds, session clock) where the newest live reload's
    /// re-query cursor started; the producer converts it to the device
    /// takeover frame when it publishes the replacement generation.
    requery_takeover_time: Option<f64>,
    /// Whether the newest live reload asked the consumer to silence what
    /// sounds under it at its takeover frame. A from-zero reload (a rewind)
    /// does: the restarted loop must be heard alone, like a retriggered
    /// sample, rather than over the tail of what it replaced. An ordinary
    /// reload never does: its voices ring out by contract, and cutting them
    /// would click on every edit.
    requery_takeover_cut: TakeoverCut,
    /// Where the current rewind's cycle zero sits, on the session clock:
    /// `Some` only while a replacement whose takeover carries a cut is
    /// unpublished. The first window was queried from here, so a window
    /// held for a loading sample reopens from here, and the producer slides
    /// it (with the takeover and the cut) once the clock has passed it.
    ///
    /// It equals the takeover time for both cut shapes: the edit instant
    /// for an immediate rewind, the line for a quantised one. A slide moves
    /// both together. It is a separate field because the producer consumes
    /// the (takeover, cut) pair in the middle of a turn, before it knows
    /// whether the window holds, and the anchor must outlive that.
    requery_anchor_time: Option<f64>,
    /// The generation that a re-query of the playing score made. Its first
    /// window plays the score the device already plays, so a refused voice
    /// is skipped and logged as in a steady window. No earlier score exists
    /// to return to.
    requeried_generation: Option<u64>,
    /// The next live reload takes over at this time rather than one
    /// continuity margin ahead: a launch quantised to a cycle line.
    takeover_override: Option<f64>,
    /// The next live reload plays its score from the score's own cycle
    /// zero, instead of joining the cycle already running.
    next_from_zero: bool,
    /// Whose text the next live reload runs. Consumed by that reload;
    /// cleared if the reload fails or cancels.
    next_origin: ScoreOrigin,
    /// Whose text each recent install ran: see [`origin::Origins`].
    origins: origin::Origins,
    /// The cycle of the newest scheduling window, with the transport's stop
    /// count when it ran. A stop or a restart ends that timeline, so a later
    /// evaluation does not read its cycle.
    newest_window: Option<(f64, u64)>,
    /// The cycle that `getTime()` returned while the newest score evaluated.
    #[cfg(feature = "device-audio")]
    evaluated_cycle: f64,
    /// The cycle that `getTime()` returned while the installed score
    /// evaluated. A rollback evaluates that score again with it.
    #[cfg(feature = "device-audio")]
    installed_cycle: f64,
    last_path: EvaluateSource,
    /// The default sample banks. `None` until enabled;
    /// resolution then falls back to the bundled `bd` alone.
    samples: Option<std::sync::Arc<crate::samples::SampleLibrary>>,
    /// What starts the default sample library while it waits for its first use.
    default_samples_on_demand: DefaultSamplesOnDemand,
    /// The orchestra store of this session, made at the first use: a score
    /// with no orchestra pays for none.
    csound: OnceCell<crate::csound::State>,
    /// Lazy WebSocket hub behind `websocket(url)`, allocated only when a
    /// score or setup needs JS bindings or `websocket(...)`.
    websocket_hub: Option<Arc<crate::websocket::WebSocketHub>>,
    /// The text of each imported script, by the specifier that names it. A
    /// script is fetched once and runs again in a rebuilt realm.
    import_sources: std::collections::BTreeMap<String, Arc<str>>,
    /// The error of each imported script that threw in this realm.
    import_errors: std::collections::BTreeMap<String, Arc<str>>,
    /// Ordinary CLI surfaces report asynchronous sample failures as JSON on
    /// stderr. Full-screen clients disable that direct writer and drain the
    /// same failures into their own diagnostic channel instead, otherwise a
    /// loader thread can scribble over the alternate screen.
    direct_diagnostic_logging: bool,
    /// Full-screen owners drain this instead of allowing writes behind their
    /// alternate screen. It is bounded independently of score complexity.
    pending_diagnostics: VecDeque<SessionDiagnostic>,
    /// Queued `.onTriggerTime()` callbacks waiting for playback to reach their
    /// `target_time` on the host/producer thread. Bounded to prevent unbounded
    /// memory growth when a dense score runs faster than callbacks drain.
    pending_trigger_hooks: VecDeque<PendingTriggerHook>,
    /// Whether this Session has claimed its native module settings instead of
    /// continuing to inherit the ambient Rust compatibility state.
    core_settings_owned: bool,
    /// Whether an unclaimed Session already has settings paired with its
    /// active native graph. Claiming the JavaScript realm freezes this
    /// snapshot instead of inheriting unrelated ambient changes again.
    core_settings_initialized: bool,
    /// Scheduling iterations the last `play` performed.
    ///
    /// Private telemetry, not part of any report. Counting iterations
    /// distinguishes a stopped loop from one that continues spinning too
    /// cheaply for reliable timing assertions.
    last_play_iterations: u64,
    /// The last query throw already reported, as `(generation, message)`.
    ///
    /// A broken callback used to produce one warning per tick, forever; now a
    /// message is news once per generation, and again when it changes.
    reported_query_throw: Option<(u64, String)>,
    /// The last contained callback failure already reported, as
    /// `(generation, message)`. A throwing `filterValues` predicate keeps the
    /// music playing (fail open); this is what keeps the warning from
    /// repeating per press.
    reported_callback_failure: Option<(u64, String)>,
    /// Phase observations waiting for the live producer to publish one
    /// complete bounded turn. Evaluation may precede the scheduling call, so
    /// the Session retains only this single scalar record between boundaries.
    #[cfg(any(feature = "device-audio", test))]
    pending_producer_turn: ProducerTurnRecord,
}

/// Classify what an offline bounce returned.
///
/// A stopped transport is the artist pressing Ctrl-C, not a failure: it has to
/// arrive as `Cancelled` so the CLI exits quietly with the partial file rather
/// than printing an I/O error for something that worked as asked. An export
/// that ends before its first frame keeps its own words.
fn render_error(error: std::io::Error) -> RuntimeError {
    if error.to_string().contains(rustel_audio::RENDER_CANCELLED) {
        return RuntimeError::Cancelled;
    }
    if error.to_string() == crate::render::RENDER_ENDED_BEFORE_AUDIO {
        return RuntimeError::Message(error.to_string());
    }
    match error.kind() {
        std::io::ErrorKind::InvalidInput => RuntimeError::Message(format!("scalar audio: {error}")),
        _ => RuntimeError::Io(error),
    }
}

impl Session {
    pub fn new() -> Result<Self, RuntimeError> {
        Self::with_config(SessionConfig::default())
    }

    /// # Validation
    ///
    /// Every numeric field is checked here, because each one feeds a loop
    /// bound, a divisor or an allocation. `play`'s loop runs until
    /// `start_secs + duration_secs + horizon`, so an infinite horizon would
    /// keep an ordinary two-second render from terminating. The bound is a
    /// sum, so validating `duration` alone is not enough.
    pub fn with_config(config: SessionConfig) -> Result<Self, RuntimeError> {
        // The first `gamepad()` any score calls starts the pad poller; a
        // session is where the runtime and the score meet, so this is
        // where the runtime says how.
        #[cfg(feature = "gamepad")]
        rustel_core::gamepad::set_starter(crate::gamepad::ensure_polling);
        let finite = |what: &str, value: f64| -> Result<f64, RuntimeError> {
            if !value.is_finite() || value <= 0.0 {
                return Err(RuntimeError::Message(format!(
                    "{what} must be a finite number greater than zero, got {value}"
                )));
            }
            Ok(value)
        };
        if !(1..=rustel_audio::MAX_CONFIGURABLE_POLYPHONY).contains(&config.max_polyphony) {
            return Err(RuntimeError::Message(format!(
                "max_polyphony must be from 1 to {}, got {}",
                rustel_audio::MAX_CONFIGURABLE_POLYPHONY,
                config.max_polyphony
            )));
        }
        finite("cps", config.cps)?;
        let horizon = finite("horizon", config.horizon)?;
        if horizon < MIN_HORIZON_SECS {
            return Err(RuntimeError::Message(format!(
                "horizon must be at least {MIN_HORIZON_SECS} seconds, got {horizon}"
            )));
        }
        if horizon > MAX_DURATION_SECS {
            return Err(RuntimeError::ResourceLimit(format!(
                "horizon must be at most {MAX_DURATION_SECS} seconds, got {horizon}"
            )));
        }
        if config.sample_rate == 0 {
            return Err(RuntimeError::Message(
                "sample_rate must be greater than zero".into(),
            ));
        }
        if config.channels == 0 {
            return Err(RuntimeError::Message(
                "channels must be greater than zero".into(),
            ));
        }
        // The script engine starts at the first score, prelude or import
        // that needs it.
        let js = JsRuntime::deferred(config.pointer.clone());
        if config.held_keys.is_some() {
            js.set_held_keys(config.held_keys.clone());
        }
        let score_cps = config.cps;
        let transport = Arc::new(Transport::default());
        let scheduler = Scheduler::new(transport.clone(), config.cps, config.horizon);
        let session = Self {
            js,
            parked_own_js: None,
            own_core_settings_owned: false,
            own_core_settings_initialized: false,
            panic_guard_active: false,
            panic_poisoned: false,
            panic_is_query: std::cell::Cell::new(false),
            recovery_epoch: 0,
            recovery_generation: 0,
            recovered_source: None,
            recovery_prebakes: None,
            #[cfg(any(test, feature = "test-support"))]
            injected_panic: std::cell::Cell::new(None),
            #[cfg(feature = "serial")]
            pending_serial: Vec::new(),
            #[cfg(feature = "midi")]
            pending_midi: Vec::new(),
            #[cfg(feature = "hydra")]
            staged_hydra: PendingHydra::None,
            #[cfg(feature = "hydra")]
            pending_hydra: PendingHydra::None,
            #[cfg(feature = "midi")]
            midi_oversized_route_reported: false,
            #[cfg(feature = "midi")]
            midi_output_limit_reported: false,
            #[cfg(feature = "osc")]
            pending_osc: Vec::new(),
            #[cfg(feature = "osc")]
            reported_osc_refusals: Vec::new(),
            #[cfg(feature = "osc")]
            osc_output_limit_reported: false,
            #[cfg(feature = "mqtt")]
            pending_mqtt: Vec::new(),
            #[cfg(feature = "mqtt")]
            reported_mqtt_refusals: Vec::new(),
            #[cfg(feature = "mqtt")]
            mqtt_output_limit_reported: false,
            #[cfg(feature = "osc")]
            last_osc_bus_values: std::collections::HashMap::new(),
            transport,
            scheduler,
            config,
            live_numbers: live_numbers::LiveNumbers::default(),
            last_source: None,
            #[cfg(feature = "vst")]
            plugins_live: AtomicBool::new(false),
            #[cfg(feature = "vst")]
            plugin_rate: std::sync::atomic::AtomicU32::new(0),
            #[cfg(feature = "vst")]
            ran_plugin_calls: false,
            #[cfg(feature = "vst")]
            plugins_to_load: Vec::new(),
            #[cfg(feature = "vst")]
            plugin_chains: OnceCell::new(),
            #[cfg(feature = "vst")]
            lanes: crate::vst::LaneTable::default(),
            score_engine: None,
            score_theme: None,
            #[cfg(feature = "vst")]
            plugin_look: None,
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            plugin_ahead: plugin_wait::PluginAhead::default(),
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            plugin_hold: None,
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            plugin_wait: true,
            preload_requested: 0,
            prebake_selects_variants: false,
            last_prebake_defined_names: Vec::new(),
            stop_when_silent: None,
            export_limiter: None,
            export_fader: Vec::new(),
            midi_export_options: rustel_smf::SmfOptions::default(),
            stems_export: false,
            input_warnings_reported: std::collections::BTreeSet::new(),
            refusals_reported: std::collections::BTreeSet::new(),
            plugin_lines_reported: std::collections::BTreeSet::new(),
            render_tail_secs: 0.0,
            score_cps,
            score_tempo_sets: 0,
            render_cycles: None,
            last_gap_log: None,
            #[cfg(feature = "device-audio")]
            audible_source: None,
            #[cfg(feature = "device-audio")]
            audio_confirmations: None,
            #[cfg(feature = "device-audio")]
            compensated_onsets: handover::CompensatedOnsets::default(),
            #[cfg(feature = "vst")]
            plugin_lead: (0.0, 0),
            #[cfg(feature = "vst")]
            cover_lead: (0.0, 0),
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            plan_lead: None,
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            takeover_added: 0.0,
            #[cfg(all(feature = "vst", feature = "device-audio"))]
            restart_lead: Arc::default(),
            #[cfg(all(feature = "device-audio", feature = "osc"))]
            osc_handed_out: handover::HandedOut::default(),
            #[cfg(all(feature = "device-audio", feature = "mqtt"))]
            mqtt_handed_out: handover::HandedOut::default(),
            #[cfg(all(feature = "device-audio", feature = "serial"))]
            serial_handed_out: handover::HandedOut::default(),
            #[cfg(all(
                feature = "device-audio",
                any(feature = "osc", feature = "mqtt", feature = "serial")
            ))]
            placed_presses: handover::PlacedPresses::default(),
            audio_input_channels: None,
            schedule_lead: 0.0,
            continuity_margin: None,
            #[cfg(any(feature = "device-audio", test))]
            replacement_headroom_floor: Duration::ZERO,
            live_sample_rate: None,
            requery_takeover_time: None,
            requery_takeover_cut: TakeoverCut::None,
            requery_anchor_time: None,
            requeried_generation: None,
            takeover_override: None,
            next_from_zero: false,
            next_origin: ScoreOrigin::Own,
            origins: origin::Origins::default(),
            newest_window: None,
            #[cfg(feature = "device-audio")]
            evaluated_cycle: 0.0,
            #[cfg(feature = "device-audio")]
            installed_cycle: 0.0,
            last_path: EvaluateSource::Pattern,
            last_play_iterations: 0,
            samples: None,
            default_samples_on_demand: DefaultSamplesOnDemand::Off,
            csound: OnceCell::new(),
            websocket_hub: None,
            import_sources: std::collections::BTreeMap::new(),
            import_errors: std::collections::BTreeMap::new(),
            direct_diagnostic_logging: rustel_voice::default_direct_diagnostic_logging(),
            pending_diagnostics: VecDeque::new(),
            pending_trigger_hooks: VecDeque::new(),
            core_settings_owned: false,
            core_settings_initialized: false,
            reported_query_throw: None,
            reported_callback_failure: None,
            #[cfg(any(feature = "device-audio", test))]
            pending_producer_turn: ProducerTurnRecord::default(),
        };
        session.sync_sample_duration_lookup();
        session.sync_soundfont_loader();
        Ok(session)
    }

    /// What the score that just evaluated asked a visuals window to draw,
    /// waiting for something to commit. Cleared into `pending_hydra` there.
    #[cfg(feature = "hydra")]
    pub(crate) fn promote_staged_hydra(&mut self) {
        match std::mem::take(&mut self.staged_hydra) {
            PendingHydra::None => {}
            staged => self.pending_hydra = staged,
        }
    }

    /// A score recovered from a failed evaluation draws nothing of its
    /// own: close the picture. A failed evaluation records none, so what is
    /// staged here is left from an earlier score and must not draw.
    #[cfg(feature = "hydra")]
    pub(crate) fn stage_hydra_close_when_unstaged(&mut self) {
        self.staged_hydra = PendingHydra::Clear;
    }

    /// The visuals program a committed score installed, if there is a new one.
    ///
    /// Drained by whichever product surface owns the window, beside
    /// [`Session::take_pending_midi`] and [`Session::take_pending_osc`]. An
    /// update whose program is empty is the instruction to close.
    #[cfg(feature = "hydra")]
    pub fn take_pending_hydra(&mut self) -> Option<Box<rustel_jsruntime::HydraCandidate>> {
        match std::mem::take(&mut self.pending_hydra) {
            PendingHydra::None => None,
            PendingHydra::Clear => Some(Box::default()),
            PendingHydra::Ready(candidate) => Some(candidate),
        }
    }

    /// Invoke any user-assigned Hydra `update` / `afterUpdate` hooks on the
    /// session thread under a 2 ms budget, routing any console logs or hook
    /// errors into the session diagnostics channel.
    #[cfg(feature = "hydra")]
    pub fn tick_hydra_hooks(&mut self) {
        let errors = self.js.run_hydra_hooks(Duration::from_millis(2));
        for line in self.js.take_logs() {
            self.report_diagnostic(
                "log",
                line.clone(),
                serde_json::json!({ "log": { "message": line } }),
            );
        }
        for message in errors {
            self.report_diagnostic(
                "hydra-hook",
                message.clone(),
                serde_json::json!({ "hydra_hook": { "message": message } }),
            );
        }
    }

    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Static Studio theme requested by the active score (`theme("...")`), if any.
    pub fn score_theme(&self) -> Option<&str> {
        self.score_theme.as_deref()
    }

    /// The host's live held-key table, if configured on this session.
    pub fn held_keys(&self) -> Option<&HeldKeys> {
        self.config.held_keys.as_ref()
    }

    /// Clear any queued `.onTriggerTime()` callbacks (for example on stop or
    /// generation replacement).
    pub fn clear_pending_trigger_hooks(&mut self) {
        self.pending_trigger_hooks.clear();
    }

    /// Invoke due `.onTriggerTime()` callbacks whose scheduled trigger time has
    /// arrived at `now`.
    pub fn flush_due_trigger_hooks(&mut self, now: f64) {
        if self.pending_trigger_hooks.is_empty() {
            return;
        }
        let active_generation = self.generation();
        let mut remaining = VecDeque::new();
        let mut fired = 0usize;
        let mut hook_errors = Vec::new();
        while let Some(entry) = self.pending_trigger_hooks.pop_front() {
            if entry.generation != active_generation {
                continue;
            }
            if entry.target_time <= now + 1e-6 && fired < MAX_LIVE_SCHEDULE_HOOKS_PER_TURN {
                let budget_left = MAX_LIVE_SCHEDULE_HOOKS_PER_TURN - fired;
                let slice = &entry.hooks[..entry.hooks.len().min(budget_left)];
                fired += slice.len();
                hook_errors.extend(self.js.invoke_schedule_hooks(
                    slice,
                    &entry.hap,
                    entry.target_time,
                    now,
                    entry.cps,
                    SCHEDULE_HOOK_BUDGET,
                ));
            } else {
                remaining.push_back(entry);
            }
        }
        self.pending_trigger_hooks = remaining;
        self.drain_schedule_hook_output(hook_errors);
    }

    pub(super) fn dispatch_live_schedule_hooks(
        &mut self,
        events: &[rustel_scheduler::Event],
        now: f64,
        cps: f64,
    ) {
        let mut fired = 0usize;
        let mut hook_errors = Vec::new();
        for event in events {
            let (Some(hooks), Some(hap)) =
                (event.schedule_hooks.as_deref(), event.hook_hap.as_ref())
            else {
                continue;
            };
            let event_cps = event.cps.unwrap_or(cps);
            let mut immediate = Vec::new();
            let mut deferred = Vec::new();
            for &hook in hooks {
                match hook.kind {
                    ScheduleHookKind::Schedule | ScheduleHookKind::Trigger => {
                        immediate.push(hook);
                    }
                    ScheduleHookKind::TriggerTime => {
                        if event.target_time <= now + 1e-6 {
                            immediate.push(hook);
                        } else {
                            deferred.push(hook);
                        }
                    }
                }
            }
            if !immediate.is_empty() && fired < MAX_LIVE_SCHEDULE_HOOKS_PER_TURN {
                let budget_left = MAX_LIVE_SCHEDULE_HOOKS_PER_TURN - fired;
                let slice = &immediate[..immediate.len().min(budget_left)];
                fired += slice.len();
                hook_errors.extend(self.js.invoke_schedule_hooks(
                    slice,
                    hap,
                    event.target_time,
                    now,
                    event_cps,
                    SCHEDULE_HOOK_BUDGET,
                ));
            }
            if !deferred.is_empty() {
                while self.pending_trigger_hooks.len() >= MAX_PENDING_TRIGGER_HOOKS {
                    self.pending_trigger_hooks.pop_front();
                }
                self.pending_trigger_hooks.push_back(PendingTriggerHook {
                    generation: event.generation,
                    target_time: event.target_time,
                    cps: event_cps,
                    hap: Arc::clone(&hap.0),
                    hooks: deferred,
                });
            }
        }
        self.drain_schedule_hook_output(hook_errors);
        self.flush_due_trigger_hooks(now);
    }

    fn drain_schedule_hook_output(&mut self, hook_errors: Vec<String>) {
        for line in self.js.take_logs() {
            self.report_diagnostic(
                "log",
                line.clone(),
                serde_json::json!({ "log": { "message": line } }),
            );
        }
        for message in hook_errors {
            self.report_diagnostic(
                "schedule-hook",
                message.clone(),
                serde_json::json!({ "schedule_hook": { "message": message } }),
            );
        }
    }

    /// The plugin chains of this session, made at the first use.
    #[cfg(feature = "vst")]
    pub(crate) fn chains(&self) -> &Arc<Mutex<crate::vst::Chains>> {
        &self.plugin_chains().chains
    }

    /// The slider-links flag of the chains, made with them.
    #[cfg(feature = "vst")]
    pub(crate) fn slider_links(&self) -> &Arc<AtomicBool> {
        &self.plugin_chains().slider_links
    }

    #[cfg(feature = "vst")]
    fn plugin_chains(&self) -> &PluginChains {
        self.plugin_chains.get_or_init(|| {
            let plugins = PluginChains::new();
            if !self.lanes.is_empty() || self.lanes.document() != 0 {
                crate::vst::score_changed(
                    &plugins.chains,
                    &self.lanes,
                    self.last_text(),
                    self.plugins_live(),
                );
            }
            plugins
        })
    }

    /// Ends the plan of the text before, when the session has chains: a
    /// session with none has no plan.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    pub(crate) fn forget_plugin_plan(&self) {
        if let Some(plugins) = self.plugin_chains.get() {
            crate::vst::forget_plan(&plugins.chains);
        }
    }

    /// The orchestra store of this session, made at the first use.
    pub(crate) fn csound(&self) -> &crate::csound::State {
        self.csound.get_or_init(|| {
            crate::csound::State::new(self.config.score_import_access.csound_allowed())
        })
    }

    /// Whether this session made its orchestra store. A store never made
    /// holds the empty snapshot that a new store holds.
    pub(crate) fn csound_made(&self) -> bool {
        self.csound.get().is_some()
    }

    /// Stage the orchestras of an evaluation. A score that asks for none,
    /// on a session that made no orchestra state, makes none: the answer
    /// is the `None` that an empty stage gives.
    pub(crate) fn csound_stage(
        &self,
        effects: &[rustel_jsruntime::CsoundSource],
    ) -> Result<Option<crate::csound::Candidate>, RuntimeError> {
        if effects.is_empty() && !self.csound_made() {
            return Ok(None);
        }
        self.csound()
            .stage(effects, &self.config.score_import_access)
    }

    /// Stage the orchestras of an evaluation on top of `accepted`, the
    /// snapshot of a recovery or a rollback. The stage waits for a store
    /// only when it has nothing to give a store: no source and an empty
    /// snapshot. A snapshot with an orchestra always reaches the store.
    pub(crate) fn csound_stage_from(
        &self,
        accepted: &crate::CsoundSnapshot,
        effects: &[rustel_jsruntime::CsoundSource],
    ) -> Result<Option<crate::csound::Candidate>, RuntimeError> {
        if effects.is_empty() && accepted.is_empty() && !self.csound_made() {
            return Ok(None);
        }
        self.csound()
            .stage_from_snapshot(accepted, effects, &self.config.score_import_access)
    }

    /// Commit a staged orchestra. `None` commits nothing, on a session that
    /// made no state.
    pub(crate) fn csound_commit(&self, candidate: Option<crate::csound::Candidate>) {
        if candidate.is_none() && !self.csound_made() {
            return;
        }
        self.csound().commit(candidate);
    }

    /// The score in play changed: the chains of its orchestra, if a session
    /// ever made one, end with it.
    pub(crate) fn csound_score_changed(&self) {
        if let Some(csound) = self.csound.get() {
            csound.score_changed();
        }
    }

    /// The errors of the orchestra store, none from a store never made.
    pub(crate) fn csound_take_errors(&self) -> Vec<String> {
        self.csound
            .get()
            .map_or_else(Vec::new, crate::csound::State::take_errors)
    }

    /// Drop what a store holds for a note that never plays. A store never
    /// made holds nothing.
    #[cfg(feature = "device-audio")]
    pub(crate) fn csound_discard(&self, controls: &rustel_audio::OscillatorControls) {
        if let Some(csound) = self.csound.get() {
            csound.discard(controls);
        }
    }

    /// Effective voice budget. Like other module settings, an explicit score
    /// value persists until another accepted score changes it.
    pub fn max_polyphony(&self) -> usize {
        self.max_polyphony_override()
            .unwrap_or(self.config.max_polyphony)
    }

    /// Explicit accepted score setting, independent of the host default.
    pub fn max_polyphony_override(&self) -> Option<usize> {
        self.js
            .with_runtime_settings(rustel_core::settings::max_polyphony)
    }

    /// Change the host default without overwriting an explicit score override.
    pub fn set_default_max_polyphony(&mut self, voices: usize) {
        self.config.max_polyphony = voices.clamp(1, rustel_audio::MAX_CONFIGURABLE_POLYPHONY);
    }

    /// Replace the origins that text may import scripts from. The next
    /// evaluation reads the new list.
    pub fn set_score_import_access(&mut self, access: ScoreImportAccess) {
        // A store made later takes the access from the config.
        if let Some(csound) = self.csound.get() {
            csound.set_allowed(access.csound_allowed());
        }
        self.config.score_import_access = access;
    }

    /// Replace what a score's `samples()`, images and videos may read. The
    /// next evaluation reads the new policy. A bank from a source the policy
    /// no longer allows is dropped, and none of its files loads again.
    pub fn set_score_sample_access(&mut self, access: ScoreSampleAccess) {
        if let Some(library) = self.sample_library() {
            library.withdraw_sources(&access);
        }
        self.config.score_sample_access = access;
        self.sync_sample_duration_lookup();
        self.sync_soundfont_loader();
    }

    /// Replace the `ws://` addresses that `websocket(url)` may connect to.
    /// Revoked connections close immediately; newly allowed addresses already
    /// named by the active score connect right away.
    pub fn set_score_websocket_access(&mut self, mut access: ScoreWebSocketAccess) {
        if self.websocket_hub.is_some() {
            access.enable_refused_tracking();
        }
        if let Some(hub) = &self.websocket_hub {
            hub.set_access(access.clone());
        }
        self.config.score_websocket_access = access;
    }

    /// Monotonic counter incremented whenever a WebSocket message updates a
    /// live value or a revoked socket clears its value. Zero until a score
    /// uses `websocket(url)`.
    pub fn websocket_changes(&self) -> u64 {
        self.websocket_hub.as_ref().map_or(0, |hub| hub.changes())
    }

    pub fn csound_snapshot(&self) -> crate::CsoundSnapshot {
        self.csound.get().map_or_else(
            crate::CsoundSnapshot::default,
            crate::csound::State::snapshot,
        )
    }

    pub fn restore_csound_snapshot(&mut self, snapshot: &crate::CsoundSnapshot) {
        // A store never made holds the empty snapshot already.
        if snapshot.is_empty() && !self.csound_made() {
            return;
        }
        self.csound().restore(snapshot)
    }

    /// Clear active SuperCollider lanes, chains, and MIDI/OSC registrations when
    /// switching away from a `.scd` score to another language.
    #[cfg(feature = "supercollider")]
    pub(crate) fn clear_supercollider_if_active(&self) {
        if let Some(csound) = self.csound.get() {
            csound.supercollider_state().clear_score_if_active();
        }
    }

    /// Snapshot `MIDIdef` / `MIDIFunc` bridge descriptors registered by the active `.scd` score.
    #[cfg(feature = "supercollider")]
    pub fn supercollider_midi_defs(&self) -> Vec<rustel_supercollider::MidiDefSpec> {
        self.csound
            .get()
            .map_or_else(Vec::new, |cs| cs.supercollider_state().midi_defs())
    }

    /// Snapshot `OSCdef` / `OSCFunc` bridge descriptors registered by the active `.scd` score.
    #[cfg(feature = "supercollider")]
    pub fn supercollider_osc_defs(&self) -> Vec<rustel_supercollider::OscDefSpec> {
        self.csound
            .get()
            .map_or_else(Vec::new, |cs| cs.supercollider_state().osc_defs())
    }

    /// Shared SuperCollider Post Window lines captured during the active `.scd` evaluation.
    #[cfg(feature = "supercollider")]
    pub fn supercollider_post_lines(&self) -> Arc<[String]> {
        self.csound
            .get()
            .map_or_else(|| Arc::from([]), |cs| cs.supercollider_state().post_lines())
    }

    /// Whether the active SuperCollider score owns persistent continuous nodes
    /// (`Ndef`, `{ ... }.play`, or imperative `Synth(...)`).
    #[cfg(feature = "supercollider")]
    pub fn has_supercollider_persistent(&self) -> bool {
        self.csound
            .get()
            .is_some_and(|cs| cs.supercollider_state().has_persistent())
    }

    /// Shared SuperCollider synth/proxy names aligned with `sc_synth` preset IDs.
    #[cfg(feature = "supercollider")]
    pub fn supercollider_preset_names(&self) -> Arc<[String]> {
        self.csound.get().map_or_else(
            || Arc::from([]),
            |cs| cs.supercollider_state().preset_names(),
        )
    }

    pub fn last_evaluate_source(&self) -> EvaluateSource {
        self.last_path
    }

    /// Exact source text that produced the active generation, when it came
    /// from a score evaluation rather than a directly installed Rust pattern.
    pub fn active_source(&self) -> Option<&str> {
        self.last_text()
    }

    /// [`Self::active_source`] with the language it was evaluated in.
    pub fn active_score(&self) -> Option<(&str, Language)> {
        self.last_source
            .as_ref()
            .map(|(source, language)| (source.as_ref(), *language))
    }

    fn last_text(&self) -> Option<&str> {
        self.last_source.as_ref().map(|(source, _)| source.as_ref())
    }

    /// Gives a live output the plugins of the process. From this call, the
    /// score of this session is the score of that output: an edit keeps the
    /// plugin copies of each chain it leaves as it was, and ends the copies
    /// of a chain that left. The plugins run at the sample rate of the
    /// output. The call is no score change: each commit tells the chains of
    /// this session its score. A session with no such output prepares no
    /// plugin copy, and its score changes do not reach the plugin host.
    /// Each session has chains of its own, and each render to a file has
    /// too.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    pub fn attach_plugins(&self, device: &rustel_audio::LiveScalarDevice) {
        self.attach_instruments(device);
    }

    /// Connects this session's instruments to a live output. The output
    /// publishes the lead of the plugin chains with each cutover, so a rewind
    /// restarts its first notes in time: see [`Self::plugin_lead`].
    #[cfg(feature = "device-audio")]
    pub fn attach_instruments(&self, device: &rustel_audio::LiveScalarDevice) {
        #[cfg(feature = "vst")]
        {
            self.set_plugin_rate(device.sample_rate());
            self.plugins_live
                .store(true, std::sync::atomic::Ordering::Relaxed);
            device.set_restart_lead(Arc::clone(&self.restart_lead));
        }
        device.set_insert_provider(self.csound().provider(false));
        let csound = self.csound().clone();
        #[cfg(feature = "vst")]
        let plugins = self.chains().clone();
        device.set_insert_names(Arc::new(move |turn: rustel_audio::InsertTurn| {
            // Only a plugin copy goes back by a release. A Csound copy is
            // busy while its worker runs.
            #[cfg(feature = "vst")]
            let mut chains = crate::vst::named_chains(&plugins, turn);
            #[cfg(not(feature = "vst"))]
            let mut chains = {
                let _ = turn;
                rustel_audio::InsertChains::default()
            };
            chains.named.extend(csound.named_chains());
            chains.named.sort_unstable();
            chains.named.dedup();
            chains
        }));
        // The output gives each copy the values the sliders of the score
        // move: see `Self::set_slider_value`.
        #[cfg(feature = "vst")]
        {
            let chains = self.chains().clone();
            let values = move |room| crate::vst::take_slider_values(&chains, room);
            device.set_insert_values(Arc::new(values));
        }
    }

    /// Gives the plugins the sample rate of the live output after a reopen
    /// of the output. A reopen is no new attach: see [`Self::attach_plugins`].
    /// The restart lead of the output takes the new rate too.
    #[cfg(feature = "vst")]
    pub fn set_plugin_rate(&self, sample_rate: u32) {
        self.plugin_rate
            .store(sample_rate, std::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "device-audio")]
        self.store_restart_lead();
    }

    /// The lead of the plugin chains of the score in play, in seconds: the
    /// notes of a chain with latency start this long before their onset, 1 s
    /// at most, so the chain plays in time with the other lanes. An edit, a
    /// start, a slider, a key and a clock steer take effect this long later,
    /// and a live producer schedules this long further ahead. The plan of a
    /// commit sets the lead. A look at the plugin copies and a live window
    /// raise it: see [`Self::plugins_pending`]. A Stop ends the lead, and so
    /// does [`Self::end_plugin_leads`]. 0 with no plugin.
    pub fn plugin_lead(&self) -> f64 {
        #[cfg(feature = "vst")]
        {
            self.lead_since_stop(self.plugin_lead)
        }
        #[cfg(not(feature = "vst"))]
        {
            0.0
        }
    }

    /// The lead of the plugin copies of the lanes that do not play now, of
    /// the cycles ahead and of a held text, in seconds. The cover of a live
    /// producer keeps room for it, so the first notes of such a lane find
    /// room for their lead. A Stop ends the lead. 0 with no plugin.
    fn cover_lead(&self) -> f64 {
        #[cfg(feature = "vst")]
        {
            self.lead_since_stop(self.cover_lead)
        }
        #[cfg(not(feature = "vst"))]
        {
            0.0
        }
    }

    /// `lead` in seconds, with the stop count of the transport when it was
    /// set: 0 after a later Stop.
    #[cfg(feature = "vst")]
    fn lead_since_stop(&self, (lead, stops): (f64, u64)) -> f64 {
        if stops == self.transport.stops() {
            lead
        } else {
            0.0
        }
    }

    /// Raises the lead of the plugin chains of the score in play to `lead`
    /// seconds: see [`Self::plugin_lead`]. After a Stop the lead starts from
    /// 0.
    #[cfg(feature = "vst")]
    fn raise_plugin_lead(&mut self, lead: f64) {
        if lead > self.plugin_lead() {
            self.plugin_lead = (lead, self.transport.stops());
            self.plugin_lead_changed();
        }
    }

    /// Raises the lead of the plugin copies that do not play now to `lead`
    /// seconds: see [`Self::cover_lead`]. After a Stop the lead starts from
    /// 0.
    #[cfg(feature = "vst")]
    fn raise_cover_lead(&mut self, lead: f64) {
        if lead > self.cover_lead() {
            self.cover_lead = (lead, self.transport.stops());
            self.sync_live_schedule_horizon();
        }
    }

    /// The commit of a text with a plan: the lead of the plan is the lead of
    /// the plugin chains of the score in play now, and the cover keeps room
    /// for it alone.
    #[cfg(feature = "vst")]
    fn set_plugin_leads(&mut self, lead: f64) {
        let stops = self.transport.stops();
        self.plugin_lead = (lead, stops);
        self.cover_lead = (lead, stops);
        self.plugin_lead_changed();
    }

    /// Ends the lead of the plugin chains and the lead the cover keeps room
    /// for, as a Stop ends them. A text that replaces a held start calls it:
    /// the held text never sounded, so its lead does not count. See
    /// [`Self::plugin_lead`].
    #[cfg(feature = "vst")]
    pub fn end_plugin_leads(&mut self) {
        self.set_plugin_leads(0.0);
    }

    /// The lead of the plugin chains changed, or a start set cycle zero:
    /// the cover of a live producer and the restart lead of the output
    /// follow the lead.
    #[cfg(feature = "vst")]
    fn plugin_lead_changed(&mut self) {
        #[cfg(feature = "device-audio")]
        self.store_restart_lead();
        self.sync_live_schedule_horizon();
    }

    /// Writes the lead of the plugin chains in frames at the rate of the
    /// output to the cell the output reads: see [`Self::attach_instruments`].
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    fn store_restart_lead(&self) {
        let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
        let frames = (self.plugin_lead() * f64::from(rate)).round() as u32;
        self.restart_lead
            .store(frames, std::sync::atomic::Ordering::Relaxed);
    }

    /// Takes the lead of the plan the commit seam made for a candidate, for
    /// its commit: see `Session::plugin_seam`. `None` for a commit with no
    /// seam.
    fn take_plan_lead(&mut self) -> Option<f64> {
        #[cfg(all(feature = "vst", feature = "device-audio"))]
        {
            self.plan_lead.take()
        }
        #[cfg(not(all(feature = "vst", feature = "device-audio")))]
        {
            None
        }
    }

    /// How much earlier a launch fires for the plugin chains, in seconds: the
    /// lead of the plugin chains of the score in play, or the lead of the
    /// copies of the text the arm of the launch prepared when that is larger.
    /// The call reads those copies again, so a copy that became ready during
    /// the countdown counts. See [`Self::plugin_lead`] and
    /// [`Self::prepare_reload`]. The notes of the launch then have room for
    /// their lead before its line. 0 with no plugin.
    pub fn takeover_headroom(&self) -> f64 {
        #[cfg(all(feature = "vst", feature = "device-audio"))]
        {
            let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
            let prepared = self.plugin_hold.as_ref();
            let prepared = prepared.map_or(0.0, |hold| hold.lead(rate));
            self.plugin_lead().max(prepared)
        }
        #[cfg(not(all(feature = "vst", feature = "device-audio")))]
        {
            self.plugin_lead()
        }
    }

    /// The lead the takeover of the newest commit or requery added for the
    /// plugin chains, in seconds: see [`Self::plugin_lead`]. A note of a
    /// chain with latency starts that long before the takeover, so the first
    /// window goes out that long before its takeover at the latest. Only the
    /// publication of a commit checks its freshness with it.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    pub(crate) fn takeover_lead(&self) -> f64 {
        self.takeover_added
    }

    /// The restart lead the live output publishes with its cutovers, in
    /// frames: see [`Self::attach_instruments`]. A restart moves a note of
    /// its first window up to this far after its target. 0 with no plugin.
    #[cfg(feature = "device-audio")]
    pub(crate) fn restart_lead_frames(&self) -> u64 {
        #[cfg(feature = "vst")]
        {
            u64::from(self.restart_lead.load(std::sync::atomic::Ordering::Relaxed))
        }
        #[cfg(not(feature = "vst"))]
        {
            0
        }
    }

    /// Sets the lead of the plugin chains of the score in play to `lead`
    /// seconds, as a look at copies with that latency sets it: see
    /// [`Self::plugin_lead`].
    #[cfg(all(feature = "vst", any(test, feature = "test-support")))]
    #[doc(hidden)]
    pub fn set_plugin_lead_for_test(&mut self, lead: f64) {
        self.plugin_lead = (lead, self.transport.stops());
        self.plugin_lead_changed();
    }

    /// Let scores the native tier proves skip JavaScript, or send every
    /// score to JavaScript, for tests and same-machine A/B.
    #[doc(hidden)]
    pub fn set_native_tier(&self, enabled: bool) {
        self.js.set_native_tier(enabled);
        if let Some(own) = self.parked_own_js.as_ref() {
            own.set_native_tier(enabled);
        }
    }

    /// Whether the last evaluated score ran on the native tier.
    #[doc(hidden)]
    pub fn evaluated_natively(&self) -> bool {
        self.js.evaluated_natively()
    }

    /// What evaluated the last score that this session evaluated with no
    /// error, or `None` before the first one. A front end shows it, so that
    /// an edit that moves a score to the script engine is seen.
    pub fn score_engine(&self) -> Option<ScoreEngine> {
        self.score_engine
    }

    /// Whether the script engine of this session started. It starts at the
    /// first score, prelude or import that needs JavaScript, and a session
    /// of native scores holds no script heap.
    pub fn script_engine_started(&self) -> bool {
        self.js.script_engine_started()
    }

    /// The active graph as its score built it, for tests that compare two
    /// builds of a score.
    #[doc(hidden)]
    pub fn active_pattern_for_test(&self) -> Option<rustel_core::Pattern> {
        self.js.active_graph_for_test()
    }

    /// The generation of the score of the last look of
    /// [`Self::plugins_pending`] at the plugin copies. `None` before the
    /// first look.
    #[cfg(all(feature = "vst", any(test, feature = "test-support")))]
    #[doc(hidden)]
    pub fn plugin_look_for_test(&self) -> Option<u64> {
        self.plugin_look.map(|(_, generation, _)| generation)
    }

    /// True when the score of this session plays through the plugins of a
    /// live output: see [`Self::attach_plugins`].
    #[cfg(feature = "vst")]
    pub fn plugins_live(&self) -> bool {
        self.plugins_live.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Gives each plugin copy of the score in play that did not start, or
    /// that faulted, one new try in the background, with no evaluation: see
    /// [`crate::vst::Host::retry`]. The update press of Studio on the text in
    /// play calls this. Gives the count of the tries that start. A session
    /// with no live output, and a score with no plugin chain in play, ask
    /// the plugin host nothing.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    pub fn retry_plugins(&self) -> usize {
        if !self.plugins_live() {
            return 0;
        }
        let rate = self.plugin_rate.load(std::sync::atomic::Ordering::Relaxed);
        crate::vst::retry(self.chains(), None, rate)
    }

    /// True when an evaluation of this session ran a plugin call. A plugin
    /// name in a comment, or in a branch that does not run, is not a call.
    #[cfg(feature = "vst")]
    pub fn ran_plugin_calls(&self) -> bool {
        self.ran_plugin_calls
    }

    /// The plugin names of the chains of the score in play and of the text
    /// the session plans, and of the copies each document at rest keeps, as
    /// the notes write them, each one time. A chain in its grace does not
    /// count: its lane left the text, or the lane lost the instrument or each
    /// plugin of the chain. A Stop ends only the chains of a closed document:
    /// see [`Self::end_closed_plugin_document`]. The other names stay while
    /// the transport is stopped. A caller that unloads the plugins no score
    /// uses keeps these plugins: also a plugin from a setup text, an import
    /// or a name the score computes. Empty for a session with no live
    /// output: see [`Self::attach_plugins`].
    #[cfg(feature = "vst")]
    pub fn plugin_names(&self) -> Vec<String> {
        if !self.plugins_live() {
            return Vec::new();
        }
        crate::vst::plugin_names(self.chains())
    }

    /// The next score texts of this session are of `document`: the key a
    /// caller gives each score text, as the scene id in Studio. The CLI and an
    /// embedder read in document 0. An open document that does not play is
    /// at rest: the plugin copies of its chains wait for its next play, so a
    /// document that plays again loads nothing. A document that plays for the
    /// first time shares the lanes of the score in play, with their copies.
    #[cfg(feature = "vst")]
    pub fn set_plugin_document(&mut self, document: u64) {
        self.lanes.set_reading(document);
    }

    /// The tab of `document` left. A document at rest gives its plugin
    /// copies back at once. The score in play plays on, and its copies end
    /// at the next Stop, or 5 s of play after another score plays: see
    /// [`Self::end_closed_plugin_document`]. Gives true when an engine holds
    /// a copy of a chain that ended while the transport is stopped: the
    /// output gives it back at its close. With the transport running, the
    /// output gives back the copy of each chain it does not name, and the
    /// call gives false.
    #[cfg(feature = "vst")]
    pub fn forget_plugin_document(&mut self, document: u64) -> bool {
        let live = self.plugins_live();
        if let Some(plugins) = self.plugin_chains.get() {
            let held =
                crate::vst::forget_document(&plugins.chains, &mut self.lanes, document, live);
            self.end_closed_plugin_document() || (held && self.transport.is_stopped())
        } else {
            self.lanes.forget(document);
            false
        }
    }

    /// Ends the plugin chains of each closed document while the transport
    /// is stopped: the chains of the closed score in play, and of a closed
    /// score in its 5 s. Gives true when an engine holds a copy of a chain
    /// that ended: the output gives it back at its close. With the transport
    /// running, nothing ends.
    #[cfg(feature = "vst")]
    pub fn end_closed_plugin_document(&self) -> bool {
        if !self.transport.is_stopped() {
            return false;
        }
        let live = self.plugins_live();
        // A session with no chains has none of a closed document.
        self.plugin_chains.get().is_some_and(|plugins| {
            crate::vst::end_closed_documents(&plugins.chains, &self.lanes, live)
        })
    }

    /// Keeps the plugin name of each plugin call an evaluation ran. `names`
    /// are the plugin names of those calls. The next look at the plugin
    /// copies loads these plugins: see [`Self::load_ran_plugins`]. A plugin
    /// call of the evaluation stays known, also in a session with no live
    /// output: see [`Self::ran_plugin_calls`].
    #[cfg(feature = "vst")]
    fn keep_ran_plugins(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        self.ran_plugin_calls = true;
        names.clone_into(&mut self.plugins_to_load);
    }

    /// Starts the load of the plugins the last evaluation ran, with no wait.
    /// A look at the plugin copies calls it after it asks the host for its
    /// copies. The plugin thread does one job at a time, so these loads come
    /// after the copies of the lanes that play. The load still starts before
    /// the first note of the plugin asks, also for a lane that does not play
    /// now. A name the host does not know while it reads the plugin folders
    /// waits for the next look: see [`crate::vst::load`]. Only a session
    /// with plugins on a live output loads a plugin: see
    /// [`Self::attach_plugins`].
    #[cfg(feature = "vst")]
    fn load_ran_plugins(&mut self) {
        if self.plugins_live() && !self.plugins_to_load.is_empty() {
            crate::vst::load(&mut self.plugins_to_load);
        }
    }

    /// Converts a note of this session for a live output, with no plugin
    /// chain: see [`crate::render::live_audio_event`]. A note of a shared
    /// session's score that plays through a plugin or an orchestra refuses. A live window gives
    /// the notes the voice took their chains after the conversion: see
    /// [`Self::chain_live_events`].
    fn live_audio_event(
        &self,
        onset: &OnsetEventJson,
        sample_rate: u32,
        cps: f64,
        samples: &dyn rustel_voice::SampleLookup,
    ) -> Result<rustel_audio::AudioEvent, rustel_voice::VoiceError> {
        if self.reaches_too_far(onset) {
            return Err(rustel_voice::VoiceError::InvalidControl(
                rustel_jsruntime::SHARED_SCORE_POLICY.into(),
            ));
        }
        if self.onset_reaches_host(onset) {
            let lookup = crate::csound::Lookup {
                samples,
                state: self.csound(),
            };
            crate::render::live_audio_event(onset, sample_rate, cps, &lookup, |_| None)
        } else {
            crate::render::live_audio_event(onset, sample_rate, cps, samples, |_| None)
        }
    }

    /// Gives each event of a live window the plugin chain of its note, in
    /// one assignment for the window: see [`crate::vst::assign`]. `onsets`
    /// are the onsets of `events`, in the same order. A note with no room
    /// for its chain plays with no plugin. With plugins on a live output,
    /// a slider that is the value of a plugin key of a note links to the
    /// parameter of its copy: see [`crate::vst::link_sliders`].
    ///
    /// With plugins on a live output, each stage of a chain also gets the
    /// latency of its copy at `sample_rate`: see [`crate::vst::latencies`].
    /// A note of a chain with latency starts early by that latency, 1 s at
    /// most, so the chain plays in time with the other lanes: the note
    /// converts again at the earlier time, with the sounds of `samples`. See
    /// [`crate::render::early_audio_event`]. The note takes its whole lead
    /// when the earlier time is at `reach` or after it, the first time the
    /// window reaches, in seconds, and in the first window of a rewind. Else
    /// it keeps its frame and plays late by the latency of its chain, in
    /// onset order. In the first window of an edit, a note before the
    /// takeover is a note the edit adds there: with no room for its lead, it
    /// does not play, and the edit sounds on its lane from the takeover on.
    /// In the first window of an edit, a note on or after the takeover frame
    /// also takes its whole lead when the earlier time is at or after the
    /// edge of that frame less the lead the takeover added: the takeover
    /// waited that lead for it. Each note of a chain with latency raises the
    /// lead of the plugin chains to the lead of its chain: see
    /// [`Self::plugin_lead`]. Gives the places of the events that do not
    /// play, in ascending order.
    #[cfg(feature = "vst")]
    pub(crate) fn chain_live_events(
        &mut self,
        events: &mut [rustel_audio::AudioEvent],
        onsets: &[&OnsetEventJson],
        samples: &dyn rustel_voice::SampleLookup,
        sample_rate: u32,
        reach: f64,
        window: LeadWindow,
    ) -> Vec<usize> {
        let live = self.plugins_live();
        let notes = onsets.iter().map(|onset| &onset.value);
        let chains = crate::vst::assign(self.chains(), &self.lanes, self.csound(), notes, live);
        let (mut known, mut left_out) = (Vec::new(), Vec::new());
        let events = events.iter_mut().zip(chains).zip(onsets);
        for (place, ((event, chain), onset)) in events.enumerate() {
            chain.apply(&mut event.controls, &mut event.gain);
            if !live {
                continue;
            }
            if let ValueJson::Raw(value) = &onset.value {
                let param_of =
                    |name: &str, key: &str| crate::vst::started()?.loaded(name)?.param(key);
                crate::vst::link_sliders(self.chains(), value, &event.controls, param_of);
            }
            let controls = &mut event.controls;
            let lead = crate::vst::latencies(self.chains(), controls, sample_rate, &mut known);
            if lead == 0 {
                continue;
            }
            // The cover grows by the lead, so the next notes of the chain
            // find room for it.
            let lead_secs = f64::from(lead) / f64::from(sample_rate);
            self.raise_plugin_lead(lead_secs);
            let start = onset.target_time - lead_secs;
            let onset_frame = crate::render::onset_frame_at(onset.target_time, sample_rate);
            // The takeover of an edit waits the lead it added, so a note on
            // or after its frame has that room before the frame.
            let reach = match window {
                LeadWindow::Edit(takeover, added) if onset_frame >= takeover => {
                    reach.min(crate::render::onset_frame_edge(takeover, sample_rate) - added)
                }
                _ => reach,
            };
            if start < reach && window != LeadWindow::Rewind {
                if matches!(window, LeadWindow::Edit(takeover, _) if onset_frame < takeover) {
                    left_out.push(place);
                }
                continue;
            }
            let cps = self.config.cps;
            let early =
                crate::render::early_audio_event(onset, event, lead, sample_rate, cps, samples);
            if let Some(early) = early {
                *event = early;
            }
        }
        left_out
    }

    /// The plugin chains of this session, for the tests of the chains.
    #[cfg(all(test, feature = "vst"))]
    pub(crate) fn chains_for_test(&self) -> &std::sync::Mutex<crate::vst::Chains> {
        self.chains()
    }

    /// The Csound chains of this session take the chain of each Csound note
    /// of a live window, after the plugin chains: see
    /// [`Self::chain_live_events`].
    fn record_csound_chains(&self, events: &[rustel_audio::AudioEvent]) {
        for event in events {
            self.csound().record_chain(&event.controls);
        }
    }

    pub fn generation(&self) -> u64 {
        self.transport.generation()
    }
}

/// The kinds of diagnostic this thread's sessions wrote straight to stderr,
/// for tests of the direct log (the queue has its own run dedupe, so
/// `take_diagnostics` cannot see a repeated record there).
#[cfg(test)]
mod direct_diagnostics_for_test {
    use std::cell::RefCell;

    thread_local! {
        static KINDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn record(kind: String) {
        KINDS.with(|kinds| kinds.borrow_mut().push(kind));
    }

    #[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
    pub(super) fn take() -> Vec<String> {
        KINDS.with(|kinds| std::mem::take(&mut *kinds.borrow_mut()))
    }
}

#[cfg(test)]
mod test_support {
    //! Fixtures shared by the session's test modules.

    use super::*;

    /// A session evaluating `source`, with its diagnostics kept for the test
    /// rather than printed.
    pub(super) fn quiet_session(source: &str) -> Session {
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        session.evaluate(source).expect("evaluate");
        session
    }

    /// The "query-threw" diagnostics reported since the last take.
    pub(super) fn warnings(session: &mut Session) -> Vec<String> {
        session
            .take_diagnostics()
            .into_iter()
            .filter(|diagnostic| diagnostic.kind == "query-threw")
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    /// A session whose scores may fetch samples from `origin`.
    pub(super) fn session_with_sample_origin(origin: &str) -> Session {
        let mut config = SessionConfig::default();
        config
            .score_sample_access
            .permit_source(origin)
            .expect("test sample origin");
        Session::with_config(config).expect("session")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// The first plugin note of the first cycle.
    #[cfg(feature = "vst")]
    pub(super) fn plugin_note(session: &Session) -> serde_json::Value {
        let report = session
            .query_report(Fraction::ZERO, Fraction::ONE)
            .expect("query");
        let values = report.haps.iter();
        let mut values = values.map(|hap| serde_json::to_value(&hap.value).expect("value"));
        let note = values.find(|value| value.get("vst").or(value.get("vsti")).is_some());
        note.expect("plugin note")
    }
    /// The chain of the first plugin note of the first cycle, as a window of
    /// the live output gives it.
    #[cfg(feature = "vst")]
    pub(super) fn plugin_chain(session: &Session) -> u64 {
        let note = ValueJson::Raw(plugin_note(session));
        let live = session.plugins_live();
        let chains = crate::vst::assign(
            session.chains(),
            &session.lanes,
            session.csound(),
            [&note],
            live,
        );
        match chains[..] {
            [crate::vst::NoteChain::Seat(seat)] => seat.chain,
            _ => panic!("plugin chain"),
        }
    }
    /// The fixture plugin in a new folder, as the only plugin folder of the
    /// process: no test reads the plugins or the presets of the machine. A
    /// new folder is a new plugin for the plugin host, so its first copy is
    /// not ready at once. One test at a time has the folder.
    #[cfg(all(feature = "vst", feature = "device-audio"))]
    pub(crate) fn fixture_plugins() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        pub(super) static FOLDER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = FOLDER.lock().unwrap_or_else(|poison| poison.into_inner());
        let folder = tempfile::tempdir().expect("plugin folder");
        rustel_vst3_fixture::install(folder.path());
        crate::vst::pin_standard_folders(vec![folder.path().to_path_buf()]);
        crate::vst::host().set_preset_folder(folder.path().join("presets"));
        (one, folder)
    }
    /// What sounds across a save at clock 11.9 with a 0.25 s continuity
    /// margin, as `(time, begin)`: the outgoing copies the device keeps
    /// (aimed before the takeover at 12.15) and all that the replacement
    /// emits. The outgoing score runs at one cycle a second, so cycle N is
    /// time N. With a `live_rate`, the save reads its takeover on a frame
    /// at that sample rate, as a live device does.
    pub(super) fn sounding_across_a_save(
        old: &str,
        new: &str,
        live_rate: Option<u32>,
    ) -> Vec<(f64, f64)> {
        let begin_of = |label: &str| -> f64 {
            let mut parts = label.splitn(2, '/');
            let n: f64 = parts.next().expect("numerator").parse().expect("numerator");
            let d: f64 = parts
                .next()
                .map_or(1.0, |d| d.parse().expect("denominator"));
            n / d
        };
        let mut session = Session::with_config(SessionConfig::default()).expect("session");
        session.evaluate(old).expect("initial score");
        session.restart_transport_at(0.0);
        session.set_schedule_lead(0.25);
        session.set_continuity_margin(0.25);
        session.live_sample_rate = live_rate;
        let cover = session.config.horizon + 0.25;
        let mut sounding = Vec::new();
        for _ in 0..10 {
            if session.scheduled_to_cycle() > 12.6 {
                break;
            }
            for event in session
                .schedule_through(11.9, 11.9 + cover)
                .expect("producer prefetch past the takeover")
            {
                if (11.9..12.15).contains(&event.target_time) {
                    sounding.push((event.target_time, begin_of(&event.whole_begin)));
                }
            }
        }
        assert!(
            session.scheduled_to_cycle() > 12.6,
            "test premise: prefetched past the takeover, got {}",
            session.scheduled_to_cycle()
        );
        session
            .reload_at(new, Language::Strudel, 11.9)
            .expect("the save");
        for step in 0..5 {
            let now = 11.9 + 0.1 * f64::from(step);
            for event in session
                .schedule_through(now, now + cover)
                .expect("replacement window")
            {
                sounding.push((event.target_time, begin_of(&event.whole_begin)));
            }
        }
        sounding.sort_by(|a, b| a.partial_cmp(b).expect("finite times"));
        sounding
    }
    pub(super) fn queried_parts(session: &Session) -> Vec<(Fraction, Fraction)> {
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query score")
            .into_iter()
            .map(|hap| (hap.part().begin, hap.part().end))
            .collect()
    }
    pub(super) fn shown_note(session: &Session) -> String {
        let haps = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query last-good");
        haps.iter()
            .map(|hap| hap.value.show())
            .collect::<Vec<_>>()
            .join(" ")
    }
    use super::*;
    use rustel_core::Value;
    pub(super) fn active_values(session: &Session) -> Vec<String> {
        session
            .js
            .query(Slot::Active, 0, Fraction::ZERO, Fraction::ONE)
            .expect("active graph remains queryable")
            .into_iter()
            .map(|hap| hap.value.show())
            .collect()
    }
    /// Long enough for Windows to finish refusing a closed loopback port.
    /// `wait_until_idle` returns immediately when work settles, so this is a
    /// deadline rather than an unconditional delay.
    pub(super) const LOOPBACK_REFUSAL_DEADLINE: Duration = Duration::from_secs(15);
    pub(super) const QUERY_SPIN_SOURCE: &str = r#"
      globalThis.__querySpin = true;
      new Pattern(state => {
        globalThis.__queryCalls = (globalThis.__queryCalls || 0) + 1;
        if (globalThis.__querySpin) {
          while (true) {}
        }
        return pure('recovered').query(state);
      })
    "#;
    pub(super) fn set_query_spin(session: &Session, spin: bool) {
        session
            .js
            .eval(if spin {
                "globalThis.__querySpin = true"
            } else {
                "globalThis.__querySpin = false"
            })
            .expect("set query spin flag");
    }
    #[cfg(feature = "midi")]
    pub(super) fn midi_collection_onset(onset_id: u64, value: serde_json::Value) -> OnsetEventJson {
        OnsetEventJson {
            onset_id,
            generation: 1,
            whole_begin: "0".into(),
            duration_secs: 0.25,
            target_time: 0.0,
            live_controls: [0; 4],
            ui_visuals: 0,
            cps: None,
            value: ValueJson::Raw(value),
            value_show: String::new(),
            non_finite_control: None,
            log_line: None,
            suppress_local_audio: false,
            is_part_update: false,
            whole_begin_cycle: crate::hap_json::CachedCycle::default(),
        }
    }
    /// A bind whose callback builds a nested callback graph on every
    /// invocation, and collects while doing so. Each nested `polyBind` adds a
    /// cell to the live `BridgeFrame`, a GC root, so the frame's lifetime
    /// sets how long those cells survive.
    pub(super) const NESTED_CALLBACK_SOURCE: &str = r#"pure('bd').polyBind(x => {
        __gc();
        globalThis.peakCells = Math.max(globalThis.peakCells || 0, __cellsLive());
        return pure(x).polyBind(y => pure(y).fast(2));
    })"#;
    pub(super) fn nested_callback_session() -> Session {
        let mut session = Session::new().expect("session");
        session.ensure_bindings().expect("bindings");
        session.js.install_gc_binding().expect("gc binding");
        session
            .evaluate(NESTED_CALLBACK_SOURCE)
            .expect("evaluate nested callback source");
        assert!(
            session.active_needs_host(),
            "the source must be impure, or this proves nothing about the host \
             scope"
        );
        session
    }
    /// The PEAK live-cell count observed from inside the callback while
    /// playback was running, plus how many cells the run created and how many
    /// onsets it scheduled.
    ///
    /// The peak is sampled by the callback while playback is active. After
    /// `play` returns the frame has already been dropped, hiding any growth
    /// caused by an overly broad frame lifetime.
    pub(super) fn peak_cells_during_play(duration_secs: f64) -> (u64, u64, usize) {
        let mut session = nested_callback_session();
        let created_before = rustel_jsruntime::cells_created();
        let report = session.play(duration_secs).expect("play");
        let peak = session
            .js
            .get_number("peakCells")
            .expect("the callback must have run and recorded a peak") as u64;
        let created = rustel_jsruntime::cells_created() - created_before;
        (created, peak, report.onsets.len())
    }
    #[test]
    fn every_session_config_field_is_validated() {
        // `play`'s loop bound is a sum that includes `horizon`, so an
        // infinite horizon would keep a two-second render from terminating.
        let bad = [
            (
                "horizon",
                SessionConfig {
                    horizon: f64::INFINITY,
                    ..Default::default()
                },
            ),
            (
                "horizon",
                SessionConfig {
                    horizon: f64::NAN,
                    ..Default::default()
                },
            ),
            (
                "horizon",
                SessionConfig {
                    horizon: 0.0,
                    ..Default::default()
                },
            ),
            (
                "horizon",
                SessionConfig {
                    horizon: -1.0,
                    ..Default::default()
                },
            ),
            // Shorter than the scheduler's smallest refill floor.
            (
                "horizon",
                SessionConfig {
                    horizon: 0.0005,
                    ..Default::default()
                },
            ),
            (
                "horizon",
                SessionConfig {
                    horizon: 1e12,
                    ..Default::default()
                },
            ),
            (
                "cps",
                SessionConfig {
                    cps: 0.0,
                    ..Default::default()
                },
            ),
            (
                "cps",
                SessionConfig {
                    cps: f64::INFINITY,
                    ..Default::default()
                },
            ),
            (
                "cps",
                SessionConfig {
                    cps: f64::NAN,
                    ..Default::default()
                },
            ),
            (
                "cps",
                SessionConfig {
                    cps: -1.0,
                    ..Default::default()
                },
            ),
            (
                "sample_rate",
                SessionConfig {
                    sample_rate: 0,
                    ..Default::default()
                },
            ),
            (
                "channels",
                SessionConfig {
                    channels: 0,
                    ..Default::default()
                },
            ),
        ];
        for (field, config) in bad {
            assert!(
                Session::with_config(config).is_err(),
                "an invalid {field} was accepted; every config field feeds a \
                 loop bound, a divisor or an allocation"
            );
        }
        // ...and the default is of course still valid.
        assert!(Session::with_config(SessionConfig::default()).is_ok());
    }
    #[cfg(feature = "device-audio")]
    pub(super) fn loading_prefill_fixture() -> (
        Session,
        crate::LiveFileProducer,
        Arc<crate::samples::SampleLibrary>,
    ) {
        let library = Arc::new(crate::samples::SampleLibrary::with_loading_sample_for_test(
            "heldsample",
        ));
        let mut session = Session::with_config(SessionConfig {
            cps: 1.0,
            horizon: 0.5,
            ..Default::default()
        })
        .expect("session");
        session.samples = Some(Arc::clone(&library));
        session.set_direct_diagnostic_logging(false);
        session.set_schedule_lead(0.0);
        session.set_continuity_margin(0.0);
        session.evaluate_mini("~").expect("initial silent source");
        session.restart_transport_at(0.0);
        let mut producer =
            crate::LiveFileProducer::unwatched(Duration::from_millis(2)).expect("producer");
        let initial = producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("initial prefill must not publish a replacement"),
                |_| panic!("initial rest emitted audio"),
            )
            .expect("initial silent prefill");
        assert_eq!(
            (initial.scheduled, initial.pushed, initial.pending),
            (0, 0, 0)
        );
        assert!(
            session.audible_source.is_none(),
            "no output receipt is bound"
        );
        let _ = producer.producer_load_snapshot();
        (session, producer, library)
    }
    /// The loading fixture with a silent audible score published, ready for
    /// a rewind to replace it: `(session, producer, library)`.
    #[cfg(feature = "device-audio")]
    pub(super) fn rewind_hold_fixture() -> (
        Session,
        crate::LiveFileProducer,
        Arc<crate::samples::SampleLibrary>,
    ) {
        let (mut session, mut producer, library) = loading_prefill_fixture();
        let before = session.generation();
        let old = rustel_core::controls::ControlSpec::new(["s"])
            .pattern(&rustel_mini::mini("~").expect("silent old score"));
        session.set_pattern(old).expect("old silent score");
        session.restart_transport_at(0.0);
        let mid = session.generation();
        producer.arm_replacement(before, mid);
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| {},
                |_| panic!("silence emitted audio"),
            )
            .expect("silent old score publishes");
        session
            .mark_audible_generation(mid)
            .expect("injected replay-policy target");
        (session, producer, library)
    }
    /// A parked rewind held on a loading sample, ready for a test to take
    /// turns against: the replacement is armed and its first turn has
    /// queried, refused for loading, and parked.
    #[cfg(feature = "device-audio")]
    pub(super) fn parked_rewind_fixture() -> (
        Session,
        crate::LiveFileProducer,
        Arc<crate::samples::SampleLibrary>,
    ) {
        let (mut session, mut producer, library) = rewind_hold_fixture();
        let rewinding = session.generation();
        session.start_next_from_zero();
        session
            .reload_at("s(\"heldsample*4\")", Language::Strudel, 0.0)
            .expect("native sound replacement");
        let after = session.generation();
        producer.arm_replacement(rewinding, after);
        let refusals_before = producer.producer_load_snapshot().atomic_refusals;
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("a held rewind published"),
                |_| panic!("a held rewind emitted audio"),
            )
            .expect("the rewind holds quietly");
        assert!(producer.cut_takeover_deferred_for_loading());
        assert_eq!(
            producer.producer_load_snapshot().atomic_refusals - refusals_before,
            1,
            "the first turn queried and held"
        );
        (session, producer, library)
    }
    #[cfg(feature = "device-audio")]
    pub(super) fn check_loading_prefill_queued_progress(external: bool) {
        let (mut session, mut producer, library) = loading_prefill_fixture();
        let before = session.generation();
        let pattern = rustel_core::fastcat(
            (0..4)
                .map(|index| {
                    let mut controls = vec![("s".into(), Value::Str("heldsample".into()))];
                    if external && index == 3 {
                        controls.push(("note".into(), Value::F64(60.0)));
                        controls.push(("midiport".into(), Value::Str("test-port".into())));
                    }
                    rustel_core::pure(Value::object(controls))
                })
                .collect(),
        );
        session.set_pattern(pattern).expect("native queued pattern");
        session.restart_transport_at(0.0);
        let after = session.generation();
        producer.arm_replacement(before, after);
        session.scheduler.set_horizon(1.0);
        assert_eq!(
            session.scheduler.tick(&VirtualClock::new(0.0)),
            rustel_scheduler::TickStatus::Filled
        );
        session.scheduler.set_horizon(0.5);
        assert_eq!(session.scheduler.queued(), 4);
        let first = producer.step_unwatched_with_clock_and_cutover(
            &mut session,
            || 0.0,
            48_000,
            |_, _, _| panic!("loading first transfer must not publish"),
            |_| panic!("loading first transfer emitted audio"),
        );
        let first = first.expect("loading hold is a quiet turn");
        assert_eq!((first.scheduled, first.pushed, first.pending), (0, 0, 0));
        assert!(
            !producer.cut_takeover_deferred_for_loading(),
            "an edit's loading hold has no line cut to withdraw"
        );
        assert_eq!(session.scheduler.queued(), 1);
        assert!(!session.has_pending_external_output());
        let first_record = producer.producer_load_snapshot();
        assert_eq!(first_record.query_span_millicycles, 0);
        assert_eq!(first_record.scheduler_events, 0);
        assert_eq!(first_record.refused_voices, 3);
        if !external {
            library.finish_loading_sample_for_test();
            assert_eq!(library.take_ready().len(), 1);
        }
        let mut published = Vec::new();
        let mut audio = Vec::new();
        let step = producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.3,
                48_000,
                |generation, frame, _cut| published.push((generation, frame)),
                |event| {
                    audio.push(event);
                    true
                },
            )
            .expect("queued output completes prefill without another query");
        assert!(!producer.cut_takeover_deferred_for_loading());
        let record = producer.producer_load_snapshot();
        assert_eq!(record.query_span_millicycles, 0);
        assert_eq!(record.scheduler_events, 0);
        let expected = usize::from(!external);
        assert_eq!(record.converted_audio_events, expected as u64);
        assert_eq!(record.refused_voices, u64::from(external));
        assert_eq!(
            (step.scheduled, step.pushed, step.pending),
            (expected, expected, 0)
        );
        assert_eq!(audio.len(), expected);
        assert!(audio.iter().all(|event| event.target_frame == 36_000));
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].0, after);
        assert_eq!(session.scheduler.queued(), 0);
        #[cfg(feature = "midi")]
        if external {
            let intents = session.take_pending_midi();
            assert_eq!(intents.len(), 1);
            assert_eq!(intents[0].target_time, 0.75);
            assert_eq!(intents[0].generation, after);
            assert!(!rustel_midi::plan(&intents[0].controls, intents[0].duration_secs).is_empty());
        }
    }
    #[cfg(feature = "device-audio")]
    pub(super) fn check_unconfirmed_prefill_rollback(
        source_a: &str,
        source_b: &str,
        mini: bool,
        delayed_b: bool,
    ) {
        use rustel_audio::device::ManualLiveOutput;

        let mut session = Session::with_config(SessionConfig {
            cps: 1.0,
            horizon: 0.5,
            sample_rate: 48_000,
            ..SessionConfig::default()
        })
        .expect("session");
        session.set_direct_diagnostic_logging(false);
        session.set_schedule_lead(0.0);
        session.set_continuity_margin(0.0);
        // Each score is of a document of its own.
        #[cfg(feature = "vst")]
        session.set_plugin_document(1);
        if mini {
            session.evaluate_mini(source_a).expect("source A");
        } else {
            session.evaluate(source_a).expect("source A");
        }
        let mut output = ManualLiveOutput::new(48_000, session.generation()).expect("output");
        session
            .bind_audio_confirmations(output.device().confirmations())
            .expect("bind output confirmations");
        let mut producer =
            crate::LiveFileProducer::unwatched(Duration::from_millis(2)).expect("producer");
        let pump = |session: &mut Session,
                    producer: &mut crate::LiveFileProducer,
                    output: &ManualLiveOutput| {
            let device = output.device();
            producer.step_unwatched_with_clock_and_cutover(
                session,
                || device.clock_seconds(),
                48_000,
                |generation, takeover, cut| device.set_generation(generation, takeover, cut),
                |event| device.push(event),
            )
        };

        // A reaches the same DSP and host-copy body used by live devices.
        // No marker or manually advanced frame counter stands in for it.
        let mut pcm = [0.0_f32; 256];
        let mut nonzero = false;
        for _ in 0..512 {
            pump(&mut session, &mut producer, &output).expect("A continuation");
            output.render(&mut pcm);
            assert!(pcm.iter().all(|sample| sample.is_finite()));
            nonzero |= pcm.iter().any(|sample| *sample != 0.0);
        }
        let copied_a = output.device().report();
        assert!(copied_a.submitted_frames > 0 && copied_a.callbacks > 0);
        assert_eq!(nonzero, !mini, "audible and valid-silence fixture controls");
        assert_eq!(copied_a.accepted_events > 0, !mini);

        let transport = session.transport();
        let now = output.device().clock_seconds();
        producer
            .shield_reload_with_clock(
                &mut session,
                || now,
                48_000,
                |event| output.device().push(event),
            )
            .expect("A shield");
        let generation_a = session.generation();
        #[cfg(feature = "vst")]
        session.set_plugin_document(2);
        let generation_b = session
            .reload_with_clock_cancellable(
                source_b,
                if mini {
                    Language::Mini
                } else {
                    Language::Strudel
                },
                transport.stopped_flag(),
                || now,
            )
            .expect("B evaluates");
        producer.arm_replacement(generation_a, generation_b);
        let prefill = pump(&mut session, &mut producer, &output).expect("B prefill");
        assert_eq!(output.device().generation(), generation_b);
        assert_eq!(prefill.pushed > 0, !mini);
        assert_eq!(
            output.device().report().submitted_frames,
            copied_a.submitted_frames
        );

        // The host is deliberately not invoked for B. C is a valid score,
        // but its bare string haps cannot become scalar voice objects.
        #[cfg(feature = "vst")]
        session.set_plugin_document(3);
        let generation_c = session
            .reload_with_clock_cancellable(
                "\"c4*64\"",
                Language::Strudel,
                transport.stopped_flag(),
                || now,
            )
            .expect("C installs before conversion");
        assert!(generation_c > generation_b);
        producer.arm_replacement(generation_b, generation_c);
        let output = std::cell::RefCell::new(output);
        let mut copied_b = false;
        let refusal = producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || {
                    // This clock is sampled AFTER turn-entry receipt draining,
                    // with Session already at C. B completes while that failing
                    // turn is in progress; rollback itself must drain the result.
                    if delayed_b && !copied_b {
                        for _ in 0..512 {
                            output.borrow_mut().render(&mut pcm);
                            assert!(pcm.iter().all(|sample| sample.is_finite()));
                        }
                        copied_b = true;
                    }
                    output.borrow().device().clock_seconds()
                },
                48_000,
                |generation, takeover, cut| {
                    output
                        .borrow()
                        .device()
                        .set_generation(generation, takeover, cut)
                },
                |event| output.borrow().device().push(event),
            )
            .expect_err("C refuses its nonempty first conversion window")
            .to_string();
        assert!(
            refusal.contains("scalar audio refused every onset"),
            "{refusal}"
        );
        assert!(
            refusal.contains("expected hap.value to be an object"),
            "{refusal}"
        );
        assert_eq!(
            output.borrow().device().report().submitted_frames > copied_a.submitted_frames,
            delayed_b
        );
        assert_eq!(
            session.active_source(),
            Some(if delayed_b { source_b } else { source_a }),
            "only a copied window may select its retained rollback source"
        );
        // The rollback reads the score it puts back in the document of that
        // score. A mini score reads no lane.
        #[cfg(feature = "vst")]
        if !mini {
            let document = if delayed_b { 2 } else { 1 };
            assert_eq!(session.lanes.document(), document);
        }
    }
    #[test]
    fn max_polyphony_is_transactional_and_isolated_per_session() {
        assert_eq!(
            rustel_core::settings::MAX_CONFIGURABLE_POLYPHONY,
            rustel_audio::MAX_CONFIGURABLE_POLYPHONY
        );
        let mut first = Session::with_config(SessionConfig {
            max_polyphony: 192,
            ..Default::default()
        })
        .expect("session");
        let second = Session::new().expect("independent session");
        assert_eq!(first.max_polyphony(), 192);
        assert_eq!(first.max_polyphony_override(), None);
        assert_eq!(second.max_polyphony(), 128);
        first
            .evaluate("setMaxPolyphony(256); s('sine')")
            .expect("valid override");
        assert_eq!(first.max_polyphony(), 256);
        first.set_default_max_polyphony(64);
        assert_eq!(
            first.max_polyphony(),
            256,
            "host defaults do not replace score settings"
        );
        first.evaluate("s('sine')").expect("next score");
        assert_eq!(
            first.max_polyphony(),
            256,
            "omitting a module setter preserves it"
        );
        assert!(
            first
                .evaluate("setMaxPolyphony(4); throw new Error('reject')")
                .is_err()
        );
        assert_eq!(
            first.max_polyphony(),
            256,
            "failed evaluation is transactional"
        );
        assert_eq!(second.max_polyphony(), 128);
        first
            .evaluate("setMaxPolyphony(4); s('sine')")
            .expect("accepted replacement");
        assert_eq!(first.max_polyphony(), 4);
        assert_eq!(first.max_polyphony_override(), Some(4));
    }
    #[test]
    fn max_polyphony_rejects_invalid_score_values_without_changing_last_good() {
        let mut session = Session::new().expect("session");
        session
            .evaluate("setMaxPolyphony(192); s('sine')")
            .expect("score");
        let generation = session.generation();
        for bad in [
            "", "0", "-1", "1.5", "257", "512", "NaN", "Infinity", "'64'", "null", "true",
        ] {
            let source = format!("setMaxPolyphony({bad}); s('sine')");
            let error = session.evaluate(&source).expect_err(&source);
            assert!(error.to_string().contains("setMaxPolyphony"), "{error}");
            assert_eq!(session.max_polyphony(), 192, "{source}");
            assert_eq!(session.generation(), generation, "{source}");
        }
        for voices in [0, 257, usize::MAX] {
            assert!(
                Session::with_config(SessionConfig {
                    max_polyphony: voices,
                    ..Default::default()
                })
                .is_err()
            );
        }
    }
    pub(super) fn default_voicing_value() -> Value {
        let mut controls = rustel_core::OrderedMap::new();
        controls.insert("chord".into(), Value::Str("C7".into()));
        Value::list(
            rustel_core::voicings::render_voicing(&controls).expect("configured C7 voicing"),
        )
    }
    pub(super) fn default_voicing_size_pattern() -> Pattern {
        rustel_core::state_signal(|_| default_voicing_value())
    }
    pub(super) fn session_core_settings(
        session: &Session,
    ) -> (
        rustel_core::rng::RngMode,
        rustel_core::compose::Alignment,
        usize,
    ) {
        session.js.with_runtime_settings(|| {
            let mut controls = rustel_core::OrderedMap::new();
            controls.insert("chord".into(), Value::Str("C7".into()));
            (
                rustel_core::rng::rng_mode(),
                rustel_core::compose::default_alignment(),
                rustel_core::voicings::render_voicing(&controls)
                    .expect("configured C7 voicing")
                    .len(),
            )
        })
    }
}
