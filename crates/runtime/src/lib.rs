//! Headless Session API and shared helpers for the `rustel` CLI.
//!
//! This crate connects the transpiler, QuickJS host, pattern query engine,
//! scheduler, and audio renderer. It supports deterministic offline rendering
//! and optional CPAL playback with file-watched live reloads.

/// Forward selected [`rustel_voice::SampleLookup`] methods to `self.$field`.
macro_rules! delegate_sample_lookup_methods {
    ($field:tt; $($method:ident),+ $(,)?) => {
        $(crate::delegate_sample_lookup_methods!(@one $field, $method);)+
    };
    (@one $field:tt, resolve) => {
        fn resolve(&self, s: &str, n: f64, midi: f64) -> rustel_voice::SampleResolution {
            self.$field.resolve(s, n, midi)
        }
    };
    (@one $field:tt, time_stretch) => {
        fn time_stretch(
            &self,
            s: &str,
            n: f64,
            midi: f64,
            region: rustel_audio::time_stretch::Region,
            ratio: f64,
        ) -> rustel_voice::SampleResolution {
            self.$field.time_stretch(s, n, midi, region, ratio)
        }
    };
    (@one $field:tt, note_range) => {
        fn note_range(&self, s: &str, n: f64) -> Option<(f64, f64)> {
            self.$field.note_range(s, n)
        }
    };
    (@one $field:tt, bus_names) => {
        fn bus_names(&self) -> Option<&rustel_voice::BusNames> {
            self.$field.bus_names()
        }
    };
    (@one $field:tt, insert) => {
        fn insert(
            &self,
            request: &rustel_voice::PluginRequest<'_>,
        ) -> Result<Option<rustel_audio::InsertControls>, String> {
            self.$field.insert(request)
        }
    };
    (@one $field:tt, insert_param) => {
        fn insert_param(&self, name: &str, instrument: bool, param: &str) -> Option<(u32, f64)> {
            self.$field.insert_param(name, instrument, param)
        }
    };
    (@one $field:tt, insert_speech) => {
        fn insert_speech(
            &self,
            request: &rustel_voice::SpeechRequest<'_>,
        ) -> Result<rustel_voice::SampleResolution, String> {
            self.$field.insert_speech(request)
        }
    };
    (@one $field:tt, csound) => {
        fn csound(
            &self,
            request: &rustel_voice::CsoundRequest<'_>,
        ) -> Result<rustel_audio::InsertControls, String> {
            self.$field.csound(request)
        }
    };
    (@one $field:tt, supercollider) => {
        fn supercollider(
            &self,
            request: &rustel_voice::ScVoiceRequest<'_>,
        ) -> Result<rustel_audio::InsertControls, String> {
            self.$field.supercollider(request)
        }
    };
    (@one $field:tt, has_supercollider_synth) => {
        fn has_supercollider_synth(&self, name: &str, target_time: f64) -> bool {
            self.$field.has_supercollider_synth(name, target_time)
        }
    };
    (@one $field:tt, supercollider_consumed_controls) => {
        fn supercollider_consumed_controls(
            &self,
            value: &serde_json::Map<String, serde_json::Value>,
            target_time: f64,
        ) -> rustel_voice::ScConsumedControls {
            self.$field.supercollider_consumed_controls(value, target_time)
        }
    };
}
pub(crate) use delegate_sample_lookup_methods;

/// Replacing a file's contents in one rename.
mod atomic_file;
pub use atomic_file::replace_file_bytes;
/// Immediate sample and synth audition shared by Studio and CLI integrations.
#[cfg(feature = "device-audio")]
pub mod audition;
mod capabilities;
mod capability_report;
mod csound;
pub use csound::CsoundSnapshot;
/// Shared configuration, session, and sample-cache directory rules.
pub mod config_dir;
#[cfg(feature = "device-audio")]
mod engine_pressure;
/// Handing freed heap back to the operating system.
pub mod free_memory;
/// Polling gamepad devices and publishing their state for scores.
#[cfg(feature = "gamepad")]
pub mod gamepad;
mod hap_json;
/// Ableton Link sync: the session's tempo and transport, shared with
/// whatever else on the network speaks it. No feature gates it; the
/// protocol is plain UDP and the port is off until a set asks for it.
pub mod link;
/// Keeping macOS's view of the MIDI ports current; a no-op elsewhere.
#[cfg(feature = "midi")]
pub mod midi_hotplug;
#[cfg(feature = "supercollider")]
mod supercollider;
/// Progress lines on stderr are text for a person unless the run asked
/// for JSON, in which case they are JSON objects - one or the other.
pub fn set_progress_json(on: bool) {
    render::set_progress_json(on);
}
#[cfg(feature = "hydra")]
pub mod hydra;
#[cfg(feature = "hydra")]
mod hydra_input;
pub mod lint;
#[cfg(feature = "device-audio")]
mod live;
#[cfg(feature = "midi")]
pub mod midi_bridge;
/// MIDI clock sync: 24 ppq ticks out to the hardware, and a follower that
/// keeps the scheduler on a clock coming in. Shared by the live command and
/// the studio, because both drive the same scheduler.
#[cfg(feature = "midi")]
pub mod midi_clock;
mod midi_export;
#[cfg(feature = "midi")]
pub mod midi_input;
mod midi_onset;
#[cfg(feature = "mqtt")]
pub mod mqtt_bridge;
mod native_language;
#[cfg(feature = "osc")]
pub mod osc_bridge;
mod process_stats;
mod producer;
/// Product names shared by configuration, diagnostics, and CLI help.
pub mod product;
/// Unified reference catalog exposed without requiring consumers to depend on `rustel-jsruntime`.
pub mod reference;
mod render;
pub mod sample_fetch;
pub mod sample_server;
pub mod samples;
/// The shared "is this a valid score" answer behind `check` and
/// `query`: the static lint plus a fallback-free dry evaluation.
pub mod score_check;
mod score_import;
#[cfg(feature = "serial")]
pub mod serial_bridge;
mod session;
/// Recording and replaying a live-coding set (`--save-session` / `replay`).
#[cfg(feature = "session-log")]
pub mod session_log;
pub mod settings;
/// Reading sound names out of score TEXT, so warming covers what a query
/// cannot see: lanes commented out for later, and muted `_$:` lanes.
pub mod sounds;
/// The standard output of the process, kept clear of plugin text.
pub mod stdio;
/// Showing untrusted text on a terminal as visible characters only.
pub mod terminal_text;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;
/// Producer-side audio reduction for terminal scopes and spectra.
pub mod ui_analysis;
/// Bounded, versioned live-editor event protocol.
pub mod ui_events;
pub mod updates;
/// A video container's picture as thumbnails, for the `video()` painters.
#[cfg(feature = "video")]
pub mod video;
#[cfg(feature = "vst")]
pub mod vst;
mod watch;
/// Permission-gated WebSocket JSON input behind `websocket(url)`.
pub mod websocket;

pub use capabilities::{
    AccelerationPreference, AccelerationPreferenceParseError, AudioHost, AudioInputFacts,
    AudioOutputFacts, AudioSampleFormat, AudioStreamFacts, CapabilityId, CapabilityReason,
    CapabilityRegistry, CapabilityStatus, CpuArchitecture, CpuFeatureId, CpuFeatureSet,
    CpuFeatureStatus, DspDispatch, capability_registry, capability_registry_for,
    capability_registry_for_dispatch, capability_registry_with_audio, detected_cpu_features,
};
pub use capability_report::{
    CAPABILITY_REPORT_SCHEMA_VERSION, CapabilityAudioHostV1, CapabilityAudioInputV1,
    CapabilityAudioV1, CapabilityBuildV1, CapabilityCpuFeatureV1, CapabilityCpuV1,
    CapabilityReportContext, CapabilityReportV1, CapabilityRuntimeV1, CapabilitySafetyFacts,
    CapabilitySafetyV1, CapabilityStatusV1,
};
#[cfg(feature = "device-audio")]
pub use engine_pressure::{
    ENGINE_PRESSURE_SCHEMA_VERSION, EnginePressureAssetQueuesV1, EnginePressureCause,
    EnginePressureDeviceV1, EnginePressureDspV1, EnginePressureLevel, EnginePressureMonitor,
    EnginePressurePoolValuesV1, EnginePressurePoolsV1, EnginePressureProcessV1,
    EnginePressureQueueV1, EnginePressureQueuesV1, EnginePressureReportContext,
    EnginePressureReportV1, EnginePressureSchedulerV1, EnginePressureSnapshot,
    EnginePressureStatusV1, EnginePressureVoicesV1,
};
pub use hap_json::{
    BenchMetrics, HapJson, MidiExportReport, OnsetEventJson, PlayReport, QueryReport, RenderReport,
    SpanJson, ValueJson, haps_to_json,
};

/// The stack every thread gets if it will build a JavaScript runtime and query
/// through it.
///
/// A query recurses once per graph node, and `MAX_PATTERN_DEPTH` admits 512 of
/// them: roughly 24 MiB of debug-profile frames, more than the platform
/// default on any of the three targets. QuickJS measures its own budget
/// against this same stack. `MAX_JS_STACK_BYTES` must fit inside what the
/// thread owns, or a call QuickJS means to refuse with `RangeError` overflows
/// the stack first. The assertion below checks that fit. A thread that uses
/// the default stack size can turn a diagnosed refusal into a segmentation
/// fault.
pub const QUERY_WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

const _: () = assert!(
    QUERY_WORKER_STACK_BYTES > rustel_jsruntime::MAX_JS_STACK_BYTES,
    "a query worker's stack must be larger than the budget QuickJS measures against it"
);

/// Bound on the writes an output bridge holds for one port whose open is
/// still in flight. MIDI and serial both hold a score's onsets while a slow
/// device opens, and share the one ceiling so the two cannot drift apart.
#[cfg(any(feature = "midi", feature = "serial"))]
pub(crate) const MAX_PENDING_OPEN_WRITES_PER_PORT: usize = 1024;
#[cfg(feature = "hydra")]
pub use hydra::{HydraBridge, HydraUpdate, audio_frame as hydra_audio_frame};
#[cfg(feature = "device-audio")]
pub use live::{LiveFileProducer, LiveProducerStep};
#[cfg(feature = "mqtt")]
pub use mqtt_bridge::ScoreMqttAccess;
#[cfg(feature = "osc")]
pub use osc_bridge::ScoreOscAccess;
pub use process_stats::{ProcessMonitor, ProcessStats};
pub use producer::{
    PRODUCER_REPORTING_WINDOW_TURNS, ProducerLoadSnapshot, ProducerPhase, ProducerPhaseSnapshot,
    ProducerTurnOutcome,
};
pub use render::{
    MP3_EXPORT, RENDER_ENDED_BEFORE_AUDIO, RenderFormat, write_onset_dump, write_scalar_wav,
    write_silent_wav,
};
pub use rustel_audio::TakeoverCut;
pub use rustel_jsruntime::{MAX_PREBAKE_JOBS, forget_mini_literals, outline_node_is_native};
pub use rustel_scheduler::LaneControls;
pub use rustel_transpiler::{
    ChainStyle, DEFAULT_INDENT_WIDTH, DEFAULT_LINE_WIDTH, FormatEdit, FormatOptions, LaneSpacing,
    LaneStackAction, LaneStackKind, Language, MAX_INDENT_WIDTH, MAX_LINE_WIDTH, MIN_INDENT_WIDTH,
    MIN_LINE_WIDTH, OutlineForm, OutlineNode, ParseDiagnostic, PrebakeBundle, TrailingCommas,
    format_score, format_selection, has_lane_stack_action, lane_stack_actions, outline,
};
pub use samples::{
    BUILTIN_SOURCES, DEFAULT_VIDEO_FILE_BYTES, LOCAL_FILES, MAX_VIDEO_FILE_BYTES,
    SCORE_SAMPLE_CACHE_MAX_BYTES, SCORE_SAMPLE_CACHE_MAX_ENTRIES,
    SCORE_SAMPLE_CACHE_SESSION_MAX_BYTES, SCORE_SAMPLE_CACHE_SESSION_MAX_ENTRIES,
    ScoreSampleAccess, SourceRule, clear_score_sample_cache, sample_cache_dir,
    score_sample_cache_dir, set_video_file_ceiling, video_file_ceiling,
};
pub use score_import::{ScoreImportAccess, import_origin};
pub use session::{
    DEFAULT_CPS, DEFAULT_HORIZON, EvaluateSource, PLUGIN_DIAGNOSTIC, PREVIEW_DOCUMENT,
    PREVIEW_ONSET_ID_FLAG, RuntimeError, SAMPLE_AWAITED_DIAGNOSTIC, SAMPLE_LOADING_DIAGNOSTIC,
    ScoreEngine, ScoreOrigin, Session, SessionConfig, SessionDiagnostic, VOICE_NOTICE_DIAGNOSTIC,
    WindowSound,
};

#[cfg(feature = "device-audio")]
pub use session::LIVE_REPLACEMENT_MIN_HEADROOM;
#[cfg(any(test, feature = "test-support"))]
pub use session::SessionPanicPoint;
#[cfg(all(feature = "vst", feature = "device-audio"))]
pub use session::{LiveReload, PLUGIN_WAIT, SEAM_WAIT};
pub use session::{catch_score_panic, panic_is_contained};
pub use watch::{
    FileWatch, MAX_WATCH_SOURCE_BYTES, ReloadEvent, ReloadStatus, WatchPoll, WatchTarget,
};
#[cfg(any(test, feature = "test-support"))]
pub use websocket::WebSocketTestServer;
pub use websocket::{ScoreWebSocketAccess, canonicalize_websocket_address};

/// Bundle `score` with only the built-in extension and user prebake statements
/// it directly or transitively references.
///
/// `user_prebakes` are ordered lowest-to-highest precedence (for example global
/// then local). Built-in extension prebakes sit underneath so any user prebake
/// overrides them.
pub fn bundle_score_with_prebakes(score: &str, user_prebakes: &[&str]) -> PrebakeBundle {
    let mut layers = Vec::with_capacity(user_prebakes.len() + 1);
    #[cfg(feature = "extensions")]
    layers.push(rustel_ext::prebake_js());
    layers.extend_from_slice(user_prebakes);
    rustel_transpiler::bundle_score_with_prebakes(score, &layers)
}

#[cfg(test)]
mod prebake_bundle_tests {
    use super::bundle_score_with_prebakes;

    #[test]
    fn bundles_user_prebakes_in_precedence_order() {
        let bundled = bundle_score_with_prebakes(
            "$: n('0 1').sw()\n",
            &[
                "register('unused', (pat) => pat.gain(0.5))\n\
                 register('width', (w, pat) => pat.add(note(w)))\n",
                "register('sw', (pat) => pat.width(0.05))\n",
            ],
        );
        assert_eq!(bundled.included_statements, 2);
        assert!(bundled.source.contains("register('width'"));
        assert!(bundled.source.contains("register('sw'"));
        assert!(!bundled.source.contains("unused"));
    }

    #[cfg(feature = "extensions")]
    #[test]
    fn bundles_builtin_extensions_under_user_overrides() {
        let bundled = bundle_score_with_prebakes(r#"$: s("sawtooth").trancegate(0.5, 42, 4)"#, &[]);
        assert_eq!(bundled.included_statements, 2);
        assert!(bundled.source.contains("register('fill'"));
        assert!(bundled.source.contains("register('trancegate'"));

        let overridden = bundle_score_with_prebakes(
            r#"$: s("sawtooth").trancegate(0.5, 42, 4)"#,
            &["register('fill', (pat) => pat.gain(0.25))"],
        );
        assert!(overridden.source.contains("pat.gain(0.25)"));
        assert!(!overridden.source.contains("new TimeSpan"));
    }
}
