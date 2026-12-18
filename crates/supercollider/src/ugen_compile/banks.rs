use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn unwrap_ref_expr(expr: &Expr) -> &Expr {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ref") => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("Ref") && method == "new" => {
                args.first().map(|a| &a.value).unwrap_or(expr)
            }
            _ => expr,
        }
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn extract_dynamic_bank_spec(
        &mut self,
        expr: &Expr,
        span: Span,
    ) -> Result<(Vec<usize>, Vec<usize>, Vec<usize>), Diagnostic> {
        let inner = Self::unwrap_ref_expr(expr);
        let eval_list = |this: &mut Self, e: &Expr| -> Result<Vec<usize>, Diagnostic> {
            if matches!(e.kind, ExprKind::Nil) {
                return Ok(Vec::new());
            }
            if let ExprKind::Array(items) = &e.kind {
                let mut out = Vec::with_capacity(items.len().min(32));
                for it in items.iter().take(32) {
                    if matches!(it.kind, ExprKind::Nil) {
                        continue;
                    }
                    let val = this.eval_val(it)?;
                    if matches!(val, GraphVal::Nil) {
                        continue;
                    }
                    if let Some(sig) = val.into_signal() {
                        out.push(sig.first());
                    }
                }
                return Ok(out);
            }
            match this.eval_val(e)? {
                GraphVal::Nil => Ok(Vec::new()),
                GraphVal::List(items) => {
                    let mut out = Vec::with_capacity(items.len().min(32));
                    for it in items.into_iter().take(32) {
                        if let Some(sig) = it.into_signal() {
                            out.push(sig.first());
                        }
                    }
                    Ok(out)
                }
                GraphVal::Sig(sig) => Ok(sig.channels().into_iter().take(32).collect()),
                _ => Ok(Vec::new()),
            }
        };
        if let ExprKind::Array(parts) = &inner.kind {
            let freqs = parts
                .first()
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            let amps = parts
                .get(1)
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            let thirds = parts
                .get(2)
                .map(|e| eval_list(self, e))
                .transpose()?
                .unwrap_or_default();
            return Ok((freqs, amps, thirds));
        }
        if let GraphVal::List(parts) = self.eval_val(inner)? {
            let gv_to_ids = |gv: Option<&GraphVal>| -> Vec<usize> {
                match gv {
                    Some(GraphVal::List(items)) => items
                        .iter()
                        .take(32)
                        .filter_map(|it| it.clone().into_signal().map(|s| s.first()))
                        .collect(),
                    Some(GraphVal::Sig(sig)) => sig.channels().into_iter().take(32).collect(),
                    _ => Vec::new(),
                }
            };
            return Ok((
                gv_to_ids(parts.first()),
                gv_to_ids(parts.get(1)),
                gv_to_ids(parts.get(2)),
            ));
        }
        let f_def = self.push_const(440.0, span)?;
        Ok((vec![f_def], Vec::new(), Vec::new()))
    }

    pub(super) fn compile_named_control(
        &mut self,
        ctrl_name: &str,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        let rate = match method {
            "ar" => Rate::Audio,
            "ir" => Rate::Scalar,
            _ => Rate::Control,
        };
        let lag_secs = args
            .get(1)
            .and_then(|a| self.eval_const_num_in_graph(&a.value))
            .filter(|t| t.is_finite() && *t > 0.0);
        let first_val = if let Some(first_arg) = args.first() {
            if matches!(first_arg.value.kind, ExprKind::Nil) {
                None
            } else {
                match self.eval_val(&first_arg.value)? {
                    GraphVal::Nil => None,
                    v => Some(v),
                }
            }
        } else {
            None
        };
        // Array default `\freqs.kr([220, 330, 440])` (including variable/computed arrays).
        let array_defaults: Option<Vec<f64>> = match &first_val {
            Some(GraphVal::List(items)) => Some(
                items
                    .iter()
                    .take(MAX_DUP_VOICES)
                    .filter_map(|v| self.try_const_num_val(v))
                    .collect(),
            ),
            Some(GraphVal::Sig(Signal::Multi(ids))) => Some(
                ids.iter()
                    .take(MAX_DUP_VOICES)
                    .filter_map(|&id| self.const_val(id))
                    .collect(),
            ),
            _ => None,
        };
        if let Some(vals) = array_defaults {
            let mut chs = Vec::with_capacity(vals.len().max(1));
            for (i, v) in vals.into_iter().enumerate() {
                let name = if i == 0 {
                    ctrl_name.to_owned()
                } else {
                    format!("{ctrl_name}_{i}")
                };
                let mut id = self.push(rate, UgenOp::Param { name, default: v }, span)?;
                if let Some(lag) = lag_secs {
                    let t_id = self.push_const(lag, span)?;
                    id = self.push(
                        rate,
                        UgenOp::Lag {
                            input: id,
                            time: t_id,
                            order: 1,
                        },
                        span,
                    )?;
                }
                chs.push(id);
            }
            return Ok(GraphVal::Sig(match Signal::from_ids(chs) {
                Some(sig) => sig,
                None => Signal::Mono(self.push_const(0.0, span)?),
            }));
        }
        let explicit_default = first_val.as_ref().and_then(|v| self.try_const_num_val(v));
        let default = explicit_default.unwrap_or(match ctrl_name {
            "freq" => 440.0,
            "gate" => 1.0,
            "amp" => 0.25,
            _ => 0.0,
        });
        if let Some(d) = explicit_default {
            if ctrl_name == "freq" {
                self.graph.default_freq = Some(d);
            } else if ctrl_name == "gate" {
                self.graph.default_gate = Some(d);
            }
        }
        let op = match ctrl_name {
            "freq" => UgenOp::Freq,
            "gate" => UgenOp::Gate,
            _ => UgenOp::Param {
                name: ctrl_name.to_owned(),
                default,
            },
        };
        let mut id = self.push(rate, op, span)?;
        if let Some(lag) = lag_secs {
            let t_id = self.push_const(lag, span)?;
            id = self.push(
                rate,
                UgenOp::Lag {
                    input: id,
                    time: t_id,
                    order: 1,
                },
                span,
            )?;
        }
        Ok(GraphVal::Sig(Signal::Mono(id)))
    }
}
