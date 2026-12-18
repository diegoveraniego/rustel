use super::state::DemandSlot;
use super::*;
use crate::ugen::MAX_DEMAND_DEPTH;

#[inline]
fn next_unit(rng: &mut u64) -> f64 {
    let mut x = *rng;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng = x;
    ((x >> 11) as f64) / ((1u64 << 53) as f64)
}

#[inline]
fn read_slot(slots: &[DemandSlot], idx: usize) -> DemandSlot {
    slots.get(idx).copied().unwrap_or_default()
}

#[inline]
fn write_slot(slots: &mut [DemandSlot], idx: usize, slot: DemandSlot) {
    if let Some(dst) = slots.get_mut(idx) {
        *dst = slot;
    }
}

#[inline]
fn pick_i64_range(a: i64, b: i64, rng: &mut u64) -> i64 {
    let span = (i128::from(b) - i128::from(a)) as u128 + 1;
    let hi_bits = u128::from(next_u64(rng));
    let lo_bits = u128::from(next_u64(rng));
    let raw = (hi_bits << 64) | lo_bits;
    let offset = (raw % span) as i128;
    (i128::from(a) + offset).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

#[inline]
fn next_u64(rng: &mut u64) -> u64 {
    let mut x = *rng;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng = x;
    x
}

#[inline]
fn pick_usize_mod(len: usize, rng: &mut u64) -> usize {
    if len <= 1 {
        0
    } else {
        (next_u64(rng) % (len as u64)) as usize
    }
}

#[inline]
fn is_exhausted(idx: usize, limit: usize) -> bool {
    limit != usize::MAX && idx >= limit
}

#[inline]
pub(super) fn step_demand(spec: &DemandSpec, st: &mut NodeState) -> (f64, bool) {
    let idx = st.counter;
    st.counter = idx.saturating_add(1);
    eval_demand_at(spec, idx, st, 0)
}

#[inline]
pub(super) fn eval_demand_at(
    spec: &DemandSpec,
    idx: usize,
    st: &mut NodeState,
    slot_offset: usize,
) -> (f64, bool) {
    let mut cursor = slot_offset;
    let (val, done) =
        eval_demand_inner(spec, idx, &mut st.demand_slots, &mut cursor, &mut st.rng, 0);
    (sanitize_value(val), done)
}

fn eval_demand_inner(
    spec: &DemandSpec,
    idx: usize,
    slots: &mut [DemandSlot],
    cursor: &mut usize,
    rng: &mut u64,
    depth: usize,
) -> (f64, bool) {
    if depth > MAX_DEMAND_DEPTH {
        return (0.0, true);
    }
    let slot_idx = *cursor;
    *cursor = cursor.saturating_add(1);
    match spec {
        DemandSpec::Seq { values, repeats } => {
            if values.is_empty() || *repeats == 0 {
                return (0.0, true);
            }
            let max_steps = if *repeats == usize::MAX {
                usize::MAX
            } else {
                repeats.saturating_mul(values.len())
            };
            if is_exhausted(idx, max_steps) {
                (*values.last().unwrap_or(&0.0), true)
            } else {
                (values[idx % values.len()], false)
            }
        }
        DemandSpec::Ser { values, length } => {
            if values.is_empty() || *length == 0 {
                return (0.0, true);
            }
            if is_exhausted(idx, *length) {
                let last = length.saturating_sub(1);
                (values[last % values.len()], true)
            } else {
                (values[idx % values.len()], false)
            }
        }
        DemandSpec::Rand { values, repeats } => {
            if values.is_empty() || *repeats == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *repeats) {
                return (slot.val, true);
            }
            let out = values[pick_usize_mod(values.len(), rng)];
            slot.val = out;
            write_slot(slots, slot_idx, slot);
            (out, false)
        }
        DemandSpec::Wrand {
            values,
            weights,
            repeats,
        } => {
            if values.is_empty() || *repeats == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *repeats) {
                return (slot.val, true);
            }
            let mut total = 0.0;
            for &w in weights.iter().take(values.len()) {
                if w.is_finite() && w > 0.0 {
                    total += w;
                }
            }
            let out = if !total.is_finite() || total <= 0.0 {
                values[0]
            } else {
                let mut r = next_unit(rng) * total;
                let mut chosen = *values.last().unwrap_or(&0.0);
                for (v, w) in values.iter().zip(weights.iter().copied()) {
                    let ww = if w.is_finite() && w > 0.0 { w } else { 0.0 };
                    if ww > 0.0 && r <= ww {
                        chosen = *v;
                        break;
                    }
                    r -= ww;
                }
                chosen
            };
            slot.val = out;
            write_slot(slots, slot_idx, slot);
            (out, false)
        }
        DemandSpec::Xrand { values, repeats } => {
            if values.is_empty() || *repeats == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *repeats) {
                return (slot.val, true);
            }
            if values.len() == 1 {
                slot.val = values[0];
                slot.last_idx = 0;
                write_slot(slots, slot_idx, slot);
                return (values[0], false);
            }
            let pick = if slot.last_idx == usize::MAX || idx == 0 {
                pick_usize_mod(values.len(), rng)
            } else {
                let prev = slot.last_idx.min(values.len() - 1);
                let raw = pick_usize_mod(values.len() - 1, rng);
                if raw >= prev { raw + 1 } else { raw }
            };
            slot.last_idx = pick;
            slot.val = values[pick];
            write_slot(slots, slot_idx, slot);
            (values[pick], false)
        }
        DemandSpec::White { lo, hi, length } => {
            if *length == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *length) {
                return (slot.val, true);
            }
            let a = finite_or(*lo, 0.0);
            let b = finite_or(*hi, 1.0);
            let out = a + (b - a) * next_unit(rng);
            slot.val = out;
            write_slot(slots, slot_idx, slot);
            (out, false)
        }
        DemandSpec::IWhite { lo, hi, length } => {
            if *length == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *length) {
                return (slot.val, true);
            }
            let (a, b) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            let out = pick_i64_range(a, b, rng) as f64;
            slot.val = out;
            write_slot(slots, slot_idx, slot);
            (out, false)
        }
        DemandSpec::Brown {
            lo,
            hi,
            step,
            length,
        } => {
            if *length == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *length) {
                return (slot.val, true);
            }
            let raw_lo = finite_or(*lo, 0.0);
            let raw_hi = finite_or(*hi, 1.0);
            let (a, b) = (raw_lo.min(raw_hi), raw_lo.max(raw_hi));
            let stp = finite_or(*step, 0.125).abs();
            let next = if idx == 0 || slot.last_idx == usize::MAX {
                a + (b - a) * next_unit(rng)
            } else {
                let delta = (next_unit(rng) * 2.0 - 1.0) * stp;
                finite_or(slot.val + delta, a).clamp(a, b)
            };
            slot.val = finite_or(next, a).clamp(a, b);
            slot.last_idx = idx;
            write_slot(slots, slot_idx, slot);
            (slot.val, false)
        }
        DemandSpec::IBrown {
            lo,
            hi,
            step,
            length,
        } => {
            if *length == 0 {
                return (0.0, true);
            }
            let mut slot = read_slot(slots, slot_idx);
            if is_exhausted(idx, *length) {
                return (slot.val, true);
            }
            let (a, b) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            let cur = if idx == 0 || slot.last_idx == usize::MAX {
                pick_i64_range(a, b, rng)
            } else {
                let stp = i128::from(*step).abs();
                let span = (stp.saturating_mul(2).saturating_add(1)) as u128;
                let hi_bits = u128::from(next_u64(rng));
                let lo_bits = u128::from(next_u64(rng));
                let raw = ((hi_bits << 64) | lo_bits) % span;
                let delta = raw as i128 - stp;
                let prev = i128::from(slot.val.round() as i64);
                prev.saturating_add(delta)
                    .clamp(i128::from(a), i128::from(b)) as i64
            };
            slot.val = cur as f64;
            slot.last_idx = idx;
            write_slot(slots, slot_idx, slot);
            (slot.val, false)
        }
        DemandSpec::Stutter { n, inner } => {
            let k = (*n).max(1);
            let group = idx / k;
            let mut slot = read_slot(slots, slot_idx);
            if slot.last_idx == group {
                *cursor = cursor.saturating_add(inner.state_slot_count());
                return (slot.val, slot.exhausted);
            }
            let (val, done) = eval_demand_inner(inner, group, slots, cursor, rng, depth + 1);
            slot.last_idx = group;
            slot.val = val;
            slot.exhausted = done;
            write_slot(slots, slot_idx, slot);
            (val, done)
        }
        DemandSpec::Switch { index, choices } => {
            let (raw_idx, idx_done) = eval_demand_inner(index, idx, slots, cursor, rng, depth + 1);
            if choices.is_empty() {
                return (0.0, true);
            }
            let which = (finite_or(raw_idx, 0.0).round().max(0.0) as usize) % choices.len();
            let mut out = (0.0, true);
            for (i, choice) in choices.iter().enumerate() {
                if i == which {
                    out = eval_demand_inner(choice, idx, slots, cursor, rng, depth + 1);
                } else {
                    *cursor = cursor.saturating_add(choice.state_slot_count());
                }
            }
            (out.0, idx_done || out.1)
        }
        DemandSpec::Table { values, index } => {
            let (raw_idx, idx_done) = eval_demand_inner(index, idx, slots, cursor, rng, depth + 1);
            if values.is_empty() {
                return (0.0, true);
            }
            let pos =
                (finite_or(raw_idx, 0.0).floor() as i64).rem_euclid(values.len() as i64) as usize;
            (values[pos], idx_done)
        }
        DemandSpec::Series {
            start,
            step,
            length,
        } => {
            if *length == 0 {
                return (0.0, true);
            }
            let done = is_exhausted(idx, *length);
            let step_i = if *length == usize::MAX {
                idx
            } else {
                idx.min(length - 1)
            };
            (start + step * step_i as f64, done)
        }
        DemandSpec::Geom {
            start,
            grow,
            length,
        } => {
            if *length == 0 {
                return (0.0, true);
            }
            let done = is_exhausted(idx, *length);
            let step_i = if *length == usize::MAX {
                idx
            } else {
                idx.min(length - 1)
            };
            (start * libm::pow(*grow, step_i.min(64) as f64), done)
        }
        DemandSpec::Affine { inner, mul, add } => {
            let (v, done) = eval_demand_inner(inner, idx, slots, cursor, rng, depth + 1);
            (v * mul + add, done)
        }
        DemandSpec::MidiCps(inner) => {
            let (m, done) = eval_demand_inner(inner, idx, slots, cursor, rng, depth + 1);
            (440.0 * libm::pow(2.0, (m - 69.0) / 12.0), done)
        }
        DemandSpec::MidiRatio(inner) => {
            let (m, done) = eval_demand_inner(inner, idx, slots, cursor, rng, depth + 1);
            (libm::pow(2.0, m / 12.0), done)
        }
        DemandSpec::DbAmp(inner) => {
            let (db, done) = eval_demand_inner(inner, idx, slots, cursor, rng, depth + 1);
            (libm::pow(10.0, db / 20.0), done)
        }
    }
}
