//! UGen graph compiler lowering SuperCollider `{ |...| ... }` blocks into
//! native [`SynthGraph`] graphs (up to 4,096 nodes, 80+ standard UGens).

use std::collections::HashMap;
use std::sync::Arc;

use crate::ast::{Arg, AssignTarget, BinOp, CompClause, Expr, ExprKind, Param, Stmt, UnaryOp};
use crate::lexer::{Diagnostic, Span};
use crate::server::{BufferRequest, BusHandle, ServerState};
use crate::ugen::{
    BusOutMode, ChaosKind, DemandSpec, EnvCurve, EnvParam, EnvShape, KlankMode, MAX_DEMAND_DEPTH,
    MAX_DEMAND_NODES, MAX_DEMAND_TABLE_LEN, MAX_ENV_SEGMENTS, MAX_KLANK_MODES, MAX_SELECT_INPUTS,
    Rate, SynthGraph, UgenOp,
};

use crate::compile::MAX_EVAL_VALUES;

/// Cap on duplicated UGen block voices (`{ ... }.dup(N)`, `Mix.fill(N, ...)`, `Array.fill(N, ...)`).
pub(crate) const MAX_DUP_VOICES: usize = 256;
/// Cap on recursive `<>` function compositions inside a UGen graph.
const MAX_COMPOSE_DEPTH: usize = 6;
/// Cap on recursive closure calls inside a UGen graph.
const MAX_CLOSURE_CALL_DEPTH: usize = 32;
/// Cap on recursive `eval_val` / literal-eval depth inside a UGen graph.
const MAX_EVAL_DEPTH: usize = 64;
/// Cap on structural nesting depth of a [`GraphVal`].
const MAX_GRAPH_VAL_DEPTH: usize = 32;
/// Cap on total list-comprehension iterations inside a single UGen graph.
const MAX_LIST_COMP_ITERS: usize = 16_384;
/// Cap on cumulative list-comprehension / value copies across a single UGen graph compile.
const MAX_GRAPH_EVAL_BUDGET: usize = 262_144;

/// Deterministic PRNG for compile-time `Rand`/`ExpRand`/`IRand`/`.coin`/`.choose`.
#[derive(Clone, Debug)]
pub(crate) struct DetRng(u64);

mod banks;
mod control;
mod demand;
mod env;
mod eval;
mod graph_ops;
mod methods;
mod processors;
mod sources;

use env::{circle_env_shape, delay_env_shape, env_has_dynamic_levels, rescale_env_shape};

impl DetRng {
    pub(crate) fn new() -> Self {
        Self(0x5C01_2345_6789_ABCD)
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(crate) fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    pub(crate) fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    pub(crate) fn exprange(&mut self, lo: f64, hi: f64) -> f64 {
        if lo > 0.0 && hi > 0.0 {
            lo * libm::pow(hi / lo, self.unit())
        } else {
            self.range(lo, hi)
        }
    }
}

/// Top-level values that can be captured into a UGen graph block.
#[derive(Clone, Debug)]
pub(crate) enum ImportedVal {
    Num(f64),
    Bool(bool),
    Str(String),
    Bus(BusHandle),
    Buffer(usize),
    Array(Vec<ImportedVal>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, ImportedVal>>,
    },
    Composed(Box<ImportedVal>, Box<ImportedVal>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockCompileMode {
    SynthDef,
    UgenBlock,
    Filter,
}

/// Compile a `SynthDef` `{ |...| ... }` block (explicit `Out` required; never
/// leaks implicit last-expression values like `Out.kr` to audio speakers).
pub(crate) fn compile_synthdef_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::SynthDef,
    )
}

/// Compile a `{ |...| ... }` UGen block (`{ ... }.play` / `Ndef`) where the
/// final expression is implicitly routed to stereo speakers unless explicit
/// `Out` / `ReplaceOut` / `XOut` is present.
pub(crate) fn compile_ugen_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::UgenBlock,
    )
}

/// Compile an `Ndef(\fx)[1] = \filter -> { |in| ... }` filter block where the
/// first parameter receives stereo `UgenOp::FilterInput { channel: 0 | 1 }`.
pub(crate) fn compile_filter_block(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
) -> Result<SynthGraph, Diagnostic> {
    compile_ugen_block_inner(
        params,
        body,
        span,
        outer_vars,
        server,
        rng,
        BlockCompileMode::Filter,
    )
}

fn compile_ugen_block_inner(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    outer_vars: &HashMap<String, ImportedVal>,
    server: &mut ServerState,
    rng: &mut DetRng,
    mode: BlockCompileMode,
) -> Result<SynthGraph, Diagnostic> {
    let is_filter = mode == BlockCompileMode::Filter;
    let allow_implicit_output = mode != BlockCompileMode::SynthDef;
    let mut ctx = GraphBuilder::new(params, outer_vars, server, rng, is_filter)?;
    let last_val = ctx.eval_stmt_list(body, span)?;

    if allow_implicit_output && ctx.graph.outputs.is_empty() && !ctx.graph.writes_explicit_bus {
        if let Some(sig) = last_val.into_signal() {
            match sig {
                Signal::Mono(id) => ctx.graph.outputs.push(id),
                Signal::Multi(ids) => ctx.graph.outputs.extend(ids.into_iter().take(2)),
            }
        } else {
            let zero = ctx.push_const(0.0, span)?;
            ctx.graph.outputs.push(zero);
        }
    }
    let node_len = ctx.graph.nodes.len();
    ctx.graph.outputs.retain(|&id| id < node_len);

    Ok(ctx.graph)
}

#[derive(Clone, Debug)]
enum Signal {
    Mono(usize),
    Multi(Vec<usize>),
}

impl Signal {
    fn from_ids(ids: Vec<usize>) -> Option<Self> {
        match ids.len() {
            0 => None,
            1 => Some(Self::Mono(ids[0])),
            _ => Some(Self::Multi(ids)),
        }
    }

    fn channels(&self) -> Vec<usize> {
        match self {
            Signal::Mono(id) => vec![*id],
            Signal::Multi(ids) => ids.clone(),
        }
    }

    fn first(&self) -> usize {
        match self {
            Signal::Mono(id) => *id,
            Signal::Multi(ids) => ids.first().copied().unwrap_or(0),
        }
    }
}

#[derive(Clone, Debug)]
struct EnvVal {
    shape: Arc<EnvShape>,
    dyn_range: Option<(Signal, Signal, bool)>,
}

impl EnvVal {
    fn new(shape: EnvShape) -> Box<Self> {
        Box::new(Self {
            shape: Arc::new(shape.clamp_segments()),
            dyn_range: None,
        })
    }
}

#[derive(Clone, Debug)]
enum GraphVal {
    Nil,
    Sig(Signal),
    Bool(bool),
    Str(String),
    Env(Box<EnvVal>),
    Demand(Arc<DemandSpec>),
    List(Vec<GraphVal>),
    Closure {
        params: Arc<[Param]>,
        body: Arc<[Stmt]>,
        env: Arc<HashMap<String, GraphVal>>,
    },
    Composed(Box<GraphVal>, Box<GraphVal>),
}

fn value_limit_err(span: Span) -> Diagnostic {
    Diagnostic {
        message: "supercollider: expression value limit exceeded".to_owned(),
        offset: Some(span.start),
    }
}

fn clamp_count(raw: f64, lo: usize, hi: usize, default: usize) -> usize {
    if !raw.is_finite() {
        default.clamp(lo, hi)
    } else {
        (raw.round().max(0.0).min(hi as f64) as usize).clamp(lo, hi)
    }
}

fn graph_val_weight(val: &GraphVal) -> usize {
    graph_val_weight_capped(val, MAX_EVAL_VALUES + 1, 0)
}

fn graph_val_weight_capped(val: &GraphVal, limit: usize, depth: usize) -> usize {
    if limit == 0 || depth > MAX_GRAPH_VAL_DEPTH {
        return limit.max(1);
    }
    match val {
        GraphVal::Str(s) => (1usize.saturating_add(s.len() / 64)).min(limit),
        GraphVal::Sig(Signal::Multi(ids)) => ids.len().max(1).min(limit),
        GraphVal::Demand(spec) => spec.node_count_capped(limit.min(MAX_DEMAND_NODES + 1)),
        GraphVal::Env(ev) => (1usize.saturating_add(ev.shape.segment_count())).min(limit),
        GraphVal::Closure { env, .. } => (1usize.saturating_add(env.len().min(64))).min(limit),
        GraphVal::List(items) => {
            let mut total = 1usize;
            for item in items {
                if total >= limit {
                    return limit;
                }
                total =
                    total.saturating_add(graph_val_weight_capped(item, limit - total, depth + 1));
            }
            total.min(limit)
        }
        GraphVal::Composed(a, b) => {
            let mut total = 1usize;
            if total < limit {
                total = total.saturating_add(graph_val_weight_capped(a, limit - total, depth + 1));
            }
            if total < limit {
                total = total.saturating_add(graph_val_weight_capped(b, limit - total, depth + 1));
            }
            total.min(limit)
        }
        _ => 1,
    }
}

fn graph_val_depth(val: &GraphVal) -> usize {
    graph_val_depth_capped(val, MAX_GRAPH_VAL_DEPTH + 1)
}

fn graph_val_depth_capped(val: &GraphVal, limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }
    let sub = limit - 1;
    let child = match val {
        GraphVal::List(items) => {
            let mut m = 0usize;
            for item in items {
                m = m.max(graph_val_depth_capped(item, sub));
                if m >= sub {
                    break;
                }
            }
            m
        }
        GraphVal::Composed(a, b) => {
            graph_val_depth_capped(a, sub).max(graph_val_depth_capped(b, sub))
        }
        GraphVal::Closure { env, .. } => {
            let mut m = 0usize;
            for v in env.values() {
                m = m.max(graph_val_depth_capped(v, sub));
                if m >= sub {
                    break;
                }
            }
            m
        }
        _ => 0,
    };
    (1 + child).min(limit)
}

fn checked_list(items: Vec<GraphVal>, span: Span) -> Result<GraphVal, Diagnostic> {
    let mut total = 1usize;
    for item in &items {
        total = total.saturating_add(graph_val_weight(item));
        if total > MAX_EVAL_VALUES {
            return Err(value_limit_err(span));
        }
        if graph_val_depth(item) >= MAX_GRAPH_VAL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: value nesting depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
    }
    Ok(GraphVal::List(items))
}

fn checked_composed(a: GraphVal, b: GraphVal, span: Span) -> Result<GraphVal, Diagnostic> {
    let total = 1usize
        .saturating_add(graph_val_weight(&a))
        .saturating_add(graph_val_weight(&b));
    if total > MAX_EVAL_VALUES {
        return Err(value_limit_err(span));
    }
    if graph_val_depth(&a).max(graph_val_depth(&b)) >= MAX_GRAPH_VAL_DEPTH {
        return Err(Diagnostic {
            message: "supercollider: value nesting depth limit exceeded".to_owned(),
            offset: Some(span.start),
        });
    }
    Ok(GraphVal::Composed(Box::new(a), Box::new(b)))
}

fn checked_demand(spec: DemandSpec, span: Span) -> Result<Arc<DemandSpec>, Diagnostic> {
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
    Ok(Arc::new(spec))
}

impl GraphVal {
    fn into_signal(self) -> Option<Signal> {
        self.into_signal_depth(0)
    }

    fn into_signal_depth(self, depth: usize) -> Option<Signal> {
        if depth > MAX_GRAPH_VAL_DEPTH {
            return None;
        }
        match self {
            GraphVal::Sig(Signal::Mono(id)) => Some(Signal::Mono(id)),
            GraphVal::Sig(Signal::Multi(ids)) => Signal::from_ids(ids),
            GraphVal::List(items) => {
                let mut chs = Vec::new();
                for item in items {
                    if let Some(s) = item.into_signal_depth(depth + 1) {
                        for id in s.channels() {
                            if chs.len() >= MAX_EVAL_VALUES {
                                break;
                            }
                            chs.push(id);
                        }
                    }
                    if chs.len() >= MAX_EVAL_VALUES {
                        break;
                    }
                }
                Signal::from_ids(chs)
            }
            _ => None,
        }
    }

    fn as_bool(&self) -> bool {
        match self {
            GraphVal::Bool(b) => *b,
            _ => false,
        }
    }
}

struct GraphBuilder<'r> {
    graph: SynthGraph,
    locals: HashMap<String, GraphVal>,
    outer_vars: &'r HashMap<String, ImportedVal>,
    server: &'r mut ServerState,
    rng: &'r mut DetRng,
    compose_depth: usize,
    call_depth: usize,
    eval_depth: usize,
    list_comp_iters: usize,
    eval_budget: usize,
    imported_envs: HashMap<usize, Arc<HashMap<String, GraphVal>>>,
}

impl<'r> GraphBuilder<'r> {
    fn new(
        params: &[Param],
        outer_vars: &'r HashMap<String, ImportedVal>,
        server: &'r mut ServerState,
        rng: &'r mut DetRng,
        is_filter: bool,
    ) -> Result<Self, Diagnostic> {
        let mut builder = Self {
            graph: SynthGraph::new(),
            locals: HashMap::new(),
            outer_vars,
            server,
            rng,
            compose_depth: 0,
            call_depth: 0,
            eval_depth: 0,
            list_comp_iters: 0,
            eval_budget: 0,
            imported_envs: HashMap::new(),
        };
        for (idx, p) in params.iter().enumerate() {
            if is_filter && idx == 0 {
                let in_l = builder.push(Rate::Audio, UgenOp::FilterInput { channel: 0 }, p.span)?;
                let in_r = builder.push(Rate::Audio, UgenOp::FilterInput { channel: 1 }, p.span)?;
                builder.locals.insert(
                    p.name.clone(),
                    GraphVal::Sig(Signal::Multi(vec![in_l, in_r])),
                );
                continue;
            }
            let explicit_default = p.default.as_ref().and_then(eval_literal_num);
            let default = explicit_default.unwrap_or(match p.name.as_str() {
                "freq" => 440.0,
                "amp" => 0.25,
                "gate" => 1.0,
                "rq" => 0.3,
                "cutoff" => 1200.0,
                _ => 0.0,
            });
            if let Some(d) = explicit_default {
                if p.name == "freq" {
                    builder.graph.default_freq = Some(d);
                } else if p.name == "gate" {
                    builder.graph.default_gate = Some(d);
                }
            }
            let op = match p.name.as_str() {
                "freq" => UgenOp::Freq,
                "gate" => UgenOp::Gate,
                _ => UgenOp::Param {
                    name: p.name.clone(),
                    default,
                },
            };
            let id = builder.push(Rate::Control, op, p.span)?;
            builder
                .locals
                .insert(p.name.clone(), GraphVal::Sig(Signal::Mono(id)));
        }
        Ok(builder)
    }

    fn charge_budget(&mut self, weight: usize, span: Span) -> Result<(), Diagnostic> {
        self.eval_budget = self.eval_budget.saturating_add(weight);
        if self.eval_budget > MAX_GRAPH_EVAL_BUDGET {
            return Err(value_limit_err(span));
        }
        Ok(())
    }

    fn lookup_var(&mut self, name: &str, span: Span) -> Result<Option<GraphVal>, Diagnostic> {
        if let Some(val) = self.locals.get(name) {
            let w = graph_val_weight(val);
            // Explicit clone to return an owned value handle from `locals`.
            let cloned = val.clone();
            self.charge_budget(w, span)?;
            return Ok(Some(cloned));
        }
        if let Some(outer) = self.outer_vars.get(name)
            && let Some(gv) = self.import_val(outer, 0)?
        {
            self.charge_budget(graph_val_weight(&gv), span)?;
            self.locals.insert(name.to_owned(), gv.clone());
            return Ok(Some(gv));
        }
        Ok(None)
    }

    fn import_val(
        &mut self,
        val: &ImportedVal,
        depth: usize,
    ) -> Result<Option<GraphVal>, Diagnostic> {
        let span = Span { start: 0, end: 0 };
        if depth > MAX_GRAPH_VAL_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: value nesting depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        Ok(match val {
            ImportedVal::Num(n) => Some(GraphVal::Sig(Signal::Mono(self.push_const(*n, span)?))),
            ImportedVal::Bool(b) => Some(GraphVal::Bool(*b)),
            ImportedVal::Str(s) => Some(GraphVal::Str(s.clone())),
            ImportedVal::Bus(bus) => Some(GraphVal::Sig(Signal::Mono(
                self.push_const(bus.index as f64, span)?,
            ))),
            ImportedVal::Buffer(bufnum) => Some(GraphVal::Sig(Signal::Mono(
                self.push_const(*bufnum as f64, span)?,
            ))),
            ImportedVal::Array(items) => {
                let mut out = Vec::with_capacity(items.len().min(MAX_EVAL_VALUES));
                for item in items.iter().take(MAX_EVAL_VALUES) {
                    if let Some(gv) = self.import_val(item, depth + 1)? {
                        out.push(gv);
                    }
                }
                Some(checked_list(out, span)?)
            }
            ImportedVal::Closure { params, body, env } => {
                let ptr = Arc::as_ptr(env) as usize;
                let captured = if let Some(cached) = self.imported_envs.get(&ptr) {
                    Arc::clone(cached)
                } else {
                    let mut keys: Vec<&String> = env.keys().collect();
                    keys.sort();
                    let mut map = HashMap::with_capacity(keys.len());
                    for k in keys {
                        if let Some(v) = env.get(k)
                            && let Some(gv) = self.import_val(v, depth + 1)?
                        {
                            map.insert(k.clone(), gv);
                        }
                    }
                    let arc = Arc::new(map);
                    self.imported_envs.insert(ptr, Arc::clone(&arc));
                    arc
                };
                Some(GraphVal::Closure {
                    params: Arc::clone(params),
                    body: Arc::clone(body),
                    env: captured,
                })
            }
            ImportedVal::Composed(a, b) => {
                if let (Some(ga), Some(gb)) = (
                    self.import_val(a, depth + 1)?,
                    self.import_val(b, depth + 1)?,
                ) {
                    Some(checked_composed(ga, gb, span)?)
                } else {
                    None
                }
            }
        })
    }

    fn push(&mut self, rate: Rate, op: UgenOp, span: Span) -> Result<usize, Diagnostic> {
        self.graph.push(rate, op).map_err(|message| Diagnostic {
            message,
            offset: Some(span.start),
        })
    }

    fn push_const(&mut self, value: f64, span: Span) -> Result<usize, Diagnostic> {
        let safe = if value.is_finite() { value } else { 0.0 };
        self.push(Rate::Scalar, UgenOp::Const(safe), span)
    }

    fn eval_stmt_list(&mut self, stmts: &[Stmt], span: Span) -> Result<GraphVal, Diagnostic> {
        let mut last = GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?));
        for stmt in stmts {
            match stmt {
                Stmt::VarDecl { bindings, .. } => {
                    for (name, init) in bindings {
                        let val = match init {
                            Some(expr) => self.eval_val(expr)?,
                            None => GraphVal::Sig(Signal::Mono(self.push_const(0.0, span)?)),
                        };
                        self.locals.insert(name.clone(), val);
                    }
                }
                Stmt::Expr(expr) => {
                    last = self.eval_val(expr)?;
                }
            }
        }
        Ok(last)
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Signal, Diagnostic> {
        let val = self.eval_val(expr)?;
        val.into_signal().ok_or_else(|| Diagnostic {
            message: "supercollider: expected signal expression inside UGen graph".to_owned(),
            offset: Some(expr.span.start),
        })
    }

    fn try_const_num_val(&self, val: &GraphVal) -> Option<f64> {
        let GraphVal::Sig(Signal::Mono(id)) = val else {
            return None;
        };
        match self.graph.nodes.get(*id).map(|n| &n.op) {
            Some(UgenOp::Const(v)) if v.is_finite() => Some(*v),
            _ => None,
        }
    }

    fn eval_const_num_in_graph(&mut self, expr: &Expr) -> Option<f64> {
        if matches!(expr.kind, ExprKind::Nil) {
            return None;
        }
        if let Some(n) = eval_literal_num(expr) {
            return Some(n);
        }
        let val = self.eval_val(expr).ok()?;
        self.try_const_num_val(&val)
    }
}

pub(crate) fn find_arg<'a>(args: &'a [Arg], pos: usize, name: &str) -> Option<&'a Expr> {
    if let Some(named) = args.iter().find(|a| a.name.as_deref() == Some(name)) {
        return Some(&named.value);
    }
    args.get(pos).filter(|a| a.name.is_none()).map(|a| &a.value)
}

pub(crate) fn ident_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn is_env_expr(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, .. } => ident_name(callee) == Some("Env"),
        ExprKind::MethodCall { receiver, .. } => ident_name(receiver) == Some("Env"),
        _ => false,
    }
}

fn eval_literal_num(expr: &Expr) -> Option<f64> {
    eval_literal_num_depth(expr, 0).filter(|v| v.is_finite())
}

fn eval_literal_num_depth(expr: &Expr, depth: usize) -> Option<f64> {
    if depth > MAX_EVAL_DEPTH {
        return None;
    }
    match &expr.kind {
        ExprKind::Number(n) => n.is_finite().then_some(*n),
        ExprKind::Group(stmts) if stmts.len() == 1 => match &stmts[0] {
            Stmt::Expr(inner) => eval_literal_num_depth(inner, depth + 1),
            _ => None,
        },
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => eval_literal_num_depth(expr, depth + 1).map(|v| -v),
        ExprKind::Binary { op, left, right } => {
            let a = eval_literal_num_depth(left, depth + 1)?;
            let b = eval_literal_num_depth(right, depth + 1)?;
            let res = match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div if b != 0.0 => a / b,
                BinOp::Pow => libm::pow(a, b),
                _ => return None,
            };
            res.is_finite().then_some(res)
        }
        ExprKind::MethodCall {
            receiver, method, ..
        } => {
            let v = eval_literal_num_depth(receiver, depth + 1)?;
            let res = match method.as_str() {
                "dbamp" => libm::pow(10.0, v / 20.0),
                "midicps" => 440.0 * libm::pow(2.0, (v - 69.0) / 12.0),
                "midiratio" => libm::pow(2.0, v / 12.0),
                _ => return None,
            };
            res.is_finite().then_some(res)
        }
        _ => None,
    }
}
