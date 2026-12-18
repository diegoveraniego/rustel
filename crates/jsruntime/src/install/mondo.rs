/*
mondo.rs - Native Mondo notation frontend (`mondo`, `mondolang`, and `mondi`)
Evaluator semantics follow Strudel packages/mondough/mondough.mjs.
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
use rustel_core::{Pattern, Value};
use rustel_transpiler::{MAX_MONDO_SOURCE_BYTES, MondoExpr, parse_mondo};

use super::native_surface::plugin_from_words;
use super::*;

const MAX_MONDO_EVAL_DEPTH: usize = 128;
const MAX_MONDO_RANGE_ITEMS: usize = 1024;

const UNREIFIED: &[&str] = &[
    "!", "extend", "@", "expand", "square", "angle", "all", "setcpm", "setcps", "vst", "vsti",
];

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "mondo",
        synonyms: &[],
        summary: "Evaluates a Mondo Lisp/mini-hybrid pattern expression.",
        description: "Parses and evaluates Mondo notation with `[]` (`square`), `<>` (`angle`), `{}` (`curly`), `,`/`$` (`stack`), `|` (`or`), infix operators (`*`, `/`, `:`, `!`, `@`, `%`, `?`, `+`, `-`, `..`, `&`), `#` pipes, leading `#` lambdas, and Lisp forms (`fn`, `let`, `def`, `match`, `if`). Use as a tagged template ``mondo`...` `` or function call `mondo('...')`.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo notation expression",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &[
            "mondo`s [bd sd] # fast 2`",
            "mondo`note [c3 e3 g3] # s sawtooth # gain 0.3`",
        ],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "mondolang",
        synonyms: &[],
        summary: "Evaluates a Mondo notation expression.",
        description: "Alias for `mondo` matching Strudel's `mondolang` export.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo notation expression",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &["mondolang`s [bd hh*2]`"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    rustel_core::reference::ReferenceEntry {
        name: "mondi",
        synonyms: &[],
        summary: "Evaluates a Mondo sequence wrapped in implicit square brackets.",
        description: "Shorthand for ``mondo`[...]` `` that treats its input as a `square` sequence, matching Strudel's `mondi` export.",
        params: &[
            rustel_core::reference::ReferenceParam {
                name: "code",
                r#type: "string",
                description: "Mondo sequence body without outer brackets",
            },
            rustel_core::reference::ReferenceParam {
                name: "offset",
                r#type: "number",
                description: "optional source offset for editor highlighting",
            },
        ],
        examples: &["s(mondi`bd sd hh*2`)"],
        tags: &["notation", "core"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

/// Native Mondo closure (`fn` / leading `#` lambda) with QuickJS-traced scope.
#[derive(Trace, JsLifetime)]
struct MondoClosure<'js> {
    #[qjs(skip_trace)]
    params: Arc<[String]>,
    #[qjs(skip_trace)]
    body: Arc<[MondoExpr]>,
    env: rquickjs::Object<'js>,
}

impl_callable_js_class!(MondoClosure<'js>, "MondoClosure", |this, params| {
    let ctx = params.ctx();
    let (param_names, body, env) = {
        let current = this.borrow();
        (
            Arc::clone(&current.params),
            Arc::clone(&current.body),
            current.env.clone(),
        )
    };
    let child_env = clone_scope(ctx, &env)?;
    for (idx, name) in param_names.iter().enumerate() {
        let value = params
            .arg(idx)
            .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
        child_env.set(name.as_str(), value)?;
    }
    eval_body(ctx, &body, &child_env, 0)
});

/// Applies captured arguments to each function yielded by a pattern of functions.
#[derive(Trace, JsLifetime)]
struct MondoCallMapper<'js> {
    args: Vec<rquickjs::Value<'js>>,
}

impl_callable_js_class!(MondoCallMapper<'js>, "MondoCallMapper", |this, params| {
    let ctx = params.ctx();
    let fn_val = params
        .arg(0)
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let Some(func) = fn_val.as_function().cloned() else {
        let text = rquickjs::Coerced::<String>::from_js(ctx, fn_val)
            .map(|c| c.0)
            .unwrap_or_default();
        return Err(throw_type_error(
            ctx,
            &format!("mondo: expected function, got {text}"),
        ));
    };
    let captured = this.borrow().args.clone();
    let mut call_args = Args::new(ctx.clone(), captured.len());
    call_args.push_args(captured)?;
    call_args.apply(&func)
});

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

fn reify_js<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let reify: Function = ctx.globals().get("reify")?;
    reify.call((value,))
}

fn reify_native<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
) -> rquickjs::Result<(Pattern, Sidecar<'js>)> {
    let wrapped = reify_js(ctx, value)?;
    unwrap_pattern(&wrapped)
        .ok_or_else(|| throw_type_error(ctx, "mondo: reify() did not return a pattern"))
}

fn with_span<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    loc: Option<(usize, usize)>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let Some((start, end)) = loc else {
        return Ok(value);
    };
    if let Some((pattern, sidecar)) = unwrap_pattern(&value) {
        let located = pattern.with_added_context(vec![(start, end)]);
        return Ok(derive_wrapper(ctx.clone(), located, &[sidecar])?.into_value());
    }
    Ok(value)
}

fn mondo_tail<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let friend = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let pat = args
        .0
        .get(1)
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let (friend_pat, friend_sidecar) = reify_native(&ctx, friend)?;
    let (pat_pat, pat_sidecar) = reify_native(&ctx, pat)?;
    let combined = pat_pat.app_left_collect(friend_pat);
    Ok(derive_wrapper(ctx, combined, &[pat_sidecar, friend_sidecar])?.into_value())
}

fn pattern_value(pattern: Pattern) -> Value {
    Value::Pattern(Box::new(rustel_core::value::PatternValue::new(0, pattern)))
}

fn mondo_range<'js>(
    ctx: Ctx<'js>,
    args: Rest<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let max_val = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let min_val = args
        .0
        .get(1)
        .cloned()
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    let (max_pat, max_sidecar) = reify_native(&ctx, max_val)?;
    let (min_pat, min_sidecar) = reify_native(&ctx, min_val)?;

    let min_first = min_pat.query_arc(Fraction::ZERO, Fraction::ONE);
    let max_first = max_pat.query_arc(Fraction::ZERO, Fraction::ONE);
    for (haps, label) in [(&min_first, "start"), (&max_first, "stop")] {
        for hap in haps {
            if !hap.value.as_f64().is_some_and(f64::is_finite) {
                return Err(throw_type_error(
                    &ctx,
                    &format!("mondo: range {label} must be a finite number"),
                ));
            }
        }
    }
    if let (Some(a), Some(b)) = (
        min_first.first().and_then(|h| h.value.as_f64()),
        max_first.first().and_then(|h| h.value.as_f64()),
    ) {
        let len = ((b - a).abs().floor() as usize).saturating_add(1);
        if len > MAX_MONDO_RANGE_ITEMS {
            return Err(rquickjs::Exception::throw_range(
                &ctx,
                "mondo: range exceeds 1024 items",
            ));
        }
    }

    let pattern = min_pat
        .fmap(move |a| {
            let a_num = a.as_f64();
            let inner = max_pat
                .fmap(move |b| {
                    let (Some(start), Some(stop)) = (a_num, b.as_f64()) else {
                        return pattern_value(rustel_core::silence());
                    };
                    if !start.is_finite() || !stop.is_finite() {
                        return pattern_value(rustel_core::silence());
                    }
                    let len = ((stop - start).abs().floor() as usize).saturating_add(1);
                    if len > MAX_MONDO_RANGE_ITEMS {
                        return pattern_value(rustel_core::silence());
                    }
                    let dir = if start <= stop { 1.0 } else { -1.0 };
                    let items = (0..len)
                        .map(|i| rustel_core::pure(Value::F64(start + (i as f64) * dir)))
                        .collect();
                    pattern_value(rustel_core::fastcat(items))
                })
                .mix_join();
            pattern_value(inner)
        })
        .squeeze_join();
    Ok(derive_wrapper(ctx, pattern, &[min_sidecar, max_sidecar])?.into_value())
}

fn call_global_variadic<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    items: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let func: Function = ctx.globals().get(name)?;
    let mut args = Args::new(ctx.clone(), items.len());
    args.push_args(items)?;
    args.apply(&func)
}

fn mondo_lib_lookup<'js>(
    ctx: &Ctx<'js>,
    name: &str,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let globals = ctx.globals();
    let value: rquickjs::Value = match name {
        "nope" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                Ok::<_, rquickjs::Error>(
                    args.0
                        .last()
                        .cloned()
                        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx)),
                )
            },
        )?
        .into_value(),
        "-" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: rquickjs::Value<'js>, b: rquickjs::Value<'js>| {
                let pat = reify_js(&ctx, b)?
                    .into_object()
                    .ok_or_else(|| throw_type_error(&ctx, "mondo: '-' expects a pattern"))?;
                let early: Function = pat.get("early")?;
                early.call::<_, rquickjs::Value>((This(pat), a))
            },
        )?
        .into_value(),
        "+" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: rquickjs::Value<'js>, b: rquickjs::Value<'js>| {
                let pat = reify_js(&ctx, b)?
                    .into_object()
                    .ok_or_else(|| throw_type_error(&ctx, "mondo: '+' expects a pattern"))?;
                let late: Function = pat.get("late")?;
                late.call::<_, rquickjs::Value>((This(pat), a))
            },
        )?
        .into_value(),
        "_" | "~" => globals.get("silence")?,
        "curly" => globals.get("stepcat")?,
        "square" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                let cat = call_global_variadic(&ctx, "stepcat", args.0)?
                    .into_object()
                    .ok_or_else(|| {
                        throw_type_error(&ctx, "mondo: stepcat did not return a pattern")
                    })?;
                let set_steps: Function = cat.get("setSteps")?;
                set_steps.call::<_, rquickjs::Value>((This(cat), 1))
            },
        )?
        .into_value(),
        "angle" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                let cat = call_global_variadic(&ctx, "stepcat", args.0)?
                    .into_object()
                    .ok_or_else(|| {
                        throw_type_error(&ctx, "mondo: stepcat did not return a pattern")
                    })?;
                let pace: Function = cat.get("pace")?;
                pace.call::<_, rquickjs::Value>((This(cat), 1))
            },
        )?
        .into_value(),
        "*" => globals.get("fast")?,
        "/" => globals.get("slow")?,
        "!" => globals.get("replicate")?,
        "@" => globals.get("expand")?,
        "%" => globals.get("pace")?,
        "?" => globals.get("degradeBy")?,
        "&" => globals.get("bjork")?,
        ":" => Function::new(ctx.clone(), mondo_tail)?.into_value(),
        ".." => Function::new(ctx.clone(), mondo_range)?.into_value(),
        "def" => Function::new(ctx.clone(), |ctx: Ctx<'js>| {
            ctx.globals().get::<_, rquickjs::Value>("silence")
        })?
        .into_value(),
        "or" => Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                call_global_variadic(&ctx, "chooseIn", args.0)
            },
        )?
        .into_value(),
        // A plugin takes its name when the score is built, so `vst` and
        // `vsti` are called there, not once per note. The name comes first,
        // then a key and a value for each parameter, as Strudel's object
        // holds them: `vst ott depth 0.6`. A pipe adds the pattern last, so
        // `s bd # vst ott depth 0.6` is `(vst ott depth 0.6 (s bd))`, an
        // even count, and `vsti dexed` on its own starts a pattern.
        "vst" | "vsti" => {
            let call: &'static str = if name == "vst" { "vst" } else { "vsti" };
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                    mondo_plugin(&ctx, call, args.0)
                },
            )?
            .into_value()
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

/// What a name outside the score's own bindings means: one of Mondo's own
/// words, else a function `register()` published, else a global, else
/// undefined.
fn global_binding<'js>(ctx: &Ctx<'js>, name: &str) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(found) = mondo_lib_lookup(ctx, name)? {
        return Ok(found);
    }
    let registered = crate::surface::registered_function(ctx, name)?;
    if !registered.is_undefined() {
        return Ok(registered);
    }
    ctx.globals().get(name)
}

fn eval_symbol<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    loc: Option<(usize, usize)>,
    scope: &rquickjs::Object<'js>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if scope.contains_key(name)? {
        let local: rquickjs::Value = scope.get(name)?;
        if !local.is_undefined() {
            return reify_js(ctx, local);
        }
    }
    let variable = global_binding(ctx, name)?;
    let pat = if !variable.is_undefined() {
        if UNREIFIED.contains(&name) {
            return Ok(variable);
        }
        reify_js(ctx, variable)?
    } else {
        reify_js(
            ctx,
            rquickjs::String::from_str(ctx.clone(), name)?.into_value(),
        )?
    };
    with_span(ctx, pat, loc)
}

/// A name no function holds, called as a method of the pattern a pipe adds
/// last. Switch Angel's `sc` is only a method, so `n [0 2 4] # sc` is
/// `n("0 2 4").sc()`.
fn call_method<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    scope: &rquickjs::Object<'js>,
    args: &[rquickjs::Value<'js>],
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let Some((receiver, rest)) = args.split_last() else {
        return Ok(None);
    };
    if scope.contains_key(name)? || !global_binding(ctx, name)?.is_undefined() {
        return Ok(None);
    }
    let Some(receiver) = receiver
        .as_object()
        .filter(|_| unwrap_pattern(receiver).is_some())
    else {
        return Ok(None);
    };
    let Some(method) = receiver.get::<_, rquickjs::Value>(name)?.into_function() else {
        return Ok(None);
    };
    let mut call = Args::new(ctx.clone(), rest.len());
    call.this(receiver.clone())?;
    call.push_args(rest.iter().cloned())?;
    call.apply(&method).map(Some)
}

fn eval_call<'js>(
    ctx: &Ctx<'js>,
    callee: rquickjs::Value<'js>,
    args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if let Some(func) = callee.as_function().cloned() {
        let mut call_args = Args::new(ctx.clone(), args.len());
        call_args.push_args(args)?;
        return call_args.apply(&func);
    }
    let Some(obj) = callee.as_object().cloned() else {
        return Err(throw_type_error(
            ctx,
            "mondo: expected function or pattern of functions",
        ));
    };
    let first_cycle_val: rquickjs::Value = obj.get("firstCycle")?;
    let Some(first_cycle_fn) = first_cycle_val.into_function() else {
        return Err(throw_type_error(
            ctx,
            "mondo: expected function or pattern of functions",
        ));
    };
    let first_list: rquickjs::Array = first_cycle_fn.call((This(obj.clone()), true))?;
    let first_hap: rquickjs::Value = first_list.get(0)?;
    let first_val: rquickjs::Value = first_hap
        .as_object()
        .map(|h| h.get("value"))
        .transpose()?
        .unwrap_or_else(|| rquickjs::Value::new_undefined(ctx.clone()));
    if !first_val.is_function() {
        let text = rquickjs::Coerced::<String>::from_js(ctx, first_val)
            .map(|c| c.0)
            .unwrap_or_default();
        return Err(throw_type_error(
            ctx,
            &format!("mondo: expected function, got {text}"),
        ));
    }
    let mapper = rquickjs::Class::instance(ctx.clone(), MondoCallMapper { args })?.into_value();
    let fmap: Function = obj.get("fmap")?;
    let mapped: rquickjs::Object = fmap.call((This(obj), mapper))?;
    let inner_join: Function = mapped.get("innerJoin")?;
    inner_join.call((This(mapped),))
}

fn eval_body<'js>(
    ctx: &Ctx<'js>,
    body: &[MondoExpr],
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let mut last = rquickjs::Value::new_undefined(ctx.clone());
    for expr in body {
        last = eval_expr(ctx, expr, scope, depth)?;
    }
    Ok(last)
}

fn is_truthy<'js>(ctx: &Ctx<'js>, value: &rquickjs::Value<'js>) -> rquickjs::Result<bool> {
    Ok(rquickjs::Coerced::<bool>::from_js(ctx, value.clone())?.0)
}

fn eval_expr<'js>(
    ctx: &Ctx<'js>,
    expr: &MondoExpr,
    scope: &rquickjs::Object<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if depth >= MAX_MONDO_EVAL_DEPTH {
        return Err(rquickjs::Exception::throw_range(
            ctx,
            "mondo: evaluation depth exceeded",
        ));
    }
    let next = depth + 1;
    match expr {
        MondoExpr::Silence => ctx.globals().get("silence"),
        MondoExpr::Number { value, loc } => {
            let pat = reify_js(ctx, rquickjs::Value::new_float(ctx.clone(), *value))?;
            with_span(ctx, pat, *loc)
        }
        MondoExpr::String { value, loc } => {
            let js_str = rquickjs::String::from_str(ctx.clone(), value)?.into_value();
            let pat = reify_js(ctx, js_str)?;
            with_span(ctx, pat, *loc)
        }
        MondoExpr::Symbol { name, loc } => eval_symbol(ctx, name, *loc, scope),
        MondoExpr::Call { callee, args } => {
            let func = eval_expr(ctx, callee, scope, next)?;
            let mut eval_args = Vec::with_capacity(args.len());
            for (index, arg) in args.iter().enumerate() {
                let arg = match plugin_name_word(callee, index, args.len(), arg, scope)? {
                    Some(word) => word,
                    None => eval_expr(ctx, arg, scope, next)?,
                };
                eval_args.push(arg);
            }
            if !func.is_function()
                && let MondoExpr::Symbol { name, .. } = callee.as_ref()
                && let Some(called) = call_method(ctx, name, scope, &eval_args)?
            {
                return Ok(called);
            }
            eval_call(ctx, func, eval_args)
        }
        MondoExpr::Fn { params, body } => Ok(rquickjs::Class::instance(
            ctx.clone(),
            MondoClosure {
                params: Arc::from(params.as_slice()),
                body: Arc::from(body.as_slice()),
                env: scope.clone(),
            },
        )?
        .into_value()),
        MondoExpr::Let { bindings, body } => {
            let child_scope = clone_scope(ctx, scope)?;
            for (name, value_expr) in bindings {
                let value = eval_expr(ctx, value_expr, scope, next)?;
                child_scope.set(name.as_str(), value)?;
            }
            eval_body(ctx, body, &child_scope, next)
        }
        MondoExpr::Def { name, value } => {
            let bound = eval_expr(ctx, value, scope, next)?;
            scope.set(name.as_str(), bound)?;
            ctx.globals().get("silence")
        }
        MondoExpr::Match { clauses } => {
            for (pred, branch) in clauses {
                match pred {
                    None => return eval_expr(ctx, branch, scope, next),
                    Some(cond) => {
                        let tested = eval_expr(ctx, cond, scope, next)?;
                        if is_truthy(ctx, &tested)? {
                            return eval_expr(ctx, branch, scope, next);
                        }
                    }
                }
            }
            Ok(rquickjs::Value::new_undefined(ctx.clone()))
        }
        MondoExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let tested = eval_expr(ctx, cond, scope, next)?;
            if is_truthy(ctx, &tested)? {
                eval_expr(ctx, then_branch, scope, next)
            } else {
                eval_expr(ctx, else_branch, scope, next)
            }
        }
    }
}

/// `vst` or `vsti` from Mondo: `args` holds the name, a key and a value for
/// each parameter, and, when piped, the pattern last.
fn mondo_plugin<'js>(
    ctx: &Ctx<'js>,
    call: &'static str,
    mut args: Vec<rquickjs::Value<'js>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    // An even count: the name is out, and a piped control pattern sits last.
    // Only pop when the trailing argument is actually a control pattern so a
    // stray trailing key (`vst ott depth`) or scalar pattern is not misread as
    // a piped receiver.
    let pattern = if args.len().is_multiple_of(2)
        && match args.last() {
            Some(last) => holds_controls(last)?,
            None => false,
        } {
        args.pop()
    } else {
        None
    };
    // A pipe whose last key has no value makes the count odd, as a call
    // on its own: the pattern then stands where that value would, and a
    // pattern of controls is never the value of a parameter.
    if pattern.is_none()
        && args.len() > 1
        && let Some(last) = args.last()
        && holds_controls(last)?
    {
        return Err(throw_type_error(
            ctx,
            &format!("mondo: each parameter of {call} needs a value"),
        ));
    }
    let onto = pattern
        .map(|pattern| reify_native(ctx, pattern))
        .transpose()?;
    Ok(plugin_from_words(ctx.clone(), call, "mondo", args, onto)?.into_value())
}

/// Whether `value` is a pattern whose first note is a set of controls, as
/// `s bd` makes, rather than a number or a text.
pub(super) fn holds_controls(value: &rquickjs::Value<'_>) -> rquickjs::Result<bool> {
    if unwrap_pattern(value).is_none() {
        return Ok(false);
    }
    let Some(pattern) = value.as_object() else {
        return Ok(false);
    };
    let Some(first_cycle) = pattern
        .get::<_, rquickjs::Value>("firstCycle")?
        .into_function()
    else {
        return Ok(false);
    };
    let haps: rquickjs::Array = first_cycle.call((This(pattern.clone()), true))?;
    let first: rquickjs::Value = haps.get(0)?;
    let Some(hap) = first.as_object() else {
        return Ok(false);
    };
    let note: rquickjs::Value = hap.get("value")?;
    Ok(note.is_object() && !note.is_array() && !note.is_function() && !note.is_string())
}

/// A bare word naming a plugin or one of its parameters, as `delay` in
/// `vst delay` or `room` in `vst verb room 0.5`: it is text, though Strudel
/// has a function of the same name, unless a local `let` or `fn` variable
/// holds it. The name is the first argument, and the keys the odd ones up
/// to the pattern a pipe adds last.
fn plugin_name_word<'js>(
    callee: &MondoExpr,
    index: usize,
    count: usize,
    arg: &MondoExpr,
    scope: &rquickjs::Object<'js>,
) -> rquickjs::Result<Option<rquickjs::Value<'js>>> {
    let (MondoExpr::Symbol { name: call, .. }, MondoExpr::Symbol { name, loc }) = (callee, arg)
    else {
        return Ok(None);
    };
    let words = if count.is_multiple_of(2) {
        count - 1
    } else {
        count
    };
    let word = index == 0 || (index % 2 == 1 && index < words);
    if !word || !matches!(call.as_str(), "vst" | "vsti") || scope.contains_key(name.as_str())? {
        return Ok(None);
    }
    let ctx = scope.ctx();
    let text = rquickjs::String::from_str(ctx.clone(), name)?.into_value();
    let pattern = reify_js(ctx, text)?;
    with_span(ctx, pattern, *loc).map(Some)
}

fn run_mondo<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    wrap_square: bool,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let (source, offset) =
        super::extract_tagged_source_and_offset(ctx, args, "mondo", MAX_MONDO_SOURCE_BYTES)?;
    let root = parse_mondo(&source, offset, wrap_square)
        .map_err(|error| rquickjs::Exception::throw_syntax(ctx, &error.message))?;
    let scope = new_scope(ctx)?;
    eval_expr(ctx, &root, &scope, 0)
}

pub(super) fn install<'js>(ctx: &Ctx<'js>, globals: &rquickjs::Object<'js>) -> Result<(), String> {
    for (name, wrap_square) in [("mondo", false), ("mondolang", false), ("mondi", true)] {
        let func = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<rquickjs::Value<'js>>| {
                run_mondo(&ctx, &args.0, wrap_square)
            },
        )
        .map_err(|error| error.to_string())?;
        configure_function(&func, name, 1, false).map_err(|error| error.to_string())?;
        globals.set(name, func).map_err(|error| error.to_string())?;
    }
    Ok(())
}
