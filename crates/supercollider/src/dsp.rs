//! Native SuperCollider DSP engine (`DspGraph`, `ScVoiceEngine`, `BusMatrix`,
//! and `ScBuffer`).
//!
//! Voice buffers, delay rings, filter banks, and reverb buffers are allocated
//! off the audio thread at construction time. Calling
//! [`ScVoiceEngine::process_block`], [`ScVoiceEngine::trigger_note`],
//! [`ScVoiceEngine::queue_param`], or [`ScVoiceEngine::reset`] does not
//! allocate or lock.

use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI, TAU};
use std::sync::{Arc, LazyLock};

const SIN_TABLE_LEN: usize = 8192;
const INV_TAU: f64 = 1.0 / TAU;

/// Precomputed 8192-entry sine table.
static SIN_TABLE: LazyLock<[f64; SIN_TABLE_LEN + 1]> = LazyLock::new(|| {
    let mut table = [0.0; SIN_TABLE_LEN + 1];
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = (TAU * (i as f64) / (SIN_TABLE_LEN as f64)).sin();
    }
    table
});

#[inline(always)]
fn finite_or(x: f64, fallback: f64) -> f64 {
    if x.is_finite() { x } else { fallback }
}

#[inline(always)]
fn fast_sin(rad: f64) -> f64 {
    if !rad.is_finite() {
        return 0.0;
    }
    let table = &*SIN_TABLE;
    let mut turns = rad * INV_TAU;
    turns -= turns.floor();
    if !turns.is_finite() || !(0.0..1.0).contains(&turns) {
        turns = 0.0;
    }
    let scaled = turns * (SIN_TABLE_LEN as f64);
    let idx = (scaled as usize).min(SIN_TABLE_LEN - 1);
    let frac = scaled - (idx as f64);
    let s0 = table[idx];
    s0 + (table[idx + 1] - s0) * frac
}

#[inline(always)]
fn wrap_01(mut p: f64) -> f64 {
    if !p.is_finite() {
        return 0.0;
    }
    if p >= 1.0 {
        p -= 1.0;
        if p >= 1.0 {
            p -= p.floor();
        }
    } else if p < 0.0 {
        p += 1.0;
        if p < 0.0 {
            p -= p.floor();
        }
    }
    if !(0.0..1.0).contains(&p) { 0.0 } else { p }
}

#[inline(always)]
fn wrap_tau(mut p: f64) -> f64 {
    if !p.is_finite() {
        return 0.0;
    }
    if p >= TAU {
        p -= TAU;
        if p >= TAU {
            p = p.rem_euclid(TAU);
        }
    } else if p < 0.0 {
        p += TAU;
        if p < 0.0 {
            p = p.rem_euclid(TAU);
        }
    }
    if !(0.0..TAU).contains(&p) { 0.0 } else { p }
}

#[inline(always)]
fn poly_blep(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

use crate::ugen::{
    BusOutMode, ChaosKind, DemandSpec, EnvCurve, EnvParam, EnvShape, Rate, SynthDef, SynthGraph,
    UgenOp,
};

/// Reserved `rustel_audio::InsertKey::plugin` identifier for native SuperCollider voices.
pub const PLUGIN_ID: u32 = u32::MAX - 1;

/// SuperCollider control-rate block size in samples (`kr`).
pub const CONTROL_BLOCK_SIZE: usize = 64;

/// Maximum stereo audio buses (`Bus.audio`). Bus 0 is main hardware output.
pub const MAX_AUDIO_BUSES: usize = 16;

/// Maximum control buses (`Bus.control`).
pub const MAX_CONTROL_BUSES: usize = 64;

/// Maximum local feedback channels per voice (`LocalIn` / `LocalOut`).
pub const MAX_LOCAL_CHANNELS: usize = 8;

/// Default polyphonic voice pool capacity per `SynthDef` engine.
pub const MAX_POLY_VOICES: usize = 32;

/// Maximum delay ring length per delay/comb/allpass/pluck node in seconds.
const MAX_DELAY_SECS: f64 = 2.0;

/// Maximum sample rate clamp used when preallocating delay storage.
const MAX_SAMPLE_RATE: f64 = 192_000.0;

/// Maximum total delay ring samples across all nodes in a single [`ScVoiceEngine`]
/// (~32 MiB hard ceiling so hostile graphs with hundreds of delays stay bounded).
const MAX_ENGINE_DELAY_SAMPLES: usize = 4_000_000;

mod biquad;
mod block;
mod buffer;
mod bus;
mod demand;
mod engine;
mod env;
mod eval;
mod state;

use biquad::{BiquadMode, biquad_tick, biquad_update_coeffs};
pub use buffer::ScBuffer;
pub use bus::BusMatrix;
use demand::{eval_demand_at, step_demand};
pub use engine::{PersistentNodeSpec, ScProgramSpec, ScVoiceEngine};
use env::{env_start_level, eval_env_step};
use state::NodeState;

/// Allocation-free native per-sample / per-block DSP processor for [`SynthGraph`].
#[derive(Clone, Debug)]
pub struct DspGraph {
    graph: SynthGraph,
    sample_rate: f64,
    values: Vec<f64>,
    prev_values: Vec<f64>,
    /// Last evaluated `.kr` target per node (unaffected by `.ar` fallback interpolation writes).
    kr_targets: Vec<f64>,
    states: Vec<NodeState>,
    /// Precomputed node index lists for 64-sample block execution (`ir -> kr -> ar`).
    ir_nodes: Vec<usize>,
    dynamic_scalar_nodes: Vec<usize>,
    kr_nodes: Vec<usize>,
    ar_nodes: Vec<usize>,
    /// True when node `idx`'s output must be materialized in `block_bufs[idx]`.
    needs_buf: Vec<bool>,
    /// True when this graph can execute via the fast 64-sample block path.
    block_eligible: bool,
    /// Optional parameter slot feeding a dynamic `"out"` bus on an otherwise block-eligible graph.
    out_param_slot: Option<usize>,
    /// Dense parameter table indexed by node slot (`param_map[node_idx] -> param_slot`).
    param_names: Vec<String>,
    param_defaults: Vec<f64>,
    param_values: Vec<f64>,
    param_map: Vec<Option<usize>>,
    /// Optional explicit overrides for `UgenOp::Freq` / `UgenOp::Gate` on persistent nodes.
    freq_override: Option<f64>,
    gate_override: Option<f64>,
    /// Per-voice local feedback buffers (`LocalIn` / `LocalOut`).
    local_prev: [f64; MAX_LOCAL_CHANNELS],
    local_next: [f64; MAX_LOCAL_CHANNELS],
    /// Separate control-rate local feedback buffers rotated only on `.kr` boundaries.
    local_kr_prev: [f64; MAX_LOCAL_CHANNELS],
    local_kr_next: [f64; MAX_LOCAL_CHANNELS],
    /// True once `Rate::Scalar` nodes have been initialized for the current voice trigger.
    scalar_initialized: bool,
    /// Control-rate sub-block sample counter (`0..CONTROL_BLOCK_SIZE`).
    kr_counter: usize,
    /// True when a `doneAction: 2` UGen completed and this voice can be freed.
    done: bool,
    /// True when the graph contains at least one `doneAction >= 2` terminator.
    has_done_action: bool,
}

impl DspGraph {
    pub fn new(graph: SynthGraph, sample_rate: f64) -> Self {
        let mut budget = MAX_ENGINE_DELAY_SAMPLES;
        Self::new_with_budget(graph, sample_rate, &mut budget)
    }

    fn new_with_budget(mut graph: SynthGraph, sample_rate: f64, delay_budget: &mut usize) -> Self {
        // Ensure static sine table is initialized off the audio thread.
        let _ = *SIN_TABLE;
        let sr = finite_or(sample_rate, 48_000.0).clamp(8_000.0, MAX_SAMPLE_RATE);
        // Validate public `SynthGraph` invariants (DAG order and node count cap).
        let graph_valid = graph.nodes.len() <= crate::ugen::MAX_GRAPH_NODES
            && graph.nodes.iter().enumerate().all(|(i, node)| {
                let mut ok = true;
                node.op.for_each_input(|inp| {
                    if inp >= i {
                        ok = false;
                    }
                });
                ok
            });
        if !graph_valid {
            graph = SynthGraph::new();
        }
        let n = graph.nodes.len();
        graph.outputs.retain(|&id| id < n);
        let mut param_names = Vec::new();
        let mut param_defaults = Vec::new();
        let mut param_map = vec![None; n];
        let mut ir_nodes = Vec::new();
        let mut dynamic_scalar_nodes = Vec::new();
        let mut kr_nodes = Vec::new();
        let mut ar_nodes = Vec::new();
        let mut needs_buf = vec![false; n];
        let mut block_eligible = true;
        let mut out_param_slot = None;

        for (idx, node) in graph.nodes.iter().enumerate() {
            if let UgenOp::Param { name, default } = &node.op {
                let slot = if let Some(pos) = param_names.iter().position(|p| p == name) {
                    pos
                } else {
                    let pos = param_names.len();
                    param_names.push(name.clone());
                    param_defaults.push(sanitize_value(*default));
                    pos
                };
                param_map[idx] = Some(slot);
                if name == "out" {
                    out_param_slot = Some(slot);
                }
            }
            match &node.op {
                UgenOp::In { .. }
                | UgenOp::InBus { .. }
                | UgenOp::InFeedback { .. }
                | UgenOp::LocalIn { .. }
                | UgenOp::LocalOut { .. }
                | UgenOp::RecordBuf { .. }
                | UgenOp::BufWr { .. }
                | UgenOp::FilterInput { .. }
                | UgenOp::T2K { .. }
                | UgenOp::T2A { .. } => {
                    block_eligible = false;
                }
                UgenOp::OutBus {
                    bus,
                    mode,
                    is_control,
                    ..
                } => {
                    if *is_control || *mode != BusOutMode::Add || node.rate != Rate::Audio {
                        block_eligible = false;
                    } else if let Some(bus_node) = graph.nodes.get(*bus) {
                        let is_bus_zero = matches!(
                            &bus_node.op,
                            UgenOp::Const(v) if *v == 0.0
                        ) || matches!(
                            &bus_node.op,
                            UgenOp::Param { name, default } if name == "out" && *default == 0.0
                        );
                        if !is_bus_zero {
                            block_eligible = false;
                        }
                    }
                }
                _ => {}
            }
            match node.rate {
                Rate::Scalar => {
                    ir_nodes.push(idx);
                    if matches!(node.op, UgenOp::Freq | UgenOp::Gate | UgenOp::Param { .. }) {
                        dynamic_scalar_nodes.push(idx);
                    }
                    node.op.for_each_input(|inp| {
                        if let Some(in_node) = graph.nodes.get(inp)
                            && in_node.rate != Rate::Scalar
                        {
                            block_eligible = false;
                        }
                    });
                }
                Rate::Control => {
                    kr_nodes.push(idx);
                    node.op.for_each_input(|inp| {
                        if let Some(in_node) = graph.nodes.get(inp)
                            && in_node.rate == Rate::Audio
                        {
                            block_eligible = false;
                        }
                    });
                }
                Rate::Audio => {
                    ar_nodes.push(idx);
                    needs_buf[idx] = true;
                    // Hot audio-rate ops read `Rate::Scalar` parameters directly from `self.values`
                    // without needing a 64-sample buffer filled every chunk.
                    match &node.op {
                        UgenOp::Add(a, b) | UgenOp::Sub(a, b) | UgenOp::Mul(a, b) => {
                            if graph.nodes[*a].rate != Rate::Scalar {
                                needs_buf[*a] = true;
                            }
                            if graph.nodes[*b].rate != Rate::Scalar {
                                needs_buf[*b] = true;
                            }
                        }
                        UgenOp::Saw { freq } => {
                            if graph.nodes[*freq].rate != Rate::Scalar {
                                needs_buf[*freq] = true;
                            }
                        }
                        UgenOp::Lpf { input, freq } | UgenOp::Hpf { input, freq } => {
                            needs_buf[*input] = true;
                            if graph.nodes[*freq].rate != Rate::Scalar {
                                needs_buf[*freq] = true;
                            }
                        }
                        UgenOp::Rlpf { input, freq, rq }
                        | UgenOp::Rhpf { input, freq, rq }
                        | UgenOp::Bpf { input, freq, rq } => {
                            needs_buf[*input] = true;
                            if graph.nodes[*freq].rate != Rate::Scalar {
                                needs_buf[*freq] = true;
                            }
                            if graph.nodes[*rq].rate != Rate::Scalar {
                                needs_buf[*rq] = true;
                            }
                        }
                        _ => {
                            node.op.for_each_input(|inp| {
                                if inp < n {
                                    needs_buf[inp] = true;
                                }
                            });
                        }
                    }
                }
            }
        }
        for &out_idx in &graph.outputs {
            if out_idx < n {
                needs_buf[out_idx] = true;
            }
        }
        let param_values = param_defaults.clone();
        let has_done_action = graph.nodes.iter().any(|node| {
            matches!(
                node.op,
                UgenOp::EnvGen { done_action, .. }
                    | UgenOp::Linen { done_action, .. }
                    | UgenOp::LfGauss { done_action, .. }
                    | UgenOp::Line { done_action, .. }
                    | UgenOp::PlayBuf { done_action, .. }
                    | UgenOp::RecordBuf { done_action, .. }
                    | UgenOp::DetectSilence { done_action, .. }
                    | UgenOp::Duty { done_action, .. }
                    if done_action >= 2
            ) || matches!(
                node.op,
                UgenOp::FreeSelf { .. } | UgenOp::FreeSelfWhenDone { .. }
            )
        });
        let states = graph
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| NodeState::new(i, &node.op, sr, delay_budget))
            .collect();
        Self {
            graph,
            sample_rate: sr,
            values: vec![0.0; n],
            prev_values: vec![0.0; n],
            kr_targets: vec![0.0; n],
            states,
            ir_nodes,
            dynamic_scalar_nodes,
            kr_nodes,
            ar_nodes,
            needs_buf,
            block_eligible,
            out_param_slot,
            param_names,
            param_defaults,
            param_values,
            param_map,
            freq_override: None,
            gate_override: None,
            local_prev: [0.0; MAX_LOCAL_CHANNELS],
            local_next: [0.0; MAX_LOCAL_CHANNELS],
            local_kr_prev: [0.0; MAX_LOCAL_CHANNELS],
            local_kr_next: [0.0; MAX_LOCAL_CHANNELS],
            scalar_initialized: false,
            kr_counter: 0,
            done: false,
            has_done_action,
        }
    }

    pub fn param_names(&self) -> &[String] {
        &self.param_names
    }

    pub fn param_index(&self, name: &str) -> Option<usize> {
        self.param_names.iter().position(|p| p == name)
    }

    #[inline]
    pub fn set_param_by_index(&mut self, index: usize, value: f64) {
        if let Some(slot) = self.param_values.get_mut(index) {
            *slot = sanitize_value(value);
        }
    }

    pub fn set_param_by_name(&mut self, name: &str, value: f64) {
        if name == "freq" {
            self.freq_override = Some(sanitize_value(value));
        } else if name == "gate" {
            self.gate_override = Some(sanitize_value(value));
        }
        if let Some(idx) = self.param_index(name) {
            self.set_param_by_index(idx, value);
        }
    }

    pub fn restore_default_params(&mut self) {
        self.param_values.copy_from_slice(&self.param_defaults);
    }

    #[inline]
    pub fn is_done(&self) -> bool {
        self.done
    }

    #[inline]
    pub fn has_done_action(&self) -> bool {
        self.has_done_action
    }

    #[inline]
    pub(super) fn out_is_zero(&self) -> bool {
        self.out_param_slot
            .and_then(|slot| self.param_values.get(slot).copied())
            .is_none_or(|v| v == 0.0)
    }

    #[inline]
    pub(super) fn uses_explicit_bus(&self) -> bool {
        self.graph.writes_explicit_bus
    }

    #[inline]
    pub(super) fn uses_replace_bus(&self) -> bool {
        self.graph.nodes.iter().any(|node| {
            matches!(
                node.op,
                UgenOp::OutBus {
                    mode,
                    is_control: false,
                    ..
                } if mode != BusOutMode::Add
            )
        })
    }

    /// Reset all runtime states for a fresh note trigger without allocating.
    pub fn reset(&mut self) {
        self.values.fill(0.0);
        self.prev_values.fill(0.0);
        self.kr_targets.fill(0.0);
        for (i, (st, node)) in self
            .states
            .iter_mut()
            .zip(self.graph.nodes.iter())
            .enumerate()
        {
            st.reset(i, &node.op);
        }
        self.local_prev = [0.0; MAX_LOCAL_CHANNELS];
        self.local_next = [0.0; MAX_LOCAL_CHANNELS];
        self.local_kr_prev = [0.0; MAX_LOCAL_CHANNELS];
        self.local_kr_next = [0.0; MAX_LOCAL_CHANNELS];
        self.scalar_initialized = false;
        self.kr_counter = 0;
        self.done = false;
    }

    /// Tick one stereo sample using an empty bus matrix and no buffers (standalone helper).
    pub fn tick(&mut self, freq_hz: f64, gate: f64) -> [f64; 2] {
        let mut buses = BusMatrix::default();
        self.tick_with_context(freq_hz, gate, 1.0, [0.0, 0.0], &mut buses, &mut [])
    }

    /// Tick one stereo sample with full bus matrix, voice gain, filter input, and buffer access.
    /// Zero allocations, zero locks.
    pub fn tick_with_context(
        &mut self,
        freq_hz: f64,
        gate: f64,
        voice_gain: f64,
        filter_in: [f64; 2],
        buses: &mut BusMatrix,
        buffers: &mut [ScBuffer],
    ) -> [f64; 2] {
        let eff_freq = sanitize_value(self.freq_override.unwrap_or(freq_hz));
        let eff_gate = sanitize_value(self.gate_override.unwrap_or(gate));
        let voice_gain = sanitize(voice_gain);
        let sr = self.sample_rate;
        let inv_sr = 1.0 / sr;
        let eval_kr = self.kr_counter == 0;
        let kr_dt = CONTROL_BLOCK_SIZE as f64 * inv_sr;
        let eval_ir = !self.scalar_initialized;

        self.local_prev = self.local_next;
        self.local_next = [0.0; MAX_LOCAL_CHANNELS];
        if eval_kr {
            self.local_kr_prev = self.local_kr_next;
            self.local_kr_next = [0.0; MAX_LOCAL_CHANNELS];
        }
        let mut wrote_audio_bus = false;

        let node_count = self.graph.nodes.len();
        for idx in 0..node_count {
            let rate = self.graph.nodes[idx].rate;
            if rate == Rate::Scalar && !eval_ir {
                continue;
            }
            if rate == Rate::Control && !eval_kr {
                continue;
            }
            let dt = if rate == Rate::Control { kr_dt } else { inv_sr };
            let eff_sr = if rate == Rate::Control {
                sr / CONTROL_BLOCK_SIZE as f64
            } else {
                sr
            };
            self.eval_node_scalar(
                idx,
                eff_freq,
                eff_gate,
                voice_gain,
                filter_in,
                buses,
                buffers,
                sr,
                dt,
                eff_sr,
                &mut wrote_audio_bus,
            );
        }

        self.scalar_initialized = true;
        self.kr_counter += 1;
        if self.kr_counter >= CONTROL_BLOCK_SIZE {
            self.kr_counter = 0;
        }

        if self.graph.writes_explicit_bus || wrote_audio_bus {
            [0.0, 0.0]
        } else {
            match self.graph.outputs.as_slice() {
                [] => [0.0, 0.0],
                [mono] => {
                    let v = self.values.get(*mono).copied().unwrap_or(0.0) * voice_gain;
                    [v, v]
                }
                [left, right, ..] => [
                    self.values.get(*left).copied().unwrap_or(0.0) * voice_gain,
                    self.values.get(*right).copied().unwrap_or(0.0) * voice_gain,
                ],
            }
        }
    }
}

#[inline]
fn sanitize(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(-64.0, 64.0)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_value(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(-1e9, 1e9)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ugen::KlankMode;

    #[test]
    fn dsp_graph_done_action_2_frees_voice_when_envelope_completes() {
        let mut graph = SynthGraph::new();
        let freq = graph.push(Rate::Control, UgenOp::Freq).unwrap();
        let osc = graph
            .push(Rate::Audio, UgenOp::SinOsc { freq, phase: freq })
            .unwrap();
        let env = graph
            .push(
                Rate::Control,
                UgenOp::EnvGen {
                    shape: Arc::new(EnvShape::Perc {
                        attack: 0.005,
                        release: 0.02,
                        level: 1.0,
                        curve: EnvCurve::Numeric(-4.0),
                    }),
                    gate: None,
                    time_scale: None,
                    done_action: 2,
                },
            )
            .unwrap();
        let out = graph.push(Rate::Audio, UgenOp::Mul(osc, env)).unwrap();
        graph.outputs.push(out);

        let spec = ScProgramSpec {
            synth_def: Some(SynthDef {
                name: "ping".to_owned(),
                controls: Vec::new(),
                graph,
            }),
            ..ScProgramSpec::default()
        };
        let mut engine = ScVoiceEngine::new(&spec, 48_000.0);
        engine.trigger_note(69.0, 0.5, 4800, true);
        assert!(engine.is_busy());

        let mut l = [0.0f32; 128];
        let mut r = [0.0f32; 128];
        let mut peak = 0.0f32;
        for _ in 0..40 {
            l.fill(0.0);
            r.fill(0.0);
            engine.process_block(&mut l, &mut r);
            for &s in &l {
                peak = peak.max(s.abs());
            }
        }
        assert!(peak > 0.1, "expected audible ping, got peak={peak}");
        assert!(
            !engine.is_busy(),
            "expected doneAction: 2 to free voice after envelope ended"
        );
    }

    #[test]
    fn audio_bus_routes_synth_to_fx_node_in_order() {
        // Source node writes sine to audio bus 2.
        let mut src = SynthGraph::new();
        src.writes_explicit_bus = true;
        let f = src.push(Rate::Scalar, UgenOp::Const(220.0)).unwrap();
        let p = src.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap();
        let osc = src
            .push(Rate::Audio, UgenOp::SinOsc { freq: f, phase: p })
            .unwrap();
        let b2 = src.push(Rate::Scalar, UgenOp::Const(2.0)).unwrap();
        src.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: b2,
                channel: 0,
                input: osc,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        )
        .unwrap();

        // FX node reads bus 2, applies MoogFF + Comb, and writes to bus 0.
        let mut fx = SynthGraph::new();
        fx.writes_explicit_bus = true;
        let b2_fx = fx.push(Rate::Scalar, UgenOp::Const(2.0)).unwrap();
        let inp = fx
            .push(
                Rate::Audio,
                UgenOp::In {
                    bus: b2_fx,
                    channel: 0,
                    is_control: false,
                },
            )
            .unwrap();
        let cut = fx.push(Rate::Scalar, UgenOp::Const(1200.0)).unwrap();
        let res = fx.push(Rate::Scalar, UgenOp::Const(2.0)).unwrap();
        let filt = fx
            .push(
                Rate::Audio,
                UgenOp::MoogFF {
                    input: inp,
                    freq: cut,
                    gain: res,
                },
            )
            .unwrap();
        let b0 = fx.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap();
        fx.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: b0,
                channel: 0,
                input: filt,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        )
        .unwrap();

        let spec = ScProgramSpec {
            persistent_nodes: vec![
                PersistentNodeSpec {
                    name: None,
                    graph: src,
                    previous_graph: None,
                    filters: Vec::new(),
                    params: Vec::new(),
                    gain: 1.0,
                    fade_time_secs: 0.0,
                    order: 0,
                },
                PersistentNodeSpec {
                    name: None,
                    graph: fx,
                    previous_graph: None,
                    filters: Vec::new(),
                    params: Vec::new(),
                    gain: 1.0,
                    fade_time_secs: 0.0,
                    order: 10,
                },
            ],
            ..ScProgramSpec::default()
        };
        let mut engine = ScVoiceEngine::new(&spec, 48_000.0);
        let mut l = [0.0f32; 512];
        let mut r = [0.0f32; 512];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak > 0.1,
            "expected FX node audio from bus 2 -> bus 0, peak={peak}"
        );
    }

    #[test]
    fn playbuf_and_klank_and_demand_ugens_render_clean_audio() {
        // Test Buffer playback via PlayBuf + Klank modal bank + Demand(Dseq).
        let buf = ScBuffer::from_mono(
            48_000.0,
            (0..1024)
                .map(|i| (TAU * 440.0 * i as f64 / 48_000.0).sin() as f32)
                .collect(),
        );
        let mut graph = SynthGraph::new();
        let b0 = graph.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap();
        let one = graph.push(Rate::Scalar, UgenOp::Const(1.0)).unwrap();
        let zero = graph.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap();
        let pb = graph
            .push(
                Rate::Audio,
                UgenOp::PlayBuf {
                    bufnum: b0,
                    rate: one,
                    trig: zero,
                    start_pos: zero,
                    loop_flag: one,
                    done_action: 0,
                },
            )
            .unwrap();
        let kl = graph
            .push(
                Rate::Audio,
                UgenOp::Klank {
                    input: pb,
                    modes: vec![
                        KlankMode {
                            freq: 440.0,
                            amp: 0.5,
                            decay: 0.2,
                        },
                        KlankMode {
                            freq: 880.0,
                            amp: 0.25,
                            decay: 0.15,
                        },
                    ],
                    freq_scale: one,
                    decay_scale: one,
                },
            )
            .unwrap();
        graph.outputs.push(kl);

        let spec = ScProgramSpec {
            persistent_nodes: vec![PersistentNodeSpec {
                name: None,
                graph,
                previous_graph: None,
                filters: Vec::new(),
                params: Vec::new(),
                gain: 1.0,
                fade_time_secs: 0.0,
                order: 0,
            }],
            buffers: Arc::from(vec![buf]),
            ..ScProgramSpec::default()
        };
        let mut engine = ScVoiceEngine::new(&spec, 48_000.0);
        let mut l = [0.0f32; 512];
        let mut r = [0.0f32; 512];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05 && peak.is_finite(), "peak={peak}");
    }

    #[test]
    fn extreme_parameters_and_feedback_never_produce_nan_or_inf() {
        let hostile_cases = [
            // Block-eligible hostile oscillators, filters, shelves, shifters, math div-by-zero
            r#"
            {
                var a = Saw.ar(0) + Pulse.ar(-400, 5.0) + SinOscFB.ar(1e9, 100.0);
                var b = RLPF.ar(a, 0.0, 0.0) + RHPF.ar(a, -100.0, -2.0) + BPF.ar(a, 1e8, 1e-9);
                var c = MoogFF.ar(b, 0.0, 100.0) + MoogLadder.ar(b, 1e9, 10.0);
                var d = BLowShelf.ar(c, 0.0, 0.0, 90.0) + BHiShelf.ar(c, 1e9, -1.0, -90.0);
                var e = FreqShift.ar(d, 1e8) + FreeVerb.ar(d, 5.0, 5.0, -2.0);
                var f = (e / 0.0) + ((-1.0).sqrt) + (0.0.log);
                Pan2.ar(f, 99.0);
            }.play;
            "#,
            // Per-sample hostile feedback loop, CombL/Pluck zero-delay, and runaway LocalOut
            r#"
            {
                var fb = LocalIn.ar(2);
                var exc = WhiteNoise.ar(2.0) + (fb * 10.0);
                var pl = Pluck.ar(exc[0], Impulse.kr(20), 0.1, 0.0, 100.0, 2.0);
                var cb = CombL.ar(exc, 0.2, 0.0, -5.0);
                LocalOut.ar(cb + pl);
                cb * 4.0;
            }.play;
            "#,
        ];
        for (idx, src) in hostile_cases.iter().enumerate() {
            let compiled = crate::compile(src).expect("compile hostile dsp");
            for prog in &compiled.programs {
                let mut engine = ScVoiceEngine::new(prog, 48_000.0);
                let mut l = vec![0.0f32; 2048];
                let mut r = vec![0.0f32; 2048];
                engine.process_block(&mut l, &mut r);
                for (i, (&sl, &sr)) in l.iter().zip(r.iter()).enumerate() {
                    assert!(
                        sl.is_finite() && sr.is_finite() && sl.abs() <= 64.0 && sr.abs() <= 64.0,
                        "case {idx} sample {i} unstable: l={sl} r={sr}"
                    );
                }
            }
        }
    }

    #[test]
    fn named_control_pitch_shift_filters_and_demand_ugens_render_cleanly() {
        let src = r#"
        {
            var trig = Impulse.kr(8);
            var midi = Demand.kr(trig, 0, Dxrand([60, 63, 67, 70], inf))
                + Demand.kr(trig, 0, Diwhite(0, 12, inf));
            var ratio = Demand.kr(trig, 0, Dbrown(0.95, 1.55, 0.12, inf));
            var base = Saw.ar(midi.midicps) * 0.25;
            var chord = Mix.ar(SinOsc.ar(\chord.kr([220, 277.18, 329.63], 0.02)) * 0.08);
            var cut = NamedControl.kr(\cutoff, 1800, 0.05);
            var shaped = MidEQ.ar(BAllPass.ar(base + chord, cut, 0.7), 1200, 0.8, 3.0);
            var z = HPZ1.ar(LPZ1.ar(shaped)) + (HPZ2.ar(LPZ2.ar(shaped)) * 0.2);
            var integ = Integrator.ar(z * 0.05, 0.92);
            var sl = Slope.ar(SinOsc.kr(2)) * 0.0001;
            var shifted = PitchShift.ar(z + integ, 0.08, ratio);
            var xf = LinXFade2.ar(z, shifted, sl.clip(-1, 1), 0.8);
            var clipped = Clip.ar(Fold.ar(Wrap.ar(xf, -1.5, 1.5), -1.2, 1.2), -0.9, 0.9);
            Normalizer.ar(clipped, 0.5, 0.01) ! 2;
        }.play;
        "#;
        let compiled = crate::compile(src).expect("compile DSP graph");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.01 && peak <= 4.0,
            "graph must render clean bounded audio, peak={peak}"
        );
    }

    #[test]
    fn duty_tduty_demand_math_mouse_and_info_ugens_work() {
        let src = r#"
        {
            var durs = Dseq([0.05, 0.1], inf);
            var notes = (Dseq([0, 3, 7, 10], inf) + 60).midicps;
            var freq = Duty.kr(durs, 0, notes);
            var trig = TDuty.kr(durs, 0, 1);
            var env = Decay2.kr(trig, 0.005, 0.08);
            var cut = MouseX.kr(400, 3600, 1);
            var res = MouseY.kr(0.15, 0.6);
            var sr = SampleRate.ir;
            var sig = RLPF.ar(Saw.ar(freq), cut.min(sr * 0.4), res) * env * 0.3;
            Pan2.ar(sig, 0);
        }.play;
        "#;
        let compiled = crate::compile(src).expect("compile Duty/TDuty/Demand math/Mouse");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.02,
            "Duty/TDuty sctweet must render audible stereo audio, peak={peak}"
        );
    }

    #[test]
    fn buffer_inst_sine1_cheby_vosc_shaper_and_k2a_work() {
        let src = r#"
            ~bufs = Buffer.allocConsecutive(2, s, 512, 1);
            ~bufs[0].sine1([1, 0.5, 0.25]);
            ~bufs[1].sine1([0.2, 1.0, 0.6, 0.3]);
            ~sh = Buffer.alloc(s, 512);
            ~sh.cheby([1, 0.35, 0.25, 0.15]);
            {
                var t = Impulse.kr(6);
                var f = Demand.kr(t, 0, Dseq([55, 62, 67, 70], inf)).midicps;
                var exc = Decay2.ar(K2A.ar(t), 0.002, 0.04) * PinkNoise.ar(0.4);
                var res = Klank.ar(`[[1, 2.76, 5.4], [0.5, 0.3, 0.2], [0.6, 0.4, 0.2]], exc, f);
                var morph = VOsc.ar(SinOsc.kr(0.5).range(0, 0.99), f * 0.5) * 0.4;
                var shaped = Shaper.ar(~sh, (morph + (res * 0.25)).clip(-1, 1));
                Pan2.ar(shaped * 0.3, 0);
            }.play;
        "#;
        let compiled = crate::compile(src).expect("compile wavetable/shaper/K2A");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.02,
            "VOsc + Shaper + Klank + K2A must render audible audio, peak={peak}"
        );
    }

    #[test]
    fn recordbuf_bufdelays_triggers_trackers_and_distributions_work() {
        // 1. Live RecordBuf -> PlayBuf wet-only playback proves recording actually writes to buffer.
        let rec_src = r#"
            ~rec = Buffer.alloc(s, 4096, 1);
            {
                var src = SinOsc.ar(440) * 0.5;
                RecordBuf.ar(src, ~rec, loop: 1);
                var wet = PlayBuf.ar(1, ~rec, 0.5, loop: 1);
                Pan2.ar(wet, 0);
            }.play;
        "#;
        let rec_compiled = crate::compile(rec_src).expect("compile RecordBuf -> PlayBuf");
        let mut rec_engine = ScVoiceEngine::new(&rec_compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        rec_engine.process_block(&mut l, &mut r);
        let rec_peak = l[512..]
            .iter()
            .chain(r[512..].iter())
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            rec_peak.is_finite() && rec_peak > 0.1,
            "RecordBuf -> PlayBuf must play back recorded audio, peak={rec_peak}"
        );

        // 2. BufDelayL / BufCombL / BufAllpassL + Linen + PulseCount + TChoose + TWChoose + trackers
        let ugen_src = r#"
            ~b1 = Buffer.alloc(s, 44100, 1);
            {
                var trig = Impulse.kr(8);
                var div = PulseDivider.kr(trig, 2);
                var cnt = PulseCount.kr(div, Impulse.kr(1));
                var f1 = TChoose.kr(div, [220, 277.18, 329.63, 440]);
                var f2 = TWChoose.kr(div, [330, 440, 550], [0.6, 0.3, 0.1], 1);
                var env = Linen.kr(Schmidt.kr(SinOsc.kr(2), -0.2, 0.2), 0.01, 0.4, 0.08, 0);
                var osc = SinOsc.ar((f1 + f2) * 0.5 + (cnt * 10)) * env;
                var amp = Amplitude.kr(osc, 0.01, 0.08);
                var pk = Peak.kr(osc, div);
                var rmax = RunningMax.kr(osc, div);
                var rmin = RunningMin.kr(osc, div);
                var pf = PeakFollower.kr(osc, 0.99);
                var zc = ZeroCrossing.ar(osc).clip(100, 1000);
                var d = BufDelayL.ar(~b1, osc, 0.04);
                var c = BufCombL.ar(~b1, d, 0.015, 0.4);
                var a = BufAllpassL.ar(~b1, c, 0.02, 0.3);
                Pan2.ar((osc + (a * 0.3) + (SinOsc.ar(zc) * (amp + pk + pf + (rmax - rmin) * 0.05) * 0.05)).clip(-0.9, 0.9), 0);
            }.play;
        "#;
        let ugen_compiled = crate::compile(ugen_src).expect("compile UGens");
        let mut ugen_engine = ScVoiceEngine::new(&ugen_compiled.programs[0], 48_000.0);
        l.fill(0.0);
        r.fill(0.0);
        ugen_engine.process_block(&mut l, &mut r);
        let ugen_peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            ugen_peak.is_finite() && ugen_peak > 0.05,
            "UGens must render clean audible audio, peak={ugen_peak}"
        );

        // 3. Random distribution patterns + \lag + \timingOffset
        let pat_src = r#"
            SynthDef(\p, { |out=0, freq=440, amp=0.25, pan=0|
                var env = EnvGen.kr(Env.perc(0.005, 0.15), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, pan));
            }).add;
            Pbind(
                \instrument, \p,
                \midinote, Pmeanrand(55, 72, 16) + Plprand(0, 3, 16) - Phprand(0, 2, 16),
                \dur, 0.25,
                \lag, Pseq([0, 0.02], inf),
                \timingOffset, Pseq([0, 0.04], inf),
                \amp, Pbeta(0.12, 0.28, 2, 2, inf),
                \pan, Pcauchy(0, 0.2, inf).clip(-0.7, 0.7),
                \extra, Ppoisson(3, inf)
            ).play;
        "#;
        let pat_compiled = crate::compile(pat_src).expect("compile distribution patterns");
        let events = pat_compiled.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            events.len() >= 4,
            "Pbind must emit audible events, got {}",
            events.len()
        );
        assert!(
            events.iter().any(|ev| {
                if let rustel_core::Value::Object(map) = &ev.value
                    && let Some(rustel_core::Value::F64(g)) = map.get("gain")
                {
                    (0.11..=0.30).contains(g)
                } else {
                    false
                }
            }),
            "Pbeta amp must map cleanly into gain in [0.12, 0.28]"
        );
    }

    #[test]
    fn chaos_filters_physical_spatial_and_dict_lookup_work() {
        let ugen_src = r#"
            {
                var trig = CoinGate.kr(0.8, Impulse.kr(6));
                var step = Stepper.kr(trig, 0, 0, 5);
                var del = TDelay.kr(Changed.kr(step), 0.02);
                var ball = TBall.ar(K2A.ar(del), 0.3, 0.1, 0.01);
                var spr = Spring.ar(ball, 120, 0.08);
                var ch = (HenonL.ar(6000) + LorenzL.ar(6000) + LatoocarfianL.ar(6000) + FBSineL.ar(6000) + QuadL.ar(6000) + LinCongL.ar(6000) + Gendy1.ar(minfreq: 110, maxfreq: 220)) * 0.06;
                var lfo = LFTri.kr(1).range(0, 1);
                var cut = lfo.lincurve(0, 1, 300, 2600, 3);
                var osc = (LFPar.ar(220) + LFCub.ar(330) + DPW3Tri.ar(110) + DPW4Saw.ar(55)) * 0.15;
                var flt = SOS.ar(FOS.ar(TwoPole.ar(TwoZero.ar(OneZero.ar(osc + ch, 0.3), 1200, 0.4), 600, 0.7), 0.6, 0.2, 0.1), 0.6, 0.1, 0.1, 0.1, -0.05);
                var moog = MoogVCF.ar(flt + spr, cut, 0.5);
                var clean = Sanitize.ar(Median.ar(3, moog.clip2(0.8) + (moog.fold2(0.4) * 0.2)));
                var sp = SplayAz.ar(2, [clean, clean * lfo.scurve], 0.8, 0.6);
                Rotate2.ar(sp[0], sp[1], LFSaw.kr(0.25)) * (0.5 + (InRange.kr(lfo, 0.2, 0.8) * 0.2));
            }.play;
        "#;
        let compiled = crate::compile(ugen_src).expect("compile UGens");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        assert!(
            l.iter().chain(r.iter()).all(|s| s.is_finite()),
            "chaos/filter/physical graph must never emit NaN/Inf"
        );
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak > 0.02,
            "chaos/filter/spatial graph must render audible stereo audio, peak={peak}"
        );

        let dict_src = r#"
            ~cfg = (freq: 330, amp: 0.24, cut: 1500);
            ~cfg[\freq] = 440;
            ~cfg.amp = 0.28;
            SynthDef(\d, { |out=0, freq=220, amp=0.2, cut=1000|
                var env = EnvGen.kr(Env.perc(0.01, 0.3), doneAction: 2);
                Out.ar(out, RLPF.ar(Saw.ar(freq), cut, 0.3) * env * amp ! 2);
            }).add;
            Pbind(\instrument, \d, \freq, ~cfg[\freq], \cut, ~cfg.cut, \amp, ~cfg.amp, \dur, 0.25).play;
        "#;
        let dcomp = crate::compile(dict_src).expect("compile Event/Dictionary lookup & mutation");
        let haps = dcomp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        assert!(!haps.is_empty());
        let mut saw_440 = false;
        let mut saw_amp = false;
        for h in &haps {
            if let rustel_core::Value::Object(map) = &h.value {
                if let Some(rustel_core::Value::F64(n)) = map.get("note")
                    && (*n - 69.0).abs() < 0.05
                {
                    saw_440 = true;
                }
                if let Some(rustel_core::Value::F64(g)) = map.get("gain")
                    && (*g - 0.28).abs() < 0.02
                {
                    saw_amp = true;
                }
            }
        }
        assert!(
            saw_440 && saw_amp,
            "Event/Dictionary index & dot lookup + mutation must propagate into Pbind (saw_440={saw_440}, saw_amp={saw_amp})"
        );
    }

    #[test]
    fn beq_wavetables_granular_and_routine_synth_set_work() {
        let ugen_src = r#"
            ~wt = Buffer.allocConsecutive(4, s, 512, 1);
            ~wt[0].sine1([1, 0.5]);
            ~wt[1].sine1([1, 0.3, 0.5]);
            ~wt[2].sine1([1, 0.2, 0.4, 0.2]);
            ~wt[3].sine1([1, 0.6, 0.3, 0.1]);
            {
                var a = COsc.ar(~wt[0], 220, 0.7) * 0.2;
                var b = VOsc3.ar(SinOsc.kr(0.4).range(0, 2.9), 110, 110.5, 111.1) * 0.2;
                var c = OscN.ar(~wt[1], 330) * 0.15;
                var g1 = TGrains.ar(2, Impulse.ar(12), ~wt[0], 1, 0.005, 0.06, 0, 0.2);
                var g2 = Warp1.ar(1, ~wt[1], LFSaw.kr(0.5).range(0, 1), 1, 0.08) * 0.2;
                var mix = a + b + c + g1[0] + g2 + SoundIn.ar(0);
                var filt = BLowPass4.ar(BHiPass4.ar(BBandPass.ar(BBandStop.ar(BLowPass.ar(BHiPass.ar(mix, 80, 0.7), 4000, 0.7), 2000, 0.5), 600, 1.5), 60, 0.8), 3500, 0.8);
                var comp = CompanderD.ar(filt, 0.3, 1, 0.4, 0.01, 0.1);
                OffsetOut.ar(0, Pan2.ar(comp, 0));
            }.play;
        "#;
        let compiled = crate::compile(ugen_src).expect("compile UGens");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        assert!(l.iter().chain(r.iter()).all(|s| s.is_finite()));
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak > 0.01,
            "BEQ/COsc/VOsc3/TGrains/Warp1/CompanderD/OffsetOut must render audio, peak={peak}"
        );

        let rt_src = r#"
            SynthDef(\rt, { |out=0, freq=220, amp=0.25, gate=1|
                var env = EnvGen.kr(Env.adsr(0.01, 0.1, 0.7, 0.15), gate, doneAction: 2);
                Out.ar(out, SinOsc.ar(freq) * env * amp ! 2);
            }).add;
            Routine({
                var x = Synth(\rt, [\freq, 220]);
                0.4.wait;
                x.set(\freq, 330);
                0.4.wait;
                x.release;
            }).play;
        "#;
        let rt_comp =
            crate::compile(rt_src).expect("compile Routine with var Synth + set + release");
        let haps = rt_comp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 2,
            "Routine with Synth + set must emit both pitched segments, got {}",
            haps.len()
        );
    }

    #[test]
    fn official_sclang_syntax_mix_arfill_pitch_destructure_and_paddp_work() {
        let src = r#"
            ~scale = FloatArray[0, 2, 3, 5, 7, 9, 10];
            ~name = nil;
            SynthDef(~name ? \modal_pad, { |out = 0, amp = 0.2|
                var src = SinOsc.ar(220) * 0.4;
                # freq, hasFreq = Pitch.kr(src);
                var harm = Mix.arFill(4, { |i|
                    SinOsc.ar((freq * (i + 1)).clip(60, 4000)) * (0.25 / (i + 1))
                });
                var folded = (harm * 1.6).fold(-0.6, 0.6).postln;
                var env = EnvGen.kr(Env.newClear(2));
                Out.ar(out, Pan2.ar((folded + (src * hasFreq)).trunc(0.01) * amp + (env * 0.001), 0));
            }).play;
        "#;
        let compiled = crate::compile(src).expect("compile official sclang idioms");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        assert!(l.iter().chain(r.iter()).all(|s| s.is_finite()));
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak > 0.02,
            "SynthDef.play + Mix.arFill + Pitch destructure must render audio, peak={peak}"
        );

        let pat_src = r#"
            SynthDef("p" ++ 1.asString, { |out = 0, freq = 440, amp = 0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(out, SinOsc.ar(freq) * env * amp ! 2);
            }).add;
            Paddp(\mtranspose, Pseq([0, 2], inf), Pbind(
                \instrument, \p1,
                \degree, Pseq([0, 2, \, 4], inf),
                \dur, Pfunc #{ 0.25 }
            )).play;
        "#;
        let pcomp = crate::compile(pat_src).expect("compile Paddp + Pfunc #{} + empty symbol rest");
        let haps = pcomp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 4,
            "Paddp + Pfunc #{{}} must emit events, got {}",
            haps.len()
        );
    }

    #[test]
    fn detectsilence_freeself_degreetokey_pfunc_rand2_and_tuple_pbind_work() {
        let src = r#"
            ~scale = Buffer.loadCollection(s, [0, 2, 3, 5, 7, 9, 10]);
            {
                var deg = LFTri.kr(1).range(0, 14);
                var note = DegreeToKey.kr(~scale, deg, 12) + 48;
                var sig = SinOsc.ar([note.midicps, (note + 7).midicps]).mean * 0.3;
                var env = EnvGen.kr(Env.perc(0.005, 0.25));
                var out = sig * env;
                DetectSilence.ar(out, 0.001, 0.05, doneAction: 2);
                FreeSelfWhenDone.kr(env);
                Out.ar(0, Pan2.ar(out, 0));
            }.play;
        "#;
        let compiled = crate::compile(src).expect("compile DegreeToKey + DetectSilence + .mean");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.05,
            "DegreeToKey + DetectSilence + .mean must render clean audio, peak={peak}"
        );

        // Verify dynamic Pfunc #{ 0.6.rand2 } emits distinct pan values across events, AND [\freq, \dur] tuple Pbind works!
        let pat_src = r#"
            SynthDef(\t, { |out = 0, freq = 440, amp = 0.2, pan = 0|
                var env = EnvGen.kr(Env.perc(0.005, 0.15), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, pan));
            }).add;
            Pbind(
                \instrument, \t,
                [\freq, \dur], Pseq([[220, 0.25], [\, 0.25], [330, 0.25], [440, 0.25]], inf),
                \pan, Pfunc #{ 0.6.rand2 }
            ).play;
        "#;
        let pcomp = crate::compile(pat_src).expect("compile tuple Pbind + dynamic rand2");
        let haps = pcomp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        let mut pans = Vec::new();
        for h in &haps {
            if let rustel_core::Value::Object(map) = &h.value
                && let Some(rustel_core::Value::F64(p)) = map.get("_sc_pan")
            {
                pans.push(*p);
            }
        }
        assert!(
            pans.len() >= 4 && pans.windows(2).any(|w| (w[0] - w[1]).abs() > 1e-4),
            "Pfunc #{{ 0.6.rand2 }} must produce distinct random pans per event: {pans:?}"
        );
    }

    #[test]
    fn proxyspace_assign_ramp_math_calls_and_nested_event_pseq_work() {
        let src = r#"
            p = ProxySpace.push(s.boot);
            ~out.play;
            ~out.fadeTime = 2;
            ~out = {
                var b1 = 2 * 0.98 * cos(0.09);
                var b2 = 0.98.squared.neg;
                var exc = Impulse.ar(3);
                var sig = SOS.ar(exc, 1.0, 0.0, 0.0, b1, b2);
                var wet = Ramp.kr(0.5, 0.05);
                var chain = FFT(LocalBuf(512), sig);
                var back = IFFT(PV_MagAbove(chain, 0.1));
                var r = linrand(0.1) + bilinrand(0.05) + sum3rand(0.05);
                Pan2.ar((back * (0.2 + wet) + (SinOsc.ar(220 + (r * 40)) * 0.15)).clip(-0.8, 0.8), 0);
            };
        "#;
        let compiled = crate::compile(src).expect("compile ProxySpace assign + Ramp + cos + FFT");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.05,
            "ProxySpace assign + Ramp + cos + FFT/IFFT must render audio, peak={peak}"
        );

        let pat_src = r#"
            SynthDef(\n, { |out=0, freq=220, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.15), doneAction: 2);
                Out.ar(out, SinOsc.ar(freq) * env * amp ! 2);
            }).add;
            ~a = Pbind(\instrument, \n, \degree, Pseq([0, 2, 4], inf), \dur, 0.25);
            ~tune = Pseq([Paddp(\mtranspose, Pseq([0, 2], inf), Ppar([~a, ~a]))], 2);
            ~tune.play;
        "#;
        let pcomp = crate::compile(pat_src).expect("compile nested Pseq([Paddp(..., Ppar(...))])");
        let haps = pcomp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 3,
            "Nested Pseq/Paddp/Ppar variable must emit events, got {}",
            haps.len()
        );
    }

    #[test]
    fn pfx_klank_ref_var_and_signal_clump_work() {
        let src = r#"
            {
                var p = 8;
                var spec = `[
                    Array.fill(p, { 180 + 1800.0.linrand }),
                    Array.fill(p, { 0.4 + 0.3.bilinrand }),
                    Array.fill(p, { 0.3 + 1.2.rand })
                ];
                var body = Klank.ar(spec, Impulse.ar(2) * 0.25);
                var chs = [SinOsc.ar(220), SinOsc.ar(330), SinOsc.ar(440), SinOsc.ar(550)].reverse.rotate(1).clump(2);
                var mix = Mix(chs) * 0.1;
                (body * 0.25) + mix;
            }.play;
        "#;
        let compiled = crate::compile(src).expect("compile Klank var Ref + signal clump/reverse");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.03,
            "Klank Ref variable + signal clump must render audio, peak={peak}"
        );

        let pfx_src = r#"
            SynthDef(\src, { |out=0, freq=220, amp=0.25|
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, 0));
            }).add;
            SynthDef(\verb, { |out=0|
                var sig = In.ar(out, 2);
                ReplaceOut.ar(out, FreeVerb2.ar(sig[0], sig[1], 0.4, 0.7, 0.4));
            }).add;
            Pfx(Pbind(\instrument, \src, \degree, Pseq([0, 2, 4, 7], inf), \dur, 0.25), \verb).play;
        "#;
        let pfx_comp = crate::compile(pfx_src).expect("compile Pfx with ReplaceOut tail FX");
        assert!(
            pfx_comp
                .programs
                .iter()
                .any(|p| !p.persistent_nodes.is_empty()),
            "Pfx must attach its tail FX SynthDef as a persistent node"
        );
    }

    #[test]
    fn fir_dynamic_noise_grainfm_demand_pdefn_and_psym_work() {
        let ugen_src = r#"
            {
                var trig = Impulse.kr(8);
                var note = Demand.kr(
                    trig,
                    0,
                    Dswitch([Dser([60, 63, 67], 6), Dstutter(2, Dwrand([62, 65, 70], [0.5, 0.3, 0.2], inf)), Dibrown(55, 72, 2, inf)], Dseq([0, 1, 2], inf))
                ).poll;
                var gate = SetResetFF.kr(Impulse.kr(4), Impulse.kr(2));
                var dt = Timer.kr(trig);
                var modf = LFDNoise3.kr(2.5).exprange(120, 480) + (LFDNoise0.kr(4) * 10) + (LFDNoise1.kr(3) * 10);
                var grain = GrainFM.ar(1, Impulse.ar(14), 0.08, Lag2UD.kr(note.midicps, 0.02, 0.08), modf, 2.5);
                var filt = BPZ2.ar(grain) + (BRZ2.ar(grain) * 0.4) + (Delay1.ar(grain) * 0.1) + (Delay2.ar(grain) * 0.1);
                var crushed = MantissaMask.ar(filt, 6) * (0.4 + (gate * 0.2)) + (Hasher.kr(dt) * 0.02 * LFClipNoise.kr(6));
                var smooth = VarLag.kr(0.35, 0.05);
                (crushed * smooth) ! 2;
            }.play;
        "#;
        let compiled = crate::compile(ugen_src).expect("compile UGens");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.02,
            "UGens (BPZ2/BRZ2/GrainFM/LFDNoise/Demand/Hasher/MantissaMask/SetResetFF/Timer) must render audio, peak={peak}"
        );

        let pat_src = r#"
            SynthDef(\bell, { |out=0, freq=220, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            Pdefn(\notes, Pwrap(Pseries(0, 3, inf), 0, 12));
            Pdef(\a, Pbind(\instrument, \bell, \degree, Pdefn(\notes), \dur, 0.25, \amp, 0.2));
            Pdef(\b, Pstretch(0.5, PfadeIn(Pbind(\instrument, \bell, \degree, Pdiff(Pseq([0, 2, 5, 9, 12], inf)), \dur, 0.5, \amp, 0.25), 1.0)));
            Psym(Pseq([\a, \b], inf)).play;
        "#;
        let pat_comp =
            crate::compile(pat_src).expect("compile Pdefn/Pwrap/Pdiff/Pstretch/PfadeIn/Psym");
        let haps = pat_comp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 6,
            "Psym + Pdefn + Pstretch + PfadeIn + Pdiff must emit events, got {}",
            haps.len()
        );

        let clk_src = r#"
            SynthDef(\ping, { |out=0, freq=440, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.15), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            r = Routine({
                4.do({ |i|
                    (instrument: \ping, degree: i * 2, dur: 0.25).play;
                    0.25.wait;
                });
            });
            SystemClock.play(r);
        "#;
        let clk_comp = crate::compile(clk_src).expect("compile SystemClock.play(r)");
        assert!(
            clk_comp.has_pattern,
            "SystemClock.play(r) must produce playable pattern"
        );
    }

    #[test]
    fn list_comp_partial_app_hilbert_gendy_and_pattern_ops_work() {
        let ugen_src = r#"
            {
                var pairs = {: a * 100 + b * 50 + 200, a <- (0..2), b <- (0..1), :: a + b > 0 }.all;
                var freqs = [60, 64, 67].collect(_.midicps);
                var sturm = "0".rewriteString([], 4).collectAs(_.digit, Array);
                var quad = Hilbert.ar(SinOsc.ar(freqs[0]) * 0.25);
                var g2 = Gendy2.ar(1, 1, 1, 1, 180, 260) * 0.08;
                var g3 = Gendy3.ar(1, 1, 1, 1, 110, 140) * 0.08;
                var tone = SinOsc.ar(pairs[0]) * (0.05 + (sturm[0] * 0.05));
                [quad[0] + g2 + tone, quad[1] + g3 + tone]
            }.play;
        "#;
        let compiled = crate::compile(ugen_src).expect("compile list comp + Hilbert + Gendy2/3");
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 4096];
        let mut r = vec![0.0f32; 4096];
        engine.process_block(&mut l, &mut r);
        let peak_l = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let peak_r = r.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak_l.is_finite() && peak_r.is_finite() && peak_l > 0.05 && peak_r > 0.05,
            "Hilbert stereo quadrature + Gendy2/3 + list comp must render stereo audio, L={peak_l} R={peak_r}"
        );

        let pat_src = r#"
            var freqs = [60, 64, 67].collect(_.midicps);
            var grid = {: a + b, a <- (0..2), b <- (0..1) }.all;
            ("q=" ++ freqs.size ++ "," ++ grid.size).postln;
            SynthDef(\sine, { |out=0, freq=220, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.18), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            Plambda(Pbind(
                \instrument, \sine,
                \degree, Plet(\d, Pdrop(1, Pfinval(6, Pbinop('+', Pseq([0, 2, 4, 7, 9, 11, 12], inf), Punop(\abs, Pseq([-1, 0, 1], inf)))))),
                \amp, Pget(\d, 0) * 0.01 + 0.15,
                \dur, 0.25
            )).play;
        "#;
        let pat_comp = crate::compile(pat_src).expect("compile patterns & top-level list comp");
        assert!(
            pat_comp.post_lines.iter().any(|l| l == "q=3,6"),
            "expected partial app + list comp sizes q=3,6, got {:?}",
            pat_comp.post_lines
        );
        let haps = pat_comp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 4,
            "Plambda/Plet/Pget/Pdrop/Pfinval/Pbinop/Punop must emit events, got {}",
            haps.len()
        );
    }

    #[test]
    fn routine_run_task_start_rescheduling_sched_and_list_add_work() {
        let src = r#"
            Routine.run {
                var grp = Group.new;
                var notes = [60, 63, 67, 70];
                var step = 0;
                SynthDef(\kick, { |out=0, freq=60, amp=0.3|
                    var env = EnvGen.kr(Env.perc(0.002, 0.16), doneAction: 2);
                    Out.ar(out, Pan2.ar(SinOsc.ar(freq * (1 + (env * 2))) * env * amp, 0));
                }).add;
                SynthDef(\lead, { |out=0, freq=220, amp=0.22|
                    var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                    Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, 0));
                }).add;
                SystemClock.sched(0.0, {
                    notes.put(0, 62);
                    if(step % 2 == 0) {
                        Synth.head(grp, \kick, [\freq, 55, \amp, 0.35]);
                    };
                    Synth.tail(grp, \lead, [\freq, notes.at(step % 4).midicps, \amp, 0.22]);
                    step = step + 1;
                    0.5
                });
            };
        "#;
        let compiled = crate::compile(src).expect("compile Routine.run + rescheduling sched");
        assert!(compiled.has_pattern);
        let haps = compiled.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(2, 1),
        );
        assert!(
            haps.len() >= 8,
            "rescheduling SystemClock.sched must emit multiple timed events, got {}",
            haps.len()
        );

        let task_src = r#"
            SynthDef(\ping, { |out=0, freq=440, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.15), doneAction: 2);
                Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, 0));
            }).add;
            ~sins = List.new;
            [220, 330].do { |f| ~sins.add(Synth(\ping, [\freq, f, \amp, 0.15])) };
            ~player = Task({
                4.do { |i|
                    Synth(\ping, [\freq, (60 + (i * 2)).midicps, \amp, 0.2]);
                    0.25.wait;
                };
            });
            ~player.start;
        "#;
        let tcomp = crate::compile(task_src).expect("compile Task.start + List.add(Synth)");
        assert!(tcomp.has_pattern);
    }

    #[test]
    fn logical_bitwise_chars_accidentals_dict_literals_and_isprime_work() {
        let src = r#"
            var chords = IdentityDictionary[
                'major' -> #[0, 2, 4],
                'minor' -> #[0, 2b, 4],
                'aug' -> #[0, 2, 4s]
            ];
            var primes = IdentitySet.new;
            (2..15).do { |i|
                if(i.isPrime && (i > 3)) { primes.add(i) };
            };
            var ok = ($g == "g") && ((6 & 3) == 2) && ((1 << 3) == 8) && (false || true);
            ("s=" ++ primes.size ++ "," ++ ok ++ "," ++ chords[\minor][1]).postln;
            SynthDef(\keys, { |out=0, freq=220, amp=0.2|
                var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
                Out.ar(out, Pan2.ar(Saw.ar(freq) * env * amp, 0));
            }).add;
            Pbind(
                \instrument, \keys,
                \scale, Scale.major,
                \octave, 4,
                \degree, Pseq(chords[\minor] ++ [4s], inf),
                \amp, Pfunc { |ev| if((ev[\degree] > 0) && (ev[\degree] < 4), 0.25, 0.15) },
                \dur, 0.25
            ).play;
        "#;
        let compiled = crate::compile(src).expect("compile logical/bitwise/chars/accidentals/dict");
        assert!(compiled.has_pattern);
        assert!(
            compiled.post_lines.iter().any(|l| l == "s=4,true,1.9"),
            "expected s=4,true,1.9 from isPrime/&&/char/2b, got {:?}",
            compiled.post_lines
        );
        let haps = compiled.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        let notes: Vec<i32> = haps
            .iter()
            .filter_map(|h| match &h.value {
                rustel_core::Value::Object(m) => match m.get("note") {
                    Some(rustel_core::Value::F64(n)) => Some(n.round() as i32),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        // C major octave 4: 0=48(C3), 2b=51(Eb3), 4=55(G3), 4s=56(G#3)
        assert_eq!(
            &notes[..4],
            &[48, 51, 55, 56],
            "expected exact SC accidental pitches [C=48, Eb=51, G=55, G#=56], got {notes:?}"
        );
    }

    #[test]
    fn infix_selectors_varargs_proxyspace_kr_and_scd_reference_work() {
        assert!(
            crate::reference::SCORE_ENTRY_REFERENCES[0]
                .synonyms
                .contains(&"scd"),
            "SCORE_ENTRY_REFERENCES must advertise 'scd' synonym"
        );
        let src = r#"
            var g = 24 gcd: 18;
            var d = 24 div: 5;
            var l = 6 lcm: 8;
            var m = 12 max: 20 min: 15;
            var ok = (g > 2) and: { l == 24 };
            var fn = { arg ...args; args };
            ("t=" ++ g ++ "," ++ d ++ "," ++ l ++ "," ++ m ++ "," ++ ok).postln;
            p = ProxySpace.push(s.boot);
            ~mod = { LFSaw.kr(2).range(0.2, 0.8) };
            ~out = { SinOsc.ar(220).dup * ~mod.kr(2) * 0.2 };
            ~out.play;
        "#;
        let compiled =
            crate::compile(src).expect("compile infix selectors, varargs, ProxySpace .kr");
        assert!(compiled.has_pattern);
        assert!(
            compiled.post_lines.iter().any(|l| l == "t=6,4,24,15,true"),
            "expected t=6,4,24,15,true from infix gcd:/div:/lcm:/max:/min:/and:, got {:?}",
            compiled.post_lines
        );
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 2048];
        let mut r = vec![0.0f32; 2048];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.05,
            "ProxySpace ~mod.kr(2) patch must render audio, peak={peak}"
        );
    }

    #[test]
    fn adverb_ops_and_ampcomp_work() {
        let src = r#"
            var tbl = [1, 2] +.t [10, 20];
            var flat = [1, 2] *.x [10, 100];
            ("u=" ++ tbl.size ++ "," ++ flat.sum).postln;
            {
                var freq = 220;
                var amp = AmpComp.kr(freq) * 0.25 + (AmpCompA.kr(freq) * 0.05);
                var sig = Pulse.ar(freq * [0.5, 1] +.t [-0.5, 0.5], 0.4).sum * amp;
                sig ! 2
            }.play;
        "#;
        let compiled = crate::compile(src).expect("compile +.t/*.x adverbs + AmpComp/AmpCompA");
        assert!(
            compiled.post_lines.iter().any(|l| l == "u=2,330"),
            "expected u=2,330 from +.t and *.x, got {:?}",
            compiled.post_lines
        );
        let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 2048];
        let mut r = vec![0.0f32; 2048];
        engine.process_block(&mut l, &mut r);
        let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak.is_finite() && peak > 0.05,
            "AmpComp + Pulse +.t matrix must render audio, peak={peak}"
        );
    }

    #[test]
    fn env_release_loop_variants_and_gate_retrigger_work() {
        let sr = 48_000.0;
        let eval_synth = |src: &str, hold_samples: usize, rel_samples: usize| -> (Vec<f64>, bool) {
            let compiled = crate::compile_inline_synthdefs(src).expect("compile env synth");
            let def = compiled.programs[0].synth_def.as_ref().expect("synthdef");
            let mut g = DspGraph::new(def.graph.clone(), sr);
            let mut buses = BusMatrix::default();
            let mut out = Vec::with_capacity(hold_samples + rel_samples);
            for _ in 0..hold_samples {
                buses.begin_sample();
                let [l, _] = g.tick_with_context(440.0, 1.0, 1.0, [0.0, 0.0], &mut buses, &mut []);
                out.push(l + buses.read_audio(0, 0));
            }
            for _ in 0..rel_samples {
                buses.begin_sample();
                let [l, _] = g.tick_with_context(440.0, 0.0, 1.0, [0.0, 0.0], &mut buses, &mut []);
                out.push(l + buses.read_audio(0, 0));
            }
            (out, g.is_done())
        };

        let (rel_out, rel_done) = eval_synth(
            r#"
            SynthDef(\envRel, { |gate = 1|
                var e = EnvGen.kr(Env([0, 1, 0.6, 0], [0.005, 0.02, 0.02], \lin, releaseNode: 2), gate, doneAction: 2);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.15 * sr) as usize,
            (0.05 * sr) as usize,
        );
        let mid_val = rel_out[(0.10 * sr) as usize];
        let end_val = *rel_out.last().unwrap();
        assert!(
            (mid_val - 0.6).abs() < 0.05,
            "Env(..., releaseNode: 2) must sustain at 0.6 while gate=1, got {mid_val}"
        );
        assert!(
            end_val.abs() < 0.02 && rel_done,
            "Env(..., releaseNode: 2) must release to 0 and fire doneAction:2, end={end_val} done={rel_done}"
        );

        let (perc_out, perc_done) = eval_synth(
            r#"
            SynthDef(\envPerc, {
                var e = EnvGen.kr(Env.perc(0.005, 0.03, 0.25, -4), doneAction: 2);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.06 * sr) as usize,
            0,
        );
        let perc_peak = perc_out.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(
            (perc_peak - 0.25).abs() < 0.03 && perc_done,
            "Env.perc level=0.25 must peak near 0.25, got peak={perc_peak} done={perc_done}"
        );

        let (adsr_out, adsr_done) = eval_synth(
            r#"
            SynthDef(\envAdsr, { |gate = 1|
                var e = EnvGen.kr(Env.adsr(0.005, 0.02, 0.5, 0.02, peakLevel: 0.4, curve: \lin), gate, doneAction: 2);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.08 * sr) as usize,
            (0.05 * sr) as usize,
        );
        let adsr_peak = adsr_out.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        let adsr_sus = adsr_out[(0.06 * sr) as usize];
        assert!(
            (adsr_peak - 0.4).abs() < 0.04 && (adsr_sus - 0.2).abs() < 0.03 && adsr_done,
            "Env.adsr peakLevel=0.4 sustain=0.5 must peak ~0.4 and sustain ~0.2, peak={adsr_peak} sus={adsr_sus} done={adsr_done}"
        );

        let (dadsr_out, dadsr_done) = eval_synth(
            r#"
            SynthDef(\envDadsr, { |gate = 1|
                var e = EnvGen.kr(Env.dadsr(0.04, 0.005, 0.01, 0.5, 0.02), gate, doneAction: 2);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.10 * sr) as usize,
            (0.05 * sr) as usize,
        );
        let pre_delay = dadsr_out[(0.02 * sr) as usize];
        let post_delay = dadsr_out[(0.08 * sr) as usize];
        assert!(
            pre_delay.abs() < 0.01 && (post_delay - 0.5).abs() < 0.05 && dadsr_done,
            "Env.dadsr must wait 40ms then sustain at 0.5, pre={pre_delay} post={post_delay} done={dadsr_done}"
        );

        let (cut_out, cut_done) = eval_synth(
            r#"
            SynthDef(\envCut, { |gate = 1|
                var e = EnvGen.kr(Env.cutoff(0.02, 0.8), gate, doneAction: 2);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.05 * sr) as usize,
            (0.05 * sr) as usize,
        );
        let cut_hold = cut_out[(0.02 * sr) as usize];
        let cut_end = *cut_out.last().unwrap();
        assert!(
            (cut_hold - 0.8).abs() < 0.03 && cut_end.abs() < 0.02 && cut_done,
            "Env.cutoff must hold at 0.8 then release to 0, hold={cut_hold} end={cut_end} done={cut_done}"
        );

        let (circ_out, circ_done) = eval_synth(
            r#"
            SynthDef(\envCirc, { |gate = 1|
                var e = EnvGen.kr(Env.circle([0, 1, 0], [0.01, 0.01, 0.01]), gate);
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.20 * sr) as usize,
            0,
        );
        let late_peak = circ_out[(0.12 * sr) as usize..]
            .iter()
            .fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(
            late_peak > 0.7 && !circ_done,
            "Env.circle must keep looping past 120ms, late_peak={late_peak} done={circ_done}"
        );

        let (retrig_out, _) = eval_synth(
            r#"
            SynthDef(\envRetrig, {
                var e = EnvGen.kr(Env.perc(0.002, 0.012, 1.0, \lin), gate: Impulse.kr(20));
                Out.ar(0, DC.ar(1) * e);
            }).add;
            "#,
            (0.18 * sr) as usize,
            0,
        );
        let pulse1 = retrig_out[..(0.03 * sr) as usize]
            .iter()
            .fold(0.0f64, |m, &s| m.max(s.abs()));
        let quiet_gap = retrig_out[(0.035 * sr) as usize];
        let pulse3 = retrig_out[(0.095 * sr) as usize..(0.13 * sr) as usize]
            .iter()
            .fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(
            pulse1 > 0.6 && quiet_gap < 0.05 && pulse3 > 0.6,
            "EnvGen(Env.perc, Impulse.kr) must retrigger on every pulse, p1={pulse1} gap={quiet_gap} p3={pulse3}"
        );

        let (xyc_out, xyc_done) = eval_synth(
            r#"
            SynthDef(\envXyc, {
                var a = EnvGen.kr(Env.xyc([[0, 0], [0.01, 0.8], [0.02, 0]]), doneAction: 2);
                var b = Env.pairs([[0, 0], [0.01, 0.2], [0.02, 0]], \lin).kr;
                var c = Env.perc(0.005, 0.015).range(0.1, 0.5).kr;
                Out.ar(0, DC.ar(1) * (a + b + c));
            }).add;
            "#,
            (0.05 * sr) as usize,
            0,
        );
        let xyc_peak = xyc_out.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        assert!(
            xyc_peak > 1.0 && xyc_done,
            "Env.xyc + Env.pairs + Env.range must compile and evaluate cleanly, peak={xyc_peak} done={xyc_done}"
        );

        let (dyn_out, _) = eval_synth(
            r#"
            SynthDef(\envDynRange, { |cut = 1000|
                var e = Env.perc(0.005, 0.02).range(cut * 0.5, cut * 1.5).kr;
                Out.ar(0, DC.ar(1) * e * 0.001);
            }).add;
            "#,
            (0.04 * sr) as usize,
            0,
        );
        let dyn_peak = dyn_out.iter().fold(0.0f64, |m, &s| m.max(s.abs()));
        let dyn_end = *dyn_out.last().unwrap();
        assert!(
            (dyn_peak - 1.5).abs() < 0.1 && (dyn_end - 0.5).abs() < 0.05,
            "Env.range with dynamic SynthDef param must span [0.5, 1.5], peak={dyn_peak} end={dyn_end}"
        );
    }

    #[test]
    fn ndef_kr_ar_cross_mod_pcollect_pselect_and_stream_bounds_work() {
        let kr_src = r#"
            Ndef(\lfo, { DC.kr(440) });
            Ndef(\osc, { SinOsc.ar(Ndef.kr(\lfo)) * 0.4 ! 2 }).play;
        "#;
        let kr_comp = crate::compile(kr_src).expect("compile Ndef.kr cross-mod");
        let mut kr_eng = ScVoiceEngine::new(&kr_comp.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 4800];
        let mut r = vec![0.0f32; 4800];
        kr_eng.process_block(&mut l, &mut r);
        let mut zc = 0usize;
        for w in l.windows(2) {
            if w[0] <= 0.0 && w[1] > 0.0 {
                zc += 1;
            }
        }
        assert!(
            (38..=50).contains(&zc),
            "Ndef.kr(\\lfo) = 440Hz must drive SinOsc at ~44 cycles in 100ms, got zc={zc}"
        );

        let ar_src = r#"
            Ndef(\mod, { SinOsc.ar(200) * 150 });
            Ndef(\car, { SinOsc.ar(440 + Ndef(\mod).ar) * 0.4 ! 2 }).play;
        "#;
        let ar_comp = crate::compile(ar_src).expect("compile Ndef(\\mod).ar FM cross-mod");
        let mut ar_eng = ScVoiceEngine::new(&ar_comp.programs[0], 48_000.0);
        let mut al = vec![0.0f32; 4800];
        let mut ar = vec![0.0f32; 4800];
        ar_eng.process_block(&mut al, &mut ar);
        let ar_peak = al.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            ar_peak > 0.3 && al.iter().all(|s| s.is_finite()),
            "Ndef(\\mod).ar audio-rate FM must render cleanly, peak={ar_peak}"
        );

        let pat_src = r#"
            SynthDef(\t, { |freq=440, amp=0.2| Out.ar(0, SinOsc.ar(freq) * Env.perc(0.002, 0.05).ar(2) * amp ! 2); }).add;
            Pbind(
                \instrument, \t,
                \midinote, Pcollect({ |x| x + 12 }, Pselect({ |x| x > 48 }, Preject({ |x| x == 52 }, Pseq([48, 50, 52, 55], inf)))),
                \dur, 0.25
            ).play;
        "#;
        let pat_comp = crate::compile(pat_src).expect("compile Pcollect/Pselect/Preject classes");
        let haps = pat_comp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        let notes: Vec<i64> = haps
            .iter()
            .filter_map(|h| {
                h.value
                    .as_object()
                    .and_then(|m| m.get("note"))
                    .and_then(|v| v.as_f64())
                    .map(|n| n.round() as i64)
            })
            .collect();
        assert_eq!(
            &notes[..4],
            &[62, 67, 62, 67],
            "Pcollect(+12, Pselect(>48, Preject(==52, [48,50,52,55]))) must yield [62, 67, 62, 67], got {notes:?}"
        );

        let dyn_src = r#"
            SynthDef(\t, { |freq=440, amp=0.2| Out.ar(0, SinOsc.ar(freq) * Env.perc(0.002, 0.05).ar(2) * amp ! 2); }).add;
            Pbind(
                \instrument, \t,
                \midinote, Pstutter(Pseq([1, 3], inf), Pseq([60, 67], inf)),
                \freq_check, Pwhite(Pseq([200, 800], inf), Pseq([220, 820], inf), inf),
                \dur, 0.25
            ).play;
        "#;
        let dyn_comp = crate::compile(dyn_src).expect("compile Pstutter & Pwhite dynamic streams");
        let dh = dyn_comp.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        let dnotes: Vec<i64> = dh
            .iter()
            .filter_map(|h| {
                h.value
                    .as_object()
                    .and_then(|m| m.get("note"))
                    .and_then(|v| v.as_f64())
                    .map(|n| n.round() as i64)
            })
            .collect();
        assert_eq!(
            &dnotes[..4],
            &[60, 67, 67, 67],
            "Pstutter(Pseq([1,3]), Pseq([60,67])) must yield [60, 67, 67, 67], got {dnotes:?}"
        );
    }

    #[test]
    fn ringz_formlet_and_klank_match_sc3_resonator_gain() {
        let measure_rms_db = |src: &str| -> f64 {
            let comp = crate::compile(src).expect("compile resonator");
            let mut eng = ScVoiceEngine::new(&comp.programs[0], 48_000.0);
            let mut l = vec![0.0f32; 48_000];
            let mut r = vec![0.0f32; 48_000];
            eng.process_block(&mut l, &mut r);
            let rms =
                (l.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / l.len() as f64).sqrt();
            20.0 * rms.max(1e-6).log10()
        };

        let ringz_db = measure_rms_db("{ Ringz.ar(Impulse.ar(4), 880, 0.25) * 0.15 ! 2 }.play;");
        assert!(
            (-32.0..=-26.0).contains(&ringz_db),
            "Ringz RMS must match SC3 (~-29.1 dB), got {ringz_db:.2} dB"
        );

        let formlet_db =
            measure_rms_db("{ Formlet.ar(Impulse.ar(4), 800, 0.01, 0.1) * 0.15 ! 2 }.play;");
        assert!(
            (-45.0..=-38.0).contains(&formlet_db),
            "Formlet RMS must match SC3 (~-42.2 dB steady-state), got {formlet_db:.2} dB"
        );

        let klank_db = measure_rms_db(
            "{ Klank.ar(`[[400, 800, 1200], [0.4, 0.3, 0.2], [0.3, 0.2, 0.15]], Impulse.ar(2)) * 0.1 ! 2 }.play;",
        );
        assert!(
            (-52.0..=-45.0).contains(&klank_db),
            "Klank RMS must match SC3 (~-48.8 dB), got {klank_db:.2} dB"
        );
    }

    #[test]
    fn mix_new_stereo_and_routine_sendbundle_snew_work() {
        let mix_src = r#"
            {
                var a = SinOsc.ar(220) * 0.2;
                var b = SinOsc.ar(330) * 0.2;
                var mono = Mix.new([a, b]);
                var stereo = Mix.new([[mono, DC.ar(0)], [DC.ar(0), b]]);
                stereo
            }.play;
        "#;
        let mc = crate::compile(mix_src).expect("compile Mix.new mono + stereo");
        let mut eng = ScVoiceEngine::new(&mc.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 2048];
        let mut r = vec![0.0f32; 2048];
        eng.process_block(&mut l, &mut r);
        let lp = l.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        let rp = r.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            lp > 0.25 && rp > 0.15 && (lp - rp).abs() > 0.05,
            "Mix.new must mix mono and preserve stereo pairs, L={lp} R={rp}"
        );

        let bundle_src = r#"
            SynthDef(\ping, { |freq=440, amp=0.25|
                Out.ar(0, SinOsc.ar(freq) * Env.perc(0.002, 0.1).ar(2) * amp ! 2);
            }).add;
            Task({
                4.do { |i|
                    s.sendBundle(0.1, [\s_new, \ping, -1, 0, 0, \freq, 220 * (i + 1), \amp, 0.25]);
                    0.25.wait;
                };
            }).play;
        "#;
        let bc = crate::compile(bundle_src).expect("compile Task s.sendBundle /s_new");
        let haps = bc.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        assert!(
            haps.len() >= 4,
            "Task s.sendBundle \\s_new must emit 4 events, got {}",
            haps.len()
        );
    }

    #[test]
    fn integrator_normalizer_pinknoise_gverb_and_var_value_streams_work() {
        let render_rms_lr = |src: &str| -> (f64, f64, f64, f64) {
            let compiled = crate::compile(src).expect("compile");
            let mut eng = ScVoiceEngine::new(&compiled.programs[0], 44_100.0);
            let total = 44_100usize;
            let mut l = vec![0.0f32; total];
            let mut r = vec![0.0f32; total];
            for off in (0..total).step_by(256) {
                let end = (off + 256).min(total);
                eng.process_block(&mut l[off..end], &mut r[off..end]);
            }
            let skip = 4410;
            let n = (total - skip) as f64;
            let rms_l = (l[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let rms_r = (r[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let diff = (l[skip..]
                .iter()
                .zip(r[skip..].iter())
                .map(|(&a, &b)| ((a - b) as f64).powi(2))
                .sum::<f64>()
                / n)
                .sqrt();
            let pk = l[skip..]
                .iter()
                .chain(r[skip..].iter())
                .fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            (rms_l, rms_r, diff, pk)
        };

        // 1. Integrator must apply feedback coef in block mode (SC3 RMS ~0.603).
        let (int_rms, _, _, _) =
            render_rms_lr("{ Integrator.ar(SinOsc.ar(220) * 0.05, 0.95) ! 2 }.play;");
        assert!(
            (0.55..=0.66).contains(&int_rms),
            "Integrator RMS must match SC3 (~0.603), got {int_rms:.4}"
        );

        // 2. Normalizer must boost quiet signal up to target level (0.6 peak / ~0.424 RMS).
        let (norm_rms, _, _, norm_pk) =
            render_rms_lr("{ Normalizer.ar(SinOsc.ar(220) * 0.2, 0.6, 0.01) ! 2 }.play;");
        assert!(
            (0.39..=0.46).contains(&norm_rms) && (0.55..=0.65).contains(&norm_pk),
            "Normalizer must boost 0.2 sine to 0.6 peak / ~0.424 RMS, got rms={norm_rms:.4} pk={norm_pk:.4}"
        );

        // 3. PinkNoise.ar(0.5) must match SC3 RMS (~0.098).
        let (pink_rms, _, _, _) = render_rms_lr("{ PinkNoise.ar(0.5) ! 2 }.play;");
        assert!(
            (0.08..=0.12).contains(&pink_rms),
            "PinkNoise.ar(0.5) RMS must match SC3 (~0.098), got {pink_rms:.4}"
        );

        // 4. GVerb must produce stereo-decorrelated tail with non-trivial stereo difference.
        let (gv_l, gv_r, gv_diff, _) = render_rms_lr(
            "{ GVerb.ar(Impulse.ar(2, 0.25) * 0.4, 20, 2.0, 0.5, 0.5, 15, 0.5, 0.5, 0.5) }.play;",
        );
        assert!(
            gv_l > 0.002 && gv_r > 0.002 && gv_diff > 0.0015,
            "GVerb must emit stereo-decorrelated tail, got L={gv_l:.4} R={gv_r:.4} diff={gv_diff:.4}"
        );

        // 5. Variable-bound value patterns (`p = Prout(...)`, `q = p * 7`) work in Pbind.
        let pat_src = r#"
            p = Prout({
                var x = 0.23;
                loop({
                    x = 3.9 * x * (1.0 - x);
                    x.yield;
                });
            });
            q = p * 7;
            b = Pbind(\dur, 0.2, \degree, q);
            b.play;
        "#;
        let pc = crate::compile(pat_src).expect("compile var-bound Prout pattern");
        let haps = pc.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        assert!(
            haps.len() >= 4,
            "var-bound Prout pattern must emit audible events, got {}",
            haps.len()
        );
    }

    #[test]
    fn runningsum_ampcompa_and_spring_match_sc3() {
        let render_rms_pk = |src: &str| -> (f64, f64) {
            let compiled = crate::compile(src).expect("compile");
            let mut eng = ScVoiceEngine::new(&compiled.programs[0], 44_100.0);
            let total = 22_050usize;
            let mut l = vec![0.0f32; total];
            let mut r = vec![0.0f32; total];
            for off in (0..total).step_by(256) {
                let end = (off + 256).min(total);
                eng.process_block(&mut l[off..end], &mut r[off..end]);
            }
            let skip = 4410;
            let n = (total - skip) as f64;
            let rms = (l[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let pk = l[skip..]
                .iter()
                .fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            (rms, pk)
        };

        // 1. RunningSum.ar(DC.ar(0.01), 40) == 0.40; RunningSum.rms(SinOsc.ar(220) * 0.5, 400) ~= 0.3536.
        let (rsum, _) = render_rms_pk("{ RunningSum.ar(DC.ar(0.01), 40) ! 2 }.play;");
        assert!(
            (0.39..=0.41).contains(&rsum),
            "RunningSum.ar(0.01, 40) must equal 0.40, got {rsum:.4}"
        );
        let (rrms, _) = render_rms_pk("{ RunningSum.rms(SinOsc.ar(220) * 0.5, 400) ! 2 }.play;");
        assert!(
            (0.33..=0.37).contains(&rrms),
            "RunningSum.rms(SinOsc * 0.5, 400) must equal ~0.3536, got {rrms:.4}"
        );

        // 2. AmpCompA.kr(880, 110, 0.32, 1.0) matches SC3 (~0.455).
        let (ac_rms, _) =
            render_rms_pk("{ DC.ar(1) * AmpCompA.kr(880, 110, 0.32, 1.0) ! 2 }.play;");
        assert!(
            (0.44..=0.47).contains(&ac_rms),
            "AmpCompA(880, 110) must match SC3 (~0.455), got {ac_rms:.4}"
        );

        // 3. Spring.ar(Impulse.ar(4, 0.25), 1.0, 0.005) * 0.2 matches SC3 (pk ~0.200, rms ~0.0020).
        let (sp_rms, sp_pk) =
            render_rms_pk("{ Spring.ar(Impulse.ar(4, 0.25), 1.0, 0.005) * 0.2 ! 2 }.play;");
        assert!(
            (0.18..=0.21).contains(&sp_pk) && (0.0015..=0.0028).contains(&sp_rms),
            "Spring must match SC3 (pk ~0.20, rms ~0.0020), got pk={sp_pk:.4} rms={sp_rms:.5}"
        );
    }

    #[test]
    fn formant_dynklank_lfgauss_and_all_chaos_ugens_match_sc3() {
        let render_rms_pk = |src: &str| -> (f64, f64) {
            let compiled = crate::compile(src).expect("compile");
            let mut eng = ScVoiceEngine::new(&compiled.programs[0], 44_100.0);
            let total = 22_050usize;
            let mut l = vec![0.0f32; total];
            let mut r = vec![0.0f32; total];
            for off in (0..total).step_by(256) {
                let end = (off + 256).min(total);
                eng.process_block(&mut l[off..end], &mut r[off..end]);
            }
            let skip = 4410;
            let n = (total - skip) as f64;
            let rms = (l[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let pk = l[skip..]
                .iter()
                .fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            (rms, pk)
        };

        // 1. Formant.ar(110, 660, 440) * 0.4 matches SC3 (~0.173 RMS, ~0.800 peak).
        let (f_rms, f_pk) = render_rms_pk("{ Formant.ar(110, 660, 440) * 0.4 ! 2 }.play;");
        assert!(
            (0.15..=0.20).contains(&f_rms) && (0.72..=0.85).contains(&f_pk),
            "Formant must match SC3 (~0.173 RMS, ~0.80 peak), got rms={f_rms:.4} pk={f_pk:.4}"
        );

        // 2. DynKlank matches SC3 Ringz-bank gain (~0.0076 RMS, 2x Klank).
        let (dk_rms, _) = render_rms_pk(
            "{ DynKlank.ar(`[[400, 800, 1200], [0.4, 0.3, 0.2], [0.3, 0.2, 0.15]], Impulse.ar(2, 0.25)) * 0.1 ! 2 }.play;",
        );
        assert!(
            (0.006..=0.010).contains(&dk_rms),
            "DynKlank must match SC3 (~0.0076 RMS), got {dk_rms:.5}"
        );

        // 3. LFGauss.ar(0.01, 0.25) * 0.4 matches SC3 Gaussian (~0.188 RMS, ~0.40 peak).
        let (lg_rms, lg_pk) = render_rms_pk("{ LFGauss.ar(0.01, 0.25) * 0.4 ! 2 }.play;");
        assert!(
            (0.16..=0.21).contains(&lg_rms) && (0.38..=0.41).contains(&lg_pk),
            "LFGauss must match SC3 (~0.188 RMS, 0.40 peak), got rms={lg_rms:.4} pk={lg_pk:.4}"
        );

        // 4. LorenzL, LatoocarfianL, CuspL, GbmanL, StandardL all render cleanly & bounded.
        for (name, expr) in [
            ("LorenzL", "{ LorenzL.ar(4000) * 0.05 ! 2 }.play;"),
            (
                "LatoocarfianL",
                "{ LatoocarfianL.ar(4000) * 0.2 ! 2 }.play;",
            ),
            ("CuspL", "{ CuspL.ar(4000) * 0.25 ! 2 }.play;"),
            ("GbmanL", "{ GbmanL.ar(4000) * 0.1 ! 2 }.play;"),
            ("StandardL", "{ StandardL.ar(4000) * 0.1 ! 2 }.play;"),
        ] {
            let (rms, pk) = render_rms_pk(expr);
            assert!(
                rms.is_finite() && pk.is_finite() && rms > 0.005,
                "{name} must produce finite audible chaos signal, got rms={rms:.4} pk={pk:.4}"
            );
        }
    }

    #[test]
    fn nested_demand_panaz_stereo_grain_and_pindex_work() {
        let render_lr = |src: &str| -> (f64, f64, f64) {
            let compiled = crate::compile(src).expect("compile");
            let mut eng = ScVoiceEngine::new(&compiled.programs[0], 44_100.0);
            let total = 22_050usize;
            let mut l = vec![0.0f32; total];
            let mut r = vec![0.0f32; total];
            for off in (0..total).step_by(256) {
                let end = (off + 256).min(total);
                eng.process_block(&mut l[off..end], &mut r[off..end]);
            }
            let skip = 4410;
            let n = (total - skip) as f64;
            let rms_l = (l[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let rms_r = (r[skip..].iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / n).sqrt();
            let pk = l[skip..]
                .iter()
                .chain(r[skip..].iter())
                .fold(0.0f64, |m, &s| m.max((s as f64).abs()));
            (rms_l, rms_r, pk)
        };

        // 1. Nested Dgeom inside Dseq must produce audible pitched output (~0.283 RMS).
        let (dg_l, _, dg_pk) = render_lr(
            "{ SinOsc.ar(Demand.ar(Impulse.ar(8, 0.25), 0, Dseq([Dgeom(200, 1.25, 4)], inf))) * 0.4 ! 2 }.play;",
        );
        assert!(
            (0.25..=0.31).contains(&dg_l) && (0.38..=0.41).contains(&dg_pk),
            "Nested Dseq([Dgeom(...)]) must render ~0.283 RMS / 0.40 pk, got rms={dg_l:.4} pk={dg_pk:.4}"
        );

        // 2. PanAz equal-power panning matches SC3 (~0.200 stereo RMS, ~0.370 peak at pos=0.25).
        let (pa_l, pa_r, pa_pk) = render_lr("{ PanAz.ar(2, SinOsc.ar(220) * 0.4, 0.25) }.play;");
        let pa_rms = (0.5 * (pa_l * pa_l + pa_r * pa_r)).sqrt();
        assert!(
            (0.19..=0.21).contains(&pa_rms) && (0.35..=0.39).contains(&pa_pk),
            "PanAz equal-power must match SC3 (~0.200 RMS, 0.370 pk), got rms={pa_rms:.4} pk={pa_pk:.4}"
        );

        // 3. GrainSin(2, ..., pan: 0.7) outputs equal-power stereo panning (R > L, peak <= 0.40).
        let (gs_l, gs_r, _) =
            render_lr("{ GrainSin.ar(2, Impulse.ar(16, 0.25), 0.08, 440, 0.7) * 0.4 }.play;");
        assert!(
            gs_r > gs_l * 1.5 && gs_r > 0.1,
            "GrainSin stereo pan must pan right, got L={gs_l:.4} R={gs_r:.4}"
        );

        // 4. Pindex indexes into array with wrapping index stream.
        let p_src = "Pbind(\\dur, 0.25, \\degree, Pindex([0, 3, 7, 10], Pseq([0, 3, 1, 2], inf), inf)).play;";
        let pc = crate::compile(p_src).expect("compile Pindex");
        let haps = pc.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        assert!(
            haps.len() >= 4,
            "Pindex must emit 4 events in 1 cycle, got {}",
            haps.len()
        );
    }

    #[test]
    fn dynamic_klank_klang_all_scales_and_bare_pi_work() {
        // 1. Dynamic per-note `freq` inside `Klank` and `Klang` SynthDef specs must produce
        // audible audio AND change pitch when `freq` changes!
        let src = r#"
            SynthDef(\dynbell, { |out=0, freq=440, amp=0.35|
                var sig = Klank.ar(`[[freq, freq * 1.5, freq * 2.3], [0.5, 0.3, 0.2], [0.25, 0.2, 0.15]], Impulse.ar(0));
                Out.ar(out, sig * Env.perc(0.001, 0.3).ar(2) * amp ! 2);
            }).add;
            SynthDef(\dynorg, { |out=0, freq=220, amp=0.25|
                var sig = Klang.ar(`[[freq, freq * 2, freq * 3], [0.5, 0.3, 0.2], [0, 0, 0]]);
                Out.ar(out, sig * Env.perc(0.002, 0.2).ar(2) * amp ! 2);
            }).add;
        "#;
        let compiled = crate::compile_inline_synthdefs(src).expect("compile dynamic Klank/Klang");
        for (idx, name) in [(0, "dynbell"), (1, "dynorg")] {
            let mut eng_lo = ScVoiceEngine::new(&compiled.programs[idx], 44_100.0);
            let mut eng_hi = ScVoiceEngine::new(&compiled.programs[idx], 44_100.0);
            eng_lo.trigger_note(57.0, 0.5, 4096, true);
            eng_hi.trigger_note(81.0, 0.5, 4096, true);
            let mut l1 = vec![0.0f32; 4096];
            let mut r1 = vec![0.0f32; 4096];
            let mut l2 = vec![0.0f32; 4096];
            let mut r2 = vec![0.0f32; 4096];
            eng_lo.process_block(&mut l1, &mut r1);
            eng_hi.process_block(&mut l2, &mut r2);
            let pk1 = l1.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
            let pk2 = l2.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
            let zc1 = l1.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            let zc2 = l2.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            assert!(
                pk1 > 0.05 && pk2 > 0.05 && zc2 > zc1 * 2,
                "{name} must render dynamically pitched audio (220Hz vs 880Hz): pk=({pk1:.3},{pk2:.3}) zc=({zc1},{zc2})"
            );
        }

        // 2. Bare `pi` identifier + expanded SC3 Scale library (`bhairav`, `enigmatic`, `partch_o1`).
        let sc_src = r#"
            var deg = pi.raddeg.round(1);
            var s1 = Scale.bhairav.degrees.sum;
            var s2 = Scale.enigmatic.degrees.sum;
            var s3 = Scale.partch_o1.degrees.sum;
            "aj=%/%/%/%".postf(deg, s1, s2, s3);
            { SinOsc.ar(220) * 0.1 ! 2 }.play;
        "#;
        let sc_c = crate::compile(sc_src).expect("compile bare pi + SC3 scales");
        assert!(
            sc_c.post_lines.iter().any(|l| l == "aj=180/36/40/101"),
            "expected aj=180/36/40/101, got {:?}",
            sc_c.post_lines
        );
    }

    #[test]
    fn deltap_bufchannels_and_all_sc3_tunings_work() {
        // 1. DelTapWr + multi-tap DelTapRd + BufChannels
        let dt_src = r#"
            {
                var b = LocalBuf(48000, 1);
                var ph = DelTapWr.ar(b, SinOsc.ar(220) * 0.4);
                var taps = DelTapRd.ar(b, ph, [0.02, 0.05], 2);
                taps * BufChannels.ir(b)
            }.play;
        "#;
        let dt_c = crate::compile(dt_src).expect("compile DelTapWr/DelTapRd/BufChannels");
        let mut eng = ScVoiceEngine::new(&dt_c.programs[0], 48_000.0);
        let mut l = vec![0.0f32; 8192];
        let mut r = vec![0.0f32; 8192];
        eng.process_block(&mut l, &mut r);
        let lp = l[4096..].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        let rp = r[4096..].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            lp > 0.25 && rp > 0.25,
            "DelTapWr/DelTapRd must produce audible stereo delay taps, L={lp:.3} R={rp:.3}"
        );

        // 2. All SC3 Tuning tables + Tuning methods (.semitones, .size, .octaveRatio).
        let t_src = r#"
            var s1 = Tuning.et19.size;
            var s2 = Tuning.partch.size;
            var s3 = Tuning.kirnberger.semitones.sum.round(0.01);
            var s4 = Tuning.wcAlpha.octaveRatio.round(0.001);
            "ak=%/%/%/%".postf(s1, s2, s3, s4);
            { SinOsc.ar(220) * 0.1 ! 2 }.play;
        "#;
        let t_c = crate::compile(t_src).expect("compile SC3 Tuning tables");
        assert!(
            t_c.post_lines.iter().any(|l| l == "ak=19/43/65.15/1.966"),
            "expected ak=19/43/65.15/1.966, got {:?}",
            t_c.post_lines
        );
    }

    #[test]
    fn dynamic_env_levels_and_times_track_per_note_freq_and_params() {
        let src = r#"
            SynthDef(\kickdyn, { |out=0, freq=52, amp=1.0, dec=0.25|
                var env = EnvGen.ar(Env.perc(0.001, dec, 1, -4), doneAction: 2);
                var penv = EnvGen.ar(Env([freq * 5.0, freq, freq * 0.55], [0.01, dec], \exp));
                Out.ar(out, SinOsc.ar(penv) * env * amp ! 2);
            }).add;
        "#;
        let compiled = crate::compile_inline_synthdefs(src).expect("compile dynamic Env kick");
        let spec = &compiled.programs[0];
        let dec_idx = spec
            .synth_def
            .as_ref()
            .unwrap()
            .graph
            .param_names()
            .into_iter()
            .position(|(n, _)| n == "dec")
            .expect("dec param") as u32;

        // Short decay (dec=0.02) vs long decay (dec=0.35)
        let mut eng_short = ScVoiceEngine::new(spec, 48_000.0);
        eng_short.trigger_note_with_params(32.0, 1.0, 24_000, true, &[(dec_idx, 0.02)]);
        let mut ls = vec![0.0f32; 12_000];
        let mut rs = vec![0.0f32; 12_000];
        eng_short.process_block(&mut ls, &mut rs);

        let mut eng_long = ScVoiceEngine::new(spec, 48_000.0);
        eng_long.trigger_note_with_params(32.0, 1.0, 24_000, true, &[(dec_idx, 0.35)]);
        let mut ll = vec![0.0f32; 12_000];
        let mut rl = vec![0.0f32; 12_000];
        eng_long.process_block(&mut ll, &mut rl);

        let pk_long = ll.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        let tail_short = ls[4800..9600].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        let tail_long = ll[4800..9600].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            pk_long > 0.85,
            "dynamic Env([freq*5, freq, ...]) kick must hit full peak > 0.85, got {pk_long:.4}"
        );
        assert!(
            tail_short < 0.01 && tail_long > 0.15,
            "dynamic Env.perc(0.001, dec) must honor per-note dec: short_tail={tail_short:.4} long_tail={tail_long:.4}"
        );

        // Dynamic Env.adsr(atk, dec, sus, rel)
        let adsr_src = r#"
            SynthDef(\adsrdyn, { |out=0, freq=220, atk=0.002, dec=0.01, sus=0.2, rel=0.05, gate=1|
                var env = EnvGen.ar(Env.adsr(atk, dec, sus, rel), gate, doneAction: 2);
                Out.ar(out, SinOsc.ar(freq) * env ! 2);
            }).add;
        "#;
        let adsr_c = crate::compile_inline_synthdefs(adsr_src).expect("compile dynamic Env.adsr");
        let adsr_spec = &adsr_c.programs[0];
        let sus_idx = adsr_spec
            .synth_def
            .as_ref()
            .unwrap()
            .graph
            .param_names()
            .into_iter()
            .position(|(n, _)| n == "sus")
            .expect("sus param") as u32;
        let mut eng_adsr = ScVoiceEngine::new(adsr_spec, 48_000.0);
        eng_adsr.trigger_note_with_params(60.0, 1.0, 24_000, true, &[(sus_idx, 0.85)]);
        let mut la = vec![0.0f32; 4800];
        let mut ra = vec![0.0f32; 4800];
        eng_adsr.process_block(&mut la, &mut ra);
        let sus_pk = la[2400..4800].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            sus_pk > 0.75,
            "dynamic Env.adsr sustain override (0.85) must hold > 0.75, got {sus_pk:.4}"
        );
    }

    #[test]
    fn ndef_filter_set_pbind_type_set_and_dynamic_env_exprange_work() {
        // 1. Ndef \filter + \set preserves post_filters on the mono ScProgramSpec.
        let ndef_src = r#"
            Ndef(\lead, { |freq=220, amp=0.3| Saw.ar(freq) * amp ! 2 }).play;
            Ndef(\lead)[1] = \filter -> { |in| RLPF.ar(in, 600, 0.3) };
            Ndef(\lead)[2] = \set -> Pbind(\freq, Pseq([110, 220, 330, 440], inf), \dur, 0.5);
        "#;
        let ndef_c = crate::compile(ndef_src).expect("compile Ndef filter + set");
        assert!(
            ndef_c.programs.iter().any(|p| !p.post_filters.is_empty()),
            "Ndef \\filter + \\set must attach post_filters"
        );
        let mut eng = ScVoiceEngine::new(&ndef_c.programs[0], 48_000.0);
        eng.trigger_note(57.0, 1.0, 4800, true);
        let mut l = vec![0.0f32; 2048];
        let mut r = vec![0.0f32; 2048];
        eng.process_block(&mut l, &mut r);
        let pk = l.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            pk > 0.05 && pk.is_finite(),
            "filtered Ndef \\set must render audio, pk={pk}"
        );

        // 2. Pbind(\type, \set, \id, ~x, ...) updates ~x as mono without duplicating static persistent synth.
        let set_src = r#"
            SynthDef(\drone, { |out=0, freq=110, amp=0.3|
                Out.ar(out, SinOsc.ar(freq) * amp ! 2);
            }).add;
            ~x = Synth(\drone, [\freq, 110]);
            Pbind(\type, \set, \id, ~x, \args, #[\freq], \freq, Pseq([110, 220, 330, 440], inf), \dur, 0.5).play;
        "#;
        let set_c = crate::compile(set_src).expect("compile Pbind type \\set");
        assert!(
            set_c.programs.iter().all(|p| p.persistent_nodes.is_empty()),
            "Pbind \\type \\set should take over target Synth without duplicating persistent node"
        );
        assert!(
            set_c.programs.iter().any(|p| p.mono),
            "Pbind \\type \\set must drive target Synth monophonically"
        );
        let haps = set_c.pattern.query_arc(
            rustel_fraction::Fraction::new(0, 1),
            rustel_fraction::Fraction::new(1, 1),
        );
        let freqs: Vec<f64> = haps
            .iter()
            .filter_map(|h| h.value.get("freq").and_then(rustel_core::Value::as_f64))
            .collect();
        assert!(
            freqs.len() >= 4 && (freqs[0] - 110.0).abs() < 0.1 && (freqs[1] - 220.0).abs() < 0.1,
            "Pbind \\type \\set must emit stepped freqs, got {freqs:?}"
        );

        // 3. Env.perc(0.001, dec).exprange(freq, freq * 6) preserves dynamic dec & freq!
        let rng_src = r#"
            SynthDef(\envrng, { |out=0, freq=220, dec=0.04|
                var fenv = EnvGen.ar(Env.perc(0.001, dec).exprange(freq, freq * 6));
                var aenv = EnvGen.ar(Env.perc(0.001, dec), doneAction: 2);
                Out.ar(out, RLPF.ar(Saw.ar(freq), fenv, 0.4) * aenv * 0.5 ! 2);
            }).add;
        "#;
        let rng_c = crate::compile_inline_synthdefs(rng_src).expect("compile dynamic Env.exprange");
        let spec = &rng_c.programs[0];
        let dec_idx = spec
            .synth_def
            .as_ref()
            .unwrap()
            .graph
            .param_names()
            .into_iter()
            .position(|(n, _)| n == "dec")
            .expect("dec param") as u32;
        let mut e_long = ScVoiceEngine::new(spec, 48_000.0);
        e_long.trigger_note_with_params(57.0, 1.0, 24_000, true, &[(dec_idx, 0.35)]);
        let mut ll = vec![0.0f32; 12_000];
        let mut rl = vec![0.0f32; 12_000];
        e_long.process_block(&mut ll, &mut rl);
        let tail = ll[4800..9600].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(
            tail > 0.04,
            "Env.perc(0.001, dec).exprange(freq, freq*6) must preserve dynamic dec=0.35, tail={tail:.4}"
        );
    }

    #[test]
    fn ambisonics_selectxfocus_vibrato_moddif_localbuf_newfrom_and_dbufrd_work() {
        let cases = [
            (
                "PanB2_DecodeB2",
                "{ var b = PanB2.ar(SinOsc.ar(220) * 0.3, LFSaw.kr(0.5)); DecodeB2.ar(2, b[0], b[1], b[2]) }.play;",
            ),
            (
                "BiPanB2",
                "{ var b = BiPanB2.ar(SinOsc.ar(220)*0.2, SinOsc.ar(330)*0.2, 0.3); DecodeB2.ar(2, b[0], b[1], b[2]) }.play;",
            ),
            (
                "SplayZ",
                "{ SplayZ.ar(2, SinOsc.ar([220, 330, 440, 550]) * 0.2, 0.8, 1, 0.5) }.play;",
            ),
            (
                "SelectXFocus",
                "{ SelectXFocus.ar(LFSaw.kr(1).range(0, 3), SinOsc.ar([220, 330, 440, 550]) * 0.3, 1) ! 2 }.play;",
            ),
            (
                "Vibrato",
                "{ SinOsc.ar(Vibrato.kr(440, 5, 0.04, 0.01, 0.02)) * 0.3 ! 2 }.play;",
            ),
            (
                "ModDif",
                "{ SinOsc.ar(220 + (ModDif.kr(LFSaw.kr(1), 0.5, 1.0) * 440)) * 0.3 ! 2 }.play;",
            ),
            (
                "MostLeastChange",
                "{ (MostChange.ar(SinOsc.ar(220)*0.2, DC.ar(0)) + LeastChange.ar(SinOsc.ar(330)*0.2, SinOsc.ar(10)*0.2)) ! 2 }.play;",
            ),
            (
                "SendTrig_Poll",
                "{ var s = SinOsc.ar(220) * 0.3; SendTrig.kr(Impulse.kr(4), 0, 1); Poll.kr(Impulse.kr(2), 440); s.poll(2) ! 2 }.play;",
            ),
            (
                "LocalBuf_Dbufrd",
                "{ var b = LocalBuf.newFrom([220, 330, 440, 550]); var t = Impulse.ar(8); var f = Demand.ar(t, 0, Dbufrd(b, Dseries(0, 1, inf))); SinOsc.ar(f) * 0.3 ! 2 }.play;",
            ),
        ];
        for (name, src) in cases {
            let compiled = crate::compile(src).unwrap_or_else(|e| panic!("{name}: {}", e.message));
            let mut eng = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
            let mut l = vec![0.0f32; 4096];
            let mut r = vec![0.0f32; 4096];
            eng.process_block(&mut l, &mut r);
            let pk = l
                .iter()
                .chain(r.iter())
                .fold(0.0f32, |m, &s| m.max(s.abs()));
            assert!(
                pk > 0.05 && pk.is_finite(),
                "{name} must render clean audible stereo audio, pk={pk}"
            );
        }
    }

    #[test]
    fn fast_sin_and_wrap_helpers_handle_tiny_negatives_and_non_finite() {
        // H5: tiny negative phases must not jump to +TAU.
        assert!(fast_sin(-1e-20).abs() < 1e-12);
        assert!(fast_sin(-1e-16).abs() < 1e-12);
        assert_eq!(fast_sin(f64::NAN), 0.0);
        assert_eq!(fast_sin(f64::INFINITY), 0.0);
        assert!((0.0..1.0).contains(&wrap_01(-1e-17)));
        assert_eq!(wrap_01(f64::INFINITY), 0.0);
        assert!((0.0..TAU).contains(&wrap_tau(-1e-16)));
        assert_eq!(wrap_tau(f64::NEG_INFINITY), 0.0);
    }

    #[test]
    fn audio_thread_guards_against_nan_clamps_dangling_outputs_and_reverb_budget() {
        // C15: FreeVerb respects delay_budget and does not OOM.
        let rv_src = "SynthDef(\\oom, { var z=0, m=0.5, o=1, x=z; 16.do { 16.do { x = FreeVerb.ar(x, m, m, m, o, z) } }; Out.ar(0, x) }).add; Pbind(\\instrument, \\oom).play;";
        let rv_c = crate::compile(rv_src).expect("compile reverb graph");
        let rv_graph = rv_c.synth_defs[0].graph.clone();
        let mut small_budget = 30_000usize;
        let dsp = DspGraph::new_with_budget(rv_graph, 48_000.0, &mut small_budget);
        let allocated_reverbs = dsp.states.iter().filter(|s| s.reverb.is_some()).count();
        assert!(
            (1..=2).contains(&allocated_reverbs),
            "expected budget-capped reverbs, got {allocated_reverbs}"
        );
        let mut rv_eng = ScVoiceEngine::new(&rv_c.programs[0], 48_000.0);
        rv_eng.trigger_note(60.0, 0.5, 256, true);
        let mut l = vec![0.0f32; 256];
        let mut r = vec![0.0f32; 256];
        rv_eng.process_block(&mut l, &mut r);
        assert!(l.iter().chain(r.iter()).all(|s| s.is_finite()));

        // C18 & C19 & H6 & H12: NaN clamp inputs, dangling node 0, VOsc inf, non-finite recovery.
        for src in [
            "{ Duty.ar(0, 0, Dbrown((-1) ** 0.5, 1, 0.1, inf)) }.play;",
            "{ (0).clip2(\\x.ar((-1) ** 0.5)) }.play;",
            "{ var x = WhiteNoise.ar + 1e9; 6.do { |i| x = x * x }; (0).clip2(x - x) }.play;",
            "{ Gendy1.ar(1, 1, 1, 1, \\x.ar((-1) ** 0.5)) }.play;",
            "{ [][undef] }.play;",
            "{ VOsc.ar(\\x.ar(1e309), 440) }.play;",
        ] {
            let Ok(c) = crate::compile(src) else { continue };
            for spec in &c.programs {
                let mut eng = ScVoiceEngine::new(spec, 48_000.0);
                l.fill(0.0);
                r.fill(0.0);
                eng.process_block(&mut l, &mut r);
                assert!(
                    l.iter().chain(r.iter()).all(|s| s.is_finite()),
                    "non-finite output for {src}"
                );
            }
        }

        // H6: SinOsc recovers after transient overflow burst.
        let rec_src = "{ var b = EnvGen.ar(Env([1, 0], [0.005])) * 1e9; 6.do { b = b * b }; SinOsc.ar(440 + b) * 0.2 }.play;";
        let rec_c = crate::compile(rec_src).expect("compile recovery");
        let mut rec_eng = ScVoiceEngine::new(&rec_c.programs[0], 48_000.0);
        let mut bl = vec![0.0f32; 2048];
        let mut br = vec![0.0f32; 2048];
        rec_eng.process_block(&mut bl, &mut br);
        let tail_pk = bl[1024..].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(tail_pk > 0.1 && tail_pk.is_finite(), "tail_pk={tail_pk}");

        // Low: public API sample_rate = NaN, invalid SynthGraph, ScBuffer::read_linear(NaN).
        let mut bad = SynthGraph::new();
        bad.nodes.push(crate::ugen::UgenNode {
            rate: Rate::Audio,
            op: UgenOp::Neg(99),
        });
        bad.outputs.push(99);
        let mut bad_dsp = DspGraph::new(bad, f64::NAN);
        assert_eq!(bad_dsp.tick(440.0, 1.0), [0.0, 0.0]);
        let buf = ScBuffer::from_mono(f64::NAN, vec![0.5, -0.5]);
        assert_eq!(buf.read_linear(f64::NAN, 0, true), 0.0);
        assert_eq!(buf.read_linear(f64::INFINITY, 0, false), 0.0);
    }

    #[test]
    fn dsp_correctness_hilbert_shelf_kr_bus_clone_and_out_routing() {
        // H7: FreqShift shifts 240 Hz upward to 340 Hz (not down to 140 Hz).
        let fs_c =
            crate::compile("{ FreqShift.ar(SinOsc.ar(240), 100) }.play;").expect("freqshift");
        let mut fs_eng = ScVoiceEngine::new(&fs_c.programs[0], 48_000.0);
        let n = 4800usize;
        let mut l = vec![0.0f32; n];
        let mut r = vec![0.0f32; n];
        fs_eng.process_block(&mut l, &mut r);
        let energy_at = |freq: f64| -> f64 {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &s) in l[1200..].iter().enumerate() {
                let ang = TAU * freq * (i as f64) / 48_000.0;
                re += f64::from(s) * ang.cos();
                im += f64::from(s) * ang.sin();
            }
            (re * re + im * im).sqrt()
        };
        assert!(
            energy_at(340.0) > energy_at(140.0) * 5.0,
            "FreqShift must shift upward: e340={} e140={}",
            energy_at(340.0),
            energy_at(140.0)
        );

        // H9: ScVoiceEngine::clone preserves exclusive writable buffer ownership and reset restores.
        let rec_c = crate::compile(
            "~b = Buffer.alloc(s, 64, 1); { var out = BufRd.ar(1, ~b, Phasor.ar(0, 1, 0, 64)); RecordBuf.ar(DC.ar(0.5), ~b, loop: 0); out }.play;",
        )
        .expect("compile recordbuf");
        let eng1 = ScVoiceEngine::new(&rec_c.programs[0], 48_000.0);
        let mut eng2 = eng1.clone();
        let mut a = vec![0.0f32; 128];
        let mut b = vec![0.0f32; 128];
        eng2.process_block(&mut a, &mut b);
        assert!(a[64..].iter().any(|&s| (s - 0.5).abs() < 0.01));
        eng2.reset();
        let mut a2 = vec![0.0f32; 128];
        let mut b2 = vec![0.0f32; 128];
        eng2.process_block(&mut a2, &mut b2);
        assert!(
            a2[0].abs() < 1e-6,
            "reset did not restore buffer: {}",
            a2[0]
        );

        // H15: Out.kr does not accumulate unboundedly across control blocks.
        let kr_c = crate::compile(
            "~k = Bus.control(s, 1); { Out.kr(~k, 0.25) }.play; { SinOsc.ar(0, In.kr(~k) * 0.5pi) }.play;",
        )
        .expect("compile out.kr");
        let mut kr_eng = ScVoiceEngine::new(&kr_c.programs[0], 48_000.0);
        let mut kl = vec![0.0f32; 1024];
        let mut kr = vec![0.0f32; 1024];
        kr_eng.process_block(&mut kl, &mut kr);
        let expected = (0.25 * FRAC_PI_2).sin() as f32;
        assert!(
            (kl[1023] - expected).abs() < 0.02,
            "Out.kr drifted: got {}, expected {expected}",
            kl[1023]
        );

        // H16: partial first chunk matches 64-sample chunk `.kr` filter output.
        let filt_c = crate::compile_inline_synthdefs(
            "SynthDef(\\f, { Out.ar(0, K2A.ar(Lag.kr(Line.kr(0, 1, 0.1), 0.05))) }).add;",
        )
        .expect("compile lag.kr");
        let mut e_full = ScVoiceEngine::new(&filt_c.programs[0], 48_000.0);
        let mut e_split = ScVoiceEngine::new(&filt_c.programs[0], 48_000.0);
        e_full.trigger_note(60.0, 1.0, 2048, true);
        e_split.trigger_note(60.0, 1.0, 2048, true);
        let (mut fl, mut fr) = (vec![0.0f32; 256], vec![0.0f32; 256]);
        e_full.process_block(&mut fl, &mut fr);
        let (mut sl, mut sr_buf) = (vec![0.0f32; 256], vec![0.0f32; 256]);
        for off in [0usize, 1, 18, 65, 130] {
            let end = match off {
                0 => 1,
                1 => 18,
                18 => 65,
                65 => 130,
                _ => 256,
            };
            e_split.process_block(&mut sl[off..end], &mut sr_buf[off..end]);
        }
        let max_diff = fl
            .iter()
            .zip(sl.iter())
            .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(max_diff < 1e-5, "split chunk diverged by {max_diff}");

        // H20: BLowShelf with rs=2.0, db=24 decays rather than self-oscillating.
        let sh_c = crate::compile("{ BLowShelf.ar(Impulse.ar(0.01), 1000, 2.0, 24) * 0.1 }.play;")
            .expect("compile blowshelf");
        let mut sh_eng = ScVoiceEngine::new(&sh_c.programs[0], 48_000.0);
        let (mut shl, mut shr) = (vec![0.0f32; 4800], vec![0.0f32; 4800]);
        sh_eng.process_block(&mut shl, &mut shr);
        let sh_tail = shl[4000..].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!(sh_tail < 1e-3, "BLowShelf must decay, tail={sh_tail}");

        // M24: runtime `out = 2` override does not leak onto bus 0.
        let out_c = crate::compile_inline_synthdefs(
            "SynthDef(\\o, { |out = 0| Out.ar(out, DC.ar(0.5)) }).add;",
        )
        .expect("compile out");
        let out_spec = &out_c.programs[0];
        let out_idx = out_spec
            .synth_def
            .as_ref()
            .expect("synthdef")
            .graph
            .param_names()
            .into_iter()
            .position(|(n, _)| n == "out")
            .expect("out param") as u32;
        let mut out_eng = ScVoiceEngine::new(out_spec, 48_000.0);
        out_eng.trigger_note_with_params(60.0, 1.0, 128, true, &[(out_idx, 2.0)]);
        let (mut ol, mut or) = (vec![0.0f32; 128], vec![0.0f32; 128]);
        out_eng.process_block(&mut ol, &mut or);
        assert!(ol.iter().all(|&s| s == 0.0), "out=2 leaked to bus 0");
    }
}
