//! Native SuperCollider `OrbitInsert` bridge for `rustel-runtime`.
//!
//! Wraps [`rustel_supercollider::ScVoiceEngine`] behind [`rustel_audio::OrbitInsert`]
//! with fixed-size inline queues so every audio-callback method (`note`,
//! `set_param`, `score`, `cut_notes`, `reset`, `process`) performs no heap
//! allocations and takes no locks.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rustel_audio::{
    InsertControls, InsertKey, InsertNote, InsertParam, MAX_INSERT_PARAMS, OrbitInsert,
};
use rustel_supercollider::{
    BufferRequest, CompiledProgram, MidiDefSpec, OscDefSpec, PLUGIN_ID, ScBuffer, ScProgramSpec,
    ScVoiceEngine, SynthGraph,
};
use rustel_voice::{ScConsumedControls, ScVoiceRequest, sc_chain_id};

use crate::score_import::ScoreImportAccess;

/// Sentinel `InsertControls::score` marking a continuous persistent engine
/// (`{ ... }.play`, imperative `Synth(...)`, `Ndef`).
const PERSISTENT_PING_SCORE: u64 = 1;
/// High-bit tag encoding a persistent engine lease duration (frames in low 32 bits).
const PERSISTENT_PING_BASE: u64 = 1u64 << 32;
/// Mask for checking whether a score word carries a persistent lease duration.
const PERSISTENT_PING_MASK: u64 = !0xFFFF_FFFF;
/// Sentinel `InsertControls::score` instructing `Pmono` not to retrigger envelopes.
const NO_RETRIG_SCORE: u64 = 2;

/// Maximum sample-accurate notes buffered inside one audio callback block.
const MAX_QUEUED_NOTES: usize = 64;
/// Maximum sample-accurate parameter updates buffered inside one audio callback block.
const MAX_QUEUED_PARAMS: usize = 256;
/// Maximum active `ScProgramSpec` entries (score plus setup) published at once.
const MAX_ACTIVE_SPECS: usize = 256;
/// Maximum retained `ScProgramSpec` entries per session (evicts oldest non-active presets).
const MAX_RETAINED_SPECS: usize = 512;
/// Maximum cumulative buffer sample bytes retained across cached `ScProgramSpec`s.
const MAX_RETAINED_BUFFER_BYTES: usize = 64 * 1024 * 1024;
/// Maximum bytes read for a single `Buffer.read` local WAV file.
const MAX_WAV_BYTES: usize = 16 * 1024 * 1024;
/// Maximum cumulative bytes read across all `Buffer.read` requests in one score.
const MAX_TOTAL_BUFFER_BYTES: usize = 32 * 1024 * 1024;
/// Maximum local WAV files decoded per score.
const MAX_BUFFER_FILES: usize = 16;

/// Decoded command encoded inside `InsertControls::score`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScCommand {
    PersistentPing { lease_frames: u32 },
    NoRetrig,
}

impl ScCommand {
    fn decode(score: u64, default_lease: u32) -> Option<Self> {
        if score == PERSISTENT_PING_SCORE {
            Some(Self::PersistentPing {
                lease_frames: default_lease,
            })
        } else if (score & PERSISTENT_PING_MASK) == PERSISTENT_PING_BASE {
            Some(Self::PersistentPing {
                lease_frames: ((score & 0xFFFF_FFFF) as u32).max(1),
            })
        } else if score == NO_RETRIG_SCORE {
            Some(Self::NoRetrig)
        } else {
            None
        }
    }
}

/// Lifecycle state of persistent nodes (`Ndef`, `{ ... }.play`, imperative `Synth`)
/// inside a [`SuperColliderInsert`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistentState {
    Stopped,
    FadingIn { fade_left: u32, lease: u32 },
    Running { lease: u32 },
    FadingOut { fade_left: u32 },
}

impl PersistentState {
    fn is_playing(self) -> bool {
        matches!(self, Self::FadingIn { .. } | Self::Running { .. })
    }

    fn is_audible(self) -> bool {
        !matches!(self, Self::Stopped)
    }
}

#[derive(Clone, Copy, Debug)]
struct ScheduledNote {
    frames: u32,
    pitch: f32,
    velocity: f32,
    gate_frames: u32,
    retrigger: bool,
    params: [(u32, f32); MAX_INSERT_PARAMS],
    param_count: u8,
}

#[derive(Clone, Copy, Debug)]
struct ScheduledParam {
    frames: u32,
    id: u32,
    value: f32,
}

/// Real-time safe `OrbitInsert` wrapping [`ScVoiceEngine`].
pub(crate) struct SuperColliderInsert {
    key: InsertKey,
    engine: ScVoiceEngine,
    has_persistent: bool,
    persistent_state: PersistentState,
    persistent_default_lease_frames: u32,
    persistent_grace_frames: u32,
    persistent_fade_total: u32,
    has_explicit_crossfade: bool,
    no_retrig_frame: Option<u32>,
    cut_at: Option<u32>,
    pings: [(u32, u32); MAX_QUEUED_NOTES],
    ping_count: usize,
    notes: [ScheduledNote; MAX_QUEUED_NOTES],
    note_count: usize,
    params: [ScheduledParam; MAX_QUEUED_PARAMS],
    param_count: usize,
    tail_frames: u32,
}

impl SuperColliderInsert {
    pub(crate) fn new(key: InsertKey, spec: &ScProgramSpec, sample_rate: f64) -> Self {
        let has_persistent = !spec.persistent_nodes.is_empty();
        let tail_frames = if has_persistent {
            0
        } else {
            (sample_rate * 1.5).round() as u32
        };
        let mut engine = ScVoiceEngine::new(spec, sample_rate);
        if has_persistent {
            engine.stop_persistent();
        }
        let persistent_default_lease_frames = (sample_rate * 0.25).max(1.0) as u32;
        let persistent_grace_frames = (sample_rate * 0.025).max(1.0) as u32;
        let persistent_fade_total = ((sample_rate * 0.005).round() as u32).max(1);
        let has_explicit_crossfade = spec
            .persistent_nodes
            .iter()
            .any(|n| n.fade_time_secs > 0.0 && n.previous_graph.is_some());
        Self {
            key,
            engine,
            has_persistent,
            persistent_state: PersistentState::Stopped,
            persistent_default_lease_frames,
            persistent_grace_frames,
            persistent_fade_total,
            has_explicit_crossfade,
            no_retrig_frame: None,
            cut_at: None,
            pings: [(0, 0); MAX_QUEUED_NOTES],
            ping_count: 0,
            notes: [ScheduledNote {
                frames: 0,
                pitch: 60.0,
                velocity: 1.0,
                gate_frames: 1,
                retrigger: true,
                params: [(0, 0.0); MAX_INSERT_PARAMS],
                param_count: 0,
            }; MAX_QUEUED_NOTES],
            note_count: 0,
            params: [ScheduledParam {
                frames: 0,
                id: 0,
                value: 0.0,
            }; MAX_QUEUED_PARAMS],
            param_count: 0,
            tail_frames,
        }
    }

    #[inline]
    fn dispatch_due_events(&mut self, offset: u32) {
        // Apply a scheduled cut at `offset` before dispatching new notes at `offset`
        // so voices sounding from before the cut release while newly triggered notes sound.
        if self.cut_at == Some(offset) {
            self.cut_at = None;
            self.engine.cut_notes();
            if self.persistent_state.is_playing() {
                self.persistent_state = PersistentState::FadingOut {
                    fade_left: self.persistent_fade_total,
                };
            }
        }

        // Dispatch persistent lease pings due at `offset` after any cut at `offset`
        // so a cut followed immediately by a ping keeps the persistent synth running.
        let mut ping_write = 0usize;
        for i in 0..self.ping_count {
            let (frames, lease) = self.pings[i];
            if frames == offset {
                let was_playing = self.persistent_state.is_playing();
                self.persistent_state = if !was_playing && !self.has_explicit_crossfade {
                    PersistentState::FadingIn {
                        fade_left: self.persistent_fade_total,
                        lease,
                    }
                } else if let PersistentState::FadingIn { fade_left, .. } = self.persistent_state {
                    PersistentState::FadingIn { fade_left, lease }
                } else {
                    PersistentState::Running { lease }
                };
                self.engine.resume_persistent();
            } else {
                self.pings[ping_write] = (frames, lease);
                ping_write += 1;
            }
        }
        self.ping_count = ping_write;

        // Apply parameter updates due at `offset` first so newly triggered notes see them.
        let mut p_write = 0usize;
        for i in 0..self.param_count {
            let p = self.params[i];
            if p.frames == offset {
                self.engine.queue_param(p.id as usize, f64::from(p.value));
            } else {
                self.params[p_write] = p;
                p_write += 1;
            }
        }
        self.param_count = p_write;

        let mut n_write = 0usize;
        for i in 0..self.note_count {
            let n = self.notes[i];
            if n.frames == offset {
                let count = usize::from(n.param_count).min(MAX_INSERT_PARAMS);
                self.engine.trigger_note_with_params(
                    f64::from(n.pitch),
                    f64::from(n.velocity),
                    n.gate_frames,
                    n.retrigger,
                    &n.params[..count],
                );
            } else {
                self.notes[n_write] = n;
                n_write += 1;
            }
        }
        self.note_count = n_write;
    }

    #[inline]
    fn next_event_offset(&self, after: u32, limit: u32) -> u32 {
        let mut next = limit;
        if let Some(cut) = self.cut_at
            && cut > after
            && cut < next
        {
            next = cut;
        }
        for &(f, _) in self.pings.iter().take(self.ping_count) {
            if f > after && f < next {
                next = f;
            }
        }
        for param in self.params.iter().take(self.param_count) {
            let f = param.frames;
            if f > after && f < next {
                next = f;
            }
        }
        for note in self.notes.iter().take(self.note_count) {
            let f = note.frames;
            if f > after && f < next {
                next = f;
            }
        }
        next
    }

    #[inline]
    fn advance_queues(&mut self, frames: u32) {
        for (f, _) in self.pings.iter_mut().take(self.ping_count) {
            *f = f.saturating_sub(frames);
        }
        for param in self.params.iter_mut().take(self.param_count) {
            param.frames = param.frames.saturating_sub(frames);
        }
        for note in self.notes.iter_mut().take(self.note_count) {
            note.frames = note.frames.saturating_sub(frames);
        }
        if let Some(f) = self.no_retrig_frame {
            self.no_retrig_frame = f.checked_sub(frames);
        }
        if let Some(c) = self.cut_at {
            self.cut_at = c.checked_sub(frames);
        }
    }
}

impl OrbitInsert for SuperColliderInsert {
    fn key(&self) -> InsertKey {
        self.key
    }

    fn set_param(&mut self, param: InsertParam, frames: u32) {
        if self.param_count < MAX_QUEUED_PARAMS {
            self.params[self.param_count] = ScheduledParam {
                frames,
                id: param.id,
                value: param.value,
            };
            self.param_count += 1;
        }
    }

    fn note(&mut self, note: InsertNote, frames: u32) {
        let retrigger = self.no_retrig_frame != Some(frames);
        if self.no_retrig_frame == Some(frames) {
            self.no_retrig_frame = None;
        }
        // Drain any `set_param` updates just staged for this exact frame so simultaneous
        // chord notes at the same sample offset each keep their own parameter values.
        let mut note_params = [(0u32, 0.0f32); MAX_INSERT_PARAMS];
        let mut note_param_count = 0usize;
        let mut p_write = 0usize;
        for i in 0..self.param_count {
            let p = self.params[i];
            if p.frames == frames {
                if note_param_count < MAX_INSERT_PARAMS {
                    note_params[note_param_count] = (p.id, p.value);
                    note_param_count += 1;
                }
            } else {
                self.params[p_write] = p;
                p_write += 1;
            }
        }
        self.param_count = p_write;

        if self.note_count < MAX_QUEUED_NOTES {
            self.notes[self.note_count] = ScheduledNote {
                frames,
                pitch: note.pitch,
                velocity: note.velocity,
                gate_frames: note.frames.max(1),
                retrigger,
                params: note_params,
                param_count: note_param_count as u8,
            };
            self.note_count += 1;
        }
    }

    fn score(&mut self, score: u64, frames: u32) {
        match ScCommand::decode(score, self.persistent_default_lease_frames) {
            Some(ScCommand::PersistentPing { lease_frames }) => {
                let lease = lease_frames.saturating_add(self.persistent_grace_frames);
                if let Some((_, existing)) = self.pings[..self.ping_count]
                    .iter_mut()
                    .find(|(f, _)| *f == frames)
                {
                    *existing = (*existing).max(lease);
                } else if self.ping_count < MAX_QUEUED_NOTES {
                    self.pings[self.ping_count] = (frames, lease);
                    self.ping_count += 1;
                }
            }
            Some(ScCommand::NoRetrig) => {
                self.no_retrig_frame = Some(frames);
                // If the note for this frame was already queued before score(), update it.
                for note in self.notes.iter_mut().take(self.note_count) {
                    if note.frames == frames {
                        note.retrigger = false;
                    }
                }
            }
            None => {}
        }
    }

    fn cut_notes(&mut self, frames: u32) {
        // Keep notes queued earlier in this block so they still sound up to `frames`,
        // drop notes already queued at or after `frames`, and schedule the cut at `frames`.
        let mut n_write = 0usize;
        for i in 0..self.note_count {
            let n = self.notes[i];
            if n.frames < frames {
                self.notes[n_write] = n;
                n_write += 1;
            }
        }
        self.note_count = n_write;
        let mut p_write = 0usize;
        for i in 0..self.ping_count {
            let ping = self.pings[i];
            if ping.0 < frames {
                self.pings[p_write] = ping;
                p_write += 1;
            }
        }
        self.ping_count = p_write;
        self.cut_at = Some(match self.cut_at {
            Some(prev) => prev.min(frames),
            None => frames,
        });
    }

    fn reset(&mut self) {
        self.note_count = 0;
        self.param_count = 0;
        self.ping_count = 0;
        self.no_retrig_frame = None;
        self.cut_at = None;
        self.persistent_state = PersistentState::Stopped;
        self.engine.reset();
        if self.has_persistent {
            self.engine.stop_persistent();
        }
    }

    fn busy(&self) -> bool {
        self.note_count > 0
            || self.ping_count > 0
            || self.persistent_state.is_audible()
            || self.engine.has_active_voices()
    }

    fn tail_frames(&self) -> u32 {
        self.tail_frames
    }

    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let len = left.len().min(right.len());
        if len == 0 {
            return;
        }
        // `OrbitInsert::process` replaces the buffer in place for instrument inserts.
        left[..len].fill(0.0);
        right[..len].fill(0.0);
        let total = len as u32;
        let mut cursor = 0u32;
        while cursor < total {
            self.dispatch_due_events(cursor);
            let next = self.next_event_offset(cursor, total);
            let start = cursor as usize;
            let end = next as usize;
            let seg_frames = (end - start) as u32;
            if !self.has_persistent
                || self.persistent_state.is_audible()
                || self.engine.has_active_voices()
            {
                self.engine
                    .process_block(&mut left[start..end], &mut right[start..end]);
                if self.has_persistent {
                    let denom = self.persistent_fade_total.max(1) as f32;
                    match self.persistent_state {
                        PersistentState::FadingIn {
                            mut fade_left,
                            lease,
                        } => {
                            for idx in start..end {
                                if fade_left > 0 {
                                    let elapsed =
                                        self.persistent_fade_total.saturating_sub(fade_left) + 1;
                                    let gain = (elapsed as f32 / denom).min(1.0);
                                    left[idx] *= gain;
                                    right[idx] *= gain;
                                    fade_left -= 1;
                                } else {
                                    break;
                                }
                            }
                            if seg_frames >= lease {
                                self.persistent_state = PersistentState::FadingOut {
                                    fade_left: self.persistent_fade_total,
                                };
                            } else if fade_left == 0 {
                                self.persistent_state = PersistentState::Running {
                                    lease: lease - seg_frames,
                                };
                            } else {
                                self.persistent_state = PersistentState::FadingIn {
                                    fade_left,
                                    lease: lease - seg_frames,
                                };
                            }
                        }
                        PersistentState::Running { lease } => {
                            if seg_frames >= lease {
                                self.persistent_state = PersistentState::FadingOut {
                                    fade_left: self.persistent_fade_total,
                                };
                            } else {
                                self.persistent_state = PersistentState::Running {
                                    lease: lease - seg_frames,
                                };
                            }
                        }
                        PersistentState::FadingOut { mut fade_left } => {
                            let scale_mix = !self.engine.has_active_voices();
                            for idx in start..end {
                                if fade_left > 0 {
                                    if scale_mix {
                                        let gain = fade_left as f32 / denom;
                                        left[idx] *= gain;
                                        right[idx] *= gain;
                                    }
                                    fade_left -= 1;
                                } else if scale_mix {
                                    left[idx] = 0.0;
                                    right[idx] = 0.0;
                                }
                            }
                            if fade_left == 0 {
                                self.persistent_state = PersistentState::Stopped;
                                self.engine.stop_persistent();
                            } else {
                                self.persistent_state = PersistentState::FadingOut { fade_left };
                            }
                        }
                        PersistentState::Stopped => {}
                    }
                }
            }
            cursor = next;
        }
        self.advance_queues(total);
    }
}

/// Staged SuperCollider score ready to commit after probe validation succeeds.
pub(crate) struct Candidate {
    programs: Vec<Arc<ScProgramSpec>>,
    preset_names: Vec<String>,
    post_lines: Vec<String>,
    midi_defs: Vec<MidiDefSpec>,
    osc_defs: Vec<OscDefSpec>,
}

impl Candidate {
    pub(crate) fn preset_names(&self) -> &[String] {
        &self.preset_names
    }
}

/// Precomputed per-preset lookup metadata stored in an immutable [`ScRegistry`].
#[derive(Clone, Debug)]
struct PresetMeta {
    key: InsertKey,
    param_names: Vec<String>,
    consumed_controls: ScConsumedControls,
    has_synth_def: bool,
}

/// Immutable committed SuperCollider registry snapshot shared via `Arc` so hot voice
/// lookups and Studio status snapshots take no mutex locks and do no per-event allocations.
#[derive(Clone, Debug)]
pub(crate) struct ScRegistry {
    presets: Vec<PresetMeta>,
    name_to_idx: HashMap<String, usize>,
    preset_names: Arc<[String]>,
    post_lines: Arc<[String]>,
    has_persistent: bool,
    /// Specs referenced by this snapshot, kept alive across eviction during multi-save replay.
    specs: Vec<(InsertKey, Arc<ScProgramSpec>)>,
}

impl Default for ScRegistry {
    fn default() -> Self {
        Self {
            presets: Vec::new(),
            name_to_idx: HashMap::new(),
            preset_names: Arc::from([]),
            post_lines: Arc::from([]),
            has_persistent: false,
            specs: Vec::new(),
        }
    }
}

impl ScRegistry {
    fn build(
        active_keys: &[InsertKey],
        preset_names: &[String],
        post_lines: &[String],
        specs: &HashMap<InsertKey, Arc<ScProgramSpec>>,
    ) -> Self {
        let mut presets = Vec::with_capacity(active_keys.len());
        let mut name_to_idx = HashMap::with_capacity(preset_names.len());
        let mut retained_specs = Vec::with_capacity(active_keys.len());
        let mut has_persistent = false;

        for (idx, &key) in active_keys.iter().enumerate() {
            let spec = specs.get(&key);
            if let Some(spec) = spec {
                retained_specs.push((key, Arc::clone(spec)));
            }
            let (param_names, consumed_controls, has_synth_def) = if let Some(def) =
                spec.and_then(|s| s.synth_def.as_ref())
            {
                let params: Vec<String> = def
                    .graph
                    .param_names()
                    .into_iter()
                    .map(|(n, _)| n)
                    .collect();
                let has_any = |names: &[&str]| params.iter().any(|p| names.contains(&p.as_str()));
                let consumed = ScConsumedControls {
                    pan: has_any(&["pan"]),
                    lpf: has_any(&["cutoff", "lpf", "ffreq", "cut", "cf"]),
                    hpf: has_any(&["hpf", "hcutoff"]),
                    bpf: has_any(&["bpf", "bandf", "bcutoff"]),
                    distort: has_any(&["distort", "drive"]),
                };
                (params, consumed, true)
            } else {
                (Vec::new(), ScConsumedControls::default(), false)
            };
            let node_persistent = spec.is_some_and(|s| !s.persistent_nodes.is_empty());
            has_persistent |= node_persistent;
            if let Some(name) = preset_names.get(idx) {
                name_to_idx.entry(name.clone()).or_insert(idx);
            }
            presets.push(PresetMeta {
                key,
                param_names,
                consumed_controls,
                has_synth_def,
            });
        }

        Self {
            presets,
            name_to_idx,
            preset_names: Arc::from(preset_names.to_vec()),
            post_lines: Arc::from(post_lines.to_vec()),
            has_persistent,
            specs: retained_specs,
        }
    }

    pub(crate) fn has_persistent(&self) -> bool {
        self.has_persistent
    }

    pub(crate) fn preset_names_arc(&self) -> Arc<[String]> {
        Arc::clone(&self.preset_names)
    }

    pub(crate) fn post_lines_arc(&self) -> Arc<[String]> {
        Arc::clone(&self.post_lines)
    }

    pub(crate) fn has_synth(&self, name: &str) -> bool {
        if self.name_to_idx.is_empty() {
            return false;
        }
        self.name_to_idx
            .get(name)
            .and_then(|&idx| self.presets.get(idx))
            .is_some_and(|meta| meta.has_synth_def)
    }

    pub(crate) fn synth_consumed_controls(
        &self,
        value: &serde_json::Map<String, serde_json::Value>,
    ) -> ScConsumedControls {
        let meta = if let Some(idx) = value.get("sc_synth").and_then(serde_json::Value::as_f64) {
            self.presets.get(idx.max(0.0) as usize)
        } else if let Some(name) = value
            .get("scsynth")
            .and_then(serde_json::Value::as_str)
            .or_else(|| value.get("s").and_then(serde_json::Value::as_str))
        {
            self.name_to_idx
                .get(name)
                .and_then(|&idx| self.presets.get(idx))
        } else {
            None
        };
        meta.map_or_else(ScConsumedControls::default, |m| m.consumed_controls)
    }

    pub(crate) fn resolve_request(
        &self,
        request: &ScVoiceRequest<'_>,
    ) -> Result<InsertControls, String> {
        let from_scd_index = request.value.contains_key("sc_synth");
        let meta = if let Some(raw_idx) = request
            .value
            .get("sc_synth")
            .and_then(serde_json::Value::as_f64)
        {
            let local_idx = raw_idx.max(0.0) as usize;
            self.presets
                .get(local_idx)
                .ok_or_else(|| format!("supercollider: unknown preset index {local_idx}"))?
        } else if let Some(name) = request
            .value
            .get("scsynth")
            .and_then(serde_json::Value::as_str)
            .or_else(|| request.value.get("s").and_then(serde_json::Value::as_str))
        {
            let &idx = self
                .name_to_idx
                .get(name)
                .ok_or_else(|| format!("supercollider: unknown SynthDef '{name}'"))?;
            self.presets
                .get(idx)
                .ok_or_else(|| format!("supercollider: SynthDef '{name}' is not active"))?
        } else {
            return Err("supercollider: missing sc_synth preset or SynthDef name".to_owned());
        };

        let mut controls = InsertControls::new(meta.key);
        if request.value.contains_key("_sc_persistent") {
            let lease_frames = (request.duration_secs.max(0.05) * f64::from(request.sample_rate))
                .clamp(1.0, u32::MAX as f64) as u32;
            return Ok(controls.with_score(PERSISTENT_PING_BASE | u64::from(lease_frames)));
        }

        let midi = 69.0 + 12.0 * (request.frequency.max(1.0) / 440.0).log2();
        // `.scd` score events without explicit `\amp` default to 0.5 to leave headroom
        // for polyphonic SynthDefs; Strudel events keep their standard 1.0 gain scale.
        let default_gain = if from_scd_index { 0.5 } else { 1.0 };
        let base_gain = request
            .value
            .get("gain")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(default_gain);
        let vel = request
            .value
            .get("velocity")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0);
        let gain = (base_gain * vel).clamp(0.0, 4.0);
        let gate_scale = request
            .value
            .get("legato")
            .or_else(|| request.value.get("clip"))
            .and_then(serde_json::Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(if from_scd_index { 0.8 } else { 1.0 })
            .clamp(0.005, 16.0);
        let frames = ((request.duration_secs * gate_scale).max(0.005)
            * f64::from(request.sample_rate))
        .clamp(1.0, u32::MAX as f64) as u32;
        controls = controls.with_note(InsertNote {
            pitch: midi as f32,
            velocity: gain as f32,
            frames,
        });
        if request
            .value
            .get("_sc_retrig")
            .and_then(serde_json::Value::as_f64)
            .is_some_and(|v| v == 0.0)
        {
            controls = controls.with_score(NO_RETRIG_SCORE);
        }

        if from_scd_index {
            for (k, v) in request.value {
                if let Some(suffix) = k.strip_prefix("_sc_p_")
                    && let Ok(param_id) = suffix.parse::<u32>()
                    && let Some(val) = v.as_f64()
                    && val.is_finite()
                {
                    let _ = controls.push(InsertParam {
                        id: param_id,
                        value: val as f32,
                    });
                }
            }
        } else if !meta.param_names.is_empty() {
            let param_names = &meta.param_names;
            let find_param = |candidates: &[&str]| -> Option<u32> {
                candidates.iter().find_map(|cand| {
                    param_names
                        .iter()
                        .position(|p| p == cand)
                        .map(|idx| idx as u32)
                })
            };
            let mut push_param = |id: u32, val: f64| {
                if !val.is_finite() {
                    return;
                }
                if !controls.params().iter().any(|p| p.id == id) {
                    let _ = controls.push(InsertParam {
                        id,
                        value: val as f32,
                    });
                }
            };

            if let Some(pan) = request.value.get("pan").and_then(serde_json::Value::as_f64)
                && let Some(id) = find_param(&["pan"])
            {
                // Strudel pan is 0..1 (0.5 center), SC Pan2 is -1..1 (0 center).
                push_param(id, (pan.clamp(0.0, 1.0) * 2.0 - 1.0).clamp(-1.0, 1.0));
            }
            if let Some(cutoff) = request
                .value
                .get("lpf")
                .or_else(|| request.value.get("cutoff"))
                .and_then(serde_json::Value::as_f64)
                && let Some(id) = find_param(&["cutoff", "lpf", "ffreq", "cut", "cf"])
            {
                push_param(id, cutoff);
            }
            if let Some(q) = request
                .value
                .get("lpq")
                .or_else(|| request.value.get("resonance"))
                .and_then(serde_json::Value::as_f64)
            {
                if let Some(id) = find_param(&["res", "lpq", "resonance"]) {
                    push_param(id, q);
                } else if let Some(id) = find_param(&["rq"])
                    && q > 0.0
                {
                    push_param(id, (1.0 / q).clamp(0.05, 1.0));
                }
            }
            if let Some(hpf) = request
                .value
                .get("hpf")
                .or_else(|| request.value.get("hcutoff"))
                .and_then(serde_json::Value::as_f64)
                && let Some(id) = find_param(&["hpf", "hcutoff"])
            {
                push_param(id, hpf);
            }
            if let Some(hq) = request
                .value
                .get("hpq")
                .or_else(|| request.value.get("hresonance"))
                .and_then(serde_json::Value::as_f64)
            {
                if let Some(id) = find_param(&["hpq", "hresonance", "hres"]) {
                    push_param(id, hq);
                } else if let Some(id) = find_param(&["hrq"])
                    && hq > 0.0
                {
                    push_param(id, (1.0 / hq).clamp(0.05, 1.0));
                }
            }
            if let Some(bpf) = request
                .value
                .get("bpf")
                .or_else(|| request.value.get("bandf"))
                .and_then(serde_json::Value::as_f64)
                && let Some(id) = find_param(&["bpf", "bandf", "bcutoff"])
            {
                push_param(id, bpf);
            }
            if let Some(bq) = request
                .value
                .get("bpq")
                .or_else(|| request.value.get("bandq"))
                .and_then(serde_json::Value::as_f64)
            {
                if let Some(id) = find_param(&["bpq", "bandq", "bres"]) {
                    push_param(id, bq);
                } else if let Some(id) = find_param(&["brq"])
                    && bq > 0.0
                {
                    push_param(id, (1.0 / bq).clamp(0.05, 1.0));
                }
            }
            for (strudel_key, sc_names) in [
                ("attack", &["attack", "atk"][..]),
                ("decay", &["decay", "dec"][..]),
                ("sustain", &["sustain", "sus"][..]),
                ("release", &["release", "rel"][..]),
                ("fm", &["fm", "modIndex", "index"][..]),
                ("fmh", &["fmh", "modRatio", "ratio"][..]),
                ("distort", &["distort", "drive"][..]),
                ("detune", &["detune"][..]),
                ("pw", &["width", "pw"][..]),
                ("vib", &["vib", "vibrato"][..]),
                ("rate", &["rate"][..]),
                ("speed", &["rate", "speed"][..]),
            ] {
                if let Some(v) = request
                    .value
                    .get(strudel_key)
                    .and_then(serde_json::Value::as_f64)
                    && let Some(id) = find_param(sc_names)
                {
                    push_param(id, v);
                }
            }
            for (k, v) in request.value {
                if matches!(
                    k.as_str(),
                    "s" | "scsynth"
                        | "sc_synth"
                        | "note"
                        | "freq"
                        | "gate"
                        | "gain"
                        | "velocity"
                        | "pan"
                        | "n"
                        | "orbit"
                        | "amp"
                        | "legato"
                        | "clip"
                        | "postgain"
                        | "room"
                        | "size"
                        | "roomsize"
                        | "delay"
                        | "delaytime"
                        | "delayfeedback"
                ) {
                    continue;
                }
                if let Some(val) = v.as_f64()
                    && let Some(id) = param_names.iter().position(|p| p == k).map(|i| i as u32)
                {
                    push_param(id, val);
                }
            }
        }
        Ok(controls)
    }
}

#[derive(Clone, Default)]
struct Store {
    next_preset: u32,
    /// Persistent setup-layer SynthDefs registered from setup/prebake code so
    /// subsequent score evaluations without inline `scd` keep them available.
    setup_keys: Vec<InsertKey>,
    setup_names: Vec<String>,
    /// Score-layer local-index -> `InsertKey` mapping (without setup additions).
    score_keys: Vec<InsertKey>,
    score_names: Vec<String>,
    /// Active score-layer local-index -> `InsertKey` mapping (followed by non-overridden setup keys).
    active_keys: Vec<InsertKey>,
    /// Human-readable synth/proxy names aligned with `active_keys`.
    preset_names: Vec<String>,
    /// Post Window lines captured during the latest `.scd` compilation.
    post_lines: Vec<String>,
    /// Retained program specs so in-flight audio voices and render timelines instantiate.
    specs: HashMap<InsertKey, Arc<ScProgramSpec>>,
    /// Running estimate of retained buffer bytes to avoid O(n^2) eviction scans on every commit.
    spec_buffer_bytes: usize,
    /// Active SuperCollider chain IDs for `LiveScalarDevice::set_insert_names`.
    chains: HashSet<u64>,
    midi_defs: Vec<MidiDefSpec>,
    osc_defs: Vec<OscDefSpec>,
    /// Immutable published lookup snapshot swapped atomically on commit.
    registry: Arc<ScRegistry>,
    /// Optional per-save registry timeline for multi-save session exports.
    render_timeline: Option<Vec<(f64, Arc<ScRegistry>)>>,
}

impl Store {
    fn alloc_or_reuse_key(
        &mut self,
        spec: Arc<ScProgramSpec>,
        prev_keys: &[InsertKey],
        claimed: &mut [bool],
    ) -> InsertKey {
        let reused = prev_keys.iter().enumerate().find_map(|(idx, &old_key)| {
            if claimed[idx] {
                return None;
            }
            let old_spec = self.specs.get(&old_key)?;
            if specs_equivalent(old_spec, &spec) {
                claimed[idx] = true;
                Some(old_key)
            } else {
                None
            }
        });
        if let Some(existing_key) = reused {
            existing_key
        } else {
            self.next_preset = self.next_preset.wrapping_add(1).max(1);
            let key = InsertKey {
                plugin: PLUGIN_ID,
                preset: self.next_preset,
            };
            let buf_ptr = (!spec.buffers.is_empty())
                .then(|| Arc::as_ptr(&spec.buffers) as *const () as usize);
            let shared_buf = buf_ptr.is_some_and(|ptr| {
                self.specs.values().any(|s| {
                    !s.buffers.is_empty() && Arc::as_ptr(&s.buffers) as *const () as usize == ptr
                })
            });
            if !shared_buf {
                self.spec_buffer_bytes = self
                    .spec_buffer_bytes
                    .saturating_add(spec_buffer_bytes(&spec));
            }
            self.specs.insert(key, spec);
            key
        }
    }

    fn publish_registry(&mut self) {
        self.registry = Arc::new(ScRegistry::build(
            &self.active_keys,
            &self.preset_names,
            &self.post_lines,
            &self.specs,
        ));
    }

    fn rebuild_active_and_publish(&mut self) {
        let mut new_keys = Vec::with_capacity(
            (self.score_keys.len() + self.setup_keys.len()).min(MAX_ACTIVE_SPECS),
        );
        let mut new_names = Vec::with_capacity(
            (self.score_names.len() + self.setup_names.len()).min(MAX_ACTIVE_SPECS),
        );
        let mut new_chains = HashSet::new();
        for (&key, name) in self
            .score_keys
            .iter()
            .zip(self.score_names.iter())
            .take(MAX_ACTIVE_SPECS)
        {
            new_keys.push(key);
            new_names.push(name.clone());
            new_chains.insert(sc_chain_id(key.preset));
        }
        let score_names: HashSet<&str> = new_names.iter().map(String::as_str).collect();
        let additions: Vec<(InsertKey, String)> = self
            .setup_keys
            .iter()
            .zip(self.setup_names.iter())
            .filter(|(_, name)| !score_names.contains(name.as_str()))
            .take(MAX_ACTIVE_SPECS.saturating_sub(new_keys.len()))
            .map(|(&k, n)| (k, n.clone()))
            .collect();
        for (key, name) in additions {
            new_keys.push(key);
            new_names.push(name);
            new_chains.insert(sc_chain_id(key.preset));
        }
        self.active_keys = new_keys;
        self.preset_names = new_names;
        self.chains = new_chains;
        self.publish_registry();
    }

    fn evict_if_needed(&mut self) {
        if self.specs.len() <= MAX_RETAINED_SPECS
            && self.spec_buffer_bytes <= MAX_RETAINED_BUFFER_BYTES
        {
            return;
        }
        let mut active: HashSet<InsertKey> = self.active_keys.iter().copied().collect();
        active.extend(self.setup_keys.iter().copied());
        active.extend(self.score_keys.iter().copied());
        let mut inactive: Vec<InsertKey> = self
            .specs
            .keys()
            .copied()
            .filter(|k| !active.contains(k))
            .collect();
        inactive.sort_by_key(|k| k.preset);
        for key in inactive {
            if self.specs.len() <= MAX_RETAINED_SPECS
                && retained_buffer_bytes(&self.specs) <= MAX_RETAINED_BUFFER_BYTES
            {
                break;
            }
            self.specs.remove(&key);
        }
        self.spec_buffer_bytes = retained_buffer_bytes(&self.specs);
    }
}

/// Thread-safe per-session SuperCollider program registry.
#[derive(Clone, Default)]
pub(crate) struct State(Arc<Mutex<Store>>);

impl State {
    /// Snapshot this state into an independent copy for offline renders so live edits
    /// cannot mutate or evict specs mid-render.
    pub(crate) fn for_render(&self) -> Self {
        let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self(Arc::new(Mutex::new(store.clone())))
    }

    /// Snapshot this state with a per-save registry timeline for multi-save session exports.
    pub(crate) fn with_render_timeline(&self, saves: Vec<(f64, Arc<ScRegistry>)>) -> Self {
        let mut store = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // Restore any specs evicted during replay so earlier save timelines resolve cleanly.
        for (_, registry) in &saves {
            for (key, spec) in &registry.specs {
                store.specs.entry(*key).or_insert_with(|| Arc::clone(spec));
            }
        }
        store.spec_buffer_bytes = retained_buffer_bytes(&store.specs);
        if let Some((_, first)) = saves.first() {
            store.registry = Arc::clone(first);
        }
        store.render_timeline = (!saves.is_empty()).then_some(saves);
        Self(Arc::new(Mutex::new(store)))
    }

    /// Return the current immutable [`ScRegistry`] snapshot in O(1).
    pub(crate) fn snapshot(&self) -> Arc<ScRegistry> {
        Arc::clone(&self.0.lock().unwrap_or_else(|e| e.into_inner()).registry)
    }

    /// Return the [`ScRegistry`] active at `time` (seeking the render timeline if present).
    pub(crate) fn registry_at(&self, time: f64) -> Arc<ScRegistry> {
        let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(timeline) = &store.render_timeline {
            let idx = timeline.partition_point(|(at, _)| *at <= time);
            if idx > 0 {
                return Arc::clone(&timeline[idx - 1].1);
            }
            if let Some((_, first)) = timeline.first() {
                return Arc::clone(first);
            }
        }
        Arc::clone(&store.registry)
    }

    /// Stage a compiled SuperCollider program, resolving any confined `Buffer.read` requests
    /// off the audio thread and outside any mutex.
    pub(crate) fn stage(&self, compiled: CompiledProgram, access: &ScoreImportAccess) -> Candidate {
        // Resolve local WAV buffers before acquiring any lock.
        let resolved_buffers: Arc<[ScBuffer]> =
            Arc::from(resolve_buffers(&compiled.buffer_requests, access));

        // Capture currently active persistent node graphs keyed by proxy/synth name (with
        // positional fallback for unnamed inline `{ ... }.play` nodes) so live `Ndef.fadeTime`
        // reloads crossfade from the matching outgoing proxy without audio-thread allocations.
        let (prev_by_name, prev_unnamed): (HashMap<String, SynthGraph>, Vec<SynthGraph>) = {
            let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut by_name = HashMap::new();
            let mut unnamed = Vec::new();
            for key in &store.active_keys {
                if let Some(spec) = store.specs.get(key) {
                    for node in &spec.persistent_nodes {
                        if let Some(name) = &node.name {
                            by_name.insert(name.clone(), node.graph.clone());
                        } else {
                            unnamed.push(node.graph.clone());
                        }
                    }
                }
            }
            (by_name, unnamed)
        };

        let mut unnamed_cursor = 0usize;
        let programs = compiled
            .programs
            .into_iter()
            .map(|mut spec| {
                if !resolved_buffers.is_empty() {
                    spec.buffers = Arc::clone(&resolved_buffers);
                }
                for pnode in &mut spec.persistent_nodes {
                    let matched_prev = if let Some(name) = &pnode.name {
                        prev_by_name.get(name)
                    } else {
                        let g = prev_unnamed.get(unnamed_cursor);
                        unnamed_cursor += 1;
                        g
                    };
                    if pnode.fade_time_secs > 0.0
                        && let Some(prev_graph) = matched_prev
                    {
                        pnode.previous_graph = Some(prev_graph.clone());
                    }
                }
                Arc::new(spec)
            })
            .collect();
        Candidate {
            programs,
            preset_names: compiled.program_names,
            post_lines: compiled.post_lines,
            midi_defs: compiled.midi_defs,
            osc_defs: compiled.osc_defs,
        }
    }

    /// Commit setup-layer SynthDefs so they persist across subsequent score evaluations.
    /// Merges by name with previously committed setup SynthDefs and republishes immediately.
    pub(crate) fn commit_setup(&self, candidate: Candidate) {
        let mut store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let prev_setup = std::mem::take(&mut store.setup_keys);
        let prev_names = std::mem::take(&mut store.setup_names);
        let mut claimed = vec![false; prev_setup.len()];
        let mut merged_keys = prev_setup.clone();
        let mut merged_names = prev_names;
        for (idx, spec) in candidate
            .programs
            .into_iter()
            .take(MAX_ACTIVE_SPECS)
            .enumerate()
        {
            let key = store.alloc_or_reuse_key(spec, &prev_setup, &mut claimed);
            let name = candidate
                .preset_names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("synth{idx}"));
            if let Some(pos) = merged_names.iter().position(|existing| existing == &name) {
                merged_keys[pos] = key;
            } else if merged_keys.len() < MAX_ACTIVE_SPECS {
                merged_keys.push(key);
                merged_names.push(name);
            }
        }
        store.setup_keys = merged_keys;
        store.setup_names = merged_names;
        store.rebuild_active_and_publish();
        store.evict_if_needed();
    }

    /// Commit a staged score-layer SuperCollider candidate, reusing existing `InsertKey`
    /// presets for unchanged `SynthDef`/`Ndef` graphs so live edits do not tear down
    /// unaffected voices or persistent synths, while retaining setup-layer SynthDefs.
    pub(crate) fn commit(&self, candidate: Candidate) {
        let mut store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let prev_score = std::mem::take(&mut store.score_keys);
        let mut claimed_prev = vec![false; prev_score.len()];
        let count = candidate.programs.len().min(MAX_ACTIVE_SPECS);
        let mut new_keys = Vec::with_capacity(count);
        let mut new_names = Vec::with_capacity(count);

        for (idx, spec) in candidate.programs.into_iter().take(count).enumerate() {
            let key = store.alloc_or_reuse_key(spec, &prev_score, &mut claimed_prev);
            new_keys.push(key);
            if let Some(name) = candidate.preset_names.get(idx) {
                new_names.push(name.clone());
            } else {
                new_names.push(format!("synth{idx}"));
            }
        }

        store.score_keys = new_keys;
        store.score_names = new_names;
        store.post_lines = candidate.post_lines;
        store.midi_defs = candidate.midi_defs;
        store.osc_defs = candidate.osc_defs;
        store.rebuild_active_and_publish();
        store.evict_if_needed();
    }

    /// Clear score-layer SuperCollider lanes while keeping setup-layer SynthDefs active.
    pub(crate) fn clear_score_if_active(&self) {
        let mut store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let needs_clear = !store.score_keys.is_empty()
            || store.active_keys != store.setup_keys
            || !store.post_lines.is_empty()
            || !store.midi_defs.is_empty()
            || !store.osc_defs.is_empty();
        if !needs_clear {
            return;
        }
        store.score_keys.clear();
        store.score_names.clear();
        store.post_lines.clear();
        store.midi_defs.clear();
        store.osc_defs.clear();
        store.rebuild_active_and_publish();
        store.evict_if_needed();
    }

    /// Construct a fresh `SuperColliderInsert` off the audio thread.
    pub(crate) fn instance(&self, key: InsertKey, rate: u32) -> Option<Box<dyn OrbitInsert>> {
        let spec = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .specs
            .get(&key)
            .cloned()?;
        Some(Box::new(SuperColliderInsert::new(
            key,
            &spec,
            f64::from(rate.max(8_000)),
        )))
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn named_chains(&self) -> Vec<u64> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chains
            .iter()
            .copied()
            .collect()
    }

    /// Whether any score-layer SuperCollider program or post output is currently active.
    pub(crate) fn has_active_score_programs(&self) -> bool {
        let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        store.active_keys != store.setup_keys
            || !store.post_lines.is_empty()
            || !store.midi_defs.is_empty()
            || !store.osc_defs.is_empty()
    }

    /// Whether any active SuperCollider program owns persistent continuous nodes.
    pub(crate) fn has_persistent(&self) -> bool {
        self.snapshot().has_persistent()
    }

    /// Snapshot registered `MIDIdef` / `MIDIFunc` bridge descriptors for the active score.
    pub(crate) fn midi_defs(&self) -> Vec<MidiDefSpec> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .midi_defs
            .clone()
    }

    /// Snapshot registered `OSCdef` / `OSCFunc` bridge descriptors for the active score.
    pub(crate) fn osc_defs(&self) -> Vec<OscDefSpec> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .osc_defs
            .clone()
    }

    /// Shared Post Window lines captured during the latest `.scd` evaluation.
    pub(crate) fn post_lines(&self) -> Arc<[String]> {
        self.snapshot().post_lines_arc()
    }

    /// Shared synth/proxy names aligned with active `sc_synth` preset IDs.
    pub(crate) fn preset_names(&self) -> Arc<[String]> {
        self.snapshot().preset_names_arc()
    }
}

fn spec_buffer_bytes(spec: &ScProgramSpec) -> usize {
    spec.buffers.iter().fold(0usize, |acc, buf| {
        acc.saturating_add(buf.samples.len().saturating_mul(std::mem::size_of::<f32>()))
    })
}

/// Total unique buffer sample bytes held across `specs` (deduplicated by shared `Arc` pointer).
fn retained_buffer_bytes(specs: &HashMap<InsertKey, Arc<ScProgramSpec>>) -> usize {
    let mut seen: HashSet<usize> = HashSet::new();
    let mut total = 0usize;
    for spec in specs.values() {
        if spec.buffers.is_empty() {
            continue;
        }
        let ptr = Arc::as_ptr(&spec.buffers) as *const () as usize;
        if seen.insert(ptr) {
            total = total.saturating_add(spec_buffer_bytes(spec));
        }
    }
    total
}

/// Resolve `BufferRequest`s off the audio thread, loading confined local `.wav` files
/// beneath `ScoreImportAccess::local_root` (up to 16 MiB per file, 32 MiB / 16
/// files total) and falling back to synthetic/local buffers otherwise.
fn resolve_buffers(requests: &[BufferRequest], access: &ScoreImportAccess) -> Vec<ScBuffer> {
    let mut total_bytes = 0usize;
    let mut files_loaded = 0usize;
    requests
        .iter()
        .map(|req| {
            if let BufferRequest::Read {
                path,
                start_frame,
                num_frames,
                ..
            } = req
                && files_loaded < MAX_BUFFER_FILES
                && total_bytes < MAX_TOTAL_BUFFER_BYTES
            {
                let remaining = MAX_TOTAL_BUFFER_BYTES.saturating_sub(total_bytes);
                let budget = MAX_WAV_BYTES.min(remaining);
                files_loaded += 1;
                let (loaded, charged) =
                    try_load_wav_buffer(path, *start_frame, *num_frames, access, budget, remaining);
                total_bytes = total_bytes.saturating_add(charged);
                if let Some(buf) = loaded {
                    return buf;
                }
            }
            req.materialize_local(48_000.0)
        })
        .collect()
}

fn try_load_wav_buffer(
    path: &str,
    start_frame: usize,
    num_frames: Option<usize>,
    access: &ScoreImportAccess,
    max_bytes: usize,
    max_decoded_bytes: usize,
) -> (Option<ScBuffer>, usize) {
    let Ok(bytes) = access.read_local_buffer(path, max_bytes) else {
        return (None, 0);
    };
    let bytes_read = bytes.len();
    let Ok(decoded) = rustel_audio::decode_wav(&bytes) else {
        return (None, bytes_read);
    };
    let decoded_bytes = decoded
        .pcm()
        .len()
        .saturating_mul(std::mem::size_of::<f32>());
    let charged = bytes_read.max(decoded_bytes);
    if decoded_bytes > max_decoded_bytes {
        return (None, charged);
    }
    let channels = usize::from(decoded.channels().max(1));
    let frames = decoded.frames();
    if frames == 0 || start_frame >= frames {
        return (None, charged);
    }
    let end = num_frames
        .map(|n| start_frame.saturating_add(n).min(frames))
        .unwrap_or(frames);
    let slice = decoded.pcm()[start_frame * channels..end * channels].to_vec();
    (
        Some(ScBuffer::from_interleaved(
            f64::from(decoded.sample_rate().max(1)),
            channels,
            slice,
        )),
        charged,
    )
}

/// True when two compiled `ScProgramSpec`s have identical DSP graphs, parameters,
/// and buffers (ignoring `previous_graph` crossfade metadata), allowing `State::commit`
/// to reuse the live `InsertKey` without tearing down or restarting running voices/Ndefs.
fn specs_equivalent(a: &ScProgramSpec, b: &ScProgramSpec) -> bool {
    if a.mono != b.mono
        || a.external_amp != b.external_amp
        || a.synth_def != b.synth_def
        || a.post_filters != b.post_filters
        || a.persistent_nodes.len() != b.persistent_nodes.len()
        || a.buffers.len() != b.buffers.len()
    {
        return false;
    }
    for (pa, pb) in a.persistent_nodes.iter().zip(b.persistent_nodes.iter()) {
        if pa.name != pb.name
            || pa.order != pb.order
            || pa.gain.to_bits() != pb.gain.to_bits()
            || pa.fade_time_secs.to_bits() != pb.fade_time_secs.to_bits()
            || pa.graph != pb.graph
            || pa.filters != pb.filters
            || pa.params != pb.params
        {
            return false;
        }
    }
    for (ba, bb) in a.buffers.iter().zip(b.buffers.iter()) {
        if ba.channels != bb.channels
            || ba.sample_rate.to_bits() != bb.sample_rate.to_bits()
            || (!Arc::ptr_eq(&ba.samples, &bb.samples) && *ba.samples != *bb.samples)
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supercollider_insert_renders_polyphonic_notes_and_params() {
        let compiled = rustel_supercollider::compile(
            r#"
            SynthDef(\ping, { |freq = 440, cutoff = 1800, amp = 0.4|
                var sig = MoogFF.ar(Saw.ar(freq), cutoff, 1.5);
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(0, Pan2.ar(sig * env * amp, 0));
            }).add;
            Pbind(\instrument, \ping, \midinote, 60, \dur, 0.5).play;
            "#,
        )
        .expect("compile");

        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        state.commit(cand);
        let key = state.snapshot().presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert");
        ins.set_param(
            InsertParam {
                id: 0,
                value: 2400.0,
            },
            16,
        );
        ins.note(
            InsertNote {
                pitch: 69.0,
                velocity: 0.6,
                frames: 4800,
            },
            16,
        );

        let mut l = [9.0f32; 128];
        let mut r = [9.0f32; 128];
        ins.process(&mut l, &mut r);
        assert!(l[..16].iter().all(|&s| s == 0.0));
        assert!(r[..16].iter().all(|&s| s == 0.0));
        let mut peak = 0.0f32;
        for _ in 0..8 {
            ins.process(&mut l, &mut r);
            for &s in &l {
                peak = peak.max(s.abs());
            }
        }
        assert!(peak > 0.05 && peak.is_finite(), "peak={peak}");
    }

    #[test]
    fn simultaneous_chord_notes_retain_distinct_per_note_params() {
        let compiled = rustel_supercollider::compile(
            r#"
            SynthDef(\dual, { |freq = 440, level = 0.0|
                Out.ar(0, SinOsc.ar(freq) * level);
            }).add;
            Pbind(\instrument, \dual, \midinote, 60, \dur, 0.5).play;
            "#,
        )
        .expect("compile");

        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        state.commit(cand);
        let key = state.snapshot().presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert");
        ins.set_param(InsertParam { id: 0, value: 0.5 }, 0);
        ins.note(
            InsertNote {
                pitch: 69.0,
                velocity: 1.0,
                frames: 4800,
            },
            0,
        );
        ins.set_param(InsertParam { id: 0, value: 0.0 }, 0);
        ins.note(
            InsertNote {
                pitch: 76.0,
                velocity: 1.0,
                frames: 4800,
            },
            0,
        );

        let mut l = [0.0f32; 128];
        let mut r = [0.0f32; 128];
        ins.process(&mut l, &mut r);
        let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak > 0.4,
            "note A must keep its own level=0.5 param, peak={peak}"
        );
    }

    #[test]
    fn cut_notes_respects_frame_offset_mid_block() {
        let compiled = rustel_supercollider::compile(
            r#"
            SynthDef(\tone, { |freq = 440|
                var env = EnvGen.ar(Env.asr(0.001, 1.0, 0.001), \gate.kr(1), doneAction: 2);
                Out.ar(0, SinOsc.ar(freq) * env * 0.5);
            }).add;
            Pbind(\instrument, \tone, \midinote, 69, \dur, 1).play;
            "#,
        )
        .expect("compile");

        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        state.commit(cand);
        let key = state.snapshot().presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert");

        // Queue a note at frame 0, then cut at frame 64, then deliver a new note at frame 64.
        ins.note(
            InsertNote {
                pitch: 69.0,
                velocity: 1.0,
                frames: 4800,
            },
            0,
        );
        ins.cut_notes(64);
        ins.note(
            InsertNote {
                pitch: 81.0,
                velocity: 1.0,
                frames: 4800,
            },
            64,
        );

        let mut l = [0.0f32; 128];
        let mut r = [0.0f32; 128];
        ins.process(&mut l, &mut r);
        let first_half_peak = l[..64].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let second_half_peak = l[64..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            first_half_peak > 0.1,
            "note queued before cut frame must sound before the cut, peak={first_half_peak}"
        );
        assert!(
            second_half_peak > 0.1,
            "note queued after cut at cut frame must sound after the cut, peak={second_half_peak}"
        );
    }

    #[test]
    fn buffer_read_refuses_unconfined_paths_without_local_root() {
        let compiled = rustel_supercollider::compile(
            r#"
            ~b = Buffer.read(s, "/etc/passwd");
            { PlayBuf.ar(1, ~b, 1, 1, 0, 1) * 0.2 }.play;
            "#,
        )
        .expect("compile");
        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        assert_eq!(cand.programs.len(), 1);
        // Refused read falls back to the 48 kHz synthetic buffer rather than loading the path.
        assert_eq!(cand.programs[0].buffers.len(), 1);
        assert_eq!(cand.programs[0].buffers[0].sample_rate, 48_000.0);
    }

    #[test]
    fn ndef_fade_time_live_reload_crossfades_outgoing_and_incoming_audio() {
        // v1 outputs a constant DC +0.5, v2 outputs -0.5 with a 10ms crossfade.
        // At start of the fade window the output must reflect v1 (> 0), and at the
        // end of the fade window it must reach v2 (< 0).
        let v1 = rustel_supercollider::compile(r#"Ndef(\dc, { DC.ar(0.5) ! 2 }).play;"#)
            .expect("compile v1");
        let v2 = rustel_supercollider::compile(
            r#"
            Ndef(\dc).fadeTime = 0.01;
            Ndef(\dc, { DC.ar(-0.5) ! 2 }).play;
            "#,
        )
        .expect("compile v2");

        let state = State::default();
        let c1 = state.stage(v1, &ScoreImportAccess::denied());
        state.commit(c1);
        let c2 = state.stage(v2, &ScoreImportAccess::denied());
        state.commit(c2);

        let key = state.snapshot().presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert");
        ins.score(PERSISTENT_PING_BASE | 24_000u64, 0);

        let mut l = vec![0.0f32; 1024];
        let mut r = vec![0.0f32; 1024];
        ins.process(&mut l, &mut r);

        // First sample must carry the outgoing +0.5 graph (cos(0) = 1).
        assert!(
            l[0] > 0.4,
            "start of live fadeTime crossfade must sound outgoing graph, l[0]={}",
            l[0]
        );
        // After 10 ms (480 samples), output must have transitioned to incoming -0.5 graph.
        assert!(
            l[600] < -0.4,
            "end of live fadeTime crossfade must sound incoming graph, l[600]={}",
            l[600]
        );
    }

    #[test]
    fn setup_layer_synthdefs_survive_score_clear() {
        let setup_prog = rustel_supercollider::compile_inline_synthdefs(
            r#"
            SynthDef(\setupPad, { |freq = 220, amp = 0.2|
                Out.ar(0, SinOsc.ar(freq) * amp ! 2);
            }).add;
            "#,
        )
        .expect("compile setup");
        let state = State::default();
        let cand = state.stage(setup_prog, &ScoreImportAccess::denied());
        state.commit_setup(cand);
        assert!(state.snapshot().has_synth("setupPad"));

        state.clear_score_if_active();
        assert!(
            state.snapshot().has_synth("setupPad"),
            "setup SynthDefs must remain registered after clearing score layer"
        );
    }

    #[test]
    fn persistent_insert_silences_on_cut_notes_reset_and_lease_expiry() {
        let compiled =
            rustel_supercollider::compile(r#"Ndef(\drone, { SinOsc.ar(220) * 0.25 ! 2 }).play;"#)
                .expect("compile persistent ndef");
        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        state.commit(cand);
        assert!(state.has_persistent());

        let key = state.snapshot().presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert instance");

        // Before any persistent ping, insert is silent and idle.
        assert!(!ins.busy());
        let mut l = vec![0.0f32; 256];
        let mut r = vec![0.0f32; 256];
        ins.process(&mut l, &mut r);
        assert_eq!(l.iter().fold(0.0f32, |m, s| m.max(s.abs())), 0.0);

        // Start with a 200ms lease ping -> audible and busy.
        let lease_200ms: u32 = 9_600;
        ins.score(PERSISTENT_PING_BASE | u64::from(lease_200ms), 0);
        assert!(ins.busy());
        ins.process(&mut l, &mut r);
        let playing_peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            playing_peak > 0.1,
            "expected active persistent audio, peak={playing_peak}"
        );

        // cut_notes(0) fades to exact silence.
        ins.cut_notes(0);
        for _ in 0..16 {
            ins.process(&mut l, &mut r);
        }
        assert!(
            !ins.busy(),
            "persistent insert must become idle after cut_notes fade"
        );
        ins.process(&mut l, &mut r);
        let after_cut_peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert_eq!(after_cut_peak, 0.0);

        // Restart then reset() -> immediately idle and silent.
        ins.score(PERSISTENT_PING_BASE | u64::from(lease_200ms), 0);
        assert!(ins.busy());
        ins.reset();
        assert!(!ins.busy());
        ins.process(&mut l, &mut r);
        assert_eq!(
            l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs())),
            0.0
        );

        // Short lease expires without renewal -> fades to exact silence.
        let lease_10ms: u32 = 480;
        ins.score(PERSISTENT_PING_BASE | u64::from(lease_10ms), 0);
        assert!(ins.busy());
        for _ in 0..40 {
            ins.process(&mut l, &mut r);
        }
        assert!(!ins.busy());
        ins.process(&mut l, &mut r);
        assert_eq!(
            l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs())),
            0.0
        );
    }

    #[test]
    fn strudel_consumed_controls_clip_bpf_and_voice_burst_work() {
        let compiled = rustel_supercollider::compile_inline_synthdefs(
            r#"
            SynthDef(\acid, { |out=0, freq=220, cut=1200, bpf=900, bpq=2, hpq=1, drive=2, pan=0, gate=1, amp=0.2|
                var env = EnvGen.ar(Env.adsr(0.002, 0.05, 0.8, 0.08), gate, doneAction: 2);
                var sig = BPF.ar(RLPF.ar(Saw.ar(freq), cut, 0.4), bpf, (1 / bpq).clip(0.05, 1));
                Out.ar(out, Pan2.ar((sig * drive).tanh * env * amp, pan));
            }).add;
            "#,
        )
        .expect("compile inline acid SynthDef");
        let state = State::default();
        let cand = state.stage(compiled, &ScoreImportAccess::denied());
        state.commit(cand);

        let mut map = serde_json::Map::new();
        map.insert("s".into(), serde_json::json!("acid"));
        map.insert("lpf".into(), serde_json::json!(1500.0));
        map.insert("bpf".into(), serde_json::json!(1100.0));
        map.insert("bpq".into(), serde_json::json!(4.0));
        map.insert("hpq".into(), serde_json::json!(2.5));
        map.insert("distort".into(), serde_json::json!(3.5));
        map.insert("clip".into(), serde_json::json!(0.25));
        map.insert("pan".into(), serde_json::json!(0.75));

        let registry = state.snapshot();
        let consumed = registry.synth_consumed_controls(&map);
        assert!(consumed.pan, "pan should be consumed");
        assert!(consumed.lpf, "cut should consume lpf");
        assert!(consumed.bpf, "bpf should consume bpf");
        assert!(consumed.distort, "drive should consume distort");

        let controls = registry
            .resolve_request(&ScVoiceRequest {
                value: &map,
                frequency: 110.0,
                duration_secs: 1.0,
                sample_rate: 48_000,
                target_time: 0.0,
            })
            .expect("resolve Strudel controls for acid SynthDef");
        let note = controls.note().expect("note payload");
        assert_eq!(
            note.frames, 12_000,
            ".clip(0.25) must scale 1.0s gate to 0.25s"
        );

        let key = registry.presets[0].key;
        let mut ins = state.instance(key, 48_000).expect("insert instance");
        for i in 0..64 {
            ins.note(
                InsertNote {
                    pitch: 36.0 + (i as f32) * 0.25,
                    velocity: 0.25,
                    frames: 4800,
                },
                (i as u32) * 4,
            );
        }
        let mut l = vec![0.0f32; 512];
        let mut r = vec![0.0f32; 512];
        ins.process(&mut l, &mut r);
        let pk = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(pk > 0.05 && pk.is_finite(), "64-note burst pk={pk}");
    }
}
