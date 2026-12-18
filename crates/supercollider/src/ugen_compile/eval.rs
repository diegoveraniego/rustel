use super::*;

impl<'r> GraphBuilder<'r> {
    pub(super) fn eval_val(&mut self, expr: &Expr) -> Result<GraphVal, Diagnostic> {
        if self.eval_depth >= MAX_EVAL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: expression nesting limit exceeded in UGen graph"
                    .to_owned(),
                offset: Some(expr.span.start),
            });
        }
        self.eval_depth += 1;
        let res = self.eval_val_inner(expr);
        self.eval_depth -= 1;
        res
    }

    fn eval_val_inner(&mut self, expr: &Expr) -> Result<GraphVal, Diagnostic> {
        match &expr.kind {
            ExprKind::Number(n) => Ok(GraphVal::Sig(Signal::Mono(self.push_const(*n, expr.span)?))),
            ExprKind::Bool(b) => Ok(GraphVal::Bool(*b)),
            ExprKind::Nil => Ok(GraphVal::Nil),
            ExprKind::Inf => Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(1e9, expr.span)?,
            ))),
            ExprKind::EnvVar(name) => {
                let key = format!("~{name}");
                if let Some(val) = self.lookup_var(&key, expr.span)? {
                    return Ok(val);
                }
                if let Some(val) = self.lookup_var(name, expr.span)? {
                    return Ok(val);
                }
                Ok(GraphVal::Sig(Signal::Mono(
                    self.push_const(0.0, expr.span)?,
                )))
            }
            ExprKind::Ident(name) => {
                if let Some(val) = self.lookup_var(name, expr.span)? {
                    return Ok(val);
                }
                match name.as_str() {
                    "freq" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Freq,
                        expr.span,
                    )?))),
                    "gate" => Ok(GraphVal::Sig(Signal::Mono(self.push(
                        Rate::Control,
                        UgenOp::Gate,
                        expr.span,
                    )?))),
                    "pi" => Ok(GraphVal::Sig(Signal::Mono(
                        self.push_const(std::f64::consts::PI, expr.span)?,
                    ))),
                    _ => Err(Diagnostic {
                        message: format!(
                            "supercollider: unknown identifier `{name}` in UGen graph"
                        ),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Block { params, body } => {
                let mut captured = HashMap::new();
                if !self.locals.is_empty() {
                    let mut env_weight = 0usize;
                    let mut keys: Vec<String> = self.locals.keys().cloned().collect();
                    keys.sort();
                    for k in keys {
                        if params.iter().any(|p| p.name == k) {
                            continue;
                        }
                        if let Some(v) = self.locals.get(&k)
                            && block_mentions_name(body, &k, 0)
                        {
                            if graph_val_depth(v) >= MAX_GRAPH_VAL_DEPTH {
                                return Err(Diagnostic {
                                    message: "supercollider: value nesting depth limit exceeded"
                                        .to_owned(),
                                    offset: Some(expr.span.start),
                                });
                            }
                            env_weight = env_weight.saturating_add(graph_val_weight(v));
                            // Explicit clone to capture referenced local in closure environment.
                            captured.insert(k, v.clone());
                        }
                    }
                    self.charge_budget(env_weight, expr.span)?;
                }
                Ok(GraphVal::Closure {
                    params: Arc::from(params.as_slice()),
                    body: Arc::from(body.as_slice()),
                    env: Arc::new(captured),
                })
            }
            ExprKind::Array(items) => {
                let mut vals = Vec::with_capacity(items.len().min(MAX_EVAL_VALUES));
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_val(item)?;
                    weight = weight.saturating_add(graph_val_weight(&val));
                    if weight > MAX_EVAL_VALUES {
                        return Err(value_limit_err(expr.span));
                    }
                    if graph_val_depth(&val) >= MAX_GRAPH_VAL_DEPTH {
                        return Err(Diagnostic {
                            message: "supercollider: value nesting depth limit exceeded".to_owned(),
                            offset: Some(expr.span.start),
                        });
                    }
                    vals.push(val);
                }
                Ok(GraphVal::List(vals))
            }
            ExprKind::SteppedRange { start, second, end } => {
                let a = self.eval_const_num_in_graph(start).unwrap_or(0.0);
                let b = self.eval_const_num_in_graph(second).unwrap_or(a + 1.0);
                let c = self.eval_const_num_in_graph(end).unwrap_or(b);
                let step = b - a;
                let mut out = Vec::new();
                if step.abs() > 1e-12 {
                    let mut cur = a;
                    while out.len() < MAX_DUP_VOICES
                        && ((step > 0.0 && cur <= c + 1e-9) || (step < 0.0 && cur >= c - 1e-9))
                    {
                        let id = self.push_const(cur, expr.span)?;
                        out.push(GraphVal::Sig(Signal::Mono(id)));
                        cur += step;
                    }
                }
                Ok(GraphVal::List(out))
            }
            ExprKind::ListComp { body, clauses } => {
                let mut out = Vec::new();
                let mut weight = 1usize;
                self.eval_list_comp_graph(body, clauses, 0, &mut out, &mut weight, expr.span)?;
                Ok(GraphVal::List(out))
            }
            ExprKind::Group(stmts) => self.eval_stmt_list(stmts, expr.span),
            ExprKind::Assign { target, value } => {
                let val = self.eval_val(value)?;
                match target {
                    AssignTarget::Ident(name) => {
                        self.locals.insert(name.clone(), val.clone());
                    }
                    AssignTarget::EnvVar(name) => {
                        self.locals.insert(format!("~{name}"), val.clone());
                    }
                    AssignTarget::Index { .. } | AssignTarget::Prop { .. } => {}
                }
                Ok(val)
            }
            ExprKind::Index { receiver, index } => {
                let recv = self.eval_val(receiver)?;
                let idx = self
                    .eval_const_num_in_graph(index)
                    .filter(|n| n.is_finite())
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                match recv {
                    GraphVal::Sig(Signal::Multi(chs)) => {
                        let ch = match chs.get(idx).or_else(|| chs.first()).copied() {
                            Some(id) => id,
                            None => self.push_const(0.0, expr.span)?,
                        };
                        Ok(GraphVal::Sig(Signal::Mono(ch)))
                    }
                    GraphVal::Sig(Signal::Mono(id)) => Ok(GraphVal::Sig(Signal::Mono(id))),
                    GraphVal::List(items) => {
                        if let Some(item) = items.get(idx).or_else(|| items.first()) {
                            Ok(item.clone())
                        } else {
                            Ok(GraphVal::Sig(Signal::Mono(
                                self.push_const(0.0, expr.span)?,
                            )))
                        }
                    }
                    _ => Err(Diagnostic {
                        message: "supercollider: cannot index non-array value".to_owned(),
                        offset: Some(expr.span.start),
                    }),
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let sig = self.eval_expr(inner)?;
                Ok(GraphVal::Sig(self.map_unary(
                    &sig,
                    expr.span,
                    UgenOp::Neg,
                )?))
            }
            ExprKind::Unary {
                op: UnaryOp::Splat,
                expr: inner,
            } => self.eval_val(inner),
            ExprKind::AdverbBinary {
                op,
                adverb,
                left,
                right,
            } => {
                let l = self.eval_val(left)?;
                let r = self.eval_val(right)?;
                let ls = l
                    .into_signal()
                    .unwrap_or(Signal::Mono(self.push_const(0.0, expr.span)?));
                let rs = r
                    .into_signal()
                    .unwrap_or(Signal::Mono(self.push_const(0.0, expr.span)?));
                let build_arith = |a: usize, b: usize| -> Result<UgenOp, Diagnostic> {
                    match op {
                        BinOp::Add => Ok(UgenOp::Add(a, b)),
                        BinOp::Sub => Ok(UgenOp::Sub(a, b)),
                        BinOp::Mul => Ok(UgenOp::Mul(a, b)),
                        BinOp::Div => Ok(UgenOp::Div(a, b)),
                        BinOp::Mod => Ok(UgenOp::Mod(a, b)),
                        BinOp::Pow => Ok(UgenOp::Pow(a, b)),
                        _ => Err(Diagnostic {
                            message: "supercollider: unsupported binary operator inside UGen graph"
                                .to_owned(),
                            offset: Some(expr.span.start),
                        }),
                    }
                };
                if *adverb == 't' || *adverb == 'x' {
                    let lch = ls.channels();
                    let rch = rs.channels();
                    let mut out_chs =
                        Vec::with_capacity(lch.len().saturating_mul(rch.len()).min(MAX_DUP_VOICES));
                    'outer: for &a in &lch {
                        for &b in &rch {
                            if out_chs.len() >= MAX_DUP_VOICES {
                                break 'outer;
                            }
                            let node_op = build_arith(a, b)?;
                            out_chs.push(self.push_inferred(node_op, expr.span)?);
                        }
                    }
                    let sig = match Signal::from_ids(out_chs) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, expr.span)?),
                    };
                    return Ok(GraphVal::Sig(sig));
                }
                let _ = build_arith(0, 0)?;
                let node_sig = self.map_binary(&ls, &rs, expr.span, |a, b| match op {
                    BinOp::Sub => UgenOp::Sub(a, b),
                    BinOp::Mul => UgenOp::Mul(a, b),
                    BinOp::Div => UgenOp::Div(a, b),
                    BinOp::Mod => UgenOp::Mod(a, b),
                    BinOp::Pow => UgenOp::Pow(a, b),
                    _ => UgenOp::Add(a, b),
                })?;
                Ok(GraphVal::Sig(node_sig))
            }
            ExprKind::Binary { op, left, right } => {
                if matches!(op, BinOp::Coalesce | BinOp::CoalesceCall) {
                    let lv = self.eval_val(left)?;
                    if matches!(lv, GraphVal::Nil) {
                        let rv = self.eval_val(right)?;
                        if *op == BinOp::CoalesceCall
                            && matches!(rv, GraphVal::Closure { .. } | GraphVal::Composed(_, _))
                        {
                            return self.call_graph_val(rv, Vec::new(), expr.span);
                        }
                        return Ok(rv);
                    }
                    return Ok(lv);
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    let lv = self.eval_val(left)?;
                    let Some(lb) = self.graph_val_as_const_bool(&lv) else {
                        return Err(Diagnostic {
                            message: "supercollider: logical operator requires constant operands in UGen graph"
                                .to_owned(),
                            offset: Some(expr.span.start),
                        });
                    };
                    if (*op == BinOp::And && !lb) || (*op == BinOp::Or && lb) {
                        return Ok(GraphVal::Bool(lb));
                    }
                    let rv = self.eval_val(right)?;
                    let Some(rb) = self.graph_val_as_const_bool(&rv) else {
                        return Err(Diagnostic {
                            message: "supercollider: logical operator requires constant operands in UGen graph"
                                .to_owned(),
                            offset: Some(expr.span.start),
                        });
                    };
                    return Ok(GraphVal::Bool(rb));
                }
                if *op == BinOp::Range {
                    let a = self.eval_const_num_in_graph(left).unwrap_or(0.0);
                    let b = self.eval_const_num_in_graph(right).unwrap_or(a);
                    let step = if a <= b { 1.0 } else { -1.0 };
                    let mut out = Vec::new();
                    let mut cur = a;
                    while out.len() < MAX_DUP_VOICES
                        && ((step > 0.0 && cur <= b + 1e-9) || (step < 0.0 && cur >= b - 1e-9))
                    {
                        out.push(GraphVal::Sig(Signal::Mono(
                            self.push_const(cur, expr.span)?,
                        )));
                        cur += step;
                    }
                    return Ok(GraphVal::List(out));
                }
                if *op == BinOp::At {
                    let lv = self.eval_val(left)?;
                    let rv = self.eval_val(right)?;
                    let idx = self.try_const_num_val(&rv).unwrap_or(0.0_f64).max(0.0) as usize;
                    return Ok(match lv {
                        GraphVal::List(items) => {
                            if items.is_empty() {
                                GraphVal::Sig(Signal::Mono(self.push_const(0.0, expr.span)?))
                            } else {
                                items[idx % items.len()].clone()
                            }
                        }
                        GraphVal::Sig(Signal::Multi(chs)) => {
                            if chs.is_empty() {
                                GraphVal::Sig(Signal::Mono(self.push_const(0.0, expr.span)?))
                            } else {
                                GraphVal::Sig(Signal::Mono(chs[idx % chs.len()]))
                            }
                        }
                        other => other,
                    });
                }
                if *op == BinOp::Compose {
                    let l = self.eval_val(left)?;
                    let r = self.eval_val(right)?;
                    return checked_composed(l, r, expr.span);
                }
                if *op == BinOp::Dup {
                    let raw = self.eval_const_num_in_graph(right).unwrap_or(2.0);
                    let count = clamp_count(raw, 1, MAX_DUP_VOICES, 2);
                    return self.eval_dup(left, count, expr.span);
                }
                if *op == BinOp::Concat {
                    let l = self.eval_val(left)?;
                    let r = self.eval_val(right)?;
                    let mut items = match l {
                        GraphVal::List(v) => v,
                        GraphVal::Sig(sig) => sig
                            .channels()
                            .into_iter()
                            .map(|id| GraphVal::Sig(Signal::Mono(id)))
                            .collect(),
                        other => vec![other],
                    };
                    match r {
                        GraphVal::List(v) => items.extend(v),
                        GraphVal::Sig(sig) => items.extend(
                            sig.channels()
                                .into_iter()
                                .map(|id| GraphVal::Sig(Signal::Mono(id))),
                        ),
                        other => items.push(other),
                    }
                    return checked_list(items, expr.span);
                }
                let l_val = self.eval_val(left)?;
                let r_val = self.eval_val(right)?;
                if matches!(
                    op,
                    BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                ) {
                    let cmp = match (
                        self.try_const_num_val(&l_val),
                        self.try_const_num_val(&r_val),
                    ) {
                        (Some(a), Some(b)) => Some(match op {
                            BinOp::Eq => (a - b).abs() < 1e-9,
                            BinOp::Neq => (a - b).abs() >= 1e-9,
                            BinOp::Lt => a < b,
                            BinOp::Le => a <= b,
                            BinOp::Gt => a > b,
                            BinOp::Ge => a >= b,
                            _ => false,
                        }),
                        _ => match (op, &l_val, &r_val) {
                            (BinOp::Eq, GraphVal::Bool(a), GraphVal::Bool(b)) => Some(a == b),
                            (BinOp::Neq, GraphVal::Bool(a), GraphVal::Bool(b)) => Some(a != b),
                            (BinOp::Eq, GraphVal::Str(a), GraphVal::Str(b)) => Some(a == b),
                            (BinOp::Neq, GraphVal::Str(a), GraphVal::Str(b)) => Some(a != b),
                            (BinOp::Eq, GraphVal::Nil, GraphVal::Nil) => Some(true),
                            (BinOp::Neq, GraphVal::Nil, GraphVal::Nil) => Some(false),
                            (BinOp::Eq, GraphVal::Nil, _) | (BinOp::Eq, _, GraphVal::Nil) => {
                                Some(false)
                            }
                            (BinOp::Neq, GraphVal::Nil, _) | (BinOp::Neq, _, GraphVal::Nil) => {
                                Some(true)
                            }
                            _ => None,
                        },
                    };
                    return match cmp {
                        Some(res) => Ok(GraphVal::Bool(res)),
                        None => Err(Diagnostic {
                            message:
                                "supercollider: comparison requires constant operands in UGen graph"
                                    .to_owned(),
                            offset: Some(expr.span.start),
                        }),
                    };
                }
                if let GraphVal::Demand(ref spec) = l_val
                    && let Some(c) = self.try_const_num_val(&r_val)
                {
                    let wrapped = match op {
                        BinOp::Add => DemandSpec::with_affine((**spec).clone(), 1.0, c),
                        BinOp::Sub => DemandSpec::with_affine((**spec).clone(), 1.0, -c),
                        BinOp::Mul => DemandSpec::with_affine((**spec).clone(), c, 0.0),
                        BinOp::Div if c.abs() > 1e-12 => {
                            DemandSpec::with_affine((**spec).clone(), 1.0 / c, 0.0)
                        }
                        _ => (**spec).clone(),
                    };
                    return Ok(GraphVal::Demand(checked_demand(wrapped, expr.span)?));
                }
                if let GraphVal::Demand(ref spec) = r_val
                    && let Some(c) = self.try_const_num_val(&l_val)
                {
                    let wrapped = match op {
                        BinOp::Add => DemandSpec::with_affine((**spec).clone(), 1.0, c),
                        BinOp::Sub => DemandSpec::with_affine((**spec).clone(), -1.0, c),
                        BinOp::Mul => DemandSpec::with_affine((**spec).clone(), c, 0.0),
                        _ => (**spec).clone(),
                    };
                    return Ok(GraphVal::Demand(checked_demand(wrapped, expr.span)?));
                }
                if !matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow
                ) {
                    return Err(Diagnostic {
                        message: "supercollider: unsupported binary operator inside UGen graph"
                            .to_owned(),
                        offset: Some(expr.span.start),
                    });
                }
                let l = l_val.into_signal().ok_or_else(|| Diagnostic {
                    message: "supercollider: expected signal on left side of operator".to_owned(),
                    offset: Some(left.span.start),
                })?;
                let r = r_val.into_signal().ok_or_else(|| Diagnostic {
                    message: "supercollider: expected signal on right side of operator".to_owned(),
                    offset: Some(right.span.start),
                })?;
                Ok(GraphVal::Sig(self.map_binary(
                    &l,
                    &r,
                    expr.span,
                    |a, b| match op {
                        BinOp::Sub => UgenOp::Sub(a, b),
                        BinOp::Mul => UgenOp::Mul(a, b),
                        BinOp::Div => UgenOp::Div(a, b),
                        BinOp::Mod => UgenOp::Mod(a, b),
                        BinOp::Pow => UgenOp::Pow(a, b),
                        _ => UgenOp::Add(a, b),
                    },
                )?))
            }
            ExprKind::Call { callee, args } => self.eval_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.eval_method_call(receiver, method, args, expr.span),
            ExprKind::String(s) => Ok(GraphVal::Str(s.clone())),
            ExprKind::Symbol(_) => Ok(GraphVal::Sig(Signal::Mono(
                self.push_const(0.0, expr.span)?,
            ))),
            _ => Err(Diagnostic {
                message: "supercollider: unsupported expression inside UGen graph".to_owned(),
                offset: Some(expr.span.start),
            }),
        }
    }

    pub(super) fn eval_dup(
        &mut self,
        target: &Expr,
        count: usize,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        if let ExprKind::Block { params, body } = &target.kind {
            let capped = count.clamp(1, MAX_DUP_VOICES);
            let mut chs = Vec::with_capacity(capped);
            let mut saved_bindings: Vec<(String, Option<GraphVal>)> = Vec::new();
            let mut save_key = |locals: &HashMap<String, GraphVal>, name: &str| {
                if !saved_bindings.iter().any(|(k, _)| k == name) {
                    saved_bindings.push((name.to_owned(), locals.get(name).cloned()));
                }
            };
            if let Some(first_param) = params.first() {
                save_key(&self.locals, &first_param.name);
            }
            for stmt in body {
                if let Stmt::VarDecl { bindings, .. } = stmt {
                    for (name, _) in bindings {
                        save_key(&self.locals, name);
                    }
                }
            }
            let res = (|| {
                for i in 0..capped {
                    if let Some(first_param) = params.first() {
                        let idx_id = self.push_const(i as f64, first_param.span)?;
                        self.locals.insert(
                            first_param.name.clone(),
                            GraphVal::Sig(Signal::Mono(idx_id)),
                        );
                    }
                    let v = self.eval_stmt_list(body, span)?;
                    if let Some(sig) = v.into_signal() {
                        for id in sig.channels() {
                            if chs.len() >= MAX_DUP_VOICES {
                                return Err(value_limit_err(span));
                            }
                            chs.push(id);
                        }
                    }
                }
                Ok(())
            })();
            for (k, prev) in saved_bindings {
                match prev {
                    Some(v) => {
                        self.locals.insert(k, v);
                    }
                    None => {
                        self.locals.remove(&k);
                    }
                }
            }
            res?;
            let Some(sig) = Signal::from_ids(chs) else {
                return Err(Diagnostic {
                    message: "supercollider: dup block produced no signal".to_owned(),
                    offset: Some(span.start),
                });
            };
            return Ok(GraphVal::Sig(sig));
        }
        let val = self.eval_val(target)?;
        let capped = count.clamp(1, 16);
        let sig = val.into_signal().ok_or_else(|| Diagnostic {
            message: "supercollider: expected signal expression inside UGen graph".to_owned(),
            offset: Some(target.span.start),
        })?;
        match sig {
            Signal::Mono(id) => Ok(GraphVal::Sig(
                Signal::from_ids(vec![id; capped]).unwrap_or(Signal::Mono(id)),
            )),
            Signal::Multi(ids) => {
                let single = GraphVal::Sig(Signal::Multi(ids));
                if graph_val_weight(&single).saturating_mul(capped) > MAX_EVAL_VALUES {
                    return Err(value_limit_err(span));
                }
                checked_list(vec![single; capped], span)
            }
        }
    }

    pub(super) fn eval_list_comp_graph(
        &mut self,
        body: &Expr,
        clauses: &[CompClause],
        idx: usize,
        out: &mut Vec<GraphVal>,
        weight: &mut usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if idx >= MAX_CLOSURE_CALL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: list comprehension nesting limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        if out.len() >= MAX_DUP_VOICES || self.list_comp_iters >= MAX_LIST_COMP_ITERS {
            return Ok(());
        }
        self.list_comp_iters = self.list_comp_iters.saturating_add(1);
        let Some(clause) = clauses.get(idx) else {
            let val = self.eval_val(body)?;
            *weight = weight.saturating_add(graph_val_weight(&val));
            if *weight > MAX_EVAL_VALUES {
                return Err(value_limit_err(span));
            }
            if graph_val_depth(&val) >= MAX_GRAPH_VAL_DEPTH {
                return Err(Diagnostic {
                    message: "supercollider: value nesting depth limit exceeded".to_owned(),
                    offset: Some(span.start),
                });
            }
            out.push(val);
            return Ok(());
        };
        match clause {
            CompClause::Bind { name, iter } => {
                let iter_val = self.eval_val(iter)?;
                let items = match iter_val {
                    GraphVal::List(items) => items,
                    GraphVal::Sig(sig) => sig
                        .channels()
                        .into_iter()
                        .map(|id| GraphVal::Sig(Signal::Mono(id)))
                        .collect(),
                    other => vec![other],
                };
                for item in items.into_iter().take(64) {
                    if out.len() >= MAX_DUP_VOICES || self.list_comp_iters >= MAX_LIST_COMP_ITERS {
                        break;
                    }
                    let saved = self.locals.insert(name.clone(), item);
                    let res = self.eval_list_comp_graph(body, clauses, idx + 1, out, weight, span);
                    match saved {
                        Some(prev) => {
                            self.locals.insert(name.clone(), prev);
                        }
                        None => {
                            self.locals.remove(name);
                        }
                    }
                    res?;
                }
                Ok(())
            }
            CompClause::Guard(cond) => {
                let passed = match self.eval_val(cond)? {
                    GraphVal::Bool(b) => b,
                    GraphVal::Sig(s) => self.const_val(s.first()).unwrap_or(0.0) != 0.0,
                    _ => true,
                };
                if passed {
                    self.eval_list_comp_graph(body, clauses, idx + 1, out, weight, span)?;
                }
                Ok(())
            }
            CompClause::Let { name, value } => {
                let v = self.eval_val(value)?;
                let saved = self.locals.insert(name.clone(), v);
                let res = self.eval_list_comp_graph(body, clauses, idx + 1, out, weight, span);
                match saved {
                    Some(prev) => {
                        self.locals.insert(name.clone(), prev);
                    }
                    None => {
                        self.locals.remove(name);
                    }
                }
                res
            }
        }
    }

    pub(super) fn eval_call(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        if let Some(name) = ident_name(callee) {
            match name {
                "if" => {
                    let cond = args
                        .first()
                        .map(|a| self.eval_val(&a.value))
                        .transpose()?
                        .is_some_and(|v| v.as_bool());
                    let branch = if cond { args.get(1) } else { args.get(2) };
                    let Some(branch_arg) = branch else {
                        return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                    };
                    if let ExprKind::Block { body, .. } = &branch_arg.value.kind {
                        return self.eval_stmt_list(body, branch_arg.span);
                    }
                    return self.eval_val(&branch_arg.value);
                }
                "Rand" | "rrand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.range(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "ExpRand" | "exprand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.01);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.exprange(lo, hi);
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "Mix" | "sum" => {
                    return Ok(GraphVal::Sig(self.eval_ugen_ctor(
                        "Mix",
                        Rate::Audio,
                        args,
                        span,
                    )?));
                }
                "mean" | "product" => {
                    if let Some(arg) = args.first() {
                        let sig = self.eval_expr(&arg.value)?;
                        let chs = sig.channels();
                        let Some(&first) = chs.first() else {
                            return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                        };
                        let mut acc = first;
                        for &ch in &chs[1..] {
                            acc = self.push_inferred(
                                if name == "product" {
                                    UgenOp::Mul(acc, ch)
                                } else {
                                    UgenOp::Add(acc, ch)
                                },
                                span,
                            )?;
                        }
                        if name == "mean" && chs.len() > 1 {
                            let inv = self.push_const(1.0 / chs.len() as f64, span)?;
                            acc = self.push_inferred(UgenOp::Mul(acc, inv), span)?;
                        }
                        return Ok(GraphVal::Sig(Signal::Mono(acc)));
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                "Env" => {
                    let env_expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee.clone()),
                            args: args.to_vec(),
                        },
                        span,
                    };
                    let shape = self.parse_env_shape_in_graph(&env_expr)?;
                    return Ok(GraphVal::Env(EnvVal::new(shape)));
                }
                "Dseq" | "Dser" | "Drand" | "Dwrand" | "Dwhite" | "Diwhite" | "Dbrown"
                | "Dibrown" | "Dxrand" | "Dshuf" | "Dseries" | "Dgeom" | "Dstutter" | "Dswitch"
                | "Dswitch1" | "Dpoll" | "Dbufrd" => {
                    let d_expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(callee.clone()),
                            args: args.to_vec(),
                        },
                        span,
                    };
                    let spec = self.extract_demand_spec(&d_expr, 0)?;
                    return Ok(GraphVal::Demand(checked_demand(spec, span)?));
                }
                "IRand" => {
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(10.0);
                    let val = self.rng.range(lo, hi + 0.999).floor();
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "linrand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.unit().min(self.rng.unit()) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "bilinrand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = (self.rng.unit() - self.rng.unit()) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "sum3rand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let u = (self.rng.unit() + self.rng.unit() + self.rng.unit()) / 3.0;
                    let val = (u * 2.0 - 1.0) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "rand" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = self.rng.unit() * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "rand2" => {
                    let hi = args
                        .first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0);
                    let val = (self.rng.unit() * 2.0 - 1.0) * hi;
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(val, span)?)));
                }
                "sin" | "cos" | "tan" | "abs" | "sqrt" | "exp" | "log" | "log2" | "log10"
                | "tanh" | "midicps" | "cpsmidi" | "dbamp" | "ampdb" | "floor" | "ceil" => {
                    let input = self.arg_or_const(args, 0, "x", 0.0, span)?;
                    let sig = match name {
                        "sin" => self.map_unary(&input, span, UgenOp::Sin)?,
                        "cos" => self.map_unary(&input, span, UgenOp::Cos)?,
                        "tan" => self.map_unary(&input, span, UgenOp::Tan)?,
                        "abs" => self.map_unary(&input, span, UgenOp::Abs)?,
                        "sqrt" => self.map_unary(&input, span, UgenOp::Sqrt)?,
                        "exp" => self.map_unary(&input, span, UgenOp::Exp)?,
                        "log" => self.map_unary(&input, span, UgenOp::Log)?,
                        "log2" => self.map_unary(&input, span, UgenOp::Log2)?,
                        "log10" => self.map_unary(&input, span, UgenOp::Log10)?,
                        "tanh" => self.map_unary(&input, span, UgenOp::Tanh)?,
                        "midicps" => self.map_unary(&input, span, UgenOp::MidiCps)?,
                        "cpsmidi" => self.map_unary(&input, span, UgenOp::CpsMidi)?,
                        "dbamp" => self.map_unary(&input, span, UgenOp::DbAmp)?,
                        "ampdb" => self.map_unary(&input, span, UgenOp::AmpDb)?,
                        "floor" => self.map_unary(&input, span, UgenOp::Floor)?,
                        _ => self.map_unary(&input, span, UgenOp::Ceil)?,
                    };
                    return Ok(GraphVal::Sig(sig));
                }
                "min" | "max" => {
                    let a = self.arg_or_const(args, 0, "a", 0.0, span)?;
                    let b = self.arg_or_const(args, 1, "b", 0.0, span)?;
                    let sig = if name == "min" {
                        self.map_binary(&a, &b, span, UgenOp::Min)?
                    } else {
                        self.map_binary(&a, &b, span, UgenOp::Max)?
                    };
                    return Ok(GraphVal::Sig(sig));
                }
                "Ref" => {
                    if let Some(a) = args.first() {
                        return self.eval_val(&a.value);
                    }
                    return Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)));
                }
                "FFT" => {
                    let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                    return Ok(GraphVal::Sig(input));
                }
                "IFFT" => {
                    let chain = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                    return Ok(GraphVal::Sig(chain));
                }
                pv if pv.starts_with("PV_") => {
                    let chain = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                    return Ok(GraphVal::Sig(chain));
                }
                "LocalBuf" => {
                    let frames = clamp_count(
                        args.first()
                            .and_then(|a| self.eval_const_num_in_graph(&a.value))
                            .unwrap_or(2048.0),
                        16,
                        480_000,
                        2048,
                    );
                    let channels = clamp_count(
                        args.get(1)
                            .and_then(|a| self.eval_const_num_in_graph(&a.value))
                            .unwrap_or(1.0),
                        1,
                        2,
                        1,
                    );
                    let bufnum = self.server.alloc_buffer(|id| BufferRequest::Alloc {
                        bufnum: id,
                        frames,
                        channels,
                    });
                    return Ok(GraphVal::Sig(Signal::Mono(
                        self.push_const(bufnum as f64, span)?,
                    )));
                }
                _ => {}
            }
        }
        Err(Diagnostic {
            message: "supercollider: unsupported function call inside UGen graph".to_owned(),
            offset: Some(span.start),
        })
    }

    pub(super) fn call_graph_val(
        &mut self,
        func: GraphVal,
        arg_vals: Vec<GraphVal>,
        span: Span,
    ) -> Result<GraphVal, Diagnostic> {
        match func {
            GraphVal::Closure { params, body, env } => {
                if self.call_depth >= MAX_CLOSURE_CALL_DEPTH {
                    return Err(Diagnostic {
                        message: "supercollider: closure call depth limit exceeded".to_owned(),
                        offset: Some(span.start),
                    });
                }
                self.call_depth += 1;
                let env_weight = env
                    .values()
                    .fold(env.len(), |acc, v| acc.saturating_add(graph_val_weight(v)));
                if let Err(err) = self.charge_budget(env_weight, span) {
                    self.call_depth -= 1;
                    return Err(err);
                }
                let saved = std::mem::replace(&mut self.locals, env.as_ref().clone());
                let result = (|| {
                    for (i, p) in params.iter().enumerate() {
                        let val = if let Some(v) = arg_vals.get(i) {
                            v.clone()
                        } else if let Some(def) = &p.default {
                            self.eval_val(def)?
                        } else {
                            GraphVal::Sig(Signal::Mono(self.push_const(0.0, p.span)?))
                        };
                        self.locals.insert(p.name.clone(), val);
                    }
                    self.eval_stmt_list(&body, span)
                })();
                self.locals = saved;
                self.call_depth -= 1;
                result
            }
            GraphVal::Composed(outer, inner) => {
                if self.compose_depth >= MAX_COMPOSE_DEPTH {
                    return match arg_vals.into_iter().next() {
                        Some(v) => Ok(v),
                        None => Ok(GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?))),
                    };
                }
                self.compose_depth += 1;
                let res = self
                    .call_graph_val(*inner, arg_vals, span)
                    .and_then(|mid| self.call_graph_val(*outer, vec![mid], span));
                self.compose_depth -= 1;
                res
            }
            _ => Err(Diagnostic {
                message: "supercollider: value is not callable".to_owned(),
                offset: Some(span.start),
            }),
        }
    }

    fn graph_val_as_const_bool(&self, val: &GraphVal) -> Option<bool> {
        match val {
            GraphVal::Bool(b) => Some(*b),
            GraphVal::Nil => Some(false),
            _ => self.try_const_num_val(val).map(|n| n != 0.0),
        }
    }
}

fn block_mentions_name(stmts: &[Stmt], target: &str, depth: usize) -> bool {
    if depth > MAX_EVAL_DEPTH {
        return true;
    }
    let env_bare = target.strip_prefix('~');
    for stmt in stmts {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (_, init) in bindings {
                    if init
                        .as_ref()
                        .is_some_and(|e| expr_mentions_name(e, target, env_bare, depth + 1))
                    {
                        return true;
                    }
                }
            }
            Stmt::Expr(e) => {
                if expr_mentions_name(e, target, env_bare, depth + 1) {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn expr_mentions_name(
    expr: &Expr,
    target: &str,
    env_bare: Option<&str>,
    depth: usize,
) -> bool {
    if depth > MAX_EVAL_DEPTH {
        return true;
    }
    match &expr.kind {
        ExprKind::Ident(n) => n == target,
        ExprKind::EnvVar(n) => n == target || env_bare == Some(n.as_str()),
        ExprKind::Block { body, .. } | ExprKind::Group(body) => {
            block_mentions_name(body, target, depth + 1)
        }
        ExprKind::Array(items) => items
            .iter()
            .any(|e| expr_mentions_name(e, target, env_bare, depth + 1)),
        ExprKind::Assign { value, .. } | ExprKind::Unary { expr: value, .. } => {
            expr_mentions_name(value, target, env_bare, depth + 1)
        }
        ExprKind::Index { receiver, index } => {
            expr_mentions_name(receiver, target, env_bare, depth + 1)
                || expr_mentions_name(index, target, env_bare, depth + 1)
        }
        ExprKind::Binary { left, right, .. } | ExprKind::AdverbBinary { left, right, .. } => {
            expr_mentions_name(left, target, env_bare, depth + 1)
                || expr_mentions_name(right, target, env_bare, depth + 1)
        }
        ExprKind::Call { callee, args } => {
            expr_mentions_name(callee, target, env_bare, depth + 1)
                || args
                    .iter()
                    .any(|a| expr_mentions_name(&a.value, target, env_bare, depth + 1))
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_mentions_name(receiver, target, env_bare, depth + 1)
                || args
                    .iter()
                    .any(|a| expr_mentions_name(&a.value, target, env_bare, depth + 1))
        }
        ExprKind::SteppedRange { start, second, end } => {
            expr_mentions_name(start, target, env_bare, depth + 1)
                || expr_mentions_name(second, target, env_bare, depth + 1)
                || expr_mentions_name(end, target, env_bare, depth + 1)
        }
        ExprKind::ListComp { body, clauses } => {
            expr_mentions_name(body, target, env_bare, depth + 1)
                || clauses.iter().any(|c| match c {
                    CompClause::Bind { iter, .. } => {
                        expr_mentions_name(iter, target, env_bare, depth + 1)
                    }
                    CompClause::Guard(e) | CompClause::Let { value: e, .. } => {
                        expr_mentions_name(e, target, env_bare, depth + 1)
                    }
                })
        }
        _ => false,
    }
}
