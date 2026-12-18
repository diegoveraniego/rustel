use super::*;
use crate::compile::value::num_eq;

type PfuncEvalFn = Arc<
    dyn Fn(&HashMap<String, PatVal>, Option<&PatVal>, &[PatVal], &mut PatRng, &mut usize) -> PatVal
        + Send
        + Sync,
>;

const MAX_PFUNC_EXPR_DEPTH: usize = 256;

fn const_eval_fn(val: f64) -> PfuncEvalFn {
    Arc::new(move |_, _, _, _, _| PatVal::Num(val))
}

#[inline]
fn debit_step(budget: &mut usize) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    true
}

#[inline]
fn sanitize_num(val: f64) -> f64 {
    if val.is_finite() { val } else { 0.0 }
}

#[inline]
fn finite_to_i64(val: f64) -> i64 {
    if val.is_finite() {
        val.round()
            .clamp(-9_007_199_254_740_992.0, 9_007_199_254_740_992.0) as i64
    } else {
        0
    }
}

fn pat_val_eq(a: &PatVal, b: &PatVal, depth: usize) -> bool {
    if depth > MAX_PAT_VAL_DEPTH {
        return false;
    }
    match (a, b) {
        (PatVal::Num(x), PatVal::Num(y)) | (PatVal::Rest(x), PatVal::Rest(y)) => {
            num_eq(*x, *y, 1e-12)
        }
        (PatVal::Sym(x), PatVal::Sym(y)) => x == y,
        (PatVal::Array(xs), PatVal::Array(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| pat_val_eq(x, y, depth + 1))
        }
        (PatVal::Scale(x), PatVal::Scale(y)) => x == y,
        (PatVal::Tuning(x), PatVal::Tuning(y)) => x == y,
        _ => false,
    }
}

fn is_pfunc_value_method(method: &str) -> bool {
    matches!(
        method,
        "if" | "choose"
            | "rand"
            | "rand2"
            | "linrand"
            | "bilinrand"
            | "sum3rand"
            | "rrand"
            | "exprand"
            | "coin"
            | "postln"
            | "post"
            | "linlin"
            | "linexp"
            | "explin"
            | "expexp"
            | "min"
            | "max"
            | "gcd"
            | "lcm"
            | "div"
            | "and"
            | "or"
            | "clip"
            | "wrap"
            | "fold"
            | "midicps"
            | "cpsmidi"
            | "midiratio"
            | "ratiomidi"
            | "dbamp"
            | "ampdb"
            | "cpsoct"
            | "octcps"
            | "abs"
            | "neg"
            | "round"
            | "floor"
            | "ceil"
            | "frac"
            | "trunc"
            | "squared"
            | "cubed"
            | "sqrt"
            | "sin"
            | "cos"
            | "tan"
            | "tanh"
            | "exp"
            | "log"
            | "log2"
            | "log10"
            | "reciprocal"
            | "sign"
            | "asFloat"
            | "asInteger"
            | "softclip"
            | "distort"
    )
}

impl ProgramCompiler {
    pub(super) fn compile_pfunc(&mut self, expr: &Expr) -> Result<PatFn, Diagnostic> {
        let ExprKind::Block { params, body } = &expr.kind else {
            let saved_locals = std::mem::take(&mut self.pfunc_locals);
            let res = self.expr_to_pat_fn(expr, "ev", 0);
            self.pfunc_locals = saved_locals;
            let eval_fn = res?;
            return Ok(Arc::new(move |ev, input, rng, budget| {
                eval_fn(ev, input, &[], rng, budget)
            }));
        };
        let ev_param = params.first().map(|p| p.name.as_str()).unwrap_or("ev");
        if body.is_empty() {
            return Ok(const_pat_fn(0.0));
        }
        let saved_locals = std::mem::take(&mut self.pfunc_locals);
        let result = (|| -> Result<PatFn, Diagnostic> {
            let mut var_inits: Vec<PfuncEvalFn> = Vec::new();
            let mut last_fn: Option<PfuncEvalFn> = None;
            for (i, stmt) in body.iter().enumerate() {
                let is_last = i + 1 == body.len();
                match stmt {
                    Stmt::VarDecl { bindings, .. } => {
                        for (name, init) in bindings {
                            let f = match init {
                                Some(init_expr) => self.expr_to_pat_fn(init_expr, ev_param, 0)?,
                                None => const_eval_fn(0.0),
                            };
                            let slot = var_inits.len();
                            var_inits.push(f);
                            self.pfunc_locals.insert(name.clone(), slot);
                        }
                        if is_last {
                            last_fn = Some(const_eval_fn(0.0));
                        }
                    }
                    Stmt::Expr(e) => {
                        let f = self.expr_to_pat_fn(e, ev_param, 0)?;
                        if is_last {
                            last_fn = Some(f);
                        }
                    }
                }
            }
            let body_fn = last_fn.unwrap_or_else(|| const_eval_fn(0.0));
            Ok(Arc::new(move |ev, input, rng, budget| {
                // Evaluate each `var` initializer once per invocation into an indexed slot
                // so diamond DAGs stay linear and stateful RNG calls match across references.
                let mut locals = Vec::with_capacity(var_inits.len());
                for init in &var_inits {
                    if *budget == 0 {
                        return PatVal::Num(0.0);
                    }
                    locals.push(init(ev, input, &locals, rng, budget));
                }
                body_fn(ev, input, &locals, rng, budget)
            }))
        })();
        self.pfunc_locals = saved_locals;
        result
    }

    fn expr_to_pat_fn(
        &mut self,
        expr: &Expr,
        ev_param: &str,
        depth: usize,
    ) -> Result<PfuncEvalFn, Diagnostic> {
        if depth > MAX_PFUNC_EXPR_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: expression nesting limit exceeded in Pfunc".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        let next_depth = depth + 1;
        match &expr.kind {
            ExprKind::Number(n) => {
                let val = *n;
                Ok(const_eval_fn(val))
            }
            ExprKind::Bool(b) => Ok(const_eval_fn(if *b { 1.0 } else { 0.0 })),
            ExprKind::Nil => Ok(Arc::new(|_, _, _, _, _| PatVal::Rest(0.25))),
            ExprKind::Inf => Ok(const_eval_fn(f64::INFINITY)),
            ExprKind::Symbol(s) | ExprKind::String(s) => {
                let val = if s == "rest" {
                    PatVal::Rest(0.25)
                } else {
                    PatVal::Sym(s.clone())
                };
                Ok(Arc::new(move |_, _, _, _, budget| {
                    if !charge_pat_val(&val, budget) {
                        return PatVal::Num(0.0);
                    }
                    val.clone()
                }))
            }
            // Direct reference to piped parameter (`Pfuncn({ |x| x * 2 }) <> Pkey(\dur)`)
            ExprKind::Ident(name) if name == ev_param => Ok(Arc::new(|_, input, _, _, budget| {
                let Some(val) = input else {
                    return PatVal::Num(0.0);
                };
                if !charge_pat_val(val, budget) {
                    return PatVal::Num(0.0);
                }
                val.clone()
            })),
            ExprKind::Ident(name) => {
                if let Some(&slot) = self.pfunc_locals.get(name) {
                    Ok(Arc::new(move |_, _, locals, _, budget| {
                        let Some(val) = locals.get(slot) else {
                            return PatVal::Num(0.0);
                        };
                        if !charge_pat_val(val, budget) {
                            return PatVal::Num(0.0);
                        }
                        val.clone()
                    }))
                } else if let Some(v) = self.vars.get(name) {
                    let w = top_val_weight(v);
                    // Explicit clone to snapshot the captured outer binding into the `PatFn`.
                    let captured = v.clone();
                    self.charge_value_budget(w, expr.span)?;
                    let pv = top_val_to_pat_val(captured);
                    Ok(Arc::new(move |_, _, _, _, budget| {
                        if !charge_pat_val(&pv, budget) {
                            return PatVal::Num(0.0);
                        }
                        pv.clone()
                    }))
                } else {
                    Err(Diagnostic {
                        message: format!("supercollider: undefined identifier '{name}' in Pfunc"),
                        offset: Some(expr.span.start),
                    })
                }
            }
            ExprKind::EnvVar(name) => {
                let pv = if let Some(v) = self.env_vars.get(name) {
                    let w = top_val_weight(v);
                    // Explicit clone to snapshot the captured environment variable.
                    let captured = v.clone();
                    self.charge_value_budget(w, expr.span)?;
                    top_val_to_pat_val(captured)
                } else {
                    PatVal::Num(0.0)
                };
                Ok(Arc::new(move |_, _, _, _, budget| {
                    if !charge_pat_val(&pv, budget) {
                        return PatVal::Num(0.0);
                    }
                    pv.clone()
                }))
            }
            // `ev[\degree]` or `ev.at(\degree)`
            ExprKind::Index { receiver, index } if ident_name(receiver) == Some(ev_param) => {
                let key = self
                    .eval_sym_or_str(index)
                    .unwrap_or_else(|| "degree".to_owned());
                Ok(Arc::new(move |ev, _, _, _, budget| {
                    let Some(val) = ev.get(&key) else {
                        return PatVal::Num(0.0);
                    };
                    if !charge_pat_val(val, budget) {
                        return PatVal::Num(0.0);
                    }
                    val.clone()
                }))
            }
            ExprKind::Index { .. } => {
                let val = self.eval_top_value(expr)?;
                let pv = top_val_to_pat_val(val);
                Ok(Arc::new(move |_, _, _, _, budget| {
                    if !charge_pat_val(&pv, budget) {
                        return PatVal::Num(0.0);
                    }
                    pv.clone()
                }))
            }
            ExprKind::Array(items) => {
                let mut fns = Vec::with_capacity(items.len().min(MAX_PAT_VAL_WEIGHT));
                for item in items.iter().take(MAX_PAT_VAL_WEIGHT) {
                    fns.push(self.expr_to_pat_fn(item, ev_param, next_depth)?);
                }
                Ok(Arc::new(move |ev, input, locals, rng, budget| {
                    if !debit_step(budget) {
                        return PatVal::Num(0.0);
                    }
                    let mut out = Vec::with_capacity(fns.len().min(*budget));
                    let mut weight = 1usize;
                    for f in &fns {
                        if *budget == 0 {
                            break;
                        }
                        let v = f(ev, input, locals, rng, budget);
                        let w = v.weight_capped(MAX_PAT_VAL_WEIGHT + 1);
                        if weight.saturating_add(w) > MAX_PAT_VAL_WEIGHT
                            || v.depth_capped(MAX_PAT_VAL_DEPTH) >= MAX_PAT_VAL_DEPTH
                        {
                            *budget = 0;
                            break;
                        }
                        weight += w;
                        out.push(v);
                    }
                    PatVal::Array(out)
                }))
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                if ident_name(receiver) == Some(ev_param)
                    && (method == "at" || !is_pfunc_value_method(method))
                {
                    let key = if method == "at" {
                        args.first()
                            .and_then(|a| self.eval_sym_or_str(&a.value))
                            .unwrap_or_else(|| "degree".to_owned())
                    } else {
                        method.clone()
                    };
                    return Ok(Arc::new(move |ev, input, _, _, budget| {
                        let Some(val) = ev.get(&key).or(input) else {
                            return PatVal::Num(0.0);
                        };
                        if !charge_pat_val(val, budget) {
                            return PatVal::Num(0.0);
                        }
                        val.clone()
                    }));
                }
                if method == "if" {
                    let cond = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let then_fn = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                        None => const_eval_fn(0.0),
                    };
                    let else_fn = match args.get(1) {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                        None => const_eval_fn(0.0),
                    };
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        if cond(ev, input, locals, rng, budget).as_f64().unwrap_or(0.0) != 0.0 {
                            then_fn(ev, input, locals, rng, budget)
                        } else {
                            else_fn(ev, input, locals, rng, budget)
                        }
                    }));
                }
                if method == "choose"
                    && let Ok(TopVal::Array(items)) = self.eval_top_value(receiver)
                    && !items.is_empty()
                {
                    let choices: Vec<PatVal> = items.into_iter().map(top_val_to_pat_val).collect();
                    return Ok(Arc::new(move |_, _, _, rng, budget| {
                        let picked = &choices[rng.index(choices.len())];
                        if !charge_pat_val(picked, budget) {
                            return PatVal::Num(0.0);
                        }
                        picked.clone()
                    }));
                }
                if matches!(
                    method.as_str(),
                    "rand" | "rand2" | "linrand" | "bilinrand" | "sum3rand"
                ) {
                    let bound_fn = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let mode = method.clone();
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let bound = bound_fn(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(1.0);
                        let val = match mode.as_str() {
                            "rand2" => (rng.unit() * 2.0 - 1.0) * bound,
                            "linrand" => rng.unit().min(rng.unit()) * bound,
                            "bilinrand" => (rng.unit() - rng.unit()) * bound,
                            "sum3rand" => {
                                ((rng.unit() + rng.unit() + rng.unit()) / 1.5 - 1.0) * bound
                            }
                            _ => rng.unit() * bound,
                        };
                        PatVal::Num(sanitize_num(val))
                    }));
                }
                if method == "rrand" || method == "exprand" {
                    let lo_fn = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let hi_fn = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                        None => const_eval_fn(1.0),
                    };
                    let is_exp = method == "exprand";
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let lo = lo_fn(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(0.0);
                        let hi = hi_fn(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(1.0);
                        let u = rng.unit();
                        let val = if is_exp && lo > 0.0 && hi > 0.0 {
                            lo * libm::pow(hi / lo, u)
                        } else {
                            lo + (hi - lo) * u
                        };
                        PatVal::Num(sanitize_num(val))
                    }));
                }
                if method == "coin" {
                    let p_fn = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let p = p_fn(ev, input, locals, rng, budget).as_f64().unwrap_or(0.5);
                        PatVal::Num(if rng.unit() < p { 1.0 } else { 0.0 })
                    }));
                }
                if matches!(method.as_str(), "postln" | "post") {
                    return self.expr_to_pat_fn(receiver, ev_param, next_depth);
                }
                if matches!(method.as_str(), "linlin" | "linexp" | "explin" | "expexp") {
                    let inner = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let src_exp = method == "explin" || method == "expexp";
                    let dst_exp = method == "linexp" || method == "expexp";
                    let sl = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(if src_exp { 0.01 } else { 0.0 });
                    let sh = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0);
                    let dl = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(if dst_exp { 1.0 } else { 0.0 });
                    let dh = args
                        .get(3)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(if dst_exp { 2.0 } else { 1.0 });
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let x = inner(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(0.0);
                        let norm = if src_exp && sl > 0.0 && sh > 0.0 && x > 0.0 {
                            let d = libm::log(sh / sl);
                            if d.abs() > 1e-12 {
                                (libm::log(x / sl) / d).clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        } else {
                            let span = sh - sl;
                            if span.abs() > 1e-12 {
                                ((x - sl) / span).clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        };
                        let y = if dst_exp && dl > 0.0 && dh > 0.0 {
                            dl * libm::pow(dh / dl, norm)
                        } else {
                            dl + norm * (dh - dl)
                        };
                        PatVal::Num(sanitize_num(y))
                    }));
                }
                if matches!(
                    method.as_str(),
                    "min" | "max" | "gcd" | "lcm" | "div" | "and" | "or"
                ) {
                    let lhs = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let rhs = match args.first() {
                        Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                        None => const_eval_fn(0.0),
                    };
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let a = lhs(ev, input, locals, rng, budget).as_f64().unwrap_or(0.0);
                        let b = rhs(ev, input, locals, rng, budget).as_f64().unwrap_or(0.0);
                        let y = match m.as_str() {
                            "min" => a.min(b),
                            "max" => a.max(b),
                            "and" => f64::from(a != 0.0 && b != 0.0),
                            "or" => f64::from(a != 0.0 || b != 0.0),
                            "div" => finite_to_i64(a)
                                .checked_div_euclid(finite_to_i64(b))
                                .unwrap_or(0) as f64,
                            _ => {
                                let ua = finite_to_i64(a).unsigned_abs();
                                let ub = finite_to_i64(b).unsigned_abs();
                                let (mut x, mut yv) = (ua, ub);
                                while yv != 0 {
                                    let t = x % yv;
                                    x = yv;
                                    yv = t;
                                }
                                let g = x.max(1);
                                if m == "lcm" {
                                    (ua / g).saturating_mul(ub) as f64
                                } else {
                                    g as f64
                                }
                            }
                        };
                        PatVal::Num(sanitize_num(y))
                    }));
                }
                if matches!(method.as_str(), "clip" | "wrap" | "fold") {
                    let inner = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let lo = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0);
                    let hi = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0);
                    let (a, b) = (lo.min(hi), lo.max(hi));
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let x = inner(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(0.0);
                        let range = b - a;
                        let y = match m.as_str() {
                            "wrap" if range.is_finite() && range > 1e-12 => {
                                a + (x - a).rem_euclid(range)
                            }
                            "fold" if range.is_finite() && range > 1e-12 => {
                                let p = (x - a).rem_euclid(2.0 * range);
                                if p <= range { a + p } else { b - (p - range) }
                            }
                            _ => x.clamp(a, b),
                        };
                        PatVal::Num(sanitize_num(y))
                    }));
                }
                if matches!(
                    method.as_str(),
                    "midicps"
                        | "cpsmidi"
                        | "midiratio"
                        | "ratiomidi"
                        | "dbamp"
                        | "ampdb"
                        | "cpsoct"
                        | "octcps"
                        | "abs"
                        | "neg"
                        | "round"
                        | "floor"
                        | "ceil"
                        | "frac"
                        | "trunc"
                        | "squared"
                        | "cubed"
                        | "sqrt"
                        | "sin"
                        | "cos"
                        | "tan"
                        | "tanh"
                        | "exp"
                        | "log"
                        | "log2"
                        | "log10"
                        | "reciprocal"
                        | "sign"
                        | "asFloat"
                        | "asInteger"
                        | "softclip"
                        | "distort"
                ) {
                    let inner = self.expr_to_pat_fn(receiver, ev_param, next_depth)?;
                    let m = method.clone();
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let x = inner(ev, input, locals, rng, budget)
                            .as_f64()
                            .unwrap_or(0.0);
                        let y = match m.as_str() {
                            "midicps" => crate::units::midi_cps(x),
                            "cpsmidi" => crate::units::cps_midi(x),
                            "midiratio" => crate::units::midi_ratio(x),
                            "ratiomidi" => crate::units::ratio_midi(x),
                            "dbamp" => crate::units::db_amp(x),
                            "ampdb" => crate::units::amp_db(x),
                            "cpsoct" => crate::units::cps_oct(x),
                            "octcps" => crate::units::oct_cps(x),
                            "abs" => x.abs(),
                            "neg" => -x,
                            "round" => x.round(),
                            "floor" => x.floor(),
                            "ceil" => x.ceil(),
                            "frac" => x.fract(),
                            "trunc" | "asInteger" => x.trunc(),
                            "squared" => x * x,
                            "cubed" => x * x * x,
                            "sqrt" => x.max(0.0).sqrt(),
                            "sin" => libm::sin(x),
                            "cos" => libm::cos(x),
                            "tan" => libm::tan(x),
                            "tanh" => libm::tanh(x),
                            "exp" => libm::exp(x),
                            "log" => libm::log(x.max(1e-12)),
                            "log2" => libm::log2(x.max(1e-12)),
                            "log10" => libm::log10(x.max(1e-12)),
                            "reciprocal" => {
                                if x.abs() > 1e-12 {
                                    1.0 / x
                                } else {
                                    0.0
                                }
                            }
                            "sign" => {
                                if x > 0.0 {
                                    1.0
                                } else if x < 0.0 {
                                    -1.0
                                } else {
                                    0.0
                                }
                            }
                            "softclip" => {
                                let ax = x.abs();
                                if ax <= 0.5 {
                                    x
                                } else {
                                    (ax - 0.25) / ax * x.signum()
                                }
                            }
                            "distort" => x / (1.0 + x.abs()),
                            _ => x,
                        };
                        PatVal::Num(sanitize_num(y))
                    }));
                }
                // Static collection/class method calls (e.g. `[0, 2, 4].at(0)`, `Scale.minor`)
                let val = self.eval_top_value(expr)?;
                if !matches!(val, TopVal::Expr(_)) {
                    let pv = top_val_to_pat_val(val);
                    return Ok(Arc::new(move |_, _, _, _, budget| {
                        if !charge_pat_val(&pv, budget) {
                            return PatVal::Num(0.0);
                        }
                        pv.clone()
                    }));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unknown method '{method}' in Pfunc"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Call { callee, args }
                if matches!(ident_name(callee), Some("rrand" | "exprand")) =>
            {
                let lo_fn = match args.first() {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                    None => const_eval_fn(0.0),
                };
                let hi_fn = match args.get(1) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                    None => const_eval_fn(1.0),
                };
                let is_exp = ident_name(callee) == Some("exprand");
                Ok(Arc::new(move |ev, input, locals, rng, budget| {
                    if !debit_step(budget) {
                        return PatVal::Num(0.0);
                    }
                    let lo = lo_fn(ev, input, locals, rng, budget)
                        .as_f64()
                        .unwrap_or(0.0);
                    let hi = hi_fn(ev, input, locals, rng, budget)
                        .as_f64()
                        .unwrap_or(1.0);
                    let u = rng.unit();
                    let val = if is_exp && lo > 0.0 && hi > 0.0 {
                        lo * libm::pow(hi / lo, u)
                    } else {
                        lo + (hi - lo) * u
                    };
                    PatVal::Num(sanitize_num(val))
                }))
            }
            ExprKind::Call { callee, args } if ident_name(callee) == Some("if") => {
                let cond = match args.first() {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                    None => const_eval_fn(0.0),
                };
                let then_fn = match args.get(1) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                    None => const_eval_fn(0.0),
                };
                let else_fn = match args.get(2) {
                    Some(a) => self.expr_to_pat_fn(&a.value, ev_param, next_depth)?,
                    None => const_eval_fn(0.0),
                };
                Ok(Arc::new(move |ev, input, locals, rng, budget| {
                    if !debit_step(budget) {
                        return PatVal::Num(0.0);
                    }
                    if cond(ev, input, locals, rng, budget).as_f64().unwrap_or(0.0) != 0.0 {
                        then_fn(ev, input, locals, rng, budget)
                    } else {
                        else_fn(ev, input, locals, rng, budget)
                    }
                }))
            }
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Rest") => {
                let d = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.25);
                Ok(Arc::new(move |_, _, _, _, _| PatVal::Rest(d)))
            }
            ExprKind::Call { callee, .. } => {
                let name = ident_name(callee).unwrap_or("?");
                if matches!(
                    name,
                    "linrand"
                        | "bilinrand"
                        | "sum3rand"
                        | "rand"
                        | "rand2"
                        | "switch"
                        | "case"
                        | "Array"
                        | "Scale"
                        | "Tuning"
                        | "Env"
                        | "postln"
                        | "post"
                        | "postf"
                ) || self.vars.contains_key(name)
                {
                    let val = self.eval_top_value(expr)?;
                    let pv = top_val_to_pat_val(val);
                    return Ok(Arc::new(move |_, _, _, _, budget| {
                        if !charge_pat_val(&pv, budget) {
                            return PatVal::Num(0.0);
                        }
                        pv.clone()
                    }));
                }
                Err(Diagnostic {
                    message: format!("supercollider: unknown function '{name}' in Pfunc"),
                    offset: Some(expr.span.start),
                })
            }
            ExprKind::Block { body, .. } => {
                let mut last = None;
                for stmt in body {
                    if let Stmt::Expr(e) = stmt {
                        last = Some(self.expr_to_pat_fn(e, ev_param, next_depth)?);
                    }
                }
                Ok(last.unwrap_or_else(|| const_eval_fn(0.0)))
            }
            ExprKind::Binary { op, left, right } => {
                let l = self.expr_to_pat_fn(left, ev_param, next_depth)?;
                let r = self.expr_to_pat_fn(right, ev_param, next_depth)?;
                let bop = *op;
                if matches!(bop, BinOp::Coalesce | BinOp::CoalesceCall) {
                    return Ok(Arc::new(move |ev, input, locals, rng, budget| {
                        if !debit_step(budget) {
                            return PatVal::Num(0.0);
                        }
                        let lv = l(ev, input, locals, rng, budget);
                        if matches!(lv, PatVal::Rest(_)) {
                            r(ev, input, locals, rng, budget)
                        } else {
                            lv
                        }
                    }));
                }
                Ok(Arc::new(move |ev, input, locals, rng, budget| {
                    if !debit_step(budget) {
                        return PatVal::Num(0.0);
                    }
                    let lv = l(ev, input, locals, rng, budget);
                    let rv = r(ev, input, locals, rng, budget);
                    if matches!(bop, BinOp::Eq | BinOp::Neq) {
                        let eq = pat_val_eq(&lv, &rv, 0);
                        return PatVal::Num(f64::from(if bop == BinOp::Eq { eq } else { !eq }));
                    }
                    let a = lv.as_f64().unwrap_or(0.0);
                    let b = rv.as_f64().unwrap_or(0.0);
                    let y = match bop {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::Mul => a * b,
                        BinOp::Div if b.abs() > 1e-12 => a / b,
                        BinOp::Div => 0.0,
                        BinOp::Mod if b.abs() > 1e-12 => a.rem_euclid(b),
                        BinOp::Mod => 0.0,
                        BinOp::Pow => libm::pow(a, b),
                        BinOp::Lt => f64::from(a < b),
                        BinOp::Le => f64::from(a <= b),
                        BinOp::Gt => f64::from(a > b),
                        BinOp::Ge => f64::from(a >= b),
                        BinOp::And => f64::from(a != 0.0 && b != 0.0),
                        BinOp::Or => f64::from(a != 0.0 || b != 0.0),
                        BinOp::BitAnd => (finite_to_i64(a) & finite_to_i64(b)) as f64,
                        BinOp::Shl => {
                            (finite_to_i64(a) << (finite_to_i64(b).clamp(0, 31) as u32)) as f64
                        }
                        BinOp::Shr => {
                            (finite_to_i64(a) >> (finite_to_i64(b).clamp(0, 31) as u32)) as f64
                        }
                        _ => 0.0,
                    };
                    PatVal::Num(sanitize_num(y))
                }))
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                expr: inner,
            } => {
                let f = self.expr_to_pat_fn(inner, ev_param, next_depth)?;
                Ok(Arc::new(move |ev, input, locals, rng, budget| {
                    if !debit_step(budget) {
                        return PatVal::Num(0.0);
                    }
                    PatVal::Num(sanitize_num(
                        -f(ev, input, locals, rng, budget).as_f64().unwrap_or(0.0),
                    ))
                }))
            }
            ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
                Stmt::Expr(inner) => self.expr_to_pat_fn(inner, ev_param, next_depth),
                _ => Ok(const_eval_fn(0.0)),
            },
            _ => {
                let val = self.eval_top_value(expr)?;
                if matches!(val, TopVal::Expr(_)) {
                    return Err(Diagnostic {
                        message: "supercollider: unsupported expression in Pfunc".to_owned(),
                        offset: Some(expr.span.start),
                    });
                }
                let pv = top_val_to_pat_val(val);
                Ok(Arc::new(move |_, _, _, _, budget| {
                    if !charge_pat_val(&pv, budget) {
                        return PatVal::Num(0.0);
                    }
                    pv.clone()
                }))
            }
        }
    }
}
