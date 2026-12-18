use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn emit_pan2_stereo(
        &mut self,
        input: usize,
        pan: usize,
        rate: Rate,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        let one = self.push_const(1.0, span)?;
        let neg_one = self.push_const(-1.0, span)?;
        let quarter_pi = self.push_const(std::f64::consts::FRAC_PI_4, span)?;
        let p_hi = self.push(rate, UgenOp::Min(pan, one), span)?;
        let p_clamped = self.push(rate, UgenOp::Max(p_hi, neg_one), span)?;
        let shifted = self.push(rate, UgenOp::Add(p_clamped, one), span)?;
        let angle = self.push(rate, UgenOp::Mul(shifted, quarter_pi), span)?;
        let lg = self.push(rate, UgenOp::Cos(angle), span)?;
        let rg = self.push(rate, UgenOp::Sin(angle), span)?;
        let l = self.push(rate, UgenOp::Mul(input, lg), span)?;
        let r = self.push(rate, UgenOp::Mul(input, rg), span)?;
        Ok(Signal::Multi(vec![l, r]))
    }

    pub(super) fn extract_const_array(&mut self, expr: &Expr) -> Vec<f64> {
        if matches!(expr.kind, ExprKind::Nil) {
            return Vec::new();
        }
        if let ExprKind::Array(items) = &expr.kind {
            return items
                .iter()
                .filter_map(|e| self.eval_const_num_in_graph(e))
                .collect();
        }
        match self.eval_val(expr) {
            Ok(GraphVal::Nil) | Err(_) => Vec::new(),
            Ok(GraphVal::List(items)) => items
                .iter()
                .filter_map(|v| self.try_const_num_val(v))
                .collect(),
            Ok(GraphVal::Sig(sig)) => sig
                .channels()
                .into_iter()
                .filter_map(|id| self.const_val(id))
                .collect(),
            Ok(other) => self.try_const_num_val(&other).into_iter().collect(),
        }
    }

    #[inline(never)]
    pub(super) fn mix_graph_val(
        &mut self,
        val: GraphVal,
        rate: Rate,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match val {
            GraphVal::List(items) => {
                if items.is_empty() {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                }
                let mut per_item: Vec<Vec<usize>> = Vec::with_capacity(items.len());
                for item in items {
                    if let Some(sig) = item.into_signal() {
                        let chs = sig.channels();
                        if !chs.is_empty() {
                            per_item.push(chs);
                        }
                    }
                }
                if per_item.is_empty() {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                }
                let max_ch = per_item.iter().map(Vec::len).max().unwrap_or(0);
                if max_ch == 0 {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                }
                if max_ch == 1 {
                    let mut acc = per_item[0][0];
                    for chs in per_item.iter().skip(1) {
                        acc = self.push(rate, UgenOp::Add(acc, chs[0]), span)?;
                    }
                    Ok(Signal::Mono(acc))
                } else {
                    let mut out = Vec::with_capacity(max_ch.min(crate::ugen::MAX_GRAPH_NODES));
                    for c in 0..max_ch {
                        let mut acc = per_item[0][c % per_item[0].len()];
                        for chs in per_item.iter().skip(1) {
                            acc = self.push(rate, UgenOp::Add(acc, chs[c % chs.len()]), span)?;
                        }
                        out.push(acc);
                    }
                    Ok(match Signal::from_ids(out) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    })
                }
            }
            other => {
                let sig = match other.into_signal() {
                    Some(s) => s,
                    None => Signal::Mono(self.push_const(0.0, span)?),
                };
                let chs = sig.channels();
                let Some(&first) = chs.first() else {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                };
                let mut acc = first;
                for &ch in &chs[1..] {
                    acc = self.push(rate, UgenOp::Add(acc, ch), span)?;
                }
                Ok(Signal::Mono(acc))
            }
        }
    }

    #[inline(never)]
    pub(super) fn resolve_bp_rq(
        &mut self,
        is_octave_bw: bool,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        if !is_octave_bw {
            return self.arg_or_const(args, 2, "rq", 1.0, span);
        }
        let Some(bw_expr) = find_arg(args, 2, "bw") else {
            return Ok(Signal::Mono(
                self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?,
            ));
        };
        if matches!(bw_expr.kind, ExprKind::Nil) {
            return Ok(Signal::Mono(
                self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?,
            ));
        }
        let val = self.eval_val(bw_expr)?;
        if matches!(val, GraphVal::Nil) {
            return Ok(Signal::Mono(
                self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?,
            ));
        }
        if let Some(bw_const) = self.try_const_num_val(&val) {
            let rq_val = (2.0 * libm::sinh(0.5 * std::f64::consts::LN_2 * bw_const.max(0.01)))
                .clamp(0.005, 8.0);
            Ok(Signal::Mono(self.push_const(rq_val, span)?))
        } else {
            let bw_sig = val.into_signal().ok_or_else(|| Diagnostic {
                message: "supercollider: expected signal expression for bw".to_owned(),
                offset: Some(bw_expr.span.start),
            })?;
            let scale = Signal::Mono(self.push_const(std::f64::consts::FRAC_1_SQRT_2, span)?);
            self.map_binary(&bw_sig, &scale, span, UgenOp::Mul)
        }
    }

    pub(super) fn apply_mul_add(
        &mut self,
        sig: Signal,
        mul: Signal,
        add: Signal,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        let mut out = sig;
        if !self.is_const_value(&mul, 1.0) {
            out = self.map_binary(&out, &mul, span, UgenOp::Mul)?;
        }
        if !self.is_const_value(&add, 0.0) {
            out = self.map_binary(&out, &add, span, UgenOp::Add)?;
        }
        Ok(out)
    }

    pub(super) fn is_const_value(&self, sig: &Signal, expected: f64) -> bool {
        let Signal::Mono(id) = sig else {
            return false;
        };
        matches!(
            self.graph.nodes.get(*id).map(|n| &n.op),
            Some(UgenOp::Const(v)) if (*v - expected).abs() < 1e-12
        )
    }

    pub(super) fn arg_or_const(
        &mut self,
        args: &[Arg],
        pos: usize,
        name: &str,
        default: f64,
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        if let Some(expr) = find_arg(args, pos, name) {
            if matches!(expr.kind, ExprKind::Nil) {
                return Ok(Signal::Mono(self.push_const(default, span)?));
            }
            let val = self.eval_val(expr)?;
            if matches!(val, GraphVal::Nil) {
                return Ok(Signal::Mono(self.push_const(default, span)?));
            }
            val.into_signal().ok_or_else(|| Diagnostic {
                message: "supercollider: expected signal expression inside UGen graph".to_owned(),
                offset: Some(expr.span.start),
            })
        } else {
            Ok(Signal::Mono(self.push_const(default, span)?))
        }
    }

    pub(super) fn node_rate(&self, id: usize) -> Rate {
        self.graph
            .nodes
            .get(id)
            .map_or(Rate::Audio, |node| node.rate)
    }

    pub(super) fn const_val(&self, id: usize) -> Option<f64> {
        match self.graph.nodes.get(id).map(|n| &n.op) {
            Some(UgenOp::Const(v)) => Some(*v),
            _ => None,
        }
    }

    pub(super) fn max_rate(a: Rate, b: Rate) -> Rate {
        match (a, b) {
            (Rate::Audio, _) | (_, Rate::Audio) => Rate::Audio,
            (Rate::Control, _) | (_, Rate::Control) => Rate::Control,
            (Rate::Scalar, Rate::Scalar) => Rate::Scalar,
        }
    }

    pub(super) fn infer_op_rate(&self, op: &UgenOp) -> Rate {
        match op {
            UgenOp::Const(_) => Rate::Scalar,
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
            | UgenOp::Frac(a) => self.node_rate(*a),
            UgenOp::Add(a, b)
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
            | UgenOp::Round(a, b) => Self::max_rate(self.node_rate(*a), self.node_rate(*b)),
            UgenOp::Range { input, lo, hi, .. } => Self::max_rate(
                self.node_rate(*input),
                Self::max_rate(self.node_rate(*lo), self.node_rate(*hi)),
            ),
            UgenOp::LinLin {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            }
            | UgenOp::LinExp {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            }
            | UgenOp::ExpLin {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            }
            | UgenOp::ExpExp {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            } => Self::max_rate(
                self.node_rate(*input),
                Self::max_rate(
                    Self::max_rate(self.node_rate(*srclo), self.node_rate(*srchi)),
                    Self::max_rate(self.node_rate(*dstlo), self.node_rate(*dsthi)),
                ),
            ),
            UgenOp::LinCurve {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
                curve,
                ..
            } => Self::max_rate(
                Self::max_rate(self.node_rate(*input), self.node_rate(*curve)),
                Self::max_rate(
                    Self::max_rate(self.node_rate(*srclo), self.node_rate(*srchi)),
                    Self::max_rate(self.node_rate(*dstlo), self.node_rate(*dsthi)),
                ),
            ),
            UgenOp::XFade2 { a, b, pan, level } | UgenOp::LinXFade2 { a, b, pan, level } => {
                Self::max_rate(
                    Self::max_rate(self.node_rate(*a), self.node_rate(*b)),
                    Self::max_rate(self.node_rate(*pan), self.node_rate(*level)),
                )
            }
            UgenOp::Lag { input, time, .. } => {
                // Lag needs at least control-rate ticking to smooth time-varying signals.
                Self::max_rate(
                    Rate::Control,
                    Self::max_rate(self.node_rate(*input), self.node_rate(*time)),
                )
            }
            UgenOp::LagUD { input, up, down } => Self::max_rate(
                Rate::Control,
                Self::max_rate(
                    self.node_rate(*input),
                    Self::max_rate(self.node_rate(*up), self.node_rate(*down)),
                ),
            ),
            _ => Rate::Audio,
        }
    }

    pub(super) fn fold_const_op(&self, op: &UgenOp) -> Option<f64> {
        let v = match op {
            UgenOp::Add(a, b) => self.const_val(*a)? + self.const_val(*b)?,
            UgenOp::Sub(a, b) => self.const_val(*a)? - self.const_val(*b)?,
            UgenOp::Mul(a, b) => self.const_val(*a)? * self.const_val(*b)?,
            UgenOp::Div(a, b) => {
                let d = self.const_val(*b)?;
                if d.abs() < 1e-12 {
                    0.0
                } else {
                    self.const_val(*a)? / d
                }
            }
            UgenOp::Pow(a, b) => libm::pow(self.const_val(*a)?, self.const_val(*b)?),
            UgenOp::Min(a, b) => self.const_val(*a)?.min(self.const_val(*b)?),
            UgenOp::Max(a, b) => self.const_val(*a)?.max(self.const_val(*b)?),
            UgenOp::Neg(a) => -self.const_val(*a)?,
            UgenOp::Abs(a) => self.const_val(*a)?.abs(),
            UgenOp::Sqrt(a) => self.const_val(*a)?.max(0.0).sqrt(),
            UgenOp::Sin(a) => self.const_val(*a)?.sin(),
            UgenOp::Cos(a) => self.const_val(*a)?.cos(),
            UgenOp::Tan(a) => self.const_val(*a)?.tan(),
            UgenOp::Exp(a) => self.const_val(*a)?.clamp(-40.0, 40.0).exp(),
            UgenOp::Log(a) => self.const_val(*a)?.max(1e-12).ln(),
            UgenOp::Log2(a) => self.const_val(*a)?.max(1e-12).log2(),
            UgenOp::Log10(a) => self.const_val(*a)?.max(1e-12).log10(),
            UgenOp::Tanh(a) => self.const_val(*a)?.tanh(),
            UgenOp::MidiCps(a) => 440.0 * libm::pow(2.0, (self.const_val(*a)? - 69.0) / 12.0),
            UgenOp::CpsMidi(a) => 69.0 + 12.0 * (self.const_val(*a)?.max(1e-6) / 440.0).log2(),
            UgenOp::MidiRatio(a) => libm::pow(2.0, self.const_val(*a)? / 12.0),
            UgenOp::DbAmp(a) => libm::pow(10.0, self.const_val(*a)? / 20.0),
            UgenOp::AmpDb(a) => 20.0 * self.const_val(*a)?.max(1e-12).log10(),
            UgenOp::Floor(a) => self.const_val(*a)?.floor(),
            UgenOp::Ceil(a) => self.const_val(*a)?.ceil(),
            _ => return None,
        };
        v.is_finite().then_some(v)
    }

    pub(super) fn push_inferred(&mut self, op: UgenOp, span: Span) -> Result<usize, Diagnostic> {
        if let Some(folded) = self.fold_const_op(&op) {
            return self.push_const(folded, span);
        }
        let rate = self.infer_op_rate(&op);
        self.push(rate, op, span)
    }

    pub(super) fn map_unary(
        &mut self,
        sig: &Signal,
        span: Span,
        mut build: impl FnMut(usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        match sig {
            Signal::Mono(id) => {
                let op = build(*id);
                Ok(Signal::Mono(self.push_inferred(op, span)?))
            }
            Signal::Multi(ids) => {
                if ids.is_empty() {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                }
                let mut out = Vec::with_capacity(ids.len().min(crate::ugen::MAX_GRAPH_NODES));
                for &id in ids {
                    let op = build(id);
                    out.push(self.push_inferred(op, span)?);
                }
                Ok(Signal::Multi(out))
            }
        }
    }

    pub(super) fn map_unary_at(
        &mut self,
        sig: &Signal,
        rate: Rate,
        span: Span,
        mut build: impl FnMut(usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        match sig {
            Signal::Mono(id) => Ok(Signal::Mono(self.push(rate, build(*id), span)?)),
            Signal::Multi(ids) => {
                if ids.is_empty() {
                    return Ok(Signal::Mono(self.push_const(0.0, span)?));
                }
                let mut out = Vec::with_capacity(ids.len().min(crate::ugen::MAX_GRAPH_NODES));
                for &id in ids {
                    out.push(self.push(rate, build(id), span)?);
                }
                Ok(Signal::Multi(out))
            }
        }
    }

    pub(super) fn map_binary(
        &mut self,
        left: &Signal,
        right: &Signal,
        span: Span,
        mut build: impl FnMut(usize, usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        let l = left.channels();
        let r = right.channels();
        if l.is_empty() || r.is_empty() {
            return Err(Diagnostic {
                message: "supercollider: empty signal channel list".to_owned(),
                offset: Some(span.start),
            });
        }
        let n = l.len().max(r.len());
        if n == 1 {
            let op = build(l[0], r[0]);
            return Ok(Signal::Mono(self.push_inferred(op, span)?));
        }
        let mut out = Vec::with_capacity(n.min(crate::ugen::MAX_GRAPH_NODES));
        for i in 0..n {
            let a = l[i % l.len()];
            let b = r[i % r.len()];
            let op = build(a, b);
            out.push(self.push_inferred(op, span)?);
        }
        Ok(Signal::Multi(out))
    }

    pub(super) fn map_binary_at(
        &mut self,
        left: &Signal,
        right: &Signal,
        rate: Rate,
        span: Span,
        mut build: impl FnMut(usize, usize) -> UgenOp,
    ) -> Result<Signal, Diagnostic> {
        let l = left.channels();
        let r = right.channels();
        if l.is_empty() || r.is_empty() {
            return Err(Diagnostic {
                message: "supercollider: empty signal channel list".to_owned(),
                offset: Some(span.start),
            });
        }
        let n = l.len().max(r.len());
        if n == 1 {
            return Ok(Signal::Mono(self.push(rate, build(l[0], r[0]), span)?));
        }
        let mut out = Vec::with_capacity(n.min(crate::ugen::MAX_GRAPH_NODES));
        for i in 0..n {
            let a = l[i % l.len()];
            let b = r[i % r.len()];
            out.push(self.push(rate, build(a, b), span)?);
        }
        Ok(Signal::Multi(out))
    }
}
