/*
tidal.rs - Native Tidal notation frontend (`tidal` and `initTidal`)
Operator semantics follow Strudel packages/tidal/tidal.mjs.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use std::sync::Arc;

use rquickjs::function::{Args, Rest, This};
use rustel_transpiler::{MAX_TIDAL_SOURCE_BYTES, TidalExpr, TidalProgram, TidalStmt, parse_tidal};

use super::native_surface::plugin_from_words;
use super::*;

const MAX_TIDAL_EVAL_DEPTH: usize = 128;
const MAX_TIDAL_RANGE_ITEMS: usize = 1024;

thread_local! {
    /// Tidal lambda calls in progress on this thread. A call evaluates its
    /// body from depth 0, so this count is what bounds recursion through
    /// calls, as `let f x = f x`.
    static LAMBDA_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One Tidal lambda call in progress, counted until it is dropped.
struct LambdaCall;

impl LambdaCall {
    fn enter(ctx: &Ctx<'_>) -> rquickjs::Result<Self> {
        let calls = LAMBDA_CALLS.get();
        if calls >= MAX_TIDAL_EVAL_DEPTH {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                "tidal: evaluation depth exceeded",
            ));
        }
        LAMBDA_CALLS.set(calls + 1);
        Ok(Self)
    }
}

impl Drop for LambdaCall {
    fn drop(&mut self) {
        LAMBDA_CALLS.set(LAMBDA_CALLS.get() - 1);
    }
}

const LIST_FNS: &[&str] = &[
    "stack",
    "stackLeft",
    "stackRight",
    "stackCenter",
    "stackCentre",
    "stackRepeat",
    "polymeter",
    "pm",
    "polyrhythm",
    "pr",
    "cat",
    "slowcat",
    "fastcat",
    "seq",
    "sequence",
    "timecat",
    "choose",
    "chooseCycles",
    "randcat",
    "stepcat",
    "stepalt",
    "zip",
    "tour",
];

/// The lane helpers `initTidal()` installs as globals, and Tidal reads.
pub const LANE_NAMES: [&str; 16] = [
    "d1", "d2", "d3", "d4", "d5", "d6", "d7", "d8", "d9", "d10", "d11", "d12", "d13", "d14", "d15",
    "d16",
];

/// Zero-argument side-effecting Tidal actions that auto-invoke in statement position.
const ZERO_ARG_ACTIONS: &[&str] = &["hush"];

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "tidal",
        synonyms: &[],
        summary: "Evaluates a TidalCycles / Haskell-style pattern snippet.",
        description: "Parses and evaluates Haskell-style Tidal notation with curried function application, lambdas, `do` blocks, `let` and `where` bindings, `if`/`then`/`else`, tuples, list cons and concat (`:`, `++`), backtick infix application, negative arguments, `d1`..`d16` and `p \"name\"` lanes, operator sections, and Tidal combination operators (`$`, `&`, `.`, `#`, `>`, `+`, `-`, `*`, `/`, `|+`, `+|`, `|+|`, `~>`, `<~`, `<$>`). Use as a tagged template ``tidal`...` `` or function call `tidal('...')`.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "TidalCycles expression or multi-line lane block",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &[
            "tidal`d1 $ s \"bd*2 sd\" # gain 0.8`",
            "tidal`every 2 (fast 2) $ note \"c3 e3 g3\"`",
        ],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "initTidal",
        synonyms: &[],
        summary: "Installs `d1`..`d16` Tidal lane helpers on the score scope.",
        description: "Returns a resolved promise and exposes `d1` through `d16` (`pat => pat.p('dN')`) globally. Inside ``tidal`...` ``, `d1`..`d16` and `p` are also available without calling `initTidal()` first.",
        params: &[],
        examples: &["await initTidal()\ntidal`d1 $ s \"bd sd\"`"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

/// Native curried Haskell/Tidal closure with QuickJS-traced lexical environment.
#[derive(Trace, JsLifetime)]
struct TidalLambda<'js> {
    #[qjs(skip_trace)]
    params: Arc<[String]>,
    #[qjs(skip_trace)]
    body: Arc<TidalExpr>,
    env: rquickjs::Object<'js>,
    #[qjs(skip_trace)]
    base_offset: Option<usize>,
    collected: Vec<rquickjs::Value<'js>>,
}

impl_callable_js_class!(TidalLambda<'js>, "TidalLambda", |this, params| {
    let ctx = params.ctx();
    let (param_names, body, env, base_offset, mut collected) = {
        let current = this.borrow();
        (
            Arc::clone(&current.params),
            Arc::clone(&current.body),
            current.env.clone(),
            current.base_offset,
            current.collected.clone(),
        )
    };
    for idx in 0..params.len() {
        if let Some(arg) = params.arg(idx) {
            collected.push(arg);
        }
    }
    if collected.len() < param_names.len() {
        return Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalLambda {
                params: param_names,
                body,
                env,
                base_offset,
                collected,
            },
        )?
        .into_value());
    }
    let child_env = clone_scope(ctx, &env)?;
    for (name, value) in param_names.iter().zip(collected.iter()) {
        child_env.set(name.as_str(), value.clone())?;
    }
    let call = LambdaCall::enter(ctx)?;
    let mut result = eval_expr(ctx, &body, &child_env, base_offset, 0)?;
    drop(call);
    for extra in collected.into_iter().skip(param_names.len()) {
        result = eval_app(ctx, result, extra)?;
    }
    Ok(result)
});

/// Native function composition (`f . g`) callable.
#[derive(Trace, JsLifetime)]
struct TidalCompose<'js> {
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
}

impl_callable_js_class!(TidalCompose<'js>, "TidalCompose", |this, params| {
    let ctx = params.ctx();
    let (left, right) = {
        let current = this.borrow();
        (current.left.clone(), current.right.clone())
    };
    let arg = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let inner = eval_app(ctx, right, arg)?;
    eval_app(ctx, left, inner)
});

/// Native curried binary operator `(op)` or partial section `(l op)` / `(op r)`.
#[derive(Trace, JsLifetime)]
struct TidalOpFn<'js> {
    #[qjs(skip_trace)]
    op: String,
    left: Option<rquickjs::Value<'js>>,
    right: Option<rquickjs::Value<'js>>,
}

impl_callable_js_class!(TidalOpFn<'js>, "TidalOpFn", |this, params| {
    let ctx = params.ctx();
    let (op, left, right) = {
        let current = this.borrow();
        (
            current.op.clone(),
            current.left.clone(),
            current.right.clone(),
        )
    };
    let arg0 = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    match (left, right) {
        (Some(l), None) => eval_op(ctx, &op, l, arg0),
        (None, Some(r)) => eval_op(ctx, &op, arg0, r),
        (None, None) => {
            if let Some(arg1) = params.arg(1) {
                eval_op(ctx, &op, arg0, arg1)
            } else {
                Ok(rquickjs::Class::instance(
                    ctx.clone(),
                    TidalOpFn {
                        op,
                        left: Some(arg0),
                        right: None,
                    },
                )?
                .into_value())
            }
        }
        (Some(l), Some(r)) => eval_op(ctx, &op, l, r),
    }
});

/// Adapts variadic Strudel list combinators (`stack`, `cat`, ...) to Haskell's
/// single list-argument convention (`stack [a, b]`).
#[derive(Trace, JsLifetime)]
struct TidalListAdapter<'js> {
    target: Function<'js>,
}

impl_callable_js_class!(TidalListAdapter<'js>, "TidalListAdapter", |this, params| {
    let ctx = params.ctx();
    let target = this.borrow().target.clone();
    let arg = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    if let Some(array) = arg.as_array() {
        let mut args = Args::new(ctx.clone(), array.len());
        for idx in 0..array.len() {
            let item: rquickjs::Value = array.get(idx)?;
            args.push_arg(item)?;
        }
        args.apply(&target)
    } else {
        let mut args = Args::new(ctx.clone(), 1);
        args.push_arg(arg)?;
        args.apply(&target)
    }
});

/// Tidal lane helper (`d1`..`d16`) tagging a pattern via `.p("dN")`.
#[derive(Trace, JsLifetime)]
struct TidalLane {
    #[qjs(skip_trace)]
    name: &'static str,
}

impl_callable_js_class!(TidalLane, "TidalLane", |this, params| {
    let ctx = params.ctx();
    let name = this.borrow().name;
    let pat = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let obj = pat
        .into_object()
        .ok_or_else(|| throw_type_error(ctx, &format!("tidal: {name} expects a pattern")))?;
    let p_method: Function = obj.get("p")?;
    p_method.call((This(obj), name))
});

/// Result of `theme <pat>` inside Tidal: acts both as a function
/// (`theme "<t1 t2>" $ s "hh*4"`) and on the right-hand side of `#`
/// (`s "hh*4" # theme "<q1 q2>"`), attaching `ui_theme` per event.
#[derive(Trace, JsLifetime)]
struct TidalTheme<'js> {
    themes: rquickjs::Value<'js>,
    #[qjs(skip_trace)]
    static_name: Option<String>,
}

impl_callable_js_class!(TidalTheme<'js>, "TidalTheme", |this, params| {
    let ctx = params.ctx();
    // Refcount bump so the class borrow guard drops before re-entering JS.
    let themes = this.borrow().themes.clone();
    let pat = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    apply_tidal_theme(ctx, pat, themes)
});

fn tidal_theme<'js>(
    value: &rquickjs::Value<'js>,
) -> Option<(rquickjs::Value<'js>, Option<String>)> {
    let cls = rquickjs::Class::<TidalTheme>::from_value(value).ok()?;
    let borrowed = cls.borrow();
    // Refcount bump so the class borrow guard drops before re-entering JS.
    let themes = borrowed.themes.clone();
    let static_name = borrowed.static_name.clone();
    Some((themes, static_name))
}

fn plain_theme_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
    .then(|| trimmed.to_owned())
}

fn static_theme_of_value(value: &rquickjs::Value<'_>) -> Option<String> {
    if let Some(text) = value.as_string().and_then(|s| s.to_string().ok()) {
        return plain_theme_name(&text);
    }
    let (pattern, _) = unwrap_pattern(value)?;
    match pattern.as_pure()? {
        Value::Str(text) => plain_theme_name(text.as_str()),
        _ => None,
    }
}

fn apply_tidal_theme<'js>(
    ctx: &Ctx<'js>,
    pat: rquickjs::Value<'js>,
    themes: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (receiver, receiver_sidecar) = reify_bridged(ctx, &pat)?;
    let (theme_pat, theme_sidecar) = reify_bridged(ctx, &themes)?;
    Ok(derive_wrapper(
        ctx.clone(),
        receiver.with_ui_theme(&theme_pat),
        &[receiver_sidecar, theme_sidecar],
    )?
    .into_value())
}

fn lane_id_from_number(ctx: &Ctx<'_>, n: f64) -> rquickjs::Result<String> {
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(throw_type_error(
            ctx,
            "tidal: numeric lane id must be an integer",
        ));
    }
    Ok(format!("d{}", n as i64))
}

fn lane_id_from_str(s: &str) -> String {
    let trimmed = s.trim();
    match trimmed.parse::<i64>() {
        Ok(n) => format!("d{n}"),
        Err(_) => trimmed.to_owned(),
    }
}

fn canonical_lane_id<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<String> {
    if let Some((pat, _)) = unwrap_pattern(&value) {
        let sample = match pat.as_pure() {
            Some(val) => Some(val),
            None => {
                let effects = host_effect_boundary(ctx)?;
                let _policy = EffectPolicyScope::enter_state(&effects, EffectPolicy::NONE);
                let span = rustel_core::TimeSpan::new(Fraction::ZERO, Fraction::ONE);
                pat.try_query_state_with_budget(&rustel_core::State::new(span), 1024)
                    .map_err(|limit| rquickjs::Exception::throw_range(ctx, &limit.to_string()))?
                    .into_iter()
                    .next()
                    .map(|hap| hap.value)
            }
        };
        if let Some(val) = sample {
            return match val {
                Value::F64(n) => lane_id_from_number(ctx, n),
                Value::Str(s) => Ok(lane_id_from_str(s.as_str())),
                other => Ok(other.show()),
            };
        }
    }
    if let Some(n) = value.as_number() {
        return lane_id_from_number(ctx, n);
    }
    if let Some(s) = value.as_string() {
        return Ok(lane_id_from_str(&s.to_string()?));
    }
    Ok(lane_id_from_str(
        &rquickjs::Coerced::<String>::from_js(ctx, value)?.0,
    ))
}

fn new_scope<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<rquickjs::Object<'js>> {
    let scope = rquickjs::Object::new(ctx.clone())?;
    scope.set_prototype(None)?;
    Ok(scope)
}

fn clone_scope<'js>(
    ctx: &Ctx<'js>,
    parent: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let child = new_scope(ctx)?;
    for entry in parent.props::<String, rquickjs::Value>() {
        let (key, value) = entry?;
        child.set(key.as_str(), value)?;
    }
    Ok(child)
}

fn reify_value<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Object<'js>> {
    let reify: Function = ctx.globals().get("reify")?;
    let out: rquickjs::Value = reify.call((value,))?;
    out.into_object()
        .ok_or_else(|| throw_type_error(ctx, "tidal: reify() did not return a pattern"))
}

fn eval_app<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
    arg: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some(func) = callee.into_function() else {
        return Err(throw_type_error(
            ctx,
            "tidal: attempted to call a non-function value",
        ));
    };
    let mut args = Args::new(ctx.clone(), 1);
    args.push_arg(arg)?;
    args.apply(&func)
}

fn base_op_method(core: &str) -> Option<&'static str> {
    match core {
        ">" | "#" => Some("set"),
        "<" => Some("keep"),
        "+" => Some("add"),
        "-" => Some("sub"),
        "*" => Some("mul"),
        "/" => Some("div"),
        "%" => Some("mod"),
        "**" => Some("pow"),
        _ => None,
    }
}

fn strict_eq<'js>(left: &rquickjs::Value<'js>, right: &rquickjs::Value<'js>) -> bool {
    if left.type_of() != right.type_of() {
        return false;
    }
    if left.is_undefined() || left.is_null() {
        return true;
    }
    if let (Some(a), Some(b)) = (left.as_bool(), right.as_bool()) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (left.as_number(), right.as_number()) {
        return a == b;
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return a.to_string().ok() == b.to_string().ok();
    }
    left == right
}

fn is_truthy<'js>(ctx: &Ctx<'js>, value: &rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    Ok(rquickjs::Coerced::<bool>::from_js(ctx, value.clone())?.0)
}

fn eval_op<'js>(
    ctx: &Ctx<'js>,
    sym: &str,
    left: rquickjs::Value<'js>,
    right: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    match sym {
        "$" => return eval_app(ctx, left, right),
        "&" => return eval_app(ctx, right, left),
        "." => {
            return Ok(
                rquickjs::Class::instance(ctx.clone(), TidalCompose { left, right })?.into_value(),
            );
        }
        // `t ~> p` plays `p` later by `t`, and `t <~ p` earlier: the time
        // is on the left, as in TidalCycles.
        "~>" => {
            let pattern = reify_value(ctx, right)?;
            let late: Function = pattern.get("late")?;
            return late.call((This(pattern), left));
        }
        "<~" => {
            let pattern = reify_value(ctx, right)?;
            let early: Function = pattern.get("early")?;
            return early.call((This(pattern), left));
        }
        "<$>" => {
            let r = reify_value(ctx, right)?;
            let fmap: Function = r.get("fmap")?;
            let mapped: rquickjs::Object = fmap.call((This(r), left))?;
            let outer_join: Function = mapped.get("outerJoin")?;
            return outer_join.call((This(mapped),));
        }
        "==" => {
            return Ok(rquickjs::Value::new_bool(
                ctx.clone(),
                strict_eq(&left, &right),
            ));
        }
        "/=" => {
            return Ok(rquickjs::Value::new_bool(
                ctx.clone(),
                !strict_eq(&left, &right),
            ));
        }
        "<" | "<=" | ">=" => {
            let a = rquickjs::Coerced::<f64>::from_js(ctx, left)?.0;
            let b = rquickjs::Coerced::<f64>::from_js(ctx, right)?.0;
            let cmp = match sym {
                "<" => a < b,
                "<=" => a <= b,
                ">=" => a >= b,
                _ => unreachable!(),
            };
            return Ok(rquickjs::Value::new_bool(ctx.clone(), cmp));
        }
        "&&" => {
            return Ok(if is_truthy(ctx, &left)? { right } else { left });
        }
        "||" => {
            return Ok(if is_truthy(ctx, &left)? { left } else { right });
        }
        ":" => {
            let out = rquickjs::Array::new(ctx.clone())?;
            out.set(0, left)?;
            if let Some(arr) = right.as_array() {
                for i in 0..arr.len() {
                    let item: rquickjs::Value = arr.get(i)?;
                    out.set(i + 1, item)?;
                }
            } else {
                out.set(1, right)?;
            }
            return Ok(out.into_value());
        }
        "++" => {
            if left.is_array() || right.is_array() {
                let (Some(la), Some(ra)) = (left.as_array(), right.as_array()) else {
                    return Err(throw_type_error(
                        ctx,
                        "tidal: ++ cannot combine a list with a non-list",
                    ));
                };
                let out = rquickjs::Array::new(ctx.clone())?;
                for i in 0..la.len() {
                    let item: rquickjs::Value = la.get(i)?;
                    out.set(i, item)?;
                }
                let offset = la.len();
                for i in 0..ra.len() {
                    let item: rquickjs::Value = ra.get(i)?;
                    out.set(offset + i, item)?;
                }
                return Ok(out.into_value());
            }
            let (lp, lsc) = reify_bridged(ctx, &left)?;
            let (rp, rsc) = reify_bridged(ctx, &right)?;
            return Ok(derive_wrapper(
                ctx.clone(),
                rustel_core::fastcat(vec![lp, rp]),
                &[lsc, rsc],
            )?
            .into_value());
        }
        _ => {}
    }

    // A bar marks the side the structure comes from: `|+` the left, `+|`
    // the right, `|+|` both, and `||+` the left with the right squeezed in.
    let (core, align) = if let Some(core) = sym.strip_prefix("||") {
        (core, Some("squeeze"))
    } else if let Some(core) = sym
        .strip_prefix('|')
        .and_then(|rest| rest.strip_suffix('|'))
    {
        (core, Some("mix"))
    } else if let Some(core) = sym.strip_prefix('|') {
        (core, Some("in"))
    } else if let Some(core) = sym.strip_suffix('|') {
        (core, Some("out"))
    } else {
        (sym, None)
    };
    // Haskell's `%` makes a ratio, so `1%8` is an eighth. With a bar it is
    // Tidal's modulo.
    let core = if align.is_none() && core == "%" {
        "/"
    } else {
        core
    };

    if align.is_none()
        && let (Some(a), Some(b)) = (left.as_number(), right.as_number())
    {
        let res = match core {
            ">" => return Ok(rquickjs::Value::new_bool(ctx.clone(), a > b)),
            "+" => Some(a + b),
            "-" => Some(a - b),
            "*" => Some(a * b),
            "/" => Some(a / b),
            "**" => Some(a.powf(b)),
            _ => None,
        };
        if let Some(val) = res {
            return Ok(rquickjs::Value::new_float(ctx.clone(), val));
        }
    }

    if matches!(core, "#" | ">")
        && let Some((themes, _)) = tidal_theme(&right)
    {
        return apply_tidal_theme(ctx, left, themes);
    }

    if let Some(method) = base_op_method(core) {
        let lhs = reify_value(ctx, left)?;
        let rhs = reify_value(ctx, right)?;
        let target: rquickjs::Object = lhs.get(method)?;
        return if let Some(align_name) = align {
            let aligned: Function = target.get(align_name)?;
            aligned.call((This(target), rhs))
        } else {
            let func: Function = target.into_value().into_function().ok_or_else(|| {
                throw_type_error(ctx, &format!("tidal: {method} is not callable"))
            })?;
            func.call((This(lhs), rhs))
        };
    }

    Err(rquickjs::Exception::throw_message(
        ctx,
        &format!("tidal: unsupported operator {sym}"),
    ))
}

fn eval_tidal_builtin<'js>(
    ctx: &Ctx<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    match name {
        "True" => return Ok(Some(rquickjs::Value::new_bool(ctx.clone(), true))),
        "False" => return Ok(Some(rquickjs::Value::new_bool(ctx.clone(), false))),
        "not" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>, v: rquickjs::Value<'js>| -> rquickjs::Result<bool> {
                    Ok(!is_truthy(&ctx, &v)?)
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        // `layer [rev, fast 2] pat` stacks each function applied to `pat`.
        // The library has `layer` only as a method: the global name is
        // Hydra's.
        "layer" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 functions: rquickjs::Value<'js>|
                 -> rquickjs::Result<Function<'js>> {
                    let Some(functions) = functions.into_array() else {
                        return Err(throw_type_error(
                            &ctx,
                            "tidal: layer expects a list of functions",
                        ));
                    };
                    Function::new(
                        ctx.clone(),
                        move |ctx: Ctx<'js>,
                              pat: rquickjs::Value<'js>|
                              -> rquickjs::Result<rquickjs::Value<'js>> {
                            let pat = reify_value(&ctx, pat)?;
                            let layer: Function = pat.get("layer")?;
                            let mut args = Args::new(ctx.clone(), functions.len());
                            args.this(pat)?;
                            for function in functions.iter::<rquickjs::Value>() {
                                args.push_arg(function?)?;
                            }
                            args.apply(&layer)
                        },
                    )
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "fst" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 pair: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    if let Some(arr) = pair.as_array() {
                        arr.get::<rquickjs::Value>(0)
                    } else {
                        Err(throw_type_error(&ctx, "tidal: fst expects a tuple"))
                    }
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "snd" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 pair: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    if let Some(arr) = pair.as_array() {
                        arr.get::<rquickjs::Value>(1)
                    } else {
                        Err(throw_type_error(&ctx, "tidal: snd expects a tuple"))
                    }
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "p" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 id: rquickjs::Value<'js>,
                 pat: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    let lane = canonical_lane_id(&ctx, id)?;
                    let obj = pat.into_object().ok_or_else(|| {
                        throw_type_error(&ctx, &format!("tidal: p \"{lane}\" expects a pattern"))
                    })?;
                    let p_method: Function = obj.get("p")?;
                    p_method.call((This(obj), lane))
                },
            )?;
            let curried = native_curry(ctx, f, 2, Vec::new())?;
            return Ok(Some(curried.into_value()));
        }
        "theme" => {
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 args: Rest<rquickjs::Value<'js>>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    let themes = js_util::argument(&ctx, &args.0, 0);
                    let pat = js_util::argument(&ctx, &args.0, 1);
                    if !pat.is_null() && !pat.is_undefined() {
                        return apply_tidal_theme(&ctx, pat, themes);
                    }
                    let static_name = static_theme_of_value(&themes);
                    Ok(rquickjs::Class::instance(
                        ctx,
                        TidalTheme {
                            themes,
                            static_name,
                        },
                    )?
                    .into_value())
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        "within" => {
            // Support both Tidal 3-arg tuple form `within (0, 0.5) f pat`
            // and 4-arg form `within 0 0.5 f pat`, using `native_curry` so all
            // captured JS arguments are GC-traced.
            let f = Function::new(
                ctx.clone(),
                |ctx: Ctx<'js>,
                 first: rquickjs::Value<'js>|
                 -> rquickjs::Result<rquickjs::Value<'js>> {
                    let within_global: Function = ctx.globals().get("within")?;
                    if let Some(pair) = first.as_array()
                        && pair.len() == 2
                    {
                        let a: rquickjs::Value = pair.get(0)?;
                        let b: rquickjs::Value = pair.get(1)?;
                        return Ok(native_curry(&ctx, within_global, 4, vec![a, b])?.into_value());
                    }
                    Ok(native_curry(&ctx, within_global, 4, vec![first])?.into_value())
                },
            )?;
            return Ok(Some(f.into_value()));
        }
        _ => {}
    }
    Ok(None)
}

fn eval_get<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    env: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if env.contains_key(name)? {
        return env.get(name);
    }
    if let Some(&lane) = LANE_NAMES.iter().find(|&&lane| lane == name) {
        return Ok(rquickjs::Class::instance(ctx.clone(), TidalLane { name: lane })?.into_value());
    }
    if let Some(builtin) = eval_tidal_builtin(ctx, name)? {
        return Ok(builtin);
    }
    let value: rquickjs::Value = ctx
        .globals()
        .get(rustel_transpiler::tidal_library_name(name))?;
    if value.is_undefined() {
        return Err(rquickjs::Exception::throw_reference(
            ctx,
            &format!("tidal: unknown identifier {name}"),
        ));
    }
    if LIST_FNS.contains(&name)
        && let Some(target) = value.as_function().cloned()
    {
        return Ok(
            rquickjs::Class::instance(ctx.clone(), TidalListAdapter { target })?.into_value(),
        );
    }
    Ok(value)
}

fn eval_neg<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(n) = value.as_number() {
        return Ok(rquickjs::Value::new_float(ctx.clone(), -n));
    }
    let zero = reify_value(ctx, rquickjs::Value::new_float(ctx.clone(), 0.0))?;
    let rhs = reify_value(ctx, value)?;
    let sub: Function = zero.get("sub")?;
    sub.call((This(zero), rhs))
}

fn eval_range<'js>(
    ctx: &Ctx<'js>,
    start: rquickjs::Value<'js>,
    end: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (Some(a), Some(b)) = (start.as_number(), end.as_number()) else {
        return Err(throw_type_error(
            ctx,
            "tidal: list range endpoints must be finite numbers",
        ));
    };
    if !a.is_finite() || !b.is_finite() {
        return Err(throw_type_error(
            ctx,
            "tidal: list range endpoints must be finite numbers",
        ));
    }
    let count = ((b - a).abs().floor() as usize).saturating_add(1);
    if count > MAX_TIDAL_RANGE_ITEMS {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "tidal: list range exceeds 1024 items",
        ));
    }
    let step = if a <= b { 1.0 } else { -1.0 };
    let out = rquickjs::Array::new(ctx.clone())?;
    for i in 0..count {
        out.set(i, a + (i as f64) * step)?;
    }
    Ok(out.into_value())
}

fn make_binding_value<'js>(
    ctx: &Ctx<'js>,
    params: &[String],
    body: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if params.is_empty() {
        eval_expr(ctx, body, env, base_offset, depth)
    } else {
        Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalLambda {
                params: Arc::from(params.to_vec()),
                body: Arc::new(body.clone()),
                env: env.clone(),
                base_offset,
                collected: Vec::new(),
            },
        )?
        .into_value())
    }
}

fn eval_expr<'js>(
    ctx: &Ctx<'js>,
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if depth >= MAX_TIDAL_EVAL_DEPTH {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "tidal: evaluation depth exceeded",
        ));
    }
    let next = depth + 1;
    match expr {
        TidalExpr::Number(n) => Ok(rquickjs::Value::new_float(ctx.clone(), *n)),
        TidalExpr::Neg(inner) => {
            let value = eval_expr(ctx, inner, env, base_offset, next)?;
            eval_neg(ctx, value)
        }
        TidalExpr::MiniString { value, byte_start } => {
            let m: Function = ctx.globals().get("m")?;
            let offset = match base_offset {
                Some(base) => base.saturating_add(*byte_start) as i64,
                None => -1,
            };
            m.call((value.as_str(), offset))
        }
        TidalExpr::Var(name) => eval_get(ctx, name, env),
        TidalExpr::Apply(func, arg) => {
            if let Some(plugin) = eval_plugin(ctx, expr, env, base_offset, next, None)? {
                return Ok(plugin);
            }
            // `p` takes a lane name as raw text so spaces or punctuation are not
            // parsed as mini-notation.
            if let (TidalExpr::Var(fname), TidalExpr::MiniString { value, .. }) =
                (func.as_ref(), arg.as_ref())
                && fname == "p"
                && !env.contains_key("p")?
            {
                let f = eval_get(ctx, "p", env)?;
                let s = rquickjs::String::from_str(ctx.clone(), value)?.into_value();
                return eval_app(ctx, f, s);
            }
            // Record whether `theme "..."` is a single plain theme name for standalone
            // statement use, while still keeping its mini pattern for `# theme` / `theme ... $`.
            if let (TidalExpr::Var(fname), TidalExpr::MiniString { value, .. }) =
                (func.as_ref(), arg.as_ref())
                && fname == "theme"
                && !env.contains_key("theme")?
            {
                let themes = eval_expr(ctx, arg, env, base_offset, next)?;
                let static_name = plain_theme_name(value);
                return Ok(rquickjs::Class::instance(
                    ctx.clone(),
                    TidalTheme {
                        themes,
                        static_name,
                    },
                )?
                .into_value());
            }
            let f = eval_expr(ctx, func, env, base_offset, next)?;
            let a = eval_expr(ctx, arg, env, base_offset, next)?;
            eval_app(ctx, f, a)
        }
        TidalExpr::Infix { op, left, right } => {
            let l = eval_expr(ctx, left, env, base_offset, next)?;
            // `# vst "comp"` adds the effect to the chain of the pattern, as
            // `.vst("comp")` does, where `#` would replace the chain.
            if op == "#"
                && let Some(plugin) = eval_plugin(ctx, right, env, base_offset, next, Some(&l))?
            {
                return Ok(plugin);
            }
            let r = eval_expr(ctx, right, env, base_offset, next)?;
            eval_op(ctx, op, l, r)
        }
        TidalExpr::OpFn(op) => Ok(rquickjs::Class::instance(
            ctx.clone(),
            TidalOpFn {
                op: op.clone(),
                left: None,
                right: None,
            },
        )?
        .into_value()),
        TidalExpr::LeftSection { left, op } => {
            let l = eval_expr(ctx, left, env, base_offset, next)?;
            Ok(rquickjs::Class::instance(
                ctx.clone(),
                TidalOpFn {
                    op: op.clone(),
                    left: Some(l),
                    right: None,
                },
            )?
            .into_value())
        }
        TidalExpr::RightSection { op, right } => {
            // `(# vst "comp")` is `\p -> p # vst "comp"`, so the effect goes
            // on the chain of the pattern it is given. No Tidal name has a
            // `#`, so the parameter shadows nothing. The section is built
            // once, so its copy of the call costs nothing per note.
            if op == "#" && plugin_call(right, env)?.is_some() {
                let onto = "#onto".to_owned();
                let body = TidalExpr::Infix {
                    op: op.clone(),
                    left: Box::new(TidalExpr::Var(onto.clone())),
                    right: right.clone(),
                };
                let lambda = TidalLambda {
                    params: Arc::from([onto]),
                    body: Arc::new(body),
                    env: env.clone(),
                    base_offset,
                    collected: Vec::new(),
                };
                return Ok(rquickjs::Class::instance(ctx.clone(), lambda)?.into_value());
            }
            let r = eval_expr(ctx, right, env, base_offset, next)?;
            Ok(rquickjs::Class::instance(
                ctx.clone(),
                TidalOpFn {
                    op: op.clone(),
                    left: None,
                    right: Some(r),
                },
            )?
            .into_value())
        }
        TidalExpr::Lambda { params, body } => {
            make_binding_value(ctx, params, body, env, base_offset, next)
        }
        TidalExpr::List(items) | TidalExpr::Tuple(items) => {
            let out = rquickjs::Array::new(ctx.clone())?;
            for (idx, item) in items.iter().enumerate() {
                let value = eval_expr(ctx, item, env, base_offset, next)?;
                out.set(idx, value)?;
            }
            Ok(out.into_value())
        }
        TidalExpr::Range(start, end) => {
            let a = eval_expr(ctx, start, env, base_offset, next)?;
            let b = eval_expr(ctx, end, env, base_offset, next)?;
            eval_range(ctx, a, b)
        }
        TidalExpr::Let { bindings, body } => {
            let child_env = clone_scope(ctx, env)?;
            for (name, params, rhs) in bindings {
                let value = make_binding_value(ctx, params, rhs, &child_env, base_offset, next)?;
                child_env.set(name.as_str(), value)?;
            }
            eval_expr(ctx, body, &child_env, base_offset, next)
        }
        TidalExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let c = eval_expr(ctx, cond, env, base_offset, next)?;
            if is_truthy(ctx, &c)? {
                eval_expr(ctx, then_branch, env, base_offset, next)
            } else {
                eval_expr(ctx, else_branch, env, base_offset, next)
            }
        }
        TidalExpr::Do(stmts) => {
            let child_env = clone_scope(ctx, env)?;
            eval_stmts(ctx, stmts, &child_env, base_offset, next)
        }
        TidalExpr::Unit => Ok(rquickjs::Value::new_undefined(ctx.clone())),
    }
}

/// The call and the number of its words when `expr` is a plugin call:
/// words applied to `vst` or `vsti`, which no binding of the score holds.
fn plugin_call<'js>(
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
) -> rquickjs::Result<Option<(&'static str, usize)>> {
    let mut head = expr;
    let mut count = 0;
    while let TidalExpr::Apply(func, _) = head {
        head = func;
        count += 1;
    }
    let call = match head {
        TidalExpr::Var(name) if name == "vst" => "vst",
        TidalExpr::Var(name) if name == "vsti" => "vsti",
        _ => return Ok(None),
    };
    Ok((count > 0 && !env.contains_key(call)?).then_some((call, count)))
}

/// `vst "ott" "depth" 0.6` is one call, as Tidal has no object to hold
/// the parameters: the name, then a key and a value for each one. The
/// name, the keys and a preset are text, not mini-notation, so "serum 2"
/// stays one name. The plugin goes on `onto`, or starts a line.
fn eval_plugin<'js>(
    ctx: &Ctx<'js>,
    expr: &TidalExpr,
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
    onto: Option<&rquickjs::Value<'js>>,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let Some((call, count)) = plugin_call(expr, env)? else {
        return Ok(None);
    };
    let mut args = Vec::with_capacity(count);
    let mut spine = expr;
    while let TidalExpr::Apply(func, arg) = spine {
        args.push(arg.as_ref());
        spine = func;
    }
    args.reverse();
    let mut words = Vec::with_capacity(count);
    for (index, arg) in args.iter().enumerate() {
        let text = index == 0
            || index % 2 == 1
            || words.last().and_then(text_of).as_deref() == Some("preset");
        let word = match arg {
            TidalExpr::MiniString { value, byte_start } if text => {
                text_at(ctx, value, *byte_start, base_offset)?
            }
            TidalExpr::Var(name)
                if text
                    && !env.contains_key(name.as_str())?
                    && ctx
                        .globals()
                        .get::<_, rquickjs::Value>(name.as_str())?
                        .is_undefined() =>
            {
                return Err(rquickjs::Exception::throw_reference(
                    ctx,
                    &format!("tidal: {call} takes names in quotes, as \"{name}\""),
                ));
            }
            _ => eval_expr(ctx, arg, env, base_offset, depth)?,
        };
        words.push(word);
    }
    let onto = onto
        .map(|pattern| {
            let pattern = reify_value(ctx, pattern.clone())?.into_value();
            unwrap_pattern(&pattern)
                .ok_or_else(|| throw_type_error(ctx, "tidal: # expects a pattern"))
        })
        .transpose()?;
    let plugin = plugin_from_words(ctx.clone(), call, "tidal", words, onto)?;
    Ok(Some(plugin.into_value()))
}

/// A string as one text, marked at its place in the score.
fn text_at<'js>(
    ctx: &Ctx<'js>,
    text: &str,
    byte_start: usize,
    base_offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let pattern = rustel_core::pure(rustel_core::Value::Str(text.into()));
    let pattern = match base_offset {
        // The text starts after the opening quote.
        Some(base) => {
            let start = base.saturating_add(byte_start).saturating_add(1);
            pattern.with_added_context(vec![(start, start.saturating_add(text.len()))])
        }
        None => pattern,
    };
    Ok(derive_wrapper(ctx.clone(), pattern, &[])?.into_value())
}

fn eval_stmts<'js>(
    ctx: &Ctx<'js>,
    stmts: &[TidalStmt],
    env: &rquickjs::Object<'js>,
    base_offset: Option<usize>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
    for stmt in stmts {
        match stmt {
            TidalStmt::Bind { name, params, body } => {
                let value = make_binding_value(ctx, params, body, env, base_offset, depth)?;
                env.set(name.as_str(), value.clone())?;
                result = value;
            }
            TidalStmt::Expr(expr) => {
                let val = eval_expr(ctx, expr, env, base_offset, depth)?;
                if let TidalExpr::Var(name) = expr
                    && ZERO_ARG_ACTIONS.contains(&name.as_str())
                    && !env.contains_key(name.as_str())?
                    && let Some(func) = val.as_function()
                {
                    let args = Args::new(ctx.clone(), 0);
                    result = args.apply(func)?;
                } else if let Some((_, static_name)) = tidal_theme(&val) {
                    let Some(name) = static_name else {
                        return Err(throw_type_error(
                            ctx,
                            "tidal: theme on its own line takes one name, use # theme for patterns",
                        ));
                    };
                    let theme_global: Function = ctx.globals().get("theme")?;
                    let _: rquickjs::Value = theme_global.call((name,))?;
                    result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
                } else {
                    result = val;
                }
            }
        }
    }
    Ok(result)
}

fn eval_program<'js>(
    ctx: &Ctx<'js>,
    program: &TidalProgram,
    base_offset: Option<usize>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let result = ctx.globals().get::<_, rquickjs::Value>("silence")?;
    if program.stmts.is_empty() {
        return Ok(result);
    }
    let env = new_scope(ctx)?;
    eval_stmts(ctx, &program.stmts, &env, base_offset, 0)
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    let tidal_fn = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         args: Rest<rquickjs::Value<'js>>|
         -> rquickjs::Result<rquickjs::Value<'js>> {
            let (source, offset) = super::extract_tagged_source_and_offset(
                &ctx,
                &args.0,
                "tidal",
                MAX_TIDAL_SOURCE_BYTES,
            )?;
            let program = parse_tidal(&source)
                .map_err(|error| rquickjs::Exception::throw_syntax(&ctx, &error.message))?;
            eval_program(&ctx, &program, offset)
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&tidal_fn, "tidal", 1, false).map_err(|error| error.to_string())?;

    let init_tidal = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>| -> rquickjs::Result<rquickjs::Value<'js>> {
            let globals = ctx.globals();
            for name in LANE_NAMES {
                let lane = rquickjs::Class::instance(ctx.clone(), TidalLane { name })?.into_value();
                globals.set(name, lane)?;
            }
            crate::js_util::resolved_undefined(&ctx)
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&init_tidal, "initTidal", 0, false).map_err(|error| error.to_string())?;

    globals
        .set("tidal", tidal_fn)
        .map_err(|error| error.to_string())?;
    globals
        .set("initTidal", init_tidal)
        .map_err(|error| error.to_string())?;
    Ok(())
}
