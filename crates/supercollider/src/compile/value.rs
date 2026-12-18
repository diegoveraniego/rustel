use super::*;

/// Compile-time value held in top-level `var` / `~env` bindings.
#[derive(Clone, Debug)]
pub(super) enum TopVal {
    Num(f64),
    Bool(bool),
    Sym(String),
    Str(String),
    Nil,
    Array(Vec<TopVal>),
    Event(HashMap<String, TopVal>),
    Bus(BusHandle),
    Buffer(usize),
    Group(GroupHandle),
    Synth {
        id: usize,
        name: String,
    },
    Scale(ScScale),
    Tuning(ScTuning),
    NetAddr(NetAddrHandle),
    MidiOut(MidiOutHandle),
    EventPattern(EventPatternSpec),
    ValueStream(Box<ValueStream>),
    RoutineEvents(Vec<MaterializedEvent>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, TopVal>>,
    },
    Composed(Box<TopVal>, Box<TopVal>),
    Expr(Expr),
}

impl TopVal {
    pub(super) fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            Self::Bus(b) => Some(b.index as f64),
            Self::Buffer(id) => Some(*id as f64),
            _ => None,
        }
    }

    pub(super) fn as_str_or_sym(&self) -> Option<&str> {
        match self {
            Self::Sym(s) | Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(super) fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Num(n) => *n != 0.0,
            _ => false,
        }
    }

    pub(super) fn format_post(&self) -> String {
        let mut out = String::new();
        self.write_post_bounded(&mut out, MAX_STRING_BYTES, 0);
        out
    }

    fn write_post_bounded(&self, out: &mut String, max_bytes: usize, depth: usize) {
        if out.len() >= max_bytes {
            return;
        }
        let push_capped = |out: &mut String, s: &str| {
            let rem = max_bytes.saturating_sub(out.len());
            if rem == 0 {
                return;
            }
            if s.len() <= rem {
                out.push_str(s);
            } else {
                out.push_str(&s[..s.floor_char_boundary(rem)]);
            }
        };
        if depth > MAX_VALUE_DEPTH {
            push_capped(out, "...");
            return;
        }
        match self {
            Self::Num(n) => {
                let s = if n.is_nan() {
                    "nan".to_owned()
                } else if n.is_infinite() {
                    if n.is_sign_negative() {
                        "-inf".to_owned()
                    } else {
                        "inf".to_owned()
                    }
                } else if n.fract() == 0.0 && n.abs() < 1e12 {
                    format!("{}", *n as i64)
                } else {
                    let s = format!("{n:.4}");
                    s.trim_end_matches('0').trim_end_matches('.').to_owned()
                };
                push_capped(out, &s);
            }
            Self::Bool(b) => push_capped(out, if *b { "true" } else { "false" }),
            Self::Sym(s) | Self::Str(s) => push_capped(out, s),
            Self::Nil => push_capped(out, "nil"),
            Self::Array(items) => {
                push_capped(out, "[ ");
                for (i, item) in items.iter().take(24).enumerate() {
                    if i > 0 {
                        push_capped(out, ", ");
                    }
                    item.write_post_bounded(out, max_bytes, depth + 1);
                    if out.len() >= max_bytes {
                        return;
                    }
                }
                if items.len() > 24 {
                    push_capped(out, ", ... ]");
                } else {
                    push_capped(out, " ]");
                }
            }
            Self::Event(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                push_capped(out, "( ");
                for (i, k) in keys.into_iter().take(12).enumerate() {
                    if i > 0 {
                        push_capped(out, ", ");
                    }
                    push_capped(out, "'");
                    push_capped(out, k);
                    push_capped(out, "': ");
                    map[k].write_post_bounded(out, max_bytes, depth + 1);
                    if out.len() >= max_bytes {
                        return;
                    }
                }
                push_capped(out, " )");
            }
            Self::Bus(b) => push_capped(
                out,
                &format!(
                    "Bus({}, {}, {}, localhost)",
                    if b.is_control { "control" } else { "audio" },
                    b.index,
                    b.channels
                ),
            ),
            Self::Buffer(id) => push_capped(out, &format!("Buffer({id})")),
            Self::Group(g) => push_capped(out, &format!("Group({})", g.id)),
            Self::Synth { id, name } => push_capped(out, &format!("Synth('{name}' : {id})")),
            Self::Scale(sc) => push_capped(out, &format!("Scale.{}", sc.name)),
            Self::Tuning(t) => push_capped(out, &format!("Tuning.{}", t.name)),
            Self::NetAddr(a) => push_capped(out, &format!("a NetAddr({}, {})", a.host, a.port)),
            Self::MidiOut(m) => push_capped(out, &format!("a MIDIOut({})", m.port)),
            Self::EventPattern(_) => push_capped(out, "a Pbind"),
            Self::ValueStream(_) => push_capped(out, "a Pattern"),
            Self::RoutineEvents(_) => push_capped(out, "a Routine"),
            Self::Closure { .. } => push_capped(out, "a Function"),
            Self::Composed(_, _) => push_capped(out, "a BinaryOpFunction"),
            Self::Expr(_) => push_capped(out, "a Function"),
        }
    }

    pub(super) fn to_imported_memo(
        &self,
        memo: &mut HashMap<usize, Arc<HashMap<String, ImportedVal>>>,
    ) -> Option<ImportedVal> {
        self.to_imported_memo_depth(memo, 0)
    }

    fn to_imported_memo_depth(
        &self,
        memo: &mut HashMap<usize, Arc<HashMap<String, ImportedVal>>>,
        depth: usize,
    ) -> Option<ImportedVal> {
        if depth > MAX_VALUE_DEPTH {
            return None;
        }
        match self {
            Self::Num(n) => Some(ImportedVal::Num(*n)),
            Self::Bool(b) => Some(ImportedVal::Bool(*b)),
            Self::Str(s) => Some(ImportedVal::Str(s.clone())),
            Self::Bus(b) => Some(ImportedVal::Bus(*b)),
            Self::Buffer(id) => Some(ImportedVal::Buffer(*id)),
            Self::Array(items) => {
                let out = items
                    .iter()
                    .filter_map(|item| item.to_imported_memo_depth(memo, depth + 1))
                    .collect();
                Some(ImportedVal::Array(out))
            }
            Self::Closure { params, body, env } => {
                let ptr = Arc::as_ptr(env) as usize;
                let imported_env = if let Some(cached) = memo.get(&ptr) {
                    Arc::clone(cached)
                } else {
                    let mut map = HashMap::with_capacity(env.len());
                    for (k, v) in env.as_ref() {
                        if let Some(iv) = v.to_imported_memo_depth(memo, depth + 1) {
                            map.insert(k.clone(), iv);
                        }
                    }
                    let arc = Arc::new(map);
                    memo.insert(ptr, Arc::clone(&arc));
                    arc
                };
                Some(ImportedVal::Closure {
                    params: Arc::clone(params),
                    body: Arc::clone(body),
                    env: imported_env,
                })
            }
            Self::Composed(a, b) => Some(ImportedVal::Composed(
                Box::new(a.to_imported_memo_depth(memo, depth + 1)?),
                Box::new(b.to_imported_memo_depth(memo, depth + 1)?),
            )),
            _ => None,
        }
    }
}

pub(super) fn value_limit_err(span: Span) -> Diagnostic {
    Diagnostic {
        message: "supercollider: expression value limit exceeded".to_owned(),
        offset: Some(span.start),
    }
}

fn depth_limit_err(span: Span) -> Diagnostic {
    Diagnostic {
        message: "supercollider: value nesting depth limit exceeded".to_owned(),
        offset: Some(span.start),
    }
}

fn string_weight(len: usize) -> usize {
    1usize.saturating_add(len / 64)
}

fn expr_weight_capped(expr: &Expr, limit: usize, depth: usize) -> usize {
    if depth > 128 || limit == 0 {
        return limit;
    }
    let mut acc = 1usize;
    let add = |acc: &mut usize, e: &Expr| -> bool {
        *acc = acc.saturating_add(expr_weight_capped(e, limit, depth + 1));
        *acc >= limit
    };
    match &expr.kind {
        ExprKind::String(s) | ExprKind::Symbol(s) | ExprKind::Ident(s) | ExprKind::EnvVar(s) => {
            acc = string_weight(s.len());
        }
        ExprKind::Array(items) => {
            for it in items {
                if add(&mut acc, it) {
                    return limit;
                }
            }
        }
        ExprKind::SteppedRange { start, second, end } => {
            if add(&mut acc, start) || add(&mut acc, second) || add(&mut acc, end) {
                return limit;
            }
        }
        ExprKind::Event(entries) => {
            for (_, v) in entries {
                if add(&mut acc, v) {
                    return limit;
                }
            }
        }
        ExprKind::Block { params, body } => {
            acc = acc.saturating_add(params.len());
            for s in body {
                acc = acc.saturating_add(1);
                if let Stmt::Expr(e) = s
                    && add(&mut acc, e)
                {
                    return limit;
                }
            }
        }
        ExprKind::Group(stmts) => {
            for s in stmts {
                if let Stmt::Expr(e) = s
                    && add(&mut acc, e)
                {
                    return limit;
                }
            }
        }
        ExprKind::Assign { value, .. } | ExprKind::Unary { expr: value, .. } => {
            let _ = add(&mut acc, value);
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::AdverbBinary { left, right, .. }
        | ExprKind::Index {
            receiver: left,
            index: right,
        } => {
            let _ = add(&mut acc, left) || add(&mut acc, right);
        }
        ExprKind::Call { callee, args }
        | ExprKind::MethodCall {
            receiver: callee,
            args,
            ..
        } => {
            if add(&mut acc, callee) {
                return limit;
            }
            for a in args {
                if add(&mut acc, &a.value) {
                    return limit;
                }
            }
        }
        ExprKind::ListComp { body, clauses } => {
            acc = acc.saturating_add(clauses.len());
            let _ = add(&mut acc, body);
        }
        _ => {}
    }
    acc.min(limit)
}

pub(super) fn top_val_weight(val: &TopVal) -> usize {
    top_val_weight_inner(val, 0, MAX_EVAL_VALUES + 1)
}

fn top_val_weight_inner(val: &TopVal, depth: usize, limit: usize) -> usize {
    if depth > MAX_VALUE_DEPTH {
        return limit;
    }
    match val {
        TopVal::Str(s) | TopVal::Sym(s) => string_weight(s.len()).min(limit),
        TopVal::Array(items) => {
            let mut acc = 1usize;
            for item in items {
                acc = acc.saturating_add(top_val_weight_inner(item, depth + 1, limit));
                if acc >= limit {
                    return limit;
                }
            }
            acc
        }
        TopVal::Event(map) => {
            let mut acc = 1usize;
            for (k, v) in map {
                acc = acc
                    .saturating_add(string_weight(k.len()))
                    .saturating_add(top_val_weight_inner(v, depth + 1, limit));
                if acc >= limit {
                    return limit;
                }
            }
            acc
        }
        TopVal::Closure { env, .. } => {
            let mut acc = 1usize;
            for (k, v) in env.as_ref() {
                acc = acc
                    .saturating_add(string_weight(k.len()))
                    .saturating_add(top_val_weight_inner(v, depth + 1, limit));
                if acc >= limit {
                    return limit;
                }
            }
            acc
        }
        TopVal::ValueStream(vs) => vs.node_count_capped(limit),
        TopVal::EventPattern(spec) => spec.stream_node_count_capped(limit).max(1),
        TopVal::RoutineEvents(evs) => 1usize.saturating_add(evs.len()).min(limit),
        TopVal::Scale(sc) => 1usize
            .saturating_add(sc.degrees.len())
            .saturating_add(sc.tuning.semitones.len())
            .min(limit),
        TopVal::Tuning(t) => 1usize.saturating_add(t.semitones.len()).min(limit),
        TopVal::Expr(e) => expr_weight_capped(e, limit, 0),
        TopVal::Composed(a, b) => 1usize
            .saturating_add(top_val_weight_inner(a, depth + 1, limit))
            .saturating_add(top_val_weight_inner(b, depth + 1, limit))
            .min(limit),
        _ => 1,
    }
}

pub(super) fn top_val_depth(val: &TopVal) -> usize {
    top_val_depth_inner(val, MAX_VALUE_DEPTH + 1)
}

fn top_val_depth_inner(val: &TopVal, limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }
    let sub = limit.saturating_sub(1);
    let child = match val {
        TopVal::Array(items) => {
            let mut m = 0usize;
            for it in items {
                m = m.max(top_val_depth_inner(it, sub));
                if m >= sub {
                    return limit;
                }
            }
            m
        }
        TopVal::Event(map) => {
            let mut m = 0usize;
            for v in map.values() {
                m = m.max(top_val_depth_inner(v, sub));
                if m >= sub {
                    return limit;
                }
            }
            m
        }
        TopVal::Closure { env, .. } => {
            let mut m = 0usize;
            for v in env.values() {
                m = m.max(top_val_depth_inner(v, sub));
                if m >= sub {
                    return limit;
                }
            }
            m
        }
        TopVal::Composed(a, b) => top_val_depth_inner(a, sub).max(top_val_depth_inner(b, sub)),
        _ => 0,
    };
    (1 + child).min(limit)
}

pub(super) fn num_eq(a: f64, b: f64, tol: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        false
    } else if a == b {
        true
    } else {
        a.is_finite() && b.is_finite() && (a - b).abs() < tol
    }
}

pub(super) fn top_val_eq(a: &TopVal, b: &TopVal) -> bool {
    match (a, b) {
        (TopVal::Num(x), TopVal::Num(y)) => num_eq(*x, *y, 1e-9),
        (TopVal::Bool(x), TopVal::Bool(y)) => x == y,
        (TopVal::Sym(x) | TopVal::Str(x), TopVal::Sym(y) | TopVal::Str(y)) => x == y,
        (TopVal::Nil, TopVal::Nil) => true,
        _ => false,
    }
}

pub(super) fn checked_array_index(val: &TopVal, len: usize) -> Option<usize> {
    let n = val.as_num()?;
    if !n.is_finite() || n < 0.0 || n >= len as f64 {
        return None;
    }
    let idx = n.floor() as usize;
    (idx < len).then_some(idx)
}

pub(super) fn wrap_index_f64(raw: f64, len: usize) -> usize {
    if len == 0 || !raw.is_finite() {
        return 0;
    }
    (raw.clamp(-1e15, 1e15) as i64).rem_euclid(len as i64) as usize
}

pub(super) fn parse_repeat_count(val: f64, default: usize, max: usize) -> usize {
    if val.is_infinite() && val.is_sign_positive() {
        usize::MAX
    } else if !val.is_finite() {
        default
    } else {
        val.round().clamp(0.0, max as f64) as usize
    }
}

pub(super) fn checked_str_concat(a: &str, b: &str, span: Span) -> Result<String, Diagnostic> {
    let total = a.len().saturating_add(b.len());
    if total > MAX_STRING_BYTES {
        return Err(value_limit_err(span));
    }
    let mut out = String::with_capacity(total);
    out.push_str(a);
    out.push_str(b);
    Ok(out)
}

pub(super) fn is_prime_u64(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n == p {
            return true;
        }
        if n.is_multiple_of(p) {
            return false;
        }
    }
    let d = (n - 1) >> (n - 1).trailing_zeros();
    let s = (n - 1).trailing_zeros();
    let mod_pow = |mut base: u128, mut exp: u64, m: u128| -> u128 {
        let mut res = 1u128;
        base %= m;
        while exp > 0 {
            if exp & 1 == 1 {
                res = (res * base) % m;
            }
            base = (base * base) % m;
            exp >>= 1;
        }
        res
    };
    let m = n as u128;
    // Deterministic 7-base Miller-Rabin set covering all 64-bit unsigned integers.
    for a in [2u64, 325, 9375, 28178, 450775, 9780504, 1795265022] {
        if a.is_multiple_of(n) {
            continue;
        }
        let mut x = mod_pow(a as u128, d, m);
        if x == 1 || x == m - 1 {
            continue;
        }
        let mut composite = true;
        for _ in 1..s {
            x = (x * x) % m;
            if x == m - 1 {
                composite = false;
                break;
            }
        }
        if composite {
            return false;
        }
    }
    true
}

pub(super) fn collect_free_vars(params: &[Param], body: &[Stmt]) -> HashSet<String> {
    let mut bound: HashSet<String> = params.iter().map(|p| p.name.clone()).collect();
    let mut free = HashSet::new();
    for p in params {
        if let Some(def) = &p.default {
            collect_expr_idents(def, &bound, &mut free, 0);
        }
    }
    collect_stmts_idents(body, &mut bound, &mut free, 0);
    free
}

fn collect_stmts_idents(
    stmts: &[Stmt],
    bound: &mut HashSet<String>,
    free: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 128 {
        return;
    }
    for stmt in stmts {
        match stmt {
            Stmt::VarDecl { bindings, .. } => {
                for (name, init) in bindings {
                    if let Some(e) = init {
                        collect_expr_idents(e, bound, free, depth + 1);
                    }
                    bound.insert(name.clone());
                }
            }
            Stmt::Expr(e) => collect_expr_idents(e, bound, free, depth + 1),
        }
    }
}

fn collect_expr_idents(
    expr: &Expr,
    bound: &HashSet<String>,
    free: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 128 {
        return;
    }
    match &expr.kind {
        ExprKind::Ident(n) => {
            if !bound.contains(n) {
                free.insert(n.clone());
            }
        }
        ExprKind::Array(items) => {
            for it in items {
                collect_expr_idents(it, bound, free, depth + 1);
            }
        }
        ExprKind::SteppedRange { start, second, end } => {
            collect_expr_idents(start, bound, free, depth + 1);
            collect_expr_idents(second, bound, free, depth + 1);
            collect_expr_idents(end, bound, free, depth + 1);
        }
        ExprKind::Event(entries) => {
            for (_, v) in entries {
                collect_expr_idents(v, bound, free, depth + 1);
            }
        }
        ExprKind::Block { params, body } => {
            let mut inner_bound = bound.clone();
            for p in params {
                if let Some(def) = &p.default {
                    collect_expr_idents(def, &inner_bound, free, depth + 1);
                }
                inner_bound.insert(p.name.clone());
            }
            collect_stmts_idents(body, &mut inner_bound, free, depth + 1);
        }
        ExprKind::Group(stmts) => {
            let mut inner_bound = bound.clone();
            collect_stmts_idents(stmts, &mut inner_bound, free, depth + 1);
        }
        ExprKind::Assign { target, value } => {
            match target {
                AssignTarget::Ident(n) => {
                    if !bound.contains(n) {
                        free.insert(n.clone());
                    }
                }
                AssignTarget::Index { receiver, index } => {
                    collect_expr_idents(receiver, bound, free, depth + 1);
                    collect_expr_idents(index, bound, free, depth + 1);
                }
                AssignTarget::Prop { receiver, .. } => {
                    collect_expr_idents(receiver, bound, free, depth + 1);
                }
                AssignTarget::EnvVar(_) => {}
            }
            collect_expr_idents(value, bound, free, depth + 1);
        }
        ExprKind::Unary { expr: inner, .. } => {
            collect_expr_idents(inner, bound, free, depth + 1);
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::AdverbBinary { left, right, .. }
        | ExprKind::Index {
            receiver: left,
            index: right,
        } => {
            collect_expr_idents(left, bound, free, depth + 1);
            collect_expr_idents(right, bound, free, depth + 1);
        }
        ExprKind::Call { callee, args }
        | ExprKind::MethodCall {
            receiver: callee,
            args,
            ..
        } => {
            collect_expr_idents(callee, bound, free, depth + 1);
            for a in args {
                collect_expr_idents(&a.value, bound, free, depth + 1);
            }
        }
        ExprKind::ListComp { body, clauses } => {
            let mut inner_bound = bound.clone();
            for clause in clauses {
                match clause {
                    CompClause::Bind { name, iter } => {
                        collect_expr_idents(iter, &inner_bound, free, depth + 1);
                        inner_bound.insert(name.clone());
                    }
                    CompClause::Guard(cond) => {
                        collect_expr_idents(cond, &inner_bound, free, depth + 1);
                    }
                    CompClause::Let { name, value } => {
                        collect_expr_idents(value, &inner_bound, free, depth + 1);
                        inner_bound.insert(name.clone());
                    }
                }
            }
            collect_expr_idents(body, &inner_bound, free, depth + 1);
        }
        _ => {}
    }
}

pub(super) fn const_pat_fn(val: f64) -> PatFn {
    Arc::new(move |_, _, _, _| PatVal::Num(val))
}

pub(super) fn top_val_to_pat_val(val: TopVal) -> PatVal {
    let mut remaining = MAX_PAT_VAL_WEIGHT;
    top_val_to_pat_val_bounded(val, 0, &mut remaining)
}

fn top_val_to_pat_val_bounded(val: TopVal, depth: usize, remaining: &mut usize) -> PatVal {
    if depth >= MAX_PAT_VAL_DEPTH || *remaining == 0 {
        return PatVal::Num(0.0);
    }
    *remaining -= 1;
    match val {
        TopVal::Num(n) => PatVal::Num(n),
        TopVal::Bool(b) => PatVal::Num(if b { 1.0 } else { 0.0 }),
        TopVal::Sym(s) | TopVal::Str(s) => {
            if s == "rest" {
                PatVal::Rest(0.25)
            } else {
                PatVal::Sym(s)
            }
        }
        TopVal::Scale(sc) => PatVal::Scale(Box::new(sc)),
        TopVal::Tuning(t) => PatVal::Tuning(Box::new(t)),
        TopVal::Bus(b) => PatVal::Num(b.index as f64),
        TopVal::Buffer(id) => PatVal::Num(id as f64),
        TopVal::Synth { id, .. } => PatVal::Num(id as f64),
        TopVal::Group(g) => PatVal::Num(g.id as f64),
        TopVal::Array(items) => {
            let mut out = Vec::with_capacity(items.len().min(*remaining));
            for item in items {
                if *remaining == 0 {
                    break;
                }
                out.push(top_val_to_pat_val_bounded(item, depth + 1, remaining));
            }
            PatVal::Array(out)
        }
        TopVal::Nil => PatVal::Rest(0.25),
        _ => PatVal::Num(0.0),
    }
}

pub(super) fn eval_top_binary(
    op: BinOp,
    left: TopVal,
    right: TopVal,
    orig: &Expr,
) -> Result<TopVal, Diagnostic> {
    match (op, left, right) {
        (BinOp::Compose, a, b) => {
            let weight = 1usize
                .saturating_add(top_val_weight(&a))
                .saturating_add(top_val_weight(&b));
            if weight > MAX_EVAL_VALUES {
                return Err(value_limit_err(orig.span));
            }
            if top_val_depth(&a).max(top_val_depth(&b)) >= MAX_VALUE_DEPTH {
                return Err(depth_limit_err(orig.span));
            }
            Ok(TopVal::Composed(Box::new(a), Box::new(b)))
        }
        (BinOp::Coalesce, TopVal::Nil | TopVal::Expr(_), b) => Ok(b),
        (BinOp::Coalesce, a, _) => Ok(a),
        (BinOp::At, TopVal::Array(arr), TopVal::Num(n)) => {
            if arr.is_empty() {
                Ok(TopVal::Nil)
            } else {
                let idx = wrap_index_f64(n.round(), arr.len());
                Ok(arr[idx].clone())
            }
        }
        (BinOp::At, a, b) => {
            let weight = 1usize
                .saturating_add(top_val_weight(&a))
                .saturating_add(top_val_weight(&b));
            if weight > MAX_EVAL_VALUES {
                return Err(value_limit_err(orig.span));
            }
            if top_val_depth(&a).max(top_val_depth(&b)) >= MAX_VALUE_DEPTH {
                return Err(depth_limit_err(orig.span));
            }
            Ok(TopVal::Array(vec![a, b]))
        }
        (BinOp::Concat, TopVal::Array(mut a), TopVal::Array(b)) => {
            let mut weight = 1usize;
            for v in a.iter().chain(b.iter()) {
                weight = weight.saturating_add(top_val_weight(v));
                if weight > MAX_EVAL_VALUES {
                    return Err(value_limit_err(orig.span));
                }
            }
            a.extend(b);
            Ok(TopVal::Array(a))
        }
        (BinOp::Concat, TopVal::Str(a), b) => {
            let rhs = b.format_post();
            Ok(TopVal::Str(checked_str_concat(&a, &rhs, orig.span)?))
        }
        (BinOp::Concat, a, TopVal::Str(b)) => {
            let lhs = a.format_post();
            Ok(TopVal::Str(checked_str_concat(&lhs, &b, orig.span)?))
        }
        (BinOp::Concat, TopVal::Array(mut a), b) => {
            if top_val_depth(&b) >= MAX_VALUE_DEPTH {
                return Err(depth_limit_err(orig.span));
            }
            let mut weight = 1usize.saturating_add(top_val_weight(&b));
            for v in &a {
                weight = weight.saturating_add(top_val_weight(v));
                if weight > MAX_EVAL_VALUES {
                    return Err(value_limit_err(orig.span));
                }
            }
            a.push(b);
            Ok(TopVal::Array(a))
        }
        (BinOp::Range, TopVal::Num(a), TopVal::Num(b)) if a.is_finite() && b.is_finite() => {
            let start = a.round() as i64;
            let end = b.round() as i64;
            let len = end.abs_diff(start).min(256) as usize + 1;
            let step = if end >= start { 1i64 } else { -1i64 };
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                out.push(TopVal::Num(start.saturating_add(step * i as i64) as f64));
            }
            Ok(TopVal::Array(out))
        }
        (BinOp::Add, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a + b)),
        (BinOp::Sub, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a - b)),
        (BinOp::Mul, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(a * b)),
        (BinOp::Div, TopVal::Num(a), TopVal::Num(b)) if b != 0.0 => Ok(TopVal::Num(a / b)),
        (BinOp::Mod, TopVal::Num(a), TopVal::Num(b)) if b != 0.0 => {
            Ok(TopVal::Num(a.rem_euclid(b)))
        }
        (BinOp::Pow, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Num(libm::pow(a, b))),
        (BinOp::Lt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a < b)),
        (BinOp::Le, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a <= b)),
        (BinOp::Gt, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a > b)),
        (BinOp::Ge, TopVal::Num(a), TopVal::Num(b)) => Ok(TopVal::Bool(a >= b)),
        (BinOp::Eq, a, b) => Ok(TopVal::Bool(top_val_eq(&a, &b))),
        (BinOp::Neq, a, b) => Ok(TopVal::Bool(!top_val_eq(&a, &b))),
        (BinOp::And, a, b) => Ok(TopVal::Bool(a.as_bool() && b.as_bool())),
        (BinOp::Or, a, b) => Ok(TopVal::Bool(a.as_bool() || b.as_bool())),
        (BinOp::BitAnd, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) & (b as i64)) as f64))
        }
        (BinOp::Shl, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) << ((b as u32).min(31))) as f64))
        }
        (BinOp::Shr, TopVal::Num(a), TopVal::Num(b)) => {
            Ok(TopVal::Num(((a as i64) >> ((b as u32).min(31))) as f64))
        }
        // Element-wise array + scalar arithmetic (very common in sclang!).
        (BinOp::Add, TopVal::Array(arr), TopVal::Num(b)) => Ok(TopVal::Array(
            arr.into_iter()
                .map(|v| match v {
                    TopVal::Num(a) => TopVal::Num(a + b),
                    other => other,
                })
                .collect(),
        )),
        (BinOp::Mul, TopVal::Array(arr), TopVal::Num(b)) => Ok(TopVal::Array(
            arr.into_iter()
                .map(|v| match v {
                    TopVal::Num(a) => TopVal::Num(a * b),
                    other => other,
                })
                .collect(),
        )),
        _ => Ok(TopVal::Expr(orig.clone())),
    }
}
