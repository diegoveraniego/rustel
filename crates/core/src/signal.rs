/*
signal.rs - continuous control signals
Signal functions adapted from Strudel packages/core/signal.mjs.
Copyright (C) 2024 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use crate::host_value::{HostValue, Pointer};
use crate::rng::{RngMode, rand_at_time, rand_at_time_with_mode};
use crate::{NumberSignal, OrderedMap, Pattern, Value, signal, signal_static};
use rustel_fraction::Fraction;
use std::sync::{Arc, OnceLock};

fn saw_body(time: Fraction, _: &OrderedMap) -> f64 {
    time.to_f64().rem_euclid(1.0)
}

fn saw2_body(time: Fraction, _: &OrderedMap) -> f64 {
    time.to_f64().rem_euclid(1.0) * 2.0 - 1.0
}

fn isaw_body(time: Fraction, _: &OrderedMap) -> f64 {
    1.0 - time.to_f64().rem_euclid(1.0)
}

fn isaw2_body(time: Fraction, _: &OrderedMap) -> f64 {
    (1.0 - time.to_f64().rem_euclid(1.0)) * 2.0 - 1.0
}

// sine/cosine go through crate::fdlibm rather than the platform libm, so
// hap values are bit-identical to upstream.
fn sine2_body(time: Fraction, _: &OrderedMap) -> f64 {
    crate::fdlibm::sin(std::f64::consts::TAU * time.to_f64())
}

fn sine_body(time: Fraction, _: &OrderedMap) -> f64 {
    (crate::fdlibm::sin(std::f64::consts::TAU * time.to_f64()) + 1.0) / 2.0
}

fn cosine2_body(time: Fraction, _: &OrderedMap) -> f64 {
    crate::fdlibm::cos(std::f64::consts::TAU * time.to_f64())
}

fn cosine_body(time: Fraction, _: &OrderedMap) -> f64 {
    (crate::fdlibm::cos(std::f64::consts::TAU * time.to_f64()) + 1.0) / 2.0
}

fn square_body(time: Fraction, _: &OrderedMap) -> f64 {
    (time.to_f64() * 2.0).rem_euclid(2.0).floor()
}

fn square2_body(time: Fraction, _: &OrderedMap) -> f64 {
    (time.to_f64() * 2.0).rem_euclid(2.0).floor() * 2.0 - 1.0
}

fn isquare_body(time: Fraction, _: &OrderedMap) -> f64 {
    1.0 - (time.to_f64() * 2.0).rem_euclid(2.0).floor()
}

fn isquare2_body(time: Fraction, _: &OrderedMap) -> f64 {
    (1.0 - (time.to_f64() * 2.0).rem_euclid(2.0).floor()) * 2.0 - 1.0
}

fn time_body(time: Fraction, _: &OrderedMap) -> f64 {
    time.to_f64()
}

fn open_body(time: Fraction, _: &OrderedMap) -> f64 {
    time.min(Fraction::ONE).to_f64()
}

fn close_body(time: Fraction, _: &OrderedMap) -> f64 {
    (1.0 - time.to_f64()).max(0.0)
}

fn rand_seed(controls: &OrderedMap) -> f64 {
    controls
        .get("randSeed")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

/// Active RNG mode and per-query `randSeed`, fetched once before a tight loop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RngParams {
    pub(crate) mode: RngMode,
    pub(crate) seed: f64,
    pub(crate) seed_i32: i32,
}

impl RngParams {
    pub(crate) const UNUSED: Self = Self {
        mode: RngMode::Legacy,
        seed: 0.0,
        seed_i32: 0,
    };

    #[inline]
    pub(crate) fn for_signal(sig: ScalarSignal, controls: &OrderedMap) -> Self {
        if sig.uses_rng() {
            rng_params(controls)
        } else {
            Self::UNUSED
        }
    }
}

/// Read the active RNG mode and per-query `randSeed` once before a tight loop.
#[inline]
pub(crate) fn rng_params(controls: &OrderedMap) -> RngParams {
    let seed = rand_seed(controls);
    let mode = crate::rng::rng_mode();
    let seed_i32 = if matches!(mode, RngMode::Precise) {
        crate::compose::to_int32(seed)
    } else {
        0
    };
    RngParams {
        mode,
        seed,
        seed_i32,
    }
}

fn rand_body(time: Fraction, controls: &OrderedMap) -> f64 {
    rand_at_time(time.to_f64(), rand_seed(controls))
}

fn rand2_body(time: Fraction, controls: &OrderedMap) -> f64 {
    rand_body(time, controls) * 2.0 - 1.0
}

/// Triangle signal variant used only when `segment` has an even step count so
/// no step crosses the half-cycle boundary of `fastcat(saw, isaw)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TriKind {
    Tri,
    Tri2,
    Itri,
    Itri2,
}

impl TriKind {
    #[inline]
    fn sample_phase(self, second: bool, phase: f64) -> f64 {
        match (self, second) {
            (Self::Tri, false) | (Self::Itri, true) => phase,
            (Self::Tri, true) | (Self::Itri, false) => 1.0 - phase,
            (Self::Tri2, false) | (Self::Itri2, true) => phase * 2.0 - 1.0,
            (Self::Tri2, true) | (Self::Itri2, false) => (1.0 - phase) * 2.0 - 1.0,
        }
    }

    #[inline]
    fn eval_fraction(self, time: Fraction) -> f64 {
        let q = time.floor_int();
        let (second, t_sub) = match time.checked_mul_pow2(1) {
            Some(doubled) => {
                let second = doubled.floor_int() != q * 2;
                let shift = if second { q + 1 } else { q };
                (
                    second,
                    doubled.checked_add_int(-shift).unwrap_or(doubled).to_f64(),
                )
            }
            None => (false, time.to_f64()),
        };
        self.sample_phase(second, t_sub.rem_euclid(1.0))
    }

    /// Sample step `k` of a dyadic even segmentation (`steps = 1 << shift`,
    /// `1 <= shift < 24`, `inv_half = 2.0 / (steps as f64)`).
    #[inline]
    pub(crate) fn eval_dyadic_step(self, k: i64, shift: u32, inv_half: f64) -> f64 {
        let half = 1i64 << (shift - 1);
        let r = k & ((1i64 << shift) - 1);
        let second = r >= half;
        let r_half = r & (half - 1);
        let phase = if r_half == 0 && k < 0 {
            // Preserve `f64::rem_euclid(-n, 1.0) == -0.0` at negative whole cycles.
            -0.0
        } else {
            (r_half as f64) * inv_half
        };
        self.sample_phase(second, phase)
    }

    /// Sample step `k` of a general even segmentation (`steps = 2 * half`,
    /// `steps >= 2`), matching `fastcat(saw, isaw)` rounding for every cycle.
    #[inline]
    pub(crate) fn eval_step(self, k: i64, steps: u32, half_f64: f64) -> f64 {
        let steps_i64 = i64::from(steps);
        let half = i64::from(steps >> 1);
        let q = k.div_euclid(steps_i64);
        let r = k.rem_euclid(steps_i64);
        let second = r >= half;
        let r_half = if second { r - half } else { r };
        let phase = (((q * half + r_half) as f64) / half_f64).rem_euclid(1.0);
        self.sample_phase(second, phase)
    }
}

fn tri_even_body(time: Fraction, _: &OrderedMap) -> f64 {
    TriKind::Tri.eval_fraction(time)
}

fn tri2_even_body(time: Fraction, _: &OrderedMap) -> f64 {
    TriKind::Tri2.eval_fraction(time)
}

fn itri_even_body(time: Fraction, _: &OrderedMap) -> f64 {
    TriKind::Itri.eval_fraction(time)
}

fn itri2_even_body(time: Fraction, _: &OrderedMap) -> f64 {
    TriKind::Itri2.eval_fraction(time)
}

/// Built-in scalar signal identity, resolved once outside segmented query loops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarSignal {
    Saw,
    Saw2,
    Isaw,
    Isaw2,
    Sine,
    Sine2,
    Cosine,
    Cosine2,
    Square,
    Square2,
    Isquare,
    Isquare2,
    Time,
    Open,
    Close,
    Rand,
    Rand2,
    Perlin,
    Berlin,
    TriEven(TriKind),
}

impl ScalarSignal {
    #[inline]
    pub(crate) fn classify(body: crate::NumberSignal) -> Option<Self> {
        Some(if std::ptr::fn_addr_eq(body, rand_body as NumberSignal) {
            Self::Rand
        } else if std::ptr::fn_addr_eq(body, sine_body as NumberSignal) {
            Self::Sine
        } else if std::ptr::fn_addr_eq(body, saw_body as NumberSignal) {
            Self::Saw
        } else if std::ptr::fn_addr_eq(body, cosine_body as NumberSignal) {
            Self::Cosine
        } else if std::ptr::fn_addr_eq(body, isaw_body as NumberSignal) {
            Self::Isaw
        } else if std::ptr::fn_addr_eq(body, square_body as NumberSignal) {
            Self::Square
        } else if std::ptr::fn_addr_eq(body, perlin_body as NumberSignal) {
            Self::Perlin
        } else if std::ptr::fn_addr_eq(body, berlin_body as NumberSignal) {
            Self::Berlin
        } else if std::ptr::fn_addr_eq(body, tri_even_body as NumberSignal) {
            Self::TriEven(TriKind::Tri)
        } else if std::ptr::fn_addr_eq(body, sine2_body as NumberSignal) {
            Self::Sine2
        } else if std::ptr::fn_addr_eq(body, saw2_body as NumberSignal) {
            Self::Saw2
        } else if std::ptr::fn_addr_eq(body, cosine2_body as NumberSignal) {
            Self::Cosine2
        } else if std::ptr::fn_addr_eq(body, isaw2_body as NumberSignal) {
            Self::Isaw2
        } else if std::ptr::fn_addr_eq(body, square2_body as NumberSignal) {
            Self::Square2
        } else if std::ptr::fn_addr_eq(body, isquare_body as NumberSignal) {
            Self::Isquare
        } else if std::ptr::fn_addr_eq(body, isquare2_body as NumberSignal) {
            Self::Isquare2
        } else if std::ptr::fn_addr_eq(body, rand2_body as NumberSignal) {
            Self::Rand2
        } else if std::ptr::fn_addr_eq(body, tri2_even_body as NumberSignal) {
            Self::TriEven(TriKind::Tri2)
        } else if std::ptr::fn_addr_eq(body, itri_even_body as NumberSignal) {
            Self::TriEven(TriKind::Itri)
        } else if std::ptr::fn_addr_eq(body, itri2_even_body as NumberSignal) {
            Self::TriEven(TriKind::Itri2)
        } else if std::ptr::fn_addr_eq(body, time_body as NumberSignal) {
            Self::Time
        } else if std::ptr::fn_addr_eq(body, open_body as NumberSignal) {
            Self::Open
        } else if std::ptr::fn_addr_eq(body, close_body as NumberSignal) {
            Self::Close
        } else {
            return None;
        })
    }

    #[inline]
    pub(crate) fn uses_rng(self) -> bool {
        matches!(self, Self::Rand | Self::Rand2 | Self::Perlin | Self::Berlin)
    }

    /// Evaluate directly at an `f64` time using pre-fetched RNG parameters.
    /// Returns `None` for `TriEven`, which needs integer `(k, steps)` or an
    /// exact `Fraction` to keep `fastcat(saw, isaw)` rounding identical.
    #[inline]
    pub(crate) fn eval_f64(
        self,
        t: f64,
        rng: RngParams,
        cycle_cache: &mut Option<(f64, f64, f64)>,
    ) -> Option<f64> {
        Some(match self {
            Self::Saw => t.rem_euclid(1.0),
            Self::Saw2 => t.rem_euclid(1.0) * 2.0 - 1.0,
            Self::Isaw => 1.0 - t.rem_euclid(1.0),
            Self::Isaw2 => (1.0 - t.rem_euclid(1.0)) * 2.0 - 1.0,
            Self::Sine => (crate::fdlibm::sin(std::f64::consts::TAU * t) + 1.0) / 2.0,
            Self::Sine2 => crate::fdlibm::sin(std::f64::consts::TAU * t),
            Self::Cosine => (crate::fdlibm::cos(std::f64::consts::TAU * t) + 1.0) / 2.0,
            Self::Cosine2 => crate::fdlibm::cos(std::f64::consts::TAU * t),
            Self::Square => (t * 2.0).rem_euclid(2.0).floor(),
            Self::Square2 => (t * 2.0).rem_euclid(2.0).floor() * 2.0 - 1.0,
            Self::Isquare => 1.0 - (t * 2.0).rem_euclid(2.0).floor(),
            Self::Isquare2 => (1.0 - (t * 2.0).rem_euclid(2.0).floor()) * 2.0 - 1.0,
            Self::Time => t,
            Self::Open => t.min(1.0),
            Self::Close => (1.0 - t).max(0.0),
            Self::Rand => rand_at_time_with_mode(rng.mode, t, rng.seed, rng.seed_i32),
            Self::Rand2 => rand_at_time_with_mode(rng.mode, t, rng.seed, rng.seed_i32) * 2.0 - 1.0,
            Self::Perlin => perlin_at(t, rng, cycle_cache),
            Self::Berlin => berlin_at(t, rng, cycle_cache),
            Self::TriEven(_) => return None,
        })
    }
}

/// Whether `body` is the built-in `rand` scalar signal function.
#[inline]
pub(crate) fn is_rand_body(body: crate::NumberSignal) -> bool {
    std::ptr::fn_addr_eq(body, rand_body as crate::NumberSignal)
}

/// Whether `body` is a known built-in signal that never reads thread-local
/// `RuntimeSettings` (such as `RngMode`).
#[inline]
pub(crate) fn is_settings_independent_body(body: crate::NumberSignal) -> bool {
    if std::ptr::fn_addr_eq(body, mouse_position_body as crate::NumberSignal) {
        return true;
    }
    ScalarSignal::classify(body).is_some_and(|sig| !sig.uses_rng())
}

/// Evaluate a built-in scalar signal directly at an `f64` time without
/// constructing a reduced [`Fraction`]. Returns `None` for custom or
/// less-common signal bodies so callers fall back to `(body)(time, controls)`.
#[inline]
pub(crate) fn eval_signal_f64(
    body: crate::NumberSignal,
    t: f64,
    controls: &OrderedMap,
) -> Option<f64> {
    let sig = ScalarSignal::classify(body)?;
    let mut cache = None;
    sig.eval_f64(t, RngParams::for_signal(sig, controls), &mut cache)
}

fn mouse_position_body(_: Fraction, _: &OrderedMap) -> f64 {
    0.0
}

#[inline]
fn cycle_pair(floor_t: f64, rng: RngParams, cache: &mut Option<(f64, f64, f64)>) -> (f64, f64) {
    match *cache {
        Some((cached, a, b)) if cached.to_bits() == floor_t.to_bits() => (a, b),
        _ => {
            let a = rand_at_time_with_mode(rng.mode, floor_t, rng.seed, rng.seed_i32);
            let b = rand_at_time_with_mode(rng.mode, floor_t + 1.0, rng.seed, rng.seed_i32);
            *cache = Some((floor_t, a, b));
            (a, b)
        }
    }
}

#[inline]
pub(crate) fn perlin_at(t: f64, rng: RngParams, cache: &mut Option<(f64, f64, f64)>) -> f64 {
    let ta = t.floor();
    let (ra, rb) = cycle_pair(ta, rng, cache);
    let x = t - ta;
    let smoother = 6.0 * x.powi(5) - 15.0 * x.powi(4) + 10.0 * x.powi(3);
    ra + smoother * (rb - ra)
}

#[inline]
pub(crate) fn berlin_at(t: f64, rng: RngParams, cache: &mut Option<(f64, f64, f64)>) -> f64 {
    let previous = t.floor();
    let (bottom, height) = cycle_pair(previous, rng, cache);
    let top = bottom + height;
    // The ridge span is always exactly one cycle.
    let percent = t - previous;
    (bottom + percent * (top - bottom)) / 2.0
}

fn perlin_body(time: Fraction, controls: &OrderedMap) -> f64 {
    let mut cache = None;
    perlin_at(time.to_f64(), rng_params(controls), &mut cache)
}

fn berlin_body(time: Fraction, controls: &OrderedMap) -> f64 {
    let mut cache = None;
    berlin_at(time.to_f64(), rng_params(controls), &mut cache)
}

/// Static body function for a built-in scalar signal by global name.
pub fn static_signal_body(name: &str) -> Option<NumberSignal> {
    Some(match name {
        "saw" => saw_body,
        "saw2" => saw2_body,
        "isaw" => isaw_body,
        "isaw2" => isaw2_body,
        "sine" => sine_body,
        "sine2" => sine2_body,
        "cosine" => cosine_body,
        "cosine2" => cosine2_body,
        "square" => square_body,
        "square2" => square2_body,
        "isquare" => isquare_body,
        "isquare2" => isquare2_body,
        "time" => time_body,
        "open" => open_body,
        "close" => close_body,
        "rand" => rand_body,
        "rand2" => rand2_body,
        "perlin" => perlin_body,
        "berlin" => berlin_body,
        _ => return None,
    })
}

pub fn saw() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(saw_body)).clone()
}

pub fn saw2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(saw2_body)).clone()
}

pub fn isaw() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(isaw_body)).clone()
}

pub fn isaw2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(isaw2_body)).clone()
}

pub fn sine2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(sine2_body)).clone()
}

pub fn sine() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(sine_body)).clone()
}

pub fn cosine2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(cosine2_body)).clone()
}

pub fn cosine() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(cosine_body)).clone()
}

pub fn square() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(square_body)).clone()
}

pub fn square2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(square2_body)).clone()
}

/// Flipped squares: high first.
pub fn isquare() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(isquare_body)).clone()
}

pub fn isquare2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(isquare2_body)).clone()
}

pub fn time() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(time_body)).clone()
}

/// Rises from zero to one over one cycle, then stays at one.
pub fn open() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(open_body)).clone()
}

/// Falls from one to zero over one cycle, then stays at zero.
pub fn close() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(close_body)).clone()
}

pub fn rand() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(rand_body)).clone()
}

/// One less [`rand`]: the coin of `undegradeBy`, which passes what the coin
/// of `degradeBy` holds back.
#[cfg(test)]
pub(crate) fn rand_inverted() -> Pattern {
    signal_static(|time, controls| {
        let seed = controls
            .get("randSeed")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        1.0 - rand_at_time(time.to_f64(), seed)
    })
}

static TRI: OnceLock<Pattern> = OnceLock::new();
static TRI2: OnceLock<Pattern> = OnceLock::new();
static ITRI: OnceLock<Pattern> = OnceLock::new();
static ITRI2: OnceLock<Pattern> = OnceLock::new();

/// Direct scalar body for a built-in triangle signal when `segment` has an even
/// step count, so no step spans the half-cycle split of `fastcat(saw, isaw)`.
#[inline]
pub(crate) fn even_segment_body(pattern: &Pattern) -> Option<NumberSignal> {
    let node = pattern.node_arc();
    if TRI.get().is_some_and(|p| Arc::ptr_eq(node, p.node_arc())) {
        Some(tri_even_body)
    } else if TRI2.get().is_some_and(|p| Arc::ptr_eq(node, p.node_arc())) {
        Some(tri2_even_body)
    } else if ITRI.get().is_some_and(|p| Arc::ptr_eq(node, p.node_arc())) {
        Some(itri_even_body)
    } else if ITRI2.get().is_some_and(|p| Arc::ptr_eq(node, p.node_arc())) {
        Some(itri2_even_body)
    } else {
        None
    }
}

/// Triangle: a saw up then a saw down, each half a cycle.
pub fn tri() -> Pattern {
    // Cheap Arc refcount bump to return a shared handle to the static signal.
    TRI.get_or_init(|| crate::fastcat(vec![saw(), isaw()]))
        .clone()
}

pub fn tri2() -> Pattern {
    TRI2.get_or_init(|| crate::fastcat(vec![saw2(), isaw2()]))
        .clone()
}

/// A triangle that starts high.
pub fn itri() -> Pattern {
    ITRI.get_or_init(|| crate::fastcat(vec![isaw(), saw()]))
        .clone()
}

pub fn itri2() -> Pattern {
    ITRI2
        .get_or_init(|| crate::fastcat(vec![isaw2(), saw2()]))
        .clone()
}

/// The mouse position when the host gives no [`Pointer`]: the constant 0,
/// the same constant a headless run settles on. A score that
/// reaches for the mouse is not an error, it is a constant.
pub fn mouse_position() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(mouse_position_body))
        .clone()
}

/// Bipolar rand.
pub fn rand2() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(rand2_body)).clone()
}

/// `irand(i)`: random integers in `0..i`. The multiply runs through
/// [`crate::compose::ComposeOp::Mul`], so string/boolean operands coerce
/// with script semantics.
pub fn irand_value(i: Value) -> Pattern {
    rand().fmap(
        move |x| match crate::compose::ComposeOp::Mul.apply_scalar(x, &i) {
            Value::F64(product) => Value::F64(product.trunc()),
            other => other,
        },
    )
}

/// `irand` with a patterned bound.
pub fn irand(ipat: &Pattern) -> Pattern {
    ipat.fmap_to_pattern(|i| irand_value(i.clone()))
        .inner_join()
}

/// A per-cycle random permutation of `0..n` (shuffle's index stream). The
/// sort must be ascending and STABLE, and the cycle index uses Fraction
/// math so segment boundaries cannot drift through f64.
pub fn randrun(n: usize) -> Pattern {
    use rustel_fraction::Fraction;
    let sig = signal(move |time, controls| {
        if n == 0 {
            return Value::Undefined;
        }
        let seed = controls
            .get("randSeed")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        // Without adding 0.5, the first cycle is always 0,1,2,3,...
        let at = time.to_f64().floor() + 0.5;
        let rands = crate::rng::rands_at_time(at, n, seed);
        let mut nums: Vec<usize> = (0..n).collect();
        nums.sort_by(|&a, &b| {
            rands[a]
                .partial_cmp(&rands[b])
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let index = (time.cycle_pos() * Fraction::from(n as i64)).floor();
        let index = index.to_f64().rem_euclid(n as f64) as usize;
        Value::F64(nums[index] as f64)
    });
    crate::combinators::segment(&sig, Fraction::from(n as i64))
}

/// A list of `n` random values, sampled together at each moment.
///
/// `randSeed` selects the random stream. For example, `partials(randL(8))`
/// samples one value per harmonic at the same instant.
/// A count past [`crate::MAX_STEPWISE_ENTRIES`] is refused as
/// `StepwiseExpansion` before any list is built.
pub fn rand_list_value(count: Value) -> Pattern {
    let count = count.as_f64().unwrap_or(0.0);
    if !count.is_finite() || count < 1.0 {
        return signal(|_, _| Value::list(Vec::new()));
    }
    let count = count as u64;
    if count > crate::MAX_STEPWISE_ENTRIES {
        return crate::query_limit_pattern(crate::mark_stepwise_refusal(
            crate::QueryLimit::StepwiseExpansion {
                operation: "randL",
                minimum_entries: count,
                limit: crate::MAX_STEPWISE_ENTRIES,
            },
        ));
    }
    let count = count as usize;
    signal(move |time, controls| {
        let seed = controls
            .get("randSeed")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let rands = crate::rng::rands_at_time(time.to_f64(), count, seed);
        Value::list(
            rands
                .into_iter()
                .map(|value| Value::F64(value.abs()))
                .collect(),
        )
    })
}

/// `randL(nPat)` for a patterned length.
pub fn rand_list(npat: &Pattern) -> Pattern {
    npat.fmap_to_pattern(|n| rand_list_value(n.clone()))
        .inner_join()
}

/// `brandBy(p)`: a weighted coin. Boolean-valued (`x < p`), not 0/1.
pub fn brand_by_value(p: Value) -> Pattern {
    rand().fmap(move |x| crate::compose::ComposeOp::Lt.apply_scalar(x, &p))
}

/// `brandBy` with a patterned probability.
pub fn brand_by(ppat: &Pattern) -> Pattern {
    ppat.fmap_to_pattern(|p| brand_by_value(p.clone()))
        .inner_join()
}

/// A fair coin.
pub fn brand() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| brand_by_value(Value::F64(0.5))).clone()
}

/// Smoothed value noise: smootherstep between random values at whole-cycle
/// times.
pub fn perlin() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(perlin_body)).clone()
}

/// `berlin`: perlin's shape with the smoothing taken out.
///
/// The ridge climbs linearly from one random floor to that floor plus the
/// NEXT random value, then drops - sawteeth of random height rather than
/// perlin's smoothed hills. Halving keeps a sum of two 0..1 values in 0..1.
pub fn berlin() -> Pattern {
    static PAT: OnceLock<Pattern> = OnceLock::new();
    PAT.get_or_init(|| signal_static(berlin_body)).clone()
}

/// Every signal the score language exposes as a bare global, by name, but
/// the [`pointer_signals`].
///
/// Installed as globals in the QuickJS host: a signal is a *value*, not a
/// function, so `note(saw.range(0, 7))` is valid. Each reads only the time
/// it is queried at.
pub fn signals() -> Vec<(&'static str, Pattern)> {
    vec![
        ("saw", saw()),
        ("saw2", saw2()),
        ("isaw", isaw()),
        ("isaw2", isaw2()),
        ("sine", sine()),
        ("sine2", sine2()),
        ("cosine", cosine()),
        ("cosine2", cosine2()),
        ("square", square()),
        ("square2", square2()),
        ("isquare", isquare()),
        ("isquare2", isquare2()),
        ("tri", tri()),
        ("tri2", tri2()),
        ("itri", itri()),
        ("itri2", itri2()),
        ("time", time()),
        ("open", open()),
        ("close", close()),
        ("rand", rand()),
        ("rand2", rand2()),
        // `brand` is a bare value like the waves, not a function.
        ("brand", brand()),
        ("perlin", perlin()),
        ("berlin", berlin()),
    ]
}

/// The mouse signals, by name: both spellings of each axis. They read
/// `pointer` when there is one, and [`mouse_position`] when there is not.
pub fn pointer_signals(pointer: Option<&Pointer>) -> [(&'static str, Pattern); 4] {
    let mouse = |axis: Option<&HostValue>| axis.map_or_else(mouse_position, HostValue::signal);
    let (x, y) = (pointer.map(|p| &p.x), pointer.map(|p| &p.y));
    [
        ("mousex", mouse(x)),
        ("mouseX", mouse(x)),
        ("mousey", mouse(y)),
        ("mouseY", mouse(y)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustel_fraction::Fraction;

    /// Pinned samples of `perlin.segment(4)` from strudel.cc (legacy RNG).
    #[test]
    fn perlin_matches_the_strudel_samples() {
        let expected = [
            0.0,
            0.05378073193423916,
            0.25977108255028725,
            0.46576143316633534,
        ];
        for (i, want) in expected.iter().enumerate() {
            // Signals sample at the query-span BEGIN (rand.segment proves
            // it: integer-begin haps reproduce rand at integers).
            let begin = Fraction::new(i as i128, 4);
            let end = Fraction::new(i as i128 + 1, 4);
            let got = match perlin().query_arc(begin, end)[0].value {
                Value::F64(v) => v,
                ref other => panic!("non-number perlin value {other:?}"),
            };
            assert!(
                (got - want).abs() < 1e-12,
                "perlin sample {i}: {got} vs {want}"
            );
        }
    }

    #[test]
    fn base_signals_match_the_strudel_samples() {
        let quarter = Fraction::new(1, 4);
        assert_eq!(
            saw().query_arc(quarter, Fraction::new(1, 2))[0].value,
            Value::F64(0.25)
        );
        assert_eq!(
            saw2().query_arc(quarter, Fraction::new(1, 2))[0].value,
            Value::F64(-0.5)
        );
        assert_eq!(
            isaw().query_arc(quarter, Fraction::new(1, 2))[0].value,
            Value::F64(0.75)
        );
    }

    #[test]
    fn open_and_close_stop_at_the_end_without_clamping_negative_time() {
        for (time, opening, closing) in [
            (
                Fraction::int(i128::MIN),
                i128::MIN as f64,
                -(i128::MIN as f64),
            ),
            (Fraction::new(-1, 4), -0.25, 1.25),
            (Fraction::ZERO, 0.0, 1.0),
            (Fraction::new(1, 4), 0.25, 0.75),
            (Fraction::ONE, 1.0, 0.0),
            (Fraction::from(2), 1.0, 0.0),
        ] {
            let end = time + Fraction::ONE;
            assert_eq!(open().query_arc(time, end)[0].value, Value::F64(opening));
            assert_eq!(close().query_arc(time, end)[0].value, Value::F64(closing));
        }
    }

    type HapSnapshot = (Option<(Fraction, Fraction)>, Fraction, Fraction, u64);

    fn hap_bits(haps: &[crate::Hap]) -> Vec<HapSnapshot> {
        haps.iter()
            .map(|h| {
                let bits = match h.value {
                    Value::F64(v) => v.to_bits(),
                    ref other => panic!("expected F64 hap, got {other:?}"),
                };
                (
                    h.whole().map(|w| (w.begin, w.end)),
                    h.part().begin,
                    h.part().end,
                    bits,
                )
            })
            .collect()
    }

    #[test]
    fn segmented_signals_match_unfused_graph() {
        let builtins: [(&str, Pattern); 19] = [
            ("saw", saw()),
            ("saw2", saw2()),
            ("isaw", isaw()),
            ("isaw2", isaw2()),
            ("sine", sine()),
            ("sine2", sine2()),
            ("cosine", cosine()),
            ("cosine2", cosine2()),
            ("square", square()),
            ("square2", square2()),
            ("isquare", isquare()),
            ("isquare2", isquare2()),
            ("time", time()),
            ("open", open()),
            ("close", close()),
            ("rand", rand()),
            ("rand2", rand2()),
            ("perlin", perlin()),
            ("berlin", berlin()),
        ];
        let spans = [
            (Fraction::from(-2), Fraction::from(3)),
            (Fraction::new(-1, 3), Fraction::new(5, 4)),
            (Fraction::new(1, 2), Fraction::new(1, 2)),
        ];
        for (name, sig) in &builtins {
            for steps in [1i128, 2, 3, 4, 5, 16] {
                let rate = Fraction::from(steps);
                let fast = sig.pat_segment(rate);
                let pulse = crate::pure(Value::Bool(true)).fast(rate);
                let reference = crate::compose::compose(
                    sig,
                    &pulse,
                    crate::compose::ComposeOp::KeepIf,
                    crate::compose::Alignment::Out,
                );
                for &(begin, end) in &spans {
                    let got = fast.query_arc(begin, end);
                    let want = crate::fused::unfused(|| reference.query_arc(begin, end));
                    assert_eq!(
                        hap_bits(&got),
                        hap_bits(&want),
                        "{name}.segment({steps}) on {begin}..{end}"
                    );
                }
            }
        }
        let derived = [
            (
                "sine.range",
                crate::combinators::range(&sine(), 400.0, 2000.0).pat_segment(16.into()),
            ),
            ("sine.slow", sine().slow(4.into()).pat_segment(16.into())),
            (
                "sine.early",
                sine().early(Fraction::new(1, 4)).pat_segment(12.into()),
            ),
            (
                "sine.slow.range",
                crate::combinators::range(&sine().slow(4.into()), 100.0, 900.0)
                    .pat_segment(8.into()),
            ),
            (
                "rand.range",
                crate::combinators::range(&rand(), -2.0, 5.0).pat_segment(8.into()),
            ),
        ];
        for (name, pat) in &derived {
            for &(begin, end) in &spans {
                let got = pat.query_arc(begin, end);
                let want = crate::fused::unfused(|| pat.query_arc(begin, end));
                assert_eq!(hap_bits(&got), hap_bits(&want), "{name} on {begin}..{end}");
            }
        }
    }

    #[test]
    fn tri_even_and_odd_segments_match_fastcat() {
        let cases = [
            ("tri", tri(), crate::fastcat(vec![saw(), isaw()])),
            ("tri2", tri2(), crate::fastcat(vec![saw2(), isaw2()])),
            ("itri", itri(), crate::fastcat(vec![isaw(), saw()])),
            ("itri2", itri2(), crate::fastcat(vec![isaw2(), saw2()])),
        ];
        for (name, pat, reference_base) in &cases {
            for steps in [2i128, 3, 4, 6, 8, 12, 16] {
                let rate = Fraction::from(steps);
                let pulse = crate::pure(Value::Bool(true)).fast(rate);
                let got = pat
                    .pat_segment(rate)
                    .query_arc(Fraction::from(-3), Fraction::from(3));
                let reference = crate::compose::compose(
                    reference_base,
                    &pulse,
                    crate::compose::ComposeOp::KeepIf,
                    crate::compose::Alignment::Out,
                );
                let want = crate::fused::unfused(|| {
                    reference.query_arc(Fraction::from(-3), Fraction::from(3))
                });
                assert_eq!(hap_bits(&got), hap_bits(&want), "{name}.segment({steps})");
            }
        }
        assert_eq!(
            tri()
                .pat_segment(3.into())
                .query_arc(Fraction::ZERO, Fraction::ONE)
                .len(),
            4
        );
    }

    #[test]
    fn rng_segmented_signals_are_not_settings_independent() {
        assert!(
            !perlin()
                .pat_segment(4.into())
                .is_query_settings_independent()
        );
        assert!(
            !berlin()
                .pat_segment(4.into())
                .is_query_settings_independent()
        );
        assert!(
            !rand2()
                .pat_segment(4.into())
                .is_query_settings_independent()
        );
        assert!(sine().pat_segment(4.into()).is_query_settings_independent());
        assert!(tri().pat_segment(4.into()).is_query_settings_independent());

        let legacy_perlin = crate::settings::RuntimeSettings::default().with(|| {
            crate::rng::use_rng(RngMode::Legacy);
            perlin()
                .pat_segment(8.into())
                .query_arc(Fraction::ZERO, Fraction::from(2))
        });
        let precise_perlin = crate::settings::RuntimeSettings::default().with(|| {
            crate::rng::use_rng(RngMode::Precise);
            perlin()
                .pat_segment(8.into())
                .query_arc(Fraction::ZERO, Fraction::from(2))
        });
        assert_ne!(hap_bits(&legacy_perlin), hap_bits(&precise_perlin));
    }
}
