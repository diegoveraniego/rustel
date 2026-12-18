use super::*;

/// Preallocated circular delay buffer for `Delay`, `Comb`, `Allpass`, and `Pluck`.
#[derive(Clone, Debug)]
pub(super) struct DelayRing {
    pub(super) buf: Vec<f64>,
    pub(super) write: usize,
    pub(super) written: usize,
    pub(super) lp: f64,
}

impl DelayRing {
    pub(super) fn new(max_samples: usize) -> Self {
        let cap = max_samples.clamp(4, (MAX_DELAY_SECS * MAX_SAMPLE_RATE) as usize);
        Self {
            buf: vec![0.0; cap],
            write: 0,
            written: 0,
            lp: 0.0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.write = 0;
        self.written = 0;
        self.lp = 0.0;
    }

    #[inline]
    pub(super) fn read_linear(&self, delay_samples: f64) -> f64 {
        let len = self.buf.len();
        let max_d = (len - 2) as f64;
        let d = finite_or(delay_samples, 1.0).clamp(1.0, max_d);
        let d_int = d.floor() as usize;
        let frac = d - d_int as f64;
        let idx0 = (self.write + len - d_int) % len;
        let idx1 = (idx0 + len - 1) % len;
        let s0 = if d_int <= self.written {
            self.buf[idx0]
        } else {
            0.0
        };
        let s1 = if d_int < self.written {
            self.buf[idx1]
        } else {
            0.0
        };
        s0 + (s1 - s0) * frac
    }

    #[inline]
    pub(super) fn read_head(&self) -> f64 {
        if self.written < self.buf.len() {
            0.0
        } else {
            self.buf[self.write]
        }
    }

    #[inline]
    pub(super) fn push(&mut self, value: f64) {
        self.buf[self.write] = sanitize(value);
        self.write += 1;
        if self.write >= self.buf.len() {
            self.write = 0;
        }
        if self.written < self.buf.len() {
            self.written += 1;
        }
    }
}

/// Preallocated Jezar 8-comb + 4-allpass Schroeder/Moorer reverb bank matching SuperCollider `FreeVerb`.
#[derive(Clone, Debug)]
pub(super) struct SchroederReverb {
    pub(super) combs: [DelayRing; 8],
    pub(super) allpasses: [DelayRing; 4],
}

impl SchroederReverb {
    const BASE_COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
    const BASE_APS: [usize; 4] = [556, 441, 341, 225];

    fn scaled_len(base: usize, spread_offset: usize, scale: f64) -> usize {
        let max_cap = (MAX_DELAY_SECS * MAX_SAMPLE_RATE) as usize;
        (((base + spread_offset) as f64 * scale).round() as usize).clamp(8, max_cap)
    }

    pub(super) fn required_samples(sample_rate: f64, spread_offset: usize) -> usize {
        let scale = (finite_or(sample_rate, 48_000.0) / 44_100.0).clamp(0.25, 4.5);
        let comb_sum: usize = Self::BASE_COMBS
            .iter()
            .map(|&n| Self::scaled_len(n, spread_offset, scale))
            .sum();
        let ap_sum: usize = Self::BASE_APS
            .iter()
            .map(|&n| Self::scaled_len(n, spread_offset, scale))
            .sum();
        comb_sum.saturating_add(ap_sum)
    }

    pub(super) fn new(sample_rate: f64, spread_offset: usize) -> Self {
        let scale = (finite_or(sample_rate, 48_000.0) / 44_100.0).clamp(0.25, 4.5);
        Self {
            combs: Self::BASE_COMBS
                .map(|n| DelayRing::new(Self::scaled_len(n, spread_offset, scale))),
            allpasses: Self::BASE_APS
                .map(|n| DelayRing::new(Self::scaled_len(n, spread_offset, scale))),
        }
    }

    pub(super) fn reset(&mut self) {
        for c in &mut self.combs {
            c.reset();
        }
        for a in &mut self.allpasses {
            a.reset();
        }
    }

    #[inline]
    pub(super) fn process(&mut self, input: f64, room: f64, damp: f64) -> f64 {
        let fb = (finite_or(room, 0.5).clamp(0.0, 1.0) * 0.28 + 0.70).clamp(0.0, 0.99);
        let d = finite_or(damp, 0.5).clamp(0.0, 1.0) * 0.4;
        let d1 = 1.0 - d;
        let in_scaled = finite_or(input, 0.0) * 0.015;
        let mut sum = 0.0;
        for comb in &mut self.combs {
            let y = comb.read_head();
            comb.lp = sanitize(y * d1 + comb.lp * d);
            comb.push(in_scaled + comb.lp * fb);
            sum += y;
        }
        let mut out = sum;
        for ap in &mut self.allpasses {
            let bufout = ap.read_head();
            let next = -out + bufout;
            ap.push(out + bufout * 0.5);
            out = next;
        }
        sanitize(out)
    }
}

/// Preallocated modal filter state for one `Klank` resonator mode.
#[derive(Clone, Copy, Debug)]
pub(super) struct ResonatorState {
    pub(super) y1: f64,
    pub(super) y2: f64,
    pub(super) last_freq: f64,
    pub(super) last_decay: f64,
    pub(super) last_sr: f64,
    pub(super) b1: f64,
    pub(super) b2: f64,
}

impl Default for ResonatorState {
    fn default() -> Self {
        Self {
            y1: 0.0,
            y2: 0.0,
            last_freq: f64::NAN,
            last_decay: f64::NAN,
            last_sr: f64::NAN,
            b1: 0.0,
            b2: 0.0,
        }
    }
}

/// Per-node demand stream slot preallocated for `Demand` and `Duty`.
#[derive(Clone, Copy, Debug)]
pub(super) struct DemandSlot {
    pub(super) val: f64,
    pub(super) last_idx: usize,
    pub(super) exhausted: bool,
}

impl Default for DemandSlot {
    fn default() -> Self {
        Self {
            val: 0.0,
            last_idx: usize::MAX,
            exhausted: false,
        }
    }
}

/// Preallocated 2x4-stage Hilbert allpass pair for `FreqShift` SSB frequency shifting.
#[derive(Clone, Debug, Default)]
pub(super) struct HilbertState {
    /// 4 second-order allpass stages for I (real) branch: `[x1, x2, y1, y2]`.
    pub(super) i_stages: [[f64; 4]; 4],
    /// 4 second-order allpass stages for Q (imag) branch: `[x1, x2, y1, y2]`.
    pub(super) q_stages: [[f64; 4]; 4],
    /// 1-sample delay on Q branch to align Hilbert phase.
    pub(super) q_delay: f64,
}

impl HilbertState {
    const I_COEF: [f64; 4] = [
        0.4021921162426,
        0.8561710882420,
        0.9722909545651,
        0.9952884791278,
    ];
    const Q_COEF: [f64; 4] = [0.6923878, 0.9360654322959, 0.9882295226860, 0.9987488452737];

    pub(super) fn reset(&mut self) {
        self.i_stages = [[0.0; 4]; 4];
        self.q_stages = [[0.0; 4]; 4];
        self.q_delay = 0.0;
    }

    #[inline]
    pub(super) fn process(&mut self, x: f64) -> (f64, f64) {
        let mut xi = x;
        for (stage, &a) in self.i_stages.iter_mut().zip(Self::I_COEF.iter()) {
            let a2 = a * a;
            let y = a2 * (xi + stage[3]) - stage[1];
            stage[1] = stage[0];
            stage[0] = xi;
            stage[3] = stage[2];
            stage[2] = sanitize(y);
            xi = stage[2];
        }
        let mut xq = x;
        for (stage, &a) in self.q_stages.iter_mut().zip(Self::Q_COEF.iter()) {
            let a2 = a * a;
            let y = a2 * (xq + stage[3]) - stage[1];
            stage[1] = stage[0];
            stage[0] = xq;
            stage[3] = stage[2];
            stage[2] = sanitize(y);
            xq = stage[2];
        }
        let q = self.q_delay;
        self.q_delay = xq;
        (xi, q)
    }
}

/// Per-node runtime state preallocated inside [`DspGraph`].
#[derive(Clone, Debug)]
pub(super) struct NodeState {
    pub(super) phase: f64,
    pub(super) phase2: f64,
    pub(super) z1: f64,
    pub(super) z2: f64,
    pub(super) z3: f64,
    pub(super) z4: f64,
    pub(super) x1: f64,
    pub(super) x2: f64,
    /// Cached filter coefficients (biquad / MoogFF) so constant parameters avoid per-sample trig.
    pub(super) bq_freq: f64,
    pub(super) bq_q: f64,
    pub(super) bq_db: f64,
    pub(super) bq_sr: f64,
    pub(super) bq_b0: f64,
    pub(super) bq_b1: f64,
    pub(super) bq_b2: f64,
    pub(super) bq_a1: f64,
    pub(super) bq_a2: f64,
    pub(super) env_time: f64,
    pub(super) env_release_time: f64,
    pub(super) env_release_level: f64,
    pub(super) released: bool,
    pub(super) node_done: bool,
    pub(super) prev_trig: f64,
    pub(super) counter: usize,
    pub(super) rng: u64,
    pub(super) held: f64,
    pub(super) prev_held: f64,
    pub(super) next_held: f64,
    /// Optional preallocated delay ring (only allocated for Delay/Comb/Allpass/Pluck nodes).
    pub(super) delay: Option<DelayRing>,
    /// Optional preallocated reverb bank (only allocated for FreeVerb/GVerb nodes).
    pub(super) reverb: Option<Box<SchroederReverb>>,
    /// Optional preallocated modal bank states (only allocated for Klank nodes).
    pub(super) resonators: Vec<ResonatorState>,
    /// Optional preallocated Hilbert allpass state (only allocated for FreqShift nodes).
    pub(super) hilbert: Option<Box<HilbertState>>,
    /// Preallocated per-subnode demand stream slots (only for `Demand` / `Duty` nodes).
    pub(super) demand_slots: Vec<DemandSlot>,
}

impl NodeState {
    pub(super) fn new(
        seed: usize,
        op: &UgenOp,
        sample_rate: f64,
        delay_budget: &mut usize,
    ) -> Self {
        let mut s = Self {
            phase: 0.0,
            phase2: 0.0,
            z1: 0.0,
            z2: 0.0,
            z3: 0.0,
            z4: 0.0,
            x1: 0.0,
            x2: 0.0,
            bq_freq: f64::NAN,
            bq_q: f64::NAN,
            bq_db: f64::NAN,
            bq_sr: f64::NAN,
            bq_b0: 1.0,
            bq_b1: 0.0,
            bq_b2: 0.0,
            bq_a1: 0.0,
            bq_a2: 0.0,
            env_time: 0.0,
            env_release_time: 0.0,
            env_release_level: 0.0,
            released: false,
            node_done: false,
            prev_trig: 0.0,
            counter: 0,
            rng: (seed as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15),
            held: 0.0,
            prev_held: 0.0,
            next_held: 0.0,
            delay: None,
            reverb: None,
            resonators: Vec::new(),
            hilbert: None,
            demand_slots: Vec::new(),
        };
        match op {
            UgenOp::Delay { maxdelay, .. }
            | UgenOp::Comb { maxdelay, .. }
            | UgenOp::Allpass { maxdelay, .. }
            | UgenOp::Pluck { maxdelay, .. } => {
                let secs = finite_or(*maxdelay, 0.2).clamp(0.005, MAX_DELAY_SECS);
                let wanted = ((secs * sample_rate).ceil() as usize + 8)
                    .min((MAX_DELAY_SECS * MAX_SAMPLE_RATE) as usize);
                if *delay_budget >= 4 {
                    let granted = wanted.min(*delay_budget);
                    *delay_budget -= granted;
                    s.delay = Some(DelayRing::new(granted));
                }
            }
            UgenOp::FreeVerb { .. } => {
                let spread = (seed * 23) % 79;
                let needed = SchroederReverb::required_samples(sample_rate, spread);
                if *delay_budget >= needed {
                    *delay_budget -= needed;
                    s.reverb = Some(Box::new(SchroederReverb::new(sample_rate, spread)));
                }
            }
            UgenOp::GVerb { channel, .. } => {
                let spread = (seed * 23 + if *channel == 1 { 37 } else { 0 }) % 79;
                let needed = SchroederReverb::required_samples(sample_rate, spread);
                if *delay_budget >= needed {
                    *delay_budget -= needed;
                    s.reverb = Some(Box::new(SchroederReverb::new(sample_rate, spread)));
                }
            }
            UgenOp::Klank { modes, .. } => {
                // Each `ResonatorState` occupies ~7 `f64` slots.
                const COST_PER_MODE: usize = 7;
                let wanted = modes.len().min(crate::ugen::MAX_KLANK_MODES);
                let granted = wanted.min(*delay_budget / COST_PER_MODE);
                *delay_budget -= granted * COST_PER_MODE;
                s.resonators = vec![ResonatorState::default(); granted];
            }
            UgenOp::FreqShift { .. } | UgenOp::Hilbert { .. } => {
                // `HilbertState` holds 33 `f64`s (264 bytes).
                const HILBERT_COST: usize = 33;
                if *delay_budget >= HILBERT_COST {
                    *delay_budget -= HILBERT_COST;
                    s.hilbert = Some(Box::default());
                }
            }
            UgenOp::PitchShift { .. } => {
                let wanted = ((sample_rate * 1.0).ceil() as usize + 8).min(65_536);
                if *delay_budget >= 256 {
                    let granted = wanted.min(*delay_budget);
                    *delay_budget -= granted;
                    s.delay = Some(DelayRing::new(granted));
                }
            }
            UgenOp::RunningSum { num_samples, .. } => {
                let wanted = (*num_samples).clamp(4, 65_536);
                if *delay_budget >= 4 {
                    let granted = wanted.min(*delay_budget);
                    *delay_budget -= granted;
                    s.delay = Some(DelayRing::new(granted));
                }
            }
            UgenOp::Demand { spec, .. } => {
                const COST_PER_SLOT: usize = 3;
                let wanted = spec.state_slot_count();
                let granted = wanted.min(*delay_budget / COST_PER_SLOT);
                *delay_budget -= granted * COST_PER_SLOT;
                s.demand_slots = vec![DemandSlot::default(); granted];
            }
            UgenOp::Duty {
                dur_spec,
                level_spec,
                ..
            } => {
                const COST_PER_SLOT: usize = 3;
                let wanted = dur_spec
                    .state_slot_count()
                    .saturating_add(level_spec.state_slot_count());
                let granted = wanted.min(*delay_budget / COST_PER_SLOT);
                *delay_budget -= granted * COST_PER_SLOT;
                s.demand_slots = vec![DemandSlot::default(); granted];
            }
            UgenOp::Crackle { .. } => {
                s.z1 = 0.3;
                s.z2 = 0.0;
            }
            _ => {}
        }
        s
    }

    pub(super) fn reset(&mut self, seed: usize, op: &UgenOp) {
        self.phase = 0.0;
        self.phase2 = 0.0;
        self.z1 = 0.0;
        self.z2 = 0.0;
        self.z3 = 0.0;
        self.z4 = 0.0;
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.bq_freq = f64::NAN;
        self.bq_q = f64::NAN;
        self.bq_db = f64::NAN;
        self.bq_sr = f64::NAN;
        self.env_time = 0.0;
        self.env_release_time = 0.0;
        self.env_release_level = 0.0;
        self.released = false;
        self.node_done = false;
        self.prev_trig = 0.0;
        self.counter = 0;
        self.rng = (seed as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.held = 0.0;
        self.prev_held = 0.0;
        self.next_held = 0.0;
        if let Some(d) = &mut self.delay {
            d.reset();
        }
        if let Some(r) = &mut self.reverb {
            r.reset();
        }
        for res in &mut self.resonators {
            *res = ResonatorState::default();
        }
        if let Some(h) = &mut self.hilbert {
            h.reset();
        }
        self.demand_slots.fill(DemandSlot::default());
        if matches!(op, UgenOp::Crackle { .. }) {
            self.z1 = 0.3;
        }
    }

    #[inline]
    pub(super) fn next_rand_u64(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    #[inline]
    pub(super) fn next_rand_bipolar(&mut self) -> f64 {
        let x = self.next_rand_u64();
        ((x >> 11) as f64 / ((1u64 << 53) as f64)) * 2.0 - 1.0
    }

    #[inline]
    pub(super) fn next_rand_unit(&mut self) -> f64 {
        self.next_rand_bipolar() * 0.5 + 0.5
    }
}
