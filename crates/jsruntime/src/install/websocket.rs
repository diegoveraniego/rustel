/*
websocket.rs - Native `websocket(url)` JSON-to-pattern input
API matches Strudel packages/websocket/websocket.mjs.
Copyright (C) 2026 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

use std::sync::{Arc, RwLock};

use super::*;

const MAX_WEBSOCKET_URL_BYTES: usize = 2048;

pub(super) const REFERENCE_ENTRIES: &[rustel_core::reference::ReferenceEntry] = &[
    rustel_core::reference::ReferenceEntry {
        name: "websocket",
        synonyms: &[],
        summary: "Read the latest JSON message from a WebSocket server as a continuous pattern.",
        description: "Connects to a `ws://` WebSocket server and exposes the most recent parsed JSON message as a continuous signal pattern (or `{}` before a message arrives). Connections are off by default: allow each address in Studio's Settings -> Permissions or pass `--allow-websocket <URL>` on the command line.",
        params: &[rustel_core::reference::ReferenceParam {
            name: "url",
            r#type: "string",
            description: "WebSocket address such as 'ws://127.0.0.1:8080'",
        }],
        examples: &[
            "s(\"sawtooth\").note(\"c3 e3 g3\").lpf(websocket('ws://127.0.0.1:8080').fmap(m => m.cutoff ?? 800))",
        ],
        tags: &["io", "input"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

pub(super) fn install<'js>(
    runtime: &JsRuntime,
    ctx: &Ctx<'js>,
    globals: &rquickjs::Object<'js>,
) -> Result<(), String> {
    let bus_slot = Arc::clone(
        runtime
            .websocket_bus
            .get_or_init(|| Arc::new(RwLock::new(None))),
    );
    let func = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, addr: rquickjs::Value<'js>| -> NativeResult<'js> {
            let effects = host_effect_boundary(&ctx)?;
            let policy = effects.policy.get();
            if !policy.allows(EffectPolicy::WEBSOCKET) {
                return Err(throw_effect_policy(
                    &ctx,
                    &effects.refusal,
                    policy.refusal("websocket() is not allowed outside score evaluation"),
                ));
            }
            let Some(text) = addr.as_string() else {
                return Err(throw_type_error(
                    &ctx,
                    "websocket() expects a ws:// URL string",
                ));
            };
            let url = text.to_string()?;
            let trimmed = url.trim();
            if trimmed.is_empty() {
                return Err(throw_type_error(
                    &ctx,
                    "websocket() expects a non-empty ws:// URL string",
                ));
            }
            if trimmed.len() > MAX_WEBSOCKET_URL_BYTES {
                return Err(rquickjs::Exception::throw_range(
                    &ctx,
                    "websocket() URL exceeds 2048 bytes",
                ));
            }
            if !trimmed
                .as_bytes()
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ws://"))
            {
                return Err(throw_type_error(
                    &ctx,
                    "websocket() supports ws:// URLs only",
                ));
            }
            let bus = bus_slot
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let target = match bus.as_ref() {
                Some(provider) => match provider.request(trimmed) {
                    Ok(canonical) => canonical,
                    Err(message) => return Err(throw_type_error(&ctx, &message)),
                },
                None => trimmed.to_owned(),
            };
            let fallback_slot = Arc::clone(&bus_slot);
            let pattern = rustel_core::signal(move |_, _| {
                if let Some(ref provider) = bus {
                    return provider.latest(&target);
                }
                fallback_slot
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .map_or_else(
                        || rustel_core::Value::Object(rustel_core::OrderedMap::new()),
                        |provider| provider.latest(&target),
                    )
            })
            .mark_volatile();
            derive_wrapper(ctx, pattern, &[])
        },
    )
    .map_err(|error| error.to_string())?;
    configure_function(&func, "websocket", 1, false).map_err(|error| error.to_string())?;
    globals
        .set("websocket", func)
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::JsRuntime;

    #[test]
    fn non_ascii_urls_splitting_byte_five_return_type_error_without_panicking() {
        let rt = JsRuntime::new().expect("js runtime");
        let opts = rustel_transpiler::TranspileOptions::default();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        for src in [r#"websocket("aaaaé")"#, r#"websocket("ééé")"#] {
            let err = rt
                .evaluate_score_with_effects_cancellable(
                    src,
                    &opts,
                    std::time::Duration::from_secs(5),
                    &cancelled,
                )
                .expect_err("non-ws url must fail")
                .to_string();
            assert!(err.contains("ws://"), "unexpected error for {src}: {err}");
            rt.raise_caught_native_panic();
        }
    }
}
