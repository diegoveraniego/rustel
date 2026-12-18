//! Offline render placeholders: silent WAV or raw onset dump.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// Whether progress lines are JSON, for a script, rather than text for a
/// person. Set once by the command line from its own `--json`.
static PROGRESS_JSON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_progress_json(on: bool) {
    PROGRESS_JSON.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// A line about how far a long job has got, on stderr: the JSON object
/// when the run was asked for JSON, the sentence otherwise - one or the
/// other, never both on one run.
#[allow(clippy::print_stderr, reason = "stderr is the progress channel")]
pub(crate) fn report_progress(json: serde_json::Value, text: impl FnOnce() -> String) {
    if PROGRESS_JSON.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("{json}");
    } else {
        eprintln!("{}", text());
    }
}

use rustel_audio::DspDispatch;

use crate::hap_json::OnsetEventJson;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderFormat {
    /// 16-bit PCM WAV filled with silence. DSP is not claimed.
    Wav,
    /// Deterministic audible sine/envelope PCM from explicit note/frequency
    /// controls. This is a smoke backend, not a Chrome-fidelity claim.
    ScalarWav,
    /// JSON onset timeline written beside or instead of audio.
    OnsetJson,
    /// The scalar render written as 32-bit float WAV, unclamped.
    ///
    /// For comparing against a browser, whose `OfflineAudioContext` returns
    /// unclamped floats: 16-bit clips at ±1.0, so a loud score is measured
    /// through the file format instead of the engine.
    ScalarF32Wav,
    /// The ScalarWav render encoded as 320 kbps mp3 (LAME).
    /// Returns an unsupported-format error unless the `mp3-export` feature is
    /// enabled.
    ScalarMp3,
    /// A Type 1 Standard MIDI File of the scheduled onsets.
    Midi,
}

/// Whether this build encodes [`RenderFormat::ScalarMp3`].
pub const MP3_EXPORT: bool = cfg!(feature = "mp3-export");

/// Convert a scheduled onset through the shared `rustel-voice` resolver. All
/// hosts use the same mapping. This adapter translates the runtime's
/// `ValueJson` into a JSON value and reads the cycle from `whole_begin`.
///
/// The event comes back with no live binding on it. Only [`bind_live_controls`]
/// attaches one, and only the live device path calls it.
pub fn scalar_event(
    onset: &OnsetEventJson,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
) -> Result<rustel_audio::OnsetEvent, String> {
    scalar_event_detailed(onset, sample_rate, cps, samples).map_err(|error| error.to_string())
}

pub(crate) fn scalar_event_detailed(
    onset: &OnsetEventJson,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
) -> Result<rustel_audio::OnsetEvent, rustel_voice::VoiceError> {
    let cycle = onset_cycle(onset, cps);
    scalar_event_at(
        onset,
        onset.target_time,
        cycle,
        sample_rate,
        cps,
        samples,
        0,
        0.0,
    )
}

/// The cycle of an onset: the begin of its whole. An onset with no readable
/// `whole_begin` has no cycle of its own. The clock time then serves as the
/// musical time.
fn onset_cycle(onset: &OnsetEventJson, cps: f64) -> f64 {
    onset
        .whole_begin_cycle
        .0
        .or_else(|| whole_begin_cycle(&onset.whole_begin))
        .unwrap_or(onset.target_time * onset.cps_or(cps))
}

/// [`scalar_event_detailed`] at the clock time `target_time`, in seconds,
/// with `cycle` as the cycle of the onset. A note of a plugin chain with
/// latency converts again at an earlier time and keeps the cycle of its
/// onset: see [`early_audio_event`]. The onset frame counts from `origin`,
/// the pre-roll of a render, and `floor` is the floor of the `.stretch()`
/// compensation: see [`rustel_voice::resolve_voice_with_origin`].
#[allow(clippy::too_many_arguments)]
fn scalar_event_at(
    onset: &OnsetEventJson,
    target_time: f64,
    cycle: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
    origin: u64,
    floor: f64,
) -> Result<rustel_audio::OnsetEvent, rustel_voice::VoiceError> {
    let cps = onset.cps_or(cps);
    let owned_value;
    let value: &serde_json::Value = match &onset.value {
        crate::ValueJson::Null => &serde_json::Value::Null,
        crate::ValueJson::Bool(true) => &serde_json::Value::Bool(true),
        crate::ValueJson::Bool(false) => &serde_json::Value::Bool(false),
        crate::ValueJson::Number(midi) => {
            owned_value = serde_json::Number::from_f64(*midi)
                .map(serde_json::Value::Number)
                .ok_or_else(|| format!("MIDI note must be finite, got {midi}"))?;
            &owned_value
        }
        crate::ValueJson::String(note) => {
            owned_value = serde_json::Value::String(note.clone());
            &owned_value
        }
        crate::ValueJson::Raw(raw) => raw,
    };
    rustel_voice::resolve_voice_with_origin(
        value,
        onset.onset_id,
        onset.duration_secs,
        target_time,
        cycle,
        sample_rate,
        cps,
        samples,
        origin,
        floor,
    )
    .map(|mut event| {
        event.controls.preview_epoch = value
            .get("__rustelPreview")
            .and_then(serde_json::Value::as_f64)
            .filter(|epoch| (1.0..=9_007_199_254_740_991.0).contains(epoch) && epoch.fract() == 0.0)
            .map(|epoch| epoch as u64)
            .unwrap_or(0);
        event
            .with_generation(onset.generation)
            .with_ui_visuals(onset.ui_visuals)
    })
}

/// The voice notices of one render: each distinct sentence, with the number
/// of onsets that raised it.
type NoticeTally = Vec<(String, usize)>;

/// A tally for a run a person reads: direct logging on and no `--json`. A
/// `--json` run keeps one record per notice. The Session prints a plugin
/// notice of such a run one time. A host with direct logging off collects
/// its own notices.
fn notice_tally() -> Option<NoticeTally> {
    (rustel_voice::direct_diagnostic_logging()
        && !PROGRESS_JSON.load(std::sync::atomic::Ordering::Relaxed))
    .then(Vec::new)
}

/// [`scalar_event`] with the voice notices of the onset counted in `tally`
/// and kept off stderr. The onset frame counts from `origin`, the pre-roll
/// of the render: see [`scalar_event_at`].
fn tallied_scalar_event(
    onset: &OnsetEventJson,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
    origin: u64,
    tally: Option<&mut NoticeTally>,
) -> Result<rustel_audio::OnsetEvent, String> {
    let convert = || {
        let cycle = onset_cycle(onset, cps);
        let time = onset.target_time;
        if let Some(control) = onset
            .non_finite_control
            .as_ref()
            .filter(|control| !control.sample_only)
        {
            return Err(control.refusal());
        }
        let event = scalar_event_at(onset, time, cycle, sample_rate, cps, samples, origin, 0.0)
            .map_err(|error| error.to_string())?;
        match &onset.non_finite_control {
            Some(control) if event.sample.is_some() => Err(control.refusal()),
            _ => Ok(event),
        }
    };
    let Some(tally) = tally else {
        return convert();
    };
    let (event, notices) = rustel_voice::with_diagnostic_policy(false, convert);
    for notice in notices {
        match tally
            .iter_mut()
            .find(|(message, _)| *message == notice.message)
        {
            Some((_, onsets)) => *onsets += 1,
            None => tally.push((notice.message, 1)),
        }
    }
    event
}

/// Print each distinct notice once, with its onset count.
#[allow(clippy::print_stderr, reason = "notices are warnings for the reader")]
fn print_notice_tally(tally: Option<NoticeTally>) {
    for (message, onsets) in tally.into_iter().flatten() {
        let unit = if onsets == 1 { "onset" } else { "onsets" };
        eprintln!("warning: {message} ({onsets} {unit})");
    }
}

/// The cycle `whole_begin` names. The text is the scheduler's fraction in its
/// `n/d` form. The result equals the fraction's `to_f64`. The parse does not
/// allocate.
fn whole_begin_cycle(whole_begin: &str) -> Option<f64> {
    let (numer, denom) = whole_begin.split_once('/')?;
    let cycle = rustel_fraction::Fraction::checked_new(numer.parse().ok()?, denom.parse().ok()?)?;
    Some(cycle.to_f64())
}

/// Hand the voice the slider tokens its gain, cutoff and resonance came from,
/// so a drag moves a note which is already sounding.
///
/// Only the live device is ever handed a new value: it is the one path with a
/// control ring, and everywhere else `Ramp::next` returns the starting value
/// forever. Binding regardless is not free - a bound gain leaves the source
/// amplitude and is multiplied back in per sample instead, and that different
/// f32 association moved about a third of the samples of
/// `corpus/songs/avril-14th` by one ULP. A bounce nobody can touch while it
/// runs must not pay for a slider that cannot move.
pub(crate) fn bind_live_controls(event: &mut rustel_audio::OnsetEvent, onset: &OnsetEventJson) {
    event.controls.live_controls = onset.live_controls;
    if event
        .controls
        .instrument
        .is_some_and(|instrument| instrument.score().is_some())
    {
        event.controls.live_controls[0] = 0;
    }
    // Gain modulation currently normalizes against the onset's base and
    // has its own placement around nonlinear effects. Keep that existing
    // graph unchanged instead of claiming a direct live binding for it.
    let gain_target = rustel_audio::ModTarget::Gain;
    if event
        .controls
        .lfos
        .iter()
        .flatten()
        .any(|control| control.fxi.is_none() && control.target == gain_target)
        || event
            .controls
            .envs
            .iter()
            .flatten()
            .any(|control| control.fxi.is_none() && control.target == gain_target)
        || event
            .controls
            .bus_mods
            .iter()
            .flatten()
            .any(|control| control.fxi.is_none() && control.target == gain_target)
    {
        event.controls.live_controls[0] = 0;
    }
    // A filter envelope owns its own absolute cutoff automation. Until
    // those envelope endpoints can be rebound, keep its query-time path.
    // The envelope leaves the resonance alone, so its binding stays.
    if event.controls.filters.lowpass_envelope.is_some() {
        event.controls.live_controls[1] = 0;
    }
    // A modulator aimed at the direct route's index adds to the same amount
    // the live binding would replace; keep the existing graph when one rides
    // it. Other operators' indices are separate and keep the binding.
    let fm_target = rustel_audio::ModTarget::FmIndex(0);
    if event
        .controls
        .lfos
        .iter()
        .flatten()
        .any(|control| control.fxi.is_none() && control.target == fm_target)
        || event
            .controls
            .envs
            .iter()
            .flatten()
            .any(|control| control.fxi.is_none() && control.target == fm_target)
        || event
            .controls
            .bus_mods
            .iter()
            .flatten()
            .any(|control| control.fxi.is_none() && control.target == fm_target)
    {
        event.controls.live_controls[3] = 0;
    }
}

/// Converts the onsets of a finite play that play locally: see
/// [`plays_locally`]. `onsets` are in the order of their frames. Their notes
/// take plugin chains of their own, as the notes of a render do: see
/// [`crate::vst::render_chains`].
// Only the device-audio play path builds full event batches today.
#[cfg_attr(not(feature = "device-audio"), allow(dead_code))]
pub(crate) fn scalar_events(
    onsets: &[OnsetEventJson],
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
) -> Result<Vec<rustel_audio::OnsetEvent>, String> {
    // A voice before the start, as a strum at cycle 0, does not sound.
    let local: Vec<_> = onsets
        .iter()
        .filter(|onset| plays_locally(onset) && !before_the_render(onset, sample_rate))
        .collect();
    #[cfg(feature = "vst")]
    let mut chains = crate::vst::render_chains(&local).into_iter();
    local
        .into_iter()
        .map(|onset| {
            let event = scalar_event(onset, sample_rate, cps, samples)?;
            #[cfg(feature = "vst")]
            let event = chains
                .next()
                .unwrap_or(crate::vst::NoteChain::None)
                .number(event);
            Ok(event)
        })
        .collect()
}

/// Whether an onset plays on local audio. `.midi()` sends a hap to MIDI in
/// place of local audio, as on strudel.cc: a hap with a `midiport` makes no
/// sound here, also when it has no MIDI message to send. A dominant
/// `.onSchedule(fn, true)` / `.onTrigger(fn, true)` callback also suppresses
/// local audio.
pub(crate) fn plays_locally(onset: &OnsetEventJson) -> bool {
    !onset.suppress_local_audio
        && !onset.is_part_update
        && !onset.is_superdirt()
        && crate::midi_onset::midi_route(onset).is_none()
}

/// Whether an onset falls before the first frame of a render, as the first
/// voice of a `strum` at cycle zero does. strudel.cc does not schedule a
/// sound in the past, so it plays nothing and is no refused voice. A time
/// that is not finite is not one: the voice refuses it.
fn before_the_render(onset: &OnsetEventJson, sample_rate: u32) -> bool {
    onset.target_time.is_finite()
        && onset.target_time < 0.0
        && onset_frame_at(onset.target_time, sample_rate) == u64::MAX
}

/// The onsets a render plays, in the order of the music: the order of their
/// frames. An onset that goes to MIDI or falls before the render is not one
/// of them.
fn musical_order(onsets: &[OnsetEventJson], sample_rate: u32) -> Vec<&OnsetEventJson> {
    let mut ordered: Vec<_> = onsets
        .iter()
        .filter(|onset| plays_locally(onset) && !before_the_render(onset, sample_rate))
        .collect();
    ordered.sort_by_key(|onset| onset_frame_at(onset.target_time, sample_rate));
    ordered
}

/// The plan of the plugin copies of a render. A build with no plugin host
/// plans none, and its renders have no pre-roll.
#[cfg(not(feature = "vst"))]
struct RenderPlan;

#[cfg(not(feature = "vst"))]
impl RenderPlan {
    fn preroll(&self) -> u64 {
        0
    }

    fn refusals(&self) -> &[String] {
        &[]
    }

    fn lines(&self) -> &[String] {
        &[]
    }
}

#[cfg(feature = "vst")]
use crate::vst::RenderPlan;

/// Plans the plugin copies of a render with a sample library before its
/// first note: see [`crate::vst::plan_render`]. A render with no library
/// serves no plugin, and its notes take their chains alone. With `report`,
/// the plan says how far its builds got every 2 seconds. A stop gives the
/// error of [`RenderStop::check`].
#[cfg(feature = "vst")]
fn plan_render(
    ordered: &[&OnsetEventJson],
    sample_rate: u32,
    library: Option<&crate::samples::SampleLibrary>,
    stop: &RenderStop,
    report: bool,
) -> io::Result<RenderPlan> {
    if library.is_none() {
        return Ok(RenderPlan::of_chains(ordered, sample_rate));
    }
    let mut spoke_at = std::time::Instant::now();
    let progress = |built: usize, of: usize| {
        if report && spoke_at.elapsed() >= std::time::Duration::from_secs(2) {
            spoke_at = std::time::Instant::now();
            report_progress(
                serde_json::json!({
                    "render_progress": { "phase": "plugins", "built": built, "of": of }
                }),
                || format!("rendering: building plugin copies, {built} of {of}"),
            );
        }
    };
    crate::vst::plan_render(ordered, sample_rate, stop, progress)
}

#[cfg(not(feature = "vst"))]
fn plan_render(
    _ordered: &[&OnsetEventJson],
    _sample_rate: u32,
    _library: Option<&crate::samples::SampleLibrary>,
    _stop: &RenderStop,
    _report: bool,
) -> io::Result<RenderPlan> {
    Ok(RenderPlan)
}

/// The events of a render. `ordered` are the onsets in the order of the
/// music, and the events come in the order of their aimed frames, a stable
/// sort of that order: see [`RenderPlan::aimed`]. Each onset takes its
/// chain of `plan` by its place, also an onset the voice refuses. `convert`
/// gives the event of an onset with `origin` as its origin, or `None` for an
/// onset the voice refuses.
///
/// Each stage of a note takes the latency the plan read for its copy. A
/// note with a lead converts again its lead before its onset, with the
/// sounds of `samples` and the plugins of its first conversion: see
/// [`early_scalar_event`]. The iterator asks the plugin host nothing.
#[cfg(feature = "vst")]
fn render_events<'a>(
    ordered: Vec<&'a OnsetEventJson>,
    plan: &'a RenderPlan,
    origin: u64,
    cps: f64,
    samples: &'a dyn rustel_voice::SampleLookup,
    mut convert: impl FnMut(&OnsetEventJson) -> Option<rustel_audio::OnsetEvent> + 'a,
) -> impl Iterator<Item = rustel_audio::OnsetEvent> + 'a {
    let mut places: Vec<usize> = (0..ordered.len()).collect();
    places.sort_by_key(|place| plan.aimed(*place, ordered[*place]));
    places.into_iter().filter_map(move |place| {
        let onset = ordered[place];
        let mut event = plan.chain(place).number(convert(onset)?);
        plan.read_latencies(&mut event.controls);
        let lead = plan.lead(place);
        if lead == 0 {
            return Some(event);
        }
        let rate = plan.rate();
        let floor = -f64::from(lead) / f64::from(rate);
        let first = &event.controls;
        let early = early_scalar_event(onset, first, lead, rate, cps, samples, origin, floor);
        Some(early.unwrap_or(event))
    })
}

/// The events of a render, in the order of `ordered`: see the plugin form.
#[cfg(not(feature = "vst"))]
fn render_events<'a>(
    ordered: Vec<&'a OnsetEventJson>,
    _plan: &'a RenderPlan,
    _origin: u64,
    _cps: f64,
    _samples: &'a dyn rustel_voice::SampleLookup,
    convert: impl FnMut(&OnsetEventJson) -> Option<rustel_audio::OnsetEvent> + 'a,
) -> impl Iterator<Item = rustel_audio::OnsetEvent> + 'a {
    ordered.into_iter().filter_map(convert)
}

/// Converts a note of a live session. `chain` gives the number of the plugin
/// chain of a note value, or `None`. Only a note the voice takes asks. A
/// session gives no chain here. A live window gives the notes the voice took
/// their chains after the conversion: see
/// [`crate::Session::chain_live_events`].
pub(crate) fn live_audio_event(
    onset: &OnsetEventJson,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
    chain: impl FnOnce(&crate::ValueJson) -> Option<u64>,
) -> Result<rustel_audio::AudioEvent, rustel_voice::VoiceError> {
    let mut scalar = scalar_event_detailed(onset, sample_rate, cps, samples)?;
    if let Some(assigned) = chain(&onset.value) {
        scalar.controls.insert_chain = Some(assigned);
    }
    bind_live_controls(&mut scalar, onset);
    Ok(audio_event(onset, scalar))
}

/// Converts a note of a live session again, `lead` frames before its onset,
/// for a plugin chain with that much latency: the chain then plays in time
/// with the other lanes. `first` is the event of the first conversion, on
/// its chain. The new event keeps the chain of `first`, with the stage and
/// the latency of each effect and of the instrument, and the gate times of
/// `first`: the voice opens its gates in the time of the music. The cycle of
/// the onset stays, so each modulator keeps its phase. Gives `None` when the
/// earlier time does not convert.
///
/// `samples` give the sounds, and `first` gives the plugin and Csound
/// controls: see [`ConvertedLookup`]. So the conversion asks the plugin host
/// nothing and prepares no second score event. It gives no notice: the first
/// conversion gave each one.
#[cfg(feature = "vst")]
pub(crate) fn early_audio_event(
    onset: &OnsetEventJson,
    first: &rustel_audio::AudioEvent,
    lead: u32,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
) -> Option<rustel_audio::AudioEvent> {
    let first = &first.controls;
    let scalar = early_scalar_event(onset, first, lead, sample_rate, cps, samples, 0, 0.0);
    let mut scalar = scalar?;
    bind_live_controls(&mut scalar, onset);
    Some(audio_event(onset, scalar))
}

/// The second conversion of [`early_audio_event`] as an event with no live
/// binding. `first` are the controls of the first conversion. The onset
/// frame counts from `origin` and `floor` is the floor of the `.stretch()`
/// compensation: see [`scalar_event_at`]. A render gives its pre-roll and
/// minus the lead in seconds, so an earlier time below 0 converts, and the
/// note keeps the compensation of its first conversion.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "vst")]
fn early_scalar_event(
    onset: &OnsetEventJson,
    first: &rustel_audio::OscillatorControls,
    lead: u32,
    sample_rate: u32,
    cps: f64,
    samples: &dyn rustel_voice::SampleLookup,
    origin: u64,
    floor: f64,
) -> Option<rustel_audio::OnsetEvent> {
    let target_time = onset.target_time - f64::from(lead) / f64::from(sample_rate);
    let cycle = onset_cycle(onset, cps);
    let lookup = ConvertedLookup {
        samples,
        controls: first,
    };
    let (scalar, _notices) = rustel_voice::with_diagnostic_policy(false, || {
        scalar_event_at(
            onset,
            target_time,
            cycle,
            sample_rate,
            cps,
            &lookup,
            origin,
            floor,
        )
    });
    let mut scalar = scalar.ok()?;
    let controls = &mut scalar.controls;
    controls.insert_chain = first.insert_chain;
    controls.effects = first.effects;
    controls.worklet_begin_secs = first.worklet_begin_secs;
    controls.lfo_end_secs = first.lfo_end_secs;
    controls.filter_lfo_end_secs = first.filter_lfo_end_secs;
    controls.lead = lead;
    Some(scalar)
}

/// The lookup of a second conversion of a note: see [`early_audio_event`].
/// The sounds come from `samples`, and the instrument, a plugin or a Csound
/// score event, is the instrument of the first conversion in `controls`, with
/// its latency. An effect gets no controls here: the caller puts back the
/// effects of the first conversion, each on its stage.
#[cfg(feature = "vst")]
struct ConvertedLookup<'a> {
    samples: &'a dyn rustel_voice::SampleLookup,
    controls: &'a rustel_audio::OscillatorControls,
}

#[cfg(feature = "vst")]
impl rustel_voice::SampleLookup for ConvertedLookup<'_> {
    crate::delegate_sample_lookup_methods!(
        samples;
        resolve,
        time_stretch,
        note_range,
        bus_names,
        insert_param,
        insert_speech,
        has_supercollider_synth,
        supercollider_consumed_controls,
    );

    fn insert(
        &self,
        request: &rustel_voice::PluginRequest<'_>,
    ) -> Result<Option<rustel_audio::InsertControls>, String> {
        Ok(self.controls.instrument.filter(|_| request.instrument))
    }

    fn csound(
        &self,
        _request: &rustel_voice::CsoundRequest<'_>,
    ) -> Result<rustel_audio::InsertControls, String> {
        let prepared = self.controls.instrument;
        prepared.ok_or_else(|| "the first conversion prepared no Csound event".to_owned())
    }

    #[cfg(feature = "supercollider")]
    fn supercollider(
        &self,
        _request: &rustel_voice::ScVoiceRequest<'_>,
    ) -> Result<rustel_audio::InsertControls, String> {
        let prepared = self.controls.instrument;
        prepared.ok_or_else(|| "the first conversion prepared no SuperCollider event".to_owned())
    }
}

/// The lookup of the conversion of a render: a plugin call takes the key of
/// the plan of the render, so each note plays the plugin state of the start
/// of the render, and the conversion asks the host for no key. A value the
/// plugin does not take gives its notice, and a call with no key gives its
/// reason. A call the plan does not hold goes to `samples`, as each other
/// request does.
#[cfg(feature = "vst")]
struct PlannedLookup<'a> {
    samples: &'a dyn rustel_voice::SampleLookup,
    plan: &'a RenderPlan,
}

#[cfg(feature = "vst")]
impl rustel_voice::SampleLookup for PlannedLookup<'_> {
    crate::delegate_sample_lookup_methods!(
        samples;
        resolve,
        time_stretch,
        note_range,
        bus_names,
        insert_speech,
        csound,
        supercollider,
        has_supercollider_synth,
        supercollider_consumed_controls,
    );

    fn insert(
        &self,
        request: &rustel_voice::PluginRequest<'_>,
    ) -> Result<Option<rustel_audio::InsertControls>, String> {
        let Some(planned) = self.plan.controls(request) else {
            return self.samples.insert(request);
        };
        let (controls, dropped) = planned?;
        for reason in dropped {
            rustel_voice::plugin_value_skipped(request, &reason);
        }
        Ok(Some(controls))
    }

    fn insert_param(&self, name: &str, instrument: bool, param: &str) -> Option<(u32, f64)> {
        self.plan
            .insert_param(name, instrument, param)
            .or_else(|| self.samples.insert_param(name, instrument, param))
    }
}

/// The event of a live output for a converted onset.
fn audio_event(
    onset: &OnsetEventJson,
    scalar: rustel_audio::OnsetEvent,
) -> rustel_audio::AudioEvent {
    rustel_audio::AudioEvent {
        onset_id: onset.onset_id,
        generation: onset.generation,
        ui_visuals: onset.ui_visuals,
        target_frame: scalar.onset_frame,
        onset_lead: scalar.onset_lead,
        freq_hz: scalar.freq_hz,
        gain: scalar.gain,
        duration_secs: scalar.duration_secs,
        controls: scalar.controls,
        sample: scalar.sample,
        wavetable: scalar.wavetable,
        synth: scalar.synth,
        cut: None,
    }
}

/// Convert the scheduler's floating onset time to the exact frame boundary
/// used by the audio voice resolver.
///
/// Audio absorbs sub-picosecond floating dust before taking the first frame at
/// or after an onset. MIDI cutover must make the identical decision or an
/// onset on the boundary could survive in one output and be replaced in the
/// other.
pub fn onset_frame_at(target_time: f64, sample_rate: u32) -> u64 {
    let exact_frame = target_time * f64::from(sample_rate);
    let nearest = exact_frame.round();
    let exact_frame = if (exact_frame - nearest).abs() < 1e-6 {
        nearest
    } else {
        exact_frame
    };
    let onset_frame = exact_frame.ceil();
    if !onset_frame.is_finite() || onset_frame < 0.0 || onset_frame > u64::MAX as f64 {
        u64::MAX
    } else {
        onset_frame as u64
    }
}

/// The device frame a takeover at `takeover_time` flips generations on. The
/// device keeps the outgoing generation's events aimed before this frame and
/// drops the rest.
pub(crate) fn takeover_frame_at(takeover_time: f64, sample_rate: u32) -> u64 {
    (takeover_time * f64::from(sample_rate)).round().max(0.0) as u64
}

/// The first instant, in seconds, whose onset [`onset_frame_at`] puts on
/// `frame` or later: an onset is before this instant exactly when its frame
/// is before `frame`.
///
/// It is not `frame / sample_rate`. An onset takes the first frame at or
/// after its time, so the instants of `frame` begin just past the frame
/// before it, where the dust `onset_frame_at` absorbs ends.
pub(crate) fn onset_frame_edge(frame: u64, sample_rate: u32) -> f64 {
    /// The quotient below and the product in `onset_frame_at` each round,
    /// which leaves the estimate a few units in the last place off the edge.
    const SEARCH_STEPS: usize = 8;
    let rate = f64::from(sample_rate);
    if frame == 0 {
        // No onset is before the first frame. One frame before time zero
        // is earlier than each onset that `onset_frame_at` puts on a frame.
        return -1.0 / rate;
    }
    let mut edge = (frame as f64 - 1.0 + 1e-6) / rate;
    for _ in 0..SEARCH_STEPS {
        if onset_frame_at(edge, sample_rate) >= frame {
            break;
        }
        edge = edge.next_up();
    }
    for _ in 0..SEARCH_STEPS {
        let before = edge.next_down();
        if onset_frame_at(before, sample_rate) < frame {
            break;
        }
        edge = before;
    }
    edge
}

pub use rustel_audio::RENDER_ENDED_BEFORE_AUDIO;

/// The stop of a render. A stop of the transport of its session cancels the
/// render, and the finish flag of a Studio export ends it early. Each wait
/// of a render reads both.
#[derive(Clone, Default)]
pub(crate) struct RenderStop {
    pub(crate) transport: Option<std::sync::Arc<rustel_scheduler::Transport>>,
    pub(crate) finish: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl RenderStop {
    /// The transport of the session stopped.
    pub(crate) fn cancelled(&self) -> bool {
        self.transport
            .as_ref()
            .is_some_and(|transport| transport.is_stopped())
    }

    /// The export asked to end early.
    pub(crate) fn finished(&self) -> bool {
        self.finish
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The render was cancelled or asked to end, so a wait ends.
    pub(crate) fn stopped(&self) -> bool {
        self.cancelled() || self.finished()
    }

    /// The error of a render that stops before its writer makes its file:
    /// [`rustel_audio::RENDER_CANCELLED`] for a cancel, and
    /// [`RENDER_ENDED_BEFORE_AUDIO`] for a finish.
    pub(crate) fn check(&self) -> io::Result<()> {
        if self.cancelled() {
            return Err(io::Error::other(rustel_audio::RENDER_CANCELLED));
        }
        if self.finished() {
            return Err(io::Error::other(RENDER_ENDED_BEFORE_AUDIO));
        }
        Ok(())
    }
}

/// What a build without the `mp3-export` feature says to an MP3 export.
const MP3_EXPORT_UNAVAILABLE: &str = "MP3 export requires the `mp3-export` feature";

fn mp3_unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, MP3_EXPORT_UNAVAILABLE)
}

/// Refuse an MP3 export before any rendering in a build without the encoder.
pub(crate) fn ensure_mp3_available() -> Result<(), crate::RuntimeError> {
    if MP3_EXPORT {
        Ok(())
    } else {
        Err(crate::RuntimeError::Unsupported(
            MP3_EXPORT_UNAVAILABLE.into(),
        ))
    }
}

/// Render with the prepared kernel selection, then LAME-encode at 320 kbps.
/// Answers the frames written and the voices the render refused, as
/// [`render_scalar_pcm_with_refusals`] does, and stops on `stop` as it does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_scalar_mp3_with_dispatch(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    dispatch: DspDispatch,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    stop: &RenderStop,
) -> io::Result<(usize, Vec<String>, Vec<String>)> {
    if !MP3_EXPORT {
        return Err(mp3_unavailable());
    }
    let (pcm, refused, lines) = render_scalar_pcm_with_refusals(
        sample_rate,
        duration_secs,
        onsets,
        cps,
        library,
        dispatch,
        max_polyphony,
        csound,
        stop,
    )?;
    Ok((encode_mp3(path, sample_rate, &pcm)?, refused, lines))
}

/// Encode interleaved stereo f32 as 320 kbps mp3 (LAME), quantised exactly
/// as the WAV writer would.
/// Returns an unsupported-format error without the `mp3-export` feature.
#[cfg(feature = "mp3-export")]
pub fn encode_mp3(path: impl AsRef<Path>, sample_rate: u32, pcm: &[f32]) -> io::Result<usize> {
    encode_mp3_inner(path.as_ref(), sample_rate, pcm)
}

#[cfg(feature = "mp3-export")]
fn encode_mp3_inner(path: &Path, sample_rate: u32, pcm: &[f32]) -> io::Result<usize> {
    use mp3lame_encoder::{Builder, FlushNoGap, InterleavedPcm};

    let mut builder =
        Builder::new().ok_or_else(|| io::Error::other("cannot initialise the mp3 encoder"))?;
    builder
        .set_num_channels(2)
        .map_err(|error| io::Error::other(format!("mp3 channels: {error}")))?;
    builder
        .set_sample_rate(sample_rate)
        .map_err(|error| io::Error::other(format!("mp3 sample rate: {error}")))?;
    builder
        .set_brate(mp3lame_encoder::Bitrate::Kbps320)
        .map_err(|error| io::Error::other(format!("mp3 bitrate: {error}")))?;
    builder
        .set_quality(mp3lame_encoder::Quality::Best)
        .map_err(|error| io::Error::other(format!("mp3 quality: {error}")))?;
    let mut encoder = builder
        .build()
        .map_err(|error| io::Error::other(format!("mp3 encoder: {error}")))?;

    // f32 stereo interleaved -> i16 like the WAV writer quantises.
    let quantised: Vec<i16> = pcm
        .iter()
        .map(|sample| (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect();
    let mut mp3 = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(
        quantised.len() / 2,
    ));
    let encoded = encoder
        .encode(InterleavedPcm(&quantised), mp3.spare_capacity_mut())
        .map_err(|error| io::Error::other(format!("mp3 encode: {error}")))?;
    // SAFETY: the encoder reports how many of the reserved bytes it wrote.
    unsafe { mp3.set_len(encoded) };
    let flushed = encoder
        .flush::<FlushNoGap>(mp3.spare_capacity_mut())
        .map_err(|error| io::Error::other(format!("mp3 flush: {error}")))?;
    // SAFETY: as above, within the same reservation.
    unsafe { mp3.set_len(mp3.len() + flushed) };
    std::fs::write(path, &mp3).map_err(|error| cannot_write(path, error))?;
    Ok(quantised.len() / 2)
}

#[cfg(not(feature = "mp3-export"))]
pub fn encode_mp3(_path: impl AsRef<Path>, _sample_rate: u32, _pcm: &[f32]) -> io::Result<usize> {
    Err(mp3_unavailable())
}

/// Bytes per stereo PCM16 frame, the format used by the watched MP3 route's
/// temporary WAV and by `encode_mp3` before encoding.
const PCM16_STEREO_FRAME_BYTES: u64 = 4;

/// Match the frame limit of `write_wav_controlled` for a PCM16 stereo export:
/// the RIFF size field allows `u32::MAX` bytes, including 36 non-PCM bytes.
///
/// This keeps PCM16 WAV and both MP3 routes on the same frame budget, regardless
/// of flags such as `--until-silence`. It is not a memory-byte limit: these
/// routes retain stereo f32 PCM (eight bytes per frame), and MP3 encoding
/// also makes an i16 copy.
const MAX_IN_MEMORY_FRAMES: u64 = (u32::MAX as u64 - 36) / PCM16_STEREO_FRAME_BYTES;

/// The frame count a scalar render of `duration_secs` at `sample_rate`
/// holds, refused when it is not representable or is past
/// [`MAX_IN_MEMORY_FRAMES`]. The comparison is made in `f64` before any
/// cast, so no frame count can wrap on its way to the check.
fn in_memory_render_frames(sample_rate: u32, duration_secs: f64) -> io::Result<usize> {
    in_memory_frames((duration_secs * f64::from(sample_rate)).round())
}

/// [`in_memory_render_frames`] for a count of `frames`.
fn in_memory_frames(frames: f64) -> io::Result<usize> {
    if !frames.is_finite() || frames < 0.0 || frames > usize::MAX as f64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scalar render frame count is not representable",
        ));
    }
    if frames > MAX_IN_MEMORY_FRAMES as f64 {
        let pcm_bytes = frames * PCM16_STEREO_FRAME_BYTES as f64;
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{frames:.0} frames need {pcm_bytes:.0} PCM bytes as 16-bit stereo, which an \
                 in-memory render cannot hold (max {MAX_IN_MEMORY_FRAMES} frames)"
            ),
        ));
    }
    Ok(frames as usize)
}

/// The shared in-memory scalar render: prefetch, per-voice skip-and-log,
/// backend preload, PCM out. Answers the PCM, the distinct `voice_refused`
/// messages the render skipped and the plugin lines that refuse no note. A
/// Session queues the refusals as diagnostics when direct logging is off,
/// so an offline caller is not left with a silent buffer and no
/// explanation. A plugin the render cannot play is a refusal too, and so is
/// a copy that faulted or lost a note: see [`print_plugin_problems`].
///
/// The render builds its plugin copies before its first block: see
/// [`plan_render`]. A stop in the sample rounds, in the plan or before the
/// render gives the error of [`RenderStop::check`]. A cancel at a block
/// gives [`rustel_audio::RENDER_CANCELLED`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_scalar_pcm_with_refusals(
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    dispatch: DspDispatch,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    stop: &RenderStop,
) -> io::Result<(Vec<f32>, Vec<String>, Vec<String>)> {
    // Refuse oversized renders before sample loading or PCM allocation.
    let frames = in_memory_render_frames(sample_rate, duration_secs)?;
    let render_csound = csound.map(crate::csound::State::for_render);
    let csound = render_csound.as_ref();
    let bundled = rustel_voice::BundledOnly;
    let lookup: &dyn rustel_voice::SampleLookup = match library {
        Some(library) => library,
        None => &bundled,
    };
    if let Some(library) = library {
        // Resolution CHAINS: `sample_controls` returns "still loading"
        // before `reverb_controls` ever resolves a custom `ir` name, and a
        // fallback is silent (not an error), so a settled-probe cannot see
        // it. Three fixed rounds cover s → ir → anything an ir resolve
        // itself queues; each round is a cheap re-resolve plus a wait.
        // The last pass counts the notices, so these rounds drop theirs.
        let mut dropped = notice_tally();
        for _ in 0..3 {
            for onset in onsets.iter().filter(|onset| plays_locally(onset)) {
                stop.check()?;
                let _ = tallied_scalar_event(onset, sample_rate, cps, lookup, 0, dropped.as_mut());
            }
            library.wait_until_idle_cancellable(std::time::Duration::from_secs(120), || {
                stop.stopped()
            });
            stop.check()?;
        }
    }
    if has_csound(onsets)
        && let Some(csound) = csound
    {
        csound.ensure_ready().map_err(io::Error::other)?;
    }
    let ordered = musical_order(onsets, sample_rate);
    let plan = plan_render(&ordered, sample_rate, library, stop, false)?;
    // The pre-roll renders in memory too.
    in_memory_frames(frames as f64 + plan.preroll() as f64)?;
    // A stop by now ends the render before its first block, so the mp3
    // door writes no file.
    stop.check()?;
    let preroll = plan.preroll();
    let rendered = render_scalar_pcm(
        sample_rate,
        frames,
        ordered,
        cps,
        library,
        dispatch,
        max_polyphony,
        csound,
        &plan,
        preroll,
        stop,
    );
    // The lines of the copies go out also for a render that fails, as in
    // the WAV door.
    let (render_lines, warnings) = print_plugin_problems(&plan);
    let (pcm, refused) = rendered?;
    check_csound_errors(csound)?;
    Ok((
        pcm,
        refusals(refused, &plan, render_lines),
        plan_lines(&plan, warnings),
    ))
}

/// True when `onset` plays through a plugin or a Csound instrument: code
/// that runs outside the voice engine.
pub(crate) fn plays_outside_the_voice(onset: &OnsetEventJson) -> bool {
    matches!(&onset.value, crate::ValueJson::Raw(value)
        if crate::csound::plays_csound(value)
            || value.get("vst").is_some()
            || value.get("vsti").is_some()
            || value.get("sc_synth").is_some()
            || value.get("scsynth").is_some())
}

/// True when a note of `onsets` plays a Csound score event.
pub(crate) fn has_csound<'a>(onsets: impl IntoIterator<Item = &'a OnsetEventJson>) -> bool {
    onsets
        .into_iter()
        .filter(|onset| !onset.is_group_update())
        .any(|onset| {
            matches!(&onset.value,
        crate::ValueJson::Raw(value) if crate::csound::plays_csound(value))
        })
}

/// The refusals of a render, each one time: the voices it refused, then the
/// plugin calls its plan refused, then `render_lines`, the builds of its
/// plugin copies that failed and the faults of its copies.
fn refusals(mut refused: Vec<String>, plan: &RenderPlan, render_lines: Vec<String>) -> Vec<String> {
    for line in plan.refusals().iter().cloned().chain(render_lines) {
        if !refused.contains(&line) {
            refused.push(line);
        }
    }
    refused
}

/// The plugin lines of a render that refuse no note: the lines of `plan`,
/// then `warnings`, the counts of its copies.
fn plan_lines(plan: &RenderPlan, warnings: Vec<String>) -> Vec<String> {
    plan.lines().iter().cloned().chain(warnings).collect()
}

/// The body of [`render_scalar_pcm_with_refusals`] after the plan: the
/// conversion of the `ordered` onsets, the onsets in the order of the
/// music, and the render. The backend renders `preroll` frames before the
/// `frames` of the PCM: the pre-roll of `plan`, or another one for a test.
/// The path with no Csound note collects the events and sorts them as
/// render_pcm does, so the render keeps its bits. Answers the PCM and the
/// voices the render refused.
#[allow(clippy::too_many_arguments)]
#[allow(
    clippy::print_stderr,
    reason = "refusal records are the direct diagnostic channel"
)]
fn render_scalar_pcm(
    sample_rate: u32,
    frames: usize,
    ordered: Vec<&OnsetEventJson>,
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    dispatch: DspDispatch,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    plan: &RenderPlan,
    preroll: u64,
    stop: &RenderStop,
) -> io::Result<(Vec<f32>, Vec<String>)> {
    let bundled = rustel_voice::BundledOnly;
    let lookup: &dyn rustel_voice::SampleLookup = match library {
        Some(library) => library,
        None => &bundled,
    };
    #[cfg(feature = "vst")]
    let planned = PlannedLookup {
        samples: lookup,
        plan,
    };
    #[cfg(feature = "vst")]
    let lookup: &dyn rustel_voice::SampleLookup = &planned;
    let csound_lookup = csound.map(|state| crate::csound::Lookup {
        samples: lookup,
        state,
    });
    let lookup = csound_lookup
        .as_ref()
        .map_or(lookup, |lookup| lookup as &dyn rustel_voice::SampleLookup);
    let csound_notes = has_csound(ordered.iter().copied());
    let mut notices = notice_tally();
    let mut refused: Vec<String> = Vec::new();
    let events =
        render_events(
            ordered,
            plan,
            preroll,
            cps,
            lookup,
            |onset| match tallied_scalar_event(
                onset,
                sample_rate,
                cps,
                lookup,
                preroll,
                notices.as_mut(),
            ) {
                Ok(event) => Some(event),
                Err(message) => {
                    if !refused.iter().any(|seen| seen == &message) {
                        if rustel_voice::direct_diagnostic_logging() {
                            eprintln!(
                                "{}",
                                serde_json::json!({ "voice_refused": { "message": &message } })
                            );
                        }
                        refused.push(message);
                    }
                    None
                }
            },
        );
    let mut backend = scalar_backend(dispatch, library, max_polyphony, csound, plan, stop);
    backend.set_preroll(preroll);
    let cancelled = || stop.cancelled();
    let preroll = preroll as usize;
    let rendered = frames + preroll;
    let mut pcm = if csound_notes {
        rustel_audio::render_pcm_events_until(
            &mut backend,
            sample_rate,
            rendered,
            events,
            cancelled,
        )
    } else {
        let mut queued = events.collect::<Vec<_>>();
        queued.sort_by_key(|event| event.onset_frame);
        rustel_audio::render_pcm_events_until(
            &mut backend,
            sample_rate,
            rendered,
            queued,
            cancelled,
        )
    }
    .map_err(io::Error::other)?;
    // The frames of the pre-roll are not of the render.
    pcm.drain(..2 * preroll);
    print_notice_tally(notices);
    Ok((pcm, refused))
}

#[allow(
    clippy::print_stderr,
    reason = "starvation records are the direct diagnostic channel"
)]
fn check_csound_errors(csound: Option<&crate::csound::State>) -> io::Result<()> {
    let mut errors = csound.map_or_else(Vec::new, crate::csound::State::take_errors);
    // A starved worker played a gap of silence and the render stands. Its
    // line reaches the reader as each plugin problem does: a warning for a
    // person, a record for a machine, nothing for a host that turned direct
    // logging off and owns its diagnostics. See `print_plugin_problems`.
    errors.retain(|error| {
        if error != rustel_csound::STARVATION_LINE {
            return true;
        }
        if rustel_voice::direct_diagnostic_logging() {
            if notice_tally().is_some() {
                eprintln!("warning: {error}");
            } else {
                let record = serde_json::json!({ "csound_failed": { "message": &error } });
                eprintln!("{record}");
            }
        }
        false
    });
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("\n")))
    }
}

/// Prints the problems of the plugin host in a render with direct logging:
/// a warning line for a run a person reads, and a record for each other
/// run. With direct logging off, the problems stay for the session of the
/// live output. That session queues each one as a plugin line.
///
/// Then come the plugin lines of `plan`, the warnings of the copies of the
/// render, the render lines and the refusals of the copies, each one time.
/// A render line is a build of a copy of the render that failed. The
/// copies give their counts and their faults: see `take_render_faults` of
/// the plugin host. The live session never takes a line of a render. Gives
/// the render lines with the refusals of the copies, then the warnings of
/// the copies, with direct logging on or off. The plan lives to the end of
/// the call, so its chains keep their lines.
#[allow(
    clippy::print_stderr,
    reason = "plugin problems are the direct diagnostic channel"
)]
fn print_plugin_problems(plan: &RenderPlan) -> (Vec<String>, Vec<String>) {
    #[cfg(feature = "vst")]
    {
        let mut render_lines = plan.take_render_errors();
        let faults = plan.take_render_faults();
        if rustel_voice::direct_diagnostic_logging() {
            let host_lines = crate::vst::take_errors();
            let warnings = plan.lines().iter().chain(&faults.warnings);
            let refusals = render_lines.iter().chain(&faults.refusals);
            for message in host_lines.iter().chain(warnings).chain(refusals) {
                if notice_tally().is_some() {
                    eprintln!("warning: {message}");
                } else {
                    let record = serde_json::json!({ "vst_skipped": { "message": message } });
                    eprintln!("{record}");
                }
            }
        }
        render_lines.extend(faults.refusals);
        (render_lines, faults.warnings)
    }
    #[cfg(not(feature = "vst"))]
    {
        let _ = plan;
        (Vec::new(), Vec::new())
    }
}

/// The backend of a render. With the plugin host, the backend takes its
/// copies from the render provider, which waits for each build while
/// `stop` gives false, and the send lines of `plan`.
fn scalar_backend(
    dispatch: DspDispatch,
    library: Option<&crate::samples::SampleLibrary>,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    plan: &RenderPlan,
    stop: &RenderStop,
) -> rustel_audio::ScalarBackend {
    let mut backend = rustel_audio::ScalarBackend::with_dispatch(dispatch);
    // A render reads faster than real time, so it waits for an insert
    // that renders ahead to publish each block before collecting it.
    backend.render_offline();
    backend.set_max_polyphony(max_polyphony);
    if let Some(library) = library {
        for (id, decoded) in library.take_ready() {
            let _ = backend.install_sample(id, Box::new(decoded));
        }
    }
    // A render waits for each plugin, so the first note has its effect.
    #[cfg(feature = "vst")]
    {
        let stop = stop.clone();
        let stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync> =
            std::sync::Arc::new(move || stop.stopped());
        let provider = match csound {
            Some(csound) => Some(csound.render_provider(stop)),
            None => crate::vst::render_provider(stop),
        };
        if let Some(provider) = provider {
            backend.set_insert_provider(provider);
        }
        if let Some(lines) = plan.send_lines() {
            let _ = backend.install_send_lines(lines);
        }
    }
    #[cfg(not(feature = "vst"))]
    {
        let _ = (plan, stop);
        if let Some(csound) = csound {
            backend.set_insert_provider(csound.provider(true));
        }
    }
    #[cfg(test)]
    tests::BUILT_DISPATCH.set(Some(backend.dispatch()));
    backend
}

pub fn write_scalar_wav(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
) -> io::Result<usize> {
    write_scalar_wav_with_samples(
        path,
        sample_rate,
        duration_secs,
        onsets,
        cps,
        None,
        &RenderStop::default(),
    )
}

/// `write_scalar_wav` with a sample library: waits for the library to settle
/// (offline renders can afford to block on fetches), installs every decoded
/// sample into the backend, then renders.
pub fn write_scalar_wav_with_samples(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    stop: &RenderStop,
) -> io::Result<usize> {
    write_scalar_wav_reporting(
        path,
        sample_rate,
        duration_secs,
        onsets,
        cps,
        library,
        false,
        stop,
        None,
        rustel_audio::WavSampleFormat::Pcm16,
    )
}

/// [`write_scalar_wav_with_samples`] that can report its progress and be
/// stopped part-way.
///
/// Rendering a long set is minutes of work behind a single call: silence for
/// the whole of it reads as a hang, and a Ctrl-C that does nothing until it
/// finishes is indistinguishable from one.
#[allow(clippy::too_many_arguments)]
pub fn write_scalar_wav_reporting(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    report: bool,
    stop: &RenderStop,
    stop_when_silent: Option<rustel_audio::SilenceStop>,
    format: rustel_audio::WavSampleFormat,
) -> io::Result<usize> {
    write_scalar_wav_controlled(
        path,
        sample_rate,
        duration_secs,
        onsets,
        cps,
        library,
        report,
        rustel_audio::RenderControl {
            observer: None,
            cancelled: None,
            finish: None,
            stop_when_silent,
            limiter: None,
            fader: None,
        },
        format,
        stop,
    )
}

/// [`write_scalar_wav_reporting`] under a [`rustel_audio::RenderControl`]:
/// a block observer for a progress bar or a scope. The finish flag of
/// `stop` ends the bounce early with a short fade and keeps the file.
#[allow(clippy::too_many_arguments)]
pub fn write_scalar_wav_controlled(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    report: bool,
    control: rustel_audio::RenderControl<'_, '_>,
    format: rustel_audio::WavSampleFormat,
    stop: &RenderStop,
) -> io::Result<usize> {
    write_scalar_wav_controlled_with_dispatch(
        path,
        sample_rate,
        duration_secs,
        onsets,
        cps,
        library,
        report,
        control,
        format,
        DspDispatch::automatic(),
        rustel_audio::MAX_POLYPHONY,
        None,
        false,
        stop,
    )
    .map(|(bytes, ..)| bytes)
}

/// Wraps a [`rustel_voice::SampleLookup`] to record whether any onset actually
/// asked for a sample, custom IR, wavetable, or soundfont range.
struct ProbeLookup<'a> {
    inner: &'a dyn rustel_voice::SampleLookup,
    touched: std::cell::Cell<bool>,
}

impl<'a> ProbeLookup<'a> {
    fn new(inner: &'a dyn rustel_voice::SampleLookup) -> Self {
        Self {
            inner,
            touched: std::cell::Cell::new(false),
        }
    }
}

impl rustel_voice::SampleLookup for ProbeLookup<'_> {
    crate::delegate_sample_lookup_methods!(
        inner;
        bus_names,
        insert,
        insert_param,
        csound,
        supercollider,
        has_supercollider_synth,
        supercollider_consumed_controls,
    );

    fn resolve(&self, s: &str, n: f64, midi: f64) -> rustel_voice::SampleResolution {
        self.touched.set(true);
        self.inner.resolve(s, n, midi)
    }

    fn insert_speech(
        &self,
        request: &rustel_voice::SpeechRequest<'_>,
    ) -> Result<rustel_voice::SampleResolution, String> {
        self.touched.set(true);
        self.inner.insert_speech(request)
    }

    fn note_range(&self, s: &str, n: f64) -> Option<(f64, f64)> {
        self.touched.set(true);
        self.inner.note_range(s, n)
    }

    /// A stretch renders on a loader thread, so the rounds that wait for
    /// samples must see this ask or they stop before the body exists.
    fn time_stretch(
        &self,
        s: &str,
        n: f64,
        midi: f64,
        region: rustel_audio::time_stretch::Region,
        ratio: f64,
    ) -> rustel_voice::SampleResolution {
        self.touched.set(true);
        self.inner.time_stretch(s, n, midi, region, ratio)
    }
}

/// True when at least one local onset needs the host sample library (for a
/// sample, soundfont, custom IR, speech asset, VST plugin, or named bus).
/// Pure-synth scores return `false` and avoid starting the default library.
pub(crate) fn onsets_need_sample_library(
    onsets: &[OnsetEventJson],
    sample_rate: u32,
    cps: f64,
) -> bool {
    let bundled = rustel_voice::BundledOnly;
    let probe = ProbeLookup::new(&bundled);
    let (needed, _notices) = rustel_voice::with_diagnostic_policy(false, || {
        for onset in onsets.iter().filter(|onset| plays_locally(onset)) {
            let need = match &onset.value {
                crate::ValueJson::Raw(raw) => rustel_voice::onset_host_lookup_need(raw),
                // Non-object scalars fail before any host lookup.
                crate::ValueJson::Null
                | crate::ValueJson::Bool(_)
                | crate::ValueJson::Number(_)
                | crate::ValueJson::String(_) => rustel_voice::HostLookupNeed::None,
            };
            match need {
                rustel_voice::HostLookupNeed::None => continue,
                rustel_voice::HostLookupNeed::Required => return true,
                rustel_voice::HostLookupNeed::Probe => {}
            }
            let _ = tallied_scalar_event(onset, sample_rate, cps, &probe, 0, None);
            if probe.touched.get() {
                return true;
            }
        }
        false
    });
    needed
}

/// [`write_scalar_wav_controlled`] with the prepared kernel selection and
/// voice budget. Answers the bytes written, the distinct voices, plugin
/// calls and plugin copies the render refused, and the plugin lines that
/// refuse no note: see [`print_plugin_problems`]. With `stems`, the WAV
/// lands inside a `<name> stems` folder beside `path`, one file a sounding
/// orbit with it. A stems folder that exists is refused before the plan.
///
/// The render builds its plugin copies before the writer: see
/// [`plan_render`]. `stop` fills the cancel and the finish of `control`. A
/// stop in the sample rounds, in the plan or before the writer gives the
/// error of [`RenderStop::check`], and the render writes no file.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_scalar_wav_controlled_with_dispatch(
    path: impl AsRef<Path>,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    report: bool,
    control: rustel_audio::RenderControl<'_, '_>,
    format: rustel_audio::WavSampleFormat,
    dispatch: DspDispatch,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    stems: bool,
    stop: &RenderStop,
) -> io::Result<(usize, Vec<String>, Vec<String>)> {
    write_scalar_wav_controlled_with_dispatch_inner(
        path.as_ref(),
        sample_rate,
        duration_secs,
        onsets,
        cps,
        library,
        report,
        control,
        format,
        dispatch,
        max_polyphony,
        csound,
        stems,
        stop,
    )
}

#[allow(clippy::too_many_arguments)]
#[allow(
    clippy::print_stderr,
    reason = "refusal records are the direct diagnostic channel"
)]
fn write_scalar_wav_controlled_with_dispatch_inner(
    path: &Path,
    sample_rate: u32,
    duration_secs: f64,
    onsets: &[OnsetEventJson],
    cps: f64,
    library: Option<&crate::samples::SampleLibrary>,
    report: bool,
    control: rustel_audio::RenderControl<'_, '_>,
    format: rustel_audio::WavSampleFormat,
    dispatch: DspDispatch,
    max_polyphony: usize,
    csound: Option<&crate::csound::State>,
    stems: bool,
    stop: &RenderStop,
) -> io::Result<(usize, Vec<String>, Vec<String>)> {
    let render_csound = csound.map(crate::csound::State::for_render);
    let csound = render_csound.as_ref();
    let bundled = rustel_voice::BundledOnly;
    let lookup: &dyn rustel_voice::SampleLookup = match library {
        Some(library) => library,
        None => &bundled,
    };
    if let Some(library) = library {
        // Resolution chains: `sample_controls` returns "still loading"
        // before `reverb_controls` resolves a custom `ir` name, and a
        // fallback is silent (not an error). Three fixed kick-and-wait
        // rounds cover s, then ir, then anything an ir resolve queues.
        //
        // A long bounce waits here before it writes an audio frame (three
        // passes over every onset in the set), so this loop must check for
        // a stop request. Progress uses the same 2-second cadence as the
        // audio phase, so a short bounce prints nothing.
        //
        // The last pass counts the notices, so these rounds drop theirs.
        let mut dropped = notice_tally();
        let mut spoke_at = std::time::Instant::now();
        for round in 0..3 {
            let probe = ProbeLookup::new(lookup);
            for onset in onsets.iter().filter(|onset| plays_locally(onset)) {
                stop.check()?;
                let _ = tallied_scalar_event(onset, sample_rate, cps, &probe, 0, dropped.as_mut());
                if report && spoke_at.elapsed() >= std::time::Duration::from_secs(2) {
                    spoke_at = std::time::Instant::now();
                    report_progress(
                        serde_json::json!({
                            "render_progress": {
                                "phase": "samples",
                                "round": round + 1,
                                "of_rounds": 3,
                                "onsets": onsets.len(),
                            }
                        }),
                        || {
                            format!(
                                "rendering: loading samples, pass {} of 3 ({} onsets)",
                                round + 1,
                                onsets.len()
                            )
                        },
                    );
                }
            }
            library.wait_until_idle_cancellable(std::time::Duration::from_secs(120), || {
                stop.stopped()
            });
            stop.check()?;
            if !probe.touched.get() {
                break;
            }
        }
    }
    if has_csound(onsets)
        && let Some(csound) = csound
    {
        csound.ensure_ready().map_err(io::Error::other)?;
    }
    let frames = (duration_secs * f64::from(sample_rate)).round();
    if !frames.is_finite() || frames < 0.0 || frames > usize::MAX as f64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scalar render frame count is not representable",
        ));
    }
    // A folder the stems door refuses builds no plugin copy.
    if stems {
        rustel_audio::check_stems_folder(path).map_err(io::Error::other)?;
    }
    // The plan comes before the choice of the door, so both doors play the
    // copies, the leads and the refusals of one plan.
    let ordered = musical_order(onsets, sample_rate);
    let plan = plan_render(&ordered, sample_rate, library, stop, report)?;
    let preroll = plan.preroll();
    #[cfg(feature = "vst")]
    let planned = PlannedLookup {
        samples: lookup,
        plan: &plan,
    };
    #[cfg(feature = "vst")]
    let lookup: &dyn rustel_voice::SampleLookup = &planned;
    let csound_lookup = csound.map(|state| crate::csound::Lookup {
        samples: lookup,
        state,
    });
    let lookup = csound_lookup
        .as_ref()
        .map_or(lookup, |lookup| lookup as &dyn rustel_voice::SampleLookup);
    // Same skip-and-log contract as the live batch: an unrenderable event
    // drops only its own voice; the rest still play. One bad onset must never
    // silence an offline render either. A run of one refusal prints once;
    // `refused` keeps each distinct message for the caller.
    let mut notices = notice_tally();
    let mut last_refused: Option<String> = None;
    let mut refused: Vec<String> = Vec::new();
    let events =
        render_events(
            ordered,
            &plan,
            preroll,
            cps,
            lookup,
            |onset| match tallied_scalar_event(
                onset,
                sample_rate,
                cps,
                lookup,
                preroll,
                notices.as_mut(),
            ) {
                Ok(event) => Some(event),
                Err(message) => {
                    if last_refused.as_deref() != Some(message.as_str()) {
                        if rustel_voice::direct_diagnostic_logging() {
                            eprintln!(
                                "{}",
                                serde_json::json!({ "voice_refused": { "message": &message } })
                            );
                        }
                        if !refused.contains(&message) {
                            refused.push(message.clone());
                        }
                        last_refused = Some(message);
                    }
                    None
                }
            },
        );
    // A stop by now leaves no file: the writer has not made it yet.
    stop.check()?;
    let mut backend = scalar_backend(dispatch, library, max_polyphony, csound, &plan, stop);
    backend.set_preroll(preroll);
    if stems {
        backend.capture_stems();
    }
    let rustel_audio::RenderControl {
        mut observer,
        stop_when_silent,
        limiter,
        fader,
        ..
    } = control;
    let needs_observer = report || observer.is_some();
    let mut spoke_at = std::time::Instant::now();
    let mut tick_count = 0u64;
    let mut observed = |tick: rustel_audio::RenderTick<'_>| {
        if report {
            tick_count += 1;
            if (tick_count & 63) == 0 && spoke_at.elapsed() >= std::time::Duration::from_secs(2) {
                spoke_at = std::time::Instant::now();
                let written = (tick.frames_written as f64 / f64::from(sample_rate)).round();
                let total = (tick.frames_total as f64 / f64::from(sample_rate)).round();
                let percent =
                    (tick.frames_written as f64 / tick.frames_total.max(1) as f64 * 100.0).round();
                report_progress(
                    serde_json::json!({
                        "render_progress": {
                            "phase": "audio",
                            "secs_written": written,
                            "of_secs": total,
                            "percent": percent,
                        }
                    }),
                    || format!("rendering: {written} s of {total} s ({percent}%)"),
                );
            }
        }
        if let Some(observer) = observer.as_deref_mut() {
            observer(tick);
        }
    };
    let control = rustel_audio::RenderControl {
        observer: if needs_observer {
            Some(&mut observed)
        } else {
            None
        },
        cancelled: stop
            .transport
            .as_deref()
            .map(rustel_scheduler::Transport::stopped_flag),
        finish: stop.finish.as_deref(),
        stop_when_silent,
        limiter,
        fader,
    };
    let written = if stems {
        rustel_audio::write_stems_wav_events_controlled(
            path,
            &mut backend,
            sample_rate,
            frames as usize,
            events,
            control,
            format,
        )
    } else {
        rustel_audio::write_wav_events_controlled(
            path,
            &mut backend,
            sample_rate,
            frames as usize,
            events,
            control,
            format,
        )
    };
    print_notice_tally(notices);
    // The lines of the copies go out also for a render or a writer that
    // fails.
    let (render_lines, warnings) = print_plugin_problems(&plan);
    check_csound_errors(csound)?;
    let refused = refusals(refused, &plan, render_lines);
    let lines = plan_lines(&plan, warnings);
    written
        .map(|bytes| (bytes, refused, lines))
        .map_err(io::Error::other)
}

/// Read a 16-bit stereo WAV the writer above produced back as interleaved
/// f32, for encoding it another way.
pub fn read_pcm16_stereo_wav(path: &Path) -> io::Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[36..40] != b"data" {
        return Err(io::Error::other("not a WAV this engine wrote"));
    }
    let data = u32::from_le_bytes(bytes[40..44].try_into().unwrap_or([0; 4])) as usize;
    let end = (44 + data).min(bytes.len());
    Ok(bytes[44..end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32767.0)
        .collect())
}

/// Write a minimal RIFF/WAVE file of silent PCM samples.
pub fn write_silent_wav(
    path: impl AsRef<Path>,
    sample_rate: u32,
    channels: u16,
    duration_secs: f64,
) -> io::Result<usize> {
    write_silent_wav_inner(path.as_ref(), sample_rate, channels, duration_secs)
}

fn write_silent_wav_inner(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    duration_secs: f64,
) -> io::Result<usize> {
    // Every one of these values derives from caller input. Refuse a value
    // that cannot be encoded: a saturating multiply would hide the overflow
    // and write a plausible header for a file nobody asked for.
    if !duration_secs.is_finite() || duration_secs < 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("duration must be finite and non-negative, got {duration_secs}"),
        ));
    }
    if sample_rate == 0 || channels == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("sample_rate and channels must be non-zero, got {sample_rate}/{channels}"),
        ));
    }
    // Range-check every encoded field before narrowing. A wrapped field is
    // worse than a refusal: the header parses cleanly, describes a file that
    // does not exist, and nothing downstream can tell it is wrong. For
    // example, 4,000,000,000 Hz stereo needs a byte rate of 16e9, which does
    // not fit the u32 field.
    let block_align_u32 = u32::from(channels) * 2; // 16-bit
    let block_align = u16::try_from(block_align_u32).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{channels} channels needs a block alignment of {block_align_u32} \
                 bytes, which does not fit the 16-bit RIFF field"
            ),
        )
    })?;
    let byte_rate_u64 = u64::from(sample_rate) * u64::from(block_align);
    let byte_rate = u32::try_from(byte_rate_u64).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{sample_rate}Hz x {channels}ch needs a byte rate of \
                 {byte_rate_u64}, which does not fit the 32-bit RIFF field"
            ),
        )
    })?;
    let block_align_bytes = u32::from(block_align);
    let frames = (duration_secs * f64::from(sample_rate)).round();
    let data_bytes = frames * f64::from(block_align_bytes);
    // RIFF sizes are u32, so anything past that is unrepresentable regardless
    // of how much memory is available - refuse rather than emit a corrupt
    // header. `36 +` is the rest of the RIFF chunk, counted here so the header
    // field below cannot overflow either.
    if !data_bytes.is_finite() || data_bytes + 36.0 > f64::from(u32::MAX) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a {duration_secs}s render at {sample_rate}Hz x {channels}ch needs \
                 {data_bytes:.0} bytes of PCM, which a RIFF file cannot address \
                 (max {})",
                u32::MAX - 36
            ),
        ));
    }
    let data_bytes = data_bytes as u32;
    let mut file = File::create(path).map_err(|error| cannot_write(path, error))?;

    // RIFF header
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data_bytes).to_le_bytes())?;
    file.write_all(b"WAVE")?;

    // fmt chunk
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?; // PCM fmt chunk size
    file.write_all(&1u16.to_le_bytes())?; // PCM
    file.write_all(&channels.to_le_bytes())?;
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&byte_rate.to_le_bytes())?;
    file.write_all(&block_align.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?; // bits per sample

    // data chunk (silence)
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;
    // Stream the zeros in bounded chunks. One `vec![0u8; data_bytes]` for
    // the whole PCM body would hold hundreds of megabytes for a long render.
    const CHUNK: usize = 64 * 1024;
    let zeros = [0u8; CHUNK];
    let mut remaining = data_bytes as usize;
    while remaining > 0 {
        let n = remaining.min(CHUNK);
        file.write_all(&zeros[..n])?;
        remaining -= n;
    }
    Ok(data_bytes as usize)
}

/// Write a raw onset dump as JSON.
pub fn write_onset_dump(path: impl AsRef<Path>, onsets: &[OnsetEventJson]) -> io::Result<()> {
    write_onset_dump_until(path, onsets, &RenderStop::default())
}

/// [`write_onset_dump`], which a cancel of `stop` ends. A cancelled dump
/// leaves no file, and its error is [`rustel_audio::RENDER_CANCELLED`].
pub(crate) fn write_onset_dump_until(
    path: impl AsRef<Path>,
    onsets: &[OnsetEventJson],
    stop: &RenderStop,
) -> io::Result<()> {
    write_onset_dump_until_inner(path.as_ref(), onsets, stop)
}

fn write_onset_dump_until_inner(
    path: &Path,
    onsets: &[OnsetEventJson],
    stop: &RenderStop,
) -> io::Result<()> {
    /// A file that takes no write after a cancel.
    struct Cancellable<'a> {
        file: File,
        stop: &'a RenderStop,
    }
    impl Write for Cancellable<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.stop.cancelled() {
                return Err(io::Error::other(rustel_audio::RENDER_CANCELLED));
            }
            self.file.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }
    let cancelled = || io::Error::other(rustel_audio::RENDER_CANCELLED);
    if stop.cancelled() {
        return Err(cancelled());
    }
    // The dump of a long render is large: each write of the encoder goes
    // to the file in blocks.
    let mut dump = io::BufWriter::new(Cancellable {
        file: File::create(path).map_err(|error| cannot_write(path, error))?,
        stop,
    });
    let written = serde_json::to_writer_pretty(&mut dump, onsets)
        .map_err(io::Error::other)
        .and_then(|()| dump.flush());
    if written.is_err() && stop.cancelled() {
        drop(dump);
        // A part of a dump is no JSON.
        let _ = std::fs::remove_file(path);
        return Err(cancelled());
    }
    written
}

/// An error writing `path`, with the path in it: "No such file or
/// directory" alone sends a person hunting for which path it was.
fn cannot_write(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("cannot write {}: {error}", path.display()),
    )
}

#[cfg(test)]
mod stretch_chain_tests {
    //! `.stretch()` is the first stage of a voice's main chain: the delay and
    //! reverb sends hear the shifted signal, and the vocoder's latency is
    //! compensated so the voice lands on its beat.

    const RATE: usize = crate::session::DEFAULT_SAMPLE_RATE as usize;

    /// The left channel of `seconds` of `score`.
    fn render(score: &str, seconds: f64) -> Vec<f32> {
        let mut session = crate::Session::new().expect("session");
        session.evaluate(score).expect("score");
        let pcm = session.render_pcm(seconds).expect("render");
        pcm.as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect()
    }

    /// The strongest frequency between 400 and 560 Hz in `signal`, to half a hertz.
    fn dominant_hz(signal: &[f32]) -> f64 {
        let power = |hz: f64| {
            let coefficient = 2.0 * (std::f64::consts::TAU * hz / RATE as f64).cos();
            let (mut previous, mut before) = (0.0f64, 0.0f64);
            for &sample in signal {
                let next = f64::from(sample) + coefficient * previous - before;
                before = previous;
                previous = next;
            }
            previous * previous + before * before - coefficient * previous * before
        };
        (800..1120)
            .map(|half| f64::from(half) / 2.0)
            .max_by(|a, b| power(*a).total_cmp(&power(*b)))
            .expect("a frequency")
    }

    /// The first frame at or after `from` whose level reaches a tenth of the
    /// peak of `left[from..to]`.
    fn onset(left: &[f32], from: usize, to: usize) -> usize {
        let window = &left[from..to];
        let peak = window
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak > 1e-4, "nothing sounds between {from} and {to}");
        from + window
            .iter()
            .position(|sample| sample.abs() >= 0.1 * peak)
            .expect("a frame at the peak")
    }

    /// At a factor of 0 the vocoder shifts nothing, so a stretched voice lines
    /// up with the unstretched one.
    #[test]
    fn an_identity_stretch_lands_where_the_unstretched_voice_does() {
        let plain = render("s(\"~ white\")", 2.0);
        let stretched = render("s(\"~ white\").stretch(0)", 2.0);
        let window = RATE * 6 / 5..RATE * 17 / 10;
        let correlation = |lag: isize| -> f64 {
            window
                .clone()
                .map(|frame| {
                    let shifted = frame.checked_add_signed(lag).expect("in range");
                    f64::from(plain[frame]) * f64::from(stretched[shifted])
                })
                .sum()
        };
        let lag = (-400..=400)
            .max_by(|a, b| correlation(*a).total_cmp(&correlation(*b)))
            .expect("a lag");
        assert!(
            lag.abs() <= 1,
            "the stretched voice lands {lag} frames from the unstretched one"
        );

        // A pre-roll changes no sample: each time of a note stays in the
        // time of the file, and the frames of the pre-roll are not kept.
        let rate = RATE as u32;
        let render_with = |value: serde_json::Value, time: f64, preroll: u64| {
            let onsets = [crate::OnsetEventJson {
                onset_id: 1,
                generation: 1,
                whole_begin: String::new(),
                whole_begin_cycle: crate::hap_json::CachedCycle::default(),
                duration_secs: 0.5,
                target_time: time,
                live_controls: [0; 4],
                ui_visuals: 0,
                cps: None,
                value: crate::ValueJson::Raw(value),
                value_show: String::new(),
                non_finite_control: None,
                log_line: None,
                suppress_local_audio: false,
                is_part_update: false,
            }];
            let ordered = super::musical_order(&onsets, rate);
            let stop = super::RenderStop::default();
            let plan = super::plan_render(&ordered, rate, None, &stop, false).expect("plan");
            let dispatch = rustel_audio::DspDispatch::automatic();
            let polyphony = rustel_audio::MAX_POLYPHONY;
            let frames = RATE * 3 / 2;
            let (pcm, refused) = super::render_scalar_pcm(
                rate, frames, ordered, 0.5, None, dispatch, polyphony, None, &plan, preroll, &stop,
            )
            .expect("render");
            assert!(refused.is_empty(), "{refused:?}");
            pcm
        };
        for (value, time) in [
            (serde_json::json!({ "s": "white" }), 0.25),
            // Frame 48 000 is on a quantum edge.
            (serde_json::json!({ "s": "supersaw", "note": 48 }), 1.0),
            (serde_json::json!({ "s": "sine", "note": 57, "fm": 2 }), 0.1),
            (serde_json::json!({ "s": "bytebeat" }), 0.3),
            (
                serde_json::json!({ "s": "sawtooth", "note": 45, "partials": [1, 0.5, 0.25] }),
                0.2,
            ),
            (
                serde_json::json!({ "s": "sawtooth", "note": 45, "cutoff": 800, "lprate": 2, "lpdepth": 0.5 }),
                0.4,
            ),
            (serde_json::json!({ "s": "sbd" }), 0.0),
            (serde_json::json!({ "s": "white", "stretch": 0 }), 0.0),
        ] {
            let plain = render_with(value.clone(), time, 0);
            assert!(plain.iter().any(|sample| sample.abs() > 1e-4), "{value}");
            let prerolled = render_with(value.clone(), time, 256);
            assert_eq!(prerolled.len(), plain.len(), "{value}");
            let moved = plain
                .iter()
                .zip(&prerolled)
                .position(|(a, b)| a.to_bits() != b.to_bits());
            assert_eq!(moved, None, "{value} at {time} s");
        }
    }

    /// The echo repeats the shifted note one delay time after it.
    #[test]
    fn a_stretched_voice_echoes_its_shifted_signal_one_delay_time_later() {
        let left = render(
            "note(\"~ a4\").s(\"sine\").clip(0.2).stretch(0.1)\
         .delay(0.5).delaytime(0.5).delayfeedback(0.2)",
            2.0,
        );
        let dry_hz = dominant_hz(&left[RATE * 21 / 20..RATE * 6 / 5]);
        let echo_hz = dominant_hz(&left[RATE * 31 / 20..RATE * 17 / 10]);
        assert!(
            dry_hz > 470.0,
            "the dry note is shifted up from 440: {dry_hz}"
        );
        assert!(
            (echo_hz - dry_hz).abs() <= 2.0,
            "the echo sounds at {echo_hz} Hz where the dry note sounds at {dry_hz} Hz"
        );
        let dry = onset(&left, RATE * 9 / 10, RATE * 13 / 10);
        let echo = onset(&left, RATE * 13 / 10, RATE * 19 / 10);
        let gap = echo as isize - dry as isize;
        assert!(
            (gap - RATE as isize / 2).abs() <= 64,
            "the echo arrives {gap} frames after the dry note, not one delay time"
        );
    }

    /// The reverb carries the shifted note, and starts with it.
    #[test]
    fn a_stretched_voice_reverberates_its_shifted_signal_from_its_onset() {
        let reverb_lead = |stretch: &str| {
            let dry = render(
                &format!("note(\"~ a4\").s(\"sine\").clip(0.2){stretch}"),
                2.0,
            );
            let wet = render(
                &format!("note(\"~ a4\").s(\"sine\").clip(0.2){stretch}.room(1).dry(0)"),
                2.0,
            );
            let from = RATE * 9 / 10;
            let to = RATE * 3 / 2;
            let lead = onset(&wet, from, to) as isize - onset(&dry, from, to) as isize;
            (lead, dominant_hz(&dry[RATE * 21 / 20..RATE * 6 / 5]), wet)
        };
        let (plain_lead, _, _) = reverb_lead("");
        let (stretched_lead, dry_hz, wet) = reverb_lead(".stretch(0.1)");
        let tail_hz = dominant_hz(&wet[RATE * 13 / 10..RATE * 18 / 10]);
        assert!(
            dry_hz > 470.0,
            "the dry note is shifted up from 440: {dry_hz}"
        );
        assert!(
            (tail_hz - dry_hz).abs() <= 3.0,
            "the reverb sounds at {tail_hz} Hz where the dry note sounds at {dry_hz} Hz"
        );
        assert!(
            (stretched_lead - plain_lead).abs() <= 128,
            "a stretched voice's reverb starts {stretched_lead} frames from its dry note; \
         an unstretched voice's starts {plain_lead} frames from it"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_onset_dump_leaves_no_file() {
        let transport = std::sync::Arc::new(rustel_scheduler::Transport::default());
        let stop = RenderStop {
            transport: Some(std::sync::Arc::clone(&transport)),
            finish: None,
        };
        let path = std::env::temp_dir().join(format!(
            "rustel-cancelled-onset-dump-{}.json",
            std::process::id()
        ));
        write_onset_dump_until(&path, &[], &stop).expect("a dump of no onset");
        assert_eq!(std::fs::read_to_string(&path).expect("the dump"), "[]");
        std::fs::remove_file(&path).expect("remove the dump");
        transport.stop();
        let error = write_onset_dump_until(&path, &[], &stop).expect_err("a cancelled dump");
        assert_eq!(error.to_string(), rustel_audio::RENDER_CANCELLED);
        assert!(!path.exists());
    }

    // Exact PCM cannot distinguish these kernel choices. Observe only the
    // backend constructed by this test thread, without changing selection.
    std::thread_local! {
        pub(super) static BUILT_DISPATCH: std::cell::Cell<Option<DspDispatch>> = const {
            std::cell::Cell::new(None)
        };
    }

    fn assert_built_dispatch(expected: DspDispatch) {
        let actual = BUILT_DISPATCH.take().expect("constructed scalar backend");
        let selection = |dispatch: DspDispatch| {
            (
                dispatch.is_forced_portable(),
                dispatch.convolution_kernel_kind(),
                dispatch.supersaw_kernel_kind(),
                dispatch.wavetable_kernel_kind(),
            )
        };
        assert_eq!(selection(actual), selection(expected));
    }

    const DISPATCH_SAMPLE_RATE: u32 = 48_000;
    const DISPATCH_DURATION: f64 = 0.125;

    fn native_render_session(dispatch: DspDispatch) -> crate::Session {
        use rustel_core::{Value, pure};

        let mut session = crate::Session::with_config(crate::SessionConfig {
            cps: 1.0,
            sample_rate: DISPATCH_SAMPLE_RATE,
            dsp_dispatch: dispatch,
            ..crate::SessionConfig::default()
        })
        .expect("render session");
        session.set_direct_diagnostic_logging(false);
        session
            .set_pattern(pure(Value::object(vec![
                ("s".into(), Value::Str("supersaw".into())),
                ("note".into(), Value::F64(48.0)),
                ("gain".into(), Value::F64(0.1)),
                ("unison".into(), Value::F64(8.0)),
                ("detune".into(), Value::F64(0.35)),
                ("spread".into(), Value::F64(0.8)),
                ("room".into(), Value::F64(0.2)),
                ("roomsize".into(), Value::F64(0.2)),
            ])))
            .expect("native pattern");
        assert!(!session.active_needs_host());
        session
    }

    fn assert_exact_render(expected: &[f32], actual: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        assert!(actual.iter().any(|sample| sample.abs() > 1e-6));
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert!(actual.is_finite() && expected.is_finite());
            assert_eq!(actual.to_bits(), expected.to_bits(), "sample {index}");
        }
    }

    #[test]
    fn native_session_render_routes_retain_dispatch_and_exact_pcm() {
        let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("render directory");
        let automatic = DspDispatch::automatic();
        let onsets = native_render_session(automatic)
            .play(DISPATCH_DURATION)
            .expect("dispatch workload onsets")
            .onsets;
        assert_eq!(onsets.len(), 1);
        let event = scalar_event(
            &onsets[0],
            DISPATCH_SAMPLE_RATE,
            1.0,
            &rustel_voice::BundledOnly,
        )
        .expect("dispatch workload voice");
        assert!(matches!(
            event.synth,
            Some(rustel_audio::SynthSource::Supersaw { voices: 8.0, .. })
        ));
        assert!(event.controls.reverb.is_some_and(|reverb| reverb.wet > 0.0));
        let expected = native_render_session(automatic)
            .render_pcm(DISPATCH_DURATION)
            .expect("reference PCM");
        assert_eq!(expected.len(), 12_000);
        assert_built_dispatch(automatic);
        #[cfg(feature = "mp3-export")]
        let reference_mp3 = {
            let path = directory.path().join("reference.mp3");
            encode_mp3(&path, DISPATCH_SAMPLE_RATE, &expected).expect("reference MP3");
            std::fs::read(path).expect("reference MP3 bytes")
        };

        for dispatch in [automatic, DspDispatch::portable()] {
            let preference = if dispatch.is_forced_portable() {
                "portable"
            } else {
                "auto"
            };
            BUILT_DISPATCH.set(None);
            let actual = native_render_session(dispatch)
                .render_pcm(DISPATCH_DURATION)
                .expect("selected PCM");
            assert_built_dispatch(dispatch);
            assert_exact_render(&expected, &actual);

            for (name, format) in [
                ("float.wav", RenderFormat::ScalarF32Wav),
                ("pcm16.wav", RenderFormat::ScalarWav),
                #[cfg(feature = "mp3-export")]
                ("controlled.mp3", RenderFormat::ScalarMp3),
            ] {
                let path = directory.path().join(format!("{preference}-{name}"));
                assert!(!path.exists(), "render destination must be fresh");
                let mut pcm = Vec::new();
                let mut observe = |tick: rustel_audio::RenderTick<'_>| {
                    pcm.extend_from_slice(tick.block);
                };
                BUILT_DISPATCH.set(None);
                let report = native_render_session(dispatch)
                    .render_controlled(
                        DISPATCH_DURATION,
                        &path,
                        format,
                        false,
                        Some(&mut observe),
                        None,
                    )
                    .expect("controlled render");
                assert_built_dispatch(dispatch);
                assert_eq!(report.duration_secs, DISPATCH_DURATION, "{name}");
                assert_exact_render(&expected, &pcm);
                let bytes = std::fs::read(path).expect("encoded audio");
                assert!(!bytes.is_empty());
                if format == RenderFormat::ScalarF32Wav {
                    let decoded = rustel_audio::decode_wav(&bytes).expect("float WAV");
                    assert_exact_render(&expected, decoded.pcm());
                }

                // A finish before the first frame ends the render with no
                // file.
                let ended = directory.path().join(format!("{preference}-ended-{name}"));
                let error = native_render_session(dispatch)
                    .render_controlled(
                        DISPATCH_DURATION,
                        &ended,
                        format,
                        false,
                        None,
                        Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                            true,
                        ))),
                    )
                    .err();
                assert!(
                    matches!(&error, Some(crate::RuntimeError::Message(message))
                        if message == RENDER_ENDED_BEFORE_AUDIO),
                    "{name}: {error:?}"
                );
                assert!(!ended.exists(), "{name}: the finished render wrote a file");
            }

            #[cfg(feature = "mp3-export")]
            {
                // Without an observer MP3 takes the shared in-memory PCM route,
                // not the staged WAV route exercised above.
                let path = directory.path().join(format!("direct-{preference}.mp3"));
                assert!(!path.exists(), "direct MP3 destination must be fresh");
                BUILT_DISPATCH.set(None);
                native_render_session(dispatch)
                    .render(DISPATCH_DURATION, &path, RenderFormat::ScalarMp3)
                    .expect("direct MP3 render");
                assert_built_dispatch(dispatch);
                assert_eq!(std::fs::read(path).expect("MP3 bytes"), reference_mp3);
            }
        }
    }

    #[test]
    fn export_limiter_applies_to_file_renders_without_a_progress_observer() {
        let directory = tempfile::tempdir().expect("render directory");
        let render = |name, format| {
            let mut session = native_render_session(DspDispatch::automatic());
            session.set_export_limiter(Some(rustel_audio::RenderLimiter {
                settings: rustel_audio::LimiterSettings {
                    threshold_db: -40.0,
                    character: rustel_audio::LimiterCharacter::Transparent,
                },
                makeup: false,
            }));
            let path = directory.path().join(name);
            session
                .render(DISPATCH_DURATION, &path, format)
                .expect("render");
            path
        };
        let wav = render("limited.wav", RenderFormat::ScalarWav);
        let pcm = read_pcm16_stereo_wav(&wav).expect("WAV");
        let peak = pcm
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!((0.009..0.0101).contains(&peak), "ceiling: {peak}");
        #[cfg(feature = "mp3-export")]
        {
            let mp3 = render("limited.mp3", RenderFormat::ScalarMp3);
            let expected = directory.path().join("expected.mp3");
            encode_mp3(&expected, DISPATCH_SAMPLE_RATE, &pcm).expect("encode limited WAV");
            assert_eq!(
                std::fs::read(mp3).unwrap(),
                std::fs::read(expected).unwrap()
            );
        }
    }

    #[test]
    fn saved_session_render_routes_retain_dispatch() {
        let source = include_str!("../tests/e2e/scores/corpus/regressions/supersaw-plain.strudel");
        let saves = [(0.0, source.to_owned())];
        let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("render directory");
        for mp3 in [
            false,
            #[cfg(feature = "mp3-export")]
            true,
        ] {
            let mut expected = None;
            for dispatch in [DspDispatch::automatic(), DspDispatch::portable()] {
                let mut session = crate::Session::with_config(crate::SessionConfig {
                    cps: 1.0,
                    sample_rate: DISPATCH_SAMPLE_RATE,
                    dsp_dispatch: dispatch,
                    ..crate::SessionConfig::default()
                })
                .expect("replay session");
                session.set_direct_diagnostic_logging(false);
                let preference = if dispatch.is_forced_portable() {
                    "portable"
                } else {
                    "auto"
                };
                let extension = if mp3 { "mp3" } else { "wav" };
                let path = directory
                    .path()
                    .join(format!("replay-{preference}.{extension}"));
                assert!(!path.exists(), "replay destination must be fresh");
                BUILT_DISPATCH.set(None);
                let report = session
                    .render_session(
                        &saves,
                        crate::Language::Strudel,
                        0.0,
                        Some(DISPATCH_DURATION),
                        &path,
                        mp3,
                    )
                    .expect("saved session render");
                assert!(report.onset_count > 0);
                assert!(report.query_threw.is_none());
                assert_built_dispatch(dispatch);
                let bytes = std::fs::read(path).expect("replay audio bytes");
                assert!(!bytes.is_empty());
                if !mp3 {
                    let decoded = rustel_audio::decode_wav(&bytes).expect("replay WAV");
                    assert_eq!(decoded.pcm().len(), 12_000);
                    assert!(decoded.pcm().iter().all(|sample| sample.is_finite()));
                    assert!(decoded.pcm().iter().any(|sample| sample.abs() > 1e-6));
                }
                if let Some(expected) = &expected {
                    assert_eq!(&bytes, expected);
                } else {
                    expected = Some(bytes);
                }
            }
        }
    }

    #[test]
    fn an_in_memory_render_over_the_pcm_budget_is_refused_not_allocated() {
        // The mp3 shortcut and `Session::render_pcm` hold the whole render
        // body in memory, where the streamed WAV writer holds one block.
        // Without a budget the only ceiling on `vec![0.0f32; frames * 2]`
        // was `usize::MAX` frames. The budget is checked on the pure frame
        // count, so a regression here fails an assertion rather than
        // allocating; the CLI test covers the wiring end to end.
        let max = MAX_IN_MEMORY_FRAMES as usize;
        // The boundary is the Pcm16 WAV twin's: the largest whole frame
        // whose 16-bit stereo body plus header a RIFF file can address.
        const _: () = assert!(
            MAX_IN_MEMORY_FRAMES * PCM16_STEREO_FRAME_BYTES + 36 <= u32::MAX as u64
                && (MAX_IN_MEMORY_FRAMES + 1) * PCM16_STEREO_FRAME_BYTES + 36 > u32::MAX as u64
        );
        assert_eq!(
            in_memory_render_frames(1, max as f64).expect("at the ceiling"),
            max
        );
        let past = in_memory_render_frames(1, max as f64 + 1.0)
            .expect_err("one frame past the ceiling must be refused");
        assert_eq!(past.kind(), io::ErrorKind::InvalidInput);
        assert!(
            past.to_string()
                .contains("which an in-memory render cannot hold"),
            "{past}"
        );
        // Six hours at 48 kHz fits the 16-bit twin (and `--format wav`), so
        // it must fit here too: a 4-bytes-per-frame budget, not the f32
        // buffer's 8, keeps the two mp3 routes admitting the same renders.
        assert_eq!(
            in_memory_render_frames(48_000, 6.0 * 3600.0).expect("6 h at 48 kHz fits"),
            1_036_800_000
        );
        // A legal CLI ask past it: 24 h at 48 kHz.
        assert!(in_memory_render_frames(48_000, 86_400.0).is_err());
        // A hostile tape end: a sample rate that only just fits a u32, for a
        // day. Frame counts this large must not wrap on their way to the
        // comparison.
        let hostile = in_memory_render_frames(u32::MAX, 86_400.0)
            .expect_err("a huge sample rate must be refused");
        assert!(hostile.to_string().contains("PCM bytes"), "{hostile}");
        // An ordinary render still runs: the budget is a ceiling, not a
        // smaller default.
        render_scalar_pcm_with_refusals(
            48_000,
            1.0,
            &[],
            1.0,
            None,
            DspDispatch::automatic(),
            rustel_audio::MAX_POLYPHONY,
            None,
            &RenderStop::default(),
        )
        .expect("an ordinary in-memory render still renders");
    }

    /// `.midi()` takes the place of local audio, as on strudel.cc: a hap with
    /// only `ccn` and `ccv` sent to MIDI renders silence, not the default
    /// synth, and a routed note is silent too.
    #[test]
    fn a_hap_sent_to_midi_plays_no_local_audio() {
        let render = |value: serde_json::Value| {
            let (pcm, refused, _) = render_scalar_pcm_with_refusals(
                48_000,
                0.5,
                &[onset(value)],
                1.0,
                None,
                DspDispatch::automatic(),
                rustel_audio::MAX_POLYPHONY,
                None,
                &RenderStop::default(),
            )
            .expect("render");
            assert!(refused.is_empty(), "{refused:?}");
            pcm.iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(render(serde_json::json!({ "ccn": 74, "ccv": 1 })) > 0.0);
        assert_eq!(
            render(serde_json::json!({ "ccn": 74, "ccv": 1, "midiport": 0 })),
            0.0
        );
        assert_eq!(
            render(serde_json::json!({ "note": 60, "midiport": "IAC" })),
            0.0
        );
    }

    // The direct note-grammar probe now exercises the shared resolver.

    fn onset(value: serde_json::Value) -> OnsetEventJson {
        OnsetEventJson {
            onset_id: 7,
            generation: 1,
            whole_begin: "0/1".into(),
            whole_begin_cycle: crate::hap_json::CachedCycle::default(),
            duration_secs: 0.25,
            target_time: 0.0,
            live_controls: [0; 4],
            ui_visuals: 0,
            cps: None,
            value: crate::ValueJson::Raw(value),
            value_show: String::new(),
            non_finite_control: None,
            log_line: None,
            suppress_local_audio: false,
            is_part_update: false,
        }
    }

    /// A play skips a voice before its start, as an export does, and
    /// plays the rest.
    #[test]
    fn a_play_skips_a_voice_before_its_start() {
        let early = OnsetEventJson {
            target_time: -0.01,
            ..onset(serde_json::json!({"s": "sine", "note": 60}))
        };
        let on_time = onset(serde_json::json!({"s": "sine", "note": 64}));
        let events =
            scalar_events(&[early, on_time], 48_000, 0.5, &rustel_voice::BundledOnly).unwrap();
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn preview_ownership_reaches_audio_controls_without_tagging_the_score() {
        for (value, epoch) in [
            (
                serde_json::json!({"s": "sine", "note": "c4", "__rustelPreview": 42.0}),
                42,
            ),
            (serde_json::json!({"s": "sine", "note": "c4"}), 0),
        ] {
            let event =
                scalar_event(&onset(value), 48_000, 0.5, &rustel_voice::BundledOnly).unwrap();
            assert_eq!(event.controls.preview_epoch, epoch);
        }
    }

    #[test]
    fn live_conversion_does_not_drop_scalar_fields() {
        let mut onset = onset(serde_json::json!({
            "s": "square",
            "freq": 220.0,
            "gain": 0.4,
            "velocity": 0.5,
            "postgain": 0.8,
            "attack": 0.02,
            "decay": 0.03,
            "sustain": 0.25,
            "release": 0.1,
            "pan": 1.0,
            "cutoff": 700.0,
            "resonance": 6.0
        }));
        onset.generation = 9;
        onset.ui_visuals = 0b101;
        onset.live_controls = [11, 12, 13, 0];
        onset.target_time = 480.25 / 48_000.0;
        let scalar = scalar_event(&onset, 48_000, 0.5, &rustel_voice::BundledOnly)
            .expect("offline conversion");
        let live = live_audio_event(&onset, 48_000, 0.5, &rustel_voice::BundledOnly, |_| None)
            .expect("live conversion");
        assert_eq!(live.target_frame, scalar.onset_frame);
        assert_eq!(scalar.onset_frame, 481);
        assert!((scalar.onset_lead - 0.75).abs() < f32::EPSILON);
        assert_eq!(live.onset_lead, scalar.onset_lead);
        assert_eq!(live.freq_hz, scalar.freq_hz);
        assert_eq!(live.gain, scalar.gain);
        assert_eq!(live.duration_secs, scalar.duration_secs);
        // Everything but the slider tokens crosses both conversions. Only the
        // live device can be handed a new value while the note sounds, so only
        // it carries the binding - and only it pays the per-sample gain.
        assert_eq!(
            live.controls,
            rustel_audio::OscillatorControls {
                live_controls: [11, 12, 13, 0],
                ..scalar.controls
            }
        );
        assert_eq!(scalar.controls.live_controls, [0; 4]);
        assert_eq!(scalar.generation, onset.generation);
        assert_eq!(scalar.ui_visuals, onset.ui_visuals);
        assert_eq!(live.generation, onset.generation);
        assert_eq!(live.ui_visuals, onset.ui_visuals);
    }

    #[test]
    fn gain_modulation_keeps_the_constant_graph_and_pcm_even_with_slider_provenance() {
        let mut onset = onset(serde_json::json!({
            "s": "sine", "gain": 0.5,
            "lfo": { "a": { "control": "gain", "rate": 4, "depth": 4 } }
        }));
        let constant = scalar_event(&onset, 48_000, 0.5, &rustel_voice::BundledOnly).unwrap();
        onset.live_controls = [11, 0, 0, 0];
        let mut bound = scalar_event(&onset, 48_000, 0.5, &rustel_voice::BundledOnly).unwrap();
        bind_live_controls(&mut bound, &onset);
        assert!(
            bound
                .controls
                .lfos
                .iter()
                .flatten()
                .any(|lfo| lfo.target == rustel_audio::ModTarget::Gain)
        );
        assert_eq!(bound.controls.live_controls, [0; 4]);
        assert_eq!(bound, constant);
        let render = |event| {
            rustel_audio::render_pcm(
                &mut rustel_audio::ScalarBackend::new(),
                48_000,
                24_000,
                &[event],
            )
            .unwrap()
        };
        assert_eq!(render(bound), render(constant));
    }

    #[test]
    fn cutoff_envelope_keeps_its_own_automation_and_reports_hide_binding_tokens() {
        let mut onset =
            onset(serde_json::json!({ "s": "sine", "gain": 0.5, "cutoff": 800, "lpenv": 2 }));
        onset.live_controls = [11, 12, 13, 0];
        let mut event = scalar_event(&onset, 48_000, 0.5, &rustel_voice::BundledOnly).unwrap();
        bind_live_controls(&mut event, &onset);
        assert!(event.controls.filters.lowpass_envelope.is_some());
        assert_eq!(event.controls.live_controls, [11, 0, 13, 0]);
        assert!(
            serde_json::to_value(onset)
                .unwrap()
                .get("live_controls")
                .is_none()
        );
    }

    #[test]
    fn an_offline_render_folds_a_slider_gain_in_exactly_as_a_literal_one() {
        // A bound gain leaves the source amplitude and is multiplied back in
        // per sample, so a drag moves a note that is already sounding. Offline
        // nothing can move the slider, and the extra multiply is a different
        // f32 association: it shifted about a third of the samples of
        // `corpus/songs/avril-14th` by one ULP and broke its golden.
        for score in [
            r#"note("c4 e4").s("square").gain(GAIN)"#,
            // The split path as well: a nonlinear shaper is fed the source
            // BEFORE the gain, so the gain is divided back out of the source
            // amplitude and multiplied in after the chain.
            r#"note("c4 e4").s("square").transient(0.5).gain(GAIN)"#,
        ] {
            let mut expected: Option<Vec<f32>> = None;
            for gain in ["0.693", "slider(0.693)"] {
                let mut session = crate::Session::with_config(crate::SessionConfig {
                    cps: 1.0,
                    sample_rate: DISPATCH_SAMPLE_RATE,
                    ..crate::SessionConfig::default()
                })
                .expect("slider render session");
                session.set_direct_diagnostic_logging(false);
                session
                    .evaluate(&score.replace("GAIN", gain))
                    .expect("score with a gain");
                let pcm = session.render_pcm(DISPATCH_DURATION).expect("render");
                match &expected {
                    Some(expected) => assert_exact_render(expected, &pcm),
                    None => expected = Some(pcm),
                }
            }
        }
    }
}

#[cfg(test)]
mod limit_control_tests {
    /// `.limit()` holds the voice's ceiling all the way to the samples.
    ///
    /// The unit tests prove the DSP; this proves the wiring. A control
    /// that parses and rides the event must also reach the audio.
    #[test]
    fn a_limited_voice_never_passes_its_ceiling() {
        let loud = "$: s(\"bd*4\").distort(\"9:1\").postgain(8)";
        let render = |source: &str| {
            let mut session = crate::Session::new().expect("session");
            session.evaluate(source).expect("score");
            session.render_pcm(1.0).expect("render")
        };
        let peak = |pcm: &[f32]| pcm.iter().fold(0.0f32, |worst, s| worst.max(s.abs()));
        let peak_of = |source: &str| peak(&render(source));

        // Unlimited, this is eight times full scale.
        let bare = peak_of(loud);
        assert!(bare >= 4.0, "the test signal is not loud enough: {bare}");

        // Held, and held AT the number asked for rather than merely under
        // it: -6 dBFS is 0.5011872, and a limiter that landed at 0.3 would
        // be reducing far more than it was told to.
        let held = peak_of(&format!("{loud}.limit(\"-6\")"));
        assert!(
            (held - 0.501_187_2).abs() < 1e-4,
            "a -6 dBFS ceiling gave {held}, not the 0.5011872 asked for"
        );

        // Every character holds, at the ceiling and not under it...
        let mut rendered = Vec::new();
        for character in ["transparent", "punchy", "warm", "hard"] {
            let pcm = render(&format!("{loud}.limit(\"-12:{character}\")"));
            let held = peak(&pcm);
            assert!(
                (held - 0.251_188_64).abs() < 1e-4,
                "{character}: a -12 dBFS ceiling gave {held}"
            );
            rendered.push((character, pcm));
        }
        // ...and they are four different limiters, not one name that the
        // wire dropped. Same ceiling, so the peak cannot tell them apart;
        // different runways and releases, so the waveform under it can.
        for pair in rendered.windows(2) {
            let [(before, first), (after, second)] = pair else {
                unreachable!("windows(2)")
            };
            let apart = first
                .iter()
                .zip(second.iter())
                .fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
            assert!(
                apart > 1e-3,
                "{before} and {after} rendered the same: limitchar never reached the DSP"
            );
        }

        // Every way the documentation says you may call it, because the
        // ceiling being an ordinary argument is the whole point of the
        // second one: `limit(slider(...), "hard")` is what puts a fader on
        // it, and it only works if the character can be passed separately
        // rather than glued into a mini-notation string.
        for call in [
            "limit(\"-6:hard\")",
            "limit(-6)",
            "limit(-6, \"hard\")",
            "limit(slider(-6, -24, 0), \"hard\")",
        ] {
            let held = peak_of(&format!("{loud}.{call}"));
            assert!(
                (held - 0.501_187_2).abs() < 1e-4,
                "{call} gave {held}, not the -6 dBFS it asked for"
            );
        }
        // And the character really is the second argument, not decoration:
        // same ceiling, so only the waveform under it can tell them apart.
        let render_call = |call: &str| render(&format!("{loud}.{call}"));
        let hard = render_call("limit(-6, \"hard\")");
        let warm = render_call("limit(-6, \"warm\")");
        let apart = hard
            .iter()
            .zip(warm.iter())
            .fold(0.0f32, |worst, (a, b)| worst.max((a - b).abs()));
        assert!(
            apart > 1e-3,
            "the second argument never reached the character: {apart}"
        );

        // `.stretch()` is first in the voice's chain, ahead of the insert,
        // so the ceiling holds a stretched voice too, although the vocoder
        // does not preserve level.
        let stretched = peak_of(&format!("{loud}.limit(\"-6\").stretch(0.5)"));
        assert!(
            (stretched - 0.501_187_2).abs() < 1e-4,
            "a stretched voice's -6 dBFS ceiling gave {stretched}"
        );

        // Every voice that asks for a limiter gets one, also past sixteen
        // simultaneous voices: `all(x => x.limit(...))` asks for one per
        // voice in the whole set.
        for voices in [1usize, 16, 17, 40] {
            let stack: Vec<String> = (0..voices)
                .map(|n| {
                    format!(
                        "$: s(\"sawtooth\").note({}).postgain(8).release(4).limit(\"-6\")",
                        40 + n
                    )
                })
                .collect();
            let peak = peak_of(&stack.join("\n"));
            // They sum, so the stack is louder than one voice; what has to
            // hold is that no voice is louder than the ceiling, which the
            // sum being at most `voices` times it is enough to show.
            let each = peak / voices as f32;
            assert!(
                each <= 0.501_187_2 + 1e-3,
                "{voices} limited voices average {each} a voice against a 0.5011872 ceiling: \
                 one of them did not get a limiter"
            );
        }

        // And a ceiling above the signal changes nothing audible.
        let quiet = "$: s(\"bd*4\").postgain(0.2)";
        let plain = peak_of(quiet);
        let limited = peak_of(&format!("{quiet}.limit(\"-1\")"));
        assert!(
            (plain - limited).abs() < 0.01,
            "a ceiling nothing reaches should be inaudible: {plain} vs {limited}"
        );
    }
}

#[cfg(test)]
mod onset_frame_edge_tests {
    use super::*;

    /// The edge is the exact boundary of [`onset_frame_at`]: the instant on
    /// it has the frame, and the instant one unit in the last place before
    /// it has an earlier one. Checked across rates and frame magnitudes,
    /// where the quotient rounds differently.
    #[test]
    fn the_edge_is_the_first_instant_on_its_frame() {
        for sample_rate in [8_000, 44_100, 48_000, 88_200, 96_000, 192_000] {
            let frames = (1..=4_096u64)
                .chain((0..40).map(|power| (1u64 << power) + 1))
                .chain((1..2_000).map(|step| step * 6_000 + 1_280))
                .chain([49_280, 16_800, 1_000_000_007, 172_800_000_000]);
            for frame in frames {
                let edge = onset_frame_edge(frame, sample_rate);
                assert!(
                    onset_frame_at(edge, sample_rate) >= frame,
                    "{sample_rate} Hz: the edge of frame {frame} is on an earlier frame"
                );
                assert!(
                    onset_frame_at(edge.next_down(), sample_rate) < frame,
                    "{sample_rate} Hz: an instant before the edge of frame {frame} is on it"
                );
            }
        }
    }

    /// No onset has a frame before the first frame, so no onset is before
    /// its edge: not the onset at time zero, and not an onset before time
    /// zero that `onset_frame_at` puts on frame zero.
    #[test]
    fn no_onset_is_before_the_edge_of_the_first_frame() {
        let edge = onset_frame_edge(0, 48_000);
        assert!(edge.is_finite());
        for on_the_first_frame in [0.0, -0.000_000_5 / 48_000.0, -0.9 / 48_000.0] {
            assert_eq!(onset_frame_at(on_the_first_frame, 48_000), 0);
            assert!(on_the_first_frame >= edge);
        }
    }
}
