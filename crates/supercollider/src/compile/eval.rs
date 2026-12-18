use super::*;

impl ProgramCompiler {
    pub(super) fn eval_top_value(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        self.bump_step(expr.span)?;
        match &expr.kind {
            ExprKind::Number(n) => Ok(TopVal::Num(*n)),
            ExprKind::Bool(b) => Ok(TopVal::Bool(*b)),
            ExprKind::Symbol(s) => Ok(TopVal::Sym(s.clone())),
            ExprKind::String(s) => Ok(TopVal::Str(s.clone())),
            ExprKind::Nil => Ok(TopVal::Nil),
            ExprKind::Inf => Ok(TopVal::Num(f64::INFINITY)),
            ExprKind::Ident(name) => {
                if let Some(val) = self.vars.get(name) {
                    let w = top_val_weight(val);
                    if w > 1 {
                        self.charge_value_budget(w, expr.span)?;
                    }
                    Ok(self.vars[name].clone())
                } else if name == "pi" {
                    Ok(TopVal::Num(std::f64::consts::PI))
                } else {
                    Ok(TopVal::Expr(expr.clone()))
                }
            }
            ExprKind::EnvVar(name) => {
                if let Some(val) = self.env_vars.get(name) {
                    let w = top_val_weight(val);
                    if w > 1 {
                        self.charge_value_budget(w, expr.span)?;
                    }
                    Ok(self.env_vars[name].clone())
                } else {
                    Ok(TopVal::Expr(expr.clone()))
                }
            }
            ExprKind::Block { params, body } => {
                let mut free: Vec<String> = collect_free_vars(params, body).into_iter().collect();
                free.sort();
                let mut captured = HashMap::new();
                let mut env_weight = 1usize;
                let mut max_depth = 0usize;
                for name in free {
                    if let Some(val) = self.vars.get(&name) {
                        let w = top_val_weight(val);
                        let d = top_val_depth(val);
                        Self::ensure_depth(d.saturating_add(1), expr.span)?;
                        env_weight = env_weight.saturating_add(1).saturating_add(w);
                        Self::ensure_weight(env_weight, 1, expr.span)?;
                        max_depth = max_depth.max(d);
                        captured.insert(name, val.clone());
                    }
                }
                let _ = max_depth;
                if env_weight > 1 {
                    self.charge_value_budget(env_weight, expr.span)?;
                }
                Ok(TopVal::Closure {
                    params: Arc::from(params.as_slice()),
                    body: Arc::from(body.as_slice()),
                    env: Arc::new(captured),
                })
            }
            ExprKind::Event(entries) => {
                let mut map = HashMap::with_capacity(entries.len());
                let mut weight = 1usize;
                for (k, v_expr) in entries {
                    let val = self.eval_top_value(v_expr)?;
                    Self::ensure_depth(top_val_depth(&val).saturating_add(1), expr.span)?;
                    weight = weight
                        .saturating_add(1 + k.len() / 64)
                        .saturating_add(top_val_weight(&val));
                    Self::ensure_weight(weight, 1, expr.span)?;
                    map.insert(k.clone(), val);
                }
                Ok(TopVal::Event(map))
            }
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                for item in items {
                    let val = self.eval_top_value(item)?;
                    Self::ensure_depth(top_val_depth(&val).saturating_add(1), expr.span)?;
                    weight = weight.saturating_add(top_val_weight(&val));
                    Self::ensure_weight(weight, 1, expr.span)?;
                    out.push(val);
                }
                Ok(TopVal::Array(out))
            }
            ExprKind::SteppedRange { start, second, end } => {
                let a = self.eval_top_value(start)?.as_num().unwrap_or(0.0);
                let b = self.eval_top_value(second)?.as_num().unwrap_or(a + 1.0);
                let c = self.eval_top_value(end)?.as_num().unwrap_or(b);
                let step = b - a;
                let mut out = Vec::new();
                if step.abs() > 1e-12 && a.is_finite() && b.is_finite() && c.is_finite() {
                    let mut cur = a;
                    while out.len() < 512
                        && ((step > 0.0 && cur <= c + 1e-9) || (step < 0.0 && cur >= c - 1e-9))
                    {
                        out.push(TopVal::Num(cur));
                        cur += step;
                    }
                }
                Ok(TopVal::Array(out))
            }
            ExprKind::ListComp { body, clauses } => {
                let mut out = Vec::new();
                let mut weight = 1usize;
                self.eval_list_comp_top(body, clauses, 0, &mut out, &mut weight, expr.span)?;
                Ok(TopVal::Array(out))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.eval_top_value(inner),
                _ => Ok(TopVal::Expr(expr.clone())),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                if let Some(n) = self.eval_top_value(inner)?.as_num() {
                    Ok(TopVal::Num(-n))
                } else {
                    Ok(TopVal::Expr(expr.clone()))
                }
            }
            ExprKind::Binary { op, left, right } => {
                let l = self.eval_top_value(left)?;
                if *op == BinOp::CoalesceCall {
                    if !matches!(l, TopVal::Nil | TopVal::Expr(_)) {
                        return Ok(l);
                    }
                    if matches!(right.kind, ExprKind::Block { .. }) {
                        return self.eval_block_or_value(right);
                    }
                    return match self.eval_top_value(right)? {
                        TopVal::Closure { params, body, env } => {
                            self.invoke_closure(&params, &body, &env, Vec::new(), expr.span)
                        }
                        other => Ok(other),
                    };
                }
                let r = self.eval_top_value(right)?;
                let stream_op = match op {
                    BinOp::Add => Some(StreamBinOp::Add),
                    BinOp::Sub => Some(StreamBinOp::Sub),
                    BinOp::Mul => Some(StreamBinOp::Mul),
                    BinOp::Div => Some(StreamBinOp::Div),
                    BinOp::Mod => Some(StreamBinOp::Mod),
                    BinOp::Pow => Some(StreamBinOp::Pow),
                    _ => None,
                };
                if let Some(pat_op) = stream_op
                    && matches!(
                        (&l, &r),
                        (TopVal::ValueStream(_), _) | (_, TopVal::ValueStream(_))
                    )
                {
                    let ls = match l {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    };
                    let rs = match r {
                        TopVal::ValueStream(vs) => *vs,
                        other => ValueStream::Const(top_val_to_pat_val(other)),
                    };
                    let combined = ValueStream::Binary {
                        op: pat_op,
                        left: Box::new(ls),
                        right: Box::new(rs),
                    };
                    Self::ensure_stream(&combined, expr.span)?;
                    return Ok(TopVal::ValueStream(Box::new(combined)));
                }
                eval_top_binary(*op, l, r, expr)
            }
            ExprKind::AdverbBinary {
                op,
                adverb,
                left,
                right,
            } => {
                let l = self.eval_top_value(left)?;
                let r = self.eval_top_value(right)?;
                if *adverb == 't' || *adverb == 'x' {
                    let l_items = match l {
                        TopVal::Array(xs) => xs,
                        other => vec![other],
                    };
                    let r_items = match r {
                        TopVal::Array(xs) => xs,
                        other => vec![other],
                    };
                    let l_weight = l_items.iter().map(top_val_weight).max().unwrap_or(1);
                    let r_weight = r_items.iter().map(top_val_weight).max().unwrap_or(1);
                    Self::ensure_weight(
                        l_weight.max(r_weight),
                        l_items.len().saturating_mul(r_items.len()),
                        expr.span,
                    )?;
                    let mut out = Vec::new();
                    let mut total_weight = 1usize;
                    let extra_depth = if *adverb == 't' { 2 } else { 1 };
                    for a in &l_items {
                        if *adverb == 't' {
                            let mut row = Vec::with_capacity(r_items.len());
                            total_weight = total_weight.saturating_add(1);
                            Self::ensure_weight(total_weight, 1, expr.span)?;
                            for b in &r_items {
                                let cell = eval_top_binary(*op, a.clone(), b.clone(), expr)?;
                                Self::ensure_depth(
                                    top_val_depth(&cell).saturating_add(extra_depth),
                                    expr.span,
                                )?;
                                total_weight = total_weight.saturating_add(top_val_weight(&cell));
                                Self::ensure_weight(total_weight, 1, expr.span)?;
                                row.push(cell);
                            }
                            out.push(TopVal::Array(row));
                        } else {
                            for b in &r_items {
                                let cell = eval_top_binary(*op, a.clone(), b.clone(), expr)?;
                                Self::ensure_depth(
                                    top_val_depth(&cell).saturating_add(extra_depth),
                                    expr.span,
                                )?;
                                total_weight = total_weight.saturating_add(top_val_weight(&cell));
                                Self::ensure_weight(total_weight, 1, expr.span)?;
                                out.push(cell);
                            }
                        }
                    }
                    return Ok(TopVal::Array(out));
                }
                eval_top_binary(*op, l, r, expr)
            }
            ExprKind::Call { callee, args } => self.eval_top_call(callee, args, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if matches!(method.as_str(), "value" | "valueArray") {
                    self.eval_value_method(receiver, args, method == "valueArray", expr)
                } else {
                    self.eval_top_method_value(receiver, method, args, expr)
                }
            }
            ExprKind::Index { receiver, index } => {
                let recv = self.eval_top_value(receiver)?;
                let idx_val = self.eval_top_value(index)?;
                match recv {
                    TopVal::Array(items) => match idx_val {
                        TopVal::Array(indices) => {
                            let mut out = Vec::with_capacity(indices.len());
                            let mut weight = 1usize;
                            for iv in &indices {
                                if let Some(i) = checked_array_index(iv, items.len()) {
                                    let w = top_val_weight(&items[i]);
                                    weight = weight.saturating_add(w);
                                    Self::ensure_weight(weight, 1, expr.span)?;
                                    out.push(items[i].clone());
                                }
                            }
                            Ok(TopVal::Array(out))
                        }
                        other => Ok(checked_array_index(&other, items.len())
                            .map(|idx| items[idx].clone())
                            .unwrap_or(TopVal::Nil)),
                    },
                    TopVal::Event(map) => {
                        if let Some(key) = idx_val.as_str_or_sym() {
                            Ok(map.get(key).cloned().unwrap_or(TopVal::Nil))
                        } else if let Some(key) = self.eval_sym_or_str(index) {
                            Ok(map.get(&key).cloned().unwrap_or(TopVal::Nil))
                        } else {
                            Ok(TopVal::Nil)
                        }
                    }
                    _ => Ok(TopVal::Nil),
                }
            }
            _ => Ok(TopVal::Expr(expr.clone())),
        }
    }

    pub(super) fn eval_list_comp_top(
        &mut self,
        body: &Expr,
        clauses: &[CompClause],
        idx: usize,
        out: &mut Vec<TopVal>,
        weight: &mut usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if idx >= MAX_CALL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: list comprehension depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        if out.len() >= 256 {
            return Ok(());
        }
        let Some(clause) = clauses.get(idx) else {
            self.bump_step(span)?;
            let val = self.eval_top_value(body)?;
            Self::ensure_depth(top_val_depth(&val).saturating_add(1), span)?;
            *weight = weight.saturating_add(top_val_weight(&val));
            Self::ensure_weight(*weight, 1, span)?;
            out.push(val);
            return Ok(());
        };
        match clause {
            CompClause::Bind { name, iter } => {
                let items = match self.eval_top_value(iter)? {
                    TopVal::Array(items) => items,
                    other => vec![other],
                };
                for item in items.into_iter().take(64) {
                    if out.len() >= 256 {
                        break;
                    }
                    let saved = self.vars.insert(name.clone(), item);
                    let res = self.eval_list_comp_top(body, clauses, idx + 1, out, weight, span);
                    match saved {
                        Some(prev) => {
                            self.vars.insert(name.clone(), prev);
                        }
                        None => {
                            self.vars.remove(name);
                        }
                    }
                    res?;
                }
                Ok(())
            }
            CompClause::Guard(cond) => {
                if self.eval_top_value(cond)?.as_bool() {
                    self.eval_list_comp_top(body, clauses, idx + 1, out, weight, span)?;
                }
                Ok(())
            }
            CompClause::Let { name, value } => {
                let v = self.eval_top_value(value)?;
                let saved = self.vars.insert(name.clone(), v);
                let res = self.eval_list_comp_top(body, clauses, idx + 1, out, weight, span);
                match saved {
                    Some(prev) => {
                        self.vars.insert(name.clone(), prev);
                    }
                    None => {
                        self.vars.remove(name);
                    }
                }
                res
            }
        }
    }

    fn eval_bound_call_args(
        &mut self,
        args: &[Arg],
        unpack_array: bool,
    ) -> Result<Vec<TopVal>, Diagnostic> {
        if unpack_array && args.len() == 1 {
            return match self.eval_top_value(&args[0].value)? {
                TopVal::Array(items) => Ok(items),
                other => Ok(vec![other]),
            };
        }
        let mut bound = Vec::with_capacity(args.len());
        for a in args {
            bound.push(self.eval_top_value(&a.value)?);
        }
        Ok(bound)
    }

    fn invoke_closure(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        env: &HashMap<String, TopVal>,
        bound: Vec<TopVal>,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let mut saved: Vec<(String, Option<TopVal>)> = Vec::with_capacity(env.len());
        for (k, v) in env {
            // Preserve forward-declared recursive bindings (`var f; f = { f.value }`)
            // where the capture snapshot saw `nil` before assignment of the closure.
            if matches!(v, TopVal::Nil) && matches!(self.vars.get(k), Some(TopVal::Closure { .. }))
            {
                continue;
            }
            let w = top_val_weight(v);
            if w > 1
                && let Err(err) = self.charge_value_budget(w, span)
            {
                for (sk, sprev) in saved.into_iter().rev() {
                    match sprev {
                        Some(old) => {
                            self.vars.insert(sk, old);
                        }
                        None => {
                            self.vars.remove(&sk);
                        }
                    }
                }
                return Err(err);
            }
            let prev = self.vars.insert(k.clone(), v.clone());
            saved.push((k.clone(), prev));
        }
        let res = self.call_block(params, body, bound, span);
        for (k, prev) in saved.into_iter().rev() {
            match prev {
                Some(old) => {
                    self.vars.insert(k, old);
                }
                None => {
                    self.vars.remove(&k);
                }
            }
        }
        res
    }

    /// Fast, small-frame dispatcher for `.value` / `.valueArray` so recursive
    /// closure calls do not push the large `eval_top_method_value` frame per level.
    #[inline(never)]
    fn eval_value_method(
        &mut self,
        receiver: &Expr,
        args: &[Arg],
        unpack_array: bool,
        orig: &Expr,
    ) -> Result<TopVal, Diagnostic> {
        if let ExprKind::Block { params, body } = &receiver.kind {
            let bound = self.eval_bound_call_args(args, unpack_array)?;
            return self.call_block(params, body, bound, orig.span);
        }
        let recv_val = self.eval_top_value(receiver)?;
        match recv_val {
            TopVal::Expr(expr) => {
                if let ExprKind::Block { params, body } = &expr.kind {
                    let bound = self.eval_bound_call_args(args, unpack_array)?;
                    self.call_block(params, body, bound, orig.span)
                } else {
                    if self.call_depth >= MAX_CALL_DEPTH {
                        return Err(Diagnostic {
                            message: "supercollider: call depth limit exceeded".to_owned(),
                            offset: Some(orig.span.start),
                        });
                    }
                    self.call_depth += 1;
                    let res = self.eval_top_value(&expr);
                    self.call_depth -= 1;
                    res
                }
            }
            TopVal::Closure { params, body, env } => {
                let bound = self.eval_bound_call_args(args, unpack_array)?;
                self.invoke_closure(&params, &body, &env, bound, orig.span)
            }
            other => Ok(other),
        }
    }

    /// Run a block with positional parameter bindings, guarding recursion depth and
    /// restoring only the bound parameters on every exit path (including errors).
    pub(super) fn call_block(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        bound_args: Vec<TopVal>,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: call depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        self.call_depth += 1;
        let mut saved: Vec<(String, Option<TopVal>)> = Vec::with_capacity(params.len());
        let mut bind_err: Option<Diagnostic> = None;
        for (i, p) in params.iter().enumerate() {
            let val = if let Some(v) = bound_args.get(i) {
                v.clone()
            } else if let Some(def) = &p.default {
                match self.eval_top_value(def) {
                    Ok(v) => v,
                    Err(err) => {
                        bind_err = Some(err);
                        break;
                    }
                }
            } else {
                TopVal::Nil
            };
            saved.push((p.name.clone(), self.vars.insert(p.name.clone(), val)));
        }
        let res = match bind_err {
            Some(err) => Err(err),
            None => self.eval_block_stmts_in_scope(body),
        };
        for (name, prev) in saved.into_iter().rev() {
            match prev {
                Some(v) => {
                    self.vars.insert(name, v);
                }
                None => {
                    self.vars.remove(&name);
                }
            }
        }
        self.call_depth -= 1;
        res
    }

    pub(super) fn eval_collection_callback(
        &mut self,
        cb_expr: &Expr,
        item: TopVal,
        idx: usize,
    ) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            // Partial application expression like `_.midicps`, `_.digit`, or `_ * 2`
            let saved = self.vars.insert("_".to_owned(), item);
            let res = self.eval_top_value(cb_expr);
            match saved {
                Some(prev) => {
                    self.vars.insert("_".to_owned(), prev);
                }
                None => {
                    self.vars.remove("_");
                }
            }
            return res;
        };
        self.call_block(
            params,
            body,
            vec![item, TopVal::Num(idx as f64)],
            cb_expr.span,
        )
    }

    pub(super) fn eval_inject_callback(
        &mut self,
        cb_expr: &Expr,
        acc: TopVal,
        item: TopVal,
    ) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            return Ok(acc);
        };
        self.call_block(params, body, vec![acc, item], cb_expr.span)
    }

    pub(super) fn eval_block_or_value(&mut self, expr: &Expr) -> Result<TopVal, Diagnostic> {
        let ExprKind::Block { body, .. } = &expr.kind else {
            return self.eval_top_value(expr);
        };
        self.eval_block_stmts_in_scope(body)
    }

    pub(super) fn eval_block_stmts_in_scope(
        &mut self,
        body: &[Stmt],
    ) -> Result<TopVal, Diagnostic> {
        // Save any caller bindings shadowed by `var` declarations inside `body` so
        // block-local declarations do not leak or overwrite caller variables on exit.
        let mut declared: HashSet<String> = HashSet::new();
        let mut saved_locals: Vec<(String, Option<TopVal>)> = Vec::new();
        let mut res = Ok(TopVal::Nil);
        for (i, s) in body.iter().enumerate() {
            let is_last = i + 1 == body.len();
            if let Stmt::VarDecl { bindings, .. } = s {
                for (name, init) in bindings {
                    let val = match init {
                        Some(expr) => match self.eval_top_value(expr) {
                            Ok(v) => v,
                            Err(err) => {
                                res = Err(err);
                                break;
                            }
                        },
                        None => TopVal::Nil,
                    };
                    let prev = self.vars.insert(name.clone(), val);
                    if declared.insert(name.clone()) {
                        saved_locals.push((name.clone(), prev));
                    }
                }
                if res.is_err() {
                    break;
                }
                if is_last {
                    res = Ok(TopVal::Nil);
                }
                continue;
            }
            if !is_last {
                if let Err(err) = self.eval_top_stmt(s) {
                    res = Err(err);
                    break;
                }
                continue;
            }
            match s {
                Stmt::VarDecl { .. } => {
                    res = self.eval_top_stmt(s).map(|()| TopVal::Nil);
                }
                Stmt::Expr(e) => match &e.kind {
                    ExprKind::Assign { .. }
                    | ExprKind::Binary {
                        op: BinOp::ProxyChain,
                        ..
                    } => {
                        res = self.eval_top_expr(e).map(|()| TopVal::Nil);
                    }
                    ExprKind::MethodCall { method, .. }
                        if matches!(
                            method.as_str(),
                            "play"
                                | "add"
                                | "store"
                                | "load"
                                | "stop"
                                | "clear"
                                | "set"
                                | "xset"
                                | "free"
                                | "release"
                                | "fork"
                                | "do"
                        ) =>
                    {
                        res = self.eval_top_expr(e).map(|()| TopVal::Nil);
                    }
                    _ => {
                        res = self.eval_top_value(e);
                    }
                },
            }
        }
        for (name, prev) in saved_locals.into_iter().rev() {
            match prev {
                Some(v) => {
                    self.vars.insert(name, v);
                }
                None => {
                    self.vars.remove(&name);
                }
            }
        }
        res
    }

    pub(super) fn exec_block_as_stmts(&mut self, expr: &Expr) -> Result<(), Diagnostic> {
        let ExprKind::Block { body, .. } = &expr.kind else {
            let _ = self.eval_top_value(expr)?;
            return Ok(());
        };
        for s in body {
            self.eval_top_stmt(s)?;
        }
        Ok(())
    }

    pub(super) fn exec_top_callback(
        &mut self,
        cb_expr: &Expr,
        item: TopVal,
        idx: usize,
    ) -> Result<(), Diagnostic> {
        let ExprKind::Block { params, body } = &cb_expr.kind else {
            return Ok(());
        };
        let _ = self.call_block(
            params,
            body,
            vec![item, TopVal::Num(idx as f64)],
            cb_expr.span,
        )?;
        Ok(())
    }
}
