use super::*;

impl ProgramCompiler {
    pub(super) fn compile_value_stream(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<ValueStream, Diagnostic> {
        let stream = self.compile_value_stream_inner(expr, depth)?;
        Self::ensure_stream(&stream, expr.span)?;
        Ok(stream)
    }

    fn compile_value_stream_inner(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<ValueStream, Diagnostic> {
        if depth >= MAX_PLAYABLE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: pattern nesting limit exceeded".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        match &expr.kind {
            ExprKind::Number(n) => Ok(ValueStream::Const(PatVal::Num(*n))),
            ExprKind::Symbol(s) | ExprKind::String(s) => {
                if s == "rest" {
                    Ok(ValueStream::Const(PatVal::Rest(0.25)))
                } else {
                    Ok(ValueStream::Const(PatVal::Sym(s.clone())))
                }
            }
            ExprKind::Bool(b) => Ok(ValueStream::Const(PatVal::Num(if *b { 1.0 } else { 0.0 }))),
            ExprKind::Nil => Ok(ValueStream::Const(PatVal::Rest(0.25))),
            ExprKind::Inf => Ok(ValueStream::Const(PatVal::Num(f64::INFINITY))),
            ExprKind::Array(items) => {
                // Static array in a Pbind key (e.g. chord `[60, 64, 67]` or scale array).
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_pat_val(item)?);
                }
                Ok(ValueStream::Const(PatVal::Array(vals)))
            }
            ExprKind::Ident(name) => {
                if let Some(val) = self.vars.get(name) {
                    if let TopVal::ValueStream(vs) = val
                        && depth.saturating_add(vs.depth_capped(MAX_STREAM_DEPTH + 1))
                            > MAX_STREAM_DEPTH
                    {
                        return Err(Diagnostic {
                            message: "supercollider: pattern nesting limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    let w = top_val_weight(val);
                    if w > 1 {
                        self.charge_value_budget(w, expr.span)?;
                    }
                    return Ok(match self.vars[name].clone() {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    });
                }
                Ok(ValueStream::Const(PatVal::Sym(name.clone())))
            }
            ExprKind::EnvVar(name) => {
                if let Some(val) = self.env_vars.get(name) {
                    if let TopVal::ValueStream(vs) = val
                        && depth.saturating_add(vs.depth_capped(MAX_STREAM_DEPTH + 1))
                            > MAX_STREAM_DEPTH
                    {
                        return Err(Diagnostic {
                            message: "supercollider: pattern nesting limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    let w = top_val_weight(val);
                    if w > 1 {
                        self.charge_value_budget(w, expr.span)?;
                    }
                    return Ok(match self.env_vars[name].clone() {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    });
                }
                Ok(ValueStream::Const(PatVal::Num(0.0)))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.compile_value_stream(inner, depth + 1),
                _ => Ok(ValueStream::Const(PatVal::Num(0.0))),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let s = self.compile_value_stream(inner, depth + 1)?;
                Ok(ValueStream::UnaryTransform {
                    kind: UnaryStreamOp::Neg,
                    inner: Box::new(s),
                })
            }
            ExprKind::Binary { op, left, right } => {
                // `Pfuncn(...) <> Pkey(\dur)`: compose a Pfunc over a value stream.
                if *op == BinOp::Compose {
                    let input_stream = self.compile_value_stream(right, depth + 1)?;
                    let mut outer = self.compile_value_stream(left, depth + 1)?;
                    if let ValueStream::Func { input, .. } = &mut outer {
                        *input = Some(Box::new(input_stream));
                    }
                    return Ok(outer);
                }
                let l = self.compile_value_stream(left, depth + 1)?;
                let r = self.compile_value_stream(right, depth + 1)?;
                let pat_op = match op {
                    BinOp::Add => StreamBinOp::Add,
                    BinOp::Sub => StreamBinOp::Sub,
                    BinOp::Mul => StreamBinOp::Mul,
                    BinOp::Div => StreamBinOp::Div,
                    BinOp::Mod => StreamBinOp::Mod,
                    BinOp::Pow => StreamBinOp::Pow,
                    BinOp::Lt => StreamBinOp::Lt,
                    BinOp::Le => StreamBinOp::Le,
                    BinOp::Gt => StreamBinOp::Gt,
                    BinOp::Ge => StreamBinOp::Ge,
                    BinOp::Eq => StreamBinOp::Eq,
                    BinOp::Neq => StreamBinOp::Neq,
                    _ => StreamBinOp::Add,
                };
                Ok(ValueStream::Binary {
                    op: pat_op,
                    left: Box::new(l),
                    right: Box::new(r),
                })
            }
            ExprKind::Call { callee, args } => {
                let class = ident_name(callee).unwrap_or("");
                self.compile_pattern_class(class, args, depth, expr)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if method == "new"
                    && let Some(class) = ident_name(receiver)
                {
                    return self.compile_pattern_class(class, args, depth, expr);
                }
                // `Scale.minor`, `Scale.bhairav.tuning_(Tuning.just)`, `Tuning.just`, `Tuning.et(19)`
                if matches!(ident_name(receiver), Some("Scale" | "Tuning")) || method == "tuning_" {
                    let val = self.eval_top_value(expr)?;
                    return Ok(ValueStream::Const(top_val_to_pat_val(val)));
                }
                let is_stream_method = matches!(
                    method.as_str(),
                    "linlin"
                        | "linexp"
                        | "explin"
                        | "expexp"
                        | "midicps"
                        | "cpsmidi"
                        | "midiratio"
                        | "dbamp"
                        | "ampdb"
                        | "cpsoct"
                        | "octcps"
                        | "abs"
                        | "floor"
                        | "ceil"
                        | "round"
                        | "clip"
                        | "wrap"
                        | "fold"
                        | "stutter"
                        | "dup"
                        | "clump"
                        | "fin"
                        | "keep"
                        | "drop"
                        | "repeat"
                        | "loop"
                        | "collect"
                        | "select"
                        | "reject"
                        | "trace"
                );
                if !is_stream_method {
                    // Evaluate top-level collection/numeric/buffer method once so side-effecting
                    // receivers like `Buffer.alloc(s, 1024).bufnum` are never re-evaluated.
                    let (val, recv_is_value) =
                        self.eval_top_method_value_inner(receiver, method, args, expr)?;
                    if matches!(val, TopVal::Expr(_)) && recv_is_value {
                        return Err(Diagnostic {
                            message: format!("supercollider: unknown method '{method}'"),
                            offset: Some(expr.span.start),
                        });
                    }
                    return Ok(ValueStream::Const(top_val_to_pat_val(val)));
                }
                // `Pwhite(0, 1).linexp(0, 1, 200, 4000)` / `.linlin(...)` / `.explin(...)` / `.expexp(...)` / `.collect(...)` / `.trace`
                let inner = self.compile_value_stream(receiver, depth + 1)?;
                match method.as_str() {
                    "linlin" | "linexp" | "explin" | "expexp" => {
                        let src_exp = method == "explin" || method == "expexp";
                        let dst_exp = method == "linexp" || method == "expexp";
                        let sl = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(if src_exp { 0.01 } else { 0.0 });
                        let sh = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0);
                        let dl = args
                            .get(2)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(if dst_exp { 1.0 } else { 0.0 });
                        let dh = args
                            .get(3)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(if dst_exp { 2.0 } else { 1.0 });
                        Ok(ValueStream::LinMap {
                            inner: Box::new(inner),
                            srclo: sl,
                            srchi: sh,
                            dstlo: dl,
                            dsthi: dh,
                            src_exp,
                            dst_exp,
                        })
                    }
                    "midicps" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::MidiCps,
                        inner: Box::new(inner),
                    }),
                    "cpsmidi" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::CpsMidi,
                        inner: Box::new(inner),
                    }),
                    "midiratio" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::MidiRatio,
                        inner: Box::new(inner),
                    }),
                    "dbamp" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::DbAmp,
                        inner: Box::new(inner),
                    }),
                    "ampdb" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::AmpDb,
                        inner: Box::new(inner),
                    }),
                    "cpsoct" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::CpsOct,
                        inner: Box::new(inner),
                    }),
                    "octcps" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::OctCps,
                        inner: Box::new(inner),
                    }),
                    "abs" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::Abs,
                        inner: Box::new(inner),
                    }),
                    "floor" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::Floor,
                        inner: Box::new(inner),
                    }),
                    "ceil" => Ok(ValueStream::UnaryTransform {
                        kind: UnaryStreamOp::Ceil,
                        inner: Box::new(inner),
                    }),
                    "round" => {
                        let step = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0);
                        Ok(ValueStream::UnaryTransform {
                            kind: UnaryStreamOp::Round(step),
                            inner: Box::new(inner),
                        })
                    }
                    "clip" => {
                        let lo = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(0.0);
                        let hi = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0);
                        Ok(ValueStream::UnaryTransform {
                            kind: UnaryStreamOp::Clip(lo, hi),
                            inner: Box::new(inner),
                        })
                    }
                    "wrap" => {
                        let lo = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(0.0);
                        let hi = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0);
                        Ok(ValueStream::UnaryTransform {
                            kind: UnaryStreamOp::Wrap(lo, hi),
                            inner: Box::new(inner),
                        })
                    }
                    "fold" => {
                        let lo = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(0.0);
                        let hi = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0);
                        Ok(ValueStream::UnaryTransform {
                            kind: UnaryStreamOp::Fold(lo, hi),
                            inner: Box::new(inner),
                        })
                    }
                    "stutter" | "dup" => {
                        let n = args
                            .first()
                            .map(|a| self.compile_value_stream(&a.value, depth + 1))
                            .transpose()?
                            .unwrap_or(ValueStream::Const(PatVal::Num(2.0)));
                        Ok(ValueStream::Stutter {
                            n: Box::new(n),
                            inner: Box::new(inner),
                        })
                    }
                    "clump" => {
                        let n = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(2.0)
                            .clamp(1.0, 256.0) as usize;
                        Ok(ValueStream::Clump {
                            n,
                            inner: Box::new(inner),
                        })
                    }
                    "fin" | "keep" => {
                        let count = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0)
                            .clamp(0.0, 512.0) as usize;
                        Ok(ValueStream::Fin {
                            count,
                            inner: Box::new(inner),
                        })
                    }
                    "drop" => {
                        let count = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0)
                            .clamp(0.0, 512.0) as usize;
                        Ok(ValueStream::Drop {
                            count,
                            inner: Box::new(inner),
                        })
                    }
                    "repeat" | "loop" => {
                        let repeats = args.first().map_or(usize::MAX, |a| {
                            if matches!(a.value.kind, ExprKind::Inf) {
                                usize::MAX
                            } else {
                                self.eval_top_value(&a.value)
                                    .ok()
                                    .and_then(|v| v.as_num())
                                    .map_or(1, |n| parse_repeat_count(n, 1, 10_000))
                            }
                        });
                        Ok(ValueStream::Repeat {
                            inner: Box::new(inner),
                            repeats,
                        })
                    }
                    "collect" => {
                        let func: PatFn = match args.first() {
                            Some(a) => self.compile_pfunc(&a.value)?,
                            None => {
                                Arc::new(|_, inp, _, _| inp.cloned().unwrap_or(PatVal::Num(0.0)))
                            }
                        };
                        Ok(ValueStream::Func {
                            func,
                            repeats: usize::MAX,
                            input: Some(Box::new(inner)),
                        })
                    }
                    "select" | "reject" => {
                        let predicate: PatFn = match args.first() {
                            Some(a) => self.compile_pfunc(&a.value)?,
                            None => const_pat_fn(1.0),
                        };
                        Ok(ValueStream::Filter {
                            inner: Box::new(inner),
                            predicate,
                            invert: method == "reject",
                        })
                    }
                    "trace" => Ok(inner),
                    _ => unreachable!("handled by is_stream_method guard above"),
                }
            }
            ExprKind::Index { .. } => {
                let val = self.eval_top_value(expr)?;
                Ok(ValueStream::Const(top_val_to_pat_val(val)))
            }
            _ => Ok(ValueStream::Const(PatVal::Num(0.0))),
        }
    }

    pub(super) fn compile_pattern_class(
        &mut self,
        class: &str,
        args: &[Arg],
        depth: usize,
        orig: &Expr,
    ) -> Result<ValueStream, Diagnostic> {
        let parse_repeats = |this: &mut Self, idx: usize, default: usize| -> usize {
            args.get(idx).map_or(default, |a| {
                if matches!(a.value.kind, ExprKind::Inf) {
                    usize::MAX
                } else {
                    this.eval_top_value(&a.value)
                        .ok()
                        .and_then(|v| v.as_num())
                        .map_or(default, |n| parse_repeat_count(n, default, 10_000))
                }
            })
        };

        let parse_list = |this: &mut Self, idx: usize| -> Result<Vec<ValueStream>, Diagnostic> {
            let Some(arg) = args.get(idx) else {
                return Ok(Vec::new());
            };
            if let ExprKind::Array(items) = &arg.value.kind {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(this.compile_value_stream(item, depth + 1)?);
                }
                return Ok(out);
            }
            // Also support evaluated array expressions like `(0..7).mirror` or `~notes`!
            if let Ok(TopVal::Array(items)) = this.eval_top_value(&arg.value) {
                return Ok(items
                    .into_iter()
                    .map(|v| ValueStream::Const(top_val_to_pat_val(v)))
                    .collect());
            }
            Ok(vec![this.compile_value_stream(&arg.value, depth + 1)?])
        };

        match class {
            "Rest" => {
                let d = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.25);
                Ok(ValueStream::Const(PatVal::Rest(d)))
            }
            "Pseq" => Ok(ValueStream::Seq {
                items: parse_list(self, 0)?,
                repeats: parse_repeats(self, 1, 1),
                offset: args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .max(0.0) as usize,
            }),
            "Pser" => Ok(ValueStream::Ser {
                items: parse_list(self, 0)?,
                length: parse_repeats(self, 1, 4),
                offset: args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .max(0.0) as usize,
            }),
            "Prand" => Ok(ValueStream::Rand {
                items: parse_list(self, 0)?,
                repeats: parse_repeats(self, 1, 1),
            }),
            "Pxrand" => Ok(ValueStream::Xrand {
                items: parse_list(self, 0)?,
                repeats: parse_repeats(self, 1, 1),
            }),
            "Pwrand" => {
                let items = parse_list(self, 0)?;
                let weights = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Array(ws) => ws.iter().filter_map(TopVal::as_num).collect(),
                        _ => Vec::new(),
                    })
                    .unwrap_or_else(|| vec![1.0; items.len()]);
                Ok(ValueStream::Wrand {
                    items,
                    weights,
                    repeats: parse_repeats(self, 2, 1),
                })
            }
            "Pshuf" => Ok(ValueStream::Shuf {
                items: parse_list(self, 0)?,
                repeats: parse_repeats(self, 1, 1),
            }),
            "Pwhite" => {
                let lo = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let hi = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                Ok(ValueStream::White {
                    lo: Box::new(lo),
                    hi: Box::new(hi),
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Pexprand" => {
                let lo = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.01)));
                let hi = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                Ok(ValueStream::Exprand {
                    lo: Box::new(lo),
                    hi: Box::new(hi),
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Pgauss" => {
                let mean = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let dev = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                Ok(ValueStream::Gauss {
                    mean: Box::new(mean),
                    dev: Box::new(dev),
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Pmeanrand" | "Plprand" | "Phprand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let length = parse_repeats(self, 2, usize::MAX);
                Ok(match class {
                    "Plprand" => ValueStream::Lprand { lo, hi, length },
                    "Phprand" => ValueStream::Hprand { lo, hi, length },
                    _ => ValueStream::Meanrand { lo, hi, length },
                })
            }
            "Pbeta" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let prob1 = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let prob2 = args
                    .get(3)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(ValueStream::Beta {
                    lo,
                    hi,
                    prob1,
                    prob2,
                    length: parse_repeats(self, 4, usize::MAX),
                })
            }
            "Pcauchy" => {
                let mean = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let spread = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0)
                    .abs();
                Ok(ValueStream::Cauchy {
                    mean,
                    spread,
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Ppoisson" => {
                let mean = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(ValueStream::Poisson {
                    mean,
                    length: parse_repeats(self, 1, usize::MAX),
                })
            }
            "Pslide" => {
                let items = parse_list(self, 0)?;
                let repeats = parse_repeats(self, 1, 1);
                let len = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(3.0)
                    .clamp(1.0, 256.0) as usize;
                let step = args
                    .get(3)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .filter(|n| n.is_finite())
                    .unwrap_or(1.0)
                    .clamp(-1_000_000.0, 1_000_000.0)
                    .round() as isize;
                let start = args
                    .get(4)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                let wrap_at_end = args
                    .get(5)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .is_none_or(|v| v.as_bool());
                Ok(ValueStream::Slide {
                    items,
                    repeats,
                    len,
                    step,
                    start,
                    wrap_at_end,
                })
            }
            "Ppatlace" | "Pplace" => {
                let raw_items = parse_list(self, 0)?;
                let items = if class == "Pplace" {
                    raw_items
                        .into_iter()
                        .map(|s| match s {
                            ValueStream::Const(PatVal::Array(arr)) => ValueStream::Seq {
                                items: arr.into_iter().map(ValueStream::Const).collect(),
                                repeats: usize::MAX,
                                offset: 0,
                            },
                            other => other,
                        })
                        .collect()
                } else {
                    raw_items
                };
                Ok(ValueStream::Patlace {
                    items,
                    repeats: parse_repeats(self, 1, 1),
                    offset: args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .max(0.0) as usize,
                })
            }
            "Pwalk" => {
                let items = parse_list(self, 0)?;
                let step = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                let direction = args
                    .get(2)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                let start = args
                    .get(3)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                Ok(ValueStream::Walk {
                    items,
                    step: Box::new(step),
                    direction: Box::new(direction),
                    start,
                })
            }
            "Pclutch" => {
                let inner = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let connected = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                Ok(ValueStream::Clutch {
                    inner: Box::new(inner),
                    connected: Box::new(connected),
                })
            }
            "Pif" => {
                let cond = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                let if_true = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let if_false = args
                    .get(2)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let default = args.get(3).and_then(|a| self.eval_pat_val(&a.value).ok());
                Ok(ValueStream::If {
                    cond: Box::new(cond),
                    if_true: Box::new(if_true),
                    if_false: Box::new(if_false),
                    default,
                })
            }
            "Pconst" => {
                let sum = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(4.0)
                    .max(0.01);
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                let tolerance = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.001)
                    .max(0.0);
                Ok(ValueStream::ConstSum {
                    sum,
                    inner: Box::new(inner),
                    tolerance,
                })
            }
            "Prorate" => {
                let proportion = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.5)));
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                Ok(ValueStream::Prorate {
                    proportion: Box::new(proportion),
                    inner: Box::new(inner),
                })
            }
            "Pbrown" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let step = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.125);
                Ok(ValueStream::Brown {
                    lo,
                    hi,
                    step,
                    length: parse_repeats(self, 3, usize::MAX),
                })
            }
            "Pgeom" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let grow = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(2.0);
                Ok(ValueStream::Geom {
                    start,
                    grow,
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Pseries" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let step = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(ValueStream::Series {
                    start,
                    step,
                    length: parse_repeats(self, 2, usize::MAX),
                })
            }
            "Pseg" | "Penv" => {
                let levels = self
                    .extract_num_list_arg(args.first())
                    .unwrap_or_else(|| vec![0.0, 1.0]);
                let durs = self
                    .extract_num_list_arg(args.get(1))
                    .unwrap_or_else(|| vec![4.0]);
                let exp_curve = args
                    .get(2)
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .is_some_and(|s| {
                        s.eq_ignore_ascii_case("exp") || s.eq_ignore_ascii_case("exponential")
                    });
                // Also honor `inf` if levels was `Pseq([..], inf)` and no explicit 4th repeats arg was given
                let default_rep = if args.get(3).is_none()
                    && args.first().is_some_and(|a| {
                        matches!(
                            &a.value.kind,
                            ExprKind::Call { callee, args: inner_args }
                                if ident_name(callee) == Some("Pseq")
                                    && inner_args.get(1).is_some_and(|r| matches!(r.value.kind, ExprKind::Inf))
                        )
                    }) {
                    usize::MAX
                } else {
                    1
                };
                Ok(ValueStream::Seg {
                    levels,
                    durs,
                    repeats: parse_repeats(self, 3, default_rep),
                    exp_curve,
                })
            }
            "Pstep" => {
                let levels = self
                    .extract_pat_val_list_arg(args.first())
                    .unwrap_or_else(|| vec![PatVal::Num(0.0)]);
                let durs = self
                    .extract_num_list_arg(args.get(1))
                    .unwrap_or_else(|| vec![1.0]);
                Ok(ValueStream::Step {
                    levels,
                    durs,
                    repeats: parse_repeats(self, 2, 1),
                })
            }
            "Pstutter" | "Pdup" => {
                let n = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(2.0)));
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Stutter {
                    n: Box::new(n),
                    inner: Box::new(inner),
                })
            }
            "Pcollect" => {
                let func: PatFn = match args.first() {
                    Some(a) => self.compile_pfunc(&a.value)?,
                    None => Arc::new(|_, inp, _, _| inp.cloned().unwrap_or(PatVal::Num(0.0))),
                };
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Func {
                    func,
                    repeats: usize::MAX,
                    input: Some(Box::new(inner)),
                })
            }
            "Pselect" | "Preject" => {
                let predicate: PatFn = match args.first() {
                    Some(a) => self.compile_pfunc(&a.value)?,
                    None => const_pat_fn(1.0),
                };
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Filter {
                    inner: Box::new(inner),
                    predicate,
                    invert: class == "Preject",
                })
            }
            "Pclump" => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(2.0)
                    .clamp(1.0, 256.0) as usize;
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Clump {
                    n,
                    inner: Box::new(inner),
                })
            }
            "Ptuple" => Ok(ValueStream::Tuple {
                items: parse_list(self, 0)?,
                repeats: parse_repeats(self, 1, 1),
            }),
            "Pswitch" | "Pswitch1" => {
                let items = parse_list(self, 0)?;
                let which = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Switch {
                    items,
                    which: Box::new(which),
                    single_step: class == "Pswitch1",
                })
            }
            "Pindex" => {
                let list = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Array(vec![PatVal::Num(0.0)])));
                let index = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let repeats = parse_repeats(self, 2, 1);
                Ok(ValueStream::Index {
                    list: Box::new(list),
                    index: Box::new(index),
                    repeats,
                })
            }
            "Pn" => {
                let inner = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Repeat {
                    inner: Box::new(inner),
                    repeats: parse_repeats(self, 1, usize::MAX),
                })
            }
            "Pfin" | "Pfinval" => {
                let count = parse_repeats(self, 0, 4);
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Fin {
                    count,
                    inner: Box::new(inner),
                })
            }
            "Pdrop" => {
                let count = parse_repeats(self, 0, 1);
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Drop {
                    count,
                    inner: Box::new(inner),
                })
            }
            "Pbinop" => {
                let op_name = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "+".to_owned());
                let left = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let right = args
                    .get(2)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let op = match op_name.as_str() {
                    "-" => StreamBinOp::Sub,
                    "*" => StreamBinOp::Mul,
                    "/" => StreamBinOp::Div,
                    "%" | "mod" => StreamBinOp::Mod,
                    "**" | "pow" => StreamBinOp::Pow,
                    "<" => StreamBinOp::Lt,
                    "<=" => StreamBinOp::Le,
                    ">" => StreamBinOp::Gt,
                    ">=" => StreamBinOp::Ge,
                    "==" => StreamBinOp::Eq,
                    "!=" => StreamBinOp::Neq,
                    _ => StreamBinOp::Add,
                };
                Ok(ValueStream::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
            "Punop" => {
                let op_name = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "neg".to_owned());
                let inner = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let kind = match op_name.as_str() {
                    "midicps" => UnaryStreamOp::MidiCps,
                    "cpsmidi" => UnaryStreamOp::CpsMidi,
                    "midiratio" => UnaryStreamOp::MidiRatio,
                    "dbamp" => UnaryStreamOp::DbAmp,
                    "ampdb" => UnaryStreamOp::AmpDb,
                    "cpsoct" => UnaryStreamOp::CpsOct,
                    "octcps" => UnaryStreamOp::OctCps,
                    "abs" => UnaryStreamOp::Abs,
                    "floor" => UnaryStreamOp::Floor,
                    "ceil" => UnaryStreamOp::Ceil,
                    _ => UnaryStreamOp::Neg,
                };
                Ok(ValueStream::UnaryTransform {
                    kind,
                    inner: Box::new(inner),
                })
            }
            "Plet" => {
                let key = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                let stream = args
                    .get(1)
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                if !key.is_empty() {
                    self.insert_pdefn(key, stream.clone(), orig.span)?;
                }
                Ok(stream)
            }
            "Pget" => {
                let key = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                let default = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(top_val_to_pat_val)
                    .unwrap_or(PatVal::Num(0.0));
                if let Some(existing) = self.pdefns.get(&key) {
                    if depth.saturating_add(existing.depth_capped(MAX_STREAM_DEPTH + 1))
                        > MAX_STREAM_DEPTH
                    {
                        return Err(Diagnostic {
                            message: "supercollider: pattern nesting limit exceeded".to_owned(),
                            offset: Some(orig.span.start),
                        });
                    }
                    let w = existing.node_count_capped(MAX_STREAM_NODES + 1);
                    if w > 1 {
                        self.charge_value_budget(w, orig.span)?;
                    }
                    return Ok(self.pdefns[&key].clone());
                }
                Ok(ValueStream::Const(default))
            }
            "Pkey" => {
                let key = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "degree".to_owned());
                Ok(ValueStream::Key(key))
            }
            "Pfunc" | "Pfuncn" => {
                let func: PatFn = match args.first() {
                    Some(a) => self.compile_pfunc(&a.value)?,
                    None => const_pat_fn(0.0),
                };
                let repeats = if class == "Pfuncn" {
                    parse_repeats(self, 1, 1)
                } else {
                    usize::MAX
                };
                Ok(ValueStream::Func {
                    func,
                    repeats,
                    input: None,
                })
            }
            "Prout" => {
                // Unroll `{ loop { x.yield } }` or finite yields inside `Prout`.
                let (values, looped) = args
                    .first()
                    .map(|a| self.unroll_prout_values(&a.value))
                    .unwrap_or_else(|| (vec![PatVal::Num(0.0)], false));
                let items = values.into_iter().map(ValueStream::Const).collect();
                Ok(ValueStream::Seq {
                    items,
                    repeats: if looped { usize::MAX } else { 1 },
                    offset: 0,
                })
            }
            "Pdefn" => {
                let name = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                if let Some(val_arg) = args.get(1) {
                    let stream = self.compile_value_stream(&val_arg.value, depth + 1)?;
                    if !name.is_empty() {
                        self.insert_pdefn(name, stream.clone(), orig.span)?;
                    }
                    return Ok(stream);
                }
                if let Some(existing) = self.pdefns.get(&name) {
                    if depth.saturating_add(existing.depth_capped(MAX_STREAM_DEPTH + 1))
                        > MAX_STREAM_DEPTH
                    {
                        return Err(Diagnostic {
                            message: "supercollider: pattern nesting limit exceeded".to_owned(),
                            offset: Some(orig.span.start),
                        });
                    }
                    let w = existing.node_count_capped(MAX_STREAM_NODES + 1);
                    if w > 1 {
                        self.charge_value_budget(w, orig.span)?;
                    }
                    Ok(self.pdefns[&name].clone())
                } else {
                    Ok(ValueStream::Const(PatVal::Num(0.0)))
                }
            }
            "Pdiff" => {
                let inner = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                Ok(ValueStream::Diff {
                    inner: Box::new(inner),
                })
            }
            "Pwrap" => {
                let inner = args
                    .first()
                    .map(|a| self.compile_value_stream(&a.value, depth + 1))
                    .transpose()?
                    .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                let lo = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(ValueStream::UnaryTransform {
                    kind: UnaryStreamOp::Wrap(lo, hi),
                    inner: Box::new(inner),
                })
            }
            "Ptime" => {
                let repeats = parse_repeats(self, 0, usize::MAX);
                Ok(ValueStream::Time { repeats })
            }
            "Plazy" => {
                if let Some(block_arg) = args.first()
                    && let ExprKind::Block { body, .. } = &block_arg.value.kind
                    && let Some(Stmt::Expr(last)) = body.last()
                {
                    return self.compile_value_stream(last, depth + 1);
                }
                Ok(ValueStream::Const(PatVal::Num(0.0)))
            }
            _ => {
                if matches!(
                    class,
                    "rrand"
                        | "exprand"
                        | "linrand"
                        | "bilinrand"
                        | "sum3rand"
                        | "rand"
                        | "rand2"
                        | "if"
                        | "switch"
                        | "case"
                        | "Array"
                        | "Scale"
                        | "Tuning"
                        | "Env"
                        | "Bus"
                        | "Buffer"
                        | "Pdef"
                        | "Pdefn"
                        | "Tdef"
                        | "Ndef"
                        | "Pbind"
                        | "Ppar"
                        | "Ptpar"
                        | "Pchain"
                        | "Pbindf"
                        | "Pmono"
                        | "PmonoArtic"
                        | "Pfx"
                        | "Pfxb"
                        | "Pgroup"
                        | "Pbus"
                        | "Padd"
                        | "Paddp"
                        | "Pmul"
                        | "Pmulp"
                        | "Pset"
                        | "Psetp"
                        | "postln"
                        | "post"
                        | "postf"
                ) || self.vars.contains_key(class)
                {
                    let val = self.eval_top_value(orig)?;
                    Ok(ValueStream::Const(top_val_to_pat_val(val)))
                } else {
                    Err(Diagnostic {
                        message: format!("supercollider: unknown pattern or function '{class}'"),
                        offset: Some(orig.span.start),
                    })
                }
            }
        }
    }

    pub(super) fn eval_pat_val(&mut self, expr: &Expr) -> Result<PatVal, Diagnostic> {
        if let ExprKind::Call { callee, args } = &expr.kind
            && ident_name(callee) == Some("Rest")
        {
            let d = args
                .first()
                .and_then(|a| self.eval_top_value(&a.value).ok())
                .and_then(|v| v.as_num())
                .unwrap_or(0.25);
            return Ok(PatVal::Rest(d));
        }
        let val = self.eval_top_value(expr)?;
        Ok(top_val_to_pat_val(val))
    }

    pub(super) fn extract_num_list_arg(&mut self, arg: Option<&Arg>) -> Option<Vec<f64>> {
        let a = arg?;
        // Unwrap `Pseq([a, b, ...], ...)` / `Pser([a, b, ...], ...)` passed into `Pseg` or `Pstep`.
        if let ExprKind::Call { callee, args } = &a.value.kind
            && matches!(ident_name(callee), Some("Pseq" | "Pser"))
        {
            return self.extract_num_list_arg(args.first());
        }
        match self.eval_top_value(&a.value).ok()? {
            TopVal::Array(items) => Some(items.iter().filter_map(TopVal::as_num).collect()),
            TopVal::Num(n) => Some(vec![n]),
            _ => None,
        }
    }

    pub(super) fn extract_pat_val_list_arg(&mut self, arg: Option<&Arg>) -> Option<Vec<PatVal>> {
        let a = arg?;
        if let ExprKind::Call { callee, args } = &a.value.kind
            && matches!(ident_name(callee), Some("Pseq" | "Pser"))
        {
            return self.extract_pat_val_list_arg(args.first());
        }
        if let ExprKind::Array(items) = &a.value.kind {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(self.eval_pat_val(item).ok()?);
            }
            return Some(out);
        }
        match self.eval_top_value(&a.value).ok()? {
            TopVal::Array(items) => Some(items.into_iter().map(top_val_to_pat_val).collect()),
            other => Some(vec![top_val_to_pat_val(other)]),
        }
    }

    pub(super) fn extract_tempo_clock_bps(&mut self, expr: &Expr) -> Option<f64> {
        let args = match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("TempoClock") => args,
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("TempoClock") && method == "new" => args,
            _ => return None,
        };
        let first = args.first()?;
        self.eval_top_value(&first.value).ok()?.as_num()
    }
}
