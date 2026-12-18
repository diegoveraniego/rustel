use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn eval_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        // Named control shorthand: `\freq.kr(440)`, `\cutoff.kr(1200, 0.1)`, `\freqs.kr([220, 330])`, `\trig.tr(0)`.
        if let ExprKind::Symbol(ctrl_name) = &receiver.kind
            && matches!(method, "kr" | "ar" | "ir" | "tr")
        {
            return self.compile_named_control(ctrl_name, method, args, span);
        }
        // `NamedControl.kr(\cutoff, 1200, 0.1)` / `.ar` / `.ir` / `.tr`
        if ident_name(receiver) == Some("NamedControl")
            && matches!(method, "kr" | "ar" | "ir" | "tr")
        {
            let ctrl_name = args
                .first()
                .and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "ctrl".to_owned());
            let rest = if args.len() > 1 { &args[1..] } else { &[] };
            return self.compile_named_control(&ctrl_name, method, rest, span);
        }

        // Cross-proxy Ndef lookup: `Ndef.kr(\lfo, ch)`, `Ndef.ar(\mod, ch)`, `Ndef(\lfo).kr(ch)`, `Ndef(\mod).ar(ch)`
        if matches!(method, "kr" | "ar") {
            let ndef_ref: Option<(String, usize)> = if ident_name(receiver) == Some("Ndef") {
                args.first()
                    .and_then(|a| match &a.value.kind {
                        ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .map(|name| {
                        let ch = clamp_count(
                            args.get(1)
                                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                                .unwrap_or(1.0),
                            1,
                            16,
                            1,
                        );
                        (name, ch)
                    })
            } else if let ExprKind::Call {
                callee,
                args: c_args,
            } = &receiver.kind
                && ident_name(callee) == Some("Ndef")
            {
                c_args
                    .first()
                    .and_then(|a| match &a.value.kind {
                        ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .map(|name| {
                        let ch = clamp_count(
                            args.first()
                                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                                .unwrap_or(1.0),
                            1,
                            16,
                            1,
                        );
                        (name, ch)
                    })
            } else {
                None
            };
            if let Some((proxy_name, ch_count)) = ndef_ref {
                let rate = if method == "ar" {
                    Rate::Audio
                } else {
                    Rate::Control
                };
                let mut ids = Vec::with_capacity(ch_count);
                for ch in 0..ch_count {
                    let id = self.push(
                        rate,
                        UgenOp::Param {
                            name: format!("__ndef_{method}_{ch}_{proxy_name}"),
                            default: 0.0,
                        },
                        span,
                    )?;
                    ids.push(id);
                }
                return Ok(GraphVal::Sig(match Signal::from_ids(ids) {
                    Some(s) => s,
                    None => Signal::Mono(self.push_const(0.0, span)?),
                }));
            }
        }

        // `Env.perc(...).ar(doneAction: 2)`, `Env.asr(...).kr(2, gate)`, or `envVar.kr(2, gate)`.
        if matches!(method, "ar" | "kr") {
            let env_val = if is_env_expr(receiver) {
                Some(*EnvVal::new(self.parse_env_shape_in_graph(receiver)?))
            } else if let Some(name) = ident_name(receiver)
                && let Some(GraphVal::Env(ev)) = self.lookup_var(name, receiver.span)?
            {
                Some(*ev)
            } else {
                None
            };
            if let Some(ev) = env_val {
                let sig = self.emit_env_method_gen(ev, method, args, span)?;
                return Ok(GraphVal::Sig(sig));
            }
        }

        // `{ ... }.dup(N)`
        if method == "dup" && matches!(receiver.kind, ExprKind::Block { .. }) {
            let count = clamp_count(
                args.first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(2.0),
                1,
                MAX_DUP_VOICES,
                2,
            );
            return self.eval_dup(receiver, count, span);
        }

        // Class helpers inside UGen graphs: `Env.*`, `Done.*`, `Mix.fill`, `Array.fill/series/geom`.
        if let Some(class_name) = ident_name(receiver)
            && class_name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
        {
            match (class_name, method) {
                (
                    "Env",
                    "new" | "perc" | "adsr" | "asr" | "linen" | "triangle" | "sine" | "newClear"
                    | "xyc" | "pairs" | "dadsr" | "circle" | "step" | "cutoff",
                ) => {
                    let env_expr = Expr {
                        kind: ExprKind::MethodCall {
                            receiver: Box::new(receiver.clone()),
                            method: method.to_owned(),
                            args: args.to_vec(),
                        },
                        span,
                    };
                    let shape = self.parse_env_shape_in_graph(&env_expr)?;
                    return Ok(GraphVal::Env(EnvVal::new(shape)));
                }
                ("LocalBuf", "newFrom") => {
                    let vals = args
                        .first()
                        .map(|a| self.extract_const_array(&a.value))
                        .unwrap_or_default();
                    let samples: Vec<f32> = vals.into_iter().map(|v| v as f32).collect();
                    let bufnum = self.server.alloc_buffer(|id| BufferRequest::Collection {
                        bufnum: id,
                        samples,
                        channels: 1,
                    });
                    return Ok(GraphVal::Sig(Signal::Mono(
                        self.push_const(bufnum as f64, span)?,
                    )));
                }
                ("Control", "names") => {
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                ("Control", "kr" | "ar" | "ir") => {
                    if let Some(arg0) = args.first() {
                        return self.eval_val(&arg0.value);
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                ("Done", _) => {
                    let code = match method {
                        "none" => 0.0,
                        "pauseSelf" => 1.0,
                        "freeSelf" => 2.0,
                        "freeSelfAndPrev" => 3.0,
                        "freeSelfAndNext" => 4.0,
                        "freeSelfAndFreeAllInPrev" => 5.0,
                        "freeSelfAndFreeAllInNext" => 6.0,
                        "freeSelfToHead" => 7.0,
                        "freeSelfToTail" => 8.0,
                        "freeSelfPausePrev" => 9.0,
                        "freeSelfPauseNext" => 10.0,
                        "freeSelfAndDeepFreePrev" => 11.0,
                        "freeSelfAndDeepFreeNext" => 12.0,
                        "freeAllInGroup" => 13.0,
                        "freeGroup" | "freeEnclosingGroup" => 14.0,
                        _ => 2.0,
                    };
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(code, span)?)));
                }
                ("Array", "fill") => {
                    let raw_count = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    if raw_count.is_finite() && raw_count > MAX_DUP_VOICES as f64 {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: Array.fill count {} exceeds voice limit ({MAX_DUP_VOICES})",
                                raw_count as usize
                            ),
                            offset: Some(span.start),
                        });
                    }
                    let count = clamp_count(raw_count, 0, MAX_DUP_VOICES, 0);
                    let mut out = Vec::with_capacity(count);
                    if let Some(fn_arg) = args.get(1) {
                        let func = self.eval_val(&fn_arg.value)?;
                        let is_callable =
                            matches!(func, GraphVal::Closure { .. } | GraphVal::Composed(_, _));
                        if !is_callable {
                            let elem_w = graph_val_weight(&func);
                            if count > 0
                                && (1usize.saturating_add(elem_w.saturating_mul(count))
                                    > MAX_EVAL_VALUES
                                    || graph_val_depth(&func) >= MAX_GRAPH_VAL_DEPTH)
                            {
                                return Err(value_limit_err(span));
                            }
                            self.charge_budget(elem_w.saturating_mul(count), span)?;
                            for i in 0..count {
                                let _ = self.push_const(i as f64, span)?;
                                out.push(func.clone());
                            }
                        } else {
                            let mut weight = 1usize;
                            for i in 0..count {
                                let idx_val =
                                    GraphVal::Sig(Signal::Mono(self.push_const(i as f64, span)?));
                                let item =
                                    self.call_graph_val(func.clone(), vec![idx_val], span)?;
                                weight = weight.saturating_add(graph_val_weight(&item));
                                if weight > MAX_EVAL_VALUES
                                    || graph_val_depth(&item) >= MAX_GRAPH_VAL_DEPTH
                                {
                                    return Err(value_limit_err(span));
                                }
                                out.push(item);
                            }
                        }
                    }
                    return Ok(GraphVal::List(out));
                }
                ("Array", "series") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0)
                        .clamp(0.0, 64.0) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let step = args
                        .get(2)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let mut out = Vec::with_capacity(size);
                    for i in 0..size {
                        let id = self.push_const(start + step * i as f64, span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                    }
                    return Ok(GraphVal::List(out));
                }
                ("Array", "geom") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0)
                        .clamp(0.0, MAX_DUP_VOICES as f64) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let grow = args
                        .get(2)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(2.0);
                    let mut out = Vec::with_capacity(size);
                    for i in 0..size {
                        let id = self.push_const(start * libm::pow(grow, i as f64), span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                    }
                    return Ok(GraphVal::List(out));
                }
                ("Array", "rand" | "exprand") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0)
                        .clamp(0.0, MAX_DUP_VOICES as f64) as usize;
                    let lo = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(if method == "exprand" { 0.01 } else { 0.0 });
                    let hi = args
                        .get(2)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let mut out = Vec::with_capacity(size);
                    for _ in 0..size {
                        let v = if method == "exprand" {
                            self.rng.exprange(lo, hi)
                        } else {
                            self.rng.range(lo, hi)
                        };
                        let id = self.push_const(v, span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                    }
                    return Ok(GraphVal::List(out));
                }
                ("Array", "interpolation") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0)
                        .clamp(0.0, MAX_DUP_VOICES as f64) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let end = args
                        .get(2)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let mut out = Vec::with_capacity(size);
                    for i in 0..size {
                        let t = if size <= 1 {
                            0.0
                        } else {
                            i as f64 / (size - 1) as f64
                        };
                        let id = self.push_const(start + (end - start) * t, span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                    }
                    return Ok(GraphVal::List(out));
                }
                ("Mix", "new" | "ar" | "kr") => {
                    let rate = if method == "kr" {
                        Rate::Control
                    } else {
                        Rate::Audio
                    };
                    if let Some(arg0) = args.first() {
                        let val = self.eval_val(&arg0.value)?;
                        let sig = self.mix_graph_val(val, rate, span)?;
                        return Ok(GraphVal::Sig(sig));
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                ("RunningSum", "rms") => {
                    let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                    let numsamp = clamp_count(
                        args.get(1)
                            .and_then(|a| self.eval_const_num_in_graph(&a.value))
                            .unwrap_or(40.0),
                        1,
                        65_536,
                        40,
                    );
                    let sq = self.map_unary_at(&input, Rate::Audio, span, |i| UgenOp::Mul(i, i))?;
                    let sum =
                        self.map_unary_at(&sq, Rate::Audio, span, |i| UgenOp::RunningSum {
                            input: i,
                            num_samples: numsamp,
                        })?;
                    let inv_n = self.push_const(1.0 / numsamp as f64, span)?;
                    let mean =
                        self.map_unary_at(&sum, Rate::Audio, span, |s| UgenOp::Mul(s, inv_n))?;
                    let rms = self.map_unary_at(&mean, Rate::Audio, span, UgenOp::Sqrt)?;
                    return Ok(GraphVal::Sig(rms));
                }
                ("Mix", "fill" | "arFill" | "krFill") => {
                    let raw_count = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    if raw_count.is_finite() && raw_count > MAX_DUP_VOICES as f64 {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: Mix.fill count {} exceeds voice limit ({MAX_DUP_VOICES})",
                                raw_count as usize
                            ),
                            offset: Some(span.start),
                        });
                    }
                    let count = clamp_count(raw_count, 0, MAX_DUP_VOICES, 0);
                    if count == 0 {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    }
                    let mut channels: Vec<Vec<usize>> = Vec::new();
                    if let Some(fn_arg) = args.get(1) {
                        let func = self.eval_val(&fn_arg.value)?;
                        for i in 0..count {
                            let idx_val =
                                GraphVal::Sig(Signal::Mono(self.push_const(i as f64, span)?));
                            let item = match &func {
                                GraphVal::Closure { .. } | GraphVal::Composed(_, _) => {
                                    self.call_graph_val(func.clone(), vec![idx_val], span)?
                                }
                                other => other.clone(),
                            };
                            if let Some(sig) = item.into_signal() {
                                let chs = sig.channels();
                                if !chs.is_empty() {
                                    channels.push(chs);
                                }
                            }
                        }
                    }
                    if channels.is_empty() {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    }
                    let width = channels.iter().map(Vec::len).max().unwrap_or(0);
                    if width == 0 {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    }
                    let mut summed = Vec::with_capacity(width.min(crate::ugen::MAX_GRAPH_NODES));
                    for ch in 0..width {
                        let mut acc = channels[0][ch % channels[0].len()];
                        for voice_chs in channels.iter().skip(1) {
                            let next = voice_chs[ch % voice_chs.len()];
                            acc = self.push(Rate::Audio, UgenOp::Add(acc, next), span)?;
                        }
                        summed.push(acc);
                    }
                    return Ok(GraphVal::Sig(match Signal::from_ids(summed) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    }));
                }
                _ => {}
            }
            let rate = match method {
                "ar" => Rate::Audio,
                "kr" => Rate::Control,
                "ir" | "new" => Rate::Scalar,
                _ => {
                    return Err(Diagnostic {
                        message: format!(
                            "supercollider: unsupported rate/method `.{method}` on `{class_name}`"
                        ),
                        offset: Some(span.start),
                    });
                }
            };
            return Ok(GraphVal::Sig(
                self.eval_ugen_ctor(class_name, rate, args, span)?,
            ));
        }

        // `n.do { |i| ... }` loop mutating locals in current scope.
        if method == "do" {
            let count = self
                .eval_const_num_in_graph(receiver)
                .unwrap_or(0.0)
                .clamp(0.0, 64.0) as usize;
            if let Some(block_arg) = args.first()
                && let ExprKind::Block { params, body } = &block_arg.value.kind
            {
                for i in 0..count {
                    if let Some(first_param) = params.first() {
                        let idx_id = self.push_const(i as f64, first_param.span)?;
                        self.locals.insert(
                            first_param.name.clone(),
                            GraphVal::Sig(Signal::Mono(idx_id)),
                        );
                    }
                    let _ = self.eval_stmt_list(body, block_arg.span)?;
                }
            }
            return Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(count as f64, span)?,
            )));
        }

        // `arr.collect { |x, i| ... }` / `arr.collectAs(_.digit, Array)` inside a UGen graph.
        if method == "collect" || method == "collectAs" {
            let recv_val = self.eval_val(receiver)?;
            let items = match recv_val {
                GraphVal::List(items) => items,
                GraphVal::Str(s) => s
                    .chars()
                    .take(MAX_DUP_VOICES)
                    .map(|c| GraphVal::Str(c.to_string()))
                    .collect(),
                GraphVal::Sig(sig) => sig
                    .channels()
                    .into_iter()
                    .map(|id| GraphVal::Sig(Signal::Mono(id)))
                    .collect(),
                other => vec![other],
            };
            if let Some(block_arg) = args.first() {
                let is_partial = !matches!(block_arg.value.kind, ExprKind::Block { .. })
                    && eval::expr_mentions_name(&block_arg.value, "_", None, 0);
                let mut out = Vec::with_capacity(items.len().min(MAX_EVAL_VALUES));
                let mut weight = 1usize;
                if is_partial {
                    // Partial application expression like `_.digit` or `_.midicps`
                    for item in items {
                        let saved = self.locals.insert("_".to_owned(), item);
                        let res = self.eval_val(&block_arg.value);
                        match saved {
                            Some(prev) => {
                                self.locals.insert("_".to_owned(), prev);
                            }
                            None => {
                                self.locals.remove("_");
                            }
                        }
                        let val = res?;
                        weight = weight.saturating_add(graph_val_weight(&val));
                        if weight > MAX_EVAL_VALUES || graph_val_depth(&val) >= MAX_GRAPH_VAL_DEPTH
                        {
                            return Err(value_limit_err(span));
                        }
                        out.push(val);
                    }
                } else {
                    let func = self.eval_val(&block_arg.value)?;
                    let is_callable =
                        matches!(func, GraphVal::Closure { .. } | GraphVal::Composed(_, _));
                    if !is_callable {
                        let elem_w = graph_val_weight(&func);
                        if !items.is_empty()
                            && (1usize.saturating_add(elem_w.saturating_mul(items.len()))
                                > MAX_EVAL_VALUES
                                || graph_val_depth(&func) >= MAX_GRAPH_VAL_DEPTH)
                        {
                            return Err(value_limit_err(span));
                        }
                        self.charge_budget(elem_w.saturating_mul(items.len()), span)?;
                        for _ in items {
                            out.push(func.clone());
                        }
                    } else {
                        for (i, item) in items.into_iter().enumerate() {
                            let idx_val =
                                GraphVal::Sig(Signal::Mono(self.push_const(i as f64, span)?));
                            let val =
                                self.call_graph_val(func.clone(), vec![item, idx_val], span)?;
                            weight = weight.saturating_add(graph_val_weight(&val));
                            if weight > MAX_EVAL_VALUES
                                || graph_val_depth(&val) >= MAX_GRAPH_VAL_DEPTH
                            {
                                return Err(value_limit_err(span));
                            }
                            out.push(val);
                        }
                    }
                }
                return Ok(GraphVal::List(out));
            }
            return checked_list(items, span);
        }

        if matches!(method, "all" | "clear") {
            return self.eval_val(receiver);
        }

        if method == "flop" {
            let recv_val = self.eval_val(receiver)?;
            if let GraphVal::List(rows) = recv_val {
                let expanded: Vec<Vec<GraphVal>> = rows
                    .into_iter()
                    .map(|r| match r {
                        GraphVal::List(xs) => xs,
                        other => vec![other],
                    })
                    .collect();
                let max_len = expanded.iter().map(Vec::len).max().unwrap_or(0).min(64);
                let max_w = expanded
                    .iter()
                    .flatten()
                    .map(graph_val_weight)
                    .max()
                    .unwrap_or(1);
                if max_w.saturating_mul(expanded.len()).saturating_mul(max_len) > MAX_EVAL_VALUES {
                    return Err(Diagnostic {
                        message: "supercollider: expression value limit exceeded".to_owned(),
                        offset: Some(span.start),
                    });
                }
                let mut out = Vec::with_capacity(max_len);
                for col in 0..max_len {
                    let mut tuple = Vec::with_capacity(expanded.len());
                    for row in &expanded {
                        if !row.is_empty() {
                            tuple.push(row[col % row.len()].clone());
                        }
                    }
                    out.push(GraphVal::List(tuple));
                }
                return checked_list(out, span);
            }
            return Ok(recv_val);
        }

        if method == "size" {
            let recv_val = self.eval_val(receiver)?;
            let n = match recv_val {
                GraphVal::List(items) => items.len(),
                GraphVal::Sig(Signal::Multi(chs)) => chs.len(),
                GraphVal::Str(s) => s.len(),
                _ => 1,
            };
            return Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(n as f64, span)?,
            )));
        }

        if matches!(method, "at" | "wrapAt" | "clipAt") {
            let recv_val = self.eval_val(receiver)?;
            let raw = args
                .first()
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(0.0)
                .clamp(-1e15, 1e15) as i64;
            let pick_idx = |len: usize| -> usize {
                if len == 0 {
                    return 0;
                }
                let l = len as i64;
                match method {
                    "clipAt" => raw.clamp(0, l - 1) as usize,
                    _ => raw.rem_euclid(l) as usize,
                }
            };
            return match recv_val {
                GraphVal::List(items) if !items.is_empty() => {
                    Ok(items[pick_idx(items.len())].clone())
                }
                GraphVal::Sig(Signal::Multi(chs)) if !chs.is_empty() => {
                    Ok(GraphVal::Sig(Signal::Mono(chs[pick_idx(chs.len())])))
                }
                GraphVal::Str(s) if !s.is_empty() => {
                    let chars: Vec<char> = s.chars().collect();
                    Ok(GraphVal::Str(chars[pick_idx(chars.len())].to_string()))
                }
                other => Ok(other),
            };
        }

        if method == "digit" {
            let recv_val = self.eval_val(receiver)?;
            let d = match recv_val {
                GraphVal::Str(s) => {
                    s.chars().next().and_then(|c| c.to_digit(10)).unwrap_or(0) as f64
                }
                GraphVal::Sig(sig) => self.const_val(sig.first()).unwrap_or(0.0),
                _ => 0.0,
            };
            return Ok(GraphVal::Sig(Signal::Mono(self.push_const(d, span)?)));
        }

        if method == "rewriteString" {
            let recv_val = self.eval_val(receiver)?;
            let mut cur = match recv_val {
                GraphVal::Str(s) => s,
                _ => "0".to_owned(),
            };
            let level = args
                .get(1)
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(4.0)
                .clamp(0.0, 10.0) as usize;
            // Sturmian/L-system string rewriting (bounded to 64 UTF-8 bytes)
            for _ in 0..level {
                let mut next = String::with_capacity(cur.len().saturating_mul(2).min(64));
                for ch in cur.chars() {
                    let (piece, add_len) = match ch {
                        '0' => ("01", 2),
                        '1' => ("0", 1),
                        other => {
                            let len = other.len_utf8();
                            if next.len().saturating_add(len) > 64 {
                                break;
                            }
                            next.push(other);
                            continue;
                        }
                    };
                    if next.len().saturating_add(add_len) > 64 {
                        break;
                    }
                    next.push_str(piece);
                }
                cur = next;
                if cur.len() >= 64 {
                    cur.truncate(cur.floor_char_boundary(64));
                    break;
                }
            }
            return Ok(GraphVal::Str(cur));
        }

        // `func.value(args)` / `func.(args)`
        if method == "value" {
            let func = self.eval_val(receiver)?;
            let mut arg_vals = Vec::with_capacity(args.len());
            for a in args {
                arg_vals.push(self.eval_val(&a.value)?);
            }
            return self.call_graph_val(func, arg_vals, span);
        }

        if method == "coin" {
            let prob = self.eval_const_num_in_graph(receiver).unwrap_or(0.5);
            return Ok(GraphVal::Bool(self.rng.unit() < prob));
        }

        if method == "rrand" || method == "exprand" {
            let lo = self.eval_const_num_in_graph(receiver).unwrap_or(0.0);
            let hi = args
                .first()
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(1.0);
            let val = if method == "exprand" {
                self.rng.exprange(lo, hi)
            } else {
                self.rng.range(lo, hi)
            };
            return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
        }

        if matches!(method, "postln" | "post" | "poll") {
            return self.eval_val(receiver);
        }
        if method == "asArray" {
            return self.eval_val(receiver);
        }
        // ProxySpace cross-proxy lookup (`~modulation.kr(2)`, `~source.ar(2)`) inside UGen blocks
        if matches!(method, "kr" | "ar")
            && let ExprKind::EnvVar(name) = &receiver.kind
        {
            if let Some(existing) = self
                .locals
                .get(&format!("~{name}"))
                .or_else(|| self.locals.get(name))
                .cloned()
            {
                return Ok(existing);
            }
            let ch = args
                .first()
                .and_then(|a| self.eval_const_num_in_graph(&a.value))
                .unwrap_or(1.0)
                .clamp(1.0, 16.0) as usize;
            let rate = if method == "ar" {
                Rate::Audio
            } else {
                Rate::Control
            };
            let id = self.push(
                rate,
                UgenOp::Param {
                    name: name.clone(),
                    default: 1.0,
                },
                span,
            )?;
            return Ok(GraphVal::Sig(if ch <= 1 {
                Signal::Mono(id)
            } else {
                Signal::Multi(vec![id; ch])
            }));
        }

        // `Control.names([\env]).kr(env.asArray)` passes through the default Env or signal.
        if matches!(method, "kr" | "ar" | "ir")
            && matches!(
                &receiver.kind,
                ExprKind::MethodCall { receiver: inner, method: m, .. }
                    if ident_name(inner) == Some("Control") && m == "names"
            )
        {
            if let Some(arg0) = args.first() {
                return self.eval_val(&arg0.value);
            }
            return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
        }

        if method == "clump" {
            let size = clamp_count(
                args.first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(2.0),
                1,
                32,
                2,
            );
            let recv_val = self.eval_val(receiver)?;
            let flat: Vec<GraphVal> = match recv_val {
                GraphVal::List(items) => items,
                GraphVal::Sig(sig) => sig
                    .channels()
                    .into_iter()
                    .map(|id| GraphVal::Sig(Signal::Mono(id)))
                    .collect(),
                other => vec![other],
            };
            let chunk_count = flat.len().div_ceil(size);
            let base_weight = flat
                .iter()
                .fold(1usize, |acc, v| acc.saturating_add(graph_val_weight(v)));
            if base_weight.saturating_add(chunk_count) > MAX_EVAL_VALUES {
                return Err(value_limit_err(span));
            }
            let mut chunks = Vec::with_capacity(chunk_count);
            let mut iter = flat.into_iter();
            loop {
                let mut group = Vec::with_capacity(size);
                for _ in 0..size {
                    let Some(item) = iter.next() else {
                        break;
                    };
                    group.push(item);
                }
                if group.is_empty() {
                    break;
                }
                let all_mono = group
                    .iter()
                    .all(|v| matches!(v, GraphVal::Sig(Signal::Mono(_))));
                if all_mono {
                    let sigs: Vec<usize> = group
                        .into_iter()
                        .filter_map(|v| match v {
                            GraphVal::Sig(Signal::Mono(id)) => Some(id),
                            _ => None,
                        })
                        .collect();
                    if let Some(sig) = Signal::from_ids(sigs) {
                        chunks.push(GraphVal::Sig(sig));
                    }
                } else {
                    chunks.push(checked_list(group, span)?);
                }
            }
            return checked_list(chunks, span);
        }

        if method == "reverse" || method == "scramble" || method == "rotate" {
            let recv_val = self.eval_val(receiver)?;
            let rotate_amount = if method == "rotate" {
                args.first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0)
                    .clamp(-1e15, 1e15)
                    .round() as i64
            } else {
                0
            };
            match recv_val {
                GraphVal::Sig(sig) => {
                    let mut items = sig.channels();
                    if !items.is_empty() {
                        match method {
                            "reverse" => items.reverse(),
                            "scramble" => {
                                for i in (1..items.len()).rev() {
                                    let j = (self.rng.next_u64() % ((i + 1) as u64)) as usize;
                                    items.swap(i, j);
                                }
                            }
                            "rotate" => {
                                let k = rotate_amount.rem_euclid(items.len() as i64) as usize;
                                items.rotate_right(k);
                            }
                            _ => {}
                        }
                    }
                    return Ok(GraphVal::Sig(match Signal::from_ids(items) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    }));
                }
                GraphVal::List(mut items) => {
                    if !items.is_empty() {
                        match method {
                            "reverse" => items.reverse(),
                            "scramble" => {
                                for i in (1..items.len()).rev() {
                                    let j = (self.rng.next_u64() % ((i + 1) as u64)) as usize;
                                    items.swap(i, j);
                                }
                            }
                            "rotate" => {
                                let k = rotate_amount.rem_euclid(items.len() as i64) as usize;
                                items.rotate_right(k);
                            }
                            _ => {}
                        }
                    }
                    return Ok(GraphVal::List(items));
                }
                other => return Ok(other),
            }
        }

        if method == "choose" {
            let recv_val = self.eval_val(receiver)?;
            if let GraphVal::List(ref items) = recv_val
                && !items.is_empty()
            {
                let idx = (self.rng.next_u64() % (items.len() as u64)) as usize;
                return Ok(items[idx].clone());
            }
            return Ok(recv_val);
        }

        // Instance methods on signals & buffers (e.g. `~buf.bufnum`).
        if method == "bufnum" || method == "index" {
            return self.eval_val(receiver);
        }

        let recv_val = self.eval_val(receiver)?;
        if let GraphVal::Demand(spec) = recv_val {
            let inner = (*spec).clone();
            let wrapped = match method {
                "midicps" => DemandSpec::MidiCps(Box::new(inner)),
                "midiratio" => DemandSpec::MidiRatio(Box::new(inner)),
                "dbamp" => DemandSpec::DbAmp(Box::new(inner)),
                "neg" => DemandSpec::with_affine(inner, -1.0, 0.0),
                _ => inner,
            };
            return Ok(GraphVal::Demand(checked_demand(wrapped, span)?));
        }
        if let GraphVal::Env(ev) = recv_val {
            let ev = *ev;
            return match method {
                "ar" | "kr" => {
                    let sig = self.emit_env_method_gen(ev, method, args, span)?;
                    Ok(GraphVal::Sig(sig))
                }
                "range" | "exprange" => {
                    let is_exp = method == "exprange";
                    let default_lo = if is_exp { 0.01 } else { 0.0 };
                    let lo_sig = self.arg_or_const(args, 0, "lo", default_lo, span)?;
                    let hi_sig = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                    let lo_const = match lo_sig {
                        Signal::Mono(id) => self.const_val(id),
                        Signal::Multi(_) => None,
                    };
                    let hi_const = match hi_sig {
                        Signal::Mono(id) => self.const_val(id),
                        Signal::Multi(_) => None,
                    };
                    if let (Some(lo), Some(hi)) = (lo_const, hi_const)
                        && !env_has_dynamic_levels(&ev.shape)
                    {
                        Ok(GraphVal::Env(EnvVal::new(rescale_env_shape(
                            (*ev.shape).clone(),
                            lo,
                            hi,
                            is_exp,
                        ))))
                    } else {
                        let base_shape = if env_has_dynamic_levels(&ev.shape) {
                            ev.shape
                        } else {
                            Arc::new(rescale_env_shape((*ev.shape).clone(), 0.0, 1.0, false))
                        };
                        Ok(GraphVal::Env(Box::new(EnvVal {
                            shape: base_shape,
                            dyn_range: Some((lo_sig, hi_sig, is_exp)),
                        })))
                    }
                }
                "delay" => {
                    if ev.shape.segment_count() >= MAX_ENV_SEGMENTS {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: Env segment count exceeds {MAX_ENV_SEGMENTS}"
                            ),
                            offset: Some(span.start),
                        });
                    }
                    let delay = find_arg(args, 0, "delay")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(0.0)
                        .max(0.0);
                    Ok(GraphVal::Env(Box::new(EnvVal {
                        shape: Arc::new(delay_env_shape((*ev.shape).clone(), delay)),
                        dyn_range: ev.dyn_range,
                    })))
                }
                "circle" => {
                    if ev.shape.segment_count() >= MAX_ENV_SEGMENTS {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: Env segment count exceeds {MAX_ENV_SEGMENTS}"
                            ),
                            offset: Some(span.start),
                        });
                    }
                    let time_wrap = find_arg(args, 0, "timeFromLastToFirst")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(0.0)
                        .max(0.0);
                    let curve_wrap = find_arg(args, 1, "curve")
                        .map(|e| self.parse_env_curve(e))
                        .unwrap_or(EnvCurve::Linear);
                    Ok(GraphVal::Env(Box::new(EnvVal {
                        shape: Arc::new(circle_env_shape(
                            (*ev.shape).clone(),
                            time_wrap,
                            curve_wrap,
                        )),
                        dyn_range: ev.dyn_range,
                    })))
                }
                _ => Ok(GraphVal::Env(Box::new(ev))),
            };
        }
        let recv = recv_val.into_signal().ok_or_else(|| Diagnostic {
            message: "supercollider: expected signal expression inside UGen graph".to_owned(),
            offset: Some(receiver.span.start),
        })?;
        let out = match method {
            "midicps" => self.map_unary(&recv, span, UgenOp::MidiCps)?,
            "cpsmidi" => self.map_unary(&recv, span, UgenOp::CpsMidi)?,
            "midiratio" => self.map_unary(&recv, span, UgenOp::MidiRatio)?,
            "dbamp" => self.map_unary(&recv, span, UgenOp::DbAmp)?,
            "ampdb" => self.map_unary(&recv, span, UgenOp::AmpDb)?,
            "sign" => self.map_unary(&recv, span, UgenOp::Sign)?,
            "abs" => self.map_unary(&recv, span, UgenOp::Abs)?,
            "sin" => self.map_unary(&recv, span, UgenOp::Sin)?,
            "cos" => self.map_unary(&recv, span, UgenOp::Cos)?,
            "tan" => self.map_unary(&recv, span, UgenOp::Tan)?,
            "exp" => self.map_unary(&recv, span, UgenOp::Exp)?,
            "log" => self.map_unary(&recv, span, UgenOp::Log)?,
            "log2" => self.map_unary(&recv, span, UgenOp::Log2)?,
            "log10" => self.map_unary(&recv, span, UgenOp::Log10)?,
            "sqrt" => self.map_unary(&recv, span, UgenOp::Sqrt)?,
            "squared" => self.map_binary(&recv, &recv, span, UgenOp::Mul)?,
            "cubed" => {
                let sq = self.map_binary(&recv, &recv, span, UgenOp::Mul)?;
                self.map_binary(&sq, &recv, span, UgenOp::Mul)?
            }
            "atan" => self.map_unary(&recv, span, UgenOp::Atan)?,
            "tanh" => self.map_unary(&recv, span, UgenOp::Tanh)?,
            "distort" => self.map_unary(&recv, span, UgenOp::Distort)?,
            "softclip" => self.map_unary(&recv, span, UgenOp::SoftClip)?,
            "neg" => self.map_unary(&recv, span, UgenOp::Neg)?,
            "reciprocal" => {
                let one = Signal::Mono(self.push_const(1.0, span)?);
                self.map_binary(&one, &recv, span, UgenOp::Div)?
            }
            "min" => {
                let other = self.arg_or_const(args, 0, "b", 0.0, span)?;
                self.map_binary(&recv, &other, span, UgenOp::Min)?
            }
            "max" => {
                let other = self.arg_or_const(args, 0, "b", 0.0, span)?;
                self.map_binary(&recv, &other, span, UgenOp::Max)?
            }
            "dup" => {
                let count = clamp_count(
                    args.first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(2.0),
                    1,
                    16,
                    2,
                );
                match recv {
                    Signal::Mono(id) => {
                        Signal::from_ids(vec![id; count]).unwrap_or(Signal::Mono(id))
                    }
                    Signal::Multi(ids) => {
                        let single = GraphVal::Sig(Signal::Multi(ids));
                        if graph_val_weight(&single).saturating_mul(count) > MAX_EVAL_VALUES {
                            return Err(value_limit_err(span));
                        }
                        return checked_list(vec![single; count], span);
                    }
                }
            }
            "sum" => {
                let chs = recv.channels();
                let mut acc = match chs.first().copied() {
                    Some(id) => id,
                    None => self.push_const(0.0, span)?,
                };
                for &ch in chs.iter().skip(1) {
                    acc = self.push(Rate::Audio, UgenOp::Add(acc, ch), span)?;
                }
                Signal::Mono(acc)
            }
            "product" => {
                let chs = recv.channels();
                let mut acc = match chs.first().copied() {
                    Some(id) => id,
                    None => self.push_const(1.0, span)?,
                };
                for &ch in chs.iter().skip(1) {
                    acc = self.push(Rate::Audio, UgenOp::Mul(acc, ch), span)?;
                }
                Signal::Mono(acc)
            }
            "mean" => {
                let chs = recv.channels();
                if chs.is_empty() {
                    Signal::Mono(self.push_const(0.0, span)?)
                } else {
                    let mut acc = chs[0];
                    for &ch in chs.iter().skip(1) {
                        acc = self.push(Rate::Audio, UgenOp::Add(acc, ch), span)?;
                    }
                    let inv = self.push_const(1.0 / (chs.len() as f64), span)?;
                    Signal::Mono(self.push(Rate::Audio, UgenOp::Mul(acc, inv), span)?)
                }
            }
            "fold2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Fold)?
            }
            "clip2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Clip)?
            }
            "wrap2" => {
                let lim = self.arg_or_const(args, 0, "amount", 1.0, span)?;
                self.map_binary(&recv, &lim, span, UgenOp::Wrap)?
            }
            "clip" => {
                let lo = self.arg_or_const(args, 0, "lo", -1.0, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let step1 = self.map_binary(&recv, &lo, span, UgenOp::Max)?;
                self.map_binary(&step1, &hi, span, UgenOp::Min)?
            }
            "fold" => {
                let lo = self.arg_or_const(args, 0, "lo", -1.0, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let half = self.push_const(0.5, span)?;
                let sum = self.push(Rate::Control, UgenOp::Add(lo.first(), hi.first()), span)?;
                let mid = self.push(Rate::Control, UgenOp::Mul(sum, half), span)?;
                let diff = self.push(Rate::Control, UgenOp::Sub(hi.first(), lo.first()), span)?;
                let rad = self.push(Rate::Control, UgenOp::Mul(diff, half), span)?;
                let shifted = self.map_binary(&recv, &Signal::Mono(mid), span, UgenOp::Sub)?;
                let folded = self.map_binary(&shifted, &Signal::Mono(rad), span, UgenOp::Fold)?;
                self.map_binary(&folded, &Signal::Mono(mid), span, UgenOp::Add)?
            }
            "wrap" => {
                let lo = self.arg_or_const(args, 0, "lo", -1.0, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let half = self.push_const(0.5, span)?;
                let sum = self.push(Rate::Control, UgenOp::Add(lo.first(), hi.first()), span)?;
                let mid = self.push(Rate::Control, UgenOp::Mul(sum, half), span)?;
                let diff = self.push(Rate::Control, UgenOp::Sub(hi.first(), lo.first()), span)?;
                let rad = self.push(Rate::Control, UgenOp::Mul(diff, half), span)?;
                let shifted = self.map_binary(&recv, &Signal::Mono(mid), span, UgenOp::Sub)?;
                let wrapped = self.map_binary(&shifted, &Signal::Mono(rad), span, UgenOp::Wrap)?;
                self.map_binary(&wrapped, &Signal::Mono(mid), span, UgenOp::Add)?
            }
            "rand" => {
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let hi = self.const_val(x).unwrap_or(1.0);
                    let r = self.rng.unit() * hi;
                    chs.push(self.push_const(r, span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "rand2" => {
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let hi = self.const_val(x).unwrap_or(1.0);
                    let r = (self.rng.unit() * 2.0 - 1.0) * hi;
                    chs.push(self.push_const(r, span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "linrand" => {
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let hi = self.const_val(x).unwrap_or(1.0);
                    let r = self.rng.unit().min(self.rng.unit()) * hi;
                    chs.push(self.push_const(r, span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "bilinrand" => {
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let hi = self.const_val(x).unwrap_or(1.0);
                    let r = (self.rng.unit() - self.rng.unit()) * hi;
                    chs.push(self.push_const(r, span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "sum3rand" => {
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let hi = self.const_val(x).unwrap_or(1.0);
                    let u = (self.rng.unit() + self.rng.unit() + self.rng.unit()) / 3.0;
                    let r = (u * 2.0 - 1.0) * hi;
                    chs.push(self.push_const(r, span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "trunc" => {
                let quant = self.arg_or_const(args, 0, "quant", 1.0, span)?;
                let div = self.map_binary(&recv, &quant, span, UgenOp::Div)?;
                let fl = self.map_unary(&div, span, UgenOp::Floor)?;
                self.map_binary(&fl, &quant, span, UgenOp::Mul)?
            }
            "postln" | "post" | "poll" => recv,
            "range" | "exprange" => {
                let exp = method == "exprange";
                let lo = self.arg_or_const(args, 0, "lo", if exp { 0.01 } else { 0.0 }, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let lo_id = lo.first();
                let hi_id = hi.first();
                if self.is_unipolar_signal(&recv) {
                    let src_lo = self.push_const(0.0, span)?;
                    let src_hi = self.push_const(1.0, span)?;
                    self.map_unary(&recv, span, |input| {
                        if exp {
                            UgenOp::LinExp {
                                input,
                                srclo: src_lo,
                                srchi: src_hi,
                                dstlo: lo_id,
                                dsthi: hi_id,
                            }
                        } else {
                            UgenOp::LinLin {
                                input,
                                srclo: src_lo,
                                srchi: src_hi,
                                dstlo: lo_id,
                                dsthi: hi_id,
                            }
                        }
                    })?
                } else {
                    self.map_unary(&recv, span, |input| UgenOp::Range {
                        input,
                        lo: lo_id,
                        hi: hi_id,
                        exp,
                    })?
                }
            }
            "linlin" => {
                let srclo = self.arg_or_const(args, 0, "inMin", -1.0, span)?;
                let srchi = self.arg_or_const(args, 1, "inMax", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 2, "outMin", 0.0, span)?;
                let dsthi = self.arg_or_const(args, 3, "outMax", 1.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.first();
                let dh = dsthi.first();
                self.map_unary(&recv, span, |input| UgenOp::LinLin {
                    input,
                    srclo: sl,
                    srchi: sh,
                    dstlo: dl,
                    dsthi: dh,
                })?
            }
            "linexp" => {
                let srclo = self.arg_or_const(args, 0, "inMin", -1.0, span)?;
                let srchi = self.arg_or_const(args, 1, "inMax", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 2, "outMin", 1.0, span)?;
                let dsthi = self.arg_or_const(args, 3, "outMax", 2.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.first();
                let dh = dsthi.first();
                self.map_unary(&recv, span, |input| UgenOp::LinExp {
                    input,
                    srclo: sl,
                    srchi: sh,
                    dstlo: dl,
                    dsthi: dh,
                })?
            }
            "explin" => {
                let srclo = self.arg_or_const(args, 0, "inMin", 0.01, span)?;
                let srchi = self.arg_or_const(args, 1, "inMax", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 2, "outMin", 0.0, span)?;
                let dsthi = self.arg_or_const(args, 3, "outMax", 1.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.first();
                let dh = dsthi.first();
                self.map_unary(&recv, span, |input| UgenOp::ExpLin {
                    input,
                    srclo: sl,
                    srchi: sh,
                    dstlo: dl,
                    dsthi: dh,
                })?
            }
            "expexp" => {
                let srclo = self.arg_or_const(args, 0, "inMin", 0.01, span)?;
                let srchi = self.arg_or_const(args, 1, "inMax", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 2, "outMin", 0.01, span)?;
                let dsthi = self.arg_or_const(args, 3, "outMax", 1.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.first();
                let dh = dsthi.first();
                self.map_unary(&recv, span, |input| UgenOp::ExpExp {
                    input,
                    srclo: sl,
                    srchi: sh,
                    dstlo: dl,
                    dsthi: dh,
                })?
            }
            "lincurve" | "curvelin" => {
                let srclo = self.arg_or_const(args, 0, "inMin", 0.0, span)?;
                let srchi = self.arg_or_const(args, 1, "inMax", 1.0, span)?;
                let dstlo = self.arg_or_const(args, 2, "outMin", 0.0, span)?;
                let dsthi = self.arg_or_const(args, 3, "outMax", 1.0, span)?;
                let curve = self.arg_or_const(args, 4, "curve", -4.0, span)?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.first();
                let dh = dsthi.first();
                let cv = curve.first();
                let inverse = method == "curvelin";
                self.map_unary(&recv, span, |input| UgenOp::LinCurve {
                    input,
                    srclo: sl,
                    srchi: sh,
                    dstlo: dl,
                    dsthi: dh,
                    curve: cv,
                    inverse,
                })?
            }
            "scurve" => {
                let zero = self.push_const(0.0, span)?;
                let one = self.push_const(1.0, span)?;
                let two = self.push_const(2.0, span)?;
                let three = self.push_const(3.0, span)?;
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let r = self.graph.nodes[x].rate;
                    let c0 = self.push(r, UgenOp::Max(x, zero), span)?;
                    let cl = self.push(r, UgenOp::Min(c0, one), span)?;
                    let x2 = self.push(r, UgenOp::Mul(cl, cl), span)?;
                    let tx = self.push(r, UgenOp::Mul(two, cl), span)?;
                    let sub = self.push(r, UgenOp::Sub(three, tx), span)?;
                    chs.push(self.push(r, UgenOp::Mul(x2, sub), span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "ramp" => {
                let zero = self.push_const(0.0, span)?;
                let one = self.push_const(1.0, span)?;
                let mut chs = Vec::new();
                for x in recv.channels() {
                    let r = self.graph.nodes[x].rate;
                    let c0 = self.push(r, UgenOp::Max(x, zero), span)?;
                    chs.push(self.push(r, UgenOp::Min(c0, one), span)?);
                }
                if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                }
            }
            "unipolar" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let hi = mul.first();
                if self.is_unipolar_signal(&recv) {
                    let one = self.push_const(1.0, span)?;
                    self.map_unary(&recv, span, |input| UgenOp::LinLin {
                        input,
                        srclo: zero,
                        srchi: one,
                        dstlo: zero,
                        dsthi: hi,
                    })?
                } else {
                    self.map_unary(&recv, span, |input| UgenOp::Range {
                        input,
                        lo: zero,
                        hi,
                        exp: false,
                    })?
                }
            }
            "bipolar" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let hi = mul.first();
                let lo = self.push_inferred(UgenOp::Neg(hi), span)?;
                if self.is_unipolar_signal(&recv) {
                    let zero = self.push_const(0.0, span)?;
                    let one = self.push_const(1.0, span)?;
                    self.map_unary(&recv, span, |input| UgenOp::LinLin {
                        input,
                        srclo: zero,
                        srchi: one,
                        dstlo: lo,
                        dsthi: hi,
                    })?
                } else {
                    self.map_unary(&recv, span, |input| UgenOp::Range {
                        input,
                        lo,
                        hi,
                        exp: false,
                    })?
                }
            }
            "floor" => self.map_unary(&recv, span, UgenOp::Floor)?,
            "ceil" => self.map_unary(&recv, span, UgenOp::Ceil)?,
            "frac" => self.map_unary(&recv, span, UgenOp::Frac)?,
            "round" => {
                let q = self.arg_or_const(args, 0, "quant", 1.0, span)?;
                self.map_binary(&recv, &q, span, UgenOp::Round)?
            }
            "lag" | "lag2" | "lag3" => {
                let time = self.arg_or_const(args, 0, "lagTime", 0.1, span)?;
                let order = match method {
                    "lag2" => 2,
                    "lag3" => 3,
                    _ => 1,
                };
                let t = time.first();
                self.map_unary(&recv, span, |input| UgenOp::Lag {
                    input,
                    time: t,
                    order,
                })?
            }
            "lagud" => {
                let up = self.arg_or_const(args, 0, "lagTimeU", 0.1, span)?;
                let dn = self.arg_or_const(args, 1, "lagTimeD", 0.1, span)?;
                let u = up.first();
                let d = dn.first();
                self.map_unary(&recv, span, |input| UgenOp::LagUD {
                    input,
                    up: u,
                    down: d,
                })?
            }
            "madd" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                self.apply_mul_add(recv, mul, add, span)?
            }
            _ => {
                return Err(Diagnostic {
                    message: format!("supercollider: unsupported signal method `.{method}`"),
                    offset: Some(span.start),
                });
            }
        };
        Ok(GraphVal::Sig(out))
    }

    fn is_unipolar_signal(&self, sig: &Signal) -> bool {
        let chs = sig.channels();
        !chs.is_empty()
            && chs.iter().all(|&id| {
                matches!(
                    self.graph.nodes.get(id).map(|n| &n.op),
                    Some(
                        UgenOp::LfPulse { .. }
                            | UgenOp::LfGauss { .. }
                            | UgenOp::EnvGen { .. }
                            | UgenOp::Linen { .. }
                            | UgenOp::Impulse { .. }
                            | UgenOp::Dust { .. }
                            | UgenOp::Decay { .. }
                            | UgenOp::Decay2 { .. }
                            | UgenOp::ToggleFF { .. }
                            | UgenOp::SetResetFF { .. }
                            | UgenOp::Trig { .. }
                            | UgenOp::TDelay { .. }
                            | UgenOp::CoinGate { .. }
                            | UgenOp::InRange { .. }
                            | UgenOp::Schmidt { .. }
                            | UgenOp::DetectSilence { .. }
                            | UgenOp::Changed { .. }
                            | UgenOp::Amplitude { .. }
                            | UgenOp::Peak { .. }
                            | UgenOp::PeakFollower { .. }
                            | UgenOp::T2K { .. }
                            | UgenOp::T2A { .. }
                    )
                )
            })
    }
}
