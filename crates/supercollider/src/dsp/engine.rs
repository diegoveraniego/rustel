use super::*;

/// Maximum total bytes deep-copied across writable buffers in a single [`ScVoiceEngine`].
const MAX_ENGINE_COPIED_BUFFER_BYTES: usize = 8 * 1024 * 1024;

/// Voice lifecycle stage inside [`ScVoiceEngine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceStage {
    Idle,
    Gated { frames_left: u32 },
    Releasing,
    FadingOut { frames_left: u32 },
}

/// One preallocated polyphonic voice slot inside [`ScVoiceEngine`].
#[derive(Debug)]
struct VoiceSlot {
    dsp: DspGraph,
    /// Optional per-voice buffer table isolating `LocalBuf` writes across polyphonic voices.
    buffers: Vec<ScBuffer>,
    stage: VoiceStage,
    freq_hz: f64,
    gain: f64,
    release_fade_total: u32,
    age: u64,
}

impl VoiceSlot {
    #[inline]
    fn is_active(&self) -> bool {
        self.stage != VoiceStage::Idle
    }

    #[inline]
    fn is_gated(&self) -> bool {
        matches!(self.stage, VoiceStage::Gated { .. })
    }
}

/// Persistent continuous node (for `{ ... }.play`, `Synth(...)`, FX nodes, or `Ndef`).
#[derive(Clone, Debug)]
struct PersistentNode {
    dsp: DspGraph,
    /// Optional outgoing node being crossfaded out (`Ndef.fadeTime`).
    fading_out: Option<DspGraph>,
    fading_out_active: bool,
    fade_pos: u32,
    fade_total: u32,
    /// Optional chained filter stages (`Ndef(\fx)[1] = \filter -> { |in| ... }`).
    filters: Vec<DspGraph>,
    gain: f64,
    active: bool,
    uses_explicit_bus: bool,
    uses_replace_bus: bool,
}

/// One node entry in a [`ScProgramSpec`] built off the audio thread.
#[derive(Clone, Debug)]
pub struct PersistentNodeSpec {
    /// Optional proxy/synth name (used to pair live `Ndef.fadeTime` crossfades by identity).
    pub name: Option<String>,
    pub graph: SynthGraph,
    /// Optional outgoing graph for live `Ndef.fadeTime` equal-power crossfade on reload.
    pub previous_graph: Option<SynthGraph>,
    pub filters: Vec<SynthGraph>,
    pub params: Vec<(String, f64)>,
    pub gain: f64,
    pub fade_time_secs: f64,
    /// Execution order rank (Group addToHead < default < addToTail).
    pub order: i32,
}

/// Complete compiled audio program ready for instantiation on the audio thread.
#[derive(Clone, Debug)]
pub struct ScProgramSpec {
    /// Primary `SynthDef` when this engine serves a polyphonic `Pbind` / `Pmono` instrument.
    pub synth_def: Option<SynthDef>,
    /// Post-filter graphs applied after voice summing (`Ndef(\x)[1] = \filter -> ...` + `\set`).
    pub post_filters: Vec<SynthGraph>,
    /// Persistent nodes sorted in Server Node Tree / Group execution order.
    pub persistent_nodes: Vec<PersistentNodeSpec>,
    /// Shared preloaded sample and wavetable buffers (`Buffer.read` / `Buffer.alloc` / `LocalBuf`).
    pub buffers: Arc<[ScBuffer]>,
    /// True when this instrument runs monophonically (`Pmono` / `PmonoArtic`).
    pub mono: bool,
    /// True when `Pbind` supplies `\amp` externally (overrides SynthDef default `\amp` to 1.0).
    pub external_amp: bool,
}

impl Default for ScProgramSpec {
    fn default() -> Self {
        Self {
            synth_def: None,
            post_filters: Vec::new(),
            persistent_nodes: Vec::new(),
            buffers: Arc::from([]),
            mono: false,
            external_amp: false,
        }
    }
}

/// Polyphonic, node-tree-ordered SuperCollider audio engine.
#[derive(Debug)]
pub struct ScVoiceEngine {
    voices: Vec<VoiceSlot>,
    post_filters: Vec<DspGraph>,
    persistent: Vec<PersistentNode>,
    buses: BusMatrix,
    buffers: Vec<ScBuffer>,
    /// Indices where `self.buffers[i]` is uniquely owned by this engine instance.
    writable_mask: Vec<bool>,
    /// Indices where each `VoiceSlot::buffers[i]` holds an isolated writable copy.
    per_voice_writable_mask: Vec<bool>,
    /// Initial immutable buffer contents used by `reset()` without allocating.
    writable_snapshots: Vec<Option<Arc<[f32]>>>,
    mono: bool,
    external_amp: bool,
    next_age: u64,
    pending_params: [(usize, f64); 16],
    pending_param_count: usize,
    /// Shared preallocated per-node 64-sample block buffers (zero audio-thread allocs).
    scratch_bufs: Vec<[f64; CONTROL_BLOCK_SIZE]>,
    /// True when every voice & persistent graph can run on the fast 64-sample block path.
    engine_block_eligible: bool,
    /// Sample counter tracking control-block boundaries for `BusMatrix::begin_control_block`.
    kr_sample_counter: usize,
}

fn clone_buffer_table(buffers: &[ScBuffer], mask: &[bool]) -> Vec<ScBuffer> {
    buffers
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if mask.get(i).copied().unwrap_or(false) {
                b.deep_clone()
            } else {
                // Read-only buffers remain shared via `Arc`.
                b.clone()
            }
        })
        .collect()
}

impl Clone for ScVoiceEngine {
    fn clone(&self) -> Self {
        let voices = self
            .voices
            .iter()
            .map(|v| VoiceSlot {
                dsp: v.dsp.clone(),
                buffers: if v.buffers.is_empty() {
                    Vec::new()
                } else {
                    clone_buffer_table(&v.buffers, &self.per_voice_writable_mask)
                },
                stage: v.stage,
                freq_hz: v.freq_hz,
                gain: v.gain,
                release_fade_total: v.release_fade_total,
                age: v.age,
            })
            .collect();
        Self {
            voices,
            post_filters: self.post_filters.clone(),
            persistent: self.persistent.clone(),
            buses: self.buses.clone(),
            buffers: clone_buffer_table(&self.buffers, &self.writable_mask),
            writable_mask: self.writable_mask.clone(),
            per_voice_writable_mask: self.per_voice_writable_mask.clone(),
            writable_snapshots: self.writable_snapshots.clone(),
            mono: self.mono,
            external_amp: self.external_amp,
            next_age: self.next_age,
            pending_params: self.pending_params,
            pending_param_count: self.pending_param_count,
            scratch_bufs: self.scratch_bufs.clone(),
            engine_block_eligible: self.engine_block_eligible,
            kr_sample_counter: self.kr_sample_counter,
        }
    }
}

fn mark_buf_index(graph: &SynthGraph, id: usize, mask: &mut [bool]) {
    if mask.is_empty() {
        return;
    }
    if let Some(node) = graph.nodes.get(id)
        && let UgenOp::Const(v) = node.op
    {
        if v.is_finite() && v >= 0.0 {
            let idx = v as usize;
            if let Some(slot) = mask.get_mut(idx) {
                *slot = true;
            }
        }
    } else {
        // Dynamic buffer index may target any slot.
        mask.fill(true);
    }
}

fn collect_buffer_access(graph: &SynthGraph, reads: &mut [bool], writes: &mut [bool]) {
    for node in &graph.nodes {
        match &node.op {
            UgenOp::RecordBuf { bufnum, .. } | UgenOp::BufWr { bufnum, .. } => {
                mark_buf_index(graph, *bufnum, writes);
                mark_buf_index(graph, *bufnum, reads);
            }
            UgenOp::PlayBuf { bufnum, .. }
            | UgenOp::BufRd { bufnum, .. }
            | UgenOp::Osc { bufnum, .. }
            | UgenOp::Shaper { bufnum, .. }
            | UgenOp::GrainBuf { bufnum, .. }
            | UgenOp::DegreeToKey { bufnum, .. }
            | UgenOp::BufFrames { bufnum }
            | UgenOp::BufRateScale { bufnum }
            | UgenOp::BufDur { bufnum }
            | UgenOp::BufSampleRate { bufnum } => {
                mark_buf_index(graph, *bufnum, reads);
            }
            UgenOp::VOsc { bufpos, .. } => {
                if let Some(n) = graph.nodes.get(*bufpos)
                    && let UgenOp::Const(v) = n.op
                    && v.is_finite()
                    && v >= 0.0
                {
                    let b0 = v.floor() as usize;
                    if let Some(slot) = reads.get_mut(b0) {
                        *slot = true;
                    }
                    if let Some(b1) = b0.checked_add(1)
                        && let Some(slot) = reads.get_mut(b1)
                    {
                        *slot = true;
                    }
                } else {
                    reads.fill(true);
                }
            }
            _ => {}
        }
    }
}

fn restore_writable_buffers(
    buffers: &mut [ScBuffer],
    mask: &[bool],
    snapshots: &[Option<Arc<[f32]>>],
) {
    for ((buf, &is_writable), snap) in buffers.iter_mut().zip(mask.iter()).zip(snapshots.iter()) {
        if is_writable && let Some(orig) = snap {
            buf.restore_from(orig);
        }
    }
}

impl ScVoiceEngine {
    /// Preallocate voices, persistent nodes, bus storage, and delay rings off the audio thread.
    pub fn new(spec: &ScProgramSpec, sample_rate: f64) -> Self {
        let sr = finite_or(sample_rate, 48_000.0).clamp(8_000.0, MAX_SAMPLE_RATE);
        let voice_count = if spec.synth_def.is_some() {
            if spec.mono { 1 } else { MAX_POLY_VOICES }
        } else {
            0
        };
        let mut voices = Vec::with_capacity(voice_count);
        let release_fade_total = ((sr * 0.015).round() as u32).max(1);
        let persistent_budget_share =
            if spec.persistent_nodes.is_empty() && spec.post_filters.is_empty() {
                0
            } else {
                MAX_ENGINE_DELAY_SAMPLES / 4
            };
        let total_voice_budget = MAX_ENGINE_DELAY_SAMPLES - persistent_budget_share;
        let per_voice_budget = total_voice_budget.checked_div(voice_count).unwrap_or(0);
        let mut delay_budget = if voice_count > 0 {
            persistent_budget_share
        } else {
            MAX_ENGINE_DELAY_SAMPLES
        };
        if let Some(def) = &spec.synth_def {
            for _ in 0..voice_count {
                let mut voice_budget = per_voice_budget;
                let mut dsp = DspGraph::new_with_budget(def.graph.clone(), sr, &mut voice_budget);
                if spec.external_amp {
                    dsp.set_param_by_name("amp", 1.0);
                }
                voices.push(VoiceSlot {
                    dsp,
                    buffers: Vec::new(),
                    stage: VoiceStage::Idle,
                    freq_hz: 440.0,
                    gain: 1.0,
                    release_fade_total,
                    age: 0,
                });
            }
        }

        let mut sorted_indices: Vec<usize> = (0..spec.persistent_nodes.len()).collect();
        sorted_indices.sort_by_key(|&i| spec.persistent_nodes[i].order);
        let mut persistent = Vec::with_capacity(sorted_indices.len());
        let apply_persistent_defaults_and_params =
            |dsp: &mut DspGraph, params: &[(String, f64)]| {
                if let Some(f) = dsp.graph.default_freq {
                    dsp.set_param_by_name("freq", f);
                }
                if let Some(g) = dsp.graph.default_gate {
                    dsp.set_param_by_name("gate", g);
                }
                for (k, v) in params {
                    dsp.set_param_by_name(k, *v);
                    if k == "out" && *v != 0.0 {
                        dsp.block_eligible = false;
                    }
                }
            };
        for idx in sorted_indices {
            let node_spec = &spec.persistent_nodes[idx];
            let mut dsp = DspGraph::new_with_budget(node_spec.graph.clone(), sr, &mut delay_budget);
            apply_persistent_defaults_and_params(&mut dsp, &node_spec.params);
            let filters = node_spec
                .filters
                .iter()
                .map(|fg| DspGraph::new_with_budget(fg.clone(), sr, &mut delay_budget))
                .collect();
            let fade_secs = finite_or(node_spec.fade_time_secs, 0.0).max(0.0);
            let fade_total = (fade_secs * sr) as u32;
            let (fading_out, fading_out_active) = if fade_total > 0
                && let Some(prev) = &node_spec.previous_graph
            {
                let mut old = DspGraph::new_with_budget(prev.clone(), sr, &mut delay_budget);
                apply_persistent_defaults_and_params(&mut old, &node_spec.params);
                (Some(old), true)
            } else {
                (None, false)
            };
            let uses_explicit_bus = dsp.uses_explicit_bus()
                || fading_out.as_ref().is_some_and(DspGraph::uses_explicit_bus);
            let uses_replace_bus = dsp.uses_replace_bus()
                || fading_out.as_ref().is_some_and(DspGraph::uses_replace_bus);
            persistent.push(PersistentNode {
                dsp,
                fading_out,
                fading_out_active,
                fade_pos: 0,
                fade_total,
                filters,
                gain: sanitize(node_spec.gain),
                active: true,
                uses_explicit_bus,
                uses_replace_bus,
            });
        }

        let post_filters: Vec<DspGraph> = spec
            .post_filters
            .iter()
            .map(|fg| DspGraph::new_with_budget(fg.clone(), sr, &mut delay_budget))
            .collect();

        let max_nodes = voices.first().map_or(0, |v| v.dsp.graph.nodes.len()).max(
            persistent
                .iter()
                .map(|p| p.dsp.graph.nodes.len())
                .max()
                .unwrap_or(0),
        );
        let engine_block_eligible = post_filters.is_empty()
            && voices.iter().all(|v| v.dsp.block_eligible)
            && persistent
                .iter()
                .all(|p| p.dsp.block_eligible && p.filters.is_empty() && p.fading_out.is_none());

        let buf_len = spec.buffers.len();
        let mut voice_reads = vec![false; buf_len];
        let mut voice_writes = vec![false; buf_len];
        if let Some(first_v) = voices.first() {
            collect_buffer_access(&first_v.dsp.graph, &mut voice_reads, &mut voice_writes);
        }
        let mut other_reads = vec![false; buf_len];
        let mut other_writes = vec![false; buf_len];
        for fg in &post_filters {
            collect_buffer_access(&fg.graph, &mut other_reads, &mut other_writes);
        }
        for p in &persistent {
            collect_buffer_access(&p.dsp.graph, &mut other_reads, &mut other_writes);
            if let Some(old) = &p.fading_out {
                collect_buffer_access(&old.graph, &mut other_reads, &mut other_writes);
            }
            for fg in &p.filters {
                collect_buffer_access(&fg.graph, &mut other_reads, &mut other_writes);
            }
        }

        // Determine whether polyphonic voices can hold isolated per-voice copies of `LocalBuf`s
        // without breaking shared cross-node buffers or exceeding the copy-byte budget.
        let mut per_voice_writable_mask = vec![false; buf_len];
        let has_overlap = (0..buf_len)
            .any(|i| (voice_writes[i] && other_reads[i]) || (other_writes[i] && voice_reads[i]));
        let voice_only_bytes: usize = (0..buf_len)
            .filter(|&i| voice_writes[i] && !other_reads[i])
            .fold(0usize, |acc, i| {
                acc.saturating_add(spec.buffers[i].samples.len().saturating_mul(4))
            });
        let shared_writable_bytes: usize = (0..buf_len)
            .filter(|&i| other_writes[i] || (voice_writes[i] && other_reads[i]))
            .fold(0usize, |acc, i| {
                acc.saturating_add(spec.buffers[i].samples.len().saturating_mul(4))
            });
        let use_per_voice_bufs = voice_count > 1
            && !has_overlap
            && voice_writes.iter().any(|&w| w)
            && voice_only_bytes
                .saturating_mul(voice_count)
                .saturating_add(shared_writable_bytes)
                <= MAX_ENGINE_COPIED_BUFFER_BYTES;

        let mut copied_bytes = 0usize;
        let mut writable_mask = vec![false; buf_len];
        let mut writable_snapshots = vec![None; buf_len];
        let mut buffers = Vec::with_capacity(buf_len);
        for (i, b) in spec.buffers.iter().enumerate() {
            let bytes = b.samples.len().saturating_mul(4);
            let is_voice_only = voice_writes[i] && !other_reads[i];
            if use_per_voice_bufs && is_voice_only {
                per_voice_writable_mask[i] = true;
                writable_snapshots[i] = Some(Arc::clone(&b.samples));
                buffers.push(b.clone());
                copied_bytes = copied_bytes.saturating_add(bytes.saturating_mul(voice_count));
            } else if (voice_writes[i] || other_writes[i])
                && copied_bytes.saturating_add(bytes) <= MAX_ENGINE_COPIED_BUFFER_BYTES
            {
                writable_mask[i] = true;
                writable_snapshots[i] = Some(Arc::clone(&b.samples));
                buffers.push(b.deep_clone());
                copied_bytes = copied_bytes.saturating_add(bytes);
            } else {
                // Read-only (or over copy budget) buffers remain shared via `Arc`.
                buffers.push(b.clone());
            }
        }
        if use_per_voice_bufs {
            for v in &mut voices {
                v.buffers = spec
                    .buffers
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        if per_voice_writable_mask[i] {
                            b.deep_clone()
                        } else if writable_mask[i] {
                            // Unreferenced by voices; avoid incrementing the unique `Arc` count.
                            ScBuffer::empty(sr)
                        } else {
                            b.clone()
                        }
                    })
                    .collect();
            }
        }

        Self {
            voices,
            post_filters,
            persistent,
            buses: BusMatrix::default(),
            buffers,
            writable_mask,
            per_voice_writable_mask,
            writable_snapshots,
            mono: spec.mono,
            external_amp: spec.external_amp,
            next_age: 1,
            pending_params: [(0, 0.0); 16],
            pending_param_count: 0,
            scratch_bufs: if engine_block_eligible {
                vec![[0.0; CONTROL_BLOCK_SIZE]; max_nodes]
            } else {
                Vec::new()
            },
            engine_block_eligible,
            kr_sample_counter: 0,
        }
    }

    /// Stage a control parameter override for the next triggered note (zero alloc).
    #[inline]
    pub fn queue_param(&mut self, param_index: usize, value: f64) {
        if self.pending_param_count < self.pending_params.len() {
            self.pending_params[self.pending_param_count] = (param_index, value);
            self.pending_param_count += 1;
        }
        // In mono mode (`Pmono`), live parameter updates also modulate the running voice.
        if self.mono
            && let Some(voice) = self.voices.first_mut()
            && voice.is_active()
        {
            voice.dsp.set_param_by_index(param_index, value);
        }
    }

    /// Trigger a note (or glide/retrigger in `Pmono` / `PmonoArtic`).
    pub fn trigger_note(&mut self, midi_pitch: f64, gain: f64, gate_frames: u32, retrigger: bool) {
        self.trigger_note_with_params(midi_pitch, gain, gate_frames, retrigger, &[]);
    }

    /// Trigger a note with explicit per-note parameter overrides applied to the
    /// newly triggered voice so simultaneous chord notes keep distinct parameters.
    pub fn trigger_note_with_params(
        &mut self,
        midi_pitch: f64,
        gain: f64,
        gate_frames: u32,
        retrigger: bool,
        note_params: &[(u32, f32)],
    ) {
        if self.voices.is_empty() {
            self.pending_param_count = 0;
            return;
        }
        let pitch = finite_or(midi_pitch, 69.0).clamp(-24.0, 140.0);
        let freq_hz = 440.0 * libm::pow(2.0, (pitch - 69.0) / 12.0);
        let gain = sanitize(gain);
        let slot_idx = if self.mono {
            0
        } else {
            self.voices
                .iter()
                .position(|v| !v.is_active())
                .unwrap_or_else(|| {
                    self.voices
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, v)| (u8::from(v.is_gated()), v.age))
                        .map_or(0, |(i, _)| i)
                })
        };

        let age = self.next_age;
        self.next_age = self.next_age.wrapping_add(1);
        let voice = &mut self.voices[slot_idx];
        let should_reset = !self.mono || !voice.is_active() || retrigger;
        if should_reset {
            voice.dsp.reset();
            voice.dsp.restore_default_params();
            if self.external_amp {
                voice.dsp.set_param_by_name("amp", 1.0);
            }
            if !voice.buffers.is_empty() {
                restore_writable_buffers(
                    &mut voice.buffers,
                    &self.per_voice_writable_mask,
                    &self.writable_snapshots,
                );
            }
        }
        for &(p_idx, p_val) in self.pending_params.iter().take(self.pending_param_count) {
            voice.dsp.set_param_by_index(p_idx, p_val);
        }
        for &(p_id, p_val) in note_params {
            voice
                .dsp
                .set_param_by_index(p_id as usize, f64::from(p_val));
        }
        self.pending_param_count = 0;
        voice.freq_hz = freq_hz;
        voice.gain = gain;
        voice.stage = VoiceStage::Gated {
            frames_left: gate_frames.max(1),
        };
        voice.age = age;
    }

    /// Release all currently sounding voices.
    pub fn cut_notes(&mut self) {
        for v in &mut self.voices {
            if matches!(v.stage, VoiceStage::Gated { .. }) {
                v.stage = VoiceStage::Releasing;
            }
        }
    }

    /// Deactivate all persistent nodes (`Ndef`, `{ ... }.play`, imperative `Synth`).
    pub fn stop_persistent(&mut self) {
        for p in &mut self.persistent {
            p.active = false;
            p.fading_out_active = false;
        }
        self.buses.reset();
    }

    /// Re-activate persistent nodes for playback, arming any pending `Ndef.fadeTime` crossfade.
    pub fn resume_persistent(&mut self) {
        for p in &mut self.persistent {
            if !p.dsp.is_done() {
                p.active = true;
                if p.fading_out.is_some() && p.fade_pos < p.fade_total {
                    p.fading_out_active = true;
                }
            }
        }
    }

    /// Reset all voices, persistent nodes, and bus states.
    pub fn reset(&mut self) {
        self.buses.reset();
        self.pending_param_count = 0;
        self.kr_sample_counter = 0;
        restore_writable_buffers(
            &mut self.buffers,
            &self.writable_mask,
            &self.writable_snapshots,
        );
        for v in &mut self.voices {
            v.stage = VoiceStage::Idle;
            v.dsp.reset();
            if !v.buffers.is_empty() {
                restore_writable_buffers(
                    &mut v.buffers,
                    &self.per_voice_writable_mask,
                    &self.writable_snapshots,
                );
            }
        }
        for f in &mut self.post_filters {
            f.reset();
        }
        for p in &mut self.persistent {
            p.dsp.reset();
            if let Some(old) = &mut p.fading_out {
                old.reset();
            }
            for f in &mut p.filters {
                f.reset();
            }
            p.fade_pos = 0;
            p.fading_out_active = p.fading_out.is_some() && p.fade_total > 0;
            p.active = true;
        }
    }

    #[inline]
    pub fn has_active_voices(&self) -> bool {
        self.voices.iter().any(VoiceSlot::is_active)
    }

    #[inline]
    pub fn is_busy(&self) -> bool {
        self.has_active_voices() || self.persistent.iter().any(|p| p.active)
    }

    /// Render one stereo audio block in place.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return;
        }
        let buffers = &mut self.buffers;

        if self.engine_block_eligible
            && self
                .voices
                .iter()
                .all(|v| !v.is_active() || v.dsp.out_is_zero())
        {
            let mut offset = 0usize;
            while offset < frames {
                let chunk = (frames - offset).min(CONTROL_BLOCK_SIZE);
                let mut sum_l = [0.0_f64; CONTROL_BLOCK_SIZE];
                let mut sum_r = [0.0_f64; CONTROL_BLOCK_SIZE];

                // 1. Render active polyphonic SynthDef voices in 64-sample blocks.
                for v in &mut self.voices {
                    if !v.is_active() {
                        continue;
                    }
                    let mut pos = 0usize;
                    while pos < chunk && v.is_active() {
                        let rem = chunk - pos;
                        let (sub, gate) = match v.stage {
                            VoiceStage::Gated { frames_left } => {
                                let take = (frames_left as usize).min(rem);
                                let next_left = frames_left - take as u32;
                                v.stage = if next_left == 0 {
                                    VoiceStage::Releasing
                                } else {
                                    VoiceStage::Gated {
                                        frames_left: next_left,
                                    }
                                };
                                (take, 1.0)
                            }
                            VoiceStage::Releasing | VoiceStage::FadingOut { .. } => (rem, 0.0),
                            VoiceStage::Idle => break,
                        };
                        if gate == 0.0 && !v.dsp.has_done_action() {
                            let mut vl = [0.0_f64; CONTROL_BLOCK_SIZE];
                            let mut vr = [0.0_f64; CONTROL_BLOCK_SIZE];
                            v.dsp.process_block_chunk(
                                sub,
                                v.freq_hz,
                                0.0,
                                v.gain,
                                buffers,
                                &mut self.scratch_bufs,
                                &mut vl[..sub],
                                &mut vr[..sub],
                            );
                            let mut fade_left = match v.stage {
                                VoiceStage::FadingOut { frames_left } => frames_left,
                                _ => v.release_fade_total,
                            };
                            let inv_fade = 1.0 / (v.release_fade_total.max(1) as f64);
                            for k in 0..sub {
                                if fade_left == 0 {
                                    v.stage = VoiceStage::Idle;
                                    break;
                                }
                                let scale = (fade_left as f64) * inv_fade;
                                sum_l[pos + k] += vl[k] * scale;
                                sum_r[pos + k] += vr[k] * scale;
                                fade_left -= 1;
                            }
                            v.stage = if fade_left == 0 {
                                VoiceStage::Idle
                            } else {
                                VoiceStage::FadingOut {
                                    frames_left: fade_left,
                                }
                            };
                        } else {
                            v.dsp.process_block_chunk(
                                sub,
                                v.freq_hz,
                                gate,
                                v.gain,
                                buffers,
                                &mut self.scratch_bufs,
                                &mut sum_l[pos..pos + sub],
                                &mut sum_r[pos..pos + sub],
                            );
                        }
                        if v.dsp.is_done() {
                            v.stage = VoiceStage::Idle;
                        }
                        pos += sub;
                    }
                }

                // 2. Render active persistent nodes in 64-sample blocks.
                for p in &mut self.persistent {
                    if !p.active {
                        continue;
                    }
                    p.dsp.process_block_chunk(
                        chunk,
                        440.0,
                        1.0,
                        p.gain,
                        buffers,
                        &mut self.scratch_bufs,
                        &mut sum_l[..chunk],
                        &mut sum_r[..chunk],
                    );
                    if p.dsp.is_done() {
                        p.active = false;
                    }
                }

                for k in 0..chunk {
                    left[offset + k] += sanitize(sum_l[k]) as f32;
                    right[offset + k] += sanitize(sum_r[k]) as f32;
                }
                offset += chunk;
            }
            return;
        }

        for i in 0..frames {
            self.buses.begin_sample();
            if self.kr_sample_counter == 0 {
                self.buses.begin_control_block();
            }
            self.kr_sample_counter = (self.kr_sample_counter + 1) % CONTROL_BLOCK_SIZE;
            let mut sum_l = 0.0_f64;
            let mut sum_r = 0.0_f64;

            // 1. Tick active polyphonic SynthDef voices.
            for v in &mut self.voices {
                if !v.is_active() {
                    continue;
                }
                let gate = match v.stage {
                    VoiceStage::Gated { frames_left } => {
                        let next_left = frames_left - 1;
                        v.stage = if next_left == 0 {
                            VoiceStage::Releasing
                        } else {
                            VoiceStage::Gated {
                                frames_left: next_left,
                            }
                        };
                        1.0
                    }
                    VoiceStage::Releasing | VoiceStage::FadingOut { .. } => 0.0,
                    VoiceStage::Idle => continue,
                };
                let scale = if gate == 0.0 && !v.dsp.has_done_action() {
                    let fade_left = match v.stage {
                        VoiceStage::FadingOut { frames_left } => frames_left,
                        _ => v.release_fade_total,
                    };
                    let s = fade_left as f64 / v.release_fade_total.max(1) as f64;
                    let next_left = fade_left.saturating_sub(1);
                    v.stage = if next_left == 0 {
                        VoiceStage::Idle
                    } else {
                        VoiceStage::FadingOut {
                            frames_left: next_left,
                        }
                    };
                    s
                } else {
                    1.0
                };
                let v_buffers: &mut [ScBuffer] = if v.buffers.is_empty() {
                    buffers
                } else {
                    &mut v.buffers
                };
                let [vl, vr] = v.dsp.tick_with_context(
                    v.freq_hz,
                    gate,
                    v.gain * scale,
                    [0.0, 0.0],
                    &mut self.buses,
                    v_buffers,
                );
                // Route implicit voice outputs through main bus 0 so attached master FX process them.
                self.buses.audio[0][0] += vl;
                self.buses.audio[0][1] += vr;
                if v.dsp.is_done() {
                    v.stage = VoiceStage::Idle;
                }
            }

            // 2. Tick persistent nodes in Group/Server order (including FX & Ndef filters).
            for p in &mut self.persistent {
                if !p.active {
                    continue;
                }
                if p.uses_explicit_bus && (p.fading_out_active || !p.filters.is_empty()) {
                    let base_audio = self.buses.audio;
                    let mut new_buses = self.buses.clone();
                    let [mut nl, mut nr] = p.dsp.tick_with_context(
                        440.0,
                        1.0,
                        p.gain,
                        [0.0, 0.0],
                        &mut new_buses,
                        buffers,
                    );
                    if p.fading_out_active
                        && let Some(old) = &mut p.fading_out
                    {
                        let mut old_buses = self.buses.clone();
                        let [ol, or] = old.tick_with_context(
                            440.0,
                            1.0,
                            p.gain,
                            [0.0, 0.0],
                            &mut old_buses,
                            buffers,
                        );
                        let t = if p.fade_total == 0 {
                            1.0
                        } else {
                            (p.fade_pos as f64 / p.fade_total as f64).clamp(0.0, 1.0)
                        };
                        let angle = t * FRAC_PI_2;
                        let c = angle.cos();
                        let s = angle.sin();
                        for b in 0..MAX_AUDIO_BUSES {
                            for ch in 0..2 {
                                let base = base_audio[b][ch];
                                let ov = old_buses.audio[b][ch];
                                let nv = new_buses.audio[b][ch];
                                if ov != base || nv != base {
                                    new_buses.audio[b][ch] = if p.uses_replace_bus {
                                        ov * c + nv * s
                                    } else {
                                        base + (ov - base) * c + (nv - base) * s
                                    };
                                }
                            }
                        }
                        nl = ol * c + nl * s;
                        nr = or * c + nr * s;
                        p.fade_pos = p.fade_pos.saturating_add(1);
                        if p.fade_pos >= p.fade_total {
                            p.fading_out_active = false;
                        }
                    }
                    if !p.filters.is_empty() {
                        let [base_l, base_r] = if p.uses_replace_bus {
                            [0.0, 0.0]
                        } else {
                            base_audio[0]
                        };
                        let mut fl = (new_buses.audio[0][0] - base_l) + nl;
                        let mut fr = (new_buses.audio[0][1] - base_r) + nr;
                        for flt in &mut p.filters {
                            [fl, fr] = flt.tick_with_context(
                                440.0,
                                1.0,
                                1.0,
                                [fl, fr],
                                &mut new_buses,
                                buffers,
                            );
                        }
                        new_buses.audio[0][0] = base_l + fl;
                        new_buses.audio[0][1] = base_r + fr;
                    } else {
                        new_buses.audio[0][0] += nl;
                        new_buses.audio[0][1] += nr;
                    }
                    self.buses = new_buses;
                } else {
                    let [mut nl, mut nr] = p.dsp.tick_with_context(
                        440.0,
                        1.0,
                        p.gain,
                        [0.0, 0.0],
                        &mut self.buses,
                        buffers,
                    );
                    if p.fading_out_active
                        && let Some(old) = &mut p.fading_out
                    {
                        let [ol, or] = old.tick_with_context(
                            440.0,
                            1.0,
                            p.gain,
                            [0.0, 0.0],
                            &mut self.buses,
                            buffers,
                        );
                        let t = if p.fade_total == 0 {
                            1.0
                        } else {
                            (p.fade_pos as f64 / p.fade_total as f64).clamp(0.0, 1.0)
                        };
                        let angle = t * FRAC_PI_2;
                        nl = ol * angle.cos() + nl * angle.sin();
                        nr = or * angle.cos() + nr * angle.sin();
                        p.fade_pos = p.fade_pos.saturating_add(1);
                        if p.fade_pos >= p.fade_total {
                            p.fading_out_active = false;
                        }
                    }
                    for flt in &mut p.filters {
                        let [fl, fr] = flt.tick_with_context(
                            440.0,
                            1.0,
                            1.0,
                            [nl, nr],
                            &mut self.buses,
                            buffers,
                        );
                        nl = fl;
                        nr = fr;
                    }
                    // Route implicit outputs through main audio bus 0 so downstream master
                    // `ReplaceOut.ar(0, fx(In.ar(0, 2)))` nodes process `{}.play` and `Ndef` audio too.
                    if !p.dsp.graph.writes_explicit_bus {
                        self.buses.audio[0][0] += nl;
                        self.buses.audio[0][1] += nr;
                    } else {
                        sum_l += nl;
                        sum_r += nr;
                    }
                }
                if p.dsp.is_done() {
                    p.active = false;
                }
            }

            // 3. Mix main hardware output bus (bus 0) written via explicit `Out.ar(0, ...)`.
            sum_l += self.buses.audio[0][0];
            sum_r += self.buses.audio[0][1];

            for flt in &mut self.post_filters {
                let [fl, fr] = flt.tick_with_context(
                    440.0,
                    1.0,
                    1.0,
                    [sum_l, sum_r],
                    &mut self.buses,
                    buffers,
                );
                sum_l = fl;
                sum_r = fr;
            }

            left[i] += sanitize(sum_l) as f32;
            right[i] += sanitize(sum_r) as f32;
        }
    }
}
