use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn apply_env_dyn_range(
        &mut self,
        sig: Signal,
        dyn_range: Option<(Signal, Signal, bool)>,
        rate: Rate,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        let Some((lo, hi, is_exp)) = dyn_range else {
            return Ok(sig);
        };
        let zero = self.push_const(0.0, span)?;
        let one = self.push_const(1.0, span)?;
        let id = if is_exp {
            self.push(
                rate,
                UgenOp::LinExp {
                    input: sig.first(),
                    srclo: zero,
                    srchi: one,
                    dstlo: lo.first(),
                    dsthi: hi.first(),
                },
                span,
            )?
        } else {
            self.push(
                rate,
                UgenOp::LinLin {
                    input: sig.first(),
                    srclo: zero,
                    srchi: one,
                    dstlo: lo.first(),
                    dsthi: hi.first(),
                },
                span,
            )?
        };
        Ok(Signal::Mono(id))
    }

    pub(super) fn eval_optional_signal(
        &mut self,
        expr: &Expr,
    ) -> Result<Option<usize>, Diagnostic> {
        if matches!(expr.kind, ExprKind::Nil) {
            return Ok(None);
        }
        let val = self.eval_val(expr)?;
        if matches!(val, GraphVal::Nil) {
            return Ok(None);
        }
        val.into_signal()
            .map(|s| Some(s.first()))
            .ok_or_else(|| Diagnostic {
                message: "supercollider: expected signal expression inside UGen graph".to_owned(),
                offset: Some(expr.span.start),
            })
    }

    pub(super) fn emit_env_method_gen(
        &mut self,
        ev: EnvVal,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        let done_action = clamp_count(
            find_arg(args, 0, "doneAction")
                .and_then(|e| self.eval_const_num_in_graph(e))
                .unwrap_or(0.0),
            0,
            14,
            0,
        ) as u8;
        let gate = match find_arg(args, 1, "gate") {
            Some(e) => self.eval_optional_signal(e)?,
            None => None,
        };
        let rate = if method == "ar" {
            Rate::Audio
        } else {
            Rate::Control
        };
        let time_scale = match find_arg(args, 2, "timeScale") {
            Some(e) => self.eval_optional_signal(e)?,
            None => None,
        };
        let level_scale = self.arg_or_const(args, 3, "levelScale", 1.0, span)?;
        let level_bias = self.arg_or_const(args, 4, "levelBias", 0.0, span)?;
        let id = self.push(
            rate,
            UgenOp::EnvGen {
                shape: ev.shape,
                gate,
                time_scale,
                done_action,
            },
            span,
        )?;
        let ranged = self.apply_env_dyn_range(Signal::Mono(id), ev.dyn_range, rate, span)?;
        self.apply_mul_add(ranged, level_scale, level_bias, span)
    }

    pub(super) fn eval_env_param_in_graph(&mut self, expr: &Expr) -> EnvParam {
        if matches!(expr.kind, ExprKind::Nil) {
            return EnvParam::Const(0.0);
        }
        if let Some(n) = eval_literal_num(expr) {
            return EnvParam::Const(n);
        }
        let Ok(val) = self.eval_val(expr) else {
            return EnvParam::Const(0.0);
        };
        let Some(sig) = val.into_signal() else {
            return EnvParam::Const(0.0);
        };
        let id = sig.first();
        match self.graph.nodes.get(id).map(|n| &n.op) {
            Some(UgenOp::Const(v)) => EnvParam::Const(*v),
            _ => EnvParam::Node(id),
        }
    }

    pub(super) fn extract_env_param_array(&mut self, expr: &Expr) -> Vec<EnvParam> {
        if matches!(expr.kind, ExprKind::Nil) {
            return Vec::new();
        }
        if let ExprKind::Array(items) = &expr.kind {
            return items
                .iter()
                .take(MAX_ENV_SEGMENTS + 1)
                .map(|e| self.eval_env_param_in_graph(e))
                .collect();
        }
        match self.eval_val(expr) {
            Ok(GraphVal::List(items)) => items
                .into_iter()
                .take(MAX_ENV_SEGMENTS + 1)
                .map(|v| {
                    if let Some(n) = self.try_const_num_val(&v) {
                        EnvParam::Const(n)
                    } else if let Some(sig) = v.into_signal() {
                        EnvParam::Node(sig.first())
                    } else {
                        EnvParam::Const(0.0)
                    }
                })
                .collect(),
            Ok(GraphVal::Sig(sig)) => sig
                .channels()
                .into_iter()
                .take(MAX_ENV_SEGMENTS + 1)
                .map(|id| match self.const_val(id) {
                    Some(v) => EnvParam::Const(v),
                    None => EnvParam::Node(id),
                })
                .collect(),
            _ => vec![EnvParam::Const(0.0)],
        }
    }

    pub(super) fn env_param_add(&mut self, a: EnvParam, b: EnvParam, span: Span) -> EnvParam {
        match (a, b) {
            (EnvParam::Const(x), EnvParam::Const(y)) => EnvParam::Const(x + y),
            (x, EnvParam::Const(0.0)) => x,
            (EnvParam::Const(0.0), y) => y,
            _ => {
                let lhs = self.env_param_to_node(a, span);
                let rhs = self.env_param_to_node(b, span);
                self.push(Rate::Control, UgenOp::Add(lhs, rhs), span)
                    .map_or(EnvParam::Const(0.0), EnvParam::Node)
            }
        }
    }

    pub(super) fn env_param_mul(&mut self, a: EnvParam, b: EnvParam, span: Span) -> EnvParam {
        match (a, b) {
            (EnvParam::Const(x), EnvParam::Const(y)) => EnvParam::Const(x * y),
            (x, EnvParam::Const(1.0)) => x,
            (EnvParam::Const(1.0), y) => y,
            _ => {
                let lhs = self.env_param_to_node(a, span);
                let rhs = self.env_param_to_node(b, span);
                self.push(Rate::Control, UgenOp::Mul(lhs, rhs), span)
                    .map_or(EnvParam::Const(0.0), EnvParam::Node)
            }
        }
    }

    pub(super) fn env_param_to_node(&mut self, p: EnvParam, span: Span) -> usize {
        match p {
            EnvParam::Node(id) => id,
            EnvParam::Const(v) => self.push_const(v, span).unwrap_or(0),
        }
    }

    pub(super) fn parse_env_segments_args(&mut self, args: &[Arg]) -> EnvShape {
        let mut levels = find_arg(args, 0, "levels")
            .map(|e| self.extract_env_param_array(e))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                vec![
                    EnvParam::Const(0.0),
                    EnvParam::Const(1.0),
                    EnvParam::Const(0.0),
                ]
            });
        levels.truncate(MAX_ENV_SEGMENTS + 1);
        let raw_times = find_arg(args, 1, "times")
            .map(|e| self.extract_env_param_array(e))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec![EnvParam::Const(1.0), EnvParam::Const(1.0)]);
        let seg_count = levels.len().saturating_sub(1).min(MAX_ENV_SEGMENTS);
        let times = wrap_extend_env_param(&raw_times, seg_count);
        let curves = find_arg(args, 2, "curve")
            .or_else(|| find_arg(args, 2, "curves"))
            .map(|e| self.extract_env_curves(e))
            .unwrap_or_default();
        let release_node = find_arg(args, 3, "releaseNode")
            .and_then(|e| self.eval_const_num_in_graph(e))
            .and_then(|n| {
                (n.is_finite() && n >= 0.0).then_some((n.round() as usize).min(seg_count))
            });
        let loop_node = find_arg(args, 4, "loopNode")
            .and_then(|e| self.eval_const_num_in_graph(e))
            .and_then(|n| {
                (n.is_finite() && n >= 0.0).then_some((n.round() as usize).min(seg_count))
            });
        build_segments_shape(levels, times, curves, release_node, loop_node)
    }

    pub(super) fn parse_env_shape_in_graph(&mut self, expr: &Expr) -> Result<EnvShape, Diagnostic> {
        if let ExprKind::Call { callee, args } = &expr.kind
            && ident_name(callee) == Some("Env")
        {
            return Ok(self.parse_env_segments_args(args));
        }

        let ExprKind::MethodCall {
            receiver,
            method,
            args,
        } = &expr.kind
        else {
            return Ok(EnvShape::Perc {
                attack: 0.01,
                release: 0.5,
                level: 1.0,
                curve: EnvCurve::Numeric(-4.0),
            });
        };
        if ident_name(receiver) != Some("Env") {
            return Err(Diagnostic {
                message: "supercollider: EnvGen expects an Env.* specification".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        let span = expr.span;
        let num = |this: &mut Self, pos: usize, name: &str, default: f64| {
            find_arg(args, pos, name)
                .and_then(|e| this.eval_const_num_in_graph(e))
                .unwrap_or(default)
        };
        let param = |this: &mut Self, pos: usize, name: &str, default: f64| {
            find_arg(args, pos, name)
                .map(|e| this.eval_env_param_in_graph(e))
                .unwrap_or(EnvParam::Const(default))
        };
        match method.as_str() {
            "new" => Ok(self.parse_env_segments_args(args)),
            "newClear" => {
                let num_segs = clamp_count(num(self, 0, "numSegments", 8.0), 1, 64, 8);
                Ok(EnvShape::Segments {
                    levels: vec![0.0; num_segs + 1],
                    times: vec![1.0; num_segs],
                    curves: vec![EnvCurve::Linear; num_segs],
                    release_node: None,
                    loop_node: None,
                })
            }
            "perc" => {
                let attack = param(self, 0, "attackTime", 0.01);
                let release = param(self, 1, "releaseTime", 1.0);
                let level = param(self, 2, "level", 1.0);
                let curve = find_arg(args, 3, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Numeric(-4.0));
                if let (EnvParam::Const(a), EnvParam::Const(r), EnvParam::Const(l)) =
                    (attack, release, level)
                {
                    Ok(EnvShape::Perc {
                        attack: a,
                        release: r,
                        level: l,
                        curve,
                    })
                } else {
                    Ok(EnvShape::DynamicSegments {
                        levels: vec![EnvParam::Const(0.0), level, EnvParam::Const(0.0)],
                        times: vec![attack, release],
                        curves: vec![curve, curve],
                        release_node: None,
                        loop_node: None,
                    })
                }
            }
            "adsr" => {
                let attack = param(self, 0, "attackTime", 0.01);
                let decay = param(self, 1, "decayTime", 0.3);
                let sustain = param(self, 2, "sustainLevel", 0.5);
                let release = param(self, 3, "releaseTime", 1.0);
                let peak = param(self, 4, "peakLevel", 1.0);
                let bias = param(self, 6, "bias", 0.0);
                let curve = find_arg(args, 5, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Numeric(-4.0));
                if let (
                    EnvParam::Const(a),
                    EnvParam::Const(d),
                    EnvParam::Const(s),
                    EnvParam::Const(r),
                    EnvParam::Const(p),
                    EnvParam::Const(b),
                ) = (attack, decay, sustain, release, peak, bias)
                {
                    Ok(EnvShape::Adsr {
                        attack: a,
                        decay: d,
                        sustain: s,
                        release: r,
                        peak: p,
                        curve,
                        bias: b,
                    })
                } else {
                    let l_peak = self.env_param_add(peak, bias, span);
                    let p_mul_s = self.env_param_mul(peak, sustain, span);
                    let l_sus = self.env_param_add(p_mul_s, bias, span);
                    Ok(EnvShape::DynamicSegments {
                        levels: vec![bias, l_peak, l_sus, bias],
                        times: vec![attack, decay, release],
                        curves: vec![curve, curve, curve],
                        release_node: Some(2),
                        loop_node: None,
                    })
                }
            }
            "dadsr" => {
                let delay = param(self, 0, "delayTime", 0.1);
                let attack = param(self, 1, "attackTime", 0.01);
                let decay = param(self, 2, "decayTime", 0.3);
                let sustain = param(self, 3, "sustainLevel", 0.5);
                let release = param(self, 4, "releaseTime", 1.0);
                let peak = param(self, 5, "peakLevel", 1.0);
                let bias = param(self, 7, "bias", 0.0);
                let curve = find_arg(args, 6, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Numeric(-4.0));
                let l_peak = self.env_param_add(peak, bias, span);
                let p_mul_s = self.env_param_mul(peak, sustain, span);
                let l_sus = self.env_param_add(p_mul_s, bias, span);
                Ok(build_segments_shape(
                    vec![bias, bias, l_peak, l_sus, bias],
                    vec![delay, attack, decay, release],
                    vec![curve, curve, curve, curve],
                    Some(3),
                    None,
                ))
            }
            "asr" => {
                let attack = param(self, 0, "attackTime", 0.01);
                let sustain = param(self, 1, "sustainLevel", 1.0);
                let release = param(self, 2, "releaseTime", 1.0);
                let curve = find_arg(args, 3, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Numeric(-4.0));
                if let (EnvParam::Const(a), EnvParam::Const(s), EnvParam::Const(r)) =
                    (attack, sustain, release)
                {
                    Ok(EnvShape::Asr {
                        attack: a,
                        sustain: s,
                        release: r,
                        curve,
                    })
                } else {
                    Ok(EnvShape::DynamicSegments {
                        levels: vec![EnvParam::Const(0.0), sustain, EnvParam::Const(0.0)],
                        times: vec![attack, release],
                        curves: vec![curve, curve],
                        release_node: Some(1),
                        loop_node: None,
                    })
                }
            }
            "linen" => {
                let attack = param(self, 0, "attackTime", 0.01);
                let sustain = param(self, 1, "sustainTime", 1.0);
                let release = param(self, 2, "releaseTime", 1.0);
                let level = param(self, 3, "level", 1.0);
                let curve = find_arg(args, 4, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Linear);
                if let (
                    EnvParam::Const(a),
                    EnvParam::Const(s),
                    EnvParam::Const(r),
                    EnvParam::Const(l),
                ) = (attack, sustain, release, level)
                {
                    Ok(EnvShape::Linen {
                        attack: a,
                        sustain: s,
                        release: r,
                        level: l,
                        curve,
                    })
                } else {
                    Ok(EnvShape::DynamicSegments {
                        levels: vec![EnvParam::Const(0.0), level, level, EnvParam::Const(0.0)],
                        times: vec![attack, sustain, release],
                        curves: vec![curve, curve, curve],
                        release_node: None,
                        loop_node: None,
                    })
                }
            }
            "cutoff" => {
                let release = param(self, 0, "releaseTime", 0.1);
                let level = param(self, 1, "level", 1.0);
                let curve = find_arg(args, 2, "curve")
                    .map(|e| self.parse_env_curve(e))
                    .unwrap_or(EnvCurve::Linear);
                let release_level = if matches!(curve, EnvCurve::Exponential) {
                    10.0_f64.powf(-100.0 / 20.0)
                } else {
                    0.0
                };
                Ok(build_segments_shape(
                    vec![level, EnvParam::Const(release_level)],
                    vec![release],
                    vec![curve],
                    Some(0),
                    None,
                ))
            }
            "triangle" | "sine" => {
                let dur = param(self, 0, "dur", 1.0);
                let level = param(self, 1, "level", 1.0);
                let half_dur = self.env_param_mul(dur, EnvParam::Const(0.5), span);
                let curves = if method == "sine" {
                    vec![EnvCurve::Sine, EnvCurve::Sine]
                } else {
                    vec![EnvCurve::Linear, EnvCurve::Linear]
                };
                Ok(build_segments_shape(
                    vec![EnvParam::Const(0.0), level, EnvParam::Const(0.0)],
                    vec![half_dur, half_dur],
                    curves,
                    None,
                    None,
                ))
            }
            "step" => {
                let mut raw_levels = find_arg(args, 0, "levels")
                    .map(|e| self.extract_const_array(e))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![0.0, 1.0]);
                raw_levels.truncate(MAX_ENV_SEGMENTS);
                let raw_times = find_arg(args, 1, "times")
                    .map(|e| self.extract_const_array(e))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![1.0; raw_levels.len()]);
                let mut levels = Vec::with_capacity(raw_levels.len() + 1);
                levels.push(raw_levels[0]);
                levels.extend_from_slice(&raw_levels);
                let seg_count = raw_levels.len();
                let times = wrap_extend_f64(&raw_times, seg_count);
                let release_node = find_arg(args, 2, "releaseNode")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .and_then(|n| {
                        (n.is_finite() && n >= 0.0).then_some((n.round() as usize).min(seg_count))
                    });
                let loop_node = find_arg(args, 3, "loopNode")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .and_then(|n| {
                        (n.is_finite() && n >= 0.0).then_some((n.round() as usize).min(seg_count))
                    });
                Ok(EnvShape::Segments {
                    levels,
                    times,
                    curves: vec![EnvCurve::Step],
                    release_node,
                    loop_node,
                })
            }
            "xyc" | "pairs" => {
                let default_curve = if method == "pairs" {
                    find_arg(args, 1, "curve")
                        .map(|e| self.parse_env_curve(e))
                        .unwrap_or(EnvCurve::Linear)
                } else {
                    EnvCurve::Linear
                };
                let mut points: Vec<(f64, f64, EnvCurve)> = Vec::new();
                if let Some(arr_expr) = args.first().map(|a| &a.value)
                    && let ExprKind::Array(items) = &arr_expr.kind
                {
                    for item in items.iter().take(MAX_ENV_SEGMENTS + 1) {
                        if let ExprKind::Array(tup) = &item.kind {
                            let x = tup
                                .first()
                                .and_then(|e| self.eval_const_num_in_graph(e))
                                .unwrap_or(0.0);
                            let y = tup
                                .get(1)
                                .and_then(|e| self.eval_const_num_in_graph(e))
                                .unwrap_or(0.0);
                            let c = tup
                                .get(2)
                                .map(|e| self.parse_env_curve(e))
                                .unwrap_or(default_curve);
                            points.push((x, y, c));
                        }
                    }
                }
                if points.len() < 2 {
                    return Ok(EnvShape::Segments {
                        levels: vec![0.0, 1.0, 0.0],
                        times: vec![0.1, 0.5],
                        curves: vec![default_curve],
                        release_node: None,
                        loop_node: None,
                    });
                }
                points.sort_by(|a, b| a.0.total_cmp(&b.0));
                let levels: Vec<f64> = points.iter().map(|p| p.1).collect();
                let times: Vec<f64> = points
                    .windows(2)
                    .map(|w| (w[1].0 - w[0].0).max(0.0))
                    .collect();
                let curves: Vec<EnvCurve> =
                    points[..points.len() - 1].iter().map(|p| p.2).collect();
                Ok(EnvShape::Segments {
                    levels,
                    times,
                    curves,
                    release_node: None,
                    loop_node: None,
                })
            }
            "circle" => {
                let mut raw_levels = find_arg(args, 0, "levels")
                    .map(|e| self.extract_const_array(e))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![0.0, 1.0, 0.0]);
                raw_levels.truncate(MAX_ENV_SEGMENTS);
                let raw_times = find_arg(args, 1, "times")
                    .map(|e| self.extract_const_array(e))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![0.1]);
                let raw_curves = find_arg(args, 2, "curve")
                    .map(|e| self.extract_env_curves(e))
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| vec![EnvCurve::Linear]);
                let n = raw_levels.len();
                let mut levels = Vec::with_capacity(n + 1);
                levels.extend_from_slice(&raw_levels);
                levels.push(raw_levels[0]);
                let times = wrap_extend_f64(&raw_times, n);
                let curves = (0..n).map(|i| raw_curves[i % raw_curves.len()]).collect();
                Ok(EnvShape::Segments {
                    levels,
                    times,
                    curves,
                    release_node: Some(n),
                    loop_node: Some(0),
                })
            }
            _ => Ok(EnvShape::Perc {
                attack: 0.01,
                release: 0.5,
                level: 1.0,
                curve: EnvCurve::Numeric(-4.0),
            }),
        }
    }

    pub(super) fn parse_env_curve(&mut self, expr: &Expr) -> EnvCurve {
        match &expr.kind {
            ExprKind::Symbol(s) | ExprKind::String(s) => match s.as_str() {
                "lin" | "linear" => EnvCurve::Linear,
                "exp" | "exponential" => EnvCurve::Exponential,
                "sin" | "sine" => EnvCurve::Sine,
                "wel" | "welch" => EnvCurve::Welch,
                "step" => EnvCurve::Step,
                "sqr" | "squared" => EnvCurve::Squared,
                "cub" | "cubed" => EnvCurve::Cubed,
                "hold" => EnvCurve::Hold,
                _ => EnvCurve::Linear,
            },
            _ => self
                .eval_const_num_in_graph(expr)
                .map_or(EnvCurve::Linear, EnvCurve::Numeric),
        }
    }

    pub(super) fn extract_env_curves(&mut self, expr: &Expr) -> Vec<EnvCurve> {
        if let ExprKind::Array(items) = &expr.kind {
            items.iter().map(|e| self.parse_env_curve(e)).collect()
        } else {
            vec![self.parse_env_curve(expr)]
        }
    }
}

pub(super) fn wrap_extend_f64(src: &[f64], target: usize) -> Vec<f64> {
    if target == 0 || src.is_empty() {
        return Vec::new();
    }
    (0..target).map(|i| src[i % src.len()]).collect()
}

pub(super) struct EnvSegments {
    levels: Vec<f64>,
    times: Vec<f64>,
    curves: Vec<EnvCurve>,
    release_node: Option<usize>,
    loop_node: Option<usize>,
}

pub(super) fn env_shape_to_segments(shape: EnvShape) -> EnvSegments {
    match shape {
        EnvShape::Perc {
            attack,
            release,
            level,
            curve,
        } => EnvSegments {
            levels: vec![0.0, level, 0.0],
            times: vec![attack, release],
            curves: vec![curve, curve],
            release_node: None,
            loop_node: None,
        },
        EnvShape::Adsr {
            attack,
            decay,
            sustain,
            release,
            peak,
            curve,
            bias,
        } => EnvSegments {
            levels: vec![bias, peak + bias, peak * sustain + bias, bias],
            times: vec![attack, decay, release],
            curves: vec![curve, curve, curve],
            release_node: Some(2),
            loop_node: None,
        },
        EnvShape::Asr {
            attack,
            sustain,
            release,
            curve,
        } => EnvSegments {
            levels: vec![0.0, sustain, 0.0],
            times: vec![attack, release],
            curves: vec![curve, curve],
            release_node: Some(1),
            loop_node: None,
        },
        EnvShape::Linen {
            attack,
            sustain,
            release,
            level,
            curve,
        } => EnvSegments {
            levels: vec![0.0, level, level, 0.0],
            times: vec![attack, sustain, release],
            curves: vec![curve, curve, curve],
            release_node: None,
            loop_node: None,
        },
        EnvShape::Segments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        } => EnvSegments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        },
        EnvShape::DynamicSegments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        } => EnvSegments {
            levels: levels
                .into_iter()
                .map(|p| p.as_const().unwrap_or(0.0))
                .collect(),
            times: times
                .into_iter()
                .map(|p| p.as_const().unwrap_or(0.1))
                .collect(),
            curves,
            release_node,
            loop_node,
        },
    }
}

pub(super) fn wrap_extend_env_param(items: &[EnvParam], len: usize) -> Vec<EnvParam> {
    if len == 0 {
        return Vec::new();
    }
    if items.is_empty() {
        return vec![EnvParam::Const(1.0); len];
    }
    (0..len).map(|i| items[i % items.len()]).collect()
}

pub(super) fn build_segments_shape(
    levels: Vec<EnvParam>,
    times: Vec<EnvParam>,
    curves: Vec<EnvCurve>,
    release_node: Option<usize>,
    loop_node: Option<usize>,
) -> EnvShape {
    let all_const = levels.iter().all(|p| p.as_const().is_some())
        && times.iter().all(|p| p.as_const().is_some());
    let shape = if all_const {
        EnvShape::Segments {
            levels: levels
                .into_iter()
                .map(|p| p.as_const().unwrap_or(0.0))
                .collect(),
            times: times
                .into_iter()
                .map(|p| p.as_const().unwrap_or(1.0))
                .collect(),
            curves,
            release_node,
            loop_node,
        }
    } else {
        EnvShape::DynamicSegments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        }
    };
    shape.clamp_segments()
}

pub(super) fn env_has_dynamic_levels(shape: &EnvShape) -> bool {
    matches!(
        shape,
        EnvShape::DynamicSegments { levels, .. } if levels.iter().any(|p| p.as_const().is_none())
    )
}

pub(super) fn rescale_env_shape(shape: EnvShape, lo: f64, hi: f64, exp: bool) -> EnvShape {
    if let EnvShape::DynamicSegments {
        mut levels,
        times,
        curves,
        release_node,
        loop_node,
    } = shape
    {
        if !levels.is_empty() && levels.iter().all(|p| p.as_const().is_some()) {
            let min_v = levels
                .iter()
                .filter_map(|p| p.as_const())
                .fold(f64::INFINITY, f64::min);
            let max_v = levels
                .iter()
                .filter_map(|p| p.as_const())
                .fold(f64::NEG_INFINITY, f64::max);
            let span = max_v - min_v;
            for l in &mut levels {
                if let EnvParam::Const(v) = l {
                    let norm = if span.abs() > 1e-12 {
                        (*v - min_v) / span
                    } else {
                        0.0
                    };
                    *v = if exp && lo > 0.0 && hi > 0.0 {
                        lo * libm::pow(hi / lo, norm)
                    } else {
                        lo + (hi - lo) * norm
                    };
                }
            }
        }
        return EnvShape::DynamicSegments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        };
    }
    let EnvSegments {
        mut levels,
        times,
        curves,
        release_node,
        loop_node,
    } = env_shape_to_segments(shape);
    if levels.is_empty() {
        return EnvShape::Segments {
            levels,
            times,
            curves,
            release_node,
            loop_node,
        };
    }
    let min_v = levels.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = levels.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = max_v - min_v;
    for l in &mut levels {
        let norm = if span.abs() > 1e-12 {
            (*l - min_v) / span
        } else {
            0.0
        };
        *l = if exp && lo > 0.0 && hi > 0.0 {
            lo * libm::pow(hi / lo, norm)
        } else {
            lo + (hi - lo) * norm
        };
    }
    EnvShape::Segments {
        levels,
        times,
        curves,
        release_node,
        loop_node,
    }
}

pub(super) fn delay_env_shape(shape: EnvShape, delay: f64) -> EnvShape {
    let delay = if delay.is_finite() {
        delay.max(0.0)
    } else {
        0.0
    };
    if shape.segment_count() >= MAX_ENV_SEGMENTS {
        return shape.clamp_segments();
    }
    if let EnvShape::DynamicSegments {
        levels,
        times,
        curves,
        release_node,
        loop_node,
    } = shape
    {
        let seg_count = levels.len().saturating_sub(1);
        let first = levels.first().copied().unwrap_or(EnvParam::Const(0.0));
        let mut new_levels = Vec::with_capacity(levels.len() + 1);
        new_levels.push(first);
        new_levels.extend(levels);
        let mut new_times = Vec::with_capacity(seg_count + 1);
        new_times.push(EnvParam::Const(delay));
        new_times.extend(wrap_extend_env_param(&times, seg_count));
        let mut new_curves = Vec::with_capacity(seg_count + 1);
        new_curves.push(EnvCurve::Linear);
        for i in 0..seg_count {
            new_curves.push(if curves.is_empty() {
                EnvCurve::Linear
            } else {
                curves[i % curves.len()]
            });
        }
        return EnvShape::DynamicSegments {
            levels: new_levels,
            times: new_times,
            curves: new_curves,
            release_node: release_node.map(|n| n.min(seg_count).saturating_add(1)),
            loop_node: loop_node.map(|n| n.min(seg_count).saturating_add(1)),
        };
    }
    let EnvSegments {
        levels,
        times,
        curves,
        release_node,
        loop_node,
    } = env_shape_to_segments(shape);
    let seg_count = levels.len().saturating_sub(1);
    let first = levels.first().copied().unwrap_or(0.0);
    let mut new_levels = Vec::with_capacity(levels.len() + 1);
    new_levels.push(first);
    new_levels.extend(levels);
    let mut new_times = Vec::with_capacity(seg_count + 1);
    new_times.push(delay);
    new_times.extend(wrap_extend_f64(&times, seg_count));
    let mut new_curves = Vec::with_capacity(seg_count + 1);
    new_curves.push(EnvCurve::Linear);
    for i in 0..seg_count {
        new_curves.push(if curves.is_empty() {
            EnvCurve::Linear
        } else {
            curves[i % curves.len()]
        });
    }
    EnvShape::Segments {
        levels: new_levels,
        times: new_times,
        curves: new_curves,
        release_node: release_node.map(|n| n.min(seg_count).saturating_add(1)),
        loop_node: loop_node.map(|n| n.min(seg_count).saturating_add(1)),
    }
}

pub(super) fn circle_env_shape(shape: EnvShape, time_wrap: f64, curve_wrap: EnvCurve) -> EnvShape {
    let tw = if time_wrap.is_finite() {
        time_wrap.max(1e-5)
    } else {
        1e-5
    };
    if shape.segment_count() >= MAX_ENV_SEGMENTS {
        return shape.clamp_segments();
    }
    if let EnvShape::DynamicSegments {
        mut levels,
        mut times,
        mut curves,
        release_node,
        ..
    } = shape
    {
        if levels.is_empty() {
            return EnvShape::Segments {
                levels: vec![0.0, 0.0],
                times: vec![tw],
                curves: vec![curve_wrap],
                release_node: Some(1),
                loop_node: Some(0),
            };
        }
        let first = levels[0];
        let seg_count = levels.len().saturating_sub(1);
        times = wrap_extend_env_param(&times, seg_count);
        curves = if curves.is_empty() {
            vec![EnvCurve::Linear; seg_count]
        } else {
            (0..seg_count).map(|i| curves[i % curves.len()]).collect()
        };
        return if let Some(rn) = release_node {
            let clamped = rn.min(seg_count);
            levels.insert(clamped + 1, first);
            times.insert(clamped, EnvParam::Const(tw));
            curves.insert(clamped, curve_wrap);
            EnvShape::DynamicSegments {
                levels,
                times,
                curves,
                release_node: Some(clamped.saturating_add(1)),
                loop_node: Some(0),
            }
        } else {
            levels.push(first);
            times.push(EnvParam::Const(tw));
            curves.push(curve_wrap);
            let rn = levels.len() - 1;
            EnvShape::DynamicSegments {
                levels,
                times,
                curves,
                release_node: Some(rn),
                loop_node: Some(0),
            }
        };
    }
    let EnvSegments {
        mut levels,
        mut times,
        mut curves,
        release_node,
        ..
    } = env_shape_to_segments(shape);
    if levels.is_empty() {
        return EnvShape::Segments {
            levels: vec![0.0, 0.0],
            times: vec![tw],
            curves: vec![curve_wrap],
            release_node: Some(1),
            loop_node: Some(0),
        };
    }
    let first = levels[0];
    let seg_count = levels.len().saturating_sub(1);
    times = wrap_extend_f64(&times, seg_count);
    curves = if curves.is_empty() {
        vec![EnvCurve::Linear; seg_count]
    } else {
        (0..seg_count).map(|i| curves[i % curves.len()]).collect()
    };
    if let Some(rn) = release_node {
        let clamped = rn.min(seg_count);
        levels.insert(clamped + 1, first);
        times.insert(clamped, tw);
        curves.insert(clamped, curve_wrap);
        EnvShape::Segments {
            levels,
            times,
            curves,
            release_node: Some(clamped.saturating_add(1)),
            loop_node: Some(0),
        }
    } else {
        levels.push(first);
        times.push(tw);
        curves.push(curve_wrap);
        let rn = levels.len() - 1;
        EnvShape::Segments {
            levels,
            times,
            curves,
            release_node: Some(rn),
            loop_node: Some(0),
        }
    }
}
