use super::*;

impl<'r> GraphBuilder<'r> {
    #[inline(never)]
    pub(super) fn eval_ugen_ctor(
        &mut self,
        class: &str,
        rate: Rate,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match class {
            // --- Bus & Output Routing ---
            "Out" | "OffsetOut" | "ReplaceOut" | "XOut" => {
                let is_control = rate == Rate::Control;
                let bus_sig = self.arg_or_const(args, 0, "bus", 0.0, span)?;
                let (sig, xfade_opt) = if class == "XOut" {
                    let xf = self.arg_or_const(args, 1, "xfade", 0.5, span)?;
                    let chs = self.arg_or_const(args, 2, "channelsArray", 0.0, span)?;
                    (chs, Some(xf.first()))
                } else {
                    let chs = self.arg_or_const(args, 1, "channelsArray", 0.0, span)?;
                    (chs, None)
                };
                let bus_id = bus_sig.first();
                let mode = match class {
                    "ReplaceOut" => BusOutMode::Replace,
                    "XOut" => BusOutMode::XFade,
                    _ => BusOutMode::Add,
                };
                let chs = sig.channels();
                if !is_control && chs.len() == 1 {
                    // Mono `Out.ar(bus, sig)` mirrors onto stereo pair for speaker playback.
                    for ch_idx in 0..2 {
                        self.push(
                            rate,
                            UgenOp::OutBus {
                                bus: bus_id,
                                channel: ch_idx,
                                input: chs[0],
                                mode,
                                xfade: xfade_opt,
                                is_control: false,
                            },
                            span,
                        )?;
                    }
                } else {
                    let max_ch = if is_control { 16 } else { 2 };
                    for (ch_idx, &ch) in chs.iter().take(max_ch).enumerate() {
                        self.push(
                            rate,
                            UgenOp::OutBus {
                                bus: bus_id,
                                channel: ch_idx,
                                input: ch,
                                mode,
                                xfade: xfade_opt,
                                is_control,
                            },
                            span,
                        )?;
                    }
                }
                // Any explicit `Out` / `ReplaceOut` / `XOut` (audio or control) suppresses
                // implicit last-expression speaker output so `Out.kr` never leaks DC.
                self.graph.writes_explicit_bus = true;
                Ok(sig)
            }
            "In" | "InFeedback" => {
                let is_control = rate == Rate::Control;
                let bus = self.arg_or_const(args, 0, "bus", 0.0, span)?;
                let num_ch = clamp_count(
                    find_arg(args, 1, "numChannels")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(1.0),
                    1,
                    16,
                    1,
                );
                let b_id = bus.first();
                let mut chs = Vec::with_capacity(num_ch);
                for ch in 0..num_ch {
                    let op = if class == "InFeedback" {
                        UgenOp::InFeedback {
                            bus: b_id,
                            channel: ch,
                        }
                    } else {
                        UgenOp::In {
                            bus: b_id,
                            channel: ch,
                            is_control,
                        }
                    };
                    chs.push(self.push(rate, op, span)?);
                }
                Ok(match Signal::from_ids(chs) {
                    Some(s) => s,
                    None => Signal::Mono(self.push_const(0.0, span)?),
                })
            }
            "LocalIn" => {
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChannels")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(1.0),
                    1,
                    8,
                    1,
                );
                let default = find_arg(args, 1, "default")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0);
                let mut chs = Vec::with_capacity(num_ch);
                for ch in 0..num_ch {
                    chs.push(self.push(
                        rate,
                        UgenOp::LocalIn {
                            channel: ch,
                            default,
                        },
                        span,
                    )?);
                }
                Ok(match Signal::from_ids(chs) {
                    Some(s) => s,
                    None => Signal::Mono(self.push_const(0.0, span)?),
                })
            }
            "LocalOut" => {
                let sig = self.arg_or_const(args, 0, "channelsArray", 0.0, span)?;
                for (ch, &node) in sig.channels().iter().take(8).enumerate() {
                    self.push(
                        rate,
                        UgenOp::LocalOut {
                            channel: ch,
                            input: node,
                        },
                        span,
                    )?;
                }
                Ok(sig)
            }
            "LinPan2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let pos = self.arg_or_const(args, 1, "pos", 0.0, span)?;
                let level = self.arg_or_const(args, 2, "level", 1.0, span)?;
                let src = input.first();
                let p = pos.first();
                let lvl = level.first();
                let zero = self.push_const(0.0, span)?;
                let one = self.push_const(1.0, span)?;
                let half = self.push_const(0.5, span)?;
                let half_p = self.push_inferred(UgenOp::Mul(p, half), span)?;
                let raw_r = self.push_inferred(UgenOp::Add(half, half_p), span)?;
                let raw_l = self.push_inferred(UgenOp::Sub(half, half_p), span)?;
                let cl_r = self.push_inferred(UgenOp::Max(raw_r, zero), span)?;
                let cl_r = self.push_inferred(UgenOp::Min(cl_r, one), span)?;
                let cl_l = self.push_inferred(UgenOp::Max(raw_l, zero), span)?;
                let cl_l = self.push_inferred(UgenOp::Min(cl_l, one), span)?;
                let g_l = self.push_inferred(UgenOp::Mul(cl_l, lvl), span)?;
                let g_r = self.push_inferred(UgenOp::Mul(cl_r, lvl), span)?;
                let out_l = self.push(rate, UgenOp::Mul(src, g_l), span)?;
                let out_r = self.push(rate, UgenOp::Mul(src, g_r), span)?;
                Ok(Signal::Multi(vec![out_l, out_r]))
            }
            "Pan2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let pos = self.arg_or_const(args, 1, "pos", 0.0, span)?;
                let level = self.arg_or_const(args, 2, "level", 1.0, span)?;
                let one = self.push_const(1.0, span)?;
                let neg_one = self.push_const(-1.0, span)?;
                let quarter_pi = self.push_const(std::f64::consts::FRAC_PI_4, span)?;
                let p_raw = pos.first();
                let p_hi = self.push(rate, UgenOp::Min(p_raw, one), span)?;
                let p_clamped = self.push(rate, UgenOp::Max(p_hi, neg_one), span)?;
                let shifted = self.push(rate, UgenOp::Add(p_clamped, one), span)?;
                let angle = self.push(rate, UgenOp::Mul(shifted, quarter_pi), span)?;
                let left_gain = self.push(rate, UgenOp::Cos(angle), span)?;
                let right_gain = self.push(rate, UgenOp::Sin(angle), span)?;
                let inp = input.first();
                let lvl = level.first();
                let left = self.push(rate, UgenOp::Mul(inp, left_gain), span)?;
                let left = self.push(rate, UgenOp::Mul(left, lvl), span)?;
                let right = self.push(rate, UgenOp::Mul(inp, right_gain), span)?;
                let right = self.push(rate, UgenOp::Mul(right, lvl), span)?;
                Ok(Signal::Multi(vec![left, right]))
            }
            "Balance2" => {
                // `Balance2.ar(left, right, pos, level)` -> equal-power stereo balance.
                let left_in = self.arg_or_const(args, 0, "left", 0.0, span)?;
                let right_in = self.arg_or_const(args, 1, "right", 0.0, span)?;
                let pos = self.arg_or_const(args, 2, "pos", 0.0, span)?;
                let level = self.arg_or_const(args, 3, "level", 1.0, span)?;
                let one = self.push_const(1.0, span)?;
                let neg_one = self.push_const(-1.0, span)?;
                let quarter_pi = self.push_const(std::f64::consts::FRAC_PI_4, span)?;
                let p_raw = pos.first();
                let p_hi = self.push(rate, UgenOp::Min(p_raw, one), span)?;
                let p_clamped = self.push(rate, UgenOp::Max(p_hi, neg_one), span)?;
                let shifted = self.push(rate, UgenOp::Add(p_clamped, one), span)?;
                let angle = self.push(rate, UgenOp::Mul(shifted, quarter_pi), span)?;
                let left_gain = self.push(rate, UgenOp::Cos(angle), span)?;
                let right_gain = self.push(rate, UgenOp::Sin(angle), span)?;
                let lvl = level.first();
                let left = self.push(rate, UgenOp::Mul(left_in.first(), left_gain), span)?;
                let left = self.push(rate, UgenOp::Mul(left, lvl), span)?;
                let right = self.push(rate, UgenOp::Mul(right_in.first(), right_gain), span)?;
                let right = self.push(rate, UgenOp::Mul(right, lvl), span)?;
                Ok(Signal::Multi(vec![left, right]))
            }
            "PanAz" => {
                // `PanAz.ar(numChans, in, pos, level, width, orientation)` -> circular equal-power ring.
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChans")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(2.0),
                    2,
                    8,
                    2,
                );
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let pos = self.arg_or_const(args, 2, "pos", 0.0, span)?;
                let level = self.arg_or_const(args, 3, "level", 1.0, span)?;
                let width = self.arg_or_const(args, 4, "width", 2.0, span)?;
                let orientation = self.arg_or_const(args, 5, "orientation", 0.5, span)?;
                let inp = input.first();
                let p = pos.first();
                let lvl = level.first();
                let half_n = self.push_const(num_ch as f64 * 0.5, span)?;
                let scaled_p = self.push_inferred(UgenOp::Mul(p, half_n), span)?;
                let center =
                    self.push_inferred(UgenOp::Add(scaled_p, orientation.first()), span)?;
                let eps = self.push_const(1e-4, span)?;
                let safe_w = self.push_inferred(UgenOp::Max(width.first(), eps), span)?;
                let half = self.push_const(0.5, span)?;
                let half_w = self.push_inferred(UgenOp::Mul(safe_w, half), span)?;
                let one = self.push_const(1.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let half_pi = self.push_const(std::f64::consts::FRAC_PI_2, span)?;
                let mut chs = Vec::with_capacity(num_ch);
                for ch in 0..num_ch {
                    let tgt_node = self.push_const(ch as f64, span)?;
                    let diff = self.push_inferred(UgenOp::Sub(center, tgt_node), span)?;
                    let wrapped = self.push_inferred(UgenOp::Wrap(diff, half_n), span)?;
                    let dist = self.push_inferred(UgenOp::Abs(wrapped), span)?;
                    let ratio = self.push_inferred(UgenOp::Div(dist, half_w), span)?;
                    let g_raw = self.push_inferred(UgenOp::Sub(one, ratio), span)?;
                    let g_lin = self.push_inferred(UgenOp::Max(g_raw, zero), span)?;
                    let g_ang = self.push_inferred(UgenOp::Mul(g_lin, half_pi), span)?;
                    let g = self.push_inferred(UgenOp::Sin(g_ang), span)?;
                    let g = self.push_inferred(UgenOp::Mul(g, lvl), span)?;
                    chs.push(self.push(rate, UgenOp::Mul(inp, g), span)?);
                }
                Ok(Signal::Multi(chs))
            }
            "XFade2" => {
                let in_a = self.arg_or_const(args, 0, "inA", 0.0, span)?;
                let in_b = self.arg_or_const(args, 1, "inB", 0.0, span)?;
                let pan = self.arg_or_const(args, 2, "pan", 0.0, span)?;
                let level = self.arg_or_const(args, 3, "level", 1.0, span)?;
                let p = pan.first();
                let lvl = level.first();
                self.map_binary(&in_a, &in_b, span, |a, b| UgenOp::XFade2 {
                    a,
                    b,
                    pan: p,
                    level: lvl,
                })
            }
            "LinXFade2" => {
                let in_a = self.arg_or_const(args, 0, "inA", 0.0, span)?;
                let in_b = self.arg_or_const(args, 1, "inB", 0.0, span)?;
                let pan = self.arg_or_const(args, 2, "pan", 0.0, span)?;
                let level = self.arg_or_const(args, 3, "level", 1.0, span)?;
                let p = pan.first();
                let lvl = level.first();
                self.map_binary(&in_a, &in_b, span, |a, b| UgenOp::LinXFade2 {
                    a,
                    b,
                    pan: p,
                    level: lvl,
                })
            }
            "Clip" | "Fold" | "Wrap" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let lo = self.arg_or_const(args, 1, "lo", -1.0, span)?;
                let hi = self.arg_or_const(args, 2, "hi", 1.0, span)?;
                let lo_c = lo.first();
                let hi_c = hi.first();
                match class {
                    "Clip" => {
                        let c1 = self.map_unary_at(&input, rate, span, |x| UgenOp::Max(x, lo_c))?;
                        self.map_unary_at(&c1, rate, span, |x| UgenOp::Min(x, hi_c))
                    }
                    _ => {
                        let half = self.push_const(0.5, span)?;
                        let sum = self.push_inferred(UgenOp::Add(lo_c, hi_c), span)?;
                        let mid = self.push_inferred(UgenOp::Mul(sum, half), span)?;
                        let diff = self.push_inferred(UgenOp::Sub(hi_c, lo_c), span)?;
                        let rad = self.push_inferred(UgenOp::Mul(diff, half), span)?;
                        let shifted =
                            self.map_unary_at(&input, rate, span, |x| UgenOp::Sub(x, mid))?;
                        let folded = if class == "Fold" {
                            self.map_unary_at(&shifted, rate, span, |x| UgenOp::Fold(x, rad))?
                        } else {
                            self.map_unary_at(&shifted, rate, span, |x| UgenOp::Wrap(x, rad))?
                        };
                        self.map_unary_at(&folded, rate, span, |x| UgenOp::Add(x, mid))
                    }
                }
            }
            "Mix" => {
                if let Some(arg0) = find_arg(args, 0, "array") {
                    let val = self.eval_val(arg0)?;
                    self.mix_graph_val(val, rate, span)
                } else {
                    Ok(Signal::Mono(self.push_const(0.0, span)?))
                }
            }
            "Splay" | "SplayAz" | "SplayZ" => {
                let is_az = matches!(class, "SplayAz" | "SplayZ");
                let off = usize::from(is_az);
                let input = self.arg_or_const(args, off, "inArray", 0.0, span)?;
                let spread = find_arg(args, off + 1, "spread")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(1.0)
                    .clamp(0.0, 1.0);
                let level = self.arg_or_const(args, off + 2, "level", 1.0, span)?;
                let center_idx = if is_az { off + 4 } else { off + 3 };
                let center = find_arg(args, center_idx, "center")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0)
                    .clamp(-1.0, 1.0);
                let chs = input.channels();
                if chs.is_empty() {
                    let z = self.push_const(0.0, span)?;
                    return Ok(Signal::Multi(vec![z, z]));
                }
                let lvl = level.first();
                let norm = 1.0 / (chs.len() as f64).sqrt();
                let mut left_acc: Option<usize> = None;
                let mut right_acc: Option<usize> = None;
                for (idx, &ch) in chs.iter().enumerate() {
                    let pos = if chs.len() == 1 {
                        center
                    } else {
                        let frac = (idx as f64 / (chs.len() - 1) as f64) * 2.0 - 1.0;
                        (center + frac * spread).clamp(-1.0, 1.0)
                    };
                    let angle = (pos + 1.0) * std::f64::consts::FRAC_PI_4;
                    let gl = self.push_const(angle.cos() * norm, span)?;
                    let gr = self.push_const(angle.sin() * norm, span)?;
                    let l_ch = self.push(rate, UgenOp::Mul(ch, gl), span)?;
                    let r_ch = self.push(rate, UgenOp::Mul(ch, gr), span)?;
                    left_acc = Some(match left_acc {
                        Some(acc) => self.push(rate, UgenOp::Add(acc, l_ch), span)?,
                        None => l_ch,
                    });
                    right_acc = Some(match right_acc {
                        Some(acc) => self.push(rate, UgenOp::Add(acc, r_ch), span)?,
                        None => r_ch,
                    });
                }
                let l_raw = left_acc.unwrap_or(chs[0]);
                let r_raw = right_acc.unwrap_or(chs[0]);
                let left = self.push(rate, UgenOp::Mul(l_raw, lvl), span)?;
                let right = self.push(rate, UgenOp::Mul(r_raw, lvl), span)?;
                Ok(Signal::Multi(vec![left, right]))
            }
            "DC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                Ok(input)
            }
            "Silent" => {
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChannels")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(1.0),
                    1,
                    2,
                    1,
                );
                let z = self.push_const(0.0, span)?;
                Ok(Signal::from_ids(vec![z; num_ch]).unwrap_or(Signal::Mono(z)))
            }
            "SelectXFocus" => {
                let which = self.arg_or_const(args, 0, "which", 0.0, span)?;
                let arr = self.arg_or_const(args, 1, "array", 0.0, span)?;
                let focus = self.arg_or_const(args, 2, "focus", 1.0, span)?;
                let chs = arr.channels().to_vec();
                if chs.is_empty() {
                    let z = self.push_const(0.0, span)?;
                    return Ok(Signal::Mono(z));
                }
                let zero = self.push_const(0.0, span)?;
                let one = self.push_const(1.0, span)?;
                let w_id = which.first();
                let f_id = focus.first();
                let mut acc: Option<usize> = None;
                for (i, ch) in chs.into_iter().enumerate() {
                    let idx_c = self.push_const(i as f64, span)?;
                    let diff = self.push(rate, UgenOp::Sub(w_id, idx_c), span)?;
                    let dist = self.push(rate, UgenOp::Abs(diff), span)?;
                    let scaled = self.push(rate, UgenOp::Mul(dist, f_id), span)?;
                    let raw_w = self.push(rate, UgenOp::Sub(one, scaled), span)?;
                    let clamped_w = self.push(rate, UgenOp::Max(raw_w, zero), span)?;
                    let term = self.push(rate, UgenOp::Mul(ch, clamped_w), span)?;
                    acc = Some(match acc {
                        Some(prev) => self.push(rate, UgenOp::Add(prev, term), span)?,
                        None => term,
                    });
                }
                Ok(Signal::Mono(acc.unwrap_or(zero)))
            }
            "PanB2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let az = self.arg_or_const(args, 1, "azimuth", 0.0, span)?;
                let gain = self.arg_or_const(args, 2, "gain", 1.0, span)?;
                let pi = self.push_const(std::f64::consts::PI, span)?;
                let sqrt1_2 = self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?;
                let ang = self.push(rate, UgenOp::Mul(az.first(), pi), span)?;
                let sig = self.push(rate, UgenOp::Mul(input.first(), gain.first()), span)?;
                let c = self.push(rate, UgenOp::Cos(ang), span)?;
                let s = self.push(rate, UgenOp::Sin(ang), span)?;
                let w = self.push(rate, UgenOp::Mul(sig, sqrt1_2), span)?;
                let x = self.push(rate, UgenOp::Mul(sig, c), span)?;
                let y = self.push(rate, UgenOp::Mul(sig, s), span)?;
                Ok(Signal::Multi(vec![w, x, y]))
            }
            "BiPanB2" => {
                let in_a = self.arg_or_const(args, 0, "inA", 0.0, span)?;
                let in_b = self.arg_or_const(args, 1, "inB", 0.0, span)?;
                let az = self.arg_or_const(args, 2, "azimuth", 0.0, span)?;
                let gain = self.arg_or_const(args, 3, "gain", 1.0, span)?;
                let pi = self.push_const(std::f64::consts::PI, span)?;
                let sqrt1_2 = self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?;
                let ang = self.push(rate, UgenOp::Mul(az.first(), pi), span)?;
                let sum = self.push(rate, UgenOp::Add(in_a.first(), in_b.first()), span)?;
                let diff = self.push(rate, UgenOp::Sub(in_a.first(), in_b.first()), span)?;
                let sum_g = self.push(rate, UgenOp::Mul(sum, gain.first()), span)?;
                let diff_g = self.push(rate, UgenOp::Mul(diff, gain.first()), span)?;
                let c = self.push(rate, UgenOp::Cos(ang), span)?;
                let s = self.push(rate, UgenOp::Sin(ang), span)?;
                let w = self.push(rate, UgenOp::Mul(sum_g, sqrt1_2), span)?;
                let x = self.push(rate, UgenOp::Mul(diff_g, c), span)?;
                let y = self.push(rate, UgenOp::Mul(diff_g, s), span)?;
                Ok(Signal::Multi(vec![w, x, y]))
            }
            "DecodeB2" => {
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChans")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(2.0),
                    1,
                    8,
                    2,
                );
                let w = self.arg_or_const(args, 1, "w", 0.0, span)?.first();
                let x = self.arg_or_const(args, 2, "x", 0.0, span)?.first();
                let y = self.arg_or_const(args, 3, "y", 0.0, span)?.first();
                let orient = find_arg(args, 4, "orientation")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.5);
                let w_scale = self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?;
                let w_term = self.push(rate, UgenOp::Mul(w, w_scale), span)?;
                let mut chs = Vec::with_capacity(num_ch);
                for i in 0..num_ch {
                    let theta = (i as f64 - orient) * std::f64::consts::TAU / (num_ch as f64);
                    let cx = self.push_const(0.5 * theta.cos(), span)?;
                    let sy = self.push_const(0.5 * theta.sin(), span)?;
                    let x_term = self.push(rate, UgenOp::Mul(x, cx), span)?;
                    let y_term = self.push(rate, UgenOp::Mul(y, sy), span)?;
                    let xy = self.push(rate, UgenOp::Add(x_term, y_term), span)?;
                    let out = self.push(rate, UgenOp::Add(w_term, xy), span)?;
                    chs.push(out);
                }
                if chs.len() == 1 {
                    Ok(Signal::Mono(chs[0]))
                } else {
                    Ok(Signal::Multi(chs))
                }
            }
            "Vibrato" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let vib_rate = self.arg_or_const(args, 1, "rate", 6.0, span)?;
                let depth = self.arg_or_const(args, 2, "depth", 0.02, span)?;
                let delay = find_arg(args, 3, "delay")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0)
                    .max(0.0);
                let onset = find_arg(args, 4, "onset")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0)
                    .max(0.0);
                let iphase = self.arg_or_const(args, 7, "iphase", 0.0, span)?;
                let lfo = self.push(
                    rate,
                    UgenOp::SinOsc {
                        freq: vib_rate.first(),
                        phase: iphase.first(),
                    },
                    span,
                )?;
                let env_lfo = if delay > 0.0 || onset > 0.0 {
                    let ramp = self.push(
                        rate,
                        UgenOp::EnvGen {
                            shape: Arc::new(EnvShape::Segments {
                                levels: vec![0.0, 0.0, 1.0],
                                times: vec![delay, onset.max(1e-4)],
                                curves: vec![EnvCurve::Linear, EnvCurve::Linear],
                                release_node: None,
                                loop_node: None,
                            }),
                            gate: None,
                            time_scale: None,
                            done_action: 0,
                        },
                        span,
                    )?;
                    self.push(rate, UgenOp::Mul(lfo, ramp), span)?
                } else {
                    lfo
                };
                let one = self.push_const(1.0, span)?;
                let mod_amt = self.push(rate, UgenOp::Mul(env_lfo, depth.first()), span)?;
                let ratio = self.push(rate, UgenOp::Add(one, mod_amt), span)?;
                let out = self.push(rate, UgenOp::Mul(freq.first(), ratio), span)?;
                Ok(Signal::Mono(out))
            }
            "ModDif" => {
                let x = self.arg_or_const(args, 0, "x", 0.0, span)?.first();
                let y = self.arg_or_const(args, 1, "y", 0.0, span)?.first();
                let m = self.arg_or_const(args, 2, "mod", 1.0, span)?.first();
                let eps = self.push_const(1e-9, span)?;
                let m_pos = self.push(rate, UgenOp::Max(m, eps), span)?;
                let diff = self.push(rate, UgenOp::Sub(x, y), span)?;
                let ad = self.push(rate, UgenOp::Abs(diff), span)?;
                let rem = self.push(rate, UgenOp::Mod(ad, m_pos), span)?;
                let comp = self.push(rate, UgenOp::Sub(m_pos, rem), span)?;
                let out = self.push(rate, UgenOp::Min(rem, comp), span)?;
                Ok(Signal::Mono(out))
            }
            "MostChange" | "LeastChange" => {
                let a = self.arg_or_const(args, 0, "a", 0.0, span)?.first();
                let b = self.arg_or_const(args, 1, "b", 0.0, span)?.first();
                let ha = self.push(rate, UgenOp::Hpz1(a), span)?;
                let hb = self.push(rate, UgenOp::Hpz1(b), span)?;
                let da = self.push(rate, UgenOp::Abs(ha), span)?;
                let db = self.push(rate, UgenOp::Abs(hb), span)?;
                let delta = if class == "MostChange" {
                    self.push(rate, UgenOp::Sub(db, da), span)?
                } else {
                    self.push(rate, UgenOp::Sub(da, db), span)?
                };
                let sgn = self.push(rate, UgenOp::Sign(delta), span)?;
                let zero = self.push_const(0.0, span)?;
                let which = self.push(rate, UgenOp::Max(sgn, zero), span)?;
                let out = self.push(
                    rate,
                    UgenOp::Select {
                        which,
                        inputs: vec![a, b],
                        crossfade: false,
                    },
                    span,
                )?;
                Ok(Signal::Mono(out))
            }
            "SendTrig" | "Poll" => {
                for a in args.iter().take(2) {
                    if !matches!(a.value.kind, ExprKind::String(_) | ExprKind::Symbol(_)) {
                        let _ = self.eval_expr(&a.value);
                    }
                }
                let z = self.push_const(0.0, span)?;
                Ok(Signal::Mono(z))
            }
            "Select" | "SelectX" => {
                let which = self.arg_or_const(args, 0, "which", 0.0, span)?;
                let arr = self.arg_or_const(args, 1, "array", 0.0, span)?;
                let chs = arr.channels();
                if chs.is_empty() {
                    let z = self.push_const(0.0, span)?;
                    return Ok(Signal::Mono(z));
                }
                if chs.len() > MAX_SELECT_INPUTS {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: {class} input count exceeds {MAX_SELECT_INPUTS}"
                        ),
                        offset: Some(span.start),
                    });
                }
                let crossfade = class == "SelectX";
                let id = self.push(
                    rate,
                    UgenOp::Select {
                        which: which.first(),
                        inputs: chs,
                        crossfade,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "TChoose" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let arr = self.arg_or_const(args, 1, "array", 0.0, span)?;
                let chs = arr.channels();
                if chs.is_empty() {
                    let z = self.push_const(0.0, span)?;
                    return Ok(Signal::Mono(z));
                }
                if chs.len() > MAX_SELECT_INPUTS {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: TChoose input count exceeds {MAX_SELECT_INPUTS}"
                        ),
                        offset: Some(span.start),
                    });
                }
                let lo = self.push_const(0.0, span)?;
                let hi = self.push_const((chs.len() - 1) as f64, span)?;
                let which = self.push(
                    rate,
                    UgenOp::TRand {
                        lo,
                        hi,
                        trig: trig.first(),
                        exp: false,
                        integer: true,
                    },
                    span,
                )?;
                let id = self.push(
                    rate,
                    UgenOp::Select {
                        which,
                        inputs: chs,
                        crossfade: false,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "TWindex" => {
                let trig = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let weights = self.arg_or_const(args, 1, "array", 1.0, span)?;
                let w_chs = weights.channels();
                if w_chs.len() > MAX_SELECT_INPUTS {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: TWindex weight count exceeds {MAX_SELECT_INPUTS}"
                        ),
                        offset: Some(span.start),
                    });
                }
                let normalize = find_arg(args, 2, "normalize")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .is_some_and(|v| v != 0.0);
                let id = self.push(
                    rate,
                    UgenOp::TWindex {
                        trig: trig.first(),
                        weights: w_chs,
                        normalize,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "TWChoose" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let arr = self.arg_or_const(args, 1, "array", 0.0, span)?;
                let weights = self.arg_or_const(args, 2, "weights", 1.0, span)?;
                let normalize = find_arg(args, 3, "normalize")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .is_none_or(|v| v != 0.0);
                let chs = arr.channels();
                let w_chs = weights.channels();
                if chs.is_empty() {
                    let z = self.push_const(0.0, span)?;
                    return Ok(Signal::Mono(z));
                }
                if chs.len() > MAX_SELECT_INPUTS || w_chs.len() > MAX_SELECT_INPUTS {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: TWChoose input count exceeds {MAX_SELECT_INPUTS}"
                        ),
                        offset: Some(span.start),
                    });
                }
                let which = self.push(
                    rate,
                    UgenOp::TWindex {
                        trig: trig.first(),
                        weights: w_chs,
                        normalize,
                    },
                    span,
                )?;
                let id = self.push(
                    rate,
                    UgenOp::Select {
                        which,
                        inputs: chs,
                        crossfade: false,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "MulAdd" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                self.apply_mul_add(input, mul, add, span)
            }
            "Rotate2" => {
                let x = self.arg_or_const(args, 0, "x", 0.0, span)?;
                let y = self.arg_or_const(args, 1, "y", 0.0, span)?;
                let pos = self.arg_or_const(args, 2, "pos", 0.0, span)?;
                let pi = self.push_const(std::f64::consts::PI, span)?;
                let ang = self.push(rate, UgenOp::Mul(pos.first(), pi), span)?;
                let c = self.push(rate, UgenOp::Cos(ang), span)?;
                let s = self.push(rate, UgenOp::Sin(ang), span)?;
                let x0 = x.first();
                let y0 = y.first();
                let cx = self.push(rate, UgenOp::Mul(c, x0), span)?;
                let sy = self.push(rate, UgenOp::Mul(s, y0), span)?;
                let cy = self.push(rate, UgenOp::Mul(c, y0), span)?;
                let sx = self.push(rate, UgenOp::Mul(s, x0), span)?;
                let out_x = self.push(rate, UgenOp::Add(cx, sy), span)?;
                let out_y = self.push(rate, UgenOp::Sub(cy, sx), span)?;
                Ok(Signal::Multi(vec![out_x, out_y]))
            }
            "Sanitize" => self.arg_or_const(args, 0, "in", 0.0, span),
            "CheckBadValues" => {
                let z = self.push_const(0.0, span)?;
                Ok(Signal::Mono(z))
            }

            // --- Oscillators & Synthesis ---
            "SinOsc" | "FSinOsc" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let phase = self.arg_or_const(args, 1, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &phase, rate, span, |f, p| UgenOp::SinOsc {
                    freq: f,
                    phase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "SinOscFB" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let fb = self.arg_or_const(args, 1, "feedback", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &fb, rate, span, |f, feedback| {
                    UgenOp::SinOscFB { freq: f, feedback }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Saw" | "LFSaw" | "DPW4Saw" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let mul = if class == "LFSaw" {
                    self.arg_or_const(args, 2, "mul", 1.0, span)?
                } else {
                    self.arg_or_const(args, 1, "mul", 1.0, span)?
                };
                let add = if class == "LFSaw" {
                    self.arg_or_const(args, 3, "add", 0.0, span)?
                } else {
                    self.arg_or_const(args, 2, "add", 0.0, span)?
                };
                let is_lf = class == "LFSaw";
                let sig = self.map_unary_at(&freq, rate, span, |f| {
                    if is_lf {
                        UgenOp::LfSaw { freq: f }
                    } else {
                        UgenOp::Saw { freq: f }
                    }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Pulse" | "LFPulse" => {
                let is_lf = class == "LFPulse";
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let width = if is_lf {
                    self.arg_or_const(args, 2, "width", 0.5, span)?
                } else {
                    self.arg_or_const(args, 1, "width", 0.5, span)?
                };
                let mul = if is_lf {
                    self.arg_or_const(args, 3, "mul", 1.0, span)?
                } else {
                    self.arg_or_const(args, 2, "mul", 1.0, span)?
                };
                let add = if is_lf {
                    self.arg_or_const(args, 4, "add", 0.0, span)?
                } else {
                    self.arg_or_const(args, 3, "add", 0.0, span)?
                };
                let sig = self.map_binary_at(&freq, &width, rate, span, |f, w| {
                    if is_lf {
                        UgenOp::LfPulse { freq: f, width: w }
                    } else {
                        UgenOp::Pulse { freq: f, width: w }
                    }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFTri" | "DPW3Tri" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let mul_pos = if class == "DPW3Tri" { 1 } else { 2 };
                let mul = self.arg_or_const(args, mul_pos, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, mul_pos + 1, "add", 0.0, span)?;
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::LfTri { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFPar" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let iphase = self.arg_or_const(args, 1, "iphase", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &iphase, rate, span, |f, p| UgenOp::LfPar {
                    freq: f,
                    iphase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFCub" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let iphase = self.arg_or_const(args, 1, "iphase", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &iphase, rate, span, |f, p| UgenOp::LfCub {
                    freq: f,
                    iphase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "HenonN" | "HenonL" | "HenonC" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let a = self.arg_or_const(args, 1, "a", 1.4, span)?;
                let b = self.arg_or_const(args, 2, "b", 0.3, span)?;
                let x0 = self.arg_or_const(args, 3, "x0", 0.0, span)?;
                let x1 = self.arg_or_const(args, 4, "x1", 0.0, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Henon,
                        freq: freq.first(),
                        p1: a.first(),
                        p2: b.first(),
                        p3: x0.first(),
                        p4: x1.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "LorenzL" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let s = self.arg_or_const(args, 1, "s", 10.0, span)?;
                let r = self.arg_or_const(args, 2, "r", 28.0, span)?;
                let b = self.arg_or_const(args, 3, "b", 2.667, span)?;
                let h = self.arg_or_const(args, 4, "h", 0.05, span)?;
                let mul = self.arg_or_const(args, 8, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 9, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Lorenz,
                        freq: freq.first(),
                        p1: s.first(),
                        p2: r.first(),
                        p3: b.first(),
                        p4: h.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "CuspN" | "CuspL" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let a = self.arg_or_const(args, 1, "a", 1.0, span)?;
                let b = self.arg_or_const(args, 2, "b", 1.9, span)?;
                let xi = self.arg_or_const(args, 3, "xi", 0.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Cusp,
                        freq: freq.first(),
                        p1: a.first(),
                        p2: b.first(),
                        p3: xi.first(),
                        p4: zero,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "GbmanN" | "GbmanL" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let xi = self.arg_or_const(args, 1, "xi", 1.2, span)?;
                let yi = self.arg_or_const(args, 2, "yi", 2.1, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Gbman,
                        freq: freq.first(),
                        p1: xi.first(),
                        p2: yi.first(),
                        p3: zero,
                        p4: zero,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "StandardN" | "StandardL" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let k = self.arg_or_const(args, 1, "k", 1.0, span)?;
                let xi = self.arg_or_const(args, 2, "xi", 0.5, span)?;
                let yi = self.arg_or_const(args, 3, "yi", 0.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Standard,
                        freq: freq.first(),
                        p1: k.first(),
                        p2: xi.first(),
                        p3: yi.first(),
                        p4: zero,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "LFGauss" => {
                let dur = self.arg_or_const(args, 0, "duration", 1.0, span)?;
                let width = self.arg_or_const(args, 1, "width", 0.1, span)?;
                let iphase = self.arg_or_const(args, 2, "iphase", 0.0, span)?;
                let loop_flag = self.arg_or_const(args, 3, "loop", 1.0, span)?;
                let done = find_arg(args, 4, "doneAction")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0)
                    .clamp(0.0, 14.0) as u8;
                let w = width.first();
                let ip = iphase.first();
                let lf = loop_flag.first();
                self.map_unary_at(&dur, rate, span, |d| UgenOp::LfGauss {
                    duration: d,
                    width: w,
                    iphase: ip,
                    loop_flag: lf,
                    done_action: done,
                })
            }
            "LatoocarfianN" | "LatoocarfianL" | "LatoocarfianC" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let a = self.arg_or_const(args, 1, "a", 1.0, span)?;
                let b = self.arg_or_const(args, 2, "b", 3.0, span)?;
                let c = self.arg_or_const(args, 3, "c", 0.5, span)?;
                let d = self.arg_or_const(args, 4, "d", 0.5, span)?;
                let mul = self.arg_or_const(args, 7, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 8, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Latoocarfian,
                        freq: freq.first(),
                        p1: a.first(),
                        p2: b.first(),
                        p3: c.first(),
                        p4: d.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "FBSineN" | "FBSineL" | "FBSineC" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let im = self.arg_or_const(args, 1, "im", 1.0, span)?;
                let fb = self.arg_or_const(args, 2, "fb", 0.1, span)?;
                let a = self.arg_or_const(args, 3, "a", 1.1, span)?;
                let c = self.arg_or_const(args, 4, "c", 0.5, span)?;
                let mul = self.arg_or_const(args, 7, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 8, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::FbSine,
                        freq: freq.first(),
                        p1: im.first(),
                        p2: fb.first(),
                        p3: a.first(),
                        p4: c.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "QuadN" | "QuadL" | "QuadC" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let a = self.arg_or_const(args, 1, "a", 1.0, span)?;
                let b = self.arg_or_const(args, 2, "b", -1.0, span)?;
                let c = self.arg_or_const(args, 3, "c", -0.75, span)?;
                let xi = self.arg_or_const(args, 4, "xi", 0.0, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Quad,
                        freq: freq.first(),
                        p1: a.first(),
                        p2: b.first(),
                        p3: c.first(),
                        p4: xi.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "LinCongN" | "LinCongL" | "LinCongC" => {
                let freq = self.arg_or_const(args, 0, "freq", 22050.0, span)?;
                let a = self.arg_or_const(args, 1, "a", 1.1, span)?;
                let c = self.arg_or_const(args, 2, "c", 0.13, span)?;
                let m = self.arg_or_const(args, 3, "m", 1.0, span)?;
                let xi = self.arg_or_const(args, 4, "xi", 0.0, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::LinCong,
                        freq: freq.first(),
                        p1: a.first(),
                        p2: c.first(),
                        p3: m.first(),
                        p4: xi.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "Gendy1" | "Gendy2" => {
                let minfreq = self.arg_or_const(args, 4, "minfreq", 440.0, span)?;
                let maxfreq = self.arg_or_const(args, 5, "maxfreq", 660.0, span)?;
                let ampscale = self.arg_or_const(args, 6, "ampscale", 0.5, span)?;
                let durscale = self.arg_or_const(args, 7, "durscale", 0.5, span)?;
                let mul_pos = if class == "Gendy2" { 12 } else { 10 };
                let mul = self.arg_or_const(args, mul_pos, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, mul_pos + 1, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Gendy1,
                        freq: minfreq.first(),
                        p1: maxfreq.first(),
                        p2: ampscale.first(),
                        p3: durscale.first(),
                        p4: minfreq.first(),
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "Gendy3" => {
                let freq = self.arg_or_const(args, 4, "freq", 440.0, span)?;
                let ampscale = self.arg_or_const(args, 5, "ampscale", 0.5, span)?;
                let durscale = self.arg_or_const(args, 6, "durscale", 0.5, span)?;
                let mul = self.arg_or_const(args, 9, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 10, "add", 0.0, span)?;
                let f = freq.first();
                let id = self.push(
                    rate,
                    UgenOp::Chaos {
                        kind: ChaosKind::Gendy1,
                        freq: f,
                        p1: f,
                        p2: ampscale.first(),
                        p3: durscale.first(),
                        p4: f,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "VarSaw" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let width = self.arg_or_const(args, 2, "width", 0.5, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &width, rate, span, |f, w| UgenOp::VarSaw {
                    freq: f,
                    width: w,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "SyncSaw" => {
                let sync_freq = self.arg_or_const(args, 0, "syncFreq", 440.0, span)?;
                let saw_freq = self.arg_or_const(args, 1, "sawFreq", 440.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&sync_freq, &saw_freq, rate, span, |s, f| {
                    UgenOp::SyncSaw {
                        sync_freq: s,
                        saw_freq: f,
                    }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Blip" => {
                let freq = self.arg_or_const(args, 0, "freq", 440.0, span)?;
                let numharm = self.arg_or_const(args, 1, "numharm", 200.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig =
                    self.map_binary_at(&freq, &numharm, rate, span, |f, nh| UgenOp::Blip {
                        freq: f,
                        numharm: nh,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "PMOsc" => {
                let carfreq = self.arg_or_const(args, 0, "carfreq", 440.0, span)?;
                let modfreq = self.arg_or_const(args, 1, "modfreq", 220.0, span)?;
                let pmindex = self.arg_or_const(args, 2, "pmindex", 1.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let idx_id = pmindex.first();
                let sig =
                    self.map_binary_at(&carfreq, &modfreq, rate, span, |cf, mf| UgenOp::PmOsc {
                        carfreq: cf,
                        modfreq: mf,
                        pmindex: idx_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Formant" => {
                let fundfreq = self.arg_or_const(args, 0, "fundfreq", 440.0, span)?;
                let formfreq = self.arg_or_const(args, 1, "formfreq", 1760.0, span)?;
                let bwfreq = self.arg_or_const(args, 2, "bwfreq", 880.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let bw_id = bwfreq.first();
                let sig = self.map_binary_at(&fundfreq, &formfreq, rate, span, |f0, ff| {
                    UgenOp::Formant {
                        fundfreq: f0,
                        formfreq: ff,
                        bwfreq: bw_id,
                    }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Pluck" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 1.0, span)?;
                let maxdelay = find_arg(args, 2, "maxdelaytime")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.2);
                let delay = self.arg_or_const(args, 3, "delaytime", 0.01, span)?;
                let decay = self.arg_or_const(args, 4, "decaytime", 1.0, span)?;
                let coef = self.arg_or_const(args, 5, "coef", 0.5, span)?;
                let mul = self.arg_or_const(args, 6, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 7, "add", 0.0, span)?;
                let tr = trig.first();
                let dec = decay.first();
                let cf = coef.first();
                let sig = self.map_binary_at(&input, &delay, rate, span, |i, d| UgenOp::Pluck {
                    input: i,
                    trig: tr,
                    maxdelay,
                    delay: d,
                    decay: dec,
                    coef: cf,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Osc" | "OscN" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let phase = self.arg_or_const(args, 2, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let b = bufnum.first();
                let p = phase.first();
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::Osc {
                    bufnum: b,
                    freq: f,
                    phase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "COsc" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let beats = self.arg_or_const(args, 2, "beats", 0.5, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let b = bufnum.first();
                let zero = self.push_const(0.0, span)?;
                let half = self.push_const(0.5, span)?;
                let hb = self.push(Rate::Control, UgenOp::Mul(beats.first(), half), span)?;
                let mut chs = Vec::new();
                for f in freq.channels() {
                    let f1 = self.push(rate, UgenOp::Add(f, hb), span)?;
                    let f2 = self.push(rate, UgenOp::Sub(f, hb), span)?;
                    let o1 = self.push(
                        rate,
                        UgenOp::Osc {
                            bufnum: b,
                            freq: f1,
                            phase: zero,
                        },
                        span,
                    )?;
                    let o2 = self.push(
                        rate,
                        UgenOp::Osc {
                            bufnum: b,
                            freq: f2,
                            phase: zero,
                        },
                        span,
                    )?;
                    let sum = self.push(rate, UgenOp::Add(o1, o2), span)?;
                    chs.push(self.push(rate, UgenOp::Mul(sum, half), span)?);
                }
                let sig = if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                };
                self.apply_mul_add(sig, mul, add, span)
            }
            "VOsc3" => {
                let bufpos = self.arg_or_const(args, 0, "bufpos", 0.0, span)?;
                let f1 = self.arg_or_const(args, 1, "freq1", 110.0, span)?;
                let f2 = self.arg_or_const(args, 2, "freq2", 220.0, span)?;
                let f3 = self.arg_or_const(args, 3, "freq3", 440.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let bp = bufpos.first();
                let zero = self.push_const(0.0, span)?;
                let third = self.push_const(1.0 / 3.0, span)?;
                let o1 = self.push(
                    rate,
                    UgenOp::VOsc {
                        bufpos: bp,
                        freq: f1.first(),
                        phase: zero,
                    },
                    span,
                )?;
                let o2 = self.push(
                    rate,
                    UgenOp::VOsc {
                        bufpos: bp,
                        freq: f2.first(),
                        phase: zero,
                    },
                    span,
                )?;
                let o3 = self.push(
                    rate,
                    UgenOp::VOsc {
                        bufpos: bp,
                        freq: f3.first(),
                        phase: zero,
                    },
                    span,
                )?;
                let s12 = self.push(rate, UgenOp::Add(o1, o2), span)?;
                let s123 = self.push(rate, UgenOp::Add(s12, o3), span)?;
                let out = self.push(rate, UgenOp::Mul(s123, third), span)?;
                self.apply_mul_add(Signal::Mono(out), mul, add, span)
            }
            "VOsc" => {
                let bufpos = self.arg_or_const(args, 0, "bufpos", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let phase = self.arg_or_const(args, 2, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let bp = bufpos.first();
                let p = phase.first();
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::VOsc {
                    bufpos: bp,
                    freq: f,
                    phase: p,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Shaper" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let b = bufnum.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Shaper {
                    bufnum: b,
                    input: i,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "T2K" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                // Runs at audio rate internally to latch any single-sample trigger into the control block.
                self.map_unary_at(&input, Rate::Audio, span, |i| UgenOp::T2K { input: i })
            }
            "T2A" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                self.map_unary_at(&input, Rate::Audio, span, |i| UgenOp::T2A { input: i })
            }
            "K2A" | "A2K" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let target_rate = if class == "K2A" {
                    Rate::Audio
                } else {
                    Rate::Control
                };
                let zero = self.push_const(0.0, span)?;
                self.map_unary_at(&input, target_rate, span, |i| UgenOp::Add(i, zero))
            }
            "Klang" | "DynKlang" => {
                // `Klang.ar(`[[freqs], [amps], [phases]], freqscale, freqoffset)`
                let (freqs, amps, phases) = args
                    .first()
                    .map(|a| self.extract_dynamic_bank_spec(&a.value, span))
                    .transpose()?
                    .unwrap_or_default();
                let freq_scale = self.arg_or_const(args, 1, "freqscale", 1.0, span)?;
                let freq_offset = self.arg_or_const(args, 2, "freqoffset", 0.0, span)?;
                let fs = freq_scale.first();
                let fo = freq_offset.first();
                let mut acc: Option<usize> = None;
                for (i, f0) in freqs.iter().copied().enumerate() {
                    let scaled = self.push(rate, UgenOp::Mul(f0, fs), span)?;
                    let f = self.push(rate, UgenOp::Add(scaled, fo), span)?;
                    let p = if let Some(&p_id) = phases.get(i) {
                        p_id
                    } else {
                        self.push_const(0.0, span)?
                    };
                    let osc = self.push(rate, UgenOp::SinOsc { freq: f, phase: p }, span)?;
                    let term = if let Some(&a_id) = amps.get(i) {
                        self.push(rate, UgenOp::Mul(osc, a_id), span)?
                    } else {
                        osc
                    };
                    acc = Some(match acc {
                        Some(prev) => self.push(rate, UgenOp::Add(prev, term), span)?,
                        None => term,
                    });
                }
                let out = match acc {
                    Some(id) => id,
                    None => self.push_const(0.0, span)?,
                };
                Ok(Signal::Mono(out))
            }
            _ => self.eval_ugen_ctor_mid(class, rate, args, span),
        }
    }
}
