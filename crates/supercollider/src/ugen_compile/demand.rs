use super::*;

fn default_demand_zero() -> DemandSpec {
    DemandSpec::Seq {
        values: vec![0.0],
        repeats: usize::MAX,
    }
}

fn ensure_demand_bounds(spec: DemandSpec, span: Span) -> Result<DemandSpec, Diagnostic> {
    if spec.depth_capped(MAX_DEMAND_DEPTH + 1) > MAX_DEMAND_DEPTH {
        return Err(Diagnostic {
            message: "supercollider: Demand nesting depth limit exceeded".to_owned(),
            offset: Some(span.start),
        });
    }
    if spec.node_count_capped(MAX_DEMAND_NODES + 1) > MAX_DEMAND_NODES {
        return Err(Diagnostic {
            message: "supercollider: Demand graph exceeds size limit".to_owned(),
            offset: Some(span.start),
        });
    }
    Ok(spec)
}

impl<'r> GraphBuilder<'r> {
    fn parse_demand_count(&mut self, arg: Option<&Arg>, default: usize) -> usize {
        let Some(a) = arg else {
            return default;
        };
        if matches!(a.value.kind, ExprKind::Inf) {
            return usize::MAX;
        }
        match self.eval_const_num_in_graph(&a.value) {
            Some(n) if !n.is_finite() => default,
            Some(n) => clamp_count(n, 1, 10_000, default),
            None => default,
        }
    }

    pub(super) fn extract_demand_spec(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<DemandSpec, Diagnostic> {
        if depth > MAX_DEMAND_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: Demand nesting depth limit exceeded".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        if let ExprKind::Ident(name) = &expr.kind
            && let Some(GraphVal::Demand(spec)) = self.lookup_var(name, expr.span)?
        {
            return ensure_demand_bounds((*spec).clone(), expr.span);
        }
        if let ExprKind::EnvVar(name) = &expr.kind {
            let key = format!("~{name}");
            if let Some(GraphVal::Demand(spec)) = self
                .lookup_var(&key, expr.span)?
                .or(self.lookup_var(name, expr.span)?)
            {
                return ensure_demand_bounds((*spec).clone(), expr.span);
            }
        }
        // Support arithmetic and method transforms directly on Demand UGens:
        // e.g. `Dseq([0, 2, 4], inf) + 60`, `Diwhite(0, 1, inf) * 12`, `(Dseq(...) + 60).midicps`.
        if let ExprKind::Group(stmts) = &expr.kind
            && stmts.len() == 1
            && let Stmt::Expr(inner) = &stmts[0]
        {
            return self.extract_demand_spec(inner, depth + 1);
        }
        if let ExprKind::Binary { op, left, right } = &expr.kind {
            if let Some(c) = self.eval_const_num_in_graph(right) {
                let inner = self.extract_demand_spec(left, depth + 1)?;
                let wrapped = match op {
                    BinOp::Add => Some(DemandSpec::with_affine(inner, 1.0, c)),
                    BinOp::Sub => Some(DemandSpec::with_affine(inner, 1.0, -c)),
                    BinOp::Mul => Some(DemandSpec::with_affine(inner, c, 0.0)),
                    BinOp::Div if c.abs() > 1e-12 => {
                        Some(DemandSpec::with_affine(inner, 1.0 / c, 0.0))
                    }
                    _ => None,
                };
                if let Some(spec) = wrapped {
                    return ensure_demand_bounds(spec, expr.span);
                }
            } else if let Some(c) = self.eval_const_num_in_graph(left) {
                let inner = self.extract_demand_spec(right, depth + 1)?;
                let wrapped = match op {
                    BinOp::Add => Some(DemandSpec::with_affine(inner, 1.0, c)),
                    BinOp::Sub => Some(DemandSpec::with_affine(inner, -1.0, c)),
                    BinOp::Mul => Some(DemandSpec::with_affine(inner, c, 0.0)),
                    _ => None,
                };
                if let Some(spec) = wrapped {
                    return ensure_demand_bounds(spec, expr.span);
                }
            }
        }
        if let ExprKind::MethodCall {
            receiver, method, ..
        } = &expr.kind
            && method != "new"
        {
            match method.as_str() {
                "midicps" => {
                    let inner = self.extract_demand_spec(receiver, depth + 1)?;
                    return ensure_demand_bounds(DemandSpec::MidiCps(Box::new(inner)), expr.span);
                }
                "midiratio" => {
                    let inner = self.extract_demand_spec(receiver, depth + 1)?;
                    return ensure_demand_bounds(DemandSpec::MidiRatio(Box::new(inner)), expr.span);
                }
                "dbamp" => {
                    let inner = self.extract_demand_spec(receiver, depth + 1)?;
                    return ensure_demand_bounds(DemandSpec::DbAmp(Box::new(inner)), expr.span);
                }
                "neg" => {
                    let inner = self.extract_demand_spec(receiver, depth + 1)?;
                    return ensure_demand_bounds(
                        DemandSpec::with_affine(inner, -1.0, 0.0),
                        expr.span,
                    );
                }
                _ => {}
            }
        }
        let (class, args) = match &expr.kind {
            ExprKind::Call { callee, args } => (ident_name(callee).unwrap_or(""), args.as_slice()),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if method == "new" => (ident_name(receiver).unwrap_or(""), args.as_slice()),
            _ => ("", &[][..]),
        };
        let spec = match class {
            "Dbufrd" => {
                let bufnum = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                let values: Vec<f64> = self
                    .server
                    .buffer_requests
                    .iter()
                    .find_map(|req| match req {
                        BufferRequest::Collection {
                            bufnum: id,
                            samples,
                            ..
                        } if *id == bufnum => Some(
                            samples
                                .iter()
                                .take(MAX_DEMAND_TABLE_LEN)
                                .map(|&s| {
                                    let v = f64::from(s);
                                    if v.is_finite() { v } else { 0.0 }
                                })
                                .collect(),
                        ),
                        _ => None,
                    })
                    .unwrap_or_else(|| vec![0.0]);
                if let Some(phase_arg) = args.get(1) {
                    let phase_spec = self.extract_demand_spec(&phase_arg.value, depth + 1)?;
                    DemandSpec::Table {
                        values: Arc::from(values),
                        index: Box::new(phase_spec),
                    }
                } else {
                    DemandSpec::Seq {
                        values,
                        repeats: usize::MAX,
                    }
                }
            }
            "Dseq" => {
                let values = match args.first() {
                    Some(a) => self.extract_demand_array(&a.value, depth + 1)?,
                    None => vec![0.0],
                };
                let repeats = self.parse_demand_count(args.get(1), 1);
                DemandSpec::Seq { values, repeats }
            }
            "Dser" => {
                let values = match args.first() {
                    Some(a) => self.extract_demand_array(&a.value, depth + 1)?,
                    None => vec![0.0],
                };
                let length = self.parse_demand_count(args.get(1), values.len().max(1));
                DemandSpec::Ser { values, length }
            }
            "Dwrand" => {
                let values = match args.first() {
                    Some(a) => self.extract_demand_array(&a.value, depth + 1)?,
                    None => vec![0.0],
                };
                let weights = args
                    .get(1)
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![1.0; values.len()]);
                let repeats = self.parse_demand_count(args.get(2), 1);
                DemandSpec::Wrand {
                    values,
                    weights,
                    repeats,
                }
            }
            "Dibrown" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .round() as i64;
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(12.0)
                    .round() as i64;
                let step = args
                    .get(2)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0)
                    .abs()
                    .round()
                    .max(1.0) as i64;
                let length = self.parse_demand_count(args.get(3), usize::MAX);
                DemandSpec::IBrown {
                    lo,
                    hi,
                    step,
                    length,
                }
            }
            "Dstutter" => {
                let n = clamp_count(
                    args.first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(2.0),
                    1,
                    128,
                    2,
                );
                let inner = match args.get(1) {
                    Some(a) => self.extract_demand_spec(&a.value, depth + 1)?,
                    None => default_demand_zero(),
                };
                DemandSpec::Stutter {
                    n,
                    inner: Box::new(inner),
                }
            }
            "Dswitch" | "Dswitch1" => {
                let index = match args.get(1) {
                    Some(a) => self.extract_demand_spec(&a.value, depth + 1)?,
                    None => default_demand_zero(),
                };
                let mut total_nodes =
                    1usize.saturating_add(index.node_count_capped(MAX_DEMAND_NODES + 1));
                let mut choices = Vec::new();
                if let Some(a) = args.first() {
                    if let ExprKind::Array(items) = &a.value.kind {
                        for it in items {
                            let c = self.extract_demand_spec(it, depth + 1)?;
                            total_nodes = total_nodes
                                .saturating_add(c.node_count_capped(MAX_DEMAND_NODES + 1));
                            if total_nodes > MAX_DEMAND_NODES {
                                return Err(Diagnostic {
                                    message: "supercollider: Demand graph exceeds size limit"
                                        .to_owned(),
                                    offset: Some(expr.span.start),
                                });
                            }
                            choices.push(c);
                        }
                    } else {
                        let c = self.extract_demand_spec(&a.value, depth + 1)?;
                        total_nodes =
                            total_nodes.saturating_add(c.node_count_capped(MAX_DEMAND_NODES + 1));
                        if total_nodes > MAX_DEMAND_NODES {
                            return Err(Diagnostic {
                                message: "supercollider: Demand graph exceeds size limit"
                                    .to_owned(),
                                offset: Some(expr.span.start),
                            });
                        }
                        choices.push(c);
                    }
                } else {
                    choices.push(default_demand_zero());
                }
                DemandSpec::Switch {
                    index: Box::new(index),
                    choices,
                }
            }
            "Dpoll" => match args.first() {
                Some(a) => self.extract_demand_spec(&a.value, depth + 1)?,
                None => default_demand_zero(),
            },
            "Drand" => {
                let values = match args.first() {
                    Some(a) => self.extract_demand_array(&a.value, depth + 1)?,
                    None => vec![0.0],
                };
                let repeats = self.parse_demand_count(args.get(1), 1);
                DemandSpec::Rand { values, repeats }
            }
            "Dwhite" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let length = self.parse_demand_count(args.get(2), usize::MAX);
                DemandSpec::White { lo, hi, length }
            }
            "Diwhite" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0)
                    .round() as i64;
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0)
                    .round() as i64;
                let length = self.parse_demand_count(args.get(2), usize::MAX);
                DemandSpec::IWhite { lo, hi, length }
            }
            "Dbrown" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let step = args
                    .get(2)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.125)
                    .abs();
                let length = self.parse_demand_count(args.get(3), usize::MAX);
                DemandSpec::Brown {
                    lo,
                    hi,
                    step,
                    length,
                }
            }
            "Dxrand" => {
                let values = args
                    .first()
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                let repeats = self.parse_demand_count(args.get(1), 1);
                DemandSpec::Xrand { values, repeats }
            }
            "Dshuf" => {
                let mut values = args
                    .first()
                    .map(|a| self.extract_const_array(&a.value))
                    .unwrap_or_else(|| vec![0.0]);
                for i in (1..values.len()).rev() {
                    let j = (self.rng.next_u64() % ((i + 1) as u64)) as usize;
                    values.swap(i, j);
                }
                let repeats = self.parse_demand_count(args.get(1), 1);
                DemandSpec::Seq { values, repeats }
            }
            "Dseries" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let step = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let length = self.parse_demand_count(args.get(2), usize::MAX);
                DemandSpec::Series {
                    start,
                    step,
                    length,
                }
            }
            "Dgeom" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let grow = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(2.0);
                let length = self.parse_demand_count(args.get(2), usize::MAX);
                DemandSpec::Geom {
                    start,
                    grow,
                    length,
                }
            }
            _ => DemandSpec::Seq {
                values: self.extract_const_array(expr),
                repeats: usize::MAX,
            },
        };
        ensure_demand_bounds(spec, expr.span)
    }

    /// Extract a sequence of numbers from a Demand UGen array argument,
    /// recursively unrolling nested Demand UGens such as `Dgeom`, `Dseries`,
    /// `Dseq`, `Dser`, and `Dstutter` inside `Dseq([...], inf)`.
    pub(super) fn extract_demand_array(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<Vec<f64>, Diagnostic> {
        let mut out = Vec::new();
        if let ExprKind::Array(items) = &expr.kind {
            for item in items {
                if out.len() >= 256 {
                    break;
                }
                if let Some(n) = self.eval_const_num_in_graph(item) {
                    out.push(n);
                } else {
                    let sub = self.extract_demand_spec(item, depth + 1)?;
                    unroll_demand_spec(&sub, &mut out, 64, depth + 1);
                }
            }
        } else if let Ok(val) = self.eval_val(expr) {
            match val {
                GraphVal::List(items) => {
                    for item in items {
                        if out.len() >= 256 {
                            break;
                        }
                        if let Some(n) = self.try_const_num_val(&item) {
                            out.push(n);
                        } else if let GraphVal::Demand(spec) = item {
                            unroll_demand_spec(&spec, &mut out, 64, depth + 1);
                        } else if let GraphVal::Sig(sig) = item {
                            for id in sig.channels() {
                                if out.len() >= 256 {
                                    break;
                                }
                                if let Some(v) = self.const_val(id) {
                                    out.push(v);
                                }
                            }
                        }
                    }
                }
                GraphVal::Demand(spec) => {
                    unroll_demand_spec(&spec, &mut out, 64, depth + 1);
                }
                GraphVal::Sig(sig) => {
                    for id in sig.channels() {
                        if out.len() >= 256 {
                            break;
                        }
                        if let Some(v) = self.const_val(id) {
                            out.push(v);
                        }
                    }
                }
                _ => {
                    let sub = self.extract_demand_spec(expr, depth + 1)?;
                    unroll_demand_spec(&sub, &mut out, 64, depth + 1);
                }
            }
        } else {
            let sub = self.extract_demand_spec(expr, depth + 1)?;
            unroll_demand_spec(&sub, &mut out, 64, depth + 1);
        }
        if out.is_empty() {
            out.push(0.0);
        }
        Ok(out)
    }
}

pub(super) fn unroll_demand_spec(
    spec: &DemandSpec,
    out: &mut Vec<f64>,
    limit: usize,
    depth: usize,
) {
    if depth > MAX_DEMAND_DEPTH || out.len() >= 256 || limit == 0 {
        return;
    }
    match spec {
        DemandSpec::Seq { values, repeats } => {
            let reps = (*repeats).min(limit);
            for _ in 0..reps {
                for &v in values {
                    if out.len() >= 256 {
                        return;
                    }
                    out.push(v);
                }
            }
        }
        DemandSpec::Ser { values, length } => {
            if values.is_empty() {
                return;
            }
            let len = (*length).min(limit);
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(values[i % values.len()]);
            }
        }
        DemandSpec::Series {
            start,
            step,
            length,
        } => {
            let len = (*length).min(limit);
            let mut v = *start;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
                v += *step;
            }
        }
        DemandSpec::Geom {
            start,
            grow,
            length,
        } => {
            let len = (*length).min(limit);
            let mut v = *start;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
                v *= *grow;
            }
        }
        DemandSpec::Stutter { n, inner } => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit, depth + 1);
            for v in sub {
                for _ in 0..(*n).min(32) {
                    if out.len() >= 256 {
                        return;
                    }
                    out.push(v);
                }
            }
        }
        DemandSpec::Affine { inner, mul, add } => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit, depth + 1);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(v * mul + add);
            }
        }
        DemandSpec::MidiCps(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit, depth + 1);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(440.0 * libm::pow(2.0, (v - 69.0) / 12.0));
            }
        }
        DemandSpec::MidiRatio(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit, depth + 1);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(libm::pow(2.0, v / 12.0));
            }
        }
        DemandSpec::DbAmp(inner) => {
            let mut sub = Vec::new();
            unroll_demand_spec(inner, &mut sub, limit, depth + 1);
            for v in sub {
                if out.len() >= 256 {
                    return;
                }
                out.push(libm::pow(10.0, v / 20.0));
            }
        }
        DemandSpec::Table { values, index } => {
            if values.is_empty() {
                return;
            }
            let mut idxs = Vec::new();
            unroll_demand_spec(index, &mut idxs, limit, depth + 1);
            for raw in idxs {
                if out.len() >= 256 {
                    return;
                }
                let i = if raw.is_finite() {
                    (raw.round().clamp(-1e15, 1e15) as i64).rem_euclid(values.len() as i64) as usize
                } else {
                    0
                };
                out.push(values[i]);
            }
        }
        DemandSpec::Rand { values, .. }
        | DemandSpec::Wrand { values, .. }
        | DemandSpec::Xrand { values, .. } => {
            for &v in values.iter().take(limit) {
                if out.len() >= 256 {
                    return;
                }
                out.push(v);
            }
        }
        DemandSpec::White { lo, hi, length } => {
            let len = (*length).min(limit).min(8);
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                let t = (i as f64 + 0.5) / len.max(1) as f64;
                out.push(lo + (hi - lo) * t);
            }
        }
        DemandSpec::IWhite { lo, hi, length } => {
            let len = (*length).min(limit).min(8);
            let span = (i128::from(*hi) - i128::from(*lo)).max(0) as u128 + 1;
            for i in 0..len {
                if out.len() >= 256 {
                    return;
                }
                let offset = (i as u128 % span) as i128;
                out.push((i128::from(*lo) + offset) as f64);
            }
        }
        DemandSpec::Brown { lo, hi, length, .. } => {
            let len = (*length).min(limit).min(8);
            let mid = 0.5 * (lo + hi);
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(mid);
            }
        }
        DemandSpec::IBrown { lo, hi, length, .. } => {
            let len = (*length).min(limit).min(8);
            let mid = lo.midpoint(*hi) as f64;
            for _ in 0..len {
                if out.len() >= 256 {
                    return;
                }
                out.push(mid);
            }
        }
        DemandSpec::Switch { choices, .. } => {
            if let Some(first) = choices.first() {
                unroll_demand_spec(first, out, limit, depth + 1);
            }
        }
    }
}
