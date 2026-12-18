/*
sequence/sorted.rs - direct sorted and scaled-cycle sequence emission
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use super::*;
use crate::locations::PackedLocations;

/// Step count of a single-layer `period == 1` sequence, or `0` otherwise.
#[inline]
pub(crate) fn single_cycle_step_count(layers: &[Layer]) -> usize {
    if layers.len() == 1 && layers[0].period() == Fraction::ONE {
        layers[0].count()
    } else {
        0
    }
}

/// Emit `end_cycle - start_cycle` whole scaled cycles of a repeating `SlowCat`
/// of `<= 64` single-layer `period == 1` contiguous `StaticInt` power-of-two
/// sequences under `fast(2^fast_shift)`. Extracts per-pattern descriptors once
/// and emits all cycles with `dyadic_i64_in_bounds` and `TrustedLen` extend.
pub(crate) fn try_query_fast_pow2_slowcat_static_int(
    thread: &QueryThread,
    entries: &[&SharedLayers],
    start_cycle: i128,
    end_cycle: i128,
    fast_shift: u32,
    from: usize,
    out: &mut Vec<Hap>,
) -> Option<bool> {
    const MAX_PATS: usize = 64;
    const MAX_STEPS: usize = 64;
    let pat_count = entries.len();
    if pat_count == 0 || pat_count > MAX_PATS || start_cycle >= end_cycle {
        return None;
    }
    let start_i64 = i64::try_from(start_cycle).ok()?;
    let end_i64 = i64::try_from(end_cycle).ok()?;
    let cycle_count = usize::try_from(end_cycle - start_cycle).ok()?;
    if cycle_count < pat_count * 2 {
        return None;
    }

    #[derive(Clone, Copy)]
    struct StaticSeqDesc {
        named_id: u16,
        packed_loc: PackedLocations,
        ticks_shift: u8,
        total_shift: u8,
        len: u8,
        part_begin0: u16,
        uniform_unit: bool,
        part_ends: [u16; MAX_STEPS],
        ints: [i8; MAX_STEPS],
    }

    let empty_desc = StaticSeqDesc {
        named_id: 0,
        packed_loc: PackedLocations::EMPTY,
        ticks_shift: 0,
        total_shift: 0,
        len: 0,
        part_begin0: 0,
        uniform_unit: false,
        part_ends: [0; MAX_STEPS],
        ints: [0; MAX_STEPS],
    };
    let mut descs = [empty_desc; MAX_PATS];
    let mut per_pass_haps = 0usize;
    let mut max_total_shift = 0u32;

    for (dst, &layers) in descs[..pat_count].iter_mut().zip(entries.iter()) {
        if layers.len() != 1 {
            return None;
        }
        let layer = &layers[0];
        if layer.source().is_some() || !layer.in_cycles() || layer.period() != Fraction::ONE {
            return None;
        }
        let maker = layer.maker(Some((layers, 0)));
        if !maker.keys.is_empty() || maker.contexts.is_some() {
            return None;
        }
        let Values::SingleBuiltin(_, _, named_id, values) = maker.values else {
            return None;
        };
        let desc = layer.listing().with_grid_view(|grid| {
            if grid.rare.is_some_and(SpareRare::has_cuts) || !grid.ticks.is_power_of_two() {
                return None;
            }
            let GridStepsRef::Small(steps) = grid.steps else {
                return None;
            };
            let met = steps.len();
            if !(2..=MAX_STEPS).contains(&met) {
                return None;
            }
            let ticks_shift = grid.ticks.trailing_zeros();
            let total_shift = ticks_shift.checked_add(fast_shift)?;
            if total_shift >= 24 {
                return None;
            }
            let ticks_i64 = i64::from(grid.ticks.get());
            let loc0 = steps[0].loc;
            let mut ints = [0i8; MAX_STEPS];
            let mut part_ends = [0u16; MAX_STEPS];
            let mut prev = (0u16, 0u16);
            let mut uniform_unit = met == grid.ticks.get() as usize;
            for (i, &s) in steps.iter().enumerate() {
                if i64::from(s.part_end) > ticks_i64
                    || (i > 0 && (prev > (s.part_begin, s.part_end) || s.part_begin != prev.1))
                    || s.loc != loc0
                {
                    return None;
                }
                if uniform_unit
                    && (usize::from(s.part_begin) != i || usize::from(s.part_end) != i + 1)
                {
                    uniform_unit = false;
                }
                prev = (s.part_begin, s.part_end);
                let n = values
                    .get(usize::from(s.value))
                    .and_then(crate::value::static_int_of)?;
                ints[i] = n;
                part_ends[i] = s.part_end;
            }
            let step_loc = grid.locations(0);
            let dressed = match maker.loc_dress {
                Some(dress) => dress.around_owned(step_loc),
                None => step_loc,
            };
            let packed_loc = dressed.as_packed_copy()?;
            Some(StaticSeqDesc {
                named_id,
                packed_loc,
                ticks_shift: ticks_shift as u8,
                total_shift: total_shift as u8,
                len: met as u8,
                part_begin0: steps[0].part_begin,
                uniform_unit,
                part_ends,
                ints,
            })
        })??;
        max_total_shift = max_total_shift.max(u32::from(desc.total_shift));
        per_pass_haps = per_pass_haps.checked_add(usize::from(desc.len))?;
        *dst = desc;
    }

    // Verify all scaled ticks fit in `dyadic_i64_in_bounds` (`|n| <= 2^38 - 1`).
    let max_abs_cycle = start_i64.unsigned_abs().max(end_i64.unsigned_abs());
    let max_ticks = 1u64 << (max_total_shift.saturating_sub(fast_shift));
    if max_abs_cycle.checked_add(1)?.checked_mul(max_ticks)? > (1u64 << 37) {
        return None;
    }

    let full_passes = cycle_count / pat_count;
    let rem_cycles = cycle_count % pat_count;
    let mut total_haps = per_pass_haps.checked_mul(full_passes)?;
    let start_idx = start_cycle.rem_euclid(pat_count as i128) as usize;
    let mut rem_idx = start_idx;
    for _ in 0..rem_cycles {
        total_haps = total_haps.checked_add(usize::from(descs[rem_idx].len))?;
        rem_idx += 1;
        if rem_idx == pat_count {
            rem_idx = 0;
        }
    }
    if !thread.charge(out.len() - from + total_haps) {
        out.truncate(from);
        return Some(true);
    }
    crate::hap::reserve_haps(out, total_haps);

    let mut idx = start_idx;
    for step_idx in 0..cycle_count {
        if step_idx != 0 && (step_idx & 15) == 0 && thread.stop_requested() {
            out.truncate(from);
            return Some(true);
        }
        let d = &descs[idx];
        let cycle_i64 = start_i64 + step_idx as i64;
        let offset = cycle_i64 << u32::from(d.ticks_shift);
        let total_shift = u32::from(d.total_shift);
        let met = usize::from(d.len);
        let named_id = d.named_id;
        let packed_loc = d.packed_loc;
        if d.uniform_unit {
            let (mut cur_bn, mut cur_bd) = Fraction::dyadic_i64_parts(offset, total_shift);
            out.extend(d.ints[..met].iter().enumerate().map(|(i, &iv)| {
                let (bn, bd) = (cur_bn, cur_bd);
                let (en, ed) = Fraction::dyadic_i64_parts(offset + i as i64 + 1, total_shift);
                cur_bn = en;
                cur_bd = ed;
                Hap::of_whole_parts(
                    bn,
                    bd,
                    en,
                    ed,
                    Value::Object(crate::OrderedMap::from_static_int(named_id, iv, false)),
                    Locations::from_packed_copy(packed_loc),
                    ContextKeys::default(),
                )
            }));
        } else {
            let (mut cur_bn, mut cur_bd) =
                Fraction::dyadic_i64_parts(offset + i64::from(d.part_begin0), total_shift);
            out.extend(
                d.part_ends[..met]
                    .iter()
                    .zip(&d.ints[..met])
                    .map(|(&pe, &iv)| {
                        let (bn, bd) = (cur_bn, cur_bd);
                        let (en, ed) =
                            Fraction::dyadic_i64_parts(offset + i64::from(pe), total_shift);
                        cur_bn = en;
                        cur_bd = ed;
                        Hap::of_whole_parts(
                            bn,
                            bd,
                            en,
                            ed,
                            Value::Object(crate::OrderedMap::from_static_int(named_id, iv, false)),
                            Locations::from_packed_copy(packed_loc),
                            ContextKeys::default(),
                        )
                    }),
            );
        }
        idx += 1;
        if idx == pat_count {
            idx = 0;
        }
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    Some(true)
}

/// Emit one whole cycle `cycle` of a single-layer power-of-two `Node::Sequence`
/// directly scaled by `1 / 2^fast_shift` into `out` in a single pass, avoiding
/// per-cycle `query_layers` dispatch and post-pass `Hap::map_times`.
pub(crate) fn push_whole_cycle_scaled_pow2(
    thread: &QueryThread,
    layers: &SharedLayers,
    cycle: i128,
    fast_shift: u32,
    from: usize,
    out: &mut Vec<Hap>,
) -> Option<Result<(), SequenceStop>> {
    if layers.len() != 1 {
        return None;
    }
    let layer = &layers[0];
    if layer.source().is_some() || !layer.in_cycles() || layer.period() != Fraction::ONE {
        return None;
    }
    let cycle_i64 = i64::try_from(cycle).ok()?;
    let listing = layer.listing();
    listing.with_grid_view(|grid| {
        if grid.rare.is_some_and(SpareRare::has_cuts) || !grid.ticks.is_power_of_two() {
            return None;
        }
        let GridStepsRef::Small(steps) = grid.steps else {
            return None;
        };
        let met = steps.len();
        if met < 2 {
            return None;
        }
        let ticks_i64 = i64::from(grid.ticks.get());
        let total_shift = grid.ticks.trailing_zeros().checked_add(fast_shift)?;
        if total_shift >= 63 {
            return None;
        }
        let offset = cycle_i64.checked_mul(ticks_i64)?;
        offset.checked_add(ticks_i64)?;

        let maker = layer.maker(Some((layers, 0)));
        let empty_keys = maker.keys.is_empty();

        // Fast path for single built-in integer control grids (<= 64 steps)
        // with uniform packed location and empty keys: emits via `TrustedLen`
        // `Vec::extend` with zero per-hap capacity, enum, or refcount work.
        if met <= 64
            && empty_keys
            && maker.contexts.is_none()
            && let Values::SingleBuiltin(_, _, named_id, values) = maker.values
        {
            let loc0 = steps[0].loc;
            let mut ints = [0i8; 64];
            let mut fast_ok = true;
            let mut prev = (0u16, 0u16);
            let mut contiguous = true;
            for (i, &s) in steps.iter().enumerate() {
                if i64::from(s.part_end) > ticks_i64
                    || (i > 0 && prev > (s.part_begin, s.part_end))
                    || s.loc != loc0
                {
                    fast_ok = false;
                    break;
                }
                if i > 0 && s.part_begin != prev.1 {
                    contiguous = false;
                }
                prev = (s.part_begin, s.part_end);
                let Some(n) = values
                    .get(usize::from(s.value))
                    .and_then(crate::value::static_int_of)
                else {
                    fast_ok = false;
                    break;
                };
                ints[i] = n;
            }
            if fast_ok {
                let step_loc = grid.locations(0);
                let dressed = match maker.loc_dress {
                    Some(dress) => dress.around_owned(step_loc),
                    None => step_loc,
                };
                if let Some(packed_loc) = dressed.as_packed_copy() {
                    if !thread.charge(out.len() - from + met) {
                        return Some(Err(SequenceStop::Query));
                    }
                    out.reserve(met);
                    let dyadic_in_bounds = total_shift < 24
                        && offset.abs() <= (1i64 << 36)
                        && ticks_i64 <= (1i64 << 24);
                    let step_pairs = steps.iter().zip(&ints[..met]);
                    if contiguous {
                        if dyadic_in_bounds {
                            let (mut cur_bn, mut cur_bd) = Fraction::dyadic_i64_parts(
                                offset + i64::from(steps[0].part_begin),
                                total_shift,
                            );
                            out.extend(step_pairs.map(|(&s, &iv)| {
                                let (bn, bd) = (cur_bn, cur_bd);
                                let (en, ed) = Fraction::dyadic_i64_parts(
                                    offset + i64::from(s.part_end),
                                    total_shift,
                                );
                                cur_bn = en;
                                cur_bd = ed;
                                Hap::of_whole_parts(
                                    bn,
                                    bd,
                                    en,
                                    ed,
                                    Value::Object(crate::OrderedMap::from_static_int(
                                        named_id, iv, false,
                                    )),
                                    Locations::from_packed_copy(packed_loc),
                                    ContextKeys::default(),
                                )
                            }));
                        } else {
                            let mut cur_b = Fraction::dyadic_i64_small(
                                offset + i64::from(steps[0].part_begin),
                                total_shift,
                            );
                            out.extend(step_pairs.map(|(&s, &iv)| {
                                let b = cur_b;
                                let e = Fraction::dyadic_i64_small(
                                    offset + i64::from(s.part_end),
                                    total_shift,
                                );
                                cur_b = e;
                                let ts = TimeSpan::new(b, e);
                                Hap::of_sequence(
                                    ts,
                                    ts,
                                    Value::Object(crate::OrderedMap::from_static_int(
                                        named_id, iv, false,
                                    )),
                                    Locations::from_packed_copy(packed_loc),
                                    ContextKeys::default(),
                                )
                            }));
                        }
                    } else {
                        let mut last_tick = u16::MAX;
                        let mut last_time = Fraction::ZERO;
                        out.extend(step_pairs.map(|(&s, &iv)| {
                            let b = if s.part_begin == last_tick {
                                last_time
                            } else if dyadic_in_bounds {
                                Fraction::dyadic_i64_in_bounds(
                                    offset + i64::from(s.part_begin),
                                    total_shift,
                                )
                            } else {
                                Fraction::dyadic_i64_small(
                                    offset + i64::from(s.part_begin),
                                    total_shift,
                                )
                            };
                            let e = if dyadic_in_bounds {
                                Fraction::dyadic_i64_in_bounds(
                                    offset + i64::from(s.part_end),
                                    total_shift,
                                )
                            } else {
                                Fraction::dyadic_i64_small(
                                    offset + i64::from(s.part_end),
                                    total_shift,
                                )
                            };
                            last_tick = s.part_end;
                            last_time = e;
                            let ts = TimeSpan::new(b, e);
                            Hap::of_sequence(
                                ts,
                                ts,
                                Value::Object(crate::OrderedMap::from_static_int(
                                    named_id, iv, false,
                                )),
                                Locations::from_packed_copy(packed_loc),
                                ContextKeys::default(),
                            )
                        }));
                    }
                    thread.note_accumulated(out.len() - from);
                    thread.note_materialised(met);
                    return Some(Ok(()));
                }
            }
        }

        if i64::from(steps[met - 1].part_end) > ticks_i64
            || !steps
                .windows(2)
                .all(|w| (w[0].part_begin, w[0].part_end) <= (w[1].part_begin, w[1].part_end))
        {
            return None;
        }
        if !thread.charge(out.len() - from + met) {
            return Some(Err(SequenceStop::Query));
        }
        out.reserve(met);
        let mut last_loc_raw: Option<u16> = None;
        let mut last_loc = Locations::new();
        let mut last_tick = u16::MAX;
        let mut last_time = Fraction::ZERO;
        out.extend(steps.iter().enumerate().map(|(index, &s)| {
            let b = if s.part_begin == last_tick {
                last_time
            } else {
                Fraction::dyadic_i64_small(offset + i64::from(s.part_begin), total_shift)
            };
            let e = Fraction::dyadic_i64_small(offset + i64::from(s.part_end), total_shift);
            last_tick = s.part_end;
            last_time = e;
            let ts = TimeSpan::new(b, e);
            let value = maker
                .values
                .get(usize::from(s.value))
                .expect("a step holds a value of its layer");
            let context = if let Some(contexts) = maker.contexts {
                contexts[index].clone()
            } else if last_loc_raw == Some(s.loc) {
                last_loc.clone()
            } else {
                let step_loc = grid.locations(index);
                let dressed = match maker.loc_dress {
                    Some(dress) => dress.around_owned(step_loc),
                    None => step_loc,
                };
                last_loc_raw = Some(s.loc);
                last_loc = dressed.clone();
                dressed
            };
            let keys = if empty_keys {
                ContextKeys::default()
            } else {
                maker.keys.clone()
            };
            Hap::of_sequence(ts, ts, value, context, keys)
        }));
        thread.note_accumulated(out.len() - from);
        thread.note_materialised(met);
        Some(Ok(()))
    })?
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_single_layer_static_int_contiguous(
    thread: &QueryThread,
    grid: &GridView<'_>,
    steps: &[SmallGridStep],
    named_id: u16,
    values: &[Value],
    packed_loc: PackedLocations,
    p_i64: i64,
    first_shift: i64,
    turn_count: usize,
    total_haps: usize,
    from: usize,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_STEPS: usize = 64;
    let len = steps.len();
    let ticks_pow2 = grid
        .ticks
        .is_power_of_two()
        .then(|| grid.ticks.trailing_zeros())
        .filter(|&shift| shift < 24);
    let mut pairs = [(0i64, std::num::NonZeroU32::MIN, 0i64, 0i8); MAX_STEPS];
    if let Some(shift) = ticks_pow2 {
        for (dst, &s) in pairs[..len].iter_mut().zip(steps.iter()) {
            let Some(iv) = values
                .get(usize::from(s.value))
                .and_then(crate::value::static_int_of)
            else {
                return false;
            };
            let (bn, bd) = Fraction::dyadic_i64_parts(i64::from(s.part_end), shift);
            let step_n = p_i64 * i64::from(bd.get());
            let cur_n = bn + first_shift * i64::from(bd.get());
            *dst = (cur_n, bd, step_n, iv);
        }
    } else {
        for (dst, &s) in pairs[..len].iter_mut().zip(steps.iter()) {
            let Some(iv) = values
                .get(usize::from(s.value))
                .and_then(crate::value::static_int_of)
            else {
                return false;
            };
            let base_e = grid.made_small_with(i64::from(s.part_end), None);
            let bd = std::num::NonZeroU32::new(base_e.denom() as u32)
                .unwrap_or(std::num::NonZeroU32::MIN);
            let bn = base_e.numer() as i64;
            let step_n = p_i64 * i64::from(bd.get());
            let cur_n = bn + first_shift * i64::from(bd.get());
            *dst = (cur_n, bd, step_n, iv);
        }
    }
    let (mut cur_b0_n, cur_b0_d) = if let Some(shift) = ticks_pow2 {
        let (bn, bd) = Fraction::dyadic_i64_parts(i64::from(steps[0].part_begin), shift);
        (bn + first_shift * i64::from(bd.get()), bd)
    } else {
        let base_b0 = grid.made_small_with(i64::from(steps[0].part_begin), None);
        let bd =
            std::num::NonZeroU32::new(base_b0.denom() as u32).unwrap_or(std::num::NonZeroU32::MIN);
        (
            base_b0.numer() as i64 + first_shift * i64::from(bd.get()),
            bd,
        )
    };
    let b0_inc = p_i64 * i64::from(cur_b0_d.get());

    crate::hap::reserve_haps(out, total_haps);
    let pair_slice = &mut pairs[..len];
    {
        let (mut cur_bn, mut cur_bd) = (cur_b0_n, cur_b0_d);
        out.extend(pair_slice.iter().map(|&(en, ed, _, iv)| {
            let (bn, bd) = (cur_bn, cur_bd);
            cur_bn = en;
            cur_bd = ed;
            Hap::of_whole_parts(
                bn,
                bd,
                en,
                ed,
                Value::Object(crate::OrderedMap::from_static_int(named_id, iv, false)),
                Locations::from_packed_copy(packed_loc),
                ContextKeys::default(),
            )
        }));
    }
    for turn in 1..turn_count {
        if (turn & 3) == 0 && thread.stop_requested() {
            out.truncate(from);
            return true;
        }
        cur_b0_n += b0_inc;
        let (mut cur_bn, mut cur_bd) = (cur_b0_n, cur_b0_d);
        out.extend(pair_slice.iter_mut().map(|p| {
            let (bn, bd) = (cur_bn, cur_bd);
            p.0 += p.2;
            let (en, ed) = (p.0, p.1);
            cur_bn = en;
            cur_bd = ed;
            Hap::of_whole_parts(
                bn,
                bd,
                en,
                ed,
                Value::Object(crate::OrderedMap::from_static_int(named_id, p.3, false)),
                Locations::from_packed_copy(packed_loc),
                ContextKeys::default(),
            )
        }));
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    true
}

/// Direct sorted emission for single-layer whole-turn integer-period
/// `Node::Sequence` queries when `Order::Sorted` is requested. Skips post-sort
/// scans, pre-materializes per-step values and spans once, and writes via
/// `TrustedLen` `Vec::extend`.
fn query_single_layer_sorted_onto(
    thread: &QueryThread,
    layers: &SharedLayers,
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_GENERAL_STEPS: usize = 64;
    const MAX_FAST_STEPS: usize = 256;
    let layer = &layers[0];
    if layer.source().is_some() {
        return super::query_single_source_sorted_onto(thread, layers, state, out);
    }
    let span = state.span;
    if span.begin >= span.end || span.begin.denom() != 1 || span.end.denom() != 1 {
        return false;
    }
    let period = layer.period();
    if period.denom() != 1 || period.numer() <= 0 {
        return false;
    }
    let p_cycles = period.numer();
    let span_b = span.begin.numer();
    let span_e = span.end.numer();
    if span_b.abs() > (1i128 << 30)
        || span_e.abs() > (1i128 << 30)
        || (span_e - span_b) > MAX_QUERY_SPAN_CYCLES
        || p_cycles > (1i128 << 20)
    {
        return false;
    }
    let start_turn = span_b.div_euclid(p_cycles);
    let start_rem = span_b.rem_euclid(p_cycles);
    let last_turn = (span_e - 1).div_euclid(p_cycles);
    let end_rem = (span_e - 1).rem_euclid(p_cycles) + 1;
    let partial = start_rem != 0 || end_rem != p_cycles;
    let in_cycles = layer.in_cycles();
    let end_turn = last_turn + 1;
    let Some(turn_count) = usize::try_from(end_turn - start_turn).ok() else {
        return false;
    };
    if turn_count == 0 {
        return true;
    }
    let p_i64 = p_cycles as i64;
    let start_i64 = start_turn as i64;
    let end_i64 = end_turn as i64;
    let first_shift = start_i64.checked_mul(p_i64);
    let last_shift = (end_i64 - 1).checked_mul(p_i64);
    let (Some(first_shift), Some(last_shift)) = (first_shift, last_shift) else {
        return false;
    };

    let from = out.len();
    layer
        .listing()
        .with_grid_view(|grid| {
            if grid.rare.is_some_and(SpareRare::has_cuts) {
                return false;
            }
            let GridStepsRef::Small(steps) = grid.steps else {
                if turn_count == 1
                    && let GridStepsRef::Wide(wsteps) = grid.steps
                {
                    let len = wsteps.len();
                    if len == 0 {
                        return true;
                    }
                    let ticks_u32 = grid.ticks.get();
                    let Some(period_ticks) = p_i64.checked_mul(i64::from(ticks_u32)) else {
                        return false;
                    };
                    let start_cut = (start_rem as u64) * u64::from(ticks_u32);
                    let end_cut = (end_rem as u64) * u64::from(ticks_u32);
                    let first_start = if start_rem == 0 {
                        0
                    } else {
                        let idx = wsteps.partition_point(|s| u64::from(s.part_begin) < start_cut);
                        if !in_cycles {
                            if wsteps[..idx]
                                .iter()
                                .any(|s| u64::from(s.part_end) > start_cut)
                            {
                                return false;
                            }
                        } else if idx > 0 && u64::from(wsteps[idx - 1].part_end) > start_cut {
                            return false;
                        }
                        idx
                    };
                    let last_end = if end_rem == p_cycles {
                        len
                    } else {
                        let idx = wsteps.partition_point(|s| u64::from(s.part_begin) < end_cut);
                        if idx > 0 && u64::from(wsteps[idx - 1].part_end) > end_cut {
                            return false;
                        }
                        idx
                    };
                    let total_haps = last_end.saturating_sub(first_start);
                    if total_haps == 0 {
                        return true;
                    }
                    let active_slice = &wsteps[first_start..last_end];
                    let end_bound = if end_rem == p_cycles {
                        period_ticks
                    } else {
                        end_cut as i64
                    };
                    let mut prev = active_slice[0];
                    if i64::from(prev.part_end) > end_bound {
                        return false;
                    }
                    for &s in &active_slice[1..] {
                        if i64::from(s.part_end) > end_bound
                            || (prev.part_begin, prev.part_end) > (s.part_begin, s.part_end)
                        {
                            return false;
                        }
                        prev = s;
                    }
                    let bounds_ok = ticks_u32 <= 65_536
                        && span_b.abs() <= (1i128 << 20)
                        && span_e.abs() <= (1i128 << 20)
                        && p_cycles <= 1024;
                    let maker = layer.maker(Some((layers, 0)));
                    if bounds_ok
                        && maker.contexts.is_none()
                        && let Values::SeqLayer(own_layers, layer_idx) = maker.values
                    {
                        if !thread.charge(total_haps) {
                            return true;
                        }
                        return emit_single_layer_seq_wide_single_turn(
                            thread,
                            &grid,
                            wsteps,
                            own_layers,
                            layer_idx,
                            maker.loc_dress,
                            maker.keys,
                            first_shift,
                            first_start,
                            last_end,
                            total_haps,
                            from,
                            out,
                        );
                    }
                }
                return false;
            };
            let len = steps.len();
            if len == 0 {
                return true;
            }
            let ticks_u32 = grid.ticks.get();
            let Some(period_ticks) = p_i64.checked_mul(i64::from(ticks_u32)) else {
                return false;
            };
            let start_cut = (start_rem as u64) * u64::from(ticks_u32);
            let end_cut = (end_rem as u64) * u64::from(ticks_u32);
            let first_start = if start_rem == 0 {
                0
            } else {
                let idx = steps.partition_point(|s| u64::from(s.part_begin) < start_cut);
                if !in_cycles {
                    if steps[..idx]
                        .iter()
                        .any(|s| u64::from(s.part_end) > start_cut)
                    {
                        return false;
                    }
                } else if idx > 0 && u64::from(steps[idx - 1].part_end) > start_cut {
                    return false;
                }
                idx
            };
            let last_end = if end_rem == p_cycles {
                len
            } else {
                let idx = steps.partition_point(|s| u64::from(s.part_begin) < end_cut);
                if !in_cycles {
                    if steps[..idx].iter().any(|s| u64::from(s.part_end) > end_cut) {
                        return false;
                    }
                } else if idx > 0 && u64::from(steps[idx - 1].part_end) > end_cut {
                    return false;
                }
                idx
            };
            let total_haps = if turn_count == 1 {
                last_end.saturating_sub(first_start)
            } else {
                let Some(mid) = (turn_count - 2).checked_mul(len) else {
                    return false;
                };
                let Some(t) = (len - first_start)
                    .checked_add(mid)
                    .and_then(|v| v.checked_add(last_end))
                else {
                    return false;
                };
                t
            };
            if total_haps == 0 {
                return true;
            }
            let (check_lo, check_hi) = if turn_count == 1 {
                (first_start, last_end)
            } else {
                (0, len)
            };
            let active_slice = &steps[check_lo..check_hi];
            let mut contiguous = true;
            let mut uniform_loc = true;
            let loc0 = active_slice[0].loc;
            let mut prev = active_slice[0];
            if i64::from(prev.part_end) > period_ticks {
                return false;
            }
            for &s in &active_slice[1..] {
                if i64::from(s.part_end) > period_ticks
                    || (prev.part_begin, prev.part_end) > (s.part_begin, s.part_end)
                {
                    return false;
                }
                if s.part_begin != prev.part_end {
                    contiguous = false;
                }
                if s.loc != loc0 {
                    uniform_loc = false;
                }
                prev = s;
            }
            if !thread.charge(total_haps) {
                return true;
            }

            let bounds_ok_by_ticks = ticks_u32 <= 65_536
                && span_b.abs() <= (1i128 << 20)
                && span_e.abs() <= (1i128 << 20)
                && p_cycles <= 1024;

            let maker = layer.maker(Some((layers, 0)));
            let empty_keys = maker.keys.is_empty();

            // Zero-staging single-turn streaming fast path for `Values::SeqLayer`
            // of arbitrary length (e.g. 16-cycle queries into 128-cycle cover
            // songs): emits `steps[first_start..last_end]` directly into `out`
            // with batched Arc cloning and zero stack staging arrays.
            if turn_count == 1
                && bounds_ok_by_ticks
                && maker.contexts.is_none()
                && let Values::SeqLayer(own_layers, layer_idx) = maker.values
                && emit_single_layer_seq_single_turn(
                    thread,
                    &grid,
                    steps,
                    own_layers,
                    layer_idx,
                    maker.loc_dress,
                    maker.keys,
                    uniform_loc,
                    first_shift,
                    first_start,
                    last_end,
                    total_haps,
                    from,
                    out,
                )
            {
                return true;
            }

            if len > MAX_FAST_STEPS {
                return false;
            }

            // Zero-Arc contiguous `StaticInt` + uniform `PackedLocations` + empty
            // keys fast path: fuses time, step-delta, and value setup into one
            // pass with a small stack frame.
            if len <= MAX_GENERAL_STEPS
                && !partial
                && contiguous
                && bounds_ok_by_ticks
                && empty_keys
                && uniform_loc
                && maker.contexts.is_none()
                && let Values::SingleBuiltin(_, _, named_id, values) = maker.values
            {
                let step_loc = grid.locations(0);
                let dressed = match maker.loc_dress {
                    Some(dress) => dress.around_owned(step_loc),
                    None => step_loc,
                };
                if let Some(packed_loc) = dressed.as_packed_copy()
                    && emit_single_layer_static_int_contiguous(
                        thread,
                        &grid,
                        steps,
                        named_id,
                        values,
                        packed_loc,
                        p_i64,
                        first_shift,
                        turn_count,
                        total_haps,
                        from,
                        out,
                    )
                {
                    return true;
                }
            }

            // Direct zero-`Fraction` / zero-`[Value]` fast path for up to 256
            // steps of a `SeqLayer` (e.g. `note("...").sound("piano")`): reduces
            // ticks once into compact integer parts + packed/spilled locations
            // (with `s.loc` deduplication) and emits via `TrustedLen` `Vec::extend`.
            if bounds_ok_by_ticks
                && maker.contexts.is_none()
                && let Values::SeqLayer(own_layers, layer_idx) = maker.values
                && emit_single_layer_seq_fast(
                    thread,
                    &grid,
                    steps,
                    own_layers,
                    layer_idx,
                    maker.loc_dress,
                    maker.keys,
                    uniform_loc,
                    p_i64,
                    start_i64,
                    end_i64,
                    first_start,
                    last_end,
                    total_haps,
                    from,
                    out,
                )
            {
                return true;
            }

            if len > MAX_GENERAL_STEPS {
                return false;
            }

            emit_single_layer_general(
                thread,
                &grid,
                steps,
                maker,
                contiguous,
                uniform_loc,
                empty_keys,
                bounds_ok_by_ticks,
                p_i64,
                start_i64,
                end_i64,
                first_shift,
                last_shift,
                first_start,
                last_end,
                total_haps,
                from,
                out,
            )
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
struct SingleFastStepEntry {
    bn: i32,
    en: i32,
    bd: NonZeroU32,
    ed: NonZeroU32,
    val: u16,
    spill: u8,
    loc: PackedLocations,
}

thread_local! {
    static SINGLE_FAST_ENTRIES: std::cell::RefCell<Option<Box<[SingleFastStepEntry; 256]>>> =
        const { std::cell::RefCell::new(None) };
}

/// Zero-staging streaming sorted emission for a single turn of a `Values::SeqLayer`
/// grid of arbitrary length (including 1000+ step cover songs queried over a
/// 4- or 16-cycle window). Avoids all stack staging arrays and `SPILL_CAP`
/// limits while still batching `SharedLayers` refcount increments once per layer.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_single_layer_seq_single_turn(
    thread: &QueryThread,
    grid: &GridView<'_>,
    steps: &[SmallGridStep],
    layers: &SharedLayers,
    layer_idx: u16,
    loc_dress: Option<&Dress>,
    keys: &ContextKeys,
    uniform_loc: bool,
    shift: i64,
    first_start: usize,
    last_end: usize,
    total_haps: usize,
    from: usize,
    out: &mut Vec<Hap>,
) -> bool {
    let empty_keys = keys.is_empty();
    let ticks_u32 = grid.ticks.get();
    let ticks_pow2 = grid
        .ticks
        .is_power_of_two()
        .then(|| grid.ticks.trailing_zeros())
        .filter(|&sh| sh < 24);
    let locates_alone = loc_dress.is_none_or(Dress::locates_alone);
    let (before_p0, before_p1, fast_loc_only) = match loc_dress {
        Some(dress) if !locates_alone => {
            let p0 = dress.before_packed[0];
            let p1 = dress.before_packed[1];
            let fast = p0 != 0 && dress.tail.as_deref().is_none_or(|t| t.after.is_empty());
            (p0, p1, fast)
        }
        _ => (0, 0, false),
    };
    let loc_base = grid.base & !Grid::SMALL;
    let uniform_built = uniform_loc.then(|| grid.locations_dressed(first_start, loc_dress));

    crate::hap::reserve_haps(out, total_haps);
    let mut batch = layers.clone_batch(total_haps);

    let mut run = |tick_grid: Option<&TickGrid>| {
        let mut last_tick = u16::MAX;
        let mut last_rat = (0i64, NonZeroU32::MIN);
        let mut reduce = |tick: u16| -> (i64, NonZeroU32) {
            if tick == last_tick {
                return last_rat;
            }
            let (n, d) = if let Some(sh) = ticks_pow2 {
                Fraction::dyadic_i64_parts(i64::from(tick), sh)
            } else if let Some(tg) = tick_grid {
                tg.parts_u32(i64::from(tick))
            } else {
                crate::query::reduce_i64_u32(i64::from(tick), ticks_u32)
            };
            let r = (n + shift * i64::from(d.get()), d);
            last_tick = tick;
            last_rat = r;
            r
        };
        let mut last_loc_key = u16::MAX;
        let mut last_loc_val = Locations::new();
        for (offset_i, &s) in steps[first_start..last_end].iter().enumerate() {
            let i = first_start + offset_i;
            let (bn, bd) = reduce(s.part_begin);
            let (en, ed) = reduce(s.part_end);
            let context = if let Some(u) = &uniform_built {
                u.clone()
            } else if s.loc == last_loc_key {
                last_loc_val.clone()
            } else {
                let raw_loc = s.loc;
                let loc = if raw_loc != 0
                    && (raw_loc & SmallGridStep::SPARE) == 0
                    && (locates_alone || (fast_loc_only && before_p1 == 0))
                {
                    let begin = loc_base + u32::from(raw_loc >> SmallGridStep::LENGTH_BITS);
                    let length = u32::from((raw_loc & SmallGridStep::LENGTH_MASK) - 1);
                    if let Some(step_packed) = Locations::pack_small(begin, length) {
                        let p = if locates_alone {
                            PackedLocations::from_pair(step_packed, 0)
                        } else {
                            PackedLocations::from_pair(before_p0, step_packed)
                        };
                        Locations::from_packed_copy(p)
                    } else {
                        grid.locations_dressed(i, loc_dress)
                    }
                } else {
                    grid.locations_dressed(i, loc_dress)
                };
                last_loc_key = raw_loc;
                last_loc_val = loc.clone();
                loc
            };
            let hap_keys = if empty_keys {
                ContextKeys::default()
            } else {
                keys.clone()
            };
            out.push(Hap::of_whole_parts(
                bn,
                bd,
                en,
                ed,
                Value::Object(crate::OrderedMap::from_seq_layer_owned(
                    batch.take(),
                    layer_idx,
                    u32::from(s.value),
                )),
                context,
                hap_keys,
            ));
        }
    };

    if ticks_pow2.is_some() {
        run(None);
    } else {
        with_tick_grid(grid.ticks, run);
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    true
}

/// Zero-staging streaming sorted emission for a single turn of a `GridStepsRef::Wide`
/// `Values::SeqLayer` grid (e.g. 128-cycle cover songs whose tick counts exceed `u16::MAX`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_single_layer_seq_wide_single_turn(
    thread: &QueryThread,
    grid: &GridView<'_>,
    steps: &[GridStep],
    layers: &SharedLayers,
    layer_idx: u16,
    loc_dress: Option<&Dress>,
    keys: &ContextKeys,
    shift: i64,
    first_start: usize,
    last_end: usize,
    total_haps: usize,
    from: usize,
    out: &mut Vec<Hap>,
) -> bool {
    let empty_keys = keys.is_empty();
    let ticks_u32 = grid.ticks.get();
    let ticks_pow2 = grid
        .ticks
        .is_power_of_two()
        .then(|| grid.ticks.trailing_zeros())
        .filter(|&sh| sh < 24);
    crate::hap::reserve_haps(out, total_haps);
    let mut batch = layers.clone_batch(total_haps);
    let mut run = |tick_grid: Option<&TickGrid>| {
        let mut last_tick = u32::MAX;
        let mut last_rat = (0i64, NonZeroU32::MIN);
        let mut reduce = |tick: u32| -> (i64, NonZeroU32) {
            if tick == last_tick {
                return last_rat;
            }
            let (n, d) = if let Some(sh) = ticks_pow2 {
                Fraction::dyadic_i64_parts(i64::from(tick), sh)
            } else if let Some(tg) = tick_grid {
                tg.parts_u32(i64::from(tick))
            } else {
                crate::query::reduce_i64_u32(i64::from(tick), ticks_u32)
            };
            let r = (n + shift * i64::from(d.get()), d);
            last_tick = tick;
            last_rat = r;
            r
        };
        let mut last_loc_key = u32::MAX;
        let mut last_loc_val = Locations::new();
        for (offset_i, &s) in steps[first_start..last_end].iter().enumerate() {
            let i = first_start + offset_i;
            let (bn, bd) = reduce(s.part_begin);
            let (en, ed) = reduce(s.part_end);
            let context = if s.loc.0 == last_loc_key {
                last_loc_val.clone()
            } else {
                let loc = grid.locations_dressed(i, loc_dress);
                last_loc_key = s.loc.0;
                last_loc_val = loc.clone();
                loc
            };
            let hap_keys = if empty_keys {
                ContextKeys::default()
            } else {
                keys.clone()
            };
            out.push(Hap::of_whole_parts(
                bn,
                bd,
                en,
                ed,
                Value::Object(crate::OrderedMap::from_seq_layer_owned(
                    batch.take(),
                    layer_idx,
                    s.value,
                )),
                context,
                hap_keys,
            ));
        }
    };
    if ticks_pow2.is_some() {
        run(None);
    } else {
        with_tick_grid(grid.ticks, run);
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_single_layer_seq_fast(
    thread: &QueryThread,
    grid: &GridView<'_>,
    steps: &[SmallGridStep],
    layers: &SharedLayers,
    layer_idx: u16,
    loc_dress: Option<&Dress>,
    keys: &ContextKeys,
    uniform_loc: bool,
    p_i64: i64,
    start_i64: i64,
    end_i64: i64,
    first_start: usize,
    last_end: usize,
    total_haps: usize,
    from: usize,
    out: &mut Vec<Hap>,
) -> bool {
    const SPILL_CAP: usize = 128;
    const SPILL_PACKED: u8 = u8::MAX;
    const SPILL_REBUILD: u8 = u8::MAX - 1;
    let len = steps.len();
    let empty_keys = keys.is_empty();
    let ticks_u32 = grid.ticks.get();
    let ticks_pow2 = grid
        .ticks
        .is_power_of_two()
        .then(|| grid.ticks.trailing_zeros())
        .filter(|&sh| sh < 24);
    let mut spilled_locs: [Locations; SPILL_CAP] = [const { Locations::new() }; SPILL_CAP];
    let mut spilled_len = 0usize;
    let mut all_packed = true;
    let mut uniform_spill = SPILL_PACKED;
    let uniform_packed = if uniform_loc {
        let dressed = grid.locations_dressed(0, loc_dress);
        if let Some(p) = dressed.as_packed_copy() {
            Some(p)
        } else {
            all_packed = false;
            spilled_locs[0] = dressed;
            spilled_len = 1;
            uniform_spill = 0;
            None
        }
    } else {
        None
    };

    let zero_loc = Locations::new().as_packed_copy().expect("empty packed");
    SINGLE_FAST_ENTRIES.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let entries = slot.get_or_insert_with(|| {
            Box::new(
                [SingleFastStepEntry {
                    bn: 0,
                    en: 0,
                    bd: NonZeroU32::MIN,
                    ed: NonZeroU32::MIN,
                    val: 0,
                    spill: SPILL_PACKED,
                    loc: zero_loc,
                }; 256],
            )
        });

        let locates_alone = loc_dress.is_none_or(Dress::locates_alone);
        let (before_p0, before_p1, fast_loc_only) = match loc_dress {
            Some(dress) if !locates_alone => {
                let p0 = dress.before_packed[0];
                let p1 = dress.before_packed[1];
                let fast = p0 != 0 && dress.tail.as_deref().is_none_or(|t| t.after.is_empty());
                (p0, p1, fast)
            }
            _ => (0, 0, false),
        };
        let loc_base = grid.base & !Grid::SMALL;
        let single_turn = start_i64 + 1 == end_i64;
        let (fill_lo, fill_hi) = if single_turn {
            (first_start, last_end)
        } else {
            (0, len)
        };

        let mut fill_entries = |tick_grid: Option<&TickGrid>| {
            let mut last_tick = u16::MAX;
            let mut last_rat = (0i32, NonZeroU32::MIN);
            let mut reduce = |tick: u16| -> (i32, NonZeroU32) {
                if tick == last_tick {
                    return last_rat;
                }
                let (n, d) = if let Some(sh) = ticks_pow2 {
                    Fraction::dyadic_i64_parts(i64::from(tick), sh)
                } else if let Some(tg) = tick_grid {
                    tg.parts_u32(i64::from(tick))
                } else {
                    crate::query::reduce_i64_u32(i64::from(tick), ticks_u32)
                };
                let r = (n as i32, d);
                last_tick = tick;
                last_rat = r;
                r
            };
            let mut loc_dedup = [(u16::MAX, 0u16); 4];
            let mut loc_dedup_len = 0usize;
            let mut last_loc_key = u16::MAX;
            let mut last_loc_idx = 0usize;

            for (offset_i, &s) in steps[fill_lo..fill_hi].iter().enumerate() {
                let i = fill_lo + offset_i;
                let (bn, bd) = reduce(s.part_begin);
                let (en, ed) = reduce(s.part_end);
                let (loc, spill) = if let Some(p) = uniform_packed {
                    (p, SPILL_PACKED)
                } else if uniform_loc {
                    (zero_loc, uniform_spill)
                } else if s.loc == last_loc_key {
                    (entries[last_loc_idx].loc, entries[last_loc_idx].spill)
                } else if let Some(prev_i) = loc_dedup[..loc_dedup_len]
                    .iter()
                    .find_map(|&(k, prev)| (k == s.loc).then_some(usize::from(prev)))
                {
                    last_loc_key = s.loc;
                    last_loc_idx = prev_i;
                    (entries[prev_i].loc, entries[prev_i].spill)
                } else {
                    let raw_loc = s.loc;
                    let res = if raw_loc != 0
                        && (raw_loc & SmallGridStep::SPARE) == 0
                        && (locates_alone || (fast_loc_only && before_p1 == 0))
                    {
                        let begin = loc_base + u32::from(raw_loc >> SmallGridStep::LENGTH_BITS);
                        let length = u32::from((raw_loc & SmallGridStep::LENGTH_MASK) - 1);
                        if let Some(step_packed) = Locations::pack_small(begin, length) {
                            let p = if locates_alone {
                                PackedLocations::from_pair(step_packed, 0)
                            } else {
                                PackedLocations::from_pair(before_p0, step_packed)
                            };
                            (p, SPILL_PACKED)
                        } else {
                            let dressed = grid.locations_dressed(i, loc_dress);
                            if let Some(p) = dressed.as_packed_copy() {
                                (p, SPILL_PACKED)
                            } else if spilled_len < SPILL_CAP {
                                all_packed = false;
                                let idx = spilled_len;
                                spilled_locs[idx] = dressed;
                                spilled_len += 1;
                                (zero_loc, idx as u8)
                            } else {
                                all_packed = false;
                                (zero_loc, SPILL_REBUILD)
                            }
                        }
                    } else {
                        let dressed = grid.locations_dressed(i, loc_dress);
                        if let Some(p) = dressed.as_packed_copy() {
                            (p, SPILL_PACKED)
                        } else if spilled_len < SPILL_CAP {
                            all_packed = false;
                            let idx = spilled_len;
                            spilled_locs[idx] = dressed;
                            spilled_len += 1;
                            (zero_loc, idx as u8)
                        } else {
                            all_packed = false;
                            (zero_loc, SPILL_REBUILD)
                        }
                    };
                    if loc_dedup_len < loc_dedup.len() {
                        loc_dedup[loc_dedup_len] = (raw_loc, i as u16);
                        loc_dedup_len += 1;
                    }
                    last_loc_key = raw_loc;
                    last_loc_idx = i;
                    res
                };
                entries[i] = SingleFastStepEntry {
                    bn,
                    en,
                    bd,
                    ed,
                    val: s.value,
                    spill,
                    loc,
                };
            }
        };

        if ticks_pow2.is_some() {
            fill_entries(None);
        } else {
            with_tick_grid(grid.ticks, fill_entries);
        }

        crate::hap::reserve_haps(out, total_haps);
        let mut batch = layers.clone_batch(total_haps);
        if all_packed && empty_keys {
            for turn_idx in start_i64..end_i64 {
                if turn_idx != start_i64
                    && ((turn_idx - start_i64) & 3) == 0
                    && thread.stop_requested()
                {
                    out.truncate(from);
                    return true;
                }
                let lo = if turn_idx == start_i64 {
                    first_start
                } else {
                    0
                };
                let hi = if turn_idx == end_i64 - 1 {
                    last_end
                } else {
                    len
                };
                if lo >= hi {
                    continue;
                }
                let shift = turn_idx * p_i64;
                out.extend(entries[lo..hi].iter().map(|e| {
                    Hap::of_whole_parts(
                        i64::from(e.bn) + shift * i64::from(e.bd.get()),
                        e.bd,
                        i64::from(e.en) + shift * i64::from(e.ed.get()),
                        e.ed,
                        Value::Object(crate::OrderedMap::from_seq_layer_owned(
                            batch.take(),
                            layer_idx,
                            u32::from(e.val),
                        )),
                        Locations::from_packed_copy(e.loc),
                        ContextKeys::default(),
                    )
                }));
            }
        } else {
            for turn_idx in start_i64..end_i64 {
                if turn_idx != start_i64
                    && ((turn_idx - start_i64) & 3) == 0
                    && thread.stop_requested()
                {
                    out.truncate(from);
                    return true;
                }
                let lo = if turn_idx == start_i64 {
                    first_start
                } else {
                    0
                };
                let hi = if turn_idx == end_i64 - 1 {
                    last_end
                } else {
                    len
                };
                if lo >= hi {
                    continue;
                }
                let shift = turn_idx * p_i64;
                out.extend((lo..hi).map(|step_i| {
                    let e = &entries[step_i];
                    let loc = match e.spill {
                        SPILL_PACKED => Locations::from_packed_copy(e.loc),
                        SPILL_REBUILD => grid.locations_dressed(step_i, loc_dress),
                        idx => spilled_locs[usize::from(idx)].clone(),
                    };
                    let hap_keys = if empty_keys {
                        ContextKeys::default()
                    } else {
                        keys.clone()
                    };
                    Hap::of_whole_parts(
                        i64::from(e.bn) + shift * i64::from(e.bd.get()),
                        e.bd,
                        i64::from(e.en) + shift * i64::from(e.ed.get()),
                        e.ed,
                        Value::Object(crate::OrderedMap::from_seq_layer_owned(
                            batch.take(),
                            layer_idx,
                            u32::from(e.val),
                        )),
                        loc,
                        hap_keys,
                    )
                }));
            }
        }
        let added = out.len() - from;
        if added > 0 {
            thread.note_accumulated(added);
            thread.note_materialised(added);
        }
        true
    })
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_single_layer_general(
    thread: &QueryThread,
    grid: &GridView<'_>,
    steps: &[SmallGridStep],
    maker: Maker<'_>,
    contiguous: bool,
    uniform_loc: bool,
    empty_keys: bool,
    bounds_ok_by_ticks: bool,
    p_i64: i64,
    start_i64: i64,
    end_i64: i64,
    first_shift: i64,
    last_shift: i64,
    first_start: usize,
    last_end: usize,
    total_haps: usize,
    from: usize,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_STEPS: usize = 64;
    let len = steps.len();
    let partial = first_start != 0 || last_end != len;
    let ticks_pow2 = grid
        .ticks
        .is_power_of_two()
        .then(|| grid.ticks.trailing_zeros());
    let mut last: Option<(u16, Fraction)> = None;
    let mut at0 = |tick: u16| -> Fraction {
        if let Some((made, time)) = last
            && made == tick
        {
            return time;
        }
        let time = if let Some(shift) = ticks_pow2
            && shift < 63
        {
            Fraction::dyadic_i64_small(i64::from(tick), shift)
        } else {
            grid.made_small_with(i64::from(tick), None)
        };
        last = Some((tick, time));
        time
    };

    let mut base_b = [Fraction::ZERO; MAX_STEPS];
    let mut base_e = [Fraction::ZERO; MAX_STEPS];
    if contiguous {
        base_b[0] = at0(steps[0].part_begin);
        if !bounds_ok_by_ticks
            && (base_b[0].checked_add_i64(first_shift).is_none()
                || base_b[0].checked_add_i64(last_shift).is_none())
        {
            return false;
        }
        for i in 0..len {
            let e = at0(steps[i].part_end);
            if !bounds_ok_by_ticks
                && (e.checked_add_i64(first_shift).is_none()
                    || e.checked_add_i64(last_shift).is_none())
            {
                return false;
            }
            base_e[i] = e;
        }
    } else {
        for i in 0..len {
            let b = at0(steps[i].part_begin);
            let e = at0(steps[i].part_end);
            if !bounds_ok_by_ticks
                && (b.checked_add_i64(first_shift).is_none()
                    || b.checked_add_i64(last_shift).is_none()
                    || e.checked_add_i64(first_shift).is_none()
                    || e.checked_add_i64(last_shift).is_none())
            {
                return false;
            }
            base_b[i] = b;
            base_e[i] = e;
        }
    }

    if !partial
        && empty_keys
        && uniform_loc
        && maker.contexts.is_none()
        && let Values::SingleBuiltin(_, _, named_id, values) = maker.values
    {
        let mut ints = [0i8; MAX_STEPS];
        let mut all_ints = true;
        for (dst, &s) in ints[..len].iter_mut().zip(steps.iter()) {
            if let Some(n) = values
                .get(usize::from(s.value))
                .and_then(crate::value::static_int_of)
            {
                *dst = n;
            } else {
                all_ints = false;
                break;
            }
        }
        if all_ints {
            let step_loc = grid.locations(0);
            let dressed = match maker.loc_dress {
                Some(dress) => dress.around_owned(step_loc),
                None => step_loc,
            };
            if let Some(packed_loc) = dressed.as_packed_copy() {
                crate::hap::reserve_haps(out, total_haps);
                if contiguous {
                    let mut pairs = [(Fraction::ZERO, 0i64, 0i8); MAX_STEPS];
                    for i in 0..len {
                        let cur_e = if first_shift == 0 {
                            base_e[i]
                        } else {
                            base_e[i].add_i64_in_bounds(first_shift)
                        };
                        pairs[i] = (cur_e, base_e[i].inline_step_raw(p_i64), ints[i]);
                    }
                    let mut cur_b0 = if first_shift == 0 {
                        base_b[0]
                    } else {
                        base_b[0].add_i64_in_bounds(first_shift)
                    };
                    let b0_inc = base_b[0].inline_step_raw(p_i64);
                    let pair_slice = &mut pairs[..len];
                    let turn_count = (end_i64 - start_i64) as usize;
                    {
                        let mut cur_b = cur_b0;
                        out.extend(pair_slice.iter().map(|&(e, _, iv)| {
                            let b = cur_b;
                            cur_b = e;
                            let ts = TimeSpan::new(b, e);
                            Hap::of_sequence(
                                ts,
                                ts,
                                Value::Object(crate::OrderedMap::from_static_int(
                                    named_id, iv, false,
                                )),
                                Locations::from_packed_copy(packed_loc),
                                ContextKeys::default(),
                            )
                        }));
                    }
                    for turn in 1..turn_count {
                        if (turn & 3) == 0 && thread.stop_requested() {
                            out.truncate(from);
                            return true;
                        }
                        cur_b0 = cur_b0.add_inline_step_raw(b0_inc);
                        let mut cur_b = cur_b0;
                        out.extend(pair_slice.iter_mut().map(|p| {
                            let b = cur_b;
                            let e = p.0.add_inline_step_raw(p.1);
                            p.0 = e;
                            cur_b = e;
                            let ts = TimeSpan::new(b, e);
                            Hap::of_sequence(
                                ts,
                                ts,
                                Value::Object(crate::OrderedMap::from_static_int(
                                    named_id, p.2, false,
                                )),
                                Locations::from_packed_copy(packed_loc),
                                ContextKeys::default(),
                            )
                        }));
                    }
                } else {
                    for turn_idx in start_i64..end_i64 {
                        if turn_idx != start_i64
                            && ((turn_idx - start_i64) & 3) == 0
                            && thread.stop_requested()
                        {
                            out.truncate(from);
                            return true;
                        }
                        let shift = turn_idx * p_i64;
                        out.extend((0..len).map(|i| {
                            let ts = TimeSpan::new(
                                base_b[i].add_i64_in_bounds(shift),
                                base_e[i].add_i64_in_bounds(shift),
                            );
                            Hap::of_sequence(
                                ts,
                                ts,
                                Value::Object(crate::OrderedMap::from_static_int(
                                    named_id, ints[i], false,
                                )),
                                Locations::from_packed_copy(packed_loc),
                                ContextKeys::default(),
                            )
                        }));
                    }
                }
                let added = out.len() - from;
                if added > 0 {
                    thread.note_accumulated(added);
                    thread.note_materialised(added);
                }
                return true;
            }
        }
    }

    let mut base_values: [Value; MAX_STEPS] = [const { Value::Undefined }; MAX_STEPS];
    for (dst, &s) in base_values[..len].iter_mut().zip(steps.iter()) {
        *dst = maker
            .values
            .get(usize::from(s.value))
            .expect("a step holds a value of its layer");
    }
    let single_loc = (uniform_loc && maker.contexts.is_none()).then(|| {
        let step_loc = grid.locations(0);
        match maker.loc_dress {
            Some(dress) => dress.around_owned(step_loc),
            None => step_loc,
        }
    });
    let mut base_locs: [Locations; MAX_STEPS] = [const { Locations::new() }; MAX_STEPS];
    let mut packed_locs = [Locations::new().as_packed_copy().expect("empty packed"); MAX_STEPS];
    let mut all_packed = false;
    if single_loc.is_none() {
        all_packed = true;
        for i in 0..len {
            let loc = if let Some(contexts) = maker.contexts {
                contexts[i].clone()
            } else {
                let step_loc = grid.locations(i);
                match maker.loc_dress {
                    Some(dress) => dress.around_owned(step_loc),
                    None => step_loc,
                }
            };
            if all_packed {
                if let Some(p) = loc.as_packed_copy() {
                    packed_locs[i] = p;
                } else {
                    all_packed = false;
                }
            }
            base_locs[i] = loc;
        }
    }
    let single_packed = single_loc.as_ref().and_then(Locations::as_packed_copy);

    crate::hap::reserve_haps(out, total_haps);
    for turn_idx in start_i64..end_i64 {
        if turn_idx != start_i64 && ((turn_idx - start_i64) & 3) == 0 && thread.stop_requested() {
            out.truncate(from);
            return true;
        }
        let lo = if turn_idx == start_i64 {
            first_start
        } else {
            0
        };
        let hi = if turn_idx == end_i64 - 1 {
            last_end
        } else {
            len
        };
        if lo >= hi {
            continue;
        }
        let shift = turn_idx * p_i64;
        if let Some(packed_loc) = single_packed {
            if contiguous {
                let first_b = if lo == 0 { base_b[0] } else { base_e[lo - 1] };
                let mut cur_b = first_b.add_i64_in_bounds(shift);
                out.extend(
                    base_e[lo..hi]
                        .iter()
                        .zip(&base_values[lo..hi])
                        .map(|(&be, val)| {
                            let b = cur_b;
                            let e = be.add_i64_in_bounds(shift);
                            cur_b = e;
                            let ts = TimeSpan::new(b, e);
                            let keys = if empty_keys {
                                ContextKeys::default()
                            } else {
                                maker.keys.clone()
                            };
                            Hap::of_sequence(
                                ts,
                                ts,
                                val.clone(),
                                Locations::from_packed_copy(packed_loc),
                                keys,
                            )
                        }),
                );
            } else {
                out.extend((lo..hi).map(|i| {
                    let ts = TimeSpan::new(
                        base_b[i].add_i64_in_bounds(shift),
                        base_e[i].add_i64_in_bounds(shift),
                    );
                    let keys = if empty_keys {
                        ContextKeys::default()
                    } else {
                        maker.keys.clone()
                    };
                    Hap::of_sequence(
                        ts,
                        ts,
                        base_values[i].clone(),
                        Locations::from_packed_copy(packed_loc),
                        keys,
                    )
                }));
            }
        } else if all_packed && contiguous {
            let first_b = if lo == 0 { base_b[0] } else { base_e[lo - 1] };
            let mut cur_b = first_b.add_i64_in_bounds(shift);
            out.extend((lo..hi).map(|i| {
                let b = cur_b;
                let e = base_e[i].add_i64_in_bounds(shift);
                cur_b = e;
                let ts = TimeSpan::new(b, e);
                let keys = if empty_keys {
                    ContextKeys::default()
                } else {
                    maker.keys.clone()
                };
                Hap::of_sequence(
                    ts,
                    ts,
                    base_values[i].clone(),
                    Locations::from_packed_copy(packed_locs[i]),
                    keys,
                )
            }));
        } else if contiguous {
            let first_b = if lo == 0 { base_b[0] } else { base_e[lo - 1] };
            let mut cur_b = first_b.add_i64_in_bounds(shift);
            out.extend((lo..hi).map(|i| {
                let b = cur_b;
                let e = base_e[i].add_i64_in_bounds(shift);
                cur_b = e;
                let ts = TimeSpan::new(b, e);
                let loc = match &single_loc {
                    Some(loc) => loc.clone(),
                    None => base_locs[i].clone(),
                };
                let keys = if empty_keys {
                    ContextKeys::default()
                } else {
                    maker.keys.clone()
                };
                Hap::of_sequence(ts, ts, base_values[i].clone(), loc, keys)
            }));
        } else {
            out.extend((lo..hi).map(|i| {
                let ts = TimeSpan::new(
                    base_b[i].add_i64_in_bounds(shift),
                    base_e[i].add_i64_in_bounds(shift),
                );
                let loc = match &single_loc {
                    Some(loc) => loc.clone(),
                    None => base_locs[i].clone(),
                };
                let keys = if empty_keys {
                    ContextKeys::default()
                } else {
                    maker.keys.clone()
                };
                Hap::of_sequence(ts, ts, base_values[i].clone(), loc, keys)
            }));
        }
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    true
}

/// Direct sorted emission for `Node::Sequence` queries when `Order::Sorted` is
/// requested. Handles single-layer integer-period grids directly, and for
/// multi-layer (`2..=16`) periodic stacks unrolls small unit-fraction (`1/q`)
/// layers to 1 cycle and emits repeating LCM super-periods linearly from a
/// pre-merged stack template.
pub(crate) fn query_sequence_sorted_onto(
    thread: &QueryThread,
    layers: &SharedLayers,
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    // A reversed span, which a negative speed asks, meets no step.
    if state.span.begin > state.span.end {
        return true;
    }
    let k = layers.len();
    if (1..=16).contains(&k)
        && state.span.begin < state.span.end
        && (state.span.begin.denom() != 1 || state.span.end.denom() != 1)
    {
        return query_multi_window_sorted_onto(thread, layers, state, out);
    }
    if k == 1 {
        if layers[0].source().is_some()
            && !layers[0].has_rev_order()
            && super::query_single_source_sorted_onto(thread, layers, state, out)
        {
            return true;
        }
        return query_single_layer_sorted_onto(thread, layers, state, out);
    }
    if (2..=MULTI_MAX_K).contains(&k) {
        if query_multi_sorted_inner(thread, layers, state, out) {
            return true;
        }
        return super::query_sequence_sorted_runs_onto(thread, layers, state, out);
    }
    false
}

/// Fast single-cycle fractional window path (e.g. `1/8`-cycle playback windows)
/// for `1..=16` periodic small-grid layers. Computes exact tick overlap in `i64`
/// without `i128` division, `Fraction` division, or per-layer `Layer::query_onto`
/// setup.
pub(crate) fn query_multi_window_sorted_onto(
    thread: &QueryThread,
    layers: &SharedLayers,
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    let from = out.len();
    let budget = thread.hap_budget();
    match query_multi_window_sorted_budgeted(layers, state, budget, out) {
        Ok(true) => {
            let added = out.len() - from;
            if added > 0 {
                thread.note_accumulated(added);
                thread.note_materialised(added);
            }
            true
        }
        Ok(false) => false,
        Err(limit) => {
            refuse(limit);
            true
        }
    }
}

/// Ultra-compact direct window emission for a single-layer `period == 1`
/// `CompactGrid::Uniform(count)` sequence (e.g. `n("0 .. 7").scale(...).s(...)`).
/// Computes active step indices in O(1) without binary search, step loads, or
/// multi-layer frame setup.
#[inline(never)]
pub(crate) fn try_query_single_uniform_window(
    layers: &SharedLayers,
    state: &State,
    hap_budget: u64,
) -> Option<Result<Vec<Hap>, QueryLimit>> {
    let layer = layers.first()?;
    if layers.len() != 1 || layer.small_period_parts() != Some((1, 1)) || !layer.is_direct() {
        return None;
    }
    let dress = layer.dress();
    if dress.tail.is_some() {
        return None;
    }
    let Some(FastSmallGrid::Uniform { count }) = layer.listing_fast_uncut() else {
        return None;
    };
    let n = usize::from(count);
    if n == 0 {
        return Some(Ok(Vec::new()));
    }
    let span = state.span;
    let (Ok(bn_i32), Ok(en_i32), Ok(sbd_u16), Ok(sed_u16)) = (
        i32::try_from(span.begin.numer()),
        i32::try_from(span.end.numer()),
        u16::try_from(span.begin.denom()),
        u16::try_from(span.end.denom()),
    ) else {
        return None;
    };
    let bn = i64::from(bn_i32);
    let en = i64::from(en_i32);
    let sbd = i64::from(sbd_u16);
    let sed = i64::from(sed_u16);
    if bn.abs() > (1i64 << 30)
        || en.abs() > (1i64 << 30)
        || bn * sed >= en * sbd
        || !sbd_u16.is_power_of_two()
        || !sed_u16.is_power_of_two()
    {
        return None;
    }
    let b_sh = sbd_u16.trailing_zeros();
    let e_sh = sed_u16.trailing_zeros();
    let cycle = bn >> b_sh;
    if cycle != ((en - 1) >> e_sh) {
        return None;
    }
    let ticks = u32::from(count);
    if cycle
        .unsigned_abs()
        .saturating_mul(u64::from(ticks))
        .saturating_add(u64::from(ticks))
        > i32::MAX as u64
    {
        return None;
    }
    let sbn = bn - (cycle << b_sh);
    let sen = en - (cycle << e_sh);
    let t = i64::from(ticks);
    let lo_num = sbn * t;
    let hi_num = sen * t;
    let i_lo = (lo_num >> b_sh).max(0) as usize;
    let i_hi = (((hi_num + sed - 1) >> e_sh) as usize).min(n);
    if i_lo >= i_hi {
        return Some(Ok(Vec::new()));
    }
    let emit = i_hi - i_lo;
    if emit as u64 > hap_budget {
        return Some(Err(QueryLimit::HapBudget { budget: hap_budget }));
    }
    let shift_ticks = cycle * t;
    let single_builtin_id =
        if layer.is_direct_keyed() && layer.named_id != 0 && !dress.has_set_map() {
            layer.named_id
        } else {
            0
        };
    let packed_ctx = PackedLocations::from_pair(dress.before_packed[0], dress.before_packed[1]);
    let dress_keys = dress.keys();
    let keys_empty = dress_keys.is_empty();
    let span_bd_nz = std::num::NonZeroU16::new(sbd_u16).expect("positive span denom <= 65535");
    let span_ed_nz = std::num::NonZeroU16::new(sed_u16).expect("positive span denom <= 65535");
    let make_hap =
        |i: usize, wbn: i64, wbd: std::num::NonZeroU32, wen: i64, wed: std::num::NonZeroU32| {
            let sb = i as i64;
            let se = sb + 1;
            let value = if single_builtin_id != 0
                && let Some(iv) = crate::value::static_int_of(&layer.values[i])
            {
                Value::Object(crate::OrderedMap::from_static_int(
                    single_builtin_id,
                    iv,
                    false,
                ))
            } else {
                Value::Object(crate::OrderedMap::from_seq_layer(layers, 0, i as u32))
            };
            let context = Locations::from_packed_copy(packed_ctx);
            let keys = if keys_empty {
                ContextKeys::default()
            } else {
                dress_keys.clone()
            };
            let clip_lo = (sb << b_sh) < lo_num;
            let clip_hi = (se << e_sh) > hi_num;
            if !clip_lo && !clip_hi {
                Hap::of_whole_parts(wbn, wbd, wen, wed, value, context, keys)
            } else {
                let wbd16 =
                    std::num::NonZeroU16::new(wbd.get() as u16).expect("grid denom <= 65535");
                let wed16 =
                    std::num::NonZeroU16::new(wed.get() as u16).expect("grid denom <= 65535");
                let (pbn32, pbd16) = if clip_lo {
                    (bn_i32, span_bd_nz)
                } else {
                    (wbn as i32, wbd16)
                };
                let (pen32, ped16) = if clip_hi {
                    (en_i32, span_ed_nz)
                } else {
                    (wen as i32, wed16)
                };
                Hap::of_cut_small(
                    pbn32, pbd16, pen32, ped16, wbn as i32, wbd16, wen as i32, wed16, value,
                    context, keys,
                )
            }
        };
    let mut out = Vec::with_capacity(emit);
    if ticks.is_power_of_two() {
        let sh = ticks.trailing_zeros();
        out.extend((i_lo..i_hi).map(|i| {
            let sb = i as i64;
            let (wbn, wbd) = Fraction::dyadic_i64_parts(shift_ticks + sb, sh);
            let (wen, wed) = Fraction::dyadic_i64_parts(shift_ticks + sb + 1, sh);
            make_hap(i, wbn, wbd, wen, wed)
        }));
    } else {
        out.extend((i_lo..i_hi).map(|i| {
            let sb = i as i64;
            let (wbn, wbd) = crate::query::reduce_i64_u32(shift_ticks + sb, ticks);
            let (wen, wed) = crate::query::reduce_i64_u32(shift_ticks + sb + 1, ticks);
            make_hap(i, wbn, wbd, wen, wed)
        }));
    }
    Some(Ok(out))
}

/// Budget-parameterized core of [`query_multi_window_sorted_onto`] so top-level
/// leaf queries check the hap budget in a register without TLS round-trips.
///
/// The hot loop handles power-of-two fractional windows over direct, uncut,
/// small-grid layers with zero `Fraction` construction, zero `GridView` stack
/// spills, and zero `Option<Locations>` drop glue. Any rare layer (cuts,
/// complex dress, spare locations, lazy `Table`, non-pow2 span) delegates to a
/// cold out-of-line helper so this function stays tiny and register-resident.
pub(crate) fn query_multi_window_sorted_budgeted(
    layers: &SharedLayers,
    state: &State,
    hap_budget: Option<u64>,
    out: &mut Vec<Hap>,
) -> Result<bool, QueryLimit> {
    let span = state.span;
    let (Ok(span_bn_i32), Ok(span_en_i32), Ok(sbd_u16), Ok(sed_u16)) = (
        i32::try_from(span.begin.numer()),
        i32::try_from(span.end.numer()),
        u16::try_from(span.begin.denom()),
        u16::try_from(span.end.denom()),
    ) else {
        return Ok(false);
    };
    let bn = i64::from(span_bn_i32);
    let en = i64::from(span_en_i32);
    let sbd = i64::from(sbd_u16);
    let sed = i64::from(sed_u16);
    if bn.abs() > (1i64 << 30) || en.abs() > (1i64 << 30) || bn * sed >= en * sbd {
        return Ok(false);
    }
    if !sbd_u16.is_power_of_two() || !sed_u16.is_power_of_two() {
        return query_multi_window_sorted_general(layers, state, hap_budget, out);
    }
    let b_sh = sbd_u16.trailing_zeros();
    let e_sh = sed_u16.trailing_zeros();
    let cycle = bn >> b_sh;
    if cycle != ((en - 1) >> e_sh) {
        return Ok(false);
    }
    let sbn = bn - (cycle << b_sh);
    let sen = en - (cycle << e_sh);
    let span_bd_nz = std::num::NonZeroU16::new(sbd_u16).expect("positive span denom <= 65535");
    let span_ed_nz = std::num::NonZeroU16::new(sed_u16).expect("positive span denom <= 65535");
    let single_layer = layers.len() == 1;
    let from = out.len();
    let abs_cycle = cycle.unsigned_abs();

    for (layer_idx, layer) in layers.iter().enumerate() {
        let Some((p_num, p_den)) = layer.small_period_parts() else {
            return query_layer_window_slow_from(layers, layer_idx, state, hap_budget, from, out);
        };
        let (p_cycles, q) = if p_den == 1 && p_num > 0 {
            (p_num, 1i64)
        } else if p_num == 1 && p_den > 1 && p_den <= 64 {
            (1i64, p_den)
        } else {
            out.truncate(from);
            return Ok(false);
        };
        let (shift, turn_off) = if q > 1 || p_cycles == 1 {
            (cycle, 0i64)
        } else if (p_cycles as u64).is_power_of_two() {
            let t = cycle & (p_cycles - 1);
            (cycle - t, t)
        } else {
            let t = cycle.rem_euclid(p_cycles);
            (cycle - t, t)
        };
        let dress = layer.dress();
        if !layer.is_direct() || dress.tail.is_some() {
            match query_layer_window_slow(
                layers,
                layer_idx,
                layer,
                p_cycles,
                q,
                shift,
                turn_off,
                bn,
                en,
                sbd,
                sed,
                Some(b_sh),
                Some(e_sh),
                sbn,
                sen,
                span_bn_i32,
                span_en_i32,
                span_bd_nz,
                span_ed_nz,
                single_layer,
                hap_budget,
                from,
                out,
            )? {
                true => continue,
                false => {
                    out.truncate(from);
                    return Ok(false);
                }
            }
        }
        let Some(fast_grid) = layer.listing_fast_uncut() else {
            match query_layer_window_slow(
                layers,
                layer_idx,
                layer,
                p_cycles,
                q,
                shift,
                turn_off,
                bn,
                en,
                sbd,
                sed,
                Some(b_sh),
                Some(e_sh),
                sbn,
                sen,
                span_bn_i32,
                span_en_i32,
                span_bd_nz,
                span_ed_nz,
                single_layer,
                hap_budget,
                from,
                out,
            )? {
                true => continue,
                false => {
                    out.truncate(from);
                    return Ok(false);
                }
            }
        };
        let single_builtin_id =
            if layer.is_direct_keyed() && layer.named_id != 0 && !dress.has_set_map() {
                layer.named_id
            } else {
                0
            };
        let (before0, before1) = (dress.before_packed[0], dress.before_packed[1]);
        let direct_keys = dress.keys();
        let direct_keys_empty = direct_keys.is_empty();

        match fast_grid {
            FastSmallGrid::Uniform { count } => {
                let n = usize::from(count);
                if n == 0 {
                    continue;
                }
                let ticks_u32 = u32::from(count);
                let t = i64::from(ticks_u32);
                let (bound_ticks, sub_ticks, u_lo, u_hi) = if q > 1 {
                    let st = if t == q {
                        1i64
                    } else if t % q == 0 {
                        t / q
                    } else {
                        out.truncate(from);
                        return Ok(false);
                    };
                    (st, st, (sbn * q) >> b_sh, (sen * q + sed - 1) >> e_sh)
                } else {
                    (p_cycles * t, 0i64, 0i64, 1i64)
                };
                if !layer.in_cycles() && t > bound_ticks {
                    out.truncate(from);
                    return Ok(false);
                }
                let (lo_num, hi_num) = if turn_off == 0 {
                    (sbn * t, sen * t)
                } else {
                    (turn_off * t * sbd + sbn * t, turn_off * t * sed + sen * t)
                };
                let lo_tick = lo_num >> b_sh;
                let hi_tick = (hi_num + sed - 1) >> e_sh;
                if (q == 1 && (t <= lo_tick || hi_tick <= 0)) || u_lo >= u_hi {
                    continue;
                }
                if abs_cycle
                    .saturating_mul(u64::from(ticks_u32))
                    .saturating_add(bound_ticks as u64)
                    > i32::MAX as u64
                {
                    match query_layer_window_slow(
                        layers,
                        layer_idx,
                        layer,
                        p_cycles,
                        q,
                        shift,
                        turn_off,
                        bn,
                        en,
                        sbd,
                        sed,
                        Some(b_sh),
                        Some(e_sh),
                        sbn,
                        sen,
                        span_bn_i32,
                        span_en_i32,
                        span_bd_nz,
                        span_ed_nz,
                        single_layer,
                        hap_budget,
                        from,
                        out,
                    )? {
                        true => continue,
                        false => {
                            out.truncate(from);
                            return Ok(false);
                        }
                    }
                }
                let packed_ctx = PackedLocations::from_pair(before0, before1);
                let ticks_pow2 = ticks_u32
                    .is_power_of_two()
                    .then(|| ticks_u32.trailing_zeros());
                let shift_ticks = shift * t;
                for u in u_lo..u_hi {
                    let tick_off = u * sub_ticks;
                    let i_lo = (lo_tick - tick_off).max(0) as usize;
                    let i_hi = ((hi_tick - tick_off).max(0) as usize).min(n);
                    for i in i_lo..i_hi {
                        if let Some(limit) = hap_budget
                            && (out.len() - from + 1) as u64 > limit
                        {
                            out.truncate(from);
                            return Err(QueryLimit::HapBudget { budget: limit });
                        }
                        if out.capacity() == from {
                            reserve_window_initial(
                                out,
                                from,
                                single_layer,
                                i_hi - i_lo,
                                layers.len(),
                            );
                        }
                        let sb = tick_off + i as i64;
                        let se = sb + 1;
                        let (wbn, wbd) = match ticks_pow2 {
                            Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + sb, sh),
                            None => crate::query::reduce_i64_u32(shift_ticks + sb, ticks_u32),
                        };
                        let (wen, wed) = match ticks_pow2 {
                            Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + se, sh),
                            None => crate::query::reduce_i64_u32(shift_ticks + se, ticks_u32),
                        };
                        let value = if single_builtin_id != 0
                            && let Some(iv) = crate::value::static_int_of(&layer.values[i])
                        {
                            Value::Object(crate::OrderedMap::from_static_int(
                                single_builtin_id,
                                iv,
                                false,
                            ))
                        } else {
                            Value::Object(crate::OrderedMap::from_seq_layer(
                                layers,
                                layer_idx as u16,
                                i as u32,
                            ))
                        };
                        let context = Locations::from_packed_copy(packed_ctx);
                        let keys = if direct_keys_empty {
                            ContextKeys::default()
                        } else {
                            direct_keys.clone()
                        };
                        let clip_lo = (sb << b_sh) < lo_num;
                        let clip_hi = (se << e_sh) > hi_num;
                        let hap = if !clip_lo && !clip_hi {
                            Hap::of_whole_parts(wbn, wbd, wen, wed, value, context, keys)
                        } else {
                            let wbd16 = std::num::NonZeroU16::new(wbd.get() as u16)
                                .expect("grid denom <= 65535");
                            let wed16 = std::num::NonZeroU16::new(wed.get() as u16)
                                .expect("grid denom <= 65535");
                            let (pbn32, pbd16) = if clip_lo {
                                (span_bn_i32, span_bd_nz)
                            } else {
                                (wbn as i32, wbd16)
                            };
                            let (pen32, ped16) = if clip_hi {
                                (span_en_i32, span_ed_nz)
                            } else {
                                (wen as i32, wed16)
                            };
                            Hap::of_cut_small(
                                pbn32, pbd16, pen32, ped16, wbn as i32, wbd16, wen as i32, wed16,
                                value, context, keys,
                            )
                        };
                        out.push(hap);
                    }
                }
            }
            FastSmallGrid::OneStep {
                ticks: ticks_u32,
                base: grid_base,
                part_begin,
                part_end,
                value: step_val,
                loc: step_loc,
            } => {
                let t = i64::from(ticks_u32);
                let (bound_ticks, sub_ticks, u_lo, u_hi) = if q > 1 {
                    let st = if t == q {
                        1i64
                    } else if t % q == 0 {
                        t / q
                    } else {
                        out.truncate(from);
                        return Ok(false);
                    };
                    (st, st, (sbn * q) >> b_sh, (sen * q + sed - 1) >> e_sh)
                } else {
                    (p_cycles * t, 0i64, 0i64, 1i64)
                };
                if !layer.in_cycles() && i64::from(part_end) > bound_ticks {
                    out.truncate(from);
                    return Ok(false);
                }
                let (lo_num, hi_num) = if turn_off == 0 {
                    (sbn * t, sen * t)
                } else {
                    (turn_off * t * sbd + sbn * t, turn_off * t * sed + sen * t)
                };
                let lo_tick = lo_num >> b_sh;
                let hi_tick = (hi_num + sed - 1) >> e_sh;
                if q == 1 && (i64::from(part_begin) >= hi_tick || i64::from(part_end) <= lo_tick) {
                    continue;
                }
                if u_lo >= u_hi {
                    continue;
                }
                if (step_loc & SmallGridStep::SPARE) != 0
                    || abs_cycle
                        .saturating_mul(u64::from(ticks_u32))
                        .saturating_add(bound_ticks as u64)
                        > i32::MAX as u64
                {
                    match query_layer_window_slow(
                        layers,
                        layer_idx,
                        layer,
                        p_cycles,
                        q,
                        shift,
                        turn_off,
                        bn,
                        en,
                        sbd,
                        sed,
                        Some(b_sh),
                        Some(e_sh),
                        sbn,
                        sen,
                        span_bn_i32,
                        span_en_i32,
                        span_bd_nz,
                        span_ed_nz,
                        single_layer,
                        hap_budget,
                        from,
                        out,
                    )? {
                        true => continue,
                        false => {
                            out.truncate(from);
                            return Ok(false);
                        }
                    }
                }
                let packed_ctx = if step_loc == 0 {
                    PackedLocations::from_pair(before0, before1)
                } else {
                    let begin = grid_base + u32::from(step_loc >> SmallGridStep::LENGTH_BITS);
                    let length = u32::from((step_loc & SmallGridStep::LENGTH_MASK) - 1);
                    let Some(packed) = Locations::pack_small(begin, length).and_then(|sp| {
                        if before0 == 0 {
                            Some(PackedLocations::from_pair(sp, 0))
                        } else if before1 == 0 {
                            Some(PackedLocations::from_pair(before0, sp))
                        } else {
                            PackedLocations::try_from_words([before0, before1, sp, 0])
                        }
                    }) else {
                        match query_layer_window_slow(
                            layers,
                            layer_idx,
                            layer,
                            p_cycles,
                            q,
                            shift,
                            turn_off,
                            bn,
                            en,
                            sbd,
                            sed,
                            Some(b_sh),
                            Some(e_sh),
                            sbn,
                            sen,
                            span_bn_i32,
                            span_en_i32,
                            span_bd_nz,
                            span_ed_nz,
                            single_layer,
                            hap_budget,
                            from,
                            out,
                        )? {
                            true => continue,
                            false => {
                                out.truncate(from);
                                return Ok(false);
                            }
                        }
                    };
                    packed
                };
                let static_int = if single_builtin_id != 0 {
                    crate::value::static_int_of(&layer.values[usize::from(step_val)])
                } else {
                    None
                };
                let ticks_pow2 = ticks_u32
                    .is_power_of_two()
                    .then(|| ticks_u32.trailing_zeros());
                let shift_ticks = shift * t;
                let pb = i64::from(part_begin);
                let pe = i64::from(part_end);
                for u in u_lo..u_hi {
                    let tick_off = u * sub_ticks;
                    let sb = tick_off + pb;
                    let se = tick_off + pe;
                    if sb >= hi_tick || se <= lo_tick {
                        continue;
                    }
                    if let Some(limit) = hap_budget
                        && (out.len() - from + 1) as u64 > limit
                    {
                        out.truncate(from);
                        return Err(QueryLimit::HapBudget { budget: limit });
                    }
                    if out.capacity() == from {
                        reserve_window_initial(
                            out,
                            from,
                            single_layer,
                            (u_hi - u_lo) as usize,
                            layers.len(),
                        );
                    }
                    let (wbn, wbd) = match ticks_pow2 {
                        Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + sb, sh),
                        None => crate::query::reduce_i64_u32(shift_ticks + sb, ticks_u32),
                    };
                    let (wen, wed) = match ticks_pow2 {
                        Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + se, sh),
                        None => crate::query::reduce_i64_u32(shift_ticks + se, ticks_u32),
                    };
                    let value = match static_int {
                        Some(n) => Value::Object(crate::OrderedMap::from_static_int(
                            single_builtin_id,
                            n,
                            false,
                        )),
                        None => Value::Object(crate::OrderedMap::from_seq_layer(
                            layers,
                            layer_idx as u16,
                            u32::from(step_val),
                        )),
                    };
                    let context = Locations::from_packed_copy(packed_ctx);
                    let keys = if direct_keys_empty {
                        ContextKeys::default()
                    } else {
                        direct_keys.clone()
                    };
                    let clip_lo = (sb << b_sh) < lo_num;
                    let clip_hi = (se << e_sh) > hi_num;
                    let hap = if !clip_lo && !clip_hi {
                        Hap::of_whole_parts(wbn, wbd, wen, wed, value, context, keys)
                    } else {
                        let wbd16 = std::num::NonZeroU16::new(wbd.get() as u16)
                            .expect("grid denom <= 65535");
                        let wed16 = std::num::NonZeroU16::new(wed.get() as u16)
                            .expect("grid denom <= 65535");
                        let (pbn32, pbd16) = if clip_lo {
                            (span_bn_i32, span_bd_nz)
                        } else {
                            (wbn as i32, wbd16)
                        };
                        let (pen32, ped16) = if clip_hi {
                            (span_en_i32, span_ed_nz)
                        } else {
                            (wen as i32, wed16)
                        };
                        Hap::of_cut_small(
                            pbn32, pbd16, pen32, ped16, wbn as i32, wbd16, wen as i32, wed16,
                            value, context, keys,
                        )
                    };
                    out.push(hap);
                }
            }
            FastSmallGrid::Slice {
                ticks: ticks_u32,
                base: grid_base,
                steps,
            } => {
                if steps.is_empty() {
                    continue;
                }
                if ticks_u32 > 65_535 {
                    out.truncate(from);
                    return Ok(false);
                }
                let t = i64::from(ticks_u32);
                let (bound_ticks, sub_ticks, u_lo, u_hi) = if q > 1 {
                    let st = if t == q {
                        1i64
                    } else if t % q == 0 {
                        t / q
                    } else {
                        out.truncate(from);
                        return Ok(false);
                    };
                    (st, st, (sbn * q) >> b_sh, (sen * q + sed - 1) >> e_sh)
                } else {
                    (p_cycles * t, 0i64, 0i64, 1i64)
                };
                if !layer.in_cycles() && i64::from(steps[steps.len() - 1].part_end) > bound_ticks {
                    out.truncate(from);
                    return Ok(false);
                }
                let (lo_num, hi_num) = if turn_off == 0 {
                    (sbn * t, sen * t)
                } else {
                    (turn_off * t * sbd + sbn * t, turn_off * t * sed + sen * t)
                };
                let lo_tick = lo_num >> b_sh;
                let hi_tick = (hi_num + sed - 1) >> e_sh;
                if q == 1
                    && (i64::from(steps[0].part_begin) >= hi_tick
                        || i64::from(steps[steps.len() - 1].part_end) <= lo_tick)
                {
                    continue;
                }
                if u_lo >= u_hi {
                    continue;
                }
                if abs_cycle
                    .saturating_mul(u64::from(ticks_u32))
                    .saturating_add(bound_ticks as u64)
                    > i32::MAX as u64
                {
                    match query_layer_window_slow(
                        layers,
                        layer_idx,
                        layer,
                        p_cycles,
                        q,
                        shift,
                        turn_off,
                        bn,
                        en,
                        sbd,
                        sed,
                        Some(b_sh),
                        Some(e_sh),
                        sbn,
                        sen,
                        span_bn_i32,
                        span_en_i32,
                        span_bd_nz,
                        span_ed_nz,
                        single_layer,
                        hap_budget,
                        from,
                        out,
                    )? {
                        true => continue,
                        false => {
                            out.truncate(from);
                            return Ok(false);
                        }
                    }
                }
                let ticks_pow2 = ticks_u32
                    .is_power_of_two()
                    .then(|| ticks_u32.trailing_zeros());
                let shift_ticks = shift * t;
                let layer_from = out.len();
                let mut need_slow = false;
                'units: for u in u_lo..u_hi {
                    let tick_off = u * sub_ticks;
                    let local_lo = lo_tick - tick_off;
                    let local_hi = hi_tick - tick_off;
                    let start_idx = if steps.len() > 6 && local_lo > 0 {
                        steps.partition_point(|s| i64::from(s.part_end) <= local_lo)
                    } else {
                        0
                    };
                    for (offset_i, &s) in steps[start_idx..].iter().enumerate() {
                        if i64::from(s.part_begin) >= local_hi {
                            break;
                        }
                        if i64::from(s.part_end) <= local_lo {
                            continue;
                        }
                        if (s.loc & SmallGridStep::SPARE) != 0 {
                            need_slow = true;
                            break 'units;
                        }
                        let context = if s.loc == 0 {
                            if before0 != 0 {
                                Locations::from_packed([before0, before1, 0, 0])
                            } else {
                                Locations::new()
                            }
                        } else {
                            let begin = grid_base + u32::from(s.loc >> SmallGridStep::LENGTH_BITS);
                            let length = u32::from((s.loc & SmallGridStep::LENGTH_MASK) - 1);
                            let Some(sp) = Locations::pack_small(begin, length) else {
                                need_slow = true;
                                break 'units;
                            };
                            if before0 == 0 {
                                Locations::from_packed([sp, 0, 0, 0])
                            } else if before1 == 0 {
                                Locations::from_packed([before0, sp, 0, 0])
                            } else {
                                Locations::from_packed([before0, before1, sp, 0])
                            }
                        };
                        if let Some(limit) = hap_budget
                            && (out.len() - from + 1) as u64 > limit
                        {
                            out.truncate(from);
                            return Err(QueryLimit::HapBudget { budget: limit });
                        }
                        if out.capacity() == from {
                            let want = if single_layer {
                                let i = start_idx + offset_i;
                                let one_only = u + 1 == u_hi
                                    && steps
                                        .get(i + 1)
                                        .is_none_or(|next| i64::from(next.part_begin) >= local_hi);
                                if one_only {
                                    1
                                } else {
                                    ((hi_tick - lo_tick) as usize).clamp(2, 8)
                                }
                            } else {
                                layers.len().min(8)
                            };
                            reserve_window_initial(out, from, single_layer, want, layers.len());
                        }
                        let sb = tick_off + i64::from(s.part_begin);
                        let se = tick_off + i64::from(s.part_end);
                        let (wbn, wbd) = match ticks_pow2 {
                            Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + sb, sh),
                            None => crate::query::reduce_i64_u32(shift_ticks + sb, ticks_u32),
                        };
                        let (wen, wed) = match ticks_pow2 {
                            Some(sh) => Fraction::dyadic_i64_parts(shift_ticks + se, sh),
                            None => crate::query::reduce_i64_u32(shift_ticks + se, ticks_u32),
                        };
                        let value = if single_builtin_id != 0 {
                            if let Some(n) =
                                crate::value::static_int_of(&layer.values[usize::from(s.value)])
                            {
                                Value::Object(crate::OrderedMap::from_static_int(
                                    single_builtin_id,
                                    n,
                                    false,
                                ))
                            } else {
                                Value::Object(crate::OrderedMap::from_seq_layer(
                                    layers,
                                    layer_idx as u16,
                                    u32::from(s.value),
                                ))
                            }
                        } else {
                            Value::Object(crate::OrderedMap::from_seq_layer(
                                layers,
                                layer_idx as u16,
                                u32::from(s.value),
                            ))
                        };
                        let keys = if direct_keys_empty {
                            ContextKeys::default()
                        } else {
                            direct_keys.clone()
                        };
                        let clip_lo = (sb << b_sh) < lo_num;
                        let clip_hi = (se << e_sh) > hi_num;
                        let hap = if !clip_lo && !clip_hi {
                            Hap::of_whole_parts(wbn, wbd, wen, wed, value, context, keys)
                        } else {
                            let wbd16 = std::num::NonZeroU16::new(wbd.get() as u16)
                                .expect("grid denom <= 65535");
                            let wed16 = std::num::NonZeroU16::new(wed.get() as u16)
                                .expect("grid denom <= 65535");
                            let (pbn32, pbd16) = if clip_lo {
                                (span_bn_i32, span_bd_nz)
                            } else {
                                (wbn as i32, wbd16)
                            };
                            let (pen32, ped16) = if clip_hi {
                                (span_en_i32, span_ed_nz)
                            } else {
                                (wen as i32, wed16)
                            };
                            Hap::of_cut_small(
                                pbn32, pbd16, pen32, ped16, wbn as i32, wbd16, wen as i32, wed16,
                                value, context, keys,
                            )
                        };
                        out.push(hap);
                    }
                }
                if need_slow {
                    out.truncate(layer_from);
                    match query_layer_window_slow(
                        layers,
                        layer_idx,
                        layer,
                        p_cycles,
                        q,
                        shift,
                        turn_off,
                        bn,
                        en,
                        sbd,
                        sed,
                        Some(b_sh),
                        Some(e_sh),
                        sbn,
                        sen,
                        span_bn_i32,
                        span_en_i32,
                        span_bd_nz,
                        span_ed_nz,
                        single_layer,
                        hap_budget,
                        from,
                        out,
                    )? {
                        true => {}
                        false => {
                            out.truncate(from);
                            return Ok(false);
                        }
                    }
                }
            }
        }
    }

    let added = out.len() - from;
    if !single_layer && added > 1 {
        crate::hap::sort_small_window_haps(&mut out[from..]);
    }
    Ok(true)
}

#[inline(always)]
fn reserve_window_initial(
    out: &mut Vec<Hap>,
    from: usize,
    single_layer: bool,
    want_single: usize,
    layer_count: usize,
) {
    let want = if single_layer {
        want_single.clamp(1, 8)
    } else {
        layer_count.min(8)
    };
    if out.capacity() - from < want {
        if out.is_empty() && single_layer && want <= 4 {
            out.reserve_exact(want);
        } else {
            out.reserve(want);
        }
    }
}

#[cold]
#[inline(never)]
fn query_layer_window_slow_from(
    layers: &SharedLayers,
    _start_layer: usize,
    state: &State,
    hap_budget: Option<u64>,
    from: usize,
    out: &mut Vec<Hap>,
) -> Result<bool, QueryLimit> {
    out.truncate(from);
    query_multi_window_sorted_general(layers, state, hap_budget, out)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn query_layer_window_slow(
    layers: &SharedLayers,
    layer_idx: usize,
    layer: &Layer,
    p_cycles: i64,
    q: i64,
    shift: i64,
    turn_off: i64,
    bn: i64,
    en: i64,
    sbd: i64,
    sed: i64,
    sbd_pow2: Option<u32>,
    sed_pow2: Option<u32>,
    sbn: i64,
    sen: i64,
    span_bn_i32: i32,
    span_en_i32: i32,
    span_bd_nz: std::num::NonZeroU16,
    span_ed_nz: std::num::NonZeroU16,
    single_layer: bool,
    hap_budget: Option<u64>,
    from: usize,
    out: &mut Vec<Hap>,
) -> Result<bool, QueryLimit> {
    if layer.source().is_some() {
        return Ok(false);
    }
    let in_cycles = layer.in_cycles();
    let is_direct = layer.is_direct();
    let ok = layer
        .listing()
        .with_grid_view(|grid| {
            let GridStepsRef::Small(steps) = grid.steps else {
                return None;
            };
            if steps.is_empty() {
                return Some(Ok(()));
            }
            let ticks_u32 = grid.ticks.get();
            if ticks_u32 > 65_535 {
                return None;
            }
            let has_cuts = grid.rare.is_some_and(SpareRare::has_cuts);
            let t = i64::from(ticks_u32);
            let (bound_ticks, sub_ticks, u_lo, u_hi) = if q > 1 {
                if t % q != 0 {
                    return None;
                }
                let st = t / q;
                let ul = match sbd_pow2 {
                    Some(sh) => (sbn * q) >> sh,
                    None => (sbn * q) / sbd,
                };
                let uh = match sed_pow2 {
                    Some(sh) => (sen * q + sed - 1) >> sh,
                    None => (sen * q + sed - 1) / sed,
                };
                (st, st, ul, uh)
            } else {
                (p_cycles * t, 0i64, 0i64, 1i64)
            };
            if !in_cycles && i64::from(steps[steps.len() - 1].part_end) > bound_ticks {
                return None;
            }
            let (lo_num, hi_num) = if turn_off == 0 {
                (sbn * t, sen * t)
            } else {
                (turn_off * t * sbd + sbn * t, turn_off * t * sed + sen * t)
            };
            let lo_tick = match sbd_pow2 {
                Some(sh) => lo_num >> sh,
                None => lo_num / sbd,
            };
            let hi_tick = match sed_pow2 {
                Some(sh) => (hi_num + sed - 1) >> sh,
                None => (hi_num + sed - 1) / sed,
            };
            if q == 1
                && (i64::from(steps[0].part_begin) >= hi_tick
                    || i64::from(steps[steps.len() - 1].part_end) <= lo_tick)
            {
                return Some(Ok(()));
            }
            if u_lo >= u_hi {
                return Some(Ok(()));
            }
            let ticks_pow2 = grid
                .ticks
                .is_power_of_two()
                .then(|| grid.ticks.trailing_zeros())
                .filter(|&sh| sh < 24);
            let shift_ticks = shift * t;
            let cut_fits_i32 = !has_cuts
                && shift
                    .unsigned_abs()
                    .saturating_mul(u64::from(ticks_u32))
                    .saturating_add(bound_ticks as u64)
                    <= i32::MAX as u64;
            let dress = layer.dress();
            let single_builtin_id = if is_direct
                && layer.is_direct_keyed()
                && layer.named_id != 0
                && !dress.has_set_map()
            {
                layer.named_id
            } else {
                0
            };
            let direct_keys = dress.keys();
            let direct_keys_empty = direct_keys.is_empty();
            let mut maker_opt = None;
            for u in u_lo..u_hi {
                let tick_off = u * sub_ticks;
                let local_lo = lo_tick - tick_off;
                let local_hi = hi_tick - tick_off;
                let start_idx = if steps.len() > 6 && local_lo > 0 {
                    steps.partition_point(|s| i64::from(s.part_end) <= local_lo)
                } else {
                    0
                };
                let mut cuts = if has_cuts {
                    grid.cuts().starting_at(start_idx)
                } else {
                    CutsSlice::EMPTY
                };
                for (offset_i, &s) in steps[start_idx..].iter().enumerate() {
                    let i = start_idx + offset_i;
                    if i64::from(s.part_begin) >= local_hi {
                        break;
                    }
                    if i64::from(s.part_end) <= local_lo {
                        if has_cuts {
                            let _ = cuts.split_first_at(i);
                        }
                        continue;
                    }
                    if let Some(limit) = hap_budget
                        && (out.len() - from + 1) as u64 > limit
                    {
                        return Some(Err(QueryLimit::HapBudget { budget: limit }));
                    }
                    if out.len() == from {
                        let want = if single_layer {
                            let one_only = u + 1 == u_hi
                                && steps
                                    .get(i + 1)
                                    .is_none_or(|next| i64::from(next.part_begin) >= local_hi);
                            if one_only {
                                1
                            } else {
                                ((hi_tick - lo_tick) as usize).clamp(2, 8)
                            }
                        } else {
                            layers.len().min(8)
                        };
                        reserve_window_initial(out, from, single_layer, want, layers.len());
                    }
                    let sb = tick_off + i64::from(s.part_begin);
                    let se = tick_off + i64::from(s.part_end);
                    let (wb_tick, we_tick, is_cut) = if has_cuts {
                        match cuts.split_first_at(i) {
                            Some(cut) => (
                                tick_off + i64::from(cut.begin),
                                tick_off + i64::from(cut.end),
                                true,
                            ),
                            None => (sb, se, false),
                        }
                    } else {
                        (sb, se, false)
                    };
                    let reduce = |tick: i64| {
                        if let Some(sh) = ticks_pow2 {
                            Fraction::dyadic_i64_parts(shift_ticks + tick, sh)
                        } else {
                            crate::query::reduce_i64_u32(shift_ticks + tick, ticks_u32)
                        }
                    };
                    let (wbn, wbd) = reduce(wb_tick);
                    let (wen, wed) = reduce(we_tick);
                    let (value, context, keys) = if is_direct {
                        let val_idx = usize::from(s.value);
                        let value = if single_builtin_id != 0 {
                            if let Some(n) = crate::value::static_int_of(&layer.values[val_idx]) {
                                Value::Object(crate::OrderedMap::from_static_int(
                                    single_builtin_id,
                                    n,
                                    false,
                                ))
                            } else {
                                Value::Object(crate::OrderedMap::from_seq_layer(
                                    layers,
                                    layer_idx as u16,
                                    u32::from(s.value),
                                ))
                            }
                        } else {
                            Value::Object(crate::OrderedMap::from_seq_layer(
                                layers,
                                layer_idx as u16,
                                u32::from(s.value),
                            ))
                        };
                        let step_loc = grid.locations(i);
                        let context = if dress.locates_alone() {
                            step_loc
                        } else {
                            dress.around_owned(step_loc)
                        };
                        let keys = if direct_keys_empty {
                            ContextKeys::default()
                        } else {
                            direct_keys.clone()
                        };
                        (value, context, keys)
                    } else {
                        let maker = maker_opt
                            .get_or_insert_with(|| layer.maker(Some((layers, layer_idx as u16))));
                        let value = maker
                            .values
                            .get(usize::from(s.value))
                            .expect("a step holds a value of its layer");
                        let context = maker.make_grid_small_context(grid, i, s.loc);
                        let keys = if maker.keys.is_empty() {
                            ContextKeys::default()
                        } else {
                            maker.keys.clone()
                        };
                        (value, context, keys)
                    };
                    let clip_lo = sb * sbd < lo_num;
                    let clip_hi = se * sed > hi_num;
                    if !is_cut && !clip_lo && !clip_hi {
                        out.push(Hap::of_whole_parts(
                            wbn, wbd, wen, wed, value, context, keys,
                        ));
                    } else if cut_fits_i32 {
                        let wbd16 = std::num::NonZeroU16::new(wbd.get() as u16)
                            .expect("grid denom <= 65535");
                        let wed16 = std::num::NonZeroU16::new(wed.get() as u16)
                            .expect("grid denom <= 65535");
                        let (pbn32, pbd16) = if clip_lo {
                            (span_bn_i32, span_bd_nz)
                        } else {
                            (wbn as i32, wbd16)
                        };
                        let (pen32, ped16) = if clip_hi {
                            (span_en_i32, span_ed_nz)
                        } else {
                            (wen as i32, wed16)
                        };
                        out.push(Hap::of_cut_small(
                            pbn32, pbd16, pen32, ped16, wbn as i32, wbd16, wen as i32, wed16,
                            value, context, keys,
                        ));
                    } else {
                        let (pbn, pbd) = if clip_lo {
                            (
                                bn,
                                std::num::NonZeroU32::new(sbd as u32)
                                    .unwrap_or(std::num::NonZeroU32::MIN),
                            )
                        } else if is_cut {
                            reduce(sb)
                        } else {
                            (wbn, wbd)
                        };
                        let (pen, ped) = if clip_hi {
                            (
                                en,
                                std::num::NonZeroU32::new(sed as u32)
                                    .unwrap_or(std::num::NonZeroU32::MIN),
                            )
                        } else if is_cut {
                            reduce(se)
                        } else {
                            (wen, wed)
                        };
                        if let (Ok(pbn32), Ok(pen32), Ok(wbn32), Ok(wen32)) = (
                            i32::try_from(pbn),
                            i32::try_from(pen),
                            i32::try_from(wbn),
                            i32::try_from(wen),
                        ) && let (Some(pbd16), Some(ped16), Some(wbd16), Some(wed16)) = (
                            std::num::NonZeroU16::new(pbd.get() as u16),
                            std::num::NonZeroU16::new(ped.get() as u16),
                            std::num::NonZeroU16::new(wbd.get() as u16),
                            std::num::NonZeroU16::new(wed.get() as u16),
                        ) {
                            out.push(Hap::of_cut_small(
                                pbn32, pbd16, pen32, ped16, wbn32, wbd16, wen32, wed16, value,
                                context, keys,
                            ));
                        } else {
                            let whole = TimeSpan::new(
                                Fraction::from_reduced_parts_i64(wbn, wbd),
                                Fraction::from_reduced_parts_i64(wen, wed),
                            );
                            let part = TimeSpan::new(
                                Fraction::from_reduced_parts_i64(pbn, pbd),
                                Fraction::from_reduced_parts_i64(pen, ped),
                            );
                            out.push(Hap::of_sequence(whole, part, value, context, keys));
                        }
                    }
                }
            }
            Some(Ok(()))
        })
        .flatten();
    match ok {
        Some(Ok(())) => Ok(true),
        Some(Err(limit)) => Err(limit),
        None => Ok(false),
    }
}

/// Cold general path for single-cycle windows with non-power-of-two span
/// denominators or large-period layers.
#[cold]
#[inline(never)]
fn query_multi_window_sorted_general(
    layers: &SharedLayers,
    state: &State,
    hap_budget: Option<u64>,
    out: &mut Vec<Hap>,
) -> Result<bool, QueryLimit> {
    let span = state.span;
    let bn = span.begin.numer() as i64;
    let en = span.end.numer() as i64;
    let sbd = span.begin.denom() as i64;
    let sed = span.end.denom() as i64;
    let sbd_pow2 = (sbd > 0 && (sbd as u64).is_power_of_two()).then(|| sbd.trailing_zeros());
    let sed_pow2 = (sed > 0 && (sed as u64).is_power_of_two()).then(|| sed.trailing_zeros());
    let b_cycle = match sbd_pow2 {
        Some(sh) => bn >> sh,
        None => bn.div_euclid(sbd),
    };
    let e_last_cycle = match sed_pow2 {
        Some(sh) => (en - 1) >> sh,
        None => (en - 1).div_euclid(sed),
    };
    if b_cycle != e_last_cycle {
        return Ok(false);
    }
    let cycle = b_cycle;
    let sbn = bn - cycle * sbd;
    let sen = en - cycle * sed;
    let span_bn_i32 = bn as i32;
    let span_en_i32 = en as i32;
    let span_bd_nz = std::num::NonZeroU16::new(sbd as u16).expect("positive span denom <= 65535");
    let span_ed_nz = std::num::NonZeroU16::new(sed as u16).expect("positive span denom <= 65535");
    let single_layer = layers.len() == 1;
    let from = out.len();
    for (layer_idx, layer) in layers.iter().enumerate() {
        let period = layer.period();
        let (p_cycles, q) = if period.denom() == 1 && period.numer() > 0 && period.numer() <= 65_535
        {
            (period.numer() as i64, 1i64)
        } else if period.numer() == 1 && period.denom() > 1 && period.denom() <= 64 {
            (1i64, period.denom() as i64)
        } else {
            out.truncate(from);
            return Ok(false);
        };
        let (shift, turn_off) = if q > 1 || p_cycles == 1 {
            (cycle, 0i64)
        } else {
            (
                cycle.div_euclid(p_cycles) * p_cycles,
                cycle.rem_euclid(p_cycles),
            )
        };
        if !query_layer_window_slow(
            layers,
            layer_idx,
            layer,
            p_cycles,
            q,
            shift,
            turn_off,
            bn,
            en,
            sbd,
            sed,
            sbd_pow2,
            sed_pow2,
            sbn,
            sen,
            span_bn_i32,
            span_en_i32,
            span_bd_nz,
            span_ed_nz,
            single_layer,
            hap_budget,
            from,
            out,
        )? {
            out.truncate(from);
            return Ok(false);
        }
    }
    let added = out.len() - from;
    if !single_layer && added > 1 {
        crate::hap::sort_small_window_haps(&mut out[from..]);
    }
    Ok(true)
}

const MULTI_MAX_K: usize = 16;
const MULTI_MAX_STEPS: usize = 1024;
const MULTI_MAX_SUPER_HAPS: usize = 1024;

#[derive(Clone, Copy)]
enum MultiFastVal {
    StaticInt(u16, i8),
    SeqLayer(u32, u16),
    Table(u32, u16),
    Held(u32, u16),
}

#[derive(Clone, Copy)]
enum MultiCutTmplEntry {
    Whole {
        bn: i64,
        bd: std::num::NonZeroU32,
        en: i64,
        ed: std::num::NonZeroU32,
        slot: u16,
        layer_idx: u8,
    },
    Cut {
        pbn: i32,
        pbd: std::num::NonZeroU16,
        pen: i32,
        ped: std::num::NonZeroU16,
        wbn: i32,
        wbd: std::num::NonZeroU16,
        wen: i32,
        wed: std::num::NonZeroU16,
        slot: u16,
        layer_idx: u8,
    },
}

#[derive(Clone, Copy)]
struct MultiLayerCursor {
    layer_idx: u16,
    period_cycles: i128,
    start_turn: i128,
    turn: i128,
    end_turn: i128,
    step_base: u16,
    step_len: u16,
    step_idx: u16,
    start_step_idx: u16,
    last_turn_end: u16,
    cur_b_key: f64,
    cur_b: Fraction,
    cur_e: Fraction,
    cur_wb: Fraction,
    cur_we: Fraction,
    cur_is_cut: bool,
}

impl MultiLayerCursor {
    const EMPTY: Self = Self {
        layer_idx: 0,
        period_cycles: 1,
        start_turn: 0,
        turn: 0,
        end_turn: 0,
        step_base: 0,
        step_len: 0,
        step_idx: 0,
        start_step_idx: 0,
        last_turn_end: 0,
        cur_b_key: 0.0,
        cur_b: Fraction::ZERO,
        cur_e: Fraction::ZERO,
        cur_wb: Fraction::ZERO,
        cur_we: Fraction::ZERO,
        cur_is_cut: false,
    };
}

/// Reusable thread-local `Copy`-only scratch for [`query_multi_sorted_inner`].
/// Keeping all large staging arrays here shrinks the call frame from ~250 KiB
/// (with per-call stack probing and zero-init) to < 1.5 KiB while holding zero
/// user `Arc` or `Value` handles across calls.
struct MultiSortedScratch {
    cursors: [MultiLayerCursor; MULTI_MAX_K],
    tmpl_cursors: [MultiLayerCursor; MULTI_MAX_K],
    base_spans: Vec<TimeSpan>,
    base_wholes: Vec<TimeSpan>,
    base_is_cut: [bool; MULTI_MAX_STEPS],
    base_pb_key: [f64; MULTI_MAX_STEPS],
    base_fast_vals: [MultiFastVal; MULTI_MAX_STEPS],
    base_val_slot: [u16; MULTI_MAX_STEPS],
    base_packed_locs: [PackedLocations; MULTI_MAX_STEPS],
    base_loc_spill: [u16; MULTI_MAX_STEPS],
    template: Vec<(TimeSpan, u16, u8)>,
    template_wholes: Vec<(TimeSpan, bool)>,
    fast_tmpl: Vec<(
        i64,
        std::num::NonZeroU32,
        i64,
        std::num::NonZeroU32,
        u16,
        u8,
    )>,
    cut_tmpl: Vec<MultiCutTmplEntry>,
}

impl MultiSortedScratch {
    fn new_boxed() -> Box<Self> {
        let empty_packed = Locations::new()
            .as_packed_copy()
            .expect("empty locations are packed");
        Box::new(Self {
            cursors: [MultiLayerCursor::EMPTY; MULTI_MAX_K],
            tmpl_cursors: [MultiLayerCursor::EMPTY; MULTI_MAX_K],
            base_spans: Vec::new(),
            base_wholes: Vec::new(),
            base_is_cut: [false; MULTI_MAX_STEPS],
            base_pb_key: [0.0; MULTI_MAX_STEPS],
            base_fast_vals: [MultiFastVal::StaticInt(0, 0); MULTI_MAX_STEPS],
            base_val_slot: [0; MULTI_MAX_STEPS],
            base_packed_locs: [empty_packed; MULTI_MAX_STEPS],
            base_loc_spill: [u16::MAX; MULTI_MAX_STEPS],
            template: Vec::new(),
            template_wholes: Vec::new(),
            fast_tmpl: Vec::new(),
            cut_tmpl: Vec::new(),
        })
    }
}

thread_local! {
    static MULTI_SORTED_SCRATCH: std::cell::RefCell<Option<Box<MultiSortedScratch>>> =
        const { std::cell::RefCell::new(None) };
}

/// Direct zero-copy, cycle-by-cycle k-way merge for `Node::StackPure(cells)`
/// when every non-silent child is a single-layer `Node::Sequence` backed by a
/// sorted `FlatBarTableRef` (e.g. multi-track songs with 100+ bars). Compares
/// bar-relative steps with pure `u32` integer multiplies, handles multi-cycle
/// cut bars inline per cycle, bumps each track's `SharedLayers` refcount once,
/// and writes every `Hap` directly into pre-reserved `out` with zero scratch
/// buffer copies and zero whole-track sorts.
#[inline(never)]
pub(crate) fn query_stack_pure_flat_bars_sorted_onto(
    thread: &QueryThread,
    cells: &[Arc<crate::NodeCell>],
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_T: usize = 8;
    const _: () = assert!(MAX_T <= 16);
    const MAX_MULTI_BAR_ATOMS: usize = 32;
    const MULTI_BUF_CAP: usize = 96;
    if state.span.begin >= state.span.end
        || state.span.begin.denom() != 1
        || state.span.end.denom() != 1
    {
        return false;
    }
    let (Ok(sb), Ok(se)) = (
        i64::try_from(state.span.begin.numer()),
        i64::try_from(state.span.end.numer()),
    ) else {
        return false;
    };
    if sb.unsigned_abs() > 100_000 || se.unsigned_abs() > 100_000 || (se - sb) > 256 {
        return false;
    }

    struct Track<'a> {
        tbl: FlatBarTableRef<'a>,
        shift: i64,
        lb: usize,
        bar_pos: usize,
        before_p0: u32,
        keys_raw: crate::context_keys::RawTrivialKeys,
        layers_ptr: std::ptr::NonNull<crate::sequence::LayersHeader>,
        layer_idx: u16,
        use_precut: bool,
    }
    #[derive(Clone, Copy)]
    struct MultiCutAtom {
        pbn: u16,
        pbd: std::num::NonZeroU16,
        pen: u16,
        ped: std::num::NonZeroU16,
        wbn: i32,
        wbd: std::num::NonZeroU16,
        wen: i32,
        wed: std::num::NonZeroU16,
        value: u16,
        loc_packed: u32,
        is_cut: bool,
    }
    #[derive(Clone, Copy)]
    struct CycleRun {
        pbn: u16,
        pbd: std::num::NonZeroU16,
        pen: u16,
        ped: std::num::NonZeroU16,
        cur: u32,
        end: u32,
        /// Packed `(pb_256 << 13) | (pe_256 << 4) | track` when `all_dyadic_256`.
        key: u32,
        track: u8,
        /// 0 = flat bar atom (`t.tbl.atoms`), 1 = pre-cut atom (`t.tbl.cut_atoms`), 2 = `multi_buf`.
        kind: u8,
        is_cut: bool,
    }

    const EMPTY_TBL: FlatBarTableRef<'static> = FlatBarTableRef {
        total_cycles: 0,
        equal_bars: true,
        sorted: true,
        cut_sorted: true,
        has_crossing_cuts: false,
        dyadic_256: true,
        max_value: 0,
        bars: &[],
        atoms: &[],
        cut_bar_cycle_base: &[],
        cut_cycle_starts: &[],
        cut_atoms: &[],
    };
    const DUMMY_PTR: std::ptr::NonNull<crate::sequence::LayersHeader> =
        std::ptr::NonNull::dangling();
    let mut tracks: [Track<'_>; MAX_T] = [const {
        Track {
            tbl: EMPTY_TBL,
            shift: 0,
            lb: 0,
            bar_pos: 0,
            before_p0: 0,
            keys_raw: None,
            layers_ptr: DUMMY_PTR,
            layer_idx: 0,
            use_precut: false,
        }
    }; MAX_T];
    let mut nt = 0usize;
    let mut total_haps = 0usize;
    let mut max_multi_atoms_per_cycle = 0usize;
    let mut all_dyadic_256 = true;
    let mut unique_ptrs: [(std::ptr::NonNull<crate::sequence::LayersHeader>, usize); MAX_T] =
        [(DUMMY_PTR, 0); MAX_T];
    let mut n_unique = 0usize;

    for cell in cells {
        match &cell.kind {
            crate::Node::Silence => continue,
            crate::Node::Sequence(layers) if layers.len() == 1 => {
                if nt >= MAX_T {
                    return false;
                }
                let layer = &layers[0];
                if layer.has_rev_order() {
                    return false;
                }
                let Some(source) = layer.source() else {
                    return false;
                };
                let period = layer.period();
                if period.denom() != 1 || period.numer() <= 0 || period.numer() > 100_000 {
                    return false;
                }
                let p_cycles = period.numer() as i64;
                let start_turn = sb.div_euclid(p_cycles);
                let last_turn = (se - 1).div_euclid(p_cycles);
                if start_turn != last_turn {
                    return false;
                }
                let shift = start_turn * p_cycles;
                let rel_b = (sb - shift) as u32;
                let rel_e = (se - shift) as u32;
                let Some(tbl) = source.flat_bar_table(
                    Fraction::int(i128::from(rel_b)),
                    Fraction::int(i128::from(rel_e)),
                ) else {
                    return false;
                };
                if i64::from(tbl.total_cycles) != p_cycles || !tbl.sorted {
                    return false;
                }
                let dress = layer.dress();
                let keys = dress.keys();
                if !keys.is_copy_trivial() {
                    return false;
                }
                let before_p0 = if dress.locates_alone() {
                    0u32
                } else if dress.before_packed[0] != 0
                    && dress.before_packed[1] == 0
                    && dress.tail.as_deref().is_none_or(|t| t.after.is_empty())
                {
                    dress.before_packed[0]
                } else {
                    return false;
                };
                let (Values::SeqLayer(own_layers, own_li)
                | Values::SingleBuiltin(own_layers, own_li, ..)) = layer.reader(Some((layers, 0)))
                else {
                    return false;
                };
                let val_len = own_layers[usize::from(own_li)].values.len();
                if !tbl.atoms.is_empty() && usize::from(tbl.max_value) >= val_len {
                    return false;
                }
                let cut_cycles = layer.has_cut_cycles();
                let (fb, lb) = if tbl.equal_bars {
                    (rel_b as usize, (rel_e as usize).min(tbl.bars.len()))
                } else {
                    let fb = tbl.bars.partition_point(|b| b.end_cycle <= rel_b);
                    let lb = fb + tbl.bars[fb..].partition_point(|b| b.start_cycle < rel_e);
                    (fb, lb)
                };
                if fb >= lb {
                    continue;
                }
                let mut count_t = 0usize;
                let mut track_max_multi = 0usize;
                let max_abs_cycle = shift
                    .unsigned_abs()
                    .saturating_add(u64::from(tbl.total_cycles));
                let bounds_safe =
                    max_abs_cycle.saturating_mul(16_384).saturating_add(65_536) < i32::MAX as u64;
                let use_precut =
                    tbl.cut_bar_cycle_base.len() == tbl.bars.len() && cut_cycles && bounds_safe;
                #[inline]
                fn is_dyadic_denom(d: std::num::NonZeroU16) -> bool {
                    let dv = d.get();
                    dv <= 256 && dv.is_power_of_two()
                }
                #[inline]
                fn is_dyadic_unit(n: u16, d: std::num::NonZeroU16) -> bool {
                    is_dyadic_denom(d) && n <= d.get()
                }
                if tbl.equal_bars {
                    let a0 = tbl.bars[fb].atom_start as usize;
                    let a1 = tbl.bars[lb - 1].atom_end as usize;
                    if a1 < a0 || a1 > tbl.atoms.len() {
                        return false;
                    }
                    let mut prev_end = tbl.bars[fb].atom_start;
                    for bar in &tbl.bars[fb..lb] {
                        if bar.end_cycle.checked_sub(bar.start_cycle) != Some(1)
                            || bar.atom_start != prev_end
                            || bar.atom_end < bar.atom_start
                        {
                            return false;
                        }
                        prev_end = bar.atom_end;
                    }
                    if tbl.dyadic_256
                        && tbl.atoms[a0..a1]
                            .iter()
                            .any(|s| !is_dyadic_unit(s.bn, s.bd) || !is_dyadic_unit(s.en, s.ed))
                    {
                        return false;
                    }
                    count_t = a1 - a0;
                } else {
                    let mut prev_bar_end = 0u32;
                    for (bi_rel, bar) in tbl.bars[fb..lb].iter().enumerate() {
                        if bar.end_cycle <= bar.start_cycle
                            || bar.start_cycle < prev_bar_end
                            || bar.end_cycle <= rel_b
                            || bar.start_cycle >= rel_e
                            || bar.atom_end < bar.atom_start
                            || (bar.atom_end as usize) > tbl.atoms.len()
                        {
                            return false;
                        }
                        prev_bar_end = bar.end_cycle;
                        if bar.atom_start == bar.atom_end {
                            continue;
                        }
                        let bar_len = (bar.atom_end - bar.atom_start) as usize;
                        if bar.end_cycle - bar.start_cycle == 1 {
                            let atoms = &tbl.atoms[bar.atom_start as usize..bar.atom_end as usize];
                            if tbl.dyadic_256
                                && atoms.iter().any(|s| {
                                    !is_dyadic_unit(s.bn, s.bd) || !is_dyadic_unit(s.en, s.ed)
                                })
                            {
                                return false;
                            }
                            let Some(updated) = count_t.checked_add(bar_len) else {
                                return false;
                            };
                            count_t = updated;
                        } else {
                            let base = if use_precut {
                                tbl.cut_bar_cycle_base[fb + bi_rel]
                            } else {
                                u32::MAX
                            };
                            if base != u32::MAX {
                                let base = base as usize;
                                let span = (bar.end_cycle - bar.start_cycle) as usize;
                                if base
                                    .checked_add(span)
                                    .is_none_or(|end| end >= tbl.cut_cycle_starts.len())
                                {
                                    return false;
                                }
                                let lo_rel = rel_b.saturating_sub(bar.start_cycle) as usize;
                                let hi_rel = (rel_e.min(bar.end_cycle) - bar.start_cycle) as usize;
                                let starts = &tbl.cut_cycle_starts[base + lo_rel..=base + hi_rel];
                                let mut prev_s = starts[0];
                                for &next_s in &starts[1..] {
                                    if next_s < prev_s {
                                        return false;
                                    }
                                    prev_s = next_s;
                                }
                                let s0 = starts[0] as usize;
                                let s1 = prev_s as usize;
                                if s1 > tbl.cut_atoms.len() {
                                    return false;
                                }
                                let Ok(shift32) = i32::try_from(shift) else {
                                    return false;
                                };
                                for cs in &tbl.cut_atoms[s0..s1] {
                                    if usize::from(cs.value) >= val_len
                                        || cs.pbd.get() > 16_384
                                        || cs.ped.get() > 16_384
                                        || cs.wbd.get() > 16_384
                                        || cs.wed.get() > 16_384
                                        || cs.pbn > cs.pbd.get()
                                        || cs.pen > cs.ped.get()
                                        || shift32
                                            .checked_mul(i32::from(cs.wbd.get()))
                                            .and_then(|off| cs.wbn.checked_add(off))
                                            .is_none()
                                        || shift32
                                            .checked_mul(i32::from(cs.wed.get()))
                                            .and_then(|off| cs.wen.checked_add(off))
                                            .is_none()
                                        || (tbl.dyadic_256
                                            && (!is_dyadic_unit(cs.pbn, cs.pbd)
                                                || !is_dyadic_unit(cs.pen, cs.ped)))
                                    {
                                        return false;
                                    }
                                }
                                let Some(updated) = count_t.checked_add(s1 - s0) else {
                                    return false;
                                };
                                count_t = updated;
                            } else {
                                if !cut_cycles || !bounds_safe || bar_len > MAX_MULTI_BAR_ATOMS {
                                    return false;
                                }
                                track_max_multi = track_max_multi.max(bar_len);
                                let atoms =
                                    &tbl.atoms[bar.atom_start as usize..bar.atom_end as usize];
                                for s in atoms {
                                    if s.en == 0
                                        || s.bd.get() > 16_384
                                        || s.ed.get() > 16_384
                                        || (tbl.dyadic_256
                                            && (!is_dyadic_denom(s.bd) || !is_dyadic_denom(s.ed)))
                                    {
                                        return false;
                                    }
                                    let bd = u32::from(s.bd.get());
                                    let ed = u32::from(s.ed.get());
                                    let a_c0 = bar.start_cycle + u32::from(s.bn) / bd;
                                    let a_c1 = bar.start_cycle + (u32::from(s.en) - 1) / ed;
                                    let lo_c = a_c0.max(rel_b);
                                    let hi_c = (a_c1 + 1).min(rel_e).min(bar.end_cycle);
                                    if lo_c < hi_c {
                                        let Some(updated) =
                                            count_t.checked_add((hi_c - lo_c) as usize)
                                        else {
                                            return false;
                                        };
                                        count_t = updated;
                                    }
                                }
                            }
                        }
                    }
                }
                max_multi_atoms_per_cycle += track_max_multi;
                if max_multi_atoms_per_cycle > MULTI_BUF_CAP {
                    return false;
                }
                if count_t == 0 {
                    continue;
                }
                if !tbl.dyadic_256 {
                    all_dyadic_256 = false;
                }
                let lptr = own_layers.raw_ptr();
                let mut found = false;
                for slot in &mut unique_ptrs[..n_unique] {
                    if slot.0 == lptr {
                        let Some(updated) = slot.1.checked_add(count_t) else {
                            return false;
                        };
                        slot.1 = updated;
                        found = true;
                        break;
                    }
                }
                if !found {
                    unique_ptrs[n_unique] = (lptr, count_t);
                    n_unique += 1;
                }
                tracks[nt] = Track {
                    tbl,
                    shift,
                    lb,
                    bar_pos: fb,
                    before_p0,
                    keys_raw: keys.raw_trivial(),
                    layers_ptr: lptr,
                    layer_idx: own_li,
                    use_precut,
                };
                let Some(updated) = total_haps.checked_add(count_t) else {
                    return false;
                };
                total_haps = updated;
                nt += 1;
            }
            _ => return false,
        }
    }
    if nt < 2 {
        return false;
    }
    if total_haps == 0 {
        return true;
    }
    if !thread.charge(total_haps) {
        return true;
    }
    let from = out.len();
    crate::hap::reserve_haps(out, total_haps);

    #[inline(always)]
    fn dyadic_key(
        pbn: u16,
        pbd: std::num::NonZeroU16,
        pen: u16,
        ped: std::num::NonZeroU16,
        track: u8,
    ) -> u32 {
        let pb = u32::from(pbn) << (8 - pbd.trailing_zeros());
        let pe = u32::from(pen) << (8 - ped.trailing_zeros());
        (pb << 13) | (pe << 4) | u32::from(track)
    }
    #[inline(always)]
    fn atom_whole_parts(
        r: &CycleRun,
        cycle: i64,
        tracks: &[Track<'_>],
        multi_buf: &[MultiCutAtom],
    ) -> (i64, std::num::NonZeroU16, i64, std::num::NonZeroU16) {
        if r.kind == 1 {
            let t = &tracks[usize::from(r.track)];
            let cs = t.tbl.cut_atoms[r.cur as usize];
            (
                i64::from(cs.wbn) + t.shift * i64::from(cs.wbd.get()),
                cs.wbd,
                i64::from(cs.wen) + t.shift * i64::from(cs.wed.get()),
                cs.wed,
            )
        } else if r.kind == 2 {
            let ma = multi_buf[r.cur as usize];
            (i64::from(ma.wbn), ma.wbd, i64::from(ma.wen), ma.wed)
        } else {
            (
                i64::from(r.pbn) + cycle * i64::from(r.pbd.get()),
                r.pbd,
                i64::from(r.pen) + cycle * i64::from(r.ped.get()),
                r.ped,
            )
        }
    }
    #[inline(always)]
    fn multi_atom_less(a: &MultiCutAtom, b: &MultiCutAtom) -> bool {
        let ab = u32::from(a.pbn) * u32::from(b.pbd.get());
        let bb = u32::from(b.pbn) * u32::from(a.pbd.get());
        if ab != bb {
            return ab < bb;
        }
        let ae = u32::from(a.pen) * u32::from(b.ped.get());
        let be = u32::from(b.pen) * u32::from(a.ped.get());
        if ae != be {
            return ae < be;
        }
        let awb = i64::from(a.wbn) * i64::from(b.wbd.get());
        let bwb = i64::from(b.wbn) * i64::from(a.wbd.get());
        if awb != bwb {
            return awb < bwb;
        }
        i64::from(a.wen) * i64::from(b.wed.get()) < i64::from(b.wen) * i64::from(a.wed.get())
    }
    #[inline(always)]
    fn run_less_dyadic(
        a: &CycleRun,
        b: &CycleRun,
        cycle: i64,
        tracks: &[Track<'_>],
        multi_buf: &[MultiCutAtom],
    ) -> bool {
        if ((a.key ^ b.key) >= 16) || (!a.is_cut && !b.is_cut) {
            return a.key < b.key;
        }
        let (awbn, awbd, awen, awed) = atom_whole_parts(a, cycle, tracks, multi_buf);
        let (bwbn, bwbd, bwen, bwed) = atom_whole_parts(b, cycle, tracks, multi_buf);
        let wb_ord = (awbn * i64::from(bwbd.get())).cmp(&(bwbn * i64::from(awbd.get())));
        if wb_ord != std::cmp::Ordering::Equal {
            return wb_ord == std::cmp::Ordering::Less;
        }
        let we_ord = (awen * i64::from(bwed.get())).cmp(&(bwen * i64::from(awed.get())));
        if we_ord != std::cmp::Ordering::Equal {
            return we_ord == std::cmp::Ordering::Less;
        }
        a.track < b.track
    }
    #[inline(always)]
    fn run_less_general(
        a: &CycleRun,
        b: &CycleRun,
        cycle: i64,
        tracks: &[Track<'_>],
        multi_buf: &[MultiCutAtom],
    ) -> bool {
        let ab = u32::from(a.pbn) * u32::from(b.pbd.get());
        let bb = u32::from(b.pbn) * u32::from(a.pbd.get());
        if ab != bb {
            return ab < bb;
        }
        let ae = u32::from(a.pen) * u32::from(b.ped.get());
        let be = u32::from(b.pen) * u32::from(a.ped.get());
        if ae != be {
            return ae < be;
        }
        if a.is_cut || b.is_cut {
            let (awbn, awbd, awen, awed) = atom_whole_parts(a, cycle, tracks, multi_buf);
            let (bwbn, bwbd, bwen, bwed) = atom_whole_parts(b, cycle, tracks, multi_buf);
            let wb_ord = (i128::from(awbn) * i128::from(bwbd.get()))
                .cmp(&(i128::from(bwbn) * i128::from(awbd.get())));
            if wb_ord != std::cmp::Ordering::Equal {
                return wb_ord == std::cmp::Ordering::Less;
            }
            let we_ord = (i128::from(awen) * i128::from(bwed.get()))
                .cmp(&(i128::from(bwen) * i128::from(awed.get())));
            if we_ord != std::cmp::Ordering::Equal {
                return we_ord == std::cmp::Ordering::Less;
            }
        }
        a.track < b.track
    }
    #[inline(always)]
    unsafe fn write_flat_step(t: &Track<'_>, s: FlatStep, cycle: i64, dst: *mut Hap) {
        let bd = NonZeroU32::from(s.bd);
        let ed = NonZeroU32::from(s.ed);
        let loc = if t.before_p0 == 0 {
            PackedLocations::from_pair(s.loc_packed, 0)
        } else {
            PackedLocations::from_pair(t.before_p0, s.loc_packed)
        };
        // SAFETY: `t.layers_ptr` was pre-bumped, `t.keys_raw` is trivial, `dst` is reserved.
        unsafe {
            let layers = SharedLayers::from_prebumped_raw(t.layers_ptr);
            dst.write(Hap::of_whole_parts(
                i64::from(s.bn) + cycle * i64::from(bd.get()),
                bd,
                i64::from(s.en) + cycle * i64::from(ed.get()),
                ed,
                Value::Object(crate::OrderedMap::from_seq_layer_owned(
                    layers,
                    t.layer_idx,
                    u32::from(s.value),
                )),
                Locations::from_packed_copy(loc),
                ContextKeys::from_raw_trivial(t.keys_raw),
            ));
        }
    }
    #[inline(always)]
    unsafe fn write_cut_step(
        t: &Track<'_>,
        cs: crate::sequence::CutFlatStep,
        cycle: i64,
        dst: *mut Hap,
    ) {
        let loc = if t.before_p0 == 0 {
            PackedLocations::from_pair(cs.loc_packed, 0)
        } else {
            PackedLocations::from_pair(t.before_p0, cs.loc_packed)
        };
        // SAFETY: `t.layers_ptr` was pre-bumped, `t.keys_raw` is trivial, `dst` is reserved.
        unsafe {
            let layers = SharedLayers::from_prebumped_raw(t.layers_ptr);
            let value = Value::Object(crate::OrderedMap::from_seq_layer_owned(
                layers,
                t.layer_idx,
                u32::from(cs.value),
            ));
            let loc = Locations::from_packed_copy(loc);
            let keys = ContextKeys::from_raw_trivial(t.keys_raw);
            if !cs.is_cut {
                let bd = NonZeroU32::from(cs.pbd);
                let ed = NonZeroU32::from(cs.ped);
                dst.write(Hap::of_whole_parts(
                    i64::from(cs.pbn) + cycle * i64::from(bd.get()),
                    bd,
                    i64::from(cs.pen) + cycle * i64::from(ed.get()),
                    ed,
                    value,
                    loc,
                    keys,
                ));
            } else {
                let pbn = (i64::from(cs.pbn) + cycle * i64::from(cs.pbd.get())) as i32;
                let pen = (i64::from(cs.pen) + cycle * i64::from(cs.ped.get())) as i32;
                let shift32 = t.shift as i32;
                let wbn = cs.wbn + shift32 * i32::from(cs.wbd.get());
                let wen = cs.wen + shift32 * i32::from(cs.wed.get());
                dst.write(Hap::of_cut_small(
                    pbn, cs.pbd, pen, cs.ped, wbn, cs.wbd, wen, cs.wed, value, loc, keys,
                ));
            }
        }
    }
    #[inline(always)]
    unsafe fn write_multi_atom(t: &Track<'_>, ma: MultiCutAtom, cycle: i64, dst: *mut Hap) {
        let loc = if t.before_p0 == 0 {
            PackedLocations::from_pair(ma.loc_packed, 0)
        } else {
            PackedLocations::from_pair(t.before_p0, ma.loc_packed)
        };
        // SAFETY: `t.layers_ptr` was pre-bumped, `t.keys_raw` is trivial, `dst` is reserved.
        unsafe {
            let layers = SharedLayers::from_prebumped_raw(t.layers_ptr);
            let value = Value::Object(crate::OrderedMap::from_seq_layer_owned(
                layers,
                t.layer_idx,
                u32::from(ma.value),
            ));
            let loc = Locations::from_packed_copy(loc);
            let keys = ContextKeys::from_raw_trivial(t.keys_raw);
            if !ma.is_cut {
                let bd = NonZeroU32::from(ma.pbd);
                let ed = NonZeroU32::from(ma.ped);
                dst.write(Hap::of_whole_parts(
                    i64::from(ma.pbn) + cycle * i64::from(bd.get()),
                    bd,
                    i64::from(ma.pen) + cycle * i64::from(ed.get()),
                    ed,
                    value,
                    loc,
                    keys,
                ));
            } else {
                let pbn = (i64::from(ma.pbn) + cycle * i64::from(ma.pbd.get())) as i32;
                let pen = (i64::from(ma.pen) + cycle * i64::from(ma.ped.get())) as i32;
                dst.write(Hap::of_cut_small(
                    pbn, ma.pbd, pen, ma.ped, ma.wbn, ma.wbd, ma.wen, ma.wed, value, loc, keys,
                ));
            }
        }
    }

    for &(ptr, cnt) in &unique_ptrs[..n_unique] {
        // SAFETY: `ptr` is live via `cells` and the infallible loop below
        // wraps all `total_haps` pre-bumped references into `out`.
        unsafe {
            SharedLayers::add_strong_raw(ptr, cnt);
        }
    }

    let mut multi_buf: [std::mem::MaybeUninit<MultiCutAtom>; MULTI_BUF_CAP] =
        [const { std::mem::MaybeUninit::uninit() }; MULTI_BUF_CAP];
    let dummy_run = CycleRun {
        pbn: 0,
        pbd: std::num::NonZeroU16::MIN,
        pen: 0,
        ped: std::num::NonZeroU16::MIN,
        cur: 0,
        end: 0,
        key: 0,
        track: 0,
        kind: 0,
        is_cut: false,
    };
    let mut runs = [dummy_run; MAX_T];
    let mut order = [0u8; MAX_T];

    // SAFETY: `out` has reserved `total_haps` slots past `from`; every read index
    // and pre-bumped refcount was verified in the pre-count pass above; every
    // `multi_buf[..multi_len]` slot is initialized before being read via `multi_slice`.
    unsafe {
        let mut dst = out.as_mut_ptr().add(from);
        let mut emitted = 0usize;
        for c in sb..se {
            let mut active_k = 0usize;
            let mut multi_len = 0usize;
            let mut cycle_has_cuts = false;
            for ti in 0..nt {
                let rel_c = (c - tracks[ti].shift) as u32;
                let t = &mut tracks[ti];
                let (bi, bar) = if t.tbl.equal_bars {
                    let bi = rel_c as usize;
                    if bi >= t.lb {
                        continue;
                    }
                    (bi, *t.tbl.bars.get_unchecked(bi))
                } else {
                    while t.bar_pos < t.lb && t.tbl.bars.get_unchecked(t.bar_pos).end_cycle <= rel_c
                    {
                        t.bar_pos += 1;
                    }
                    if t.bar_pos >= t.lb {
                        continue;
                    }
                    let b = *t.tbl.bars.get_unchecked(t.bar_pos);
                    if b.start_cycle > rel_c {
                        continue;
                    }
                    (t.bar_pos, b)
                };
                if bar.atom_start == bar.atom_end {
                    continue;
                }
                let cand = if bar.end_cycle - bar.start_cycle == 1 {
                    let s0 = *t.tbl.atoms.get_unchecked(bar.atom_start as usize);
                    CycleRun {
                        pbn: s0.bn,
                        pbd: s0.bd,
                        pen: s0.en,
                        ped: s0.ed,
                        cur: bar.atom_start,
                        end: bar.atom_end,
                        key: if all_dyadic_256 {
                            dyadic_key(s0.bn, s0.bd, s0.en, s0.ed, ti as u8)
                        } else {
                            0
                        },
                        track: ti as u8,
                        kind: 0,
                        is_cut: false,
                    }
                } else if t.use_precut && *t.tbl.cut_bar_cycle_base.get_unchecked(bi) != u32::MAX {
                    let base = *t.tbl.cut_bar_cycle_base.get_unchecked(bi) as usize;
                    let ci = base + (rel_c - bar.start_cycle) as usize;
                    let s0 = *t.tbl.cut_cycle_starts.get_unchecked(ci);
                    let s1 = *t.tbl.cut_cycle_starts.get_unchecked(ci + 1);
                    if s0 >= s1 {
                        continue;
                    }
                    let cs = *t.tbl.cut_atoms.get_unchecked(s0 as usize);
                    cycle_has_cuts = true;
                    CycleRun {
                        pbn: cs.pbn,
                        pbd: cs.pbd,
                        pen: cs.pen,
                        ped: cs.ped,
                        cur: s0,
                        end: s1,
                        key: if all_dyadic_256 {
                            dyadic_key(cs.pbn, cs.pbd, cs.pen, cs.ped, ti as u8)
                        } else {
                            0
                        },
                        track: ti as u8,
                        kind: 1,
                        is_cut: cs.is_cut,
                    }
                } else {
                    let bar_rel_c = rel_c - bar.start_cycle;
                    let bar_abs_start = t.shift + i64::from(bar.start_cycle);
                    let m_start = multi_len;
                    for ai in bar.atom_start as usize..bar.atom_end as usize {
                        let s = *t.tbl.atoms.get_unchecked(ai);
                        let bd = u32::from(s.bd.get());
                        let ed = u32::from(s.ed.get());
                        if u32::from(s.bn) >= (bar_rel_c + 1) * bd
                            || u32::from(s.en) <= bar_rel_c * ed
                        {
                            continue;
                        }
                        let clip_lo = u32::from(s.bn) < bar_rel_c * bd;
                        let clip_hi = u32::from(s.en) > (bar_rel_c + 1) * ed;
                        let (pbn, pbd) = if clip_lo {
                            (0u16, std::num::NonZeroU16::MIN)
                        } else {
                            ((u32::from(s.bn) - bar_rel_c * bd) as u16, s.bd)
                        };
                        let (pen, ped) = if clip_hi {
                            (1u16, std::num::NonZeroU16::MIN)
                        } else {
                            ((u32::from(s.en) - bar_rel_c * ed) as u16, s.ed)
                        };
                        let wbn = (i64::from(s.bn) + bar_abs_start * i64::from(bd)) as i32;
                        let wen = (i64::from(s.en) + bar_abs_start * i64::from(ed)) as i32;
                        multi_buf.get_unchecked_mut(multi_len).write(MultiCutAtom {
                            pbn,
                            pbd,
                            pen,
                            ped,
                            wbn,
                            wbd: s.bd,
                            wen,
                            wed: s.ed,
                            value: s.value,
                            loc_packed: s.loc_packed,
                            is_cut: clip_lo || clip_hi,
                        });
                        multi_len += 1;
                    }
                    if multi_len == m_start {
                        continue;
                    }
                    let slice = std::slice::from_raw_parts_mut(
                        multi_buf.as_mut_ptr().cast::<MultiCutAtom>(),
                        multi_len,
                    );
                    // Keep the track's per-cycle cut atoms strictly sorted.
                    for i in (m_start + 1)..multi_len {
                        let key = slice[i];
                        let mut j = i;
                        while j > m_start && multi_atom_less(&key, &slice[j - 1]) {
                            slice[j] = slice[j - 1];
                            j -= 1;
                        }
                        slice[j] = key;
                    }
                    let m0 = slice[m_start];
                    cycle_has_cuts = true;
                    CycleRun {
                        pbn: m0.pbn,
                        pbd: m0.pbd,
                        pen: m0.pen,
                        ped: m0.ped,
                        cur: m_start as u32,
                        end: multi_len as u32,
                        key: if all_dyadic_256 {
                            dyadic_key(m0.pbn, m0.pbd, m0.pen, m0.ped, ti as u8)
                        } else {
                            0
                        },
                        track: ti as u8,
                        kind: 2,
                        is_cut: m0.is_cut,
                    }
                };
                let multi_slice = std::slice::from_raw_parts(
                    multi_buf.as_ptr().cast::<MultiCutAtom>(),
                    multi_len,
                );
                runs[active_k] = cand;
                let mut pos = active_k;
                if all_dyadic_256 {
                    while pos > 0
                        && run_less_dyadic(
                            &cand,
                            &runs[usize::from(order[pos - 1])],
                            c,
                            &tracks[..nt],
                            multi_slice,
                        )
                    {
                        order[pos] = order[pos - 1];
                        pos -= 1;
                    }
                } else {
                    while pos > 0
                        && run_less_general(
                            &cand,
                            &runs[usize::from(order[pos - 1])],
                            c,
                            &tracks[..nt],
                            multi_slice,
                        )
                    {
                        order[pos] = order[pos - 1];
                        pos -= 1;
                    }
                }
                order[pos] = active_k as u8;
                active_k += 1;
            }
            if active_k == 0 {
                continue;
            }
            let multi_slice =
                std::slice::from_raw_parts(multi_buf.as_ptr().cast::<MultiCutAtom>(), multi_len);
            let mut ak = active_k;
            if all_dyadic_256 {
                while ak > 1 {
                    let head_i = usize::from(order[0]);
                    let sec_key = runs[usize::from(order[1])].key;
                    let head = &mut runs[head_i];
                    let t = &tracks[usize::from(head.track)];
                    if head.kind == 0 {
                        let atoms = t.tbl.atoms;
                        let track_u8 = head.track;
                        loop {
                            let s = *atoms.get_unchecked(head.cur as usize);
                            write_flat_step(t, s, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            while head.cur < head.end {
                                let next_s = *atoms.get_unchecked(head.cur as usize);
                                if next_s.bn == s.bn
                                    && next_s.bd == s.bd
                                    && next_s.en == s.en
                                    && next_s.ed == s.ed
                                {
                                    write_flat_step(t, next_s, c, dst);
                                    dst = dst.add(1);
                                    emitted += 1;
                                    head.cur += 1;
                                } else {
                                    break;
                                }
                            }
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let ns = *atoms.get_unchecked(head.cur as usize);
                            let nk = dyadic_key(ns.bn, ns.bd, ns.en, ns.ed, track_u8);
                            head.pbn = ns.bn;
                            head.pbd = ns.bd;
                            head.pen = ns.en;
                            head.ped = ns.ed;
                            head.key = nk;
                            if !cycle_has_cuts {
                                if nk < sec_key {
                                    continue;
                                }
                                let mut pos = 0usize;
                                while pos + 1 < ak && runs[usize::from(order[pos + 1])].key < nk {
                                    order[pos] = order[pos + 1];
                                    pos += 1;
                                }
                                order[pos] = head_i as u8;
                                break;
                            }
                            if (nk >> 4) < (sec_key >> 4) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_dyadic(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    } else if head.kind == 1 {
                        let cut_atoms = t.tbl.cut_atoms;
                        let track_u8 = head.track;
                        loop {
                            let cs = *cut_atoms.get_unchecked(head.cur as usize);
                            write_cut_step(t, cs, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let ncs = *cut_atoms.get_unchecked(head.cur as usize);
                            let nk = dyadic_key(ncs.pbn, ncs.pbd, ncs.pen, ncs.ped, track_u8);
                            head.pbn = ncs.pbn;
                            head.pbd = ncs.pbd;
                            head.pen = ncs.pen;
                            head.ped = ncs.ped;
                            head.key = nk;
                            head.is_cut = ncs.is_cut;
                            if (nk >> 4) < (sec_key >> 4) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_dyadic(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    } else {
                        let track_u8 = head.track;
                        loop {
                            let ma = *multi_slice.get_unchecked(head.cur as usize);
                            write_multi_atom(t, ma, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let nma = *multi_slice.get_unchecked(head.cur as usize);
                            let nk = dyadic_key(nma.pbn, nma.pbd, nma.pen, nma.ped, track_u8);
                            head.pbn = nma.pbn;
                            head.pbd = nma.pbd;
                            head.pen = nma.pen;
                            head.ped = nma.ped;
                            head.key = nk;
                            head.is_cut = nma.is_cut;
                            if (nk >> 4) < (sec_key >> 4) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_dyadic(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    }
                }
            } else {
                while ak > 1 {
                    let head_i = usize::from(order[0]);
                    let sec = runs[usize::from(order[1])];
                    let sec_pbn = u32::from(sec.pbn);
                    let sec_pbd = u32::from(sec.pbd.get());
                    let head = &mut runs[head_i];
                    let t = &tracks[usize::from(head.track)];
                    if head.kind == 0 {
                        let atoms = t.tbl.atoms;
                        loop {
                            let s = *atoms.get_unchecked(head.cur as usize);
                            write_flat_step(t, s, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            while head.cur < head.end {
                                let next_s = *atoms.get_unchecked(head.cur as usize);
                                if next_s.bn == s.bn
                                    && next_s.bd == s.bd
                                    && next_s.en == s.en
                                    && next_s.ed == s.ed
                                {
                                    write_flat_step(t, next_s, c, dst);
                                    dst = dst.add(1);
                                    emitted += 1;
                                    head.cur += 1;
                                } else {
                                    break;
                                }
                            }
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let ns = *atoms.get_unchecked(head.cur as usize);
                            head.pbn = ns.bn;
                            head.pbd = ns.bd;
                            head.pen = ns.en;
                            head.ped = ns.ed;
                            if u32::from(ns.bn) * sec_pbd < sec_pbn * u32::from(ns.bd.get()) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_general(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    } else if head.kind == 1 {
                        let cut_atoms = t.tbl.cut_atoms;
                        loop {
                            let cs = *cut_atoms.get_unchecked(head.cur as usize);
                            write_cut_step(t, cs, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let ncs = *cut_atoms.get_unchecked(head.cur as usize);
                            head.pbn = ncs.pbn;
                            head.pbd = ncs.pbd;
                            head.pen = ncs.pen;
                            head.ped = ncs.ped;
                            head.is_cut = ncs.is_cut;
                            if u32::from(ncs.pbn) * sec_pbd < sec_pbn * u32::from(ncs.pbd.get()) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_general(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    } else {
                        loop {
                            let ma = *multi_slice.get_unchecked(head.cur as usize);
                            write_multi_atom(t, ma, c, dst);
                            dst = dst.add(1);
                            emitted += 1;
                            head.cur += 1;
                            if head.cur >= head.end {
                                for m in 0..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            let nma = *multi_slice.get_unchecked(head.cur as usize);
                            head.pbn = nma.pbn;
                            head.pbd = nma.pbd;
                            head.pen = nma.pen;
                            head.ped = nma.ped;
                            head.is_cut = nma.is_cut;
                            if u32::from(nma.pbn) * sec_pbd < sec_pbn * u32::from(nma.pbd.get()) {
                                continue;
                            }
                            let updated = *head;
                            let mut pos = 0usize;
                            while pos + 1 < ak
                                && run_less_general(
                                    &runs[usize::from(order[pos + 1])],
                                    &updated,
                                    c,
                                    &tracks[..nt],
                                    multi_slice,
                                )
                            {
                                order[pos] = order[pos + 1];
                                pos += 1;
                            }
                            order[pos] = head_i as u8;
                            break;
                        }
                    }
                }
            }
            if ak == 1 {
                let r = runs[usize::from(order[0])];
                let t = &tracks[usize::from(r.track)];
                if r.kind == 0 {
                    for idx in r.cur as usize..r.end as usize {
                        write_flat_step(t, *t.tbl.atoms.get_unchecked(idx), c, dst);
                        dst = dst.add(1);
                        emitted += 1;
                    }
                } else if r.kind == 1 {
                    for idx in r.cur as usize..r.end as usize {
                        write_cut_step(t, *t.tbl.cut_atoms.get_unchecked(idx), c, dst);
                        dst = dst.add(1);
                        emitted += 1;
                    }
                } else {
                    for idx in r.cur as usize..r.end as usize {
                        write_multi_atom(t, *multi_slice.get_unchecked(idx), c, dst);
                        dst = dst.add(1);
                        emitted += 1;
                    }
                }
            }
        }
        debug_assert_eq!(emitted, total_haps);
        out.set_len(from + emitted);
    }
    thread.note_accumulated(total_haps);
    thread.note_materialised(total_haps);
    if thread.deadline_after(u32::try_from(total_haps).unwrap_or(u32::MAX)) {
        out.truncate(from);
    }
    true
}

/// Zero-copy, zero-`Fraction` direct k-way merge for `2..=8` uncut
/// `SmallGridStep` layers that share an integer period (covering both
/// multi-layer `Node::Sequence` and `Node::StackPure` of single-layer
/// sequences). Packs `(begin, end, track_ord)` into one `u64` merge key,
/// writes period 0 directly into pre-reserved `out`, and stamps any remaining
/// periods with pre-bumped `SharedLayers` refcounts and inline `PackedLocations`.
#[inline(never)]
fn query_small_grids_kway_direct(
    thread: &QueryThread,
    tracks: &[(&SharedLayers, u16)],
    span_b: i128,
    span_e: i128,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_T: usize = 12;
    const _: () = assert!(MAX_T <= 256);
    const MAX_LOC_POOL: usize = 64;
    const MAX_COMPLEX_STEPS: usize = 128;
    const MAX_CUT_STEPS: usize = 128;
    let nt = tracks.len();
    if !(2..=MAX_T).contains(&nt) || span_b >= span_e {
        return false;
    }
    let (Ok(sb), Ok(se)) = (i64::try_from(span_b), i64::try_from(span_e)) else {
        return false;
    };
    if sb.unsigned_abs() > 100_000 || se.unsigned_abs() > 100_000 || (se - sb) > 256 {
        return false;
    }
    #[inline(always)]
    fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        a
    }

    let mut super_period = 1i64;
    let mut first_p = 0i64;
    let mut all_same_p = true;
    let mut all_unroll_1 = true;
    let mut track_p = [1i64; MAX_T];
    let mut track_unroll = [1u8; MAX_T];
    let mut one_steps = [SmallGridStep {
        part_begin: 0,
        part_end: 0,
        value: 0,
        loc: 0,
    }; MAX_T];
    struct TrackMeta<'a> {
        steps: &'a [SmallGridStep],
        packed_runs: PackedRunsRef<'a>,
        ticks: u32,
        sub_ticks: u32,
        ticks_pow2: u8,
        p_i: i64,
        start_rep: u8,
        end_rep: u8,
        unroll_q: u8,
        loc_base: u32,
        before_p0: u32,
        loc_slot_base: u16,
        cut_base: u16,
        keys_raw: crate::context_keys::RawTrivialKeys,
        layers_ptr: std::ptr::NonNull<crate::sequence::LayersHeader>,
        layer_idx: u16,
        ord: u8,
    }
    const DUMMY_PTR: std::ptr::NonNull<crate::sequence::LayersHeader> =
        std::ptr::NonNull::dangling();
    let mut metas: [TrackMeta<'_>; MAX_T] = [const {
        TrackMeta {
            steps: &[],
            packed_runs: PackedRunsRef::None,
            ticks: 1,
            sub_ticks: 0,
            ticks_pow2: 0,
            p_i: 1,
            start_rep: 0,
            end_rep: 1,
            unroll_q: 1,
            loc_base: 0,
            before_p0: 0,
            loc_slot_base: u16::MAX,
            cut_base: u16::MAX,
            keys_raw: None,
            layers_ptr: DUMMY_PTR,
            layer_idx: 0,
            ord: 0,
        }
    }; MAX_T];
    // Capture `OneStep` items before borrowing them so lifetimes stay clean.
    let mut is_one_step = [false; MAX_T];
    let mut one_ticks = [0u32; MAX_T];
    let mut one_base = [0u32; MAX_T];
    for (ti, &(layers, li)) in tracks.iter().enumerate() {
        let layer = &layers[usize::from(li)];
        if layer.source().is_some() || layer.has_rev_order() {
            return false;
        }
        let period = layer.period();
        let (pi, unroll_q) = if period.denom() == 1 && period.numer() > 0 && period.numer() <= 32 {
            (period.numer() as i64, 1u8)
        } else if period.numer() == 1 && period.denom() >= 2 && period.denom() <= 16 {
            all_unroll_1 = false;
            (1i64, period.denom() as u8)
        } else {
            return false;
        };
        if first_p == 0 {
            first_p = pi;
        } else if first_p != pi {
            all_same_p = false;
        }
        let g = gcd_u64(super_period as u64, pi as u64);
        let lcm = (super_period as u64 / g).saturating_mul(pi as u64);
        let limit = if all_same_p && all_unroll_1 { 32 } else { 16 };
        if lcm == 0 || lcm > limit {
            return false;
        }
        super_period = lcm as i64;
        track_p[ti] = pi;
        track_unroll[ti] = unroll_q;
        if let Some((
            FastSmallGrid::OneStep {
                ticks,
                base,
                part_begin,
                part_end,
                value,
                loc,
            },
            _,
        )) = layer.listing_fast_small_grid()
        {
            is_one_step[ti] = true;
            one_ticks[ti] = ticks;
            one_base[ti] = base;
            one_steps[ti] = SmallGridStep {
                part_begin,
                part_end,
                value,
                loc,
            };
        }
    }
    if first_p == 0 {
        return false;
    }
    let start_turn = sb.div_euclid(super_period);
    let last_turn = (se - 1).div_euclid(super_period);
    let start_rem = sb.rem_euclid(super_period);
    let end_rem = (se - 1).rem_euclid(super_period) + 1;
    let partial = start_rem != 0 || end_rem != super_period;
    if partial && start_turn != last_turn {
        return false;
    }
    let n_periods = (last_turn - start_turn + 1) as usize;
    let first_shift = start_turn * super_period;

    let mut active_k = 0usize;
    let mut period_haps = 0usize;
    let mut lcm_ticks = 1u64;
    let mut unique_ptrs: [(std::ptr::NonNull<crate::sequence::LayersHeader>, usize); MAX_T] =
        [(DUMMY_PTR, 0); MAX_T];
    let mut n_unique = 0usize;
    let mut loc_pool: [Locations; MAX_LOC_POOL] = [const { Locations::new() }; MAX_LOC_POOL];
    let mut loc_pool_len = 0usize;
    let mut complex_step_loc = [0u8; MAX_COMPLEX_STEPS];
    let mut complex_step_len = 0usize;
    let mut cut_wholes = [(u32::MAX, u32::MAX); MAX_CUT_STEPS];
    let mut cut_step_len = 0usize;
    let mut any_complex_loc = false;
    let mut any_cuts = false;

    for (ti, &(layers, li)) in tracks.iter().enumerate() {
        let layer = &layers[usize::from(li)];
        let pi = track_p[ti];
        let unroll_q = track_unroll[ti];
        let (ticks, loc_base, all_steps, cuts): (u32, u32, &[SmallGridStep], CutsSlice<'_>) =
            if is_one_step[ti] {
                (
                    one_ticks[ti],
                    one_base[ti],
                    &one_steps[ti..=ti],
                    CutsSlice::EMPTY,
                )
            } else {
                let Some((fast, cuts)) = layer.listing_fast_small_grid() else {
                    return false;
                };
                match fast {
                    FastSmallGrid::Slice { ticks, base, steps } => (ticks, base, steps, cuts),
                    FastSmallGrid::Uniform { count } => (
                        u32::from(count),
                        0,
                        &UNIFORM_GRID_STEPS[..usize::from(count)],
                        CutsSlice::EMPTY,
                    ),
                    FastSmallGrid::OneStep { .. } => unreachable!(),
                }
            };
        if ticks == 0 || ticks > 65_536 {
            return false;
        }
        let sub_ticks = if unroll_q > 1 {
            if ticks % u32::from(unroll_q) != 0 {
                return false;
            }
            ticks / u32::from(unroll_q)
        } else {
            0
        };
        if all_steps.is_empty() {
            continue;
        }
        let (lo, hi, start_rep, end_rep, bound_ticks) = if !partial {
            (
                0usize,
                all_steps.len(),
                0u8,
                (super_period / pi) as u8,
                if unroll_q > 1 {
                    u64::from(sub_ticks)
                } else {
                    (pi as u64) * u64::from(ticks)
                },
            )
        } else if start_rem % pi == 0 && end_rem % pi == 0 {
            (
                0usize,
                all_steps.len(),
                (start_rem / pi) as u8,
                (end_rem / pi) as u8,
                if unroll_q > 1 {
                    u64::from(sub_ticks)
                } else {
                    (pi as u64) * u64::from(ticks)
                },
            )
        } else if unroll_q == 1 && start_rem / pi == (end_rem - 1) / pi {
            let r = start_rem / pi;
            let start_cut = ((start_rem - r * pi) as u64) * u64::from(ticks);
            let end_cut = ((end_rem - r * pi) as u64) * u64::from(ticks);
            let lo = all_steps.partition_point(|s| u64::from(s.part_begin) < start_cut);
            if all_steps[..lo]
                .iter()
                .any(|s| u64::from(s.part_end) > start_cut)
            {
                return false;
            }
            let hi = lo + all_steps[lo..].partition_point(|s| u64::from(s.part_begin) < end_cut);
            (lo, hi, r as u8, (r + 1) as u8, end_cut)
        } else {
            return false;
        };
        let active = &all_steps[lo..hi];
        if active.is_empty() {
            continue;
        }
        let maker = layer.maker(Some((layers, li)));
        if maker.contexts.is_some() || !maker.keys.is_copy_trivial() {
            return false;
        }
        let (Values::SeqLayer(own_layers, own_li) | Values::SingleBuiltin(own_layers, own_li, ..)) =
            maker.values
        else {
            return false;
        };
        let val_len = own_layers[usize::from(own_li)].values.len();
        let simple_before_p0 = match maker.loc_dress {
            None => Some(0u32),
            Some(d)
                if d.before_packed[0] != 0
                    && d.before_packed[1] == 0
                    && d.tail.as_deref().is_none_or(|t| t.after.is_empty()) =>
            {
                Some(d.before_packed[0])
            }
            Some(_) => None,
        };
        let packed_runs = layer.listing().fast_packed_runs();
        #[inline(always)]
        fn spare_single_packed(
            raw_loc: u16,
            loc_base: u32,
            runs: PackedRunsRef<'_>,
        ) -> Option<u32> {
            if (raw_loc & SmallGridStep::WIDE) != 0 {
                return None;
            }
            let start = usize::from(raw_loc & SmallGridStep::INDEX_MASK);
            match runs {
                PackedRunsRef::Small(slice) => {
                    let &word = slice.get(start)?;
                    if (word & SMALL_RUN_END) == 0 {
                        return None;
                    }
                    let entry = word & !SMALL_RUN_END;
                    let begin = loc_base + u32::from(entry >> SMALL_RUN_LEN_BITS);
                    let length = u32::from((entry & SMALL_RUN_LEN_MASK).checked_sub(1)?);
                    Locations::pack_small(begin, length)
                }
                PackedRunsRef::Wide(slice) => {
                    let &word = slice.get(start)?;
                    if (word & PackedLoc::SPARE) == 0 {
                        return None;
                    }
                    let entry = word & !PackedLoc::SPARE;
                    let begin = loc_base + (entry >> PackedLoc::LENGTH_BITS);
                    let length = (entry & PackedLoc::LENGTH_MASK).checked_sub(1)?;
                    Locations::pack_small(begin, length)
                }
                PackedRunsRef::None => None,
            }
        }
        let track_has_cuts = cuts.len() != 0;
        let cut_base = if track_has_cuts {
            if cut_step_len
                .checked_add(active.len())
                .is_none_or(|n| n > MAX_CUT_STEPS)
                || unroll_q != 1
                || ticks > 16_384
                || sb.unsigned_abs() > 16_384
                || se.unsigned_abs() > 16_384
            {
                return false;
            }
            let base = cut_step_len;
            let max_whole_tick = ticks.saturating_mul(64);
            let mut cuts_iter = cuts.starting_at(lo);
            let mut saw_any_cut = false;
            for idx in 0..active.len() {
                if let Some(cut) = cuts_iter.split_first_at(lo + idx) {
                    if cut.begin > max_whole_tick || cut.end > max_whole_tick {
                        return false;
                    }
                    cut_wholes[base + idx] = (cut.begin, cut.end);
                    saw_any_cut = true;
                } else {
                    cut_wholes[base + idx] = (u32::MAX, u32::MAX);
                }
            }
            if saw_any_cut {
                cut_step_len += active.len();
                any_cuts = true;
                base as u16
            } else {
                u16::MAX
            }
        } else {
            u16::MAX
        };
        let mut can_inline_locs = simple_before_p0.is_some() && loc_base < ((1 << 20) - 512);
        let mut prev = active[0];
        if u64::from(prev.part_end) > bound_ticks || usize::from(prev.value) >= val_len {
            return false;
        }
        if can_inline_locs
            && (prev.loc & SmallGridStep::SPARE) != 0
            && spare_single_packed(prev.loc, loc_base, packed_runs).is_none()
        {
            can_inline_locs = false;
        }
        let step_whole = |idx: usize, s: SmallGridStep| -> (u32, u32) {
            if cut_base != u16::MAX {
                let w = cut_wholes[usize::from(cut_base) + idx];
                if w.0 != u32::MAX {
                    return w;
                }
            }
            (u32::from(s.part_begin), u32::from(s.part_end))
        };
        let mut prev_w = step_whole(0, prev);
        for (idx, &s) in active[1..].iter().enumerate() {
            let cur_idx = idx + 1;
            if u64::from(s.part_end) > bound_ticks || usize::from(s.value) >= val_len {
                return false;
            }
            let cur_w = step_whole(cur_idx, s);
            match (prev.part_begin, prev.part_end).cmp(&(s.part_begin, s.part_end)) {
                std::cmp::Ordering::Greater => return false,
                std::cmp::Ordering::Equal if prev_w > cur_w => return false,
                _ => {}
            }
            if can_inline_locs
                && (s.loc & SmallGridStep::SPARE) != 0
                && spare_single_packed(s.loc, loc_base, packed_runs).is_none()
            {
                can_inline_locs = false;
            }
            prev = s;
            prev_w = cur_w;
        }
        let (before_p0, loc_slot_base) = if can_inline_locs {
            (simple_before_p0.unwrap_or(0), u16::MAX)
        } else {
            if complex_step_len
                .checked_add(active.len())
                .is_none_or(|n| n > MAX_COMPLEX_STEPS)
            {
                return false;
            }
            let base = complex_step_len;
            let ok = layer
                .listing()
                .with_grid_view(|grid| {
                    let mut dedup = [(u16::MAX, 0u8); 16];
                    let mut dedup_len = 0usize;
                    for (i, &s) in active.iter().enumerate() {
                        let key = s.loc;
                        let slot = if (key & SmallGridStep::WIDE) == 0
                            && let Some(found) = dedup[..dedup_len]
                                .iter()
                                .find_map(|&(k, slot)| (k == key).then_some(slot))
                        {
                            found
                        } else {
                            if loc_pool_len >= MAX_LOC_POOL {
                                return false;
                            }
                            let slot = loc_pool_len as u8;
                            loc_pool[loc_pool_len] =
                                grid.locations_dressed(lo + i, maker.loc_dress);
                            loc_pool_len += 1;
                            if (key & SmallGridStep::WIDE) == 0 && dedup_len < dedup.len() {
                                dedup[dedup_len] = (key, slot);
                                dedup_len += 1;
                            }
                            slot
                        };
                        complex_step_loc[base + i] = slot;
                    }
                    true
                })
                .unwrap_or(false);
            if !ok {
                return false;
            }
            complex_step_len += active.len();
            any_complex_loc = true;
            (0u32, base as u16)
        };
        let g = gcd_u64(lcm_ticks, u64::from(ticks));
        lcm_ticks = (lcm_ticks / g).saturating_mul(u64::from(ticks));
        if lcm_ticks > 65_536 || (super_period as u64).saturating_mul(lcm_ticks) >= (1u64 << 28) {
            return false;
        }
        let ticks_pow2 = if ticks.is_power_of_two() && ticks.trailing_zeros() < 16 {
            ticks.trailing_zeros() as u8
        } else {
            u8::MAX
        };
        let n_reps = usize::from(end_rep - start_rep);
        let Some(track_super_haps) = active
            .len()
            .checked_mul(n_reps)
            .and_then(|n| n.checked_mul(usize::from(unroll_q)))
        else {
            return false;
        };
        let lptr = own_layers.raw_ptr();
        let mut found = false;
        for slot in &mut unique_ptrs[..n_unique] {
            if slot.0 == lptr {
                let Some(updated) = slot.1.checked_add(track_super_haps) else {
                    return false;
                };
                slot.1 = updated;
                found = true;
                break;
            }
        }
        if !found {
            unique_ptrs[n_unique] = (lptr, track_super_haps);
            n_unique += 1;
        }
        metas[active_k] = TrackMeta {
            steps: active,
            packed_runs,
            ticks,
            sub_ticks,
            ticks_pow2,
            p_i: pi,
            start_rep,
            end_rep,
            unroll_q,
            loc_base,
            before_p0,
            loc_slot_base,
            cut_base,
            keys_raw: maker.keys.raw_trivial(),
            layers_ptr: lptr,
            layer_idx: own_li,
            ord: active_k as u8,
        };
        let Some(updated) = period_haps.checked_add(track_super_haps) else {
            return false;
        };
        period_haps = updated;
        active_k += 1;
    }

    if period_haps == 0 {
        return true;
    }
    let Some(total_haps) = period_haps.checked_mul(n_periods) else {
        return false;
    };
    for slot in &mut unique_ptrs[..n_unique] {
        let Some(total_cnt) = slot.1.checked_mul(n_periods) else {
            return false;
        };
        slot.1 = total_cnt;
    }
    if !thread.charge(total_haps) {
        return true;
    }
    let from = out.len();
    crate::hap::reserve_haps(out, total_haps);

    #[derive(Clone, Copy)]
    struct DirectCur<'a> {
        steps: &'a [SmallGridStep],
        packed_runs: PackedRunsRef<'a>,
        idx: usize,
        key: u64,
        base_ticks: u64,
        scale: u64,
        ticks: u32,
        sub_ticks: u32,
        ticks_pow2: u8,
        p_i: i64,
        rep: u8,
        reps: u8,
        copy: u8,
        unroll_q: u8,
        loc_base: u32,
        before_p0: u32,
        loc_slot_base: u16,
        cut_base: u16,
        keys_raw: crate::context_keys::RawTrivialKeys,
        layers_ptr: std::ptr::NonNull<crate::sequence::LayersHeader>,
        layer_idx: u16,
        ord: u8,
    }
    #[inline(always)]
    fn pack_key(s: SmallGridStep, base_ticks: u64, scale: u64, ord: u8) -> u64 {
        let pb = (base_ticks + u64::from(s.part_begin)) * scale;
        let pe = (base_ticks + u64::from(s.part_end)) * scale;
        (pb << 36) | (pe << 8) | u64::from(ord)
    }
    #[inline(always)]
    fn cur_whole_scaled(c: &DirectCur<'_>, cut_wholes: &[(u32, u32)]) -> (u64, u64) {
        if c.cut_base != u16::MAX {
            let w = cut_wholes[usize::from(c.cut_base) + c.idx];
            if w.0 != u32::MAX {
                return (
                    (c.base_ticks + u64::from(w.0)) * c.scale,
                    (c.base_ticks + u64::from(w.1)) * c.scale,
                );
            }
        }
        let s = c.steps[c.idx];
        (
            (c.base_ticks + u64::from(s.part_begin)) * c.scale,
            (c.base_ticks + u64::from(s.part_end)) * c.scale,
        )
    }
    #[inline(always)]
    fn cur_less_cut(a: &DirectCur<'_>, b: &DirectCur<'_>, cut_wholes: &[(u32, u32)]) -> bool {
        if (a.key ^ b.key) >= 256 {
            return a.key < b.key;
        }
        let (awb, awe) = cur_whole_scaled(a, cut_wholes);
        let (bwb, bwe) = cur_whole_scaled(b, cut_wholes);
        (awb, awe, a.ord) < (bwb, bwe, b.ord)
    }
    #[inline(always)]
    unsafe fn write_step(
        c: &DirectCur<'_>,
        s: SmallGridStep,
        first_shift: i64,
        loc_pool: &[Locations],
        complex_step_loc: &[u8],
        cut_wholes: &[(u32, u32)],
        dst: *mut Hap,
    ) {
        let shift = first_shift + i64::from(c.rep) * c.p_i;
        let sub_off = i64::from(c.copy) * i64::from(c.sub_ticks);
        let num_b = i64::from(s.part_begin) + sub_off;
        let num_e = i64::from(s.part_end) + sub_off;
        let (bn, bd, en, ed) = if c.ticks_pow2 != u8::MAX {
            let sh = u32::from(c.ticks_pow2);
            let (bn, bd) = Fraction::dyadic_i64_parts(num_b, sh);
            let (en, ed) = Fraction::dyadic_i64_parts(num_e, sh);
            (
                bn + shift * i64::from(bd.get()),
                bd,
                en + shift * i64::from(ed.get()),
                ed,
            )
        } else {
            let (bn, bd) = crate::query::reduce_i64_u32(num_b, c.ticks);
            let (en, ed) = crate::query::reduce_i64_u32(num_e, c.ticks);
            (
                bn + shift * i64::from(bd.get()),
                bd,
                en + shift * i64::from(ed.get()),
                ed,
            )
        };
        let loc = if c.loc_slot_base != u16::MAX {
            let pool_i = usize::from(unsafe {
                *complex_step_loc.get_unchecked(usize::from(c.loc_slot_base) + c.idx)
            });
            unsafe { loc_pool.get_unchecked(pool_i) }.clone()
        } else {
            let raw_loc = s.loc;
            let packed_loc = if raw_loc == 0 {
                PackedLocations::from_pair(c.before_p0, 0)
            } else {
                let step_packed = if (raw_loc & SmallGridStep::SPARE) == 0 {
                    let begin = c.loc_base + u32::from(raw_loc >> SmallGridStep::LENGTH_BITS);
                    let len_p1 = u32::from(raw_loc & SmallGridStep::LENGTH_MASK);
                    (begin << 11) | len_p1
                } else {
                    let start = usize::from(raw_loc & SmallGridStep::INDEX_MASK);
                    match c.packed_runs {
                        PackedRunsRef::Small(slice) => {
                            let entry = unsafe { *slice.get_unchecked(start) } & !SMALL_RUN_END;
                            let begin = c.loc_base + u32::from(entry >> SMALL_RUN_LEN_BITS);
                            let len_p1 = u32::from(entry & SMALL_RUN_LEN_MASK);
                            (begin << 11) | len_p1
                        }
                        PackedRunsRef::Wide(slice) => {
                            let entry = unsafe { *slice.get_unchecked(start) } & !PackedLoc::SPARE;
                            let begin = c.loc_base + (entry >> PackedLoc::LENGTH_BITS);
                            let len_p1 = entry & PackedLoc::LENGTH_MASK;
                            (begin << 11) | len_p1
                        }
                        PackedRunsRef::None => unsafe { std::hint::unreachable_unchecked() },
                    }
                };
                if c.before_p0 == 0 {
                    PackedLocations::from_pair(step_packed, 0)
                } else {
                    PackedLocations::from_pair(c.before_p0, step_packed)
                }
            };
            Locations::from_packed_copy(packed_loc)
        };
        // SAFETY: refcount was pre-bumped by `add_strong_raw`, `keys_raw` is trivial,
        // and `dst` points to a reserved uninitialized `Hap` slot.
        unsafe {
            let layers = SharedLayers::from_prebumped_raw(c.layers_ptr);
            let value = Value::Object(crate::OrderedMap::from_seq_layer_owned(
                layers,
                c.layer_idx,
                u32::from(s.value),
            ));
            let keys = ContextKeys::from_raw_trivial(c.keys_raw);
            if c.cut_base != u16::MAX {
                let (cb, ce) = *cut_wholes.get_unchecked(usize::from(c.cut_base) + c.idx);
                if cb != u32::MAX {
                    let (wbn, wbd, wen, wed) = if c.ticks_pow2 != u8::MAX {
                        let sh = u32::from(c.ticks_pow2);
                        let (wbn, wbd) = Fraction::dyadic_i64_parts(i64::from(cb), sh);
                        let (wen, wed) = Fraction::dyadic_i64_parts(i64::from(ce), sh);
                        (
                            wbn + shift * i64::from(wbd.get()),
                            wbd,
                            wen + shift * i64::from(wed.get()),
                            wed,
                        )
                    } else {
                        let (wbn, wbd) = crate::query::reduce_i64_u32(i64::from(cb), c.ticks);
                        let (wen, wed) = crate::query::reduce_i64_u32(i64::from(ce), c.ticks);
                        (
                            wbn + shift * i64::from(wbd.get()),
                            wbd,
                            wen + shift * i64::from(wed.get()),
                            wed,
                        )
                    };
                    dst.write(Hap::of_cut_small(
                        bn as i32,
                        std::num::NonZeroU16::new_unchecked(bd.get() as u16),
                        en as i32,
                        std::num::NonZeroU16::new_unchecked(ed.get() as u16),
                        wbn as i32,
                        std::num::NonZeroU16::new_unchecked(wbd.get() as u16),
                        wen as i32,
                        std::num::NonZeroU16::new_unchecked(wed.get() as u16),
                        value,
                        loc,
                        keys,
                    ));
                    return;
                }
            }
            dst.write(Hap::of_whole_parts(bn, bd, en, ed, value, loc, keys));
        }
    }

    let mut curs: [DirectCur<'_>; MAX_T] = [const {
        DirectCur {
            steps: &[],
            packed_runs: PackedRunsRef::None,
            idx: 0,
            key: 0,
            base_ticks: 0,
            scale: 1,
            ticks: 1,
            sub_ticks: 0,
            ticks_pow2: 0,
            p_i: 1,
            rep: 0,
            reps: 1,
            copy: 0,
            unroll_q: 1,
            loc_base: 0,
            before_p0: 0,
            loc_slot_base: u16::MAX,
            cut_base: u16::MAX,
            keys_raw: None,
            layers_ptr: DUMMY_PTR,
            layer_idx: 0,
            ord: 0,
        }
    }; MAX_T];
    let mut order = [0u8; MAX_T];
    for i in 0..active_k {
        let m = &metas[i];
        let scale = lcm_ticks / u64::from(m.ticks);
        let base_ticks0 = u64::from(m.start_rep) * (m.p_i as u64) * u64::from(m.ticks);
        let k0 = pack_key(m.steps[0], base_ticks0, scale, m.ord);
        curs[i] = DirectCur {
            steps: m.steps,
            packed_runs: m.packed_runs,
            idx: 0,
            key: k0,
            base_ticks: base_ticks0,
            scale,
            ticks: m.ticks,
            sub_ticks: m.sub_ticks,
            ticks_pow2: m.ticks_pow2,
            p_i: m.p_i,
            rep: m.start_rep,
            reps: m.end_rep,
            copy: 0,
            unroll_q: m.unroll_q,
            loc_base: m.loc_base,
            before_p0: m.before_p0,
            loc_slot_base: m.loc_slot_base,
            cut_base: m.cut_base,
            keys_raw: m.keys_raw,
            layers_ptr: m.layers_ptr,
            layer_idx: m.layer_idx,
            ord: m.ord,
        };
        let mut pos = i;
        if !any_cuts {
            while pos > 0 && k0 < curs[usize::from(order[pos - 1])].key {
                order[pos] = order[pos - 1];
                pos -= 1;
            }
        } else {
            let cand = curs[i];
            while pos > 0 && cur_less_cut(&cand, &curs[usize::from(order[pos - 1])], &cut_wholes) {
                order[pos] = order[pos - 1];
                pos -= 1;
            }
        }
        order[pos] = i as u8;
    }

    for &(ptr, cnt) in &unique_ptrs[..n_unique] {
        // SAFETY: `ptr` is live via `tracks` and the infallible write block
        // below transfers every pre-bumped reference into `out`.
        unsafe {
            SharedLayers::add_strong_raw(ptr, cnt);
        }
    }
    // SAFETY: `out` has reserved `total_haps` slots past `from`; all step
    // accesses, bit-packing, and pre-bumped refcounts are verified above.
    unsafe {
        let base_ptr = out.as_mut_ptr().add(from);
        let mut dst = base_ptr;
        let mut ak = active_k;
        while ak > 1 {
            let head_i = usize::from(order[0]);
            let second_key = curs[usize::from(order[1])].key;
            let c = &mut curs[head_i];
            let len = c.steps.len();
            loop {
                let s = *c.steps.get_unchecked(c.idx);
                write_step(
                    c,
                    s,
                    first_shift,
                    &loc_pool,
                    &complex_step_loc,
                    &cut_wholes,
                    dst,
                );
                dst = dst.add(1);
                c.idx += 1;
                if c.idx == len {
                    c.idx = 0;
                    c.copy += 1;
                    if c.copy == c.unroll_q {
                        c.copy = 0;
                        c.rep += 1;
                        if c.rep == c.reps {
                            for m in 0..ak - 1 {
                                order[m] = order[m + 1];
                            }
                            ak -= 1;
                            break;
                        }
                    }
                    c.base_ticks = (u64::from(c.rep) * (c.p_i as u64) * u64::from(c.ticks))
                        + u64::from(c.copy) * u64::from(c.sub_ticks);
                }
                let next_k = pack_key(*c.steps.get_unchecked(c.idx), c.base_ticks, c.scale, c.ord);
                c.key = next_k;
                if !any_cuts {
                    if next_k < second_key {
                        continue;
                    }
                    let mut pos = 0usize;
                    while pos + 1 < ak && curs[usize::from(order[pos + 1])].key < next_k {
                        order[pos] = order[pos + 1];
                        pos += 1;
                    }
                    order[pos] = head_i as u8;
                    break;
                }
                if (next_k >> 8) < (second_key >> 8) {
                    continue;
                }
                let updated = *c;
                let mut pos = 0usize;
                while pos + 1 < ak
                    && cur_less_cut(&curs[usize::from(order[pos + 1])], &updated, &cut_wholes)
                {
                    order[pos] = order[pos + 1];
                    pos += 1;
                }
                order[pos] = head_i as u8;
                break;
            }
        }
        if ak == 1 {
            let c = &mut curs[usize::from(order[0])];
            let len = c.steps.len();
            loop {
                write_step(
                    c,
                    *c.steps.get_unchecked(c.idx),
                    first_shift,
                    &loc_pool,
                    &complex_step_loc,
                    &cut_wholes,
                    dst,
                );
                dst = dst.add(1);
                c.idx += 1;
                if c.idx == len {
                    c.idx = 0;
                    c.copy += 1;
                    if c.copy == c.unroll_q {
                        c.copy = 0;
                        c.rep += 1;
                        if c.rep == c.reps {
                            break;
                        }
                    }
                }
            }
        }
        if n_periods >= 2 {
            if !any_cuts && !any_complex_loc {
                for turn in 1..n_periods {
                    let delta = (turn as i64) * super_period;
                    for i in 0..period_haps {
                        let src = &*base_ptr.add(i);
                        let crate::hap::SpansView::Whole {
                            begin_n,
                            end_n,
                            begin_d,
                            end_d,
                        } = src.spans.view()
                        else {
                            std::hint::unreachable_unchecked();
                        };
                        let value = match &src.value {
                            Value::Object(map) => Value::Object(map.clone_seq_layer_prebumped()),
                            _ => std::hint::unreachable_unchecked(),
                        };
                        let loc = match src.context.as_packed_copy() {
                            Some(p) => Locations::from_packed_copy(p),
                            None => std::hint::unreachable_unchecked(),
                        };
                        dst.write(Hap::of_whole_parts(
                            begin_n.wrapping_add(delta.wrapping_mul(i64::from(begin_d.get()))),
                            begin_d,
                            end_n.wrapping_add(delta.wrapping_mul(i64::from(end_d.get()))),
                            end_d,
                            value,
                            loc,
                            src.keys.clone_trivial_unchecked(),
                        ));
                        dst = dst.add(1);
                    }
                }
            } else {
                for turn in 1..n_periods {
                    let delta = (turn as i64) * super_period;
                    let delta_i32 = delta as i32;
                    for i in 0..period_haps {
                        let src = &*base_ptr.add(i);
                        let value = match &src.value {
                            Value::Object(map) => Value::Object(map.clone_seq_layer_prebumped()),
                            _ => std::hint::unreachable_unchecked(),
                        };
                        let loc = src.context.clone();
                        let keys = src.keys.clone_trivial_unchecked();
                        match src.spans.view() {
                            crate::hap::SpansView::Whole {
                                begin_n,
                                end_n,
                                begin_d,
                                end_d,
                            } => {
                                dst.write(Hap::of_whole_parts(
                                    begin_n
                                        .wrapping_add(delta.wrapping_mul(i64::from(begin_d.get()))),
                                    begin_d,
                                    end_n.wrapping_add(delta.wrapping_mul(i64::from(end_d.get()))),
                                    end_d,
                                    value,
                                    loc,
                                    keys,
                                ));
                            }
                            crate::hap::SpansView::CutSmall {
                                part_begin_n,
                                part_end_n,
                                whole_begin_n,
                                whole_end_n,
                                part_begin_d,
                                part_end_d,
                                whole_begin_d,
                                whole_end_d,
                            } => {
                                dst.write(Hap::of_cut_small(
                                    part_begin_n.wrapping_add(
                                        delta_i32.wrapping_mul(i32::from(part_begin_d.get())),
                                    ),
                                    part_begin_d,
                                    part_end_n.wrapping_add(
                                        delta_i32.wrapping_mul(i32::from(part_end_d.get())),
                                    ),
                                    part_end_d,
                                    whole_begin_n.wrapping_add(
                                        delta_i32.wrapping_mul(i32::from(whole_begin_d.get())),
                                    ),
                                    whole_begin_d,
                                    whole_end_n.wrapping_add(
                                        delta_i32.wrapping_mul(i32::from(whole_end_d.get())),
                                    ),
                                    whole_end_d,
                                    value,
                                    loc,
                                    keys,
                                ));
                            }
                            _ => std::hint::unreachable_unchecked(),
                        }
                        dst = dst.add(1);
                    }
                }
            }
        }
        out.set_len(from + total_haps);
    }
    thread.note_accumulated(total_haps);
    thread.note_materialised(total_haps);
    if thread.deadline_after(u32::try_from(total_haps).unwrap_or(u32::MAX)) {
        out.truncate(from);
    }
    true
}

/// Direct sorted k-way merge for `Node::StackPure(cells)` when every non-silent
/// child is a single-layer `Node::Sequence` backed by an uncut `SmallGridStep`
/// grid sharing a common integer period.
pub(crate) fn query_stack_pure_small_grids_sorted_onto(
    thread: &QueryThread,
    cells: &[Arc<crate::NodeCell>],
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    if state.span.begin >= state.span.end
        || state.span.begin.denom() != 1
        || state.span.end.denom() != 1
    {
        return false;
    }
    const MAX_T: usize = 12;
    let mut tracks_buf: [Option<(&SharedLayers, u16)>; MAX_T] = [None; MAX_T];
    let mut nt = 0usize;
    for cell in cells {
        match &cell.kind {
            crate::Node::Silence => {}
            crate::Node::Sequence(layers) => {
                if nt + layers.len() > MAX_T {
                    return false;
                }
                for li in 0..layers.len() {
                    tracks_buf[nt] = Some((layers, li as u16));
                    nt += 1;
                }
            }
            _ => return false,
        }
    }
    if nt < 2 {
        return false;
    }
    let mut tracks: [(&SharedLayers, u16); MAX_T] =
        [tracks_buf[0].expect("at least 2 tracks"); MAX_T];
    for (slot, src) in tracks[..nt].iter_mut().zip(&tracks_buf[..nt]) {
        *slot = src.expect("track present");
    }
    query_small_grids_kway_direct(
        thread,
        &tracks[..nt],
        state.span.begin.numer(),
        state.span.end.numer(),
        out,
    )
}

fn query_multi_sorted_inner(
    thread: &QueryThread,
    layers: &SharedLayers,
    state: &State,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_K: usize = MULTI_MAX_K;
    const MAX_STEPS: usize = MULTI_MAX_STEPS;
    const { assert!(MAX_STEPS.is_power_of_two()) };
    let k = layers.len();
    if !(2..=MAX_K).contains(&k) {
        return false;
    }
    let span = state.span;
    if span.begin >= span.end || span.begin.denom() != 1 || span.end.denom() != 1 {
        return false;
    }
    let span_b = span.begin.numer();
    let span_e = span.end.numer();
    if span_b.abs() > (1i128 << 30)
        || span_e.abs() > (1i128 << 30)
        || (span_e - span_b) > MAX_QUERY_SPAN_CYCLES
    {
        return false;
    }
    if k <= 12 {
        let mut tracks = [(layers, 0u16); 12];
        for (i, slot) in tracks[..k].iter_mut().enumerate() {
            slot.1 = i as u16;
        }
        if query_small_grids_kway_direct(thread, &tracks[..k], span_b, span_e, out) {
            return true;
        }
    }
    MULTI_SORTED_SCRATCH.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let scratch = slot.get_or_insert_with(MultiSortedScratch::new_boxed);
        query_multi_sorted_with_scratch(thread, layers, span_b, span_e, scratch, out)
    })
}

#[inline(never)]
fn query_multi_sorted_with_scratch(
    thread: &QueryThread,
    layers: &SharedLayers,
    span_b: i128,
    span_e: i128,
    scratch: &mut MultiSortedScratch,
    out: &mut Vec<Hap>,
) -> bool {
    const MAX_K: usize = MULTI_MAX_K;
    const MAX_STEPS: usize = MULTI_MAX_STEPS;
    const MAX_SUPER_HAPS: usize = MULTI_MAX_SUPER_HAPS;
    const MAX_SUPER_PERIOD: i128 = 16;
    use MultiCutTmplEntry as CutTmplEntry;
    use MultiFastVal as FastVal;

    let MultiSortedScratch {
        cursors,
        tmpl_cursors,
        base_spans,
        base_wholes,
        base_is_cut,
        base_pb_key,
        base_fast_vals,
        base_val_slot,
        base_packed_locs,
        base_loc_spill,
        template,
        template_wholes,
        fast_tmpl,
        cut_tmpl,
    } = scratch;
    let zero_ts = TimeSpan::new(Fraction::ZERO, Fraction::ZERO);
    const ZERO_FAST_TMPL: (
        i64,
        std::num::NonZeroU32,
        i64,
        std::num::NonZeroU32,
        u16,
        u8,
    ) = (
        0,
        std::num::NonZeroU32::MIN,
        0,
        std::num::NonZeroU32::MIN,
        0,
        0,
    );
    const ZERO_CUT_TMPL: CutTmplEntry = CutTmplEntry::Whole {
        bn: 0,
        bd: std::num::NonZeroU32::MIN,
        en: 0,
        ed: std::num::NonZeroU32::MIN,
        slot: 0,
        layer_idx: 0,
    };
    type LayerCursor = MultiLayerCursor;
    let mut any_cuts = false;
    let mut layer_tables: [Option<&Arc<crate::value::Table>>; MAX_K] = [None; MAX_K];
    let mut layer_held: [Option<&[Value]>; MAX_K] = [None; MAX_K];
    let mut base_values: Option<Vec<Value>> = None;
    let mut all_fast_vals = true;
    let mut all_seq_layer = true;
    let mut all_direct_fast = true;
    const SPILL_PACKED: u16 = u16::MAX;
    const INLINE_SPILL_CAP: usize = 64;
    let mut inline_locs: [Locations; INLINE_SPILL_CAP] =
        [const { Locations::new() }; INLINE_SPILL_CAP];
    let mut inline_loc_len = 0usize;
    let mut extra_locs: Vec<Locations> = Vec::new();
    let mut all_locs_packed = true;
    let mut max_ticks = 0u32;
    let mut layer_keys: [Option<&ContextKeys>; MAX_K] = [None; MAX_K];
    let mut layer_trivial_keys: [crate::context_keys::RawTrivialKeys; MAX_K] = [None; MAX_K];
    let mut all_keys_empty = true;
    let mut all_keys_trivial = true;
    let mut base_cursor = 0usize;
    let mut active_k = 0usize;
    let mut total_haps = 0usize;
    let mut super_period = Some(1i128);

    for (layer_idx, layer) in layers.iter().enumerate() {
        if layer.source().is_some() {
            return false;
        }
        let period = layer.period();
        let (p_cycles, unroll_q) = if period.denom() == 1 && period.numer() > 0 {
            (period.numer(), 1usize)
        } else if period.numer() == 1 && period.denom() > 1 {
            let Some(q) = usize::try_from(period.denom()).ok().filter(|&q| q <= 16) else {
                return false;
            };
            (1i128, q)
        } else {
            return false;
        };
        let mut start_turn = span_b.div_euclid(p_cycles);
        let start_rem = span_b.rem_euclid(p_cycles);
        let last_turn = (span_e - 1).div_euclid(p_cycles);
        let end_rem = (span_e - 1).rem_euclid(p_cycles) + 1;
        let mut end_turn = last_turn + 1;
        let is_partial = start_rem != 0 || end_rem != p_cycles;
        let single_partial = is_partial && start_turn == last_turn;
        if is_partial {
            super_period = None;
        }
        let maker = layer.maker(Some((layers, layer_idx as u16)));
        match maker.values {
            Values::Table(table) => {
                layer_tables[layer_idx] = Some(table);
                all_direct_fast = false;
            }
            Values::Held(values) => {
                layer_held[layer_idx] = Some(values);
                all_direct_fast = false;
            }
            Values::SingleBuiltin(..) | Values::SeqLayer(..) => {}
            Values::DirectKeyed(_) => {
                all_direct_fast = false;
            }
        }
        let Some((step_len, mut first_idx, mut last_end)) = layer
            .listing()
            .with_grid_view(|grid| {
                let GridStepsRef::Small(steps) = grid.steps else {
                    return None;
                };
                let len = steps.len();
                if len == 0 {
                    return Some((0usize, 0usize, 0usize));
                }
                let ticks_u32 = grid.ticks.get();
                let sub_ticks_u16 = if unroll_q > 1 {
                    if ticks_u32 % (unroll_q as u32) != 0 {
                        return None;
                    }
                    u16::try_from(ticks_u32 / (unroll_q as u32)).ok()?
                } else {
                    0
                };
                let bound_ticks = if unroll_q > 1 {
                    i64::from(sub_ticks_u16)
                } else {
                    i64::try_from(p_cycles)
                        .ok()?
                        .checked_mul(i64::from(ticks_u32))?
                };
                let (fill_lo, fill_hi, start_rem_ticks, end_rem_ticks, ret_first, ret_last) =
                    if single_partial {
                        let srt = i64::try_from(start_rem)
                            .ok()?
                            .checked_mul(i64::from(ticks_u32))?;
                        let ert = i64::try_from(end_rem)
                            .ok()?
                            .checked_mul(i64::from(ticks_u32))?;
                        // Fast O(1) skip for disjoint layers (e.g. inactive Pick selector items).
                        if i64::from(steps[len - 1].part_end) <= srt
                            || i64::from(steps[0].part_begin) >= ert
                        {
                            return Some((0usize, 0usize, 0usize));
                        }
                        let hi = steps.partition_point(|s| i64::from(s.part_begin) < ert);
                        let lo = if start_rem == 0 {
                            0
                        } else if layer.in_cycles() {
                            steps[..hi].partition_point(|s| i64::from(s.part_begin) < srt)
                        } else {
                            let begun =
                                steps[..hi].partition_point(|s| i64::from(s.part_begin) < srt);
                            let mut l = begun;
                            while l > 0 && i64::from(steps[l - 1].part_end) > srt {
                                l -= 1;
                            }
                            if steps[..l].iter().any(|s| i64::from(s.part_end) > srt) {
                                return None;
                            }
                            l
                        };
                        if lo >= hi {
                            return Some((0usize, 0usize, 0usize));
                        }
                        (lo, hi, srt, ert, 0usize, hi - lo)
                    } else if is_partial {
                        let srt = i64::try_from(start_rem)
                            .ok()?
                            .checked_mul(i64::from(ticks_u32))?;
                        let ert = i64::try_from(end_rem)
                            .ok()?
                            .checked_mul(i64::from(ticks_u32))?;
                        let fi = if start_rem == 0 {
                            0
                        } else {
                            let p = steps.partition_point(|s| i64::from(s.part_begin) < srt);
                            if !layer.in_cycles()
                                && steps[..p].iter().any(|s| i64::from(s.part_end) > srt)
                            {
                                return None;
                            }
                            p
                        };
                        let le = if end_rem == p_cycles {
                            len
                        } else {
                            let p = steps.partition_point(|s| i64::from(s.part_begin) < ert);
                            if !layer.in_cycles()
                                && steps[..p].iter().any(|s| i64::from(s.part_end) > ert)
                            {
                                return None;
                            }
                            p
                        };
                        (0usize, len, srt, ert, fi, le)
                    } else {
                        (0usize, len, 0i64, bound_ticks, 0usize, len)
                    };
                let slice_steps = &steps[fill_lo..fill_hi];
                let slice_len = slice_steps.len();
                let total_len = slice_len.checked_mul(unroll_q)?;
                if (unroll_q > 1 && total_len > 32) || base_cursor + total_len > MAX_STEPS {
                    return None;
                }
                let need_steps = base_cursor + total_len;
                if base_spans.len() < need_steps {
                    base_spans.resize(need_steps, zero_ts);
                }
                let mut cuts = if let Some(rare) = grid.rare {
                    rare.cuts().starting_at(fill_lo)
                } else {
                    CutsSlice::EMPTY
                };
                let layer_has_cuts = cuts.len() != 0;
                if layer_has_cuts && unroll_q > 1 {
                    return None;
                }
                if (layer_has_cuts || single_partial) && base_wholes.len() < need_steps {
                    base_wholes.resize(need_steps, zero_ts);
                }
                max_ticks = max_ticks.max(ticks_u32);
                if !slice_steps
                    .iter()
                    .all(|s| i64::from(s.part_end) <= bound_ticks)
                    || !slice_steps.windows(2).all(|w| {
                        (w[0].part_begin, w[0].part_end) <= (w[1].part_begin, w[1].part_end)
                    })
                {
                    return None;
                }
                let ticks_pow2 = grid
                    .ticks
                    .is_power_of_two()
                    .then(|| grid.ticks.trailing_zeros());
                let mut last: Option<(u32, Fraction)> = None;
                let mut at0 = |tick: u32| -> Fraction {
                    if let Some((made, time)) = last
                        && made == tick
                    {
                        return time;
                    }
                    let time = if let Some(shift) = ticks_pow2
                        && shift < 24
                    {
                        Fraction::dyadic_i64_in_bounds(i64::from(tick), shift)
                    } else if let Some(shift) = ticks_pow2
                        && shift < 63
                    {
                        Fraction::dyadic_i64_small(i64::from(tick), shift)
                    } else {
                        grid.made_small_with(i64::from(tick), None)
                    };
                    last = Some((tick, time));
                    time
                };
                // Deduplicate identical `s.loc` within a layer (e.g. `bd*4`,
                // `hh*16`) so spilled dressed `Locations` build once per unique
                // source token rather than once per step.
                let mut loc_dedup = [(u16::MAX, 0u16); 8];
                let mut loc_dedup_len = 0usize;
                for (i, &s) in slice_steps.iter().enumerate() {
                    let orig_idx = fill_lo + i;
                    let dst = base_cursor + i;
                    let b = at0(u32::from(s.part_begin));
                    let e = at0(u32::from(s.part_end));
                    let raw_ps = TimeSpan::new(b, e);
                    let (orig_whole, orig_cut) =
                        if layer_has_cuts && let Some(cut) = cuts.split_first_at(orig_idx) {
                            (TimeSpan::new(at0(cut.begin), at0(cut.end)), true)
                        } else {
                            (raw_ps, false)
                        };
                    let (ps, is_cut) = if single_partial
                        && (i64::from(s.part_begin) < start_rem_ticks
                            || i64::from(s.part_end) > end_rem_ticks)
                    {
                        let pb = if i64::from(s.part_begin) < start_rem_ticks {
                            Fraction::int(start_rem)
                        } else {
                            b
                        };
                        let pe = if i64::from(s.part_end) > end_rem_ticks {
                            Fraction::int(end_rem)
                        } else {
                            e
                        };
                        (TimeSpan::new(pb, pe), true)
                    } else {
                        (raw_ps, orig_cut)
                    };
                    base_spans[dst] = ps;
                    base_pb_key[dst] = crate::hap::order_key(&ps.begin);
                    if layer_has_cuts || single_partial {
                        base_wholes[dst] = orig_whole;
                    }
                    base_is_cut[dst] = is_cut;
                    if is_cut {
                        any_cuts = true;
                    }
                    if i > 0 && (layer_has_cuts || single_partial) {
                        let prev_ps = base_spans[dst - 1];
                        match (prev_ps.begin, prev_ps.end).cmp(&(ps.begin, ps.end)) {
                            std::cmp::Ordering::Greater => return None,
                            std::cmp::Ordering::Equal => {
                                let prev_w = base_wholes[dst - 1];
                                if (prev_w.begin, prev_w.end) > (orig_whole.begin, orig_whole.end) {
                                    return None;
                                }
                            }
                            std::cmp::Ordering::Less => {}
                        }
                    }
                    let v_idx = usize::from(s.value);
                    let fast_v = match maker.values {
                        Values::SingleBuiltin(_, li, named_id, values) => {
                            values.get(v_idx).map(|v| {
                                if let Some(n) = crate::value::static_int_of(v) {
                                    FastVal::StaticInt(named_id, n)
                                } else {
                                    FastVal::SeqLayer(v_idx as u32, li)
                                }
                            })
                        }
                        Values::SeqLayer(own_layers, li) => (v_idx
                            < own_layers[usize::from(li)].values.len())
                        .then_some(FastVal::SeqLayer(v_idx as u32, li)),
                        Values::Table(table) => table
                            .has_row(v_idx)
                            .then_some(FastVal::Table(v_idx as u32, layer_idx as u16)),
                        Values::Held(values) => (v_idx < values.len())
                            .then_some(FastVal::Held(v_idx as u32, layer_idx as u16)),
                        _ => None,
                    };
                    if let Some(fv) = fast_v {
                        if !matches!(fv, FastVal::SeqLayer(..)) {
                            all_seq_layer = false;
                        }
                        base_fast_vals[dst] = fv;
                    } else {
                        all_fast_vals = false;
                        all_seq_layer = false;
                        let vec =
                            base_values.get_or_insert_with(|| vec![Value::Undefined; MAX_STEPS]);
                        vec[dst] = maker
                            .values
                            .get(v_idx)
                            .expect("a step holds a value of its layer");
                    }
                    base_val_slot[dst] = dst as u16;
                    let reused_dst = if maker.contexts.is_none() {
                        loc_dedup[..loc_dedup_len]
                            .iter()
                            .find_map(|&(k, prev)| (k == s.loc).then_some(usize::from(prev)))
                    } else {
                        None
                    };
                    if let Some(prev_dst) = reused_dst {
                        let tag = base_loc_spill[prev_dst];
                        base_loc_spill[dst] = tag;
                        if tag == SPILL_PACKED {
                            base_packed_locs[dst] = base_packed_locs[prev_dst];
                        }
                    } else {
                        let fast_packed = if maker.contexts.is_none()
                            && s.loc != 0
                            && (s.loc & SmallGridStep::SPARE) == 0
                        {
                            let begin = (grid.base & !Grid::SMALL)
                                + u32::from(s.loc >> SmallGridStep::LENGTH_BITS);
                            let length = u32::from((s.loc & SmallGridStep::LENGTH_MASK) - 1);
                            Locations::pack_small(begin, length).and_then(|sp| {
                                match maker.loc_dress {
                                    None => Some(PackedLocations::from_pair(sp, 0)),
                                    Some(d)
                                        if d.before_packed[0] != 0
                                            && d.before_packed[1] == 0
                                            && d.tail
                                                .as_deref()
                                                .is_none_or(|t| t.after.is_empty()) =>
                                    {
                                        Some(PackedLocations::from_pair(d.before_packed[0], sp))
                                    }
                                    _ => None,
                                }
                            })
                        } else {
                            None
                        };
                        if let Some(packed) = fast_packed {
                            base_packed_locs[dst] = packed;
                            base_loc_spill[dst] = SPILL_PACKED;
                        } else {
                            let loc = if let Some(contexts) = maker.contexts {
                                contexts[orig_idx].clone()
                            } else {
                                grid.locations_dressed(orig_idx, maker.loc_dress)
                            };
                            if let Some(packed) = loc.as_packed_copy() {
                                base_packed_locs[dst] = packed;
                                base_loc_spill[dst] = SPILL_PACKED;
                            } else {
                                all_locs_packed = false;
                                if inline_loc_len < INLINE_SPILL_CAP {
                                    let idx = inline_loc_len;
                                    inline_locs[idx] = loc;
                                    inline_loc_len += 1;
                                    base_loc_spill[dst] = idx as u16;
                                } else {
                                    let idx = INLINE_SPILL_CAP + extra_locs.len();
                                    extra_locs.push(loc);
                                    base_loc_spill[dst] = idx as u16;
                                }
                            }
                        }
                        if maker.contexts.is_none() && loc_dedup_len < loc_dedup.len() {
                            loc_dedup[loc_dedup_len] = (s.loc, dst as u16);
                            loc_dedup_len += 1;
                        }
                    }
                }
                for copy in 1..unroll_q {
                    let tick_off = (copy as u32) * u32::from(sub_ticks_u16);
                    let copy_base = base_cursor + copy * slice_len;
                    for (i, &s) in slice_steps.iter().enumerate() {
                        let dst = copy_base + i;
                        let src = base_cursor + i;
                        let b = at0(tick_off + u32::from(s.part_begin));
                        let e = at0(tick_off + u32::from(s.part_end));
                        let ps = TimeSpan::new(b, e);
                        base_spans[dst] = ps;
                        base_pb_key[dst] = crate::hap::order_key(&b);
                        base_is_cut[dst] = false;
                        base_val_slot[dst] = src as u16;
                        base_packed_locs[dst] = base_packed_locs[src];
                        base_loc_spill[dst] = base_loc_spill[src];
                    }
                }
                Some((
                    total_len,
                    ret_first,
                    if unroll_q > 1 { total_len } else { ret_last },
                ))
            })
            .flatten()
        else {
            return false;
        };
        if step_len == 0 {
            continue;
        }
        if first_idx == step_len {
            start_turn += 1;
            first_idx = 0;
        }
        if last_end == 0 {
            end_turn -= 1;
            last_end = step_len;
        }
        if start_turn >= end_turn {
            continue;
        }
        let Some(turn_count) = usize::try_from(end_turn - start_turn).ok() else {
            return false;
        };
        let layer_haps = if turn_count == 1 {
            if last_end <= first_idx {
                continue;
            }
            last_end - first_idx
        } else {
            let Some(mid) = (turn_count - 2).checked_mul(step_len) else {
                return false;
            };
            let Some(h) = (step_len - first_idx)
                .checked_add(mid)
                .and_then(|v| v.checked_add(last_end))
            else {
                return false;
            };
            h
        };
        if layer_haps == 0 {
            continue;
        }
        if !maker.keys.is_empty() {
            all_keys_empty = false;
            layer_keys[layer_idx] = Some(maker.keys);
            if maker.keys.is_copy_trivial() {
                layer_trivial_keys[layer_idx] = maker.keys.raw_trivial();
            } else {
                all_keys_trivial = false;
            }
        }
        let Some(next_total) = total_haps.checked_add(layer_haps) else {
            return false;
        };
        total_haps = next_total;
        super_period = super_period.and_then(|acc| {
            let (mut x, mut y) = (acc, p_cycles);
            while y != 0 {
                let r = x % y;
                x = y;
                y = r;
            }
            let lcm = (acc / x).checked_mul(p_cycles)?;
            (lcm <= MAX_SUPER_PERIOD).then_some(lcm)
        });
        let init_slot = base_cursor + first_idx;
        let first_span = base_spans[init_slot];
        let first_whole = if base_is_cut[init_slot] {
            base_wholes[init_slot]
        } else {
            first_span
        };
        cursors[active_k] = LayerCursor {
            layer_idx: layer_idx as u16,
            period_cycles: p_cycles,
            start_turn,
            turn: 0,
            end_turn,
            step_base: base_cursor as u16,
            step_len: step_len as u16,
            step_idx: first_idx as u16,
            start_step_idx: first_idx as u16,
            last_turn_end: last_end as u16,
            cur_b_key: base_pb_key[init_slot],
            cur_b: first_span.begin,
            cur_e: first_span.end,
            cur_wb: first_whole.begin,
            cur_we: first_whole.end,
            cur_is_cut: base_is_cut[init_slot],
        };
        active_k += 1;
        base_cursor += step_len;
    }

    let from = out.len();
    if total_haps == 0 {
        return true;
    }
    if !thread.charge(total_haps) {
        return true;
    }
    let materialize_fast = |fv: FastVal| -> Value {
        match fv {
            FastVal::StaticInt(id, iv) => {
                Value::Object(crate::OrderedMap::from_static_int(id, iv, false))
            }
            FastVal::SeqLayer(row, li) => {
                Value::Object(crate::OrderedMap::from_seq_layer(layers, li, row))
            }
            FastVal::Table(row, li) => Value::Object(
                layer_tables[usize::from(li)]
                    .expect("table layer recorded")
                    .map(row as usize)
                    .expect("a step holds a value of its layer"),
            ),
            FastVal::Held(row, li) => {
                layer_held[usize::from(li)].expect("held layer recorded")[row as usize].clone()
            }
        }
    };
    // Materialize `FastVal` slots into `base_values` only when another layer
    // needed general `Value` storage.
    if let Some(vec) = &mut base_values {
        for (i, slot) in vec[..base_cursor].iter_mut().enumerate() {
            if matches!(slot, Value::Undefined) && usize::from(base_val_slot[i]) == i {
                *slot = materialize_fast(base_fast_vals[i]);
            }
        }
    }
    let loc_of = |slot_i: usize| -> Locations {
        if all_locs_packed {
            return Locations::from_packed_copy(base_packed_locs[slot_i]);
        }
        let tag = base_loc_spill[slot_i];
        if tag == SPILL_PACKED {
            Locations::from_packed_copy(base_packed_locs[slot_i])
        } else {
            let idx = usize::from(tag);
            if idx < INLINE_SPILL_CAP {
                inline_locs[idx].clone()
            } else {
                extra_locs[idx - INLINE_SPILL_CAP].clone()
            }
        }
    };
    let keys_of = |layer_idx: u8| -> ContextKeys {
        if all_keys_empty {
            ContextKeys::default()
        } else {
            layer_keys[usize::from(layer_idx)].map_or_else(ContextKeys::default, ContextKeys::clone)
        }
    };
    crate::hap::reserve_haps(out, total_haps);

    if let Some(sp) = super_period
        && span_b.rem_euclid(sp) == 0
        && span_e.rem_euclid(sp) == 0
    {
        let start_super = span_b.div_euclid(sp);
        let end_super = span_e.div_euclid(sp);
        let haps_per_super = cursors[..active_k].iter().try_fold(0usize, |acc, c| {
            let reps = usize::try_from(sp / c.period_cycles).ok()?;
            acc.checked_add(usize::from(c.step_len).checked_mul(reps)?)
        });
        if end_super - start_super >= 2
            && let Some(per_super) = haps_per_super
            && per_super <= MAX_SUPER_HAPS
        {
            tmpl_cursors[..active_k].copy_from_slice(&cursors[..active_k]);
            let mut tmpl_k = active_k;
            for c in &mut tmpl_cursors[..tmpl_k] {
                c.end_turn = sp / c.period_cycles;
            }
            if template.len() < per_super {
                template.resize(per_super, (zero_ts, 0, 0));
            }
            if any_cuts && template_wholes.len() < per_super {
                template_wholes.resize(per_super, (zero_ts, false));
            }
            let mut tlen = 0usize;
            while tmpl_k > 0 {
                let mut best = 0usize;
                for j in 1..tmpl_k {
                    let a = &tmpl_cursors[best];
                    let b = &tmpl_cursors[j];
                    let less = if b.cur_b_key < a.cur_b_key {
                        true
                    } else if b.cur_b_key > a.cur_b_key {
                        false
                    } else {
                        match b.cur_b.cmp(&a.cur_b) {
                            std::cmp::Ordering::Less => true,
                            std::cmp::Ordering::Greater => false,
                            std::cmp::Ordering::Equal => match b.cur_e.cmp(&a.cur_e) {
                                std::cmp::Ordering::Less => true,
                                std::cmp::Ordering::Greater => false,
                                std::cmp::Ordering::Equal if any_cuts => {
                                    match b.cur_wb.cmp(&a.cur_wb) {
                                        std::cmp::Ordering::Less => true,
                                        std::cmp::Ordering::Greater => false,
                                        std::cmp::Ordering::Equal => b.cur_we < a.cur_we,
                                    }
                                }
                                std::cmp::Ordering::Equal => false,
                            },
                        }
                    };
                    if less {
                        best = j;
                    }
                }
                let c = &mut tmpl_cursors[best];
                let slot = usize::from(c.step_base + c.step_idx);
                template[tlen] = (
                    TimeSpan::new(c.cur_b, c.cur_e),
                    base_val_slot[slot],
                    c.layer_idx as u8,
                );
                if any_cuts {
                    template_wholes[tlen] = (TimeSpan::new(c.cur_wb, c.cur_we), c.cur_is_cut);
                }
                tlen += 1;
                c.step_idx += 1;
                if c.step_idx == c.step_len {
                    c.step_idx = 0;
                    c.turn += 1;
                    if c.turn == c.end_turn {
                        for m in best..tmpl_k - 1 {
                            tmpl_cursors[m] = tmpl_cursors[m + 1];
                        }
                        tmpl_k -= 1;
                        continue;
                    }
                }
                let next_slot = usize::from(c.step_base) + usize::from(c.step_idx);
                let next_span = base_spans[next_slot];
                let next_cut = any_cuts && base_is_cut[next_slot];
                c.cur_is_cut = next_cut;
                if c.turn == 0 {
                    c.cur_b_key = base_pb_key[next_slot];
                    c.cur_b = next_span.begin;
                    c.cur_e = next_span.end;
                    if next_cut {
                        let nw = base_wholes[next_slot];
                        c.cur_wb = nw.begin;
                        c.cur_we = nw.end;
                    } else {
                        c.cur_wb = next_span.begin;
                        c.cur_we = next_span.end;
                    }
                } else if max_ticks <= 65_536 {
                    let shift = (c.turn * c.period_cycles) as i64;
                    c.cur_b_key = base_pb_key[next_slot] + shift as f64;
                    c.cur_b = next_span.begin.add_i64_in_bounds(shift);
                    c.cur_e = next_span.end.add_i64_in_bounds(shift);
                    if next_cut {
                        let nw = base_wholes[next_slot];
                        c.cur_wb = nw.begin.add_i64_in_bounds(shift);
                        c.cur_we = nw.end.add_i64_in_bounds(shift);
                    } else {
                        c.cur_wb = c.cur_b;
                        c.cur_we = c.cur_e;
                    }
                } else {
                    let shift = c.turn * c.period_cycles;
                    c.cur_b = next_span
                        .begin
                        .checked_add_int(shift)
                        .unwrap_or(next_span.begin);
                    c.cur_b_key = crate::hap::order_key(&c.cur_b);
                    c.cur_e = next_span
                        .end
                        .checked_add_int(shift)
                        .unwrap_or(next_span.end);
                    if next_cut {
                        let nw = base_wholes[next_slot];
                        c.cur_wb = nw.begin.checked_add_int(shift).unwrap_or(nw.begin);
                        c.cur_we = nw.end.checked_add_int(shift).unwrap_or(nw.end);
                    } else {
                        c.cur_wb = c.cur_b;
                        c.cur_we = c.cur_e;
                    }
                }
            }

            let all_inline_bounds = if max_ticks <= 65_536
                && span_b.abs() <= (1i128 << 20)
                && span_e.abs() <= (1i128 << 20)
            {
                true
            } else {
                let first_shift = (start_super as i64).checked_mul(sp as i64);
                let last_shift = ((end_super - 1) as i64).checked_mul(sp as i64);
                if let (Some(fs), Some(ls)) = (first_shift, last_shift) {
                    template[..tlen].iter().all(|&(bs, _, _)| {
                        bs.begin.checked_add_i64(fs).is_some()
                            && bs.begin.checked_add_i64(ls).is_some()
                            && bs.end.checked_add_i64(fs).is_some()
                            && bs.end.checked_add_i64(ls).is_some()
                    })
                } else {
                    false
                }
            };

            if !any_cuts
                && all_inline_bounds
                && all_locs_packed
                && all_keys_trivial
                && all_direct_fast
            {
                let sp_i64 = sp as i64;
                let start_i64 = start_super as i64;
                let end_i64 = end_super as i64;
                if fast_tmpl.len() < tlen {
                    fast_tmpl.resize(tlen, ZERO_FAST_TMPL);
                }
                for (dst, &(bs, slot, layer_idx)) in
                    fast_tmpl[..tlen].iter_mut().zip(&template[..tlen])
                {
                    let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    *dst = (
                        bs.begin.numer() as i64,
                        bd,
                        bs.end.numer() as i64,
                        ed,
                        slot,
                        layer_idx,
                    );
                }
                let tmpl_slice = &fast_tmpl[..tlen];
                let seq_per_super = tmpl_slice
                    .iter()
                    .filter(|&&(_, _, _, _, slot, _)| {
                        matches!(
                            base_fast_vals[usize::from(slot) & (MAX_STEPS - 1)],
                            FastVal::SeqLayer(..)
                        )
                    })
                    .count();
                let mut batch =
                    layers.clone_batch(seq_per_super * ((end_i64 - start_i64) as usize));
                for st in start_i64..end_i64 {
                    if st != start_i64 && ((st - start_i64) & 3) == 0 && thread.stop_requested() {
                        out.truncate(from);
                        return true;
                    }
                    let shift = st * sp_i64;
                    out.extend(tmpl_slice.iter().map(|&(bn, bd, en, ed, slot, li)| {
                        let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                        let value = match base_fast_vals[slot_i] {
                            FastVal::StaticInt(id, iv) => {
                                Value::Object(crate::OrderedMap::from_static_int(id, iv, false))
                            }
                            FastVal::SeqLayer(row, seq_li) => Value::Object(
                                crate::OrderedMap::from_seq_layer_owned(batch.take(), seq_li, row),
                            ),
                            FastVal::Table(..) | FastVal::Held(..) => Value::Undefined,
                        };
                        Hap::of_whole_parts(
                            bn + shift * i64::from(bd.get()),
                            bd,
                            en + shift * i64::from(ed.get()),
                            ed,
                            value,
                            Locations::from_packed_copy(base_packed_locs[slot_i]),
                            // SAFETY: `all_keys_trivial` guarantees every slot holds null or static.
                            unsafe {
                                ContextKeys::from_raw_trivial(layer_trivial_keys[usize::from(li)])
                            },
                        )
                    }));
                }
            } else if !any_cuts
                && all_inline_bounds
                && all_locs_packed
                && all_keys_trivial
                && all_fast_vals
            {
                let sp_i64 = sp as i64;
                let start_i64 = start_super as i64;
                let end_i64 = end_super as i64;
                if fast_tmpl.len() < tlen {
                    fast_tmpl.resize(tlen, ZERO_FAST_TMPL);
                }
                for (dst, &(bs, slot, layer_idx)) in
                    fast_tmpl[..tlen].iter_mut().zip(&template[..tlen])
                {
                    let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    *dst = (
                        bs.begin.numer() as i64,
                        bd,
                        bs.end.numer() as i64,
                        ed,
                        slot,
                        layer_idx,
                    );
                }
                let tmpl_slice = &fast_tmpl[..tlen];
                for st in start_i64..end_i64 {
                    if st != start_i64 && ((st - start_i64) & 3) == 0 && thread.stop_requested() {
                        out.truncate(from);
                        return true;
                    }
                    let shift = st * sp_i64;
                    out.extend(tmpl_slice.iter().map(|&(bn, bd, en, ed, slot, li)| {
                        let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                        let value = materialize_fast(base_fast_vals[slot_i]);
                        Hap::of_whole_parts(
                            bn + shift * i64::from(bd.get()),
                            bd,
                            en + shift * i64::from(ed.get()),
                            ed,
                            value,
                            Locations::from_packed_copy(base_packed_locs[slot_i]),
                            // SAFETY: `all_keys_trivial` guarantees every slot holds null or static.
                            unsafe {
                                ContextKeys::from_raw_trivial(layer_trivial_keys[usize::from(li)])
                            },
                        )
                    }));
                }
            } else if !any_cuts && all_inline_bounds && all_locs_packed && all_keys_trivial {
                let sp_i64 = sp as i64;
                let start_i64 = start_super as i64;
                let end_i64 = end_super as i64;
                if fast_tmpl.len() < tlen {
                    fast_tmpl.resize(tlen, ZERO_FAST_TMPL);
                }
                for (dst, &(bs, slot, layer_idx)) in
                    fast_tmpl[..tlen].iter_mut().zip(&template[..tlen])
                {
                    let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    *dst = (
                        bs.begin.numer() as i64,
                        bd,
                        bs.end.numer() as i64,
                        ed,
                        slot,
                        layer_idx,
                    );
                }
                let tmpl_slice = &fast_tmpl[..tlen];
                let values_vec = base_values.as_deref().expect("fallback values populated");
                for st in start_i64..end_i64 {
                    if st != start_i64 && ((st - start_i64) & 3) == 0 && thread.stop_requested() {
                        out.truncate(from);
                        return true;
                    }
                    let shift = st * sp_i64;
                    out.extend(tmpl_slice.iter().map(|&(bn, bd, en, ed, slot, li)| {
                        let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                        Hap::of_whole_parts(
                            bn + shift * i64::from(bd.get()),
                            bd,
                            en + shift * i64::from(ed.get()),
                            ed,
                            values_vec[slot_i].clone(),
                            Locations::from_packed_copy(base_packed_locs[slot_i]),
                            // SAFETY: `all_keys_trivial` guarantees every slot holds null or static.
                            unsafe {
                                ContextKeys::from_raw_trivial(layer_trivial_keys[usize::from(li)])
                            },
                        )
                    }));
                }
            } else if any_cuts
                && all_inline_bounds
                && all_locs_packed
                && all_keys_trivial
                && all_fast_vals
                && max_ticks <= 16_384
                && span_b.abs() <= (1i128 << 14)
                && span_e.abs() <= (1i128 << 14)
            {
                let sp_i64 = sp as i64;
                let start_i64 = start_super as i64;
                let end_i64 = end_super as i64;
                if cut_tmpl.len() < tlen {
                    cut_tmpl.resize(tlen, ZERO_CUT_TMPL);
                }
                let mut cuts_fit = true;
                for i in 0..tlen {
                    let (bs, slot, layer_idx) = template[i];
                    let (ws, is_cut) = template_wholes[i];
                    if !is_cut {
                        let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                            .unwrap_or(std::num::NonZeroU32::MIN);
                        let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                            .unwrap_or(std::num::NonZeroU32::MIN);
                        cut_tmpl[i] = CutTmplEntry::Whole {
                            bn: bs.begin.numer() as i64,
                            bd,
                            en: bs.end.numer() as i64,
                            ed,
                            slot,
                            layer_idx,
                        };
                    } else if let (
                        Ok(pbn),
                        Some(pbd),
                        Ok(pen),
                        Some(ped),
                        Ok(wbn),
                        Some(wbd),
                        Ok(wen),
                        Some(wed),
                    ) = (
                        i32::try_from(bs.begin.numer()),
                        u16::try_from(bs.begin.denom())
                            .ok()
                            .and_then(std::num::NonZeroU16::new),
                        i32::try_from(bs.end.numer()),
                        u16::try_from(bs.end.denom())
                            .ok()
                            .and_then(std::num::NonZeroU16::new),
                        i32::try_from(ws.begin.numer()),
                        u16::try_from(ws.begin.denom())
                            .ok()
                            .and_then(std::num::NonZeroU16::new),
                        i32::try_from(ws.end.numer()),
                        u16::try_from(ws.end.denom())
                            .ok()
                            .and_then(std::num::NonZeroU16::new),
                    ) {
                        cut_tmpl[i] = CutTmplEntry::Cut {
                            pbn,
                            pbd,
                            pen,
                            ped,
                            wbn,
                            wbd,
                            wen,
                            wed,
                            slot,
                            layer_idx,
                        };
                    } else {
                        cuts_fit = false;
                        break;
                    }
                }
                if cuts_fit {
                    let tmpl_slice = &cut_tmpl[..tlen];
                    let seq_per_super = tmpl_slice
                        .iter()
                        .filter(|entry| {
                            let slot = match **entry {
                                CutTmplEntry::Whole { slot, .. }
                                | CutTmplEntry::Cut { slot, .. } => slot,
                            };
                            matches!(
                                base_fast_vals[usize::from(slot) & (MAX_STEPS - 1)],
                                FastVal::SeqLayer(..)
                            )
                        })
                        .count();
                    let mut batch =
                        layers.clone_batch(seq_per_super * ((end_i64 - start_i64) as usize));
                    for st in start_i64..end_i64 {
                        if st != start_i64 && ((st - start_i64) & 3) == 0 && thread.stop_requested()
                        {
                            out.truncate(from);
                            return true;
                        }
                        let shift = st * sp_i64;
                        let shift_i32 = shift as i32;
                        out.extend(tmpl_slice.iter().map(|entry| match *entry {
                            CutTmplEntry::Whole {
                                bn,
                                bd,
                                en,
                                ed,
                                slot,
                                layer_idx,
                            } => {
                                let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                                let value = match base_fast_vals[slot_i] {
                                    FastVal::SeqLayer(row, li) => {
                                        Value::Object(crate::OrderedMap::from_seq_layer_owned(
                                            batch.take(),
                                            li,
                                            row,
                                        ))
                                    }
                                    other => materialize_fast(other),
                                };
                                Hap::of_whole_parts(
                                    bn + shift * i64::from(bd.get()),
                                    bd,
                                    en + shift * i64::from(ed.get()),
                                    ed,
                                    value,
                                    Locations::from_packed_copy(base_packed_locs[slot_i]),
                                    // SAFETY: `all_keys_trivial` guarantees every slot holds null or static.
                                    unsafe {
                                        ContextKeys::from_raw_trivial(
                                            layer_trivial_keys[usize::from(layer_idx)],
                                        )
                                    },
                                )
                            }
                            CutTmplEntry::Cut {
                                pbn,
                                pbd,
                                pen,
                                ped,
                                wbn,
                                wbd,
                                wen,
                                wed,
                                slot,
                                layer_idx,
                            } => {
                                let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                                let value = match base_fast_vals[slot_i] {
                                    FastVal::SeqLayer(row, li) => {
                                        Value::Object(crate::OrderedMap::from_seq_layer_owned(
                                            batch.take(),
                                            li,
                                            row,
                                        ))
                                    }
                                    other => materialize_fast(other),
                                };
                                Hap::of_cut_small(
                                    pbn + shift_i32 * i32::from(pbd.get()),
                                    pbd,
                                    pen + shift_i32 * i32::from(ped.get()),
                                    ped,
                                    wbn + shift_i32 * i32::from(wbd.get()),
                                    wbd,
                                    wen + shift_i32 * i32::from(wed.get()),
                                    wed,
                                    value,
                                    Locations::from_packed_copy(base_packed_locs[slot_i]),
                                    // SAFETY: `all_keys_trivial` guarantees every slot holds null or static.
                                    unsafe {
                                        ContextKeys::from_raw_trivial(
                                            layer_trivial_keys[usize::from(layer_idx)],
                                        )
                                    },
                                )
                            }
                        }));
                    }
                } else {
                    for st in start_super..end_super {
                        if st != start_super && thread.stop_requested() {
                            out.truncate(from);
                            return true;
                        }
                        let shift = st * sp;
                        for i in 0..tlen {
                            let (base_span, slot, layer_idx) = template[i];
                            let (Some(b), Some(e)) = (
                                base_span.begin.checked_add_int(shift),
                                base_span.end.checked_add_int(shift),
                            ) else {
                                out.truncate(from);
                                refuse(QueryLimit::NativeFraction {
                                    operation: "sequence",
                                });
                                return true;
                            };
                            let part = TimeSpan::new(b, e);
                            let whole = if template_wholes[i].1 {
                                let ws = template_wholes[i].0;
                                let (Some(wb), Some(we)) = (
                                    ws.begin.checked_add_int(shift),
                                    ws.end.checked_add_int(shift),
                                ) else {
                                    out.truncate(from);
                                    refuse(QueryLimit::NativeFraction {
                                        operation: "sequence",
                                    });
                                    return true;
                                };
                                TimeSpan::new(wb, we)
                            } else {
                                part
                            };
                            let slot_i = usize::from(slot);
                            let value = materialize_fast(base_fast_vals[slot_i]);
                            let loc = loc_of(slot_i);
                            let keys = keys_of(layer_idx);
                            out.push(Hap::of_sequence(whole, part, value, loc, keys));
                        }
                    }
                }
            } else if !any_cuts && all_inline_bounds && all_fast_vals {
                let sp_i64 = sp as i64;
                let start_i64 = start_super as i64;
                let end_i64 = end_super as i64;
                if fast_tmpl.len() < tlen {
                    fast_tmpl.resize(tlen, ZERO_FAST_TMPL);
                }
                for (dst, &(bs, slot, layer_idx)) in
                    fast_tmpl[..tlen].iter_mut().zip(&template[..tlen])
                {
                    let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                        .unwrap_or(std::num::NonZeroU32::MIN);
                    *dst = (
                        bs.begin.numer() as i64,
                        bd,
                        bs.end.numer() as i64,
                        ed,
                        slot,
                        layer_idx,
                    );
                }
                let tmpl_slice = &fast_tmpl[..tlen];
                let seq_per_super = tmpl_slice
                    .iter()
                    .filter(|&&(_, _, _, _, slot, _)| {
                        matches!(
                            base_fast_vals[usize::from(slot) & (MAX_STEPS - 1)],
                            FastVal::SeqLayer(..)
                        )
                    })
                    .count();
                let mut batch =
                    layers.clone_batch(seq_per_super * ((end_i64 - start_i64) as usize));
                for st in start_i64..end_i64 {
                    if st != start_i64 && ((st - start_i64) & 3) == 0 && thread.stop_requested() {
                        out.truncate(from);
                        return true;
                    }
                    let shift = st * sp_i64;
                    out.extend(tmpl_slice.iter().map(|&(bn, bd, en, ed, slot, layer_idx)| {
                        let slot_i = usize::from(slot) & (MAX_STEPS - 1);
                        let value = match base_fast_vals[slot_i] {
                            FastVal::SeqLayer(row, li) => Value::Object(
                                crate::OrderedMap::from_seq_layer_owned(batch.take(), li, row),
                            ),
                            other => materialize_fast(other),
                        };
                        Hap::of_whole_parts(
                            bn + shift * i64::from(bd.get()),
                            bd,
                            en + shift * i64::from(ed.get()),
                            ed,
                            value,
                            loc_of(slot_i),
                            keys_of(layer_idx),
                        )
                    }));
                }
            } else {
                for st in start_super..end_super {
                    if st != start_super && thread.stop_requested() {
                        out.truncate(from);
                        return true;
                    }
                    let shift = st * sp;
                    for i in 0..tlen {
                        let (base_span, slot, layer_idx) = template[i];
                        let (Some(b), Some(e)) = (
                            base_span.begin.checked_add_int(shift),
                            base_span.end.checked_add_int(shift),
                        ) else {
                            out.truncate(from);
                            refuse(QueryLimit::NativeFraction {
                                operation: "sequence",
                            });
                            return true;
                        };
                        let part = TimeSpan::new(b, e);
                        let whole = if any_cuts && template_wholes[i].1 {
                            let ws = template_wholes[i].0;
                            let (Some(wb), Some(we)) = (
                                ws.begin.checked_add_int(shift),
                                ws.end.checked_add_int(shift),
                            ) else {
                                out.truncate(from);
                                refuse(QueryLimit::NativeFraction {
                                    operation: "sequence",
                                });
                                return true;
                            };
                            TimeSpan::new(wb, we)
                        } else {
                            part
                        };
                        let slot_i = usize::from(slot);
                        let value = match &base_values {
                            None => materialize_fast(base_fast_vals[slot_i]),
                            Some(vec) => vec[slot_i].clone(),
                        };
                        let loc = loc_of(slot_i);
                        let keys = keys_of(layer_idx);
                        out.push(Hap::of_sequence(whole, part, value, loc, keys));
                    }
                }
            }
            let added = out.len() - from;
            if added > 0 {
                thread.note_accumulated(added);
                thread.note_materialised(added);
            }
            return true;
        }
    }

    // Shift cursors to their starting turn for the general k-way merge fallback.
    let kway_in_bounds =
        max_ticks <= 65_536 && span_b.abs() <= (1i128 << 20) && span_e.abs() <= (1i128 << 20);
    for c in &mut cursors[..active_k] {
        c.turn = c.start_turn;
        let shift = c.start_turn * c.period_cycles;
        if shift != 0 {
            let (Some(nb), Some(ne)) = (
                c.cur_b.checked_add_int(shift),
                c.cur_e.checked_add_int(shift),
            ) else {
                out.truncate(from);
                refuse(QueryLimit::NativeFraction {
                    operation: "sequence",
                });
                return true;
            };
            c.cur_b = nb;
            c.cur_e = ne;
            c.cur_b_key = if kway_in_bounds {
                base_pb_key[usize::from(c.step_base) + usize::from(c.step_idx)] + shift as f64
            } else {
                crate::hap::order_key(&nb)
            };
            if c.cur_is_cut {
                let (Some(nwb), Some(nwe)) = (
                    c.cur_wb.checked_add_int(shift),
                    c.cur_we.checked_add_int(shift),
                ) else {
                    out.truncate(from);
                    refuse(QueryLimit::NativeFraction {
                        operation: "sequence",
                    });
                    return true;
                };
                c.cur_wb = nwb;
                c.cur_we = nwe;
            } else {
                c.cur_wb = nb;
                c.cur_we = ne;
            }
        }
    }

    let mut emitted = 0usize;
    let fast_kway = all_fast_vals && max_ticks <= 16_384;
    let kway_seq_total = if !fast_kway {
        0
    } else if all_seq_layer {
        total_haps
    } else {
        let mut total_seq = 0usize;
        for c in &cursors[..active_k] {
            let turns = (c.end_turn - c.start_turn) as usize;
            let base = usize::from(c.step_base);
            let len = usize::from(c.step_len);
            let first = usize::from(c.start_step_idx);
            let last_end = usize::from(c.last_turn_end);
            let count_range = |lo: usize, hi: usize| -> usize {
                (base + lo..base + hi)
                    .filter(|&i| {
                        matches!(
                            base_fast_vals[usize::from(base_val_slot[i])],
                            FastVal::SeqLayer(..)
                        )
                    })
                    .count()
            };
            if turns == 1 {
                total_seq += count_range(first, last_end);
            } else if first == 0 && last_end == len {
                total_seq += count_range(0, len) * turns;
            } else {
                total_seq += count_range(first, len);
                if turns > 2 {
                    total_seq += count_range(0, len) * (turns - 2);
                }
                total_seq += count_range(0, last_end);
            }
        }
        total_seq
    };
    let mut kway_batch = layers.clone_batch(kway_seq_total);
    if !any_cuts
        && all_locs_packed
        && all_keys_trivial
        && fast_kway
        && kway_in_bounds
        && active_k <= 8
        && base_cursor <= MAX_SUPER_HAPS
        && cursors[..active_k]
            .iter()
            .all(|c| i64::try_from(c.period_cycles).is_ok() && i64::try_from(c.end_turn).is_ok())
    {
        if fast_tmpl.len() < base_cursor {
            fast_tmpl.resize(base_cursor, ZERO_FAST_TMPL);
        }
        for i in 0..base_cursor {
            let bs = base_spans[i];
            let bd = std::num::NonZeroU32::new(bs.begin.denom() as u32)
                .unwrap_or(std::num::NonZeroU32::MIN);
            let ed = std::num::NonZeroU32::new(bs.end.denom() as u32)
                .unwrap_or(std::num::NonZeroU32::MIN);
            fast_tmpl[i] = (
                bs.begin.numer() as i64,
                bd,
                bs.end.numer() as i64,
                ed,
                base_val_slot[i],
                0,
            );
        }
        #[derive(Clone, Copy)]
        struct SmallCur {
            bn: i64,
            bd: std::num::NonZeroU32,
            en: i64,
            ed: std::num::NonZeroU32,
            pb_f64: f64,
            slot: u16,
            step_base: u16,
            step_idx: u16,
            step_len: u16,
            last_turn_end: u16,
            keys_raw: crate::context_keys::RawTrivialKeys,
            turn: i64,
            end_turn: i64,
            period: i64,
        }
        let dummy = SmallCur {
            bn: 0,
            bd: std::num::NonZeroU32::MIN,
            en: 0,
            ed: std::num::NonZeroU32::MIN,
            pb_f64: 0.0,
            slot: 0,
            step_base: 0,
            step_idx: 0,
            step_len: 0,
            last_turn_end: 0,
            keys_raw: None,
            turn: 0,
            end_turn: 0,
            period: 1,
        };
        let mut sc = [dummy; 8];
        let mut order = [0u8; 8];
        for i in 0..active_k {
            let c = &cursors[i];
            let idx = usize::from(c.step_base) + usize::from(c.step_idx);
            let (bbn, bbd, ben, bed, slot, _) = fast_tmpl[idx];
            let period = c.period_cycles as i64;
            let turn = c.turn as i64;
            let shift = turn * period;
            sc[i] = SmallCur {
                bn: bbn + shift * i64::from(bbd.get()),
                bd: bbd,
                en: ben + shift * i64::from(bed.get()),
                ed: bed,
                pb_f64: base_pb_key[idx] + shift as f64,
                slot,
                step_base: c.step_base,
                step_idx: c.step_idx,
                step_len: c.step_len,
                last_turn_end: c.last_turn_end,
                keys_raw: layer_trivial_keys[usize::from(c.layer_idx)],
                turn,
                end_turn: c.end_turn as i64,
                period,
            };
            order[i] = i as u8;
        }
        #[inline(always)]
        fn sc_less(b: &SmallCur, a: &SmallCur) -> bool {
            if b.pb_f64 < a.pb_f64 {
                return true;
            }
            if b.pb_f64 > a.pb_f64 {
                return false;
            }
            let lhs = i128::from(b.bn) * i128::from(a.bd.get());
            let rhs = i128::from(a.bn) * i128::from(b.bd.get());
            match lhs.cmp(&rhs) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
                std::cmp::Ordering::Equal => {
                    i128::from(b.en) * i128::from(a.ed.get())
                        < i128::from(a.en) * i128::from(b.ed.get())
                }
            }
        }
        #[inline(always)]
        fn sc_advance(
            c: &mut SmallCur,
            fast_tmpl: &[(
                i64,
                std::num::NonZeroU32,
                i64,
                std::num::NonZeroU32,
                u16,
                u8,
            )],
            base_pb_key: &[f64],
        ) -> bool {
            c.step_idx += 1;
            let limit = if c.turn + 1 == c.end_turn {
                c.last_turn_end
            } else {
                c.step_len
            };
            if c.step_idx == limit {
                c.step_idx = 0;
                c.turn += 1;
                if c.turn == c.end_turn {
                    return false;
                }
            }
            let next_idx = usize::from(c.step_base) + usize::from(c.step_idx);
            let (bbn, bbd, ben, bed, slot, _) = fast_tmpl[next_idx];
            let shift = c.turn * c.period;
            c.bn = bbn + shift * i64::from(bbd.get());
            c.bd = bbd;
            c.en = ben + shift * i64::from(bed.get());
            c.ed = bed;
            c.pb_f64 = base_pb_key[next_idx] + shift as f64;
            c.slot = slot;
            true
        }
        let mut ak = active_k;
        while ak > 1 {
            let mut best_pos = 0usize;
            let mut best_i = usize::from(order[0]);
            let mut second_min = f64::INFINITY;
            for (pos, &ord) in order.iter().enumerate().take(ak).skip(1) {
                let ci = usize::from(ord);
                if sc_less(&sc[ci], &sc[best_i]) {
                    let prev = sc[best_i].pb_f64;
                    if prev < second_min {
                        second_min = prev;
                    }
                    best_pos = pos;
                    best_i = ci;
                } else {
                    let cand = sc[ci].pb_f64;
                    if cand < second_min {
                        second_min = cand;
                    }
                }
            }
            let c = &mut sc[best_i];
            let keys_raw = c.keys_raw;
            loop {
                let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                let value = match base_fast_vals[slot_i] {
                    FastVal::SeqLayer(row, li) => Value::Object(
                        crate::OrderedMap::from_seq_layer_owned(kway_batch.take(), li, row),
                    ),
                    other => materialize_fast(other),
                };
                out.push(Hap::of_whole_parts(
                    c.bn,
                    c.bd,
                    c.en,
                    c.ed,
                    value,
                    Locations::from_packed_copy(base_packed_locs[slot_i]),
                    // SAFETY: `all_keys_trivial` guarantees `keys_raw` is null or static.
                    unsafe { ContextKeys::from_raw_trivial(keys_raw) },
                ));
                if !sc_advance(c, fast_tmpl, base_pb_key) {
                    for m in best_pos..ak - 1 {
                        order[m] = order[m + 1];
                    }
                    ak -= 1;
                    break;
                }
                if c.pb_f64 >= second_min {
                    break;
                }
            }
        }
        if ak == 1 {
            let c = &mut sc[usize::from(order[0])];
            let keys_raw = c.keys_raw;
            loop {
                let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                let value = match base_fast_vals[slot_i] {
                    FastVal::SeqLayer(row, li) => Value::Object(
                        crate::OrderedMap::from_seq_layer_owned(kway_batch.take(), li, row),
                    ),
                    other => materialize_fast(other),
                };
                out.push(Hap::of_whole_parts(
                    c.bn,
                    c.bd,
                    c.en,
                    c.ed,
                    value,
                    Locations::from_packed_copy(base_packed_locs[slot_i]),
                    // SAFETY: `all_keys_trivial` guarantees `keys_raw` is null or static.
                    unsafe { ContextKeys::from_raw_trivial(keys_raw) },
                ));
                if !sc_advance(c, fast_tmpl, base_pb_key) {
                    break;
                }
            }
        }
        let added = out.len() - from;
        if added > 0 {
            thread.note_accumulated(added);
            thread.note_materialised(added);
        }
        return true;
    } else if any_cuts
        && all_locs_packed
        && all_keys_trivial
        && fast_kway
        && kway_in_bounds
        && span_b.abs() <= (1i128 << 14)
        && span_e.abs() <= (1i128 << 14)
        && active_k <= 8
        && base_cursor <= MAX_SUPER_HAPS
        && cursors[..active_k].iter().all(|c| {
            let max_turn = c.start_turn.abs().max((c.end_turn - 1).abs());
            max_turn
                .checked_mul(c.period_cycles)
                .is_some_and(|s| s <= (1i128 << 14))
                && i64::try_from(c.period_cycles).is_ok()
                && i64::try_from(c.end_turn).is_ok()
        })
    {
        if cut_tmpl.len() < base_cursor {
            cut_tmpl.resize(base_cursor, ZERO_CUT_TMPL);
        }
        let mut cuts_fit = true;
        for i in 0..base_cursor {
            let bs = base_spans[i];
            let slot = base_val_slot[i];
            if !base_is_cut[i] {
                let (Ok(bn), Some(bd), Ok(en), Some(ed)) = (
                    i64::try_from(bs.begin.numer()),
                    u32::try_from(bs.begin.denom())
                        .ok()
                        .and_then(std::num::NonZeroU32::new),
                    i64::try_from(bs.end.numer()),
                    u32::try_from(bs.end.denom())
                        .ok()
                        .and_then(std::num::NonZeroU32::new),
                ) else {
                    cuts_fit = false;
                    break;
                };
                cut_tmpl[i] = CutTmplEntry::Whole {
                    bn,
                    bd,
                    en,
                    ed,
                    slot,
                    layer_idx: 0,
                };
            } else {
                let ws = base_wholes[i];
                let (
                    Ok(pbn),
                    Some(pbd),
                    Ok(pen),
                    Some(ped),
                    Ok(wbn),
                    Some(wbd),
                    Ok(wen),
                    Some(wed),
                ) = (
                    i32::try_from(bs.begin.numer()),
                    u16::try_from(bs.begin.denom())
                        .ok()
                        .and_then(std::num::NonZeroU16::new),
                    i32::try_from(bs.end.numer()),
                    u16::try_from(bs.end.denom())
                        .ok()
                        .and_then(std::num::NonZeroU16::new),
                    i32::try_from(ws.begin.numer()),
                    u16::try_from(ws.begin.denom())
                        .ok()
                        .and_then(std::num::NonZeroU16::new),
                    i32::try_from(ws.end.numer()),
                    u16::try_from(ws.end.denom())
                        .ok()
                        .and_then(std::num::NonZeroU16::new),
                )
                else {
                    cuts_fit = false;
                    break;
                };
                // Ensure `num + shift * den` stays strictly inside `i32` for `|shift| <= 2^14`.
                if pbn.abs() > (1i32 << 28)
                    || pen.abs() > (1i32 << 28)
                    || wbn.abs() > (1i32 << 28)
                    || wen.abs() > (1i32 << 28)
                    || pbd.get() > 16_384
                    || ped.get() > 16_384
                    || wbd.get() > 16_384
                    || wed.get() > 16_384
                {
                    cuts_fit = false;
                    break;
                }
                cut_tmpl[i] = CutTmplEntry::Cut {
                    pbn,
                    pbd,
                    pen,
                    ped,
                    wbn,
                    wbd,
                    wen,
                    wed,
                    slot,
                    layer_idx: 0,
                };
            }
        }
        if cuts_fit {
            #[derive(Clone, Copy)]
            struct SmallCutCur {
                bn: i64,
                bd: std::num::NonZeroU32,
                en: i64,
                ed: std::num::NonZeroU32,
                wbn: i64,
                wbd: std::num::NonZeroU32,
                wen: i64,
                wed: std::num::NonZeroU32,
                pb_f64: f64,
                slot: u16,
                is_cut: bool,
                step_base: u16,
                step_idx: u16,
                step_len: u16,
                last_turn_end: u16,
                keys_raw: crate::context_keys::RawTrivialKeys,
                turn: i64,
                end_turn: i64,
                period: i64,
            }
            #[inline(always)]
            fn load_cut_step(c: &mut SmallCutCur, entry: CutTmplEntry, pb_key: f64, shift: i64) {
                match entry {
                    CutTmplEntry::Whole {
                        bn,
                        bd,
                        en,
                        ed,
                        slot,
                        ..
                    } => {
                        let sbn = bn + shift * i64::from(bd.get());
                        let sen = en + shift * i64::from(ed.get());
                        c.bn = sbn;
                        c.bd = bd;
                        c.en = sen;
                        c.ed = ed;
                        c.wbn = sbn;
                        c.wbd = bd;
                        c.wen = sen;
                        c.wed = ed;
                        c.slot = slot;
                        c.is_cut = false;
                    }
                    CutTmplEntry::Cut {
                        pbn,
                        pbd,
                        pen,
                        ped,
                        wbn,
                        wbd,
                        wen,
                        wed,
                        slot,
                        ..
                    } => {
                        c.bn = i64::from(pbn) + shift * i64::from(pbd.get());
                        c.bd = std::num::NonZeroU32::from(pbd);
                        c.en = i64::from(pen) + shift * i64::from(ped.get());
                        c.ed = std::num::NonZeroU32::from(ped);
                        c.wbn = i64::from(wbn) + shift * i64::from(wbd.get());
                        c.wbd = std::num::NonZeroU32::from(wbd);
                        c.wen = i64::from(wen) + shift * i64::from(wed.get());
                        c.wed = std::num::NonZeroU32::from(wed);
                        c.slot = slot;
                        c.is_cut = true;
                    }
                }
                c.pb_f64 = pb_key + shift as f64;
            }
            #[inline(always)]
            fn sc_cut_less(b: &SmallCutCur, a: &SmallCutCur) -> bool {
                if b.pb_f64 < a.pb_f64 {
                    return true;
                }
                if b.pb_f64 > a.pb_f64 {
                    return false;
                }
                let lhs = i128::from(b.bn) * i128::from(a.bd.get());
                let rhs = i128::from(a.bn) * i128::from(b.bd.get());
                match lhs.cmp(&rhs) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Greater => false,
                    std::cmp::Ordering::Equal => {
                        let elhs = i128::from(b.en) * i128::from(a.ed.get());
                        let erhs = i128::from(a.en) * i128::from(b.ed.get());
                        match elhs.cmp(&erhs) {
                            std::cmp::Ordering::Less => true,
                            std::cmp::Ordering::Greater => false,
                            std::cmp::Ordering::Equal => {
                                let wblhs = i128::from(b.wbn) * i128::from(a.wbd.get());
                                let wbrhs = i128::from(a.wbn) * i128::from(b.wbd.get());
                                match wblhs.cmp(&wbrhs) {
                                    std::cmp::Ordering::Less => true,
                                    std::cmp::Ordering::Greater => false,
                                    std::cmp::Ordering::Equal => {
                                        i128::from(b.wen) * i128::from(a.wed.get())
                                            < i128::from(a.wen) * i128::from(b.wed.get())
                                    }
                                }
                            }
                        }
                    }
                }
            }
            #[inline(always)]
            fn sc_cut_advance(
                c: &mut SmallCutCur,
                cut_tmpl: &[CutTmplEntry],
                base_pb_key: &[f64],
            ) -> bool {
                c.step_idx += 1;
                let limit = if c.turn + 1 == c.end_turn {
                    c.last_turn_end
                } else {
                    c.step_len
                };
                if c.step_idx == limit {
                    c.step_idx = 0;
                    c.turn += 1;
                    if c.turn == c.end_turn {
                        return false;
                    }
                }
                let next_idx = usize::from(c.step_base) + usize::from(c.step_idx);
                let shift = c.turn * c.period;
                load_cut_step(c, cut_tmpl[next_idx], base_pb_key[next_idx], shift);
                true
            }
            #[inline(always)]
            fn make_cut_hap(
                c: &SmallCutCur,
                value: Value,
                loc: Locations,
                keys_raw: crate::context_keys::RawTrivialKeys,
            ) -> Hap {
                // SAFETY: `all_keys_trivial` guarantees `keys_raw` is null or static.
                let keys = unsafe { ContextKeys::from_raw_trivial(keys_raw) };
                if !c.is_cut {
                    Hap::of_whole_parts(c.bn, c.bd, c.en, c.ed, value, loc, keys)
                } else {
                    // Bounds checked when populating `cut_tmpl`: all nums fit `i32`, denoms `<= 16_384`.
                    let pbd = std::num::NonZeroU16::new(c.bd.get() as u16)
                        .unwrap_or(std::num::NonZeroU16::MIN);
                    let ped = std::num::NonZeroU16::new(c.ed.get() as u16)
                        .unwrap_or(std::num::NonZeroU16::MIN);
                    let wbd = std::num::NonZeroU16::new(c.wbd.get() as u16)
                        .unwrap_or(std::num::NonZeroU16::MIN);
                    let wed = std::num::NonZeroU16::new(c.wed.get() as u16)
                        .unwrap_or(std::num::NonZeroU16::MIN);
                    Hap::of_cut_small(
                        c.bn as i32,
                        pbd,
                        c.en as i32,
                        ped,
                        c.wbn as i32,
                        wbd,
                        c.wen as i32,
                        wed,
                        value,
                        loc,
                        keys,
                    )
                }
            }
            let dummy = SmallCutCur {
                bn: 0,
                bd: std::num::NonZeroU32::MIN,
                en: 0,
                ed: std::num::NonZeroU32::MIN,
                wbn: 0,
                wbd: std::num::NonZeroU32::MIN,
                wen: 0,
                wed: std::num::NonZeroU32::MIN,
                pb_f64: 0.0,
                slot: 0,
                is_cut: false,
                step_base: 0,
                step_idx: 0,
                step_len: 0,
                last_turn_end: 0,
                keys_raw: None,
                turn: 0,
                end_turn: 0,
                period: 1,
            };
            let mut sc = [dummy; 8];
            let mut order = [0u8; 8];
            for i in 0..active_k {
                let c = &cursors[i];
                let idx = usize::from(c.step_base) + usize::from(c.step_idx);
                let period = c.period_cycles as i64;
                let turn = c.turn as i64;
                let shift = turn * period;
                sc[i] = SmallCutCur {
                    step_base: c.step_base,
                    step_idx: c.step_idx,
                    step_len: c.step_len,
                    last_turn_end: c.last_turn_end,
                    keys_raw: layer_trivial_keys[usize::from(c.layer_idx)],
                    turn,
                    end_turn: c.end_turn as i64,
                    period,
                    ..dummy
                };
                load_cut_step(&mut sc[i], cut_tmpl[idx], base_pb_key[idx], shift);
                order[i] = i as u8;
            }
            let mut ak = active_k;
            let mut written = 0usize;
            if all_seq_layer && out.capacity() - from >= total_haps {
                // SAFETY: `out` has capacity for `from + total_haps`, `all_seq_layer`
                // guarantees every `base_fast_vals` slot is `FastVal::SeqLayer`, and
                // every step below is infallible.
                unsafe {
                    let mut dst = out.as_mut_ptr().add(from);
                    while ak > 1 {
                        let mut best_pos = 0usize;
                        let mut best_i = usize::from(order[0]);
                        let mut second_min = f64::INFINITY;
                        for (pos, &ord) in order.iter().enumerate().take(ak).skip(1) {
                            let ci = usize::from(ord);
                            if sc_cut_less(&sc[ci], &sc[best_i]) {
                                let prev = sc[best_i].pb_f64;
                                if prev < second_min {
                                    second_min = prev;
                                }
                                best_pos = pos;
                                best_i = ci;
                            } else {
                                let cand = sc[ci].pb_f64;
                                if cand < second_min {
                                    second_min = cand;
                                }
                            }
                        }
                        let c = &mut sc[best_i];
                        let keys_raw = c.keys_raw;
                        loop {
                            let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                            let FastVal::SeqLayer(row, li) = *base_fast_vals.get_unchecked(slot_i)
                            else {
                                std::hint::unreachable_unchecked();
                            };
                            let value = Value::Object(crate::OrderedMap::from_seq_layer_owned(
                                kway_batch.take(),
                                li,
                                row,
                            ));
                            dst.write(make_cut_hap(
                                c,
                                value,
                                Locations::from_packed_copy(
                                    *base_packed_locs.get_unchecked(slot_i),
                                ),
                                keys_raw,
                            ));
                            dst = dst.add(1);
                            written += 1;
                            if !sc_cut_advance(c, cut_tmpl, base_pb_key) {
                                for m in best_pos..ak - 1 {
                                    order[m] = order[m + 1];
                                }
                                ak -= 1;
                                break;
                            }
                            if c.pb_f64 >= second_min {
                                break;
                            }
                        }
                    }
                    if ak == 1 {
                        let c = &mut sc[usize::from(order[0])];
                        let keys_raw = c.keys_raw;
                        loop {
                            let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                            let FastVal::SeqLayer(row, li) = *base_fast_vals.get_unchecked(slot_i)
                            else {
                                std::hint::unreachable_unchecked();
                            };
                            let value = Value::Object(crate::OrderedMap::from_seq_layer_owned(
                                kway_batch.take(),
                                li,
                                row,
                            ));
                            dst.write(make_cut_hap(
                                c,
                                value,
                                Locations::from_packed_copy(
                                    *base_packed_locs.get_unchecked(slot_i),
                                ),
                                keys_raw,
                            ));
                            dst = dst.add(1);
                            written += 1;
                            if !sc_cut_advance(c, cut_tmpl, base_pb_key) {
                                break;
                            }
                        }
                    }
                    debug_assert_eq!(written, total_haps);
                    out.set_len(from + written);
                }
            } else {
                while ak > 1 {
                    let mut best_pos = 0usize;
                    let mut best_i = usize::from(order[0]);
                    let mut second_min = f64::INFINITY;
                    for (pos, &ord) in order.iter().enumerate().take(ak).skip(1) {
                        let ci = usize::from(ord);
                        if sc_cut_less(&sc[ci], &sc[best_i]) {
                            let prev = sc[best_i].pb_f64;
                            if prev < second_min {
                                second_min = prev;
                            }
                            best_pos = pos;
                            best_i = ci;
                        } else {
                            let cand = sc[ci].pb_f64;
                            if cand < second_min {
                                second_min = cand;
                            }
                        }
                    }
                    let c = &mut sc[best_i];
                    let keys_raw = c.keys_raw;
                    loop {
                        let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                        let value = match base_fast_vals[slot_i] {
                            FastVal::SeqLayer(row, li) => Value::Object(
                                crate::OrderedMap::from_seq_layer_owned(kway_batch.take(), li, row),
                            ),
                            other => materialize_fast(other),
                        };
                        out.push(make_cut_hap(
                            c,
                            value,
                            Locations::from_packed_copy(base_packed_locs[slot_i]),
                            keys_raw,
                        ));
                        if !sc_cut_advance(c, cut_tmpl, base_pb_key) {
                            for m in best_pos..ak - 1 {
                                order[m] = order[m + 1];
                            }
                            ak -= 1;
                            break;
                        }
                        if c.pb_f64 >= second_min {
                            break;
                        }
                    }
                }
                if ak == 1 {
                    let c = &mut sc[usize::from(order[0])];
                    let keys_raw = c.keys_raw;
                    loop {
                        let slot_i = usize::from(c.slot) & (MAX_STEPS - 1);
                        let value = match base_fast_vals[slot_i] {
                            FastVal::SeqLayer(row, li) => Value::Object(
                                crate::OrderedMap::from_seq_layer_owned(kway_batch.take(), li, row),
                            ),
                            other => materialize_fast(other),
                        };
                        out.push(make_cut_hap(
                            c,
                            value,
                            Locations::from_packed_copy(base_packed_locs[slot_i]),
                            keys_raw,
                        ));
                        if !sc_cut_advance(c, cut_tmpl, base_pb_key) {
                            break;
                        }
                    }
                }
            }
            let added = out.len() - from;
            if added > 0 {
                thread.note_accumulated(added);
                thread.note_materialised(added);
            }
            return true;
        }
    }
    while active_k > 0 {
        if (emitted & 63) == 0 && thread.stop_requested() {
            out.truncate(from);
            return true;
        }
        let mut best = 0usize;
        for j in 1..active_k {
            let a = &cursors[best];
            let b = &cursors[j];
            let less = if b.cur_b_key < a.cur_b_key {
                true
            } else if b.cur_b_key > a.cur_b_key {
                false
            } else {
                match b.cur_b.cmp(&a.cur_b) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Greater => false,
                    std::cmp::Ordering::Equal => match b.cur_e.cmp(&a.cur_e) {
                        std::cmp::Ordering::Less => true,
                        std::cmp::Ordering::Greater => false,
                        std::cmp::Ordering::Equal if any_cuts => match b.cur_wb.cmp(&a.cur_wb) {
                            std::cmp::Ordering::Less => true,
                            std::cmp::Ordering::Greater => false,
                            std::cmp::Ordering::Equal => b.cur_we < a.cur_we,
                        },
                        std::cmp::Ordering::Equal => false,
                    },
                }
            };
            if less {
                best = j;
            }
        }
        let c = &mut cursors[best];
        let slot = usize::from(base_val_slot[usize::from(c.step_base) + usize::from(c.step_idx)]);
        if fast_kway {
            let value = match base_fast_vals[slot] {
                FastVal::SeqLayer(row, li) => Value::Object(
                    crate::OrderedMap::from_seq_layer_owned(kway_batch.take(), li, row),
                ),
                other => materialize_fast(other),
            };
            let loc = loc_of(slot);
            let keys = keys_of(c.layer_idx as u8);
            if !c.cur_is_cut {
                if let (Ok(bn), Some(bd), Ok(en), Some(ed)) = (
                    i64::try_from(c.cur_b.numer()),
                    u32::try_from(c.cur_b.denom())
                        .ok()
                        .and_then(std::num::NonZeroU32::new),
                    i64::try_from(c.cur_e.numer()),
                    u32::try_from(c.cur_e.denom())
                        .ok()
                        .and_then(std::num::NonZeroU32::new),
                ) {
                    out.push(Hap::of_whole_parts(bn, bd, en, ed, value, loc, keys));
                } else {
                    let ts = TimeSpan::new(c.cur_b, c.cur_e);
                    out.push(Hap::of_sequence(ts, ts, value, loc, keys));
                }
            } else if let (
                Ok(pbn),
                Some(pbd),
                Ok(pen),
                Some(ped),
                Ok(wbn),
                Some(wbd),
                Ok(wen),
                Some(wed),
            ) = (
                i32::try_from(c.cur_b.numer()),
                u16::try_from(c.cur_b.denom())
                    .ok()
                    .and_then(std::num::NonZeroU16::new),
                i32::try_from(c.cur_e.numer()),
                u16::try_from(c.cur_e.denom())
                    .ok()
                    .and_then(std::num::NonZeroU16::new),
                i32::try_from(c.cur_wb.numer()),
                u16::try_from(c.cur_wb.denom())
                    .ok()
                    .and_then(std::num::NonZeroU16::new),
                i32::try_from(c.cur_we.numer()),
                u16::try_from(c.cur_we.denom())
                    .ok()
                    .and_then(std::num::NonZeroU16::new),
            ) {
                out.push(Hap::of_cut_small(
                    pbn, pbd, pen, ped, wbn, wbd, wen, wed, value, loc, keys,
                ));
            } else {
                let part = TimeSpan::new(c.cur_b, c.cur_e);
                let whole = TimeSpan::new(c.cur_wb, c.cur_we);
                out.push(Hap::of_sequence(whole, part, value, loc, keys));
            }
        } else {
            let part = TimeSpan::new(c.cur_b, c.cur_e);
            let whole = if c.cur_is_cut {
                TimeSpan::new(c.cur_wb, c.cur_we)
            } else {
                part
            };
            let value = match &base_values {
                None => materialize_fast(base_fast_vals[slot]),
                Some(vec) => vec[slot].clone(),
            };
            let loc = loc_of(slot);
            let keys = keys_of(c.layer_idx as u8);
            out.push(Hap::of_sequence(whole, part, value, loc, keys));
        }
        emitted += 1;
        c.step_idx += 1;
        let turn_limit = if c.turn + 1 == c.end_turn {
            c.last_turn_end
        } else {
            c.step_len
        };
        if c.step_idx == turn_limit {
            c.step_idx = 0;
            c.turn += 1;
            if c.turn == c.end_turn {
                // Shift left to preserve ascending `layer_idx` stability order.
                for m in best..active_k - 1 {
                    cursors[m] = cursors[m + 1];
                }
                active_k -= 1;
                continue;
            }
        }
        let next_slot = usize::from(c.step_base) + usize::from(c.step_idx);
        let shift = c.turn * c.period_cycles;
        let next_span = base_spans[next_slot];
        let next_cut = any_cuts && base_is_cut[next_slot];
        c.cur_is_cut = next_cut;
        if shift == 0 {
            c.cur_b_key = base_pb_key[next_slot];
            c.cur_b = next_span.begin;
            c.cur_e = next_span.end;
            if next_cut {
                let nw = base_wholes[next_slot];
                c.cur_wb = nw.begin;
                c.cur_we = nw.end;
            } else {
                c.cur_wb = next_span.begin;
                c.cur_we = next_span.end;
            }
        } else if kway_in_bounds {
            let shift_i64 = shift as i64;
            c.cur_b_key = base_pb_key[next_slot] + shift_i64 as f64;
            c.cur_b = next_span.begin.add_i64_in_bounds(shift_i64);
            c.cur_e = next_span.end.add_i64_in_bounds(shift_i64);
            if next_cut {
                let nw = base_wholes[next_slot];
                c.cur_wb = nw.begin.add_i64_in_bounds(shift_i64);
                c.cur_we = nw.end.add_i64_in_bounds(shift_i64);
            } else {
                c.cur_wb = c.cur_b;
                c.cur_we = c.cur_e;
            }
        } else {
            let (Some(nb), Some(ne)) = (
                next_span.begin.checked_add_int(shift),
                next_span.end.checked_add_int(shift),
            ) else {
                out.truncate(from);
                refuse(QueryLimit::NativeFraction {
                    operation: "sequence",
                });
                return true;
            };
            c.cur_b_key = crate::hap::order_key(&nb);
            c.cur_b = nb;
            c.cur_e = ne;
            if next_cut {
                let nw = base_wholes[next_slot];
                let (Some(nwb), Some(nwe)) = (
                    nw.begin.checked_add_int(shift),
                    nw.end.checked_add_int(shift),
                ) else {
                    out.truncate(from);
                    refuse(QueryLimit::NativeFraction {
                        operation: "sequence",
                    });
                    return true;
                };
                c.cur_wb = nwb;
                c.cur_we = nwe;
            } else {
                c.cur_wb = nb;
                c.cur_we = ne;
            }
        }
    }
    let added = out.len() - from;
    if added > 0 {
        thread.note_accumulated(added);
        thread.note_materialised(added);
    }
    true
}

#[cfg(test)]
mod sorted_fast_path_tests {
    use super::*;
    use crate::{
        CutFlatStep, FlatBarSpan, FlatBarTableRef, FlatStep, Locations, Pattern, SourceStep,
        SourcedLayer, State, StepSource, TickCut, TickStep, TimeSpan, Value, sequence_of_cut_ticks,
        sequence_of_sourced,
    };
    use rustel_fraction::Fraction;
    use std::num::{NonZeroU16, NonZeroU32};
    use std::sync::Arc;

    fn reference_stack_query(children: &[Pattern], begin: i128, end: i128) -> Vec<Hap> {
        let state = State::new(TimeSpan::new(Fraction::int(begin), Fraction::int(end)));
        let mut haps = Vec::new();
        for p in children {
            haps.extend(p.query_state(&state));
        }
        crate::hap::sort_haps_for_query_in_place(&mut haps);
        haps
    }

    fn assert_haps_eq(actual: &[Hap], expected: &[Hap], label: &str) {
        assert_eq!(actual.len(), expected.len(), "{label}: hap count mismatch");
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(a.whole(), e.whole(), "{label}[{i}]: whole mismatch");
            assert_eq!(a.part(), e.part(), "{label}[{i}]: part mismatch");
            assert!(a.value.same_data(&e.value), "{label}[{i}]: value mismatch");
            assert_eq!(a.context, e.context, "{label}[{i}]: context mismatch");
        }
    }

    struct TestFlatSource {
        total_cycles: u32,
        equal_bars: bool,
        dyadic_256: bool,
        has_crossing_cuts: bool,
        bars: Vec<FlatBarSpan>,
        atoms: Vec<FlatStep>,
        cut_bar_cycle_base: Vec<u32>,
        cut_cycle_starts: Vec<u32>,
        cut_atoms: Vec<CutFlatStep>,
    }

    impl StepSource for TestFlatSource {
        fn count(&self) -> usize {
            self.atoms.len()
        }

        fn steps(
            &self,
            begin: Fraction,
            end: Fraction,
            each: &mut dyn FnMut(SourceStep),
        ) -> Option<()> {
            for bar in &self.bars {
                let sc = i128::from(bar.start_cycle);
                for s in &self.atoms[bar.atom_start as usize..bar.atom_end as usize] {
                    let wb = Fraction::new(
                        i128::from(s.bn) + sc * i128::from(s.bd.get()),
                        i128::from(s.bd.get()),
                    );
                    let we = Fraction::new(
                        i128::from(s.en) + sc * i128::from(s.ed.get()),
                        i128::from(s.ed.get()),
                    );
                    let hits = if begin == end {
                        wb <= begin && begin < we
                    } else {
                        we > begin && wb < end
                    };
                    if hits {
                        let loc = Locations::from_packed_u32s(&[s.loc_packed]);
                        each(SourceStep {
                            begin: wb,
                            end: we,
                            value: u32::from(s.value),
                            locations: loc,
                        });
                    }
                }
            }
            Some(())
        }

        fn flat_bar_table(&self, _begin: Fraction, _end: Fraction) -> Option<FlatBarTableRef<'_>> {
            Some(FlatBarTableRef {
                total_cycles: self.total_cycles,
                equal_bars: self.equal_bars,
                sorted: true,
                cut_sorted: !self.has_crossing_cuts,
                has_crossing_cuts: self.has_crossing_cuts,
                dyadic_256: self.dyadic_256,
                max_value: self.atoms.iter().map(|a| a.value).max().unwrap_or(0),
                bars: &self.bars,
                atoms: &self.atoms,
                cut_bar_cycle_base: &self.cut_bar_cycle_base,
                cut_cycle_starts: &self.cut_cycle_starts,
                cut_atoms: &self.cut_atoms,
            })
        }
    }

    fn nz16(n: u16) -> NonZeroU16 {
        NonZeroU16::new(n).unwrap()
    }

    fn reduce_u16(n: u16, d: u16) -> (u16, NonZeroU16) {
        let f = Fraction::new(i128::from(n), i128::from(d));
        (f.numer() as u16, nz16(f.denom() as u16))
    }

    fn reduce_i32(n: i32, d: u16) -> (i32, NonZeroU16) {
        let f = Fraction::new(i128::from(n), i128::from(d));
        (f.numer() as i32, nz16(f.denom() as u16))
    }

    fn flat_step(bn: u16, bd: u16, en: u16, ed: u16, value: u16) -> FlatStep {
        let (bn, bd) = reduce_u16(bn, bd);
        let (en, ed) = reduce_u16(en, ed);
        FlatStep {
            bn,
            en,
            bd,
            ed,
            value,
            loc_packed: Locations::pack_small(1, 2).unwrap(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn cut_step(
        pbn: u16,
        pbd: u16,
        pen: u16,
        ped: u16,
        wbn: i32,
        wbd: u16,
        wen: i32,
        wed: u16,
        value: u16,
        is_cut: bool,
    ) -> CutFlatStep {
        let (pbn, pbd) = reduce_u16(pbn, pbd);
        let (pen, ped) = reduce_u16(pen, ped);
        let (wbn, wbd) = reduce_i32(wbn, wbd);
        let (wen, wed) = reduce_i32(wen, wed);
        CutFlatStep {
            pbn,
            pen,
            pbd,
            ped,
            wbn,
            wen,
            wbd,
            wed,
            value,
            is_cut,
            loc_packed: Locations::pack_small(1, 2).unwrap(),
        }
    }

    fn run_flat_bars_fast(children: &[Pattern], begin: i128, end: i128) -> (bool, Vec<Hap>) {
        let state = State::new(TimeSpan::new(Fraction::int(begin), Fraction::int(end)));
        let cells: Vec<Arc<crate::NodeCell>> =
            children.iter().map(|p| Arc::clone(&p.node)).collect();
        let mut out = Vec::new();
        let hit = crate::QUERY_THREAD.with(|thread| {
            query_stack_pure_flat_bars_sorted_onto(thread, &cells, &state, &mut out)
        });
        (hit, out)
    }

    fn run_small_grids_fast(children: &[Pattern], begin: i128, end: i128) -> (bool, Vec<Hap>) {
        let state = State::new(TimeSpan::new(Fraction::int(begin), Fraction::int(end)));
        let cells: Vec<Arc<crate::NodeCell>> =
            children.iter().map(|p| Arc::clone(&p.node)).collect();
        let mut out = Vec::new();
        let hit = crate::QUERY_THREAD.with(|thread| {
            query_stack_pure_small_grids_sorted_onto(thread, &cells, &state, &mut out)
        });
        (hit, out)
    }

    fn named_n(pat: Pattern) -> Pattern {
        crate::controls::ControlSpec::new(["n"]).pattern(&pat)
    }

    fn named_n_cut(pat: Pattern) -> Pattern {
        crate::controls::ControlSpec::new(["gain"]).apply_value(named_n(pat), Value::F64(0.5))
    }

    #[test]
    fn flat_bars_crossing_cuts_precut_and_inline_match_reference() {
        for dyadic in [true, false] {
            let d = if dyadic { 2u16 } else { 3u16 };
            let vals: Arc<[Value]> = Arc::from([
                Value::F64(1.0),
                Value::F64(2.0),
                Value::F64(3.0),
                Value::F64(4.0),
            ]);
            let track_a = named_n_cut(
                sequence_of_sourced(SourcedLayer {
                    period: Fraction::int(4),
                    values: Arc::clone(&vals),
                    in_cycles: true,
                    steps: Arc::new(TestFlatSource {
                        total_cycles: 4,
                        equal_bars: true,
                        dyadic_256: dyadic,
                        has_crossing_cuts: false,
                        bars: vec![
                            FlatBarSpan {
                                start_cycle: 0,
                                end_cycle: 1,
                                atom_start: 0,
                                atom_end: 2,
                            },
                            FlatBarSpan {
                                start_cycle: 1,
                                end_cycle: 2,
                                atom_start: 2,
                                atom_end: 3,
                            },
                            FlatBarSpan {
                                start_cycle: 2,
                                end_cycle: 3,
                                atom_start: 3,
                                atom_end: 5,
                            },
                            FlatBarSpan {
                                start_cycle: 3,
                                end_cycle: 4,
                                atom_start: 5,
                                atom_end: 6,
                            },
                        ],
                        atoms: vec![
                            flat_step(0, d, 1, d, 0),
                            flat_step(0, d, 1, d, 1),
                            flat_step(1, d, d, d, 2),
                            flat_step(0, d, 1, d, 3),
                            flat_step(1, d, d, d, 0),
                            flat_step(0, 1, 1, 1, 1),
                        ],
                        cut_bar_cycle_base: vec![],
                        cut_cycle_starts: vec![],
                        cut_atoms: vec![],
                    }),
                })
                .unwrap(),
            );

            let b_atoms = vec![
                flat_step(0, 1, 1, 1, 0),
                flat_step(0, d, d + 1, d, 1),
                flat_step(1, d, 2 * d, d, 2),
                flat_step(0, 1, 1, 1, 3),
            ];
            let b_cut_atoms = vec![
                cut_step(
                    0,
                    1,
                    1,
                    1,
                    i32::from(d),
                    d,
                    i32::from(2 * d + 1),
                    d,
                    1,
                    true,
                ),
                cut_step(
                    1,
                    d,
                    1,
                    1,
                    i32::from(d + 1),
                    d,
                    i32::from(3 * d),
                    d,
                    2,
                    true,
                ),
                cut_step(
                    0,
                    1,
                    1,
                    d,
                    i32::from(d),
                    d,
                    i32::from(2 * d + 1),
                    d,
                    1,
                    true,
                ),
                cut_step(
                    0,
                    1,
                    1,
                    1,
                    i32::from(d + 1),
                    d,
                    i32::from(3 * d),
                    d,
                    2,
                    true,
                ),
            ];
            let track_b = named_n_cut(
                sequence_of_sourced(SourcedLayer {
                    period: Fraction::int(4),
                    values: Arc::clone(&vals),
                    in_cycles: false,
                    steps: Arc::new(TestFlatSource {
                        total_cycles: 4,
                        equal_bars: false,
                        dyadic_256: dyadic,
                        has_crossing_cuts: true,
                        bars: vec![
                            FlatBarSpan {
                                start_cycle: 0,
                                end_cycle: 1,
                                atom_start: 0,
                                atom_end: 1,
                            },
                            FlatBarSpan {
                                start_cycle: 1,
                                end_cycle: 3,
                                atom_start: 1,
                                atom_end: 3,
                            },
                            FlatBarSpan {
                                start_cycle: 3,
                                end_cycle: 4,
                                atom_start: 3,
                                atom_end: 4,
                            },
                        ],
                        atoms: b_atoms.clone(),
                        cut_bar_cycle_base: vec![u32::MAX, 0, u32::MAX],
                        cut_cycle_starts: vec![0, 2, 4],
                        cut_atoms: b_cut_atoms,
                    }),
                })
                .unwrap(),
            );

            let track_c = named_n_cut(
                sequence_of_sourced(SourcedLayer {
                    period: Fraction::int(4),
                    values: Arc::clone(&vals),
                    in_cycles: false,
                    steps: Arc::new(TestFlatSource {
                        total_cycles: 4,
                        equal_bars: false,
                        dyadic_256: dyadic,
                        has_crossing_cuts: true,
                        bars: vec![
                            FlatBarSpan {
                                start_cycle: 0,
                                end_cycle: 1,
                                atom_start: 0,
                                atom_end: 1,
                            },
                            FlatBarSpan {
                                start_cycle: 1,
                                end_cycle: 3,
                                atom_start: 1,
                                atom_end: 3,
                            },
                            FlatBarSpan {
                                start_cycle: 3,
                                end_cycle: 4,
                                atom_start: 3,
                                atom_end: 4,
                            },
                        ],
                        atoms: b_atoms,
                        cut_bar_cycle_base: vec![],
                        cut_cycle_starts: vec![],
                        cut_atoms: vec![],
                    }),
                })
                .unwrap(),
            );

            let children = vec![track_a, track_b, track_c];
            for (b, e) in [(0, 4), (1, 3), (0, 2), (2, 4), (-4, 0), (-3, -1)] {
                let (hit, actual) = run_flat_bars_fast(&children, b, e);
                assert!(
                    hit,
                    "expected flat_bars fast path for dyadic={dyadic} [{b},{e})"
                );
                let expected = reference_stack_query(&children, b, e);
                assert_haps_eq(
                    &actual,
                    &expected,
                    &format!("flat_bars dyadic={dyadic} [{b},{e})"),
                );
            }
        }
    }

    #[test]
    fn flat_bars_dressed_locations_partial_and_negative_cycles() {
        let vals: Arc<[Value]> = Arc::from([Value::F64(10.0), Value::F64(20.0)]);
        let make = |loc_begin: u32| {
            crate::controls::ControlSpec::new(["gain"]).apply_constant(
                named_n(
                    sequence_of_sourced(SourcedLayer {
                        period: Fraction::int(4),
                        values: Arc::clone(&vals),
                        in_cycles: true,
                        steps: Arc::new(TestFlatSource {
                            total_cycles: 4,
                            equal_bars: true,
                            dyadic_256: true,
                            has_crossing_cuts: false,
                            bars: vec![
                                FlatBarSpan {
                                    start_cycle: 0,
                                    end_cycle: 1,
                                    atom_start: 0,
                                    atom_end: 2,
                                },
                                FlatBarSpan {
                                    start_cycle: 1,
                                    end_cycle: 2,
                                    atom_start: 2,
                                    atom_end: 3,
                                },
                                FlatBarSpan {
                                    start_cycle: 2,
                                    end_cycle: 3,
                                    atom_start: 3,
                                    atom_end: 4,
                                },
                                FlatBarSpan {
                                    start_cycle: 3,
                                    end_cycle: 4,
                                    atom_start: 4,
                                    atom_end: 5,
                                },
                            ],
                            atoms: vec![
                                flat_step(0, 2, 1, 2, 0),
                                flat_step(1, 2, 2, 2, 1),
                                flat_step(0, 1, 1, 1, 0),
                                flat_step(0, 4, 3, 4, 1),
                                flat_step(0, 1, 1, 1, 0),
                            ],
                            cut_bar_cycle_base: vec![],
                            cut_cycle_starts: vec![],
                            cut_atoms: vec![],
                        }),
                    })
                    .unwrap(),
                ),
                Value::F64(0.5),
                Locations::one(loc_begin, 4),
            )
        };
        let children = vec![make(10), make(20)];
        for (b, e) in [(0, 4), (1, 3), (-4, -1), (-8, -4)] {
            let (hit, actual) = run_flat_bars_fast(&children, b, e);
            assert!(hit, "expected dressed flat_bars fast path [{b},{e})");
            let expected = reference_stack_query(&children, b, e);
            assert_haps_eq(&actual, &expected, &format!("dressed flat_bars [{b},{e})"));
        }
    }

    fn tick_step(pb: u16, pe: u16, value: u16, loc0_begin: u32, loc1_len: u16) -> TickStep {
        TickStep {
            part_begin: pb,
            part_end: pe,
            value,
            loc0_begin,
            loc0_len: 2,
            loc1_begin: loc0_begin + 4,
            loc1_len,
        }
    }

    #[test]
    fn small_grids_kway_crossing_cuts_mixed_periods_and_locations() {
        let vals: Arc<[Value]> = Arc::from([
            Value::F64(60.0),
            Value::F64(64.0),
            Value::F64(67.0),
            Value::F64(72.0),
        ]);
        let p1 = named_n(
            sequence_of_cut_ticks(
                Fraction::int(1),
                NonZeroU32::new(4).unwrap(),
                Arc::clone(&vals),
                true,
                &[tick_step(0, 2, 0, 1, 0), tick_step(2, 4, 1, 5, 0)],
                &[],
            )
            .unwrap(),
        );
        let p2 = named_n(
            sequence_of_cut_ticks(
                Fraction::int(2),
                NonZeroU32::new(2).unwrap(),
                Arc::clone(&vals),
                true,
                &[tick_step(0, 1, 2, 10, 2), tick_step(2, 4, 3, 20, 2)],
                &[],
            )
            .unwrap(),
        )
        .with_added_context_slice(&[(1, 3), (4, 6)]);
        let p4_cut = named_n(
            sequence_of_cut_ticks(
                Fraction::int(4),
                NonZeroU32::new(2).unwrap(),
                Arc::clone(&vals),
                false,
                &[
                    tick_step(0, 2, 0, 30, 0),
                    tick_step(2, 3, 0, 30, 0),
                    tick_step(4, 8, 1, 35, 0),
                ],
                &[
                    TickCut {
                        index: 0,
                        whole_begin: 0,
                        whole_end: 3,
                    },
                    TickCut {
                        index: 1,
                        whole_begin: 0,
                        whole_end: 3,
                    },
                ],
            )
            .unwrap(),
        );
        let p_half = named_n(
            sequence_of_cut_ticks(
                Fraction::new(1, 2),
                NonZeroU32::new(2).unwrap(),
                Arc::clone(&vals),
                true,
                &[tick_step(0, 1, 2, 40, 0)],
                &[],
            )
            .unwrap(),
        );

        let children = vec![p1, p2, p4_cut, p_half];
        for (b, e) in [
            (0, 4),
            (0, 8),
            (0, 16),
            (0, 1),
            (1, 2),
            (0, 2),
            (2, 4),
            (-16, -8),
            (-8, 0),
            (-4, 4),
            (-4, -2),
            (-2, 0),
        ] {
            let (hit, actual) = run_small_grids_fast(&children, b, e);
            assert!(hit, "expected small_grids fast path [{b},{e})");
            let expected = reference_stack_query(&children, b, e);
            assert_haps_eq(&actual, &expected, &format!("small_grids [{b},{e})"));
        }
        for (b, e) in [(1, 3), (2, 3), (3, 4)] {
            assert!(
                !run_small_grids_fast(&children, b, e).0,
                "[{b},{e}) crosses a period or uncut step boundary and must decline"
            );
        }

        // Exercise >8 flattened tracks (multi-layer Sequence inside StackPure)
        // plus partial 4-cycle query against an 8-cycle cut track.
        let p8_cut = named_n(
            sequence_of_cut_ticks(
                Fraction::int(8),
                NonZeroU32::new(2).unwrap(),
                Arc::clone(&vals),
                false,
                &[
                    tick_step(0, 2, 0, 50, 0),
                    tick_step(2, 4, 0, 50, 0),
                    tick_step(4, 5, 0, 50, 0),
                    tick_step(8, 12, 1, 55, 0),
                    tick_step(12, 16, 2, 60, 0),
                ],
                &[
                    TickCut {
                        index: 0,
                        whole_begin: 0,
                        whole_end: 5,
                    },
                    TickCut {
                        index: 1,
                        whole_begin: 0,
                        whole_end: 5,
                    },
                    TickCut {
                        index: 2,
                        whole_begin: 0,
                        whole_end: 5,
                    },
                ],
            )
            .unwrap(),
        );
        let stacked_pair = <crate::Pattern as crate::ops::PatOps>::pat_stack(vec![
            named_n(
                sequence_of_cut_ticks(
                    Fraction::int(1),
                    NonZeroU32::new(4).unwrap(),
                    Arc::clone(&vals),
                    true,
                    &[tick_step(0, 1, 0, 70, 0), tick_step(2, 3, 1, 75, 0)],
                    &[],
                )
                .unwrap(),
            ),
            named_n(
                sequence_of_cut_ticks(
                    Fraction::int(2),
                    NonZeroU32::new(2).unwrap(),
                    Arc::clone(&vals),
                    true,
                    &[tick_step(0, 2, 2, 80, 0), tick_step(2, 4, 3, 85, 0)],
                    &[],
                )
                .unwrap(),
            ),
        ]);
        let mut wide = vec![p8_cut];
        for _ in 0..5 {
            wide.push(stacked_pair.clone());
        }
        for (b, e) in [(0, 4), (4, 8), (0, 8), (-8, -4)] {
            let (hit, actual) = run_small_grids_fast(&wide, b, e);
            assert!(hit, "expected 11-track small_grids fast path [{b},{e})");
            let expected = reference_stack_query(&wide, b, e);
            assert_haps_eq(&actual, &expected, &format!("small_grids_11t [{b},{e})"));
        }
    }

    #[test]
    fn flat_bars_multi_cycle_bar_without_crossing_cuts_bounds_count_and_multi_buf() {
        let vals: Arc<[Value]> = Arc::from([Value::F64(1.0), Value::F64(2.0)]);

        // A 2-cycle bar with two non-crossing atoms ([0,1) and [1,2)):
        // `equal_bars == false` and `has_crossing_cuts == false`.
        let small_multi_cut = named_n_cut(
            sequence_of_sourced(SourcedLayer {
                period: Fraction::int(3),
                values: Arc::clone(&vals),
                in_cycles: false,
                steps: Arc::new(TestFlatSource {
                    total_cycles: 3,
                    equal_bars: false,
                    dyadic_256: true,
                    has_crossing_cuts: false,
                    bars: vec![
                        FlatBarSpan {
                            start_cycle: 0,
                            end_cycle: 2,
                            atom_start: 0,
                            atom_end: 2,
                        },
                        FlatBarSpan {
                            start_cycle: 2,
                            end_cycle: 3,
                            atom_start: 2,
                            atom_end: 3,
                        },
                    ],
                    atoms: vec![
                        flat_step(0, 1, 1, 1, 0),
                        flat_step(1, 1, 2, 1, 1),
                        flat_step(0, 1, 1, 1, 0),
                    ],
                    cut_bar_cycle_base: vec![],
                    cut_cycle_starts: vec![],
                    cut_atoms: vec![],
                }),
            })
            .unwrap(),
        );
        let single_cycle = named_n(
            sequence_of_sourced(SourcedLayer {
                period: Fraction::int(3),
                values: Arc::clone(&vals),
                in_cycles: true,
                steps: Arc::new(TestFlatSource {
                    total_cycles: 3,
                    equal_bars: true,
                    dyadic_256: true,
                    has_crossing_cuts: false,
                    bars: vec![
                        FlatBarSpan {
                            start_cycle: 0,
                            end_cycle: 1,
                            atom_start: 0,
                            atom_end: 1,
                        },
                        FlatBarSpan {
                            start_cycle: 1,
                            end_cycle: 2,
                            atom_start: 1,
                            atom_end: 2,
                        },
                        FlatBarSpan {
                            start_cycle: 2,
                            end_cycle: 3,
                            atom_start: 2,
                            atom_end: 3,
                        },
                    ],
                    atoms: vec![
                        flat_step(0, 2, 1, 2, 0),
                        flat_step(1, 2, 2, 2, 1),
                        flat_step(0, 2, 1, 2, 0),
                    ],
                    cut_bar_cycle_base: vec![],
                    cut_cycle_starts: vec![],
                    cut_atoms: vec![],
                }),
            })
            .unwrap(),
        );

        let pair = vec![small_multi_cut, single_cycle];
        for (b, e) in [(0, 1), (1, 2), (0, 2), (0, 3), (-3, -2), (-2, 0)] {
            let (hit, actual) = run_flat_bars_fast(&pair, b, e);
            assert!(
                hit,
                "expected flat_bars fast path for non-crossing multi-cycle bar [{b},{e})"
            );
            let expected = reference_stack_query(&pair, b, e);
            assert_haps_eq(&actual, &expected, &format!("non_crossing_multi [{b},{e})"));
        }

        // A 2-cycle non-crossing bar with 120 atoms exceeds the 96-slot
        // `multi_buf` and must decline the fast path rather than overrun.
        let mut dense_atoms = Vec::with_capacity(120);
        for i in 0..120u16 {
            dense_atoms.push(flat_step(i, 60, i + 1, 60, i % 2));
        }
        let dense_multi = named_n_cut(
            sequence_of_sourced(SourcedLayer {
                period: Fraction::int(2),
                values: vals,
                in_cycles: false,
                steps: Arc::new(TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: false,
                    has_crossing_cuts: false,
                    bars: vec![FlatBarSpan {
                        start_cycle: 0,
                        end_cycle: 2,
                        atom_start: 0,
                        atom_end: 120,
                    }],
                    atoms: dense_atoms,
                    cut_bar_cycle_base: vec![],
                    cut_cycle_starts: vec![],
                    cut_atoms: vec![],
                }),
            })
            .unwrap(),
        );
        let dense_pair = vec![dense_multi.clone(), dense_multi];
        let (hit, _) = run_flat_bars_fast(&dense_pair, 0, 1);
        assert!(
            !hit,
            "multi-cycle bar exceeding MAX_MULTI_BAR_ATOMS must decline flat_bars fast path"
        );
    }

    #[test]
    fn flat_bars_fast_path_rejects_invalid_precut_and_dyadic_tables() {
        let vals: Arc<[Value]> = Arc::from([Value::F64(1.0)]);
        let make = |source: TestFlatSource| {
            named_n_cut(
                sequence_of_sourced(SourcedLayer {
                    period: Fraction::int(i128::from(source.total_cycles)),
                    values: Arc::clone(&vals),
                    in_cycles: false,
                    steps: Arc::new(source),
                })
                .unwrap(),
            )
        };
        let valid_cut = cut_step(0, 1, 1, 1, 0, 1, 2, 1, 0, true);
        let base_bar = || FlatBarSpan {
            start_cycle: 0,
            end_cycle: 2,
            atom_start: 0,
            atom_end: 1,
        };

        let cases = [
            (
                "non-monotonic cut_cycle_starts",
                TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: true,
                    has_crossing_cuts: true,
                    bars: vec![base_bar()],
                    atoms: vec![flat_step(0, 1, 2, 1, 0)],
                    cut_bar_cycle_base: vec![0],
                    cut_cycle_starts: vec![0, 5, 1],
                    cut_atoms: vec![valid_cut],
                },
                0,
                2,
            ),
            (
                "overflowing cut_bar_cycle_base",
                TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: true,
                    has_crossing_cuts: true,
                    bars: vec![base_bar()],
                    atoms: vec![flat_step(0, 1, 2, 1, 0)],
                    cut_bar_cycle_base: vec![u32::MAX - 1],
                    cut_cycle_starts: vec![0, 1, 1],
                    cut_atoms: vec![valid_cut],
                },
                0,
                2,
            ),
            (
                "out-of-range CutFlatStep value",
                TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: true,
                    has_crossing_cuts: true,
                    bars: vec![base_bar()],
                    atoms: vec![flat_step(0, 1, 2, 1, 0)],
                    cut_bar_cycle_base: vec![0],
                    cut_cycle_starts: vec![0, 1, 1],
                    cut_atoms: vec![CutFlatStep {
                        value: 1,
                        ..valid_cut
                    }],
                },
                0,
                2,
            ),
            (
                "overflowing CutFlatStep whole numerator with shift",
                TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: false,
                    has_crossing_cuts: true,
                    bars: vec![base_bar()],
                    atoms: vec![flat_step(0, 1, 2, 1, 0)],
                    cut_bar_cycle_base: vec![0],
                    cut_cycle_starts: vec![0, 1, 1],
                    cut_atoms: vec![CutFlatStep {
                        wbn: i32::MAX,
                        ..valid_cut
                    }],
                },
                2,
                4,
            ),
            (
                "dyadic_256 denominator above 256",
                TestFlatSource {
                    total_cycles: 2,
                    equal_bars: false,
                    dyadic_256: true,
                    has_crossing_cuts: true,
                    bars: vec![base_bar()],
                    atoms: vec![flat_step(0, 1, 2, 1, 0)],
                    cut_bar_cycle_base: vec![0],
                    cut_cycle_starts: vec![0, 1, 1],
                    cut_atoms: vec![CutFlatStep {
                        pbd: nz16(512),
                        ..valid_cut
                    }],
                },
                0,
                2,
            ),
            (
                "dyadic_256 non-power-of-two single-cycle denominator",
                TestFlatSource {
                    total_cycles: 1,
                    equal_bars: true,
                    dyadic_256: true,
                    has_crossing_cuts: false,
                    bars: vec![FlatBarSpan {
                        start_cycle: 0,
                        end_cycle: 1,
                        atom_start: 0,
                        atom_end: 1,
                    }],
                    atoms: vec![flat_step(1, 3, 2, 3, 0)],
                    cut_bar_cycle_base: vec![],
                    cut_cycle_starts: vec![],
                    cut_atoms: vec![],
                },
                0,
                1,
            ),
        ];

        for (label, source, b, e) in cases {
            let p = make(source);
            let (hit, out) = run_flat_bars_fast(&[p.clone(), p], b, e);
            assert!(!hit, "{label}: fast path must reject invalid table");
            assert!(out.is_empty(), "{label}: rejected call must emit nothing");
        }
    }
}
