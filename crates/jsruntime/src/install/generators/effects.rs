use super::*;
use rquickjs::function::{Rest, This};
use rustel_core::reference::{ReferenceEntry, ReferenceParam};

/// Reference entries for sample setup calls.
pub(crate) const REFERENCE_ENTRIES: &[ReferenceEntry] = &[
    ReferenceEntry {
        name: "samples",
        synonyms: &[],
        summary: "register sample banks for the score",
        description: "Registers named sample banks. Pass a map of bank names to sample URLs, with an optional base URL for relative paths, or a source string such as 'local:', an allowed HTTP origin, or 'github:user/repo'. Local paths must be under the folder granted with --allow-local-samples. Custom HTTP origins can be allowed with --allow-sample-origin. Imported names take precedence over the built-in banks and General MIDI sounds. Studio's samples reference lists imported banks and fetches source manifests during background checks.",
        params: &[
            ReferenceParam {
                name: "map",
                r#type: "Object | string",
                description: "bank names mapped to sample URLs, or a source string.",
            },
            ReferenceParam {
                name: "base",
                r#type: "string",
                description: "base URL the map's relative paths resolve against.",
            },
        ],
        examples: &[
            "samples({ rhodes: 'https://cdn.freesound.org/previews/132/132051_316502-lq.mp3' })\ns(\"rhodes\")",
        ],
        tags: &["samples", "rustel"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "preload",
        synonyms: &[],
        summary: "fetch and decode sounds before playback",
        description: "Requests sample fetching and decoding before the sounds are played. Accepts space-separated names such as 'bd sd hh:4', an array, or a pattern. Place it with the score's setup calls. Studio's Settings ▸ Samples can preload whole sample sets.",
        params: &[ReferenceParam {
            name: "names",
            r#type: "string | Array | Pattern",
            description: "sample names, optionally with an index such as hh:4.",
        }],
        examples: &["preload(\"bd hh:4\")"],
        tags: &["samples", "rustel"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "aliasBank",
        synonyms: &[],
        summary: "register custom bank aliases for sample lookups",
        description: "Maps one or more drum-machine or sample bank names to shorter aliases. Pass `(bank, alias)`, an object `{ bank: alias }` (with a string or array of alias strings), or a URL/source string pointing to a JSON alias map. URL sources follow the same host access grants as `samples()`. The built-in drum machine aliases remain active alongside custom aliases.",
        params: &[
            ReferenceParam {
                name: "bankOrMap",
                r#type: "string | Object",
                description: "canonical bank name, alias map object, or URL to a JSON alias map.",
            },
            ReferenceParam {
                name: "alias",
                r#type: "string | string[]",
                description: "alias name(s) when passing two arguments.",
            },
        ],
        examples: &[
            "aliasBank('RolandTR909', 'my909')\ns(\"bd sd\").bank(\"my909\")",
            "aliasBank({ RolandTR808: ['808', 'tr8'] })\ns(\"bd hh\").bank(\"tr8\")",
        ],
        tags: &["samples", "rustel"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
    ReferenceEntry {
        name: "getDuration",
        synonyms: &["getDur"],
        summary: "look up a sample's duration in seconds",
        description: "Returns a Promise resolving to the duration in seconds of the named sample (and optional variant index `n`, defaulting to `0`, or colon syntax such as `'bd:2'`). Use with `await` inside score or setup code. Any `samples()` or `aliasBank()` calls earlier in the same evaluation are visible to the lookup.",
        params: &[
            ReferenceParam {
                name: "sound",
                r#type: "string",
                description: "sample name, optionally with `:n` variant suffix.",
            },
            ReferenceParam {
                name: "n",
                r#type: "number",
                description: "optional sample variant index (default 0).",
            },
        ],
        examples: &["const dur = await getDuration('bd')\ns(\"bd\").cps(1 / dur)"],
        tags: &["samples", "rustel"],
        no_autocomplete: false,
        deprecated: false,
        origin: "rustel",
    },
];

const MAX_PRELOAD_VALUES: usize = MAX_PRELOAD_EFFECT_BYTES;
const MAX_PRELOAD_DEPTH: usize = 256;

fn hr_effect<F>(f: F) -> F
where
    F: for<'js> Fn(Ctx<'js>, Rest<rquickjs::Value<'js>>) -> rquickjs::Result<rquickjs::Value<'js>>,
{
    f
}

use crate::js_util::{argument, resolved_undefined as resolved, resolved_with};

fn rejected_with<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Result<rquickjs::Value<'js>> {
    let error_ctor: rquickjs::function::Constructor = ctx.globals().get("Error")?;
    let error: rquickjs::Value = error_ctor.construct((message,))?;
    let promise: rquickjs::Object = ctx.globals().get("Promise")?;
    let reject: Function = promise.get("reject")?;
    reject.call((This(promise), error))
}

fn string_value<'js>(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<String> {
    if let Some(wrapper) = value
        .as_object()
        .and_then(rquickjs::Class::<NativePatternWrapper<'js>>::from_object)
    {
        let haps = wrapper
            .borrow()
            .pattern
            .query_arc(Fraction::ZERO, Fraction::ONE);
        if let Some(text) = haps.first().and_then(|hap| {
            rustel_core::materialize_js_value(&hap.value)
                .as_str()
                .map(str::to_owned)
        }) {
            return Ok(text);
        }
    }
    let string: Function = ctx.globals().get("String")?;
    let value: rquickjs::String = string.call((value,))?;
    value.to_string()
}

/// Convert a JS value that may contain double-quoted mini-notation patterns
/// (e.g. `aliasBank("RolandTR909", "my909")` or `aliasBank({ RolandTR909: "my909" })`)
/// into plain strings / arrays / objects before JSON serialization.
fn unwrap_alias_payload<'js>(
    ctx: &Ctx<'js>,
    value: rquickjs::Value<'js>,
    depth: usize,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if depth > 8 || value.is_null() || value.is_undefined() || value.is_string() {
        return Ok(value);
    }
    if let Some(wrapper) = value
        .as_object()
        .and_then(rquickjs::Class::<NativePatternWrapper<'js>>::from_object)
    {
        let haps = wrapper
            .borrow()
            .pattern
            .query_arc(Fraction::ZERO, Fraction::ONE);
        if haps.len() == 1
            && let Some(text) = rustel_core::materialize_js_value(&haps[0].value)
                .as_str()
                .map(str::to_owned)
        {
            return Ok(rquickjs::String::from_str(ctx.clone(), &text)?.into_value());
        }
        let parts: Vec<String> = haps
            .iter()
            .filter_map(|hap| {
                rustel_core::materialize_js_value(&hap.value)
                    .as_str()
                    .map(str::to_owned)
            })
            .collect();
        if !parts.is_empty() {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (idx, item) in parts.into_iter().enumerate() {
                array.set(idx, item)?;
            }
            return Ok(array.into_value());
        }
        return Ok(value);
    }
    if is_array(ctx, &value)? {
        let src = value.as_array().expect("checked array");
        let out = rquickjs::Array::new(ctx.clone())?;
        for (idx, item) in src.iter::<rquickjs::Value>().enumerate() {
            out.set(idx, unwrap_alias_payload(ctx, item?, depth + 1)?)?;
        }
        return Ok(out.into_value());
    }
    if let Some(obj) = value.as_object() {
        let out = rquickjs::Object::new(ctx.clone())?;
        for entry in obj.props::<String, rquickjs::Value>() {
            let (k, v) = entry?;
            out.set(k.as_str(), unwrap_alias_payload(ctx, v, depth + 1)?)?;
        }
        return Ok(out.into_value());
    }
    Ok(value)
}

fn stage_samples<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    policy: &Cell<EffectPolicy>,
    transaction: &RefCell<EffectTransaction>,
    refusal: &RefCell<Option<String>>,
) -> rquickjs::Result<()> {
    let map = argument(ctx, args, 0);
    let map = if map.is_undefined() {
        rquickjs::Value::new_null(ctx.clone())
    } else {
        map
    };
    let json: rquickjs::Object = ctx.globals().get("JSON")?;
    let stringify: Function = json.get("stringify")?;
    let map: rquickjs::String = stringify.call((This(json), map))?;
    let map = map.to_cstring()?;

    let base = argument(ctx, args, 1);
    let base = if base.is_null() || base.is_undefined() {
        None
    } else {
        Some(string_value(ctx, base)?)
    };

    stage_effect(
        ctx,
        policy,
        EffectPolicy::SAMPLES,
        transaction,
        refusal,
        SAMPLES_SCOPE_POLICY,
        move |ctx, effects| {
            let added = map
                .len()
                .saturating_add(base.as_ref().map_or(0, String::len));
            let used = effects.samples.iter().fold(0usize, |used, (map, base)| {
                used.saturating_add(map.len())
                    .saturating_add(base.as_ref().map_or(0, String::len))
            });
            if effects.samples.len() >= MAX_SCORE_SAMPLE_EFFECTS
                || used.saturating_add(added) > MAX_SCORE_SAMPLE_EFFECT_BYTES
            {
                return Err(rquickjs::Exception::throw_range(
                    ctx,
                    "setup/score samples() registrations exceed the host effect limit",
                ));
            }
            effects
                .samples
                .try_reserve(1)
                .map_err(|_| rquickjs::Error::Allocation)?;
            effects.samples.push((map.as_str().to_owned(), base));
            Ok(())
        },
    )
}

struct PreloadCollector {
    pieces: Vec<String>,
    bytes: usize,
    visited: usize,
}

impl PreloadCollector {
    fn new() -> Self {
        Self {
            pieces: Vec::new(),
            bytes: 0,
            visited: 0,
        }
    }

    fn visit(&mut self, ctx: &Ctx<'_>, depth: usize) -> rquickjs::Result<()> {
        if depth > MAX_PRELOAD_DEPTH || self.visited == MAX_PRELOAD_VALUES {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                "preload() arguments exceed the host traversal limit",
            ));
        }
        self.visited += 1;
        Ok(())
    }

    fn push(&mut self, ctx: &Ctx<'_>, value: String) -> rquickjs::Result<()> {
        let added = value.len() + usize::from(!self.pieces.is_empty());
        if self.bytes.saturating_add(added) > MAX_PRELOAD_EFFECT_BYTES {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                "preload() arguments exceed the host effect limit",
            ));
        }
        self.pieces
            .try_reserve(1)
            .map_err(|_| rquickjs::Error::Allocation)?;
        self.bytes += added;
        self.pieces.push(value);
        Ok(())
    }

    fn collect_array<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        value: &rquickjs::Value<'js>,
        depth: usize,
    ) -> rquickjs::Result<()> {
        let object = value
            .as_object()
            .ok_or_else(|| rquickjs::Error::new_from_js("value", "Array"))?;
        let length: usize = object.get("length")?;
        if length > MAX_PRELOAD_VALUES {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                "preload() array exceeds the host traversal limit",
            ));
        }
        if length == 2 {
            let first: rquickjs::Value = object.get(0_u32)?;
            let second: rquickjs::Value = object.get(1_u32)?;
            if first.is_string() && second.is_number() {
                let first: rquickjs::Value = object.get(0_u32)?;
                let second: rquickjs::Value = object.get(1_u32)?;
                let value = format!(
                    "{}:{}",
                    string_value(ctx, first)?,
                    string_value(ctx, second)?
                );
                return self.push(ctx, value);
            }
        }
        for index in 0..length {
            let index = index as u32;
            if object.contains_key(index)? {
                let item: rquickjs::Value = object.get(index)?;
                self.collect(ctx, item, depth + 1)?;
            }
        }
        Ok(())
    }

    fn collect_query<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        result: rquickjs::Value<'js>,
        depth: usize,
    ) -> rquickjs::Result<()> {
        if !is_array(ctx, &result)? {
            return Err(rquickjs::Error::new_from_js("value", "Array"));
        }
        let array = result
            .as_object()
            .ok_or_else(|| rquickjs::Error::new_from_js("value", "Array"))?;
        let length: usize = array.get("length")?;
        if length > MAX_PRELOAD_VALUES {
            return Err(rquickjs::Exception::throw_range(
                ctx,
                "preload() query result exceeds the host traversal limit",
            ));
        }
        for index in 0..length {
            let index = index as u32;
            if !array.contains_key(index)? {
                continue;
            }
            let hap: rquickjs::Object = array.get(index)?;
            let value: rquickjs::Value = hap.get("value")?;
            self.collect(ctx, value, depth + 1)?;
        }
        Ok(())
    }

    fn collect_object<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        object: &rquickjs::Object<'js>,
        depth: usize,
    ) -> rquickjs::Result<()> {
        let query: rquickjs::Value = object.get("queryArc")?;
        if query.is_function() {
            let result = (|| {
                let query: Function = object.get("queryArc")?;
                let result: rquickjs::Value = query.call((This(object.clone()), 0.0, 1.0))?;
                self.collect_query(ctx, result, depth)
            })();
            if let Err(error) = result
                && matches!(error, rquickjs::Error::Exception)
            {
                let _ = ctx.catch();
            }
            return Ok(());
        }

        let sound: rquickjs::Value = object.get("s")?;
        if sound.is_null() || sound.is_undefined() {
            return Ok(());
        }
        let number: rquickjs::Value = object.get("n")?;
        let sound: rquickjs::Value = object.get("s")?;
        let mut value = string_value(ctx, sound)?;
        if !number.is_null() && !number.is_undefined() {
            let number: rquickjs::Value = object.get("n")?;
            value.push(':');
            value.push_str(&string_value(ctx, number)?);
        }
        self.push(ctx, value)
    }

    fn collect<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        value: rquickjs::Value<'js>,
        depth: usize,
    ) -> rquickjs::Result<()> {
        self.visit(ctx, depth)?;
        if value.is_null() || value.is_undefined() {
            return Ok(());
        }
        if is_array(ctx, &value)? {
            return self.collect_array(ctx, &value, depth);
        }
        if let Some(object) = value.as_object() {
            return self.collect_object(ctx, object, depth);
        }
        self.push(ctx, string_value(ctx, value)?)
    }

    fn finish(self) -> String {
        self.pieces.join(" ")
    }
}

fn stage_preload<'js>(
    ctx: &Ctx<'js>,
    args: Vec<rquickjs::Value<'js>>,
    policy: &Cell<EffectPolicy>,
    transaction: &RefCell<EffectTransaction>,
    refusal: &RefCell<Option<String>>,
) -> rquickjs::Result<()> {
    let outer = rquickjs::Array::new(ctx.clone())?;
    for (index, value) in args.into_iter().enumerate() {
        outer.set(index, value)?;
    }
    let mut collector = PreloadCollector::new();
    collector.collect(ctx, outer.into_value(), 0)?;
    let names = collector.finish();
    if names.trim().is_empty() {
        return Ok(());
    }

    stage_effect(
        ctx,
        policy,
        EffectPolicy::PRELOAD,
        transaction,
        refusal,
        PRELOAD_SCOPE_POLICY,
        move |ctx, effects| {
            let used = effects
                .preload
                .iter()
                .fold(0usize, |used, names| used.saturating_add(names.len()));
            if effects.preload.len() >= MAX_PRELOAD_EFFECTS
                || used.saturating_add(names.len()) > MAX_PRELOAD_EFFECT_BYTES
            {
                return Err(rquickjs::Exception::throw_range(
                    ctx,
                    "preload() registrations exceed the host effect limit",
                ));
            }
            effects
                .preload
                .try_reserve(1)
                .map_err(|_| rquickjs::Error::Allocation)?;
            effects.preload.push(names);
            Ok(())
        },
    )
}

fn stage_alias_bank<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    policy: &Cell<EffectPolicy>,
    transaction: &RefCell<EffectTransaction>,
    refusal: &RefCell<Option<String>>,
) -> rquickjs::Result<()> {
    let payload: rquickjs::Value = match args.len() {
        1 => {
            let first = &args[0];
            if first.is_null() || first.is_undefined() {
                return Err(rquickjs::Exception::throw_type(
                    ctx,
                    "aliasBank expects a bank map, URL string, or (bank, alias) pair",
                ));
            }
            unwrap_alias_payload(ctx, first.clone(), 0)?
        }
        2 => {
            let bank = string_value(ctx, args[0].clone())?;
            let alias = unwrap_alias_payload(ctx, args[1].clone(), 0)?;
            let map = rquickjs::Object::new(ctx.clone())?;
            map.set(bank.as_str(), alias)?;
            map.into_value()
        }
        count => {
            return Err(rquickjs::Exception::throw_type(
                ctx,
                &format!("aliasBank expects 1 or 2 arguments, received {count}"),
            ));
        }
    };
    let json: rquickjs::Object = ctx.globals().get("JSON")?;
    let stringify: Function = json.get("stringify")?;
    let encoded: rquickjs::Value = stringify.call((This(json), payload))?;
    let Some(encoded) = encoded.as_string() else {
        return Err(rquickjs::Exception::throw_type(
            ctx,
            "aliasBank argument cannot be serialized to JSON",
        ));
    };
    let encoded = encoded.clone().to_cstring()?;

    stage_effect(
        ctx,
        policy,
        EffectPolicy::SAMPLES,
        transaction,
        refusal,
        ALIAS_BANK_SCOPE_POLICY,
        move |ctx, effects| {
            let used = effects
                .bank_aliases
                .iter()
                .fold(0usize, |used, item| used.saturating_add(item.len()));
            if effects.bank_aliases.len() >= MAX_SCORE_SAMPLE_EFFECTS
                || used.saturating_add(encoded.len()) > MAX_SCORE_SAMPLE_EFFECT_BYTES
            {
                return Err(rquickjs::Exception::throw_range(
                    ctx,
                    "setup/score aliasBank() registrations exceed the host effect limit",
                ));
            }
            effects
                .bank_aliases
                .try_reserve(1)
                .map_err(|_| rquickjs::Error::Allocation)?;
            effects.bank_aliases.push(encoded.as_str().to_owned());
            Ok(())
        },
    )
}

fn call_get_duration<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    policy: &Cell<EffectPolicy>,
    transaction: &RefCell<EffectTransaction>,
    refusal: &RefCell<Option<String>>,
    lookup: &RefCell<Option<Rc<SampleDurationLookup>>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    if !policy.get().allows(EffectPolicy::SAMPLES) {
        return Err(throw_effect_policy(ctx, refusal, GET_DURATION_SCOPE_POLICY));
    }
    let Some(first) = args.first().filter(|v| !v.is_null() && !v.is_undefined()) else {
        return rejected_with(ctx, "getDuration() requires a sample name");
    };
    let raw_sound = string_value(ctx, first.clone())?;
    let raw_sound = raw_sound.trim();
    if raw_sound.is_empty() {
        return rejected_with(ctx, "getDuration() requires a non-empty sample name");
    }
    let (sound_name, explicit_index) = match args.get(1) {
        Some(value) if !value.is_null() && !value.is_undefined() => {
            let n = value.as_number().unwrap_or(f64::NAN);
            if !n.is_finite() || n < 0.0 {
                return rejected_with(
                    ctx,
                    "getDuration() sample index must be a non-negative number",
                );
            }
            (raw_sound, n.trunc() as usize)
        }
        _ => match raw_sound.rsplit_once(':') {
            Some((name, idx)) if !name.is_empty() && idx.parse::<usize>().is_ok() => {
                (name, idx.parse::<usize>().unwrap_or(0))
            }
            _ => (raw_sound, 0),
        },
    };
    let (staged_samples, staged_aliases) = {
        let tx = transaction.borrow();
        match tx.written() {
            Some(effects) => (effects.samples.clone(), effects.bank_aliases.clone()),
            None => (Vec::new(), Vec::new()),
        }
    };
    let callback = lookup.borrow().clone();
    let Some(callback) = callback else {
        return rejected_with(ctx, "getDuration() requires a sample library host");
    };
    match callback(sound_name, explicit_index, &staged_samples, &staged_aliases) {
        Ok(seconds) => resolved_with(ctx, rquickjs::Value::new_float(ctx.clone(), seconds)),
        Err(message) => rejected_with(ctx, &message),
    }
}

fn call_load_soundfont<'js>(
    ctx: &Ctx<'js>,
    args: &[rquickjs::Value<'js>],
    policy: &Cell<EffectPolicy>,
    refusal: &RefCell<Option<String>>,
    loader: &RefCell<Option<Rc<SoundfontLoader>>>,
) -> rquickjs::Result<rquickjs::Value<'js>> {
    let current = policy.get();
    if !current.allows(EffectPolicy::SOUNDFONT) {
        return Err(throw_effect_policy(
            ctx,
            refusal,
            current.refusal("loadSoundfont() is not allowed outside score or setup evaluation"),
        ));
    }
    let Some(raw) = args.first() else {
        return rejected_with(ctx, "loadSoundfont() expects a soundfont URL or local path");
    };
    let url = if let Some(s) = raw.as_string() {
        s.to_string()?
    } else if let Some((pat, _)) = unwrap_pattern(raw) {
        match pat.as_pure() {
            Some(Value::Str(s)) => s.to_string(),
            _ => {
                return rejected_with(ctx, "loadSoundfont() expects a soundfont URL or local path");
            }
        }
    } else {
        return rejected_with(ctx, "loadSoundfont() expects a soundfont URL or local path");
    };
    let url = url.trim();
    if url.is_empty() {
        return rejected_with(
            ctx,
            "loadSoundfont() expects a non-empty soundfont URL or local path",
        );
    }
    let callback = loader.borrow().clone();
    let Some(callback) = callback else {
        return rejected_with(ctx, "loadSoundfont() requires a sample library host");
    };
    let loaded = match callback(url) {
        Ok(loaded) => loaded,
        Err(message) => return rejected_with(ctx, &message),
    };
    let sf = rquickjs::Object::new(ctx.clone())?;
    sf.set("__rustelSoundfontId", loaded.id)?;
    let presets = rquickjs::Array::new(ctx.clone())?;
    for (idx, preset) in loaded.presets.into_iter().enumerate() {
        let header = rquickjs::Object::new(ctx.clone())?;
        header.set("name", preset.name)?;
        header.set("preset", preset.preset)?;
        header.set("bank", preset.bank)?;
        let entry = rquickjs::Object::new(ctx.clone())?;
        entry.set("header", header)?;
        presets.set(idx, entry)?;
    }
    sf.set("presets", presets)?;
    resolved_with(ctx, sf.into_value())
}

pub(super) fn install<'js>(runtime: &JsRuntime, ctx: &Ctx<'js>) -> Result<(), String> {
    let globals = ctx.globals();
    let bridge = runtime.bridge();
    let samples_transaction = bridge.effect_transaction.clone();
    let samples_policy = bridge.effect_policy.clone();
    let samples_refusal = bridge.effect_policy_refusal.clone();
    let samples = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            stage_samples(
                &ctx,
                &args.0,
                &samples_policy,
                &samples_transaction,
                &samples_refusal,
            )?;
            resolved(&ctx)
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&samples, "", 2, false).map_err(|error| error.to_string())?;
    globals
        .set("samples", samples)
        .map_err(|error| error.to_string())?;

    let alias_transaction = bridge.effect_transaction.clone();
    let alias_policy = bridge.effect_policy.clone();
    let alias_refusal = bridge.effect_policy_refusal.clone();
    let alias_bank = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            stage_alias_bank(
                &ctx,
                &args.0,
                &alias_policy,
                &alias_transaction,
                &alias_refusal,
            )?;
            resolved(&ctx)
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&alias_bank, "", 2, false).map_err(|error| error.to_string())?;
    globals
        .set("aliasBank", alias_bank)
        .map_err(|error| error.to_string())?;

    let dur_transaction = bridge.effect_transaction.clone();
    let dur_policy = bridge.effect_policy.clone();
    let dur_refusal = bridge.effect_policy_refusal.clone();
    let dur_lookup = bridge.sample_duration_lookup.clone();
    let get_duration = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            call_get_duration(
                &ctx,
                &args.0,
                &dur_policy,
                &dur_transaction,
                &dur_refusal,
                &dur_lookup,
            )
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&get_duration, "getDuration", 2, false)
        .map_err(|error| error.to_string())?;
    globals
        .set("getDuration", get_duration.clone())
        .map_err(|error| error.to_string())?;
    globals
        .set("getDur", get_duration)
        .map_err(|error| error.to_string())?;

    let sf_policy = bridge.effect_policy.clone();
    let sf_refusal = bridge.effect_policy_refusal.clone();
    let sf_loader = bridge.soundfont_loader.clone();
    let load_sf = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            call_load_soundfont(&ctx, &args.0, &sf_policy, &sf_refusal, &sf_loader)
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&load_sf, "loadSoundfont", 1, false).map_err(|error| error.to_string())?;
    globals
        .set("loadSoundfont", load_sf)
        .map_err(|error| error.to_string())?;

    let preload_transaction = bridge.effect_transaction.clone();
    let preload_policy = bridge.effect_policy.clone();
    let preload_refusal = bridge.effect_policy_refusal.clone();
    let preload = Function::new(
        ctx.clone(),
        hr_effect(move |ctx, args| {
            stage_preload(
                &ctx,
                args.0,
                &preload_policy,
                &preload_transaction,
                &preload_refusal,
            )?;
            resolved(&ctx)
        }),
    )
    .map_err(|error| error.to_string())?;
    configure_function(&preload, "", 0, false).map_err(|error| error.to_string())?;
    globals
        .set("preload", preload)
        .map_err(|error| error.to_string())?;

    Ok(())
}
