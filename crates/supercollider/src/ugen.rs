//! Native SuperCollider UGen graph IR (`SynthGraph`, `SynthDef`, and `UgenOp`).
//!
//! Graphs are flat topological lists of typed unit generators supporting scalar
//! (`ir`), 64-sample control (`kr`), and per-sample audio (`ar`) execution rates.
//! Execution lives in [`crate::dsp`].

use std::sync::Arc;

/// Maximum nodes in a single compiled `SynthGraph`.
pub const MAX_GRAPH_NODES: usize = 4096;
/// Maximum structural nesting depth of a [`DemandSpec`] tree.
pub(crate) const MAX_DEMAND_DEPTH: usize = 32;
/// Maximum total AST nodes inside a single [`DemandSpec`] tree.
pub(crate) const MAX_DEMAND_NODES: usize = 256;
/// Maximum samples captured by a single `Dbufrd` [`DemandSpec::Table`].
pub(crate) const MAX_DEMAND_TABLE_LEN: usize = 4_096;
/// Maximum breakpoint segments inside a single [`EnvShape`].
pub(crate) const MAX_ENV_SEGMENTS: usize = 128;
/// Maximum inputs/weights accepted by `Select` / `TWindex`.
pub(crate) const MAX_SELECT_INPUTS: usize = 64;
/// Maximum resonator modes inside a single `Klank` node.
pub(crate) const MAX_KLANK_MODES: usize = 16;

/// Execution rate of a UGen node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    /// Evaluated once when the voice starts (`ir`).
    Scalar,
    /// Evaluated once per 64-sample control block (`kr`).
    Control,
    /// Evaluated every audio sample (`ar`).
    Audio,
}

/// Write mode for audio/control bus output UGens (`Out`, `ReplaceOut`, `XOut`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusOutMode {
    /// Accumulate into the destination bus (`Out.ar` / `Out.kr`).
    Add,
    /// Overwrite the destination bus (`ReplaceOut.ar` / `ReplaceOut.kr`).
    Replace,
    /// Crossfade into the destination bus using `xfade` (`XOut.ar`).
    XFade,
}

/// Curve interpolation shape for a single `Env` segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EnvCurve {
    Linear,
    Exponential,
    Sine,
    Welch,
    Step,
    Squared,
    Cubed,
    Hold,
    Numeric(f64),
}

/// Envelope breakpoint shape for `Env` / `EnvGen`.
/// Either a compile-time constant or a live node index inside a [`SynthGraph`],
/// allowing `Env` levels and times to track per-note `freq`, SynthDef parameters,
/// and control/audio-rate signals with zero audio-thread allocations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EnvParam {
    Const(f64),
    Node(usize),
}

impl EnvParam {
    #[inline]
    pub fn eval(self, values: &[f64]) -> f64 {
        match self {
            Self::Const(v) => v,
            Self::Node(id) => values.get(id).copied().unwrap_or(0.0),
        }
    }

    #[inline]
    pub fn as_const(self) -> Option<f64> {
        match self {
            Self::Const(v) => Some(v),
            Self::Node(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EnvShape {
    Perc {
        attack: f64,
        release: f64,
        level: f64,
        curve: EnvCurve,
    },
    Adsr {
        attack: f64,
        decay: f64,
        sustain: f64,
        release: f64,
        peak: f64,
        curve: EnvCurve,
        bias: f64,
    },
    Asr {
        attack: f64,
        sustain: f64,
        release: f64,
        curve: EnvCurve,
    },
    Linen {
        attack: f64,
        sustain: f64,
        release: f64,
        level: f64,
        curve: EnvCurve,
    },
    /// General breakpoint envelope `Env(levels, times, curves, releaseNode, loopNode)`.
    Segments {
        levels: Vec<f64>,
        times: Vec<f64>,
        curves: Vec<EnvCurve>,
        release_node: Option<usize>,
        loop_node: Option<usize>,
    },
    /// Dynamic breakpoint envelope whose levels/times may reference live graph nodes.
    DynamicSegments {
        levels: Vec<EnvParam>,
        times: Vec<EnvParam>,
        curves: Vec<EnvCurve>,
        release_node: Option<usize>,
        loop_node: Option<usize>,
    },
}

impl EnvShape {
    pub(crate) fn segment_count(&self) -> usize {
        match self {
            Self::Perc { .. } | Self::Asr { .. } => 2,
            Self::Adsr { .. } | Self::Linen { .. } => 3,
            Self::Segments { levels, times, .. } => times.len().max(levels.len().saturating_sub(1)),
            Self::DynamicSegments { levels, times, .. } => {
                times.len().max(levels.len().saturating_sub(1))
            }
        }
    }

    pub(crate) fn clamp_segments(self) -> Self {
        match self {
            Self::Segments {
                mut levels,
                mut times,
                mut curves,
                release_node,
                loop_node,
            } => {
                levels.truncate(MAX_ENV_SEGMENTS + 1);
                let seg_count = levels.len().saturating_sub(1).min(MAX_ENV_SEGMENTS);
                times.truncate(seg_count);
                curves.truncate(seg_count.max(1));
                Self::Segments {
                    levels,
                    times,
                    curves,
                    release_node: release_node.map(|n| n.min(seg_count)),
                    loop_node: loop_node.map(|n| n.min(seg_count)),
                }
            }
            Self::DynamicSegments {
                mut levels,
                mut times,
                mut curves,
                release_node,
                loop_node,
            } => {
                levels.truncate(MAX_ENV_SEGMENTS + 1);
                let seg_count = levels.len().saturating_sub(1).min(MAX_ENV_SEGMENTS);
                times.truncate(seg_count);
                curves.truncate(seg_count.max(1));
                Self::DynamicSegments {
                    levels,
                    times,
                    curves,
                    release_node: release_node.map(|n| n.min(seg_count)),
                    loop_node: loop_node.map(|n| n.min(seg_count)),
                }
            }
            other => other,
        }
    }
}

/// Demand-rate sequence generator specification (`Dseq`, `Drand`, `Dwhite`, `Dseries`, `Dgeom`).
#[derive(Clone, Debug, PartialEq)]
pub enum DemandSpec {
    Seq {
        values: Vec<f64>,
        repeats: usize,
    },
    Ser {
        values: Vec<f64>,
        length: usize,
    },
    Rand {
        values: Vec<f64>,
        repeats: usize,
    },
    Wrand {
        values: Vec<f64>,
        weights: Vec<f64>,
        repeats: usize,
    },
    White {
        lo: f64,
        hi: f64,
        length: usize,
    },
    IWhite {
        lo: i64,
        hi: i64,
        length: usize,
    },
    Brown {
        lo: f64,
        hi: f64,
        step: f64,
        length: usize,
    },
    IBrown {
        lo: i64,
        hi: i64,
        step: i64,
        length: usize,
    },
    Xrand {
        values: Vec<f64>,
        repeats: usize,
    },
    Stutter {
        n: usize,
        inner: Box<DemandSpec>,
    },
    Switch {
        index: Box<DemandSpec>,
        choices: Vec<DemandSpec>,
    },
    Series {
        start: f64,
        step: f64,
        length: usize,
    },
    Geom {
        start: f64,
        grow: f64,
        length: usize,
    },
    Affine {
        inner: Box<DemandSpec>,
        mul: f64,
        add: f64,
    },
    MidiCps(Box<DemandSpec>),
    MidiRatio(Box<DemandSpec>),
    DbAmp(Box<DemandSpec>),
    /// Shared sample table indexed by a demand-rate phase (`Dbufrd`).
    Table {
        values: Arc<[f64]>,
        index: Box<DemandSpec>,
    },
}

impl DemandSpec {
    pub(crate) fn with_affine(inner: Self, mul: f64, add: f64) -> Self {
        let mul = if mul.is_finite() { mul } else { 1.0 };
        let add = if add.is_finite() { add } else { 0.0 };
        match inner {
            Self::Affine {
                inner: base,
                mul: m0,
                add: a0,
            } => Self::Affine {
                inner: base,
                mul: m0 * mul,
                add: a0 * mul + add,
            },
            other => Self::Affine {
                inner: Box::new(other),
                mul,
                add,
            },
        }
    }

    pub(crate) fn depth_capped(&self, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let sub = limit - 1;
        let child = match self {
            Self::Stutter { inner, .. }
            | Self::Affine { inner, .. }
            | Self::MidiCps(inner)
            | Self::MidiRatio(inner)
            | Self::DbAmp(inner)
            | Self::Table { index: inner, .. } => inner.depth_capped(sub),
            Self::Switch { index, choices } => {
                let mut m = index.depth_capped(sub);
                for c in choices {
                    m = m.max(c.depth_capped(sub));
                    if m >= sub {
                        break;
                    }
                }
                m
            }
            _ => 0,
        };
        (1 + child).min(limit)
    }

    pub(crate) fn node_count_capped(&self, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let mut total = 1usize;
        let add = |total: &mut usize, child: &Self| {
            if *total < limit {
                *total = total.saturating_add(child.node_count_capped(limit - *total));
            }
        };
        match self {
            Self::Stutter { inner, .. }
            | Self::Affine { inner, .. }
            | Self::MidiCps(inner)
            | Self::MidiRatio(inner)
            | Self::DbAmp(inner)
            | Self::Table { index: inner, .. } => add(&mut total, inner),
            Self::Switch { index, choices } => {
                add(&mut total, index);
                for c in choices {
                    add(&mut total, c);
                    if total >= limit {
                        break;
                    }
                }
            }
            _ => {}
        }
        total.min(limit)
    }

    pub(crate) fn state_slot_count(&self) -> usize {
        self.node_count_capped(MAX_DEMAND_NODES)
    }
}

/// Resonator bank entry for `Klank` / `DynKlank`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KlankMode {
    pub freq: f64,
    pub amp: f64,
    pub decay: f64,
}

/// Chaotic / stochastic oscillator families.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChaosKind {
    Henon,
    Lorenz,
    Latoocarfian,
    FbSine,
    Quad,
    LinCong,
    Cusp,
    Gbman,
    Standard,
    Gendy1,
}

/// Unit generator operation in a [`SynthGraph`].
#[derive(Clone, Debug, PartialEq)]
pub enum UgenOp {
    // --- Controls, constants, and math ---
    Const(f64),
    Freq,
    Gate,
    Param {
        name: String,
        default: f64,
    },
    Add(usize, usize),
    Sub(usize, usize),
    Mul(usize, usize),
    Div(usize, usize),
    Mod(usize, usize),
    Pow(usize, usize),
    Min(usize, usize),
    Max(usize, usize),
    Neg(usize),
    Abs(usize),
    Sqrt(usize),
    Sin(usize),
    Cos(usize),
    Tan(usize),
    Exp(usize),
    Log(usize),
    Log2(usize),
    Log10(usize),
    Tanh(usize),
    SoftClip(usize),
    MidiCps(usize),
    CpsMidi(usize),
    MidiRatio(usize),
    DbAmp(usize),
    AmpDb(usize),
    Sign(usize),
    Atan(usize),
    Distort(usize),
    Fold(usize, usize),
    Clip(usize, usize),
    Wrap(usize, usize),
    Floor(usize),
    Ceil(usize),
    Frac(usize),
    Round(usize, usize),
    Range {
        input: usize,
        lo: usize,
        hi: usize,
        exp: bool,
    },
    LinExp {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
    },
    LinLin {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
    },
    ExpLin {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
    },
    ExpExp {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
    },
    LinCurve {
        input: usize,
        srclo: usize,
        srchi: usize,
        dstlo: usize,
        dsthi: usize,
        curve: usize,
        inverse: bool,
    },

    // --- Oscillators and synthesis ---
    SinOsc {
        freq: usize,
        phase: usize,
    },
    SinOscFB {
        freq: usize,
        feedback: usize,
    },
    Saw {
        freq: usize,
    },
    LfSaw {
        freq: usize,
    },
    Pulse {
        freq: usize,
        width: usize,
    },
    LfPulse {
        freq: usize,
        width: usize,
    },
    LfTri {
        freq: usize,
    },
    LfPar {
        freq: usize,
        iphase: usize,
    },
    LfCub {
        freq: usize,
        iphase: usize,
    },
    LfGauss {
        duration: usize,
        width: usize,
        iphase: usize,
        loop_flag: usize,
        done_action: u8,
    },
    Chaos {
        kind: ChaosKind,
        freq: usize,
        p1: usize,
        p2: usize,
        p3: usize,
        p4: usize,
    },
    VarSaw {
        freq: usize,
        width: usize,
    },
    SyncSaw {
        sync_freq: usize,
        saw_freq: usize,
    },
    Blip {
        freq: usize,
        numharm: usize,
    },
    PmOsc {
        carfreq: usize,
        modfreq: usize,
        pmindex: usize,
    },
    Formant {
        fundfreq: usize,
        formfreq: usize,
        bwfreq: usize,
    },
    Pluck {
        input: usize,
        trig: usize,
        maxdelay: f64,
        delay: usize,
        decay: usize,
        coef: usize,
    },
    Osc {
        bufnum: usize,
        freq: usize,
        phase: usize,
    },
    VOsc {
        bufpos: usize,
        freq: usize,
        phase: usize,
    },
    Shaper {
        bufnum: usize,
        input: usize,
    },
    Klank {
        input: usize,
        modes: Vec<KlankMode>,
        freq_scale: usize,
        decay_scale: usize,
    },
    GrainSin {
        trig: usize,
        dur: usize,
        freq: usize,
    },
    GrainFM {
        trig: usize,
        dur: usize,
        car_freq: usize,
        mod_freq: usize,
        index: usize,
    },
    GrainBuf {
        trig: usize,
        dur: usize,
        bufnum: usize,
        rate: usize,
        pos: usize,
    },

    // --- Noise and chaos ---
    WhiteNoise,
    PinkNoise,
    BrownNoise,
    GrayNoise,
    ClipNoise,
    Dust {
        density: usize,
    },
    Dust2 {
        density: usize,
    },
    TRand {
        lo: usize,
        hi: usize,
        trig: usize,
        exp: bool,
        integer: bool,
    },
    LfNoise0 {
        freq: usize,
    },
    LfClipNoise {
        freq: usize,
    },
    LfNoise1 {
        freq: usize,
    },
    LfNoise2 {
        freq: usize,
    },
    Crackle {
        param: usize,
    },

    // --- Filters and dynamics ---
    Lpf {
        input: usize,
        freq: usize,
    },
    Hpf {
        input: usize,
        freq: usize,
    },
    Bpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Brf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Rlpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Rhpf {
        input: usize,
        freq: usize,
        rq: usize,
    },
    BPeakEq {
        input: usize,
        freq: usize,
        rq: usize,
        db: usize,
    },
    BLowShelf {
        input: usize,
        freq: usize,
        rs: usize,
        db: usize,
    },
    BHiShelf {
        input: usize,
        freq: usize,
        rs: usize,
        db: usize,
    },
    BAllPass {
        input: usize,
        freq: usize,
        rq: usize,
    },
    Hpz1(usize),
    Lpz1(usize),
    Hpz2(usize),
    Lpz2(usize),
    Bpz2(usize),
    Brz2(usize),
    Delay1(usize),
    Delay2(usize),
    Hasher(usize),
    MantissaMask {
        input: usize,
        bits: usize,
    },
    Integrator {
        input: usize,
        coef: usize,
    },
    Slope(usize),
    Resonz {
        input: usize,
        freq: usize,
        bwr: usize,
    },
    Ringz {
        input: usize,
        freq: usize,
        decay: usize,
    },
    Formlet {
        input: usize,
        freq: usize,
        attack: usize,
        decay: usize,
    },
    MoogFF {
        input: usize,
        freq: usize,
        gain: usize,
    },
    OnePole {
        input: usize,
        coef: usize,
    },
    OneZero {
        input: usize,
        coef: usize,
    },
    TwoZero {
        input: usize,
        freq: usize,
        radius: usize,
    },
    TwoPole {
        input: usize,
        freq: usize,
        radius: usize,
    },
    Fos {
        input: usize,
        a0: usize,
        a1: usize,
        b1: usize,
    },
    Sos {
        input: usize,
        a0: usize,
        a1: usize,
        a2: usize,
        b1: usize,
        b2: usize,
    },
    Median {
        input: usize,
        length: u8,
    },
    Spring {
        input: usize,
        spring: usize,
        damp: usize,
    },
    TBall {
        input: usize,
        gravity: usize,
        damp: usize,
        friction: usize,
    },
    LeakDc {
        input: usize,
        coef: usize,
    },
    Limiter {
        input: usize,
        level: usize,
        dur: usize,
        normalize: bool,
    },
    Compander {
        input: usize,
        control: usize,
        thresh: usize,
        slope_below: usize,
        slope_above: usize,
        clamp_time: usize,
        relax_time: usize,
    },

    // --- Delays, reverbs, smoothing, and spatial ---
    Delay {
        input: usize,
        maxdelay: f64,
        time: usize,
    },
    Comb {
        input: usize,
        maxdelay: f64,
        delay: usize,
        decay: usize,
    },
    Allpass {
        input: usize,
        maxdelay: f64,
        delay: usize,
        decay: usize,
    },
    FreeVerb {
        input: usize,
        mix: usize,
        room: usize,
        damp: usize,
    },
    GVerb {
        input: usize,
        roomsize: usize,
        revtime: usize,
        damping: usize,
        drylevel: usize,
        earlyref: usize,
        tail: usize,
        channel: u8,
    },
    Lag {
        input: usize,
        time: usize,
        order: u8,
    },
    LagUD {
        input: usize,
        up: usize,
        down: usize,
    },
    Slew {
        input: usize,
        up: usize,
        down: usize,
    },
    FreqShift {
        input: usize,
        freq: usize,
        phase: usize,
    },
    Hilbert {
        input: usize,
        imag: bool,
    },
    XFade2 {
        a: usize,
        b: usize,
        pan: usize,
        level: usize,
    },
    LinXFade2 {
        a: usize,
        b: usize,
        pan: usize,
        level: usize,
    },
    PitchShift {
        input: usize,
        window_size: usize,
        pitch_ratio: usize,
    },
    Select {
        which: usize,
        inputs: Vec<usize>,
        crossfade: bool,
    },

    // --- Envelopes, triggers, and demand ---
    EnvGen {
        shape: Arc<EnvShape>,
        gate: Option<usize>,
        time_scale: Option<usize>,
        done_action: u8,
    },
    Linen {
        gate: usize,
        attack: usize,
        sus_level: usize,
        release: usize,
        done_action: u8,
    },
    Decay {
        input: usize,
        decay: usize,
    },
    Decay2 {
        input: usize,
        attack: usize,
        decay: usize,
    },
    Line {
        start: usize,
        end: usize,
        dur: usize,
        exp: bool,
        done_action: u8,
    },
    Impulse {
        freq: usize,
        phase: usize,
    },
    PulseDivider {
        trig: usize,
        div: usize,
        start: usize,
    },
    PulseCount {
        trig: usize,
        reset: usize,
    },
    CoinGate {
        prob: usize,
        trig: usize,
    },
    Changed {
        input: usize,
        threshold: usize,
    },
    TDelay {
        trig: usize,
        dur: usize,
    },
    InRange {
        input: usize,
        lo: usize,
        hi: usize,
    },
    DetectSilence {
        input: usize,
        amp: usize,
        time: usize,
        done_action: u8,
    },
    FreeSelf {
        trig: usize,
    },
    FreeSelfWhenDone {
        src: usize,
    },
    DegreeToKey {
        bufnum: usize,
        input: usize,
        octave: usize,
    },
    Schmidt {
        input: usize,
        lo: usize,
        hi: usize,
    },
    Amplitude {
        input: usize,
        attack: usize,
        release: usize,
    },
    Peak {
        input: usize,
        trig: usize,
    },
    RunningMax {
        input: usize,
        trig: usize,
    },
    RunningMin {
        input: usize,
        trig: usize,
    },
    RunningSum {
        input: usize,
        num_samples: usize,
    },
    AmpCompA {
        freq: usize,
        root: usize,
        min_amp: usize,
        root_amp: usize,
    },
    PeakFollower {
        input: usize,
        decay: usize,
    },
    ZeroCrossing {
        input: usize,
    },
    TWindex {
        trig: usize,
        weights: Vec<usize>,
        normalize: bool,
    },
    Phasor {
        trig: usize,
        rate: usize,
        start: usize,
        end: usize,
        reset_pos: usize,
    },
    Sweep {
        trig: usize,
        rate: usize,
    },
    Latch {
        input: usize,
        trig: usize,
    },
    GateUgen {
        input: usize,
        trig: usize,
    },
    Trig {
        input: usize,
        dur: usize,
        latch_amp: bool,
    },
    T2K {
        input: usize,
    },
    T2A {
        input: usize,
    },
    Stepper {
        trig: usize,
        reset: usize,
        min: usize,
        max: usize,
        step: usize,
        resetval: usize,
    },
    ToggleFF {
        trig: usize,
    },
    SetResetFF {
        trig: usize,
        reset: usize,
    },
    Timer {
        trig: usize,
    },
    Demand {
        trig: usize,
        reset: usize,
        spec: Arc<DemandSpec>,
    },
    Duty {
        dur_spec: Arc<DemandSpec>,
        level_spec: Arc<DemandSpec>,
        reset: usize,
        trigger_mode: bool,
        done_action: u8,
    },
    SampleRate,
    SampleDur,
    ControlRate,
    ControlDur,

    // --- Buffers, buses, and local feedback ---
    PlayBuf {
        bufnum: usize,
        rate: usize,
        trig: usize,
        start_pos: usize,
        loop_flag: usize,
        done_action: u8,
    },
    BufRd {
        bufnum: usize,
        phase: usize,
        loop_flag: usize,
    },
    RecordBuf {
        input: usize,
        bufnum: usize,
        offset: usize,
        rec_level: usize,
        pre_level: usize,
        run: usize,
        loop_flag: usize,
        trig: usize,
        done_action: u8,
    },
    BufWr {
        input: usize,
        bufnum: usize,
        phase: usize,
        loop_flag: usize,
    },
    BufFrames {
        bufnum: usize,
    },
    BufRateScale {
        bufnum: usize,
    },
    BufDur {
        bufnum: usize,
    },
    BufSampleRate {
        bufnum: usize,
    },
    LocalIn {
        channel: usize,
        default: f64,
    },
    LocalOut {
        channel: usize,
        input: usize,
    },
    In {
        bus: usize,
        channel: usize,
        is_control: bool,
    },
    /// Read directly from a compile-time fixed bus index (used by proxy/bus routing).
    InBus {
        bus: usize,
        channel: usize,
        is_control: bool,
    },
    InFeedback {
        bus: usize,
        channel: usize,
    },
    OutBus {
        bus: usize,
        channel: usize,
        input: usize,
        mode: BusOutMode,
        xfade: Option<usize>,
        is_control: bool,
    },
    /// Input feed for JITLib `Ndef(\fx)[1] = \filter -> { |in| ... }` chains.
    FilterInput {
        channel: usize,
    },
}

/// One node in a [`SynthGraph`].
#[derive(Clone, Debug, PartialEq)]
pub struct UgenNode {
    pub rate: Rate,
    pub op: UgenOp,
}

/// Flat topological UGen graph producing mono/stereo outputs and optional bus writes.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthGraph {
    pub nodes: Vec<UgenNode>,
    pub outputs: Vec<usize>,
    /// True when the graph writes to an explicit non-zero bus via `OutBus`.
    pub writes_explicit_bus: bool,
    /// Optional explicit default for `freq` declared by the block/SynthDef signature.
    pub(crate) default_freq: Option<f64>,
    /// Optional explicit default for `gate` declared by the block/SynthDef signature.
    pub(crate) default_gate: Option<f64>,
}

impl SynthGraph {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            outputs: Vec::new(),
            writes_explicit_bus: false,
            default_freq: None,
            default_gate: None,
        }
    }

    pub fn push(&mut self, rate: Rate, op: UgenOp) -> Result<usize, String> {
        if self.nodes.len() >= MAX_GRAPH_NODES {
            return Err(format!(
                "supercollider: synth graph exceeds {MAX_GRAPH_NODES} UGen nodes"
            ));
        }
        match &op {
            UgenOp::Select { inputs, .. } if inputs.len() > MAX_SELECT_INPUTS => {
                return Err(format!(
                    "supercollider: Select input count exceeds {MAX_SELECT_INPUTS}"
                ));
            }
            UgenOp::TWindex { weights, .. } if weights.len() > MAX_SELECT_INPUTS => {
                return Err(format!(
                    "supercollider: TWindex weight count exceeds {MAX_SELECT_INPUTS}"
                ));
            }
            UgenOp::Klank { modes, .. } if modes.len() > MAX_KLANK_MODES => {
                return Err(format!(
                    "supercollider: Klank mode count exceeds {MAX_KLANK_MODES}"
                ));
            }
            UgenOp::EnvGen { shape, .. } if shape.segment_count() > MAX_ENV_SEGMENTS => {
                return Err(format!(
                    "supercollider: Env segment count exceeds {MAX_ENV_SEGMENTS}"
                ));
            }
            UgenOp::Demand { spec, .. }
                if spec.depth_capped(MAX_DEMAND_DEPTH + 1) > MAX_DEMAND_DEPTH
                    || spec.node_count_capped(MAX_DEMAND_NODES + 1) > MAX_DEMAND_NODES =>
            {
                return Err("supercollider: Demand graph exceeds size limit".to_owned());
            }
            UgenOp::Duty {
                dur_spec,
                level_spec,
                ..
            } if dur_spec.depth_capped(MAX_DEMAND_DEPTH + 1) > MAX_DEMAND_DEPTH
                || level_spec.depth_capped(MAX_DEMAND_DEPTH + 1) > MAX_DEMAND_DEPTH
                || dur_spec
                    .node_count_capped(MAX_DEMAND_NODES + 1)
                    .saturating_add(level_spec.node_count_capped(MAX_DEMAND_NODES + 1))
                    > MAX_DEMAND_NODES =>
            {
                return Err("supercollider: Duty demand graph exceeds size limit".to_owned());
            }
            _ => {}
        }
        let idx = self.nodes.len();
        let mut forward_ref = false;
        op.for_each_input(|inp| {
            if inp >= idx {
                forward_ref = true;
            }
        });
        if forward_ref {
            return Err(
                "supercollider: synth graph node references a non-earlier input".to_owned(),
            );
        }
        self.nodes.push(UgenNode { rate, op });
        Ok(idx)
    }

    /// Collect all distinct named control parameters referenced in this graph.
    pub fn param_names(&self) -> Vec<(String, f64)> {
        let mut out: Vec<(String, f64)> = Vec::new();
        for node in &self.nodes {
            if let UgenOp::Param { name, default } = &node.op
                && !out.iter().any(|(existing, _)| existing == name)
            {
                out.push((name.clone(), *default));
            }
        }
        out
    }
}

impl Default for SynthGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// Compiled `SynthDef(\name, { ... }).add` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthDef {
    pub name: String,
    pub controls: Vec<(String, f64)>,
    pub graph: SynthGraph,
}

/// Helper visiting every node index read by a [`UgenOp`].
impl UgenOp {
    pub(crate) fn for_each_input(&self, mut f: impl FnMut(usize)) {
        match self {
            UgenOp::Const(_)
            | UgenOp::Freq
            | UgenOp::Gate
            | UgenOp::Param { .. }
            | UgenOp::SampleRate
            | UgenOp::SampleDur
            | UgenOp::ControlRate
            | UgenOp::ControlDur
            | UgenOp::WhiteNoise
            | UgenOp::PinkNoise
            | UgenOp::BrownNoise
            | UgenOp::GrayNoise
            | UgenOp::ClipNoise
            | UgenOp::LocalIn { .. }
            | UgenOp::InBus { .. }
            | UgenOp::FilterInput { .. } => {}
            UgenOp::Neg(a)
            | UgenOp::Abs(a)
            | UgenOp::Sqrt(a)
            | UgenOp::Sin(a)
            | UgenOp::Cos(a)
            | UgenOp::Tan(a)
            | UgenOp::Exp(a)
            | UgenOp::Log(a)
            | UgenOp::Log2(a)
            | UgenOp::Log10(a)
            | UgenOp::Tanh(a)
            | UgenOp::Hpz1(a)
            | UgenOp::Lpz1(a)
            | UgenOp::Hpz2(a)
            | UgenOp::Lpz2(a)
            | UgenOp::Bpz2(a)
            | UgenOp::Brz2(a)
            | UgenOp::Delay1(a)
            | UgenOp::Delay2(a)
            | UgenOp::Hasher(a)
            | UgenOp::Hilbert { input: a, .. }
            | UgenOp::RunningSum { input: a, .. }
            | UgenOp::Slope(a)
            | UgenOp::SoftClip(a)
            | UgenOp::MidiCps(a)
            | UgenOp::CpsMidi(a)
            | UgenOp::MidiRatio(a)
            | UgenOp::DbAmp(a)
            | UgenOp::AmpDb(a)
            | UgenOp::Sign(a)
            | UgenOp::Atan(a)
            | UgenOp::Distort(a)
            | UgenOp::Floor(a)
            | UgenOp::Ceil(a)
            | UgenOp::Frac(a)
            | UgenOp::Saw { freq: a }
            | UgenOp::LfSaw { freq: a }
            | UgenOp::LfTri { freq: a }
            | UgenOp::Dust { density: a }
            | UgenOp::Dust2 { density: a }
            | UgenOp::LfNoise0 { freq: a }
            | UgenOp::LfClipNoise { freq: a }
            | UgenOp::LfNoise1 { freq: a }
            | UgenOp::LfNoise2 { freq: a }
            | UgenOp::Crackle { param: a }
            | UgenOp::ToggleFF { trig: a }
            | UgenOp::Timer { trig: a }
            | UgenOp::T2K { input: a }
            | UgenOp::T2A { input: a }
            | UgenOp::ZeroCrossing { input: a }
            | UgenOp::Median { input: a, .. }
            | UgenOp::FreeSelf { trig: a }
            | UgenOp::FreeSelfWhenDone { src: a }
            | UgenOp::BufFrames { bufnum: a }
            | UgenOp::BufRateScale { bufnum: a }
            | UgenOp::BufDur { bufnum: a }
            | UgenOp::BufSampleRate { bufnum: a }
            | UgenOp::Duty { reset: a, .. }
            | UgenOp::LocalOut { input: a, .. }
            | UgenOp::In { bus: a, .. }
            | UgenOp::InFeedback { bus: a, .. } => f(*a),
            UgenOp::Add(a, b)
            | UgenOp::Integrator { input: a, coef: b }
            | UgenOp::Shaper {
                bufnum: a,
                input: b,
            }
            | UgenOp::MantissaMask { input: a, bits: b }
            | UgenOp::SetResetFF { trig: a, reset: b }
            | UgenOp::PulseCount { trig: a, reset: b }
            | UgenOp::CoinGate { prob: a, trig: b }
            | UgenOp::Changed {
                input: a,
                threshold: b,
            }
            | UgenOp::TDelay { trig: a, dur: b }
            | UgenOp::LfPar { freq: a, iphase: b }
            | UgenOp::LfCub { freq: a, iphase: b }
            | UgenOp::OneZero { input: a, coef: b }
            | UgenOp::Peak { input: a, trig: b }
            | UgenOp::RunningMax { input: a, trig: b }
            | UgenOp::RunningMin { input: a, trig: b }
            | UgenOp::PeakFollower { input: a, decay: b }
            | UgenOp::Sub(a, b)
            | UgenOp::Mul(a, b)
            | UgenOp::Div(a, b)
            | UgenOp::Mod(a, b)
            | UgenOp::Pow(a, b)
            | UgenOp::Min(a, b)
            | UgenOp::Max(a, b)
            | UgenOp::Fold(a, b)
            | UgenOp::Clip(a, b)
            | UgenOp::Wrap(a, b)
            | UgenOp::Round(a, b)
            | UgenOp::SinOsc { freq: a, phase: b }
            | UgenOp::SinOscFB {
                freq: a,
                feedback: b,
            }
            | UgenOp::Pulse { freq: a, width: b }
            | UgenOp::LfPulse { freq: a, width: b }
            | UgenOp::VarSaw { freq: a, width: b }
            | UgenOp::SyncSaw {
                sync_freq: a,
                saw_freq: b,
            }
            | UgenOp::Blip {
                freq: a,
                numharm: b,
            }
            | UgenOp::Lpf { input: a, freq: b }
            | UgenOp::Hpf { input: a, freq: b }
            | UgenOp::OnePole { input: a, coef: b }
            | UgenOp::LeakDc { input: a, coef: b }
            | UgenOp::Delay {
                input: a, time: b, ..
            }
            | UgenOp::Lag {
                input: a, time: b, ..
            }
            | UgenOp::Decay { input: a, decay: b }
            | UgenOp::Impulse { freq: a, phase: b }
            | UgenOp::Sweep { trig: a, rate: b }
            | UgenOp::Latch { input: a, trig: b }
            | UgenOp::GateUgen { input: a, trig: b }
            | UgenOp::Trig {
                input: a, dur: b, ..
            }
            | UgenOp::Demand {
                trig: a, reset: b, ..
            } => {
                f(*a);
                f(*b);
            }
            UgenOp::Range {
                input: a,
                lo: b,
                hi: c,
                ..
            }
            | UgenOp::PmOsc {
                carfreq: a,
                modfreq: b,
                pmindex: c,
            }
            | UgenOp::Formant {
                fundfreq: a,
                formfreq: b,
                bwfreq: c,
            }
            | UgenOp::Osc {
                bufnum: a,
                freq: b,
                phase: c,
            }
            | UgenOp::VOsc {
                bufpos: a,
                freq: b,
                phase: c,
            }
            | UgenOp::Klank {
                input: a,
                freq_scale: b,
                decay_scale: c,
                ..
            }
            | UgenOp::GrainSin {
                trig: a,
                dur: b,
                freq: c,
            }
            | UgenOp::TRand {
                lo: a,
                hi: b,
                trig: c,
                ..
            }
            | UgenOp::Bpf {
                input: a,
                freq: b,
                rq: c,
            }
            | UgenOp::Brf {
                input: a,
                freq: b,
                rq: c,
            }
            | UgenOp::Rlpf {
                input: a,
                freq: b,
                rq: c,
            }
            | UgenOp::Rhpf {
                input: a,
                freq: b,
                rq: c,
            }
            | UgenOp::Resonz {
                input: a,
                freq: b,
                bwr: c,
            }
            | UgenOp::Ringz {
                input: a,
                freq: b,
                decay: c,
            }
            | UgenOp::MoogFF {
                input: a,
                freq: b,
                gain: c,
            }
            | UgenOp::Limiter {
                input: a,
                level: b,
                dur: c,
                ..
            }
            | UgenOp::Comb {
                input: a,
                delay: b,
                decay: c,
                ..
            }
            | UgenOp::Allpass {
                input: a,
                delay: b,
                decay: c,
                ..
            }
            | UgenOp::LagUD {
                input: a,
                up: b,
                down: c,
            }
            | UgenOp::Slew {
                input: a,
                up: b,
                down: c,
            }
            | UgenOp::FreqShift {
                input: a,
                freq: b,
                phase: c,
            }
            | UgenOp::PitchShift {
                input: a,
                window_size: b,
                pitch_ratio: c,
            }
            | UgenOp::BAllPass {
                input: a,
                freq: b,
                rq: c,
            }
            | UgenOp::Decay2 {
                input: a,
                attack: b,
                decay: c,
            }
            | UgenOp::Line {
                start: a,
                end: b,
                dur: c,
                ..
            }
            | UgenOp::PulseDivider {
                trig: a,
                div: b,
                start: c,
            }
            | UgenOp::Schmidt {
                input: a,
                lo: b,
                hi: c,
            }
            | UgenOp::Amplitude {
                input: a,
                attack: b,
                release: c,
            }
            | UgenOp::InRange {
                input: a,
                lo: b,
                hi: c,
            }
            | UgenOp::DetectSilence {
                input: a,
                amp: b,
                time: c,
                ..
            }
            | UgenOp::DegreeToKey {
                bufnum: a,
                input: b,
                octave: c,
            }
            | UgenOp::TwoZero {
                input: a,
                freq: b,
                radius: c,
            }
            | UgenOp::TwoPole {
                input: a,
                freq: b,
                radius: c,
            }
            | UgenOp::Spring {
                input: a,
                spring: b,
                damp: c,
            }
            | UgenOp::BufRd {
                bufnum: a,
                phase: b,
                loop_flag: c,
            } => {
                f(*a);
                f(*b);
                f(*c);
            }
            UgenOp::BPeakEq {
                input: a,
                freq: b,
                rq: c,
                db: d,
            }
            | UgenOp::AmpCompA {
                freq: a,
                root: b,
                min_amp: c,
                root_amp: d,
            }
            | UgenOp::LfGauss {
                duration: a,
                width: b,
                iphase: c,
                loop_flag: d,
                ..
            }
            | UgenOp::BLowShelf {
                input: a,
                freq: b,
                rs: c,
                db: d,
            }
            | UgenOp::BHiShelf {
                input: a,
                freq: b,
                rs: c,
                db: d,
            }
            | UgenOp::Formlet {
                input: a,
                freq: b,
                attack: c,
                decay: d,
            }
            | UgenOp::FreeVerb {
                input: a,
                mix: b,
                room: c,
                damp: d,
            }
            | UgenOp::XFade2 {
                a,
                b,
                pan: c,
                level: d,
            }
            | UgenOp::LinXFade2 {
                a,
                b,
                pan: c,
                level: d,
            }
            | UgenOp::Linen {
                gate: a,
                attack: b,
                sus_level: c,
                release: d,
                ..
            }
            | UgenOp::BufWr {
                input: a,
                bufnum: b,
                phase: c,
                loop_flag: d,
            }
            | UgenOp::Fos {
                input: a,
                a0: b,
                a1: c,
                b1: d,
            }
            | UgenOp::TBall {
                input: a,
                gravity: b,
                damp: c,
                friction: d,
            } => {
                f(*a);
                f(*b);
                f(*c);
                f(*d);
            }
            UgenOp::LinExp {
                input: a,
                srclo: b,
                srchi: c,
                dstlo: d,
                dsthi: e,
            }
            | UgenOp::LinLin {
                input: a,
                srclo: b,
                srchi: c,
                dstlo: d,
                dsthi: e,
            }
            | UgenOp::ExpLin {
                input: a,
                srclo: b,
                srchi: c,
                dstlo: d,
                dsthi: e,
            }
            | UgenOp::ExpExp {
                input: a,
                srclo: b,
                srchi: c,
                dstlo: d,
                dsthi: e,
            }
            | UgenOp::Pluck {
                input: a,
                trig: b,
                delay: c,
                decay: d,
                coef: e,
                ..
            }
            | UgenOp::GrainBuf {
                trig: a,
                dur: b,
                bufnum: c,
                rate: d,
                pos: e,
            }
            | UgenOp::GrainFM {
                trig: a,
                dur: b,
                car_freq: c,
                mod_freq: d,
                index: e,
            }
            | UgenOp::Phasor {
                trig: a,
                rate: b,
                start: c,
                end: d,
                reset_pos: e,
            }
            | UgenOp::PlayBuf {
                bufnum: a,
                rate: b,
                trig: c,
                start_pos: d,
                loop_flag: e,
                ..
            } => {
                f(*a);
                f(*b);
                f(*c);
                f(*d);
                f(*e);
            }
            UgenOp::Stepper {
                trig: a,
                reset: b,
                min: c,
                max: d,
                step: e,
                resetval: g,
            }
            | UgenOp::LinCurve {
                input: a,
                srclo: b,
                srchi: c,
                dstlo: d,
                dsthi: e,
                curve: g,
                ..
            }
            | UgenOp::Sos {
                input: a,
                a0: b,
                a1: c,
                a2: d,
                b1: e,
                b2: g,
            } => {
                f(*a);
                f(*b);
                f(*c);
                f(*d);
                f(*e);
                f(*g);
            }
            UgenOp::GVerb {
                input,
                roomsize,
                revtime,
                damping,
                drylevel,
                earlyref,
                tail,
                ..
            } => {
                f(*input);
                f(*roomsize);
                f(*revtime);
                f(*damping);
                f(*drylevel);
                f(*earlyref);
                f(*tail);
            }
            UgenOp::Chaos {
                freq,
                p1,
                p2,
                p3,
                p4,
                ..
            } => {
                f(*freq);
                f(*p1);
                f(*p2);
                f(*p3);
                f(*p4);
            }
            UgenOp::TWindex { trig, weights, .. } => {
                f(*trig);
                for &w in weights {
                    f(w);
                }
            }
            UgenOp::RecordBuf {
                input,
                bufnum,
                offset,
                rec_level,
                pre_level,
                run,
                loop_flag,
                trig,
                ..
            } => {
                f(*input);
                f(*bufnum);
                f(*offset);
                f(*rec_level);
                f(*pre_level);
                f(*run);
                f(*loop_flag);
                f(*trig);
            }
            UgenOp::Compander {
                input: a,
                control: b,
                thresh: c,
                slope_below: d,
                slope_above: e,
                clamp_time: g,
                relax_time: h,
            } => {
                f(*a);
                f(*b);
                f(*c);
                f(*d);
                f(*e);
                f(*g);
                f(*h);
            }
            UgenOp::Select { which, inputs, .. } => {
                f(*which);
                for &id in inputs {
                    f(id);
                }
            }
            UgenOp::EnvGen {
                shape,
                gate,
                time_scale,
                ..
            } => {
                if let EnvShape::DynamicSegments { levels, times, .. } = shape.as_ref() {
                    for p in levels.iter().chain(times.iter()) {
                        if let EnvParam::Node(id) = *p {
                            f(id);
                        }
                    }
                }
                if let Some(g) = gate {
                    f(*g);
                }
                if let Some(ts) = time_scale {
                    f(*ts);
                }
            }
            UgenOp::OutBus {
                bus, input, xfade, ..
            } => {
                f(*bus);
                f(*input);
                if let Some(x) = xfade {
                    f(*x);
                }
            }
        }
    }
}
