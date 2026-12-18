use super::*;

impl ProgramCompiler {
    pub(super) fn compile_event_pattern(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<EventPatternSpec, Diagnostic> {
        if depth >= MAX_PLAYABLE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: pattern nesting limit exceeded".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        match &expr.kind {
            // `patB <> patA` (`Pchain` operator: left overrides right in SuperCollider).
            ExprKind::Binary {
                op: BinOp::Compose,
                left,
                right,
            } => {
                let base = self.compile_event_pattern(right, depth + 1)?;
                let overrides = self.compile_event_pattern(left, depth + 1)?;
                self.checked_chain_override(base, overrides, expr.span)
            }
            ExprKind::Call { callee, args } => {
                let class = ident_name(callee).unwrap_or("");
                match class {
                    "Pbind" => {
                        let mut spec = EventPatternSpec::default();
                        self.apply_kv_pairs_to_spec(&mut spec, args)?;
                        Ok(spec)
                    }
                    "Pmono" | "PmonoArtic" => {
                        let mut spec = EventPatternSpec {
                            mono: true,
                            articulate: class == "PmonoArtic",
                            ..EventPatternSpec::default()
                        };
                        if let Some(inst_arg) = args.first()
                            && let Some(inst) = self.eval_sym_or_str(&inst_arg.value)
                        {
                            spec.pairs.push((
                                "instrument".to_owned(),
                                ValueStream::Const(PatVal::Sym(inst)),
                            ));
                        }
                        if args.len() > 1 {
                            self.apply_kv_pairs_to_spec(&mut spec, &args[1..])?;
                        }
                        Ok(spec)
                    }
                    "Pdef" => {
                        let name = args
                            .first()
                            .and_then(|a| self.eval_sym_or_str(&a.value))
                            .unwrap_or_default();
                        if let Some(inner) = args.get(1) {
                            let mut spec = self.compile_event_pattern(&inner.value, depth + 1)?;
                            if let Some(&q) = self.jit.pdef_quants.get(&name) {
                                spec.quant = Some(q);
                            }
                            self.insert_pdef(name, spec.clone(), expr.span)?;
                            Ok(spec)
                        } else {
                            Ok(self.jit.pdefs.get(&name).cloned().unwrap_or_default())
                        }
                    }
                    "Pdefn" => {
                        if let Some(name) =
                            args.first().and_then(|a| self.eval_sym_or_str(&a.value))
                            && let Some(val_arg) = args.get(1)
                        {
                            let stream = self.compile_value_stream(&val_arg.value, 0)?;
                            self.insert_pdefn(name.clone(), stream, expr.span)?;
                            self.post(format!("-> Pdefn('{name}')"));
                        }
                        Ok(EventPatternSpec::default())
                    }
                    "Pbindef" => {
                        let name = args
                            .first()
                            .and_then(|a| self.eval_sym_or_str(&a.value))
                            .unwrap_or_default();
                        let mut spec = self.jit.pdefs.get(&name).cloned().unwrap_or_default();
                        if args.len() > 1 {
                            self.apply_kv_pairs_to_spec(&mut spec, &args[1..])?;
                        }
                        if let Some(&q) = self.jit.pdef_quants.get(&name) {
                            spec.quant = Some(q);
                        }
                        self.insert_pdef(name, spec.clone(), expr.span)?;
                        Ok(spec)
                    }
                    "Pchain" => {
                        // In SC `Pchain(override1, override2, ..., base)` evaluates rightmost first.
                        let mut acc = EventPatternSpec::default();
                        for arg in args.iter().rev() {
                            let next = self.compile_event_pattern(&arg.value, depth + 1)?;
                            acc = self.checked_chain_override(acc, next, expr.span)?;
                        }
                        Ok(acc)
                    }
                    "Pfindur" => {
                        let dur = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0)
                            .max(0.125);
                        let mut spec = if let Some(inner) = args.get(1) {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        spec.max_dur = Some(dur);
                        Ok(spec)
                    }
                    "Pfin" => {
                        let count = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0)
                            .clamp(0.0, 512.0) as usize;
                        let mut spec = if let Some(inner) = args.get(1) {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        spec.max_events = Some(count);
                        Ok(spec)
                    }
                    "Psync" => {
                        let mut spec = if let Some(inner) = args.first() {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        let quant = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0);
                        let maxdur = args
                            .get(2)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num());
                        spec.quant = Some(quant);
                        if let Some(md) = maxdur {
                            spec.max_dur = Some(md);
                        }
                        Ok(spec)
                    }
                    "Pbindf" => {
                        let base = if let Some(inner) = args.first() {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        if args.len() > 1 {
                            let mut overrides = EventPatternSpec::default();
                            self.apply_kv_pairs_to_spec(&mut overrides, &args[1..])?;
                            self.checked_chain_override(base, overrides, expr.span)
                        } else {
                            Ok(base)
                        }
                    }
                    "Padd" | "Pmul" | "Pset" | "Paddp" | "Pmulp" | "Psetp" => {
                        let key = args
                            .first()
                            .and_then(|a| self.eval_sym_or_str(&a.value))
                            .unwrap_or_else(|| "mtranspose".to_owned());
                        let val_stream = args
                            .get(1)
                            .map(|a| self.compile_value_stream(&a.value, depth + 1))
                            .transpose()?
                            .unwrap_or(ValueStream::Const(PatVal::Num(0.0)));
                        let mut base = if let Some(inner) = args.get(2) {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        let combined = match class {
                            "Padd" | "Paddp" => {
                                if let Some(existing) =
                                    base.pairs.iter().rev().find(|(k, _)| k == &key)
                                {
                                    ValueStream::Binary {
                                        op: StreamBinOp::Add,
                                        left: Box::new(existing.1.clone()),
                                        right: Box::new(val_stream),
                                    }
                                } else {
                                    val_stream
                                }
                            }
                            "Pmul" | "Pmulp" => {
                                if let Some(existing) =
                                    base.pairs.iter().rev().find(|(k, _)| k == &key)
                                {
                                    ValueStream::Binary {
                                        op: StreamBinOp::Mul,
                                        left: Box::new(existing.1.clone()),
                                        right: Box::new(val_stream),
                                    }
                                } else {
                                    val_stream
                                }
                            }
                            _ => val_stream,
                        };
                        Self::ensure_stream(&combined, expr.span)?;
                        if let Some(slot) = base.pairs.iter_mut().rev().find(|(k, _)| k == &key) {
                            slot.1 = combined;
                        } else {
                            base.pairs.push((key, combined));
                        }
                        Self::ensure_pattern_spec(&base, expr.span)?;
                        Ok(base)
                    }
                    "Ppar" | "Ptpar" => {
                        if let Some(list_arg) = args.first()
                            && let ExprKind::Array(items) = &list_arg.value.kind
                        {
                            let pat_expr = if class == "Ptpar" {
                                items.get(1)
                            } else {
                                items.first()
                            };
                            if let Some(e) = pat_expr {
                                return self.compile_event_pattern(e, depth + 1);
                            }
                        }
                        Ok(EventPatternSpec::default())
                    }
                    "Pseq" | "Pn" => {
                        if class == "Pn" {
                            if let Some(inner) = args.first() {
                                return self.compile_event_pattern(&inner.value, depth + 1);
                            }
                        } else if let Some(list_arg) = args.first() {
                            if let ExprKind::Array(items) = &list_arg.value.kind {
                                if let Some(first) = items.first() {
                                    return self.compile_event_pattern(first, depth + 1);
                                }
                            } else if let Ok(TopVal::Array(items)) =
                                self.eval_top_value(&list_arg.value)
                                && let Some(TopVal::EventPattern(spec)) = items.first()
                            {
                                return Ok(spec.clone());
                            }
                        }
                        Err(Diagnostic {
                            message: format!("supercollider: `{class}` contains no event pattern"),
                            offset: Some(expr.span.start),
                        })
                    }
                    "Pstretch" | "Pstretchp" => {
                        let scale = args
                            .first()
                            .map(|a| self.compile_value_stream(&a.value, depth + 1))
                            .transpose()?
                            .unwrap_or(ValueStream::Const(PatVal::Num(1.0)));
                        let mut base = if let Some(inner) = args.get(1) {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        let dur_stream = if let Some(existing) =
                            base.pairs.iter().rev().find(|(k, _)| k == "dur")
                        {
                            ValueStream::Binary {
                                op: StreamBinOp::Mul,
                                left: Box::new(existing.1.clone()),
                                right: Box::new(scale),
                            }
                        } else {
                            scale
                        };
                        Self::ensure_stream(&dur_stream, expr.span)?;
                        if let Some(slot) = base.pairs.iter_mut().rev().find(|(k, _)| k == "dur") {
                            slot.1 = dur_stream;
                        } else {
                            base.pairs.push(("dur".to_owned(), dur_stream));
                        }
                        Self::ensure_pattern_spec(&base, expr.span)?;
                        Ok(base)
                    }
                    "PfadeIn" | "PfadeOut" => {
                        let mut base = if let Some(inner) = args.first() {
                            self.compile_event_pattern(&inner.value, depth + 1)?
                        } else {
                            EventPatternSpec::default()
                        };
                        let fade_time = args
                            .get(1)
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(1.0)
                            .max(1e-4);
                        let is_in = class == "PfadeIn";
                        let ramp = ValueStream::LinMap {
                            inner: Box::new(ValueStream::Time {
                                repeats: usize::MAX,
                            }),
                            srclo: 0.0,
                            srchi: fade_time,
                            dstlo: if is_in { 0.0 } else { 1.0 },
                            dsthi: if is_in { 1.0 } else { 0.0 },
                            src_exp: false,
                            dst_exp: false,
                        };
                        let amp_stream = if let Some(existing) =
                            base.pairs.iter().rev().find(|(k, _)| k == "amp")
                        {
                            ValueStream::Binary {
                                op: StreamBinOp::Mul,
                                left: Box::new(existing.1.clone()),
                                right: Box::new(ramp),
                            }
                        } else {
                            ValueStream::Binary {
                                op: StreamBinOp::Mul,
                                left: Box::new(ValueStream::Const(PatVal::Num(0.2))),
                                right: Box::new(ramp),
                            }
                        };
                        Self::ensure_stream(&amp_stream, expr.span)?;
                        if let Some(slot) = base.pairs.iter_mut().rev().find(|(k, _)| k == "amp") {
                            slot.1 = amp_stream;
                        } else {
                            base.pairs.push(("amp".to_owned(), amp_stream));
                        }
                        Self::ensure_pattern_spec(&base, expr.span)?;
                        Ok(base)
                    }
                    "Psym" => {
                        // Resolve first referenced Pdef symbol for event-pattern compilation.
                        let syms = args
                            .first()
                            .map(|a| self.compile_value_stream(&a.value, depth + 1))
                            .transpose()?;
                        if let Some(stream) = syms {
                            let mut cur =
                                crate::pattern::StreamCursor::new(stream, &mut self.pat_rng);
                            let empty = HashMap::new();
                            for _ in 0..16 {
                                if let Some(PatVal::Sym(name)) =
                                    cur.next(&empty, 0.0, &mut self.pat_rng)
                                    && let Some(spec) = self.jit.pdefs.get(&name).cloned()
                                {
                                    return Ok(spec);
                                }
                            }
                        }
                        Ok(EventPatternSpec::default())
                    }
                    "Pfx" | "Pfxb" => {
                        if let Some(fx_arg) = args.get(1)
                            && let Some(fx_name) = self.eval_sym_or_str(&fx_arg.value)
                            && let Some(def) = self.synth_defs.get(&fx_name).cloned()
                        {
                            let mut params = Vec::new();
                            let mut k = 2;
                            while k + 1 < args.len() {
                                if let Some(pk) = self.eval_sym_or_str(&args[k].value)
                                    && let Some(pv) =
                                        self.eval_top_value(&args[k + 1].value)?.as_num()
                                {
                                    params.push((pk, pv));
                                }
                                k += 2;
                            }
                            self.server.create_synth(
                                fx_name,
                                def.graph,
                                params,
                                None,
                                AddAction::AddToTail,
                            );
                        }
                        if let Some(inner) = args.first() {
                            self.compile_event_pattern(&inner.value, depth + 1)
                        } else {
                            Ok(EventPatternSpec::default())
                        }
                    }
                    "Pgroup" | "Pbus" | "Plambda" => {
                        if let Some(inner) = args.first() {
                            self.compile_event_pattern(&inner.value, depth + 1)
                        } else {
                            Ok(EventPatternSpec::default())
                        }
                    }
                    _ => Err(Diagnostic {
                        message: format!("supercollider: unsupported pattern `{class}`"),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                // `Pbind.new(...)` / `Pdef(\x).quant_(4)`
                if method == "new" {
                    let call = Expr {
                        kind: ExprKind::Call {
                            callee: receiver.clone(),
                            args: args.clone(),
                        },
                        span: expr.span,
                    };
                    return self.compile_event_pattern(&call, depth + 1);
                }
                let mut spec = self.compile_event_pattern(receiver, depth + 1)?;
                match method.as_str() {
                    "quant" | "quant_" => {
                        if let Some(q) = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                        {
                            spec.quant = Some(q);
                        }
                    }
                    "fin" => {
                        let count = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0)
                            .clamp(0.0, 512.0) as usize;
                        spec.max_events = Some(count);
                    }
                    "finDur" => {
                        let dur = args
                            .first()
                            .and_then(|a| self.eval_top_value(&a.value).ok())
                            .and_then(|v| v.as_num())
                            .unwrap_or(4.0)
                            .max(0.125);
                        spec.max_dur = Some(dur);
                    }
                    "trace" => {}
                    _ => {}
                }
                Ok(spec)
            }
            ExprKind::Ident(name) => match self.vars.get(name).cloned() {
                Some(TopVal::EventPattern(spec)) => Ok(spec),
                Some(TopVal::Expr(inner)) => self.compile_event_pattern(&inner, depth + 1),
                _ => Err(Diagnostic {
                    message: format!("supercollider: unknown pattern variable `{name}`"),
                    offset: Some(expr.span.start),
                }),
            },
            ExprKind::EnvVar(name) => match self.env_vars.get(name).cloned() {
                Some(TopVal::EventPattern(spec)) => Ok(spec),
                Some(TopVal::Expr(inner)) => self.compile_event_pattern(&inner, depth + 1),
                _ => Err(Diagnostic {
                    message: format!("supercollider: unknown pattern variable `~{name}`"),
                    offset: Some(expr.span.start),
                }),
            },
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.compile_event_pattern(inner, depth + 1),
                _ => Ok(EventPatternSpec::default()),
            },
            _ => Err(Diagnostic {
                message: "supercollider: expected a Pbind/Pmono/Pdef pattern".to_owned(),
                offset: Some(expr.span.start),
            }),
        }
    }

    fn checked_chain_override(
        &self,
        base: EventPatternSpec,
        overrides: EventPatternSpec,
        span: Span,
    ) -> Result<EventPatternSpec, Diagnostic> {
        if base.pairs.len().saturating_add(overrides.pairs.len()) > MAX_PATTERN_PAIRS {
            return Err(value_limit_err(span));
        }
        let total_nodes = base
            .stream_node_count_capped(MAX_PATTERN_STREAM_NODES + 1)
            .saturating_add(overrides.stream_node_count_capped(MAX_PATTERN_STREAM_NODES + 1));
        if total_nodes > MAX_PATTERN_STREAM_NODES {
            return Err(value_limit_err(span));
        }
        Ok(base.chain_override(overrides))
    }

    pub(super) fn apply_kv_pairs_to_spec(
        &mut self,
        spec: &mut EventPatternSpec,
        args: &[Arg],
    ) -> Result<(), Diagnostic> {
        // Support `Pbind(*[instrument: \gabberkick, amp: 0.2, ...])` splat array syntax!
        if args.len() == 1
            && let ExprKind::Unary {
                op: UnaryOp::Splat,
                expr: inner,
            } = &args[0].value.kind
            && let ExprKind::Array(items) = &inner.kind
        {
            let unpacked: Vec<Arg> = items
                .iter()
                .map(|e| Arg {
                    name: None,
                    value: e.clone(),
                    span: e.span,
                })
                .collect();
            return self.apply_kv_pairs_to_spec(spec, &unpacked);
        }
        let mut i = 0;
        while i + 1 < args.len() {
            // Multi-key tuple binding: `[\freq, \dur], Pseq([[440, 0.5], [\, 1]], inf)`
            // Draw the tuple stream once under a hidden key so every projected key reads
            // from the same drawn tuple instead of advancing independent cursors.
            if let ExprKind::Array(key_exprs) = &args[i].value.kind {
                let keys: Vec<String> = key_exprs
                    .iter()
                    .filter_map(|e| self.eval_sym_or_str(e))
                    .collect();
                let stream = self.compile_value_stream(&args[i + 1].value, 0)?;
                // Remove any earlier entries for the projected keys so `hidden_key` is always
                // evaluated before every projection in the same event.
                for key in &keys {
                    spec.pairs.retain(|(k, _)| k != key);
                }
                let hidden_key = format!("__tuple_{}", spec.pairs.len());
                spec.pairs.push((hidden_key.clone(), stream));
                for (k_idx, key) in keys.into_iter().enumerate() {
                    let src_key = hidden_key.clone();
                    let proj = ValueStream::Func {
                        func: Arc::new(move |ev, _, _, _| match ev.get(&src_key) {
                            Some(PatVal::Array(arr)) => arr
                                .get(k_idx)
                                .cloned()
                                .map(|v| match v {
                                    PatVal::Sym(s) if s.is_empty() => PatVal::Rest(0.0),
                                    other => other,
                                })
                                .unwrap_or(PatVal::Num(0.0)),
                            Some(other) => other.clone(),
                            None => PatVal::Num(0.0),
                        }),
                        repeats: usize::MAX,
                        input: None,
                    };
                    spec.pairs.push((key, proj));
                }
                Self::ensure_pattern_spec(spec, args[i].span)?;
                i += 2;
                continue;
            }
            let key = self
                .eval_sym_or_str(&args[i].value)
                .ok_or_else(|| Diagnostic {
                    message: "supercollider: Pbind keys must be symbols".to_owned(),
                    offset: Some(args[i].span.start),
                })?;
            let stream = self.compile_value_stream(&args[i + 1].value, 0)?;
            if let Some(existing) = spec.pairs.iter_mut().find(|(k, _)| k == &key) {
                existing.1 = stream;
            } else {
                spec.pairs.push((key, stream));
            }
            Self::ensure_pattern_spec(spec, args[i].span)?;
            i += 2;
        }
        Ok(())
    }
}
