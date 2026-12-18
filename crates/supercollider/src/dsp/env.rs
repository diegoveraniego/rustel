use super::*;

#[inline]
pub(super) fn env_start_level(shape: &EnvShape, values: &[f64]) -> f64 {
    let raw = match shape {
        EnvShape::Segments { levels, .. } => levels.first().copied().unwrap_or(0.0),
        EnvShape::DynamicSegments { levels, .. } => levels.first().map_or(0.0, |p| p.eval(values)),
        EnvShape::Adsr { bias, .. } => *bias,
        EnvShape::Perc { .. } | EnvShape::Asr { .. } | EnvShape::Linen { .. } => 0.0,
    };
    sanitize_value(raw)
}

#[inline]
fn safe_dur(dur: f64, min: f64) -> f64 {
    if dur.is_finite() { dur.max(min) } else { min }
}

#[inline]
fn interpolate_env_curve(l0: f64, l1: f64, frac: f64, curve: EnvCurve) -> f64 {
    let l0 = sanitize_value(l0);
    let l1 = sanitize_value(l1);
    let f = finite_or(frac, 0.0).clamp(0.0, 1.0);
    match curve {
        EnvCurve::Linear => l0 + (l1 - l0) * f,
        EnvCurve::Step => l1,
        EnvCurve::Hold => {
            if f >= 1.0 {
                l1
            } else {
                l0
            }
        }
        EnvCurve::Squared => {
            let s0 = l0.max(0.0).sqrt();
            let s1 = l1.max(0.0).sqrt();
            let v = s0 + (s1 - s0) * f;
            v * v
        }
        EnvCurve::Cubed => {
            let c0 = l0.cbrt();
            let c1 = l1.cbrt();
            let v = c0 + (c1 - c0) * f;
            v * v * v
        }
        EnvCurve::Sine => {
            let w = 0.5 * (1.0 - libm::cos(f * PI));
            l0 + (l1 - l0) * w
        }
        EnvCurve::Welch => {
            let w = if l0 < l1 {
                libm::sin(f * FRAC_PI_2)
            } else {
                1.0 - libm::cos(f * FRAC_PI_2)
            };
            l0 + (l1 - l0) * w
        }
        EnvCurve::Exponential => {
            if l0.signum() == l1.signum() && l0.abs() > 1e-6 && l1.abs() > 1e-6 {
                l0 * libm::pow(l1 / l0, f)
            } else {
                let a = l0.max(1e-5);
                let b = l1.max(1e-5);
                a * libm::pow(b / a, f)
            }
        }
        EnvCurve::Numeric(c) => {
            let c = finite_or(c, 0.0).clamp(-40.0, 40.0);
            if c.abs() < 1e-4 {
                l0 + (l1 - l0) * f
            } else {
                let denom = 1.0 - libm::exp(c);
                let shaped = (1.0 - libm::exp(f * c)) / denom;
                l0 + (l1 - l0) * shaped
            }
        }
    }
}

#[inline]
fn eval_segment_slice(
    levels: &[f64],
    times: &[f64],
    curves: &[EnvCurve],
    start_seg: usize,
    end_seg: usize,
    first_start_level: Option<f64>,
    t: f64,
) -> Option<f64> {
    let mut acc = 0.0;
    for i in start_seg..end_seg {
        let Some(&dur) = times.get(i) else {
            break;
        };
        let l0 = if i == start_seg {
            first_start_level.or_else(|| levels.get(i).copied())?
        } else {
            *levels.get(i)?
        };
        let l1 = levels.get(i + 1).copied().unwrap_or(l0);
        let d = safe_dur(dur, 1e-5);
        if t < acc + d {
            let frac = (t - acc) / d;
            let curve = if curves.is_empty() {
                EnvCurve::Linear
            } else {
                curves[i % curves.len()]
            };
            return Some(interpolate_env_curve(l0, l1, frac, curve));
        }
        acc += d;
    }
    None
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_dynamic_segment_slice(
    levels: &[EnvParam],
    times: &[EnvParam],
    curves: &[EnvCurve],
    start_seg: usize,
    end_seg: usize,
    first_start_level: Option<f64>,
    t: f64,
    values: &[f64],
) -> Option<f64> {
    let mut acc = 0.0;
    for i in start_seg..end_seg {
        let Some(&dur_p) = times.get(i) else {
            break;
        };
        let l0 = if i == start_seg {
            first_start_level.or_else(|| levels.get(i).map(|p| p.eval(values)))?
        } else {
            levels.get(i)?.eval(values)
        };
        let l1 = levels.get(i + 1).map_or(l0, |p| p.eval(values));
        let d = safe_dur(dur_p.eval(values), 1e-5);
        if t < acc + d {
            let frac = (t - acc) / d;
            let curve = if curves.is_empty() {
                EnvCurve::Linear
            } else {
                curves[i % curves.len()]
            };
            return Some(interpolate_env_curve(l0, l1, frac, curve));
        }
        acc += d;
    }
    None
}

/// Evaluate one step of an [`EnvShape`], returning `(amplitude, finished)`.
#[inline]
pub(super) fn eval_env_step(
    shape: &EnvShape,
    st: &mut NodeState,
    gate: f64,
    has_custom_gate: bool,
    dt: f64,
    values: &[f64],
) -> (f64, bool) {
    let gate = finite_or(gate, 0.0);
    let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    let (level, finished) = eval_env_step_inner(shape, st, gate, has_custom_gate, dt, values);
    (sanitize_value(level), finished)
}

#[inline]
fn eval_env_step_inner(
    shape: &EnvShape,
    st: &mut NodeState,
    gate: f64,
    has_custom_gate: bool,
    dt: f64,
    values: &[f64],
) -> (f64, bool) {
    let is_sustaining = match shape {
        EnvShape::Adsr { .. } | EnvShape::Asr { .. } => true,
        EnvShape::Segments { release_node, .. }
        | EnvShape::DynamicSegments { release_node, .. } => release_node.is_some(),
        EnvShape::Perc { .. } | EnvShape::Linen { .. } => false,
    };

    if has_custom_gate {
        if st.counter == 0 {
            st.prev_trig = gate;
            if gate <= 0.0 {
                return (env_start_level(shape, values), false);
            }
            st.counter = 1;
            st.env_time = 0.0;
            st.released = false;
            st.env_release_time = 0.0;
        } else {
            let rising = st.prev_trig <= 0.0 && gate > 0.0;
            st.prev_trig = gate;
            if rising {
                st.env_time = 0.0;
                st.released = false;
                st.env_release_time = 0.0;
                st.node_done = false;
            }
        }
    } else if is_sustaining && st.released && gate > 0.0 {
        st.env_time = 0.0;
        st.released = false;
        st.env_release_time = 0.0;
        st.node_done = false;
    }

    let t = st.env_time;
    st.env_time += dt;
    match shape {
        EnvShape::Perc {
            attack,
            release,
            level,
            curve,
        } => {
            let a = attack.max(1e-4);
            let r = release.max(1e-4);
            let c = *curve;
            if t < a {
                (interpolate_env_curve(0.0, *level, t / a, c), false)
            } else if t < a + r {
                (interpolate_env_curve(*level, 0.0, (t - a) / r, c), false)
            } else {
                (0.0, true)
            }
        }
        EnvShape::Adsr {
            attack,
            decay,
            sustain,
            release,
            peak,
            curve,
            bias,
        } => {
            let a = attack.max(1e-4);
            let d = decay.max(1e-4);
            let r = release.max(1e-4);
            let c = *curve;
            let l_zero = *bias;
            let l_peak = *peak + *bias;
            let l_sus = (*peak * *sustain) + *bias;
            let level = if t < a {
                interpolate_env_curve(l_zero, l_peak, t / a, c)
            } else if t < a + d {
                interpolate_env_curve(l_peak, l_sus, (t - a) / d, c)
            } else {
                l_sus
            };
            if gate <= 0.0 {
                if !st.released {
                    st.released = true;
                    st.env_release_level = level;
                    st.env_release_time = 0.0;
                }
                let rt = st.env_release_time;
                st.env_release_time += dt;
                if rt >= r {
                    (l_zero, true)
                } else {
                    (
                        interpolate_env_curve(st.env_release_level, l_zero, rt / r, c),
                        false,
                    )
                }
            } else {
                st.released = false;
                (level, false)
            }
        }
        EnvShape::Asr {
            attack,
            sustain,
            release,
            curve,
        } => {
            let a = attack.max(1e-4);
            let s = *sustain;
            let r = release.max(1e-4);
            let c = *curve;
            let level = if t < a {
                interpolate_env_curve(0.0, s, t / a, c)
            } else {
                s
            };
            if gate <= 0.0 {
                if !st.released {
                    st.released = true;
                    st.env_release_level = level;
                    st.env_release_time = 0.0;
                }
                let rt = st.env_release_time;
                st.env_release_time += dt;
                if rt >= r {
                    (0.0, true)
                } else {
                    (
                        interpolate_env_curve(st.env_release_level, 0.0, rt / r, c),
                        false,
                    )
                }
            } else {
                st.released = false;
                (level, false)
            }
        }
        EnvShape::Linen {
            attack,
            sustain,
            release,
            level,
            curve,
        } => {
            let a = attack.max(1e-4);
            let s_dur = sustain.max(0.0);
            let r = release.max(1e-4);
            let c = *curve;
            if t < a {
                (interpolate_env_curve(0.0, *level, t / a, c), false)
            } else if t < a + s_dur {
                (*level, false)
            } else if t < a + s_dur + r {
                (
                    interpolate_env_curve(*level, 0.0, (t - a - s_dur) / r, c),
                    false,
                )
            } else {
                (0.0, true)
            }
        }
        EnvShape::Segments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        } => {
            if levels.is_empty() {
                return (0.0, true);
            }
            if levels.len() == 1 || times.is_empty() {
                return (levels[0], false);
            }
            let seg_count = times.len().min(levels.len() - 1);
            let Some(rn_raw) = *release_node else {
                if let Some(y) = eval_segment_slice(levels, times, curves, 0, seg_count, None, t) {
                    return (y, false);
                }
                return (*levels.last().unwrap_or(&0.0), true);
            };
            let rn = rn_raw.min(seg_count);
            // Compute current pre-release level (handling optional `loop_node` < `rn`).
            let pre_level = if rn == 0 {
                levels[0]
            } else {
                let mut pre_dur = 0.0;
                for &dur in &times[..rn] {
                    pre_dur += dur.max(1e-5);
                }
                if t < pre_dur {
                    eval_segment_slice(levels, times, curves, 0, rn, None, t).unwrap_or(levels[rn])
                } else if let Some(ln) = (*loop_node).filter(|&l| l < rn) {
                    let mut loop_start = 0.0;
                    for &dur in &times[..ln] {
                        loop_start += dur.max(1e-5);
                    }
                    let loop_dur = (pre_dur - loop_start).max(1e-5);
                    let wrapped = loop_start + ((t - loop_start) % loop_dur);
                    // Keep `st.env_time` bounded across long loops to prevent float drift.
                    if st.env_time >= pre_dur {
                        st.env_time = loop_start + ((st.env_time - loop_start) % loop_dur);
                    }
                    eval_segment_slice(levels, times, curves, ln, rn, None, wrapped - loop_start)
                        .unwrap_or(levels[rn])
                } else {
                    levels[rn]
                }
            };

            if gate <= 0.0 {
                if !st.released {
                    st.released = true;
                    st.env_release_level = pre_level;
                    st.env_release_time = 0.0;
                }
                if rn >= seg_count {
                    return (levels[rn.min(levels.len() - 1)], true);
                }
                let rt = st.env_release_time;
                st.env_release_time += dt;
                if let Some(y) = eval_segment_slice(
                    levels,
                    times,
                    curves,
                    rn,
                    seg_count,
                    Some(st.env_release_level),
                    rt,
                ) {
                    (y, false)
                } else {
                    (*levels.last().unwrap_or(&0.0), true)
                }
            } else {
                st.released = false;
                (pre_level, false)
            }
        }
        EnvShape::DynamicSegments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        } => {
            if levels.is_empty() {
                return (0.0, true);
            }
            if levels.len() == 1 || times.is_empty() {
                return (levels[0].eval(values), false);
            }
            let seg_count = times.len().min(levels.len() - 1);
            let Some(rn_raw) = *release_node else {
                if let Some(y) =
                    eval_dynamic_segment_slice(levels, times, curves, 0, seg_count, None, t, values)
                {
                    return (y, false);
                }
                return (levels.last().map_or(0.0, |p| p.eval(values)), true);
            };
            let rn = rn_raw.min(seg_count);
            let pre_level = if rn == 0 {
                levels[0].eval(values)
            } else {
                let mut pre_dur = 0.0;
                for &dur_p in &times[..rn] {
                    pre_dur += dur_p.eval(values).max(1e-5);
                }
                if t < pre_dur {
                    eval_dynamic_segment_slice(levels, times, curves, 0, rn, None, t, values)
                        .unwrap_or_else(|| levels[rn].eval(values))
                } else if let Some(ln) = (*loop_node).filter(|&l| l < rn) {
                    let mut loop_start = 0.0;
                    for &dur_p in &times[..ln] {
                        loop_start += dur_p.eval(values).max(1e-5);
                    }
                    let loop_dur = (pre_dur - loop_start).max(1e-5);
                    let wrapped = loop_start + ((t - loop_start) % loop_dur);
                    if st.env_time >= pre_dur {
                        st.env_time = loop_start + ((st.env_time - loop_start) % loop_dur);
                    }
                    eval_dynamic_segment_slice(
                        levels,
                        times,
                        curves,
                        ln,
                        rn,
                        None,
                        wrapped - loop_start,
                        values,
                    )
                    .unwrap_or_else(|| levels[rn].eval(values))
                } else {
                    levels[rn].eval(values)
                }
            };

            if gate <= 0.0 {
                if !st.released {
                    st.released = true;
                    st.env_release_level = pre_level;
                    st.env_release_time = 0.0;
                }
                if rn >= seg_count {
                    return (levels[rn.min(levels.len() - 1)].eval(values), true);
                }
                let rt = st.env_release_time;
                st.env_release_time += dt;
                if let Some(y) = eval_dynamic_segment_slice(
                    levels,
                    times,
                    curves,
                    rn,
                    seg_count,
                    Some(st.env_release_level),
                    rt,
                    values,
                ) {
                    (y, false)
                } else {
                    (levels.last().map_or(0.0, |p| p.eval(values)), true)
                }
            } else {
                st.released = false;
                (pre_level, false)
            }
        }
    }
}
