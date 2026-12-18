//! Compatibility checks for the Strudel web page, and Rustel-dialect detection.
//!
//! A single catalog defines which callable names and built-in sounds exist
//! only in Rustel (shipped extensions, native plugins/engines, hardware I/O,
//! multi-operator FM matrix, and Rustel-only synth voices). Both strict
//! web-Strudel linting and Studio's dialect / reference indicators read from
//! this same source of truth so they never drift apart.

use std::collections::HashSet;
use std::sync::OnceLock;

use rustel_transpiler::{Language, TranspileOptions, transpile};

use super::catalog::{JAVASCRIPT_GLOBALS, JAVASCRIPT_METHODS};
use super::{
    Diagnostic, Level, MAX_DIAGNOSTICS, callee_after, callee_before, clamp_boundary, is_plain_atom,
    literal_role, mini_words_of, next_boundary, scan, string_literals, template_tag_before,
};

/// Native host, engine, I/O, and Studio helper names that exist in Rustel
/// rather than on the upstream Strudel web page.
const RUSTEL_ONLY_HOST_NAMES: &[&str] = &[
    // Native VST3 plugins
    "vst",
    "vsti",
    // Native Csound integration (unavailable on the Strudel web page)
    "loadCSound",
    "loadCsound",
    "loadcsound",
    "loadOrc",
    "csound",
    "csoundm",
    // Native SuperCollider integration
    "supercollider",
    "scd",
    "loadSuperCollider",
    "scsynth",
    // Native broker and controller I/O. The Strudel web page that shared
    // sessions use loads `@strudel/serial`, so `serial` is not on this list.
    "mqtt",
    "gamepad",
    "websocket",
    // Native voice brickwall limiter
    "limit",
    "limitchar",
    // Studio-only UI helpers
    "theme",
    "fontFamily",
];

/// Built-in sound names that exist in Rustel's native voice engine but not
/// on the upstream Strudel web page.
const RUSTEL_ONLY_SOUNDS: &[&str] = &[
    // Native blue noise generator
    "blue", // Native audio input channel
    "in",
];

/// Standard web-Strudel names that must never be classified as Rustel-only
/// even if a catalog entry shares metadata with native docs.
const WEB_STRUDEL_CORE_EXEMPT: &[&str] = &["register", "note", "s", "sound", "scale"];

fn rustel_only_name_set() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = HashSet::new();

        for &name in RUSTEL_ONLY_HOST_NAMES {
            names.insert(name.to_owned());
        }

        // Shipped extensions (both `origin == "rustel"` and credited community
        // extensions such as Switch Angel) are not part of web Strudel.
        #[cfg(feature = "extensions")]
        {
            for entry in rustel_ext::reference_entries() {
                names.insert(entry.name.to_owned());
                for &synonym in entry.synonyms {
                    names.insert(synonym.to_owned());
                }
            }
            for callable in rustel_ext::pattern_callables() {
                for &name in callable.names {
                    names.insert(name.to_owned());
                }
            }
            for callable in rustel_ext::value_callables() {
                for &name in callable.names {
                    names.insert(name.to_owned());
                }
            }
            let registry = rustel_ext::default_registry();
            for name in registry.names() {
                if registry
                    .get(name)
                    .is_some_and(|entry| entry.declared_in.is_extension())
                {
                    names.insert(name.to_owned());
                }
            }
        }

        // Multi-operator FM matrix controls (`fm_matrix` and operators 2..=8).
        for row in rustel_core::controls_generated::CONTROLS {
            let is_fm_matrix = row.reference.tags.contains(&"fm_matrix");
            let is_multi_op_fm = row.reference.tags.contains(&"fm")
                && row
                    .reference
                    .name
                    .ends_with(|c: char| ('2'..='8').contains(&c));
            if is_fm_matrix || is_multi_op_fm {
                for &name in row.names.iter().chain(row.aliases.iter()) {
                    names.insert(name.to_owned());
                }
                names.insert(row.reference.name.to_owned());
                for &synonym in row.reference.synonyms {
                    names.insert(synonym.to_owned());
                }
            }
        }

        for &exempt in WEB_STRUDEL_CORE_EXEMPT {
            names.remove(exempt);
        }

        names
    })
}

/// Whether `name` is a Rustel-only function, control, or extension unavailable
/// on the standard Strudel web page.
pub fn is_rustel_only_name(name: &str) -> bool {
    rustel_only_name_set().contains(name)
}

/// Whether `sound` is a Rustel-only built-in sound unavailable on the
/// standard Strudel web page.
pub fn is_rustel_only_sound(sound: &str) -> bool {
    RUSTEL_ONLY_SOUNDS.contains(&sound)
}

/// Whether a reference catalog entry is Rustel-only (unavailable on the
/// Strudel web page), checked consistently from the same catalog used by
/// strict linting.
pub fn is_rustel_only_entry(
    name: &str,
    synonyms: &[String],
    origin: &str,
    tags: &[String],
) -> bool {
    if !origin.is_empty() {
        return true;
    }
    if tags.iter().any(|tag| tag == "supercollider") {
        return true;
    }
    if is_rustel_only_name(name) || is_rustel_only_sound(name) {
        return true;
    }
    synonyms
        .iter()
        .any(|synonym| is_rustel_only_name(synonym) || is_rustel_only_sound(synonym))
}

/// Whether a `.strudel` score uses any Rustel-only extension, host function,
/// control, or sound.
///
/// Pure web-Strudel scores — including scores that define and call custom
/// helpers via `register(...)` — return `false`.
pub fn uses_rustel_only_features(source: &str, language: Language) -> bool {
    if language != Language::Strudel {
        return false;
    }
    crate::catch_score_panic(|| !collect_rustel_only_diagnostics(source, &[], None, 1).is_empty())
        .unwrap_or(false)
}

/// Emit strict Strudel web page compatibility diagnostics for a non-Strudel
/// scene language.
pub(super) fn check_non_strudel_language(
    source: &str,
    language: Language,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if language == Language::Strudel || diagnostics.len() >= MAX_DIAGNOSTICS {
        return;
    }
    let from = 0;
    let to = if source.is_empty() {
        0
    } else {
        source
            .find('\n')
            .filter(|&end| end > 0)
            .unwrap_or(source.len())
    };
    diagnostics.push(Diagnostic {
        level: Level::Value,
        message: format!(
            "'.{}' scenes are Rustel-only and unavailable in web Strudel and Flok rooms",
            language.extension()
        ),
        from,
        to,
    });
}

/// Append strict Strudel web page compatibility diagnostics for a Strudel
/// score into `diagnostics`.
pub(super) fn check_strudel_compat(
    source: &str,
    setup_names: &[String],
    output: &rustel_transpiler::TranspileOutput,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let room = MAX_DIAGNOSTICS.saturating_sub(diagnostics.len());
    if room == 0 {
        return;
    }
    let found = collect_rustel_only_diagnostics(source, setup_names, Some(output), room);
    for diag in found {
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
        if !diagnostics
            .iter()
            .any(|existing| existing.from == diag.from && existing.to == diag.to)
        {
            diagnostics.push(diag);
        }
    }
}

fn collect_rustel_only_diagnostics(
    source: &str,
    setup_names: &[String],
    existing_output: Option<&rustel_transpiler::TranspileOutput>,
    limit: usize,
) -> Vec<Diagnostic> {
    if limit == 0 || source.trim().is_empty() {
        return Vec::new();
    }
    let owned_output;
    let output = match existing_output {
        Some(output) => output,
        None => {
            owned_output = transpile(
                source,
                &TranspileOptions {
                    add_return: false,
                    registered_languages: rustel_transpiler::builtin_languages(),
                    ..TranspileOptions::default()
                },
            );
            &owned_output
        }
    };

    let sites = super::catalog::CallSites::new(source);
    let code = &sites.code;
    let mut diagnostics = Vec::new();

    // Names defined locally via `register(...)`, top-level declarations, or setup
    // are user-defined in the score itself rather than Rustel-only builtins.
    let mut local_registered: HashSet<String> = HashSet::new();
    for name in output.registrations.names.iter().chain(setup_names.iter()) {
        local_registered.insert(name.to_owned());
        local_registered.insert(format!("_{name}"));
    }
    let definitions = rustel_transpiler::setup_definitions(source);
    local_registered.extend(definitions.names);

    let in_graph = |at: usize| super::in_kabelsalat_graph(&output.kabelsalat_calls, at);

    // 1. Check Rustel-only sound names inside `s(...)` / `sound(...)` and
    //    non-Strudel tagged templates (`` tidal`...` ``, `` mondo`...` ``).
    for literal in string_literals(source) {
        if diagnostics.len() >= limit {
            return diagnostics;
        }
        let quote_pos = literal.content.start.saturating_sub(1);
        if source.as_bytes().get(quote_pos) == Some(&b'`')
            && let Some(tag) = template_tag_before(code, quote_pos)
            && rustel_transpiler::BUILTIN_LANGUAGES.contains(&tag)
        {
            if let Some(tag_span) = scan::name_before(code, quote_pos) {
                diagnostics.push(Diagnostic {
                    level: Level::Value,
                    message: format!(
                        "'{tag}' notation is Rustel-only and unavailable in web Strudel and Flok rooms"
                    ),
                    from: tag_span.start,
                    to: tag_span.end,
                });
            }
            continue;
        }

        let Some(callee) = literal_role(source, &literal).or_else(|| {
            let quote = *source.as_bytes().get(quote_pos)?;
            (quote == b'\'')
                .then(|| {
                    callee_before(source, quote_pos)
                        .or_else(|| callee_after(source, literal.content.end.saturating_add(1)))
                })
                .flatten()
        }) else {
            continue;
        };

        if !matches!(callee, "s" | "sound") {
            continue;
        }

        let content = &source[literal.content.clone()];
        let Some(words) = mini_words_of(content) else {
            continue;
        };
        for word in words {
            if diagnostics.len() >= limit {
                return diagnostics;
            }
            if !is_plain_atom(&word.text) {
                continue;
            }
            let head = word.text.split(':').next().unwrap_or(&word.text);
            if is_rustel_only_sound(head) {
                let from = clamp_boundary(source, literal.content.start + word.from);
                let to = clamp_boundary(source, literal.content.start + word.to)
                    .max(next_boundary(source, from));
                diagnostics.push(Diagnostic {
                    level: Level::Value,
                    message: format!(
                        "sound '{head}' is Rustel-only and unavailable in web Strudel and Flok rooms"
                    ),
                    from,
                    to,
                });
            }
        }
    }

    // 2. Calls (free and pattern methods) of Rustel-only names.
    let rustel_names = rustel_only_name_set();
    let own = |name: &str| {
        local_registered.contains(name)
            || sites.declared.contains(name)
            || sites.defined.contains(name)
    };
    for call in sites.calls() {
        if diagnostics.len() >= limit {
            return diagnostics;
        }
        let name = call.name;
        if in_graph(call.start)
            || !rustel_names.contains(name)
            || own(name)
            || JAVASCRIPT_GLOBALS.contains(&name)
        {
            continue;
        }
        // A method of JavaScript's, or one called on JavaScript's globals
        // (`Math.min`) or on the score's own objects.
        if call.method
            && (JAVASCRIPT_METHODS.contains(&name)
                || sites.receiver(&call).is_some_and(|(_, receiver)| {
                    JAVASCRIPT_GLOBALS.contains(&receiver)
                        || receiver.starts_with(|c: char| c.is_ascii_uppercase())
                        || sites.declared.contains(receiver)
                }))
        {
            continue;
        }
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message: format!(
                "'{name}' is Rustel-only and unavailable in web Strudel and Flok rooms"
            ),
            from: call.start,
            to: call.end,
        });
    }

    // 3. Also catch non-call free references to Rustel-only globals.
    if diagnostics.len() < limit {
        for (name, span) in rustel_transpiler::unresolved_reads(source) {
            if diagnostics.len() >= limit {
                break;
            }
            if in_graph(span.start)
                || !rustel_names.contains(name.as_str())
                || own(name.as_str())
                || diagnostics
                    .iter()
                    .any(|diag| diag.from == span.start && diag.to == span.end)
            {
                continue;
            }
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message: format!(
                    "'{name}' is Rustel-only and unavailable in web Strudel and Flok rooms"
                ),
                from: span.start,
                to: span.end,
            });
        }
    }

    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint::{LintContext, lint_with};

    fn compat_ctx() -> LintContext {
        LintContext {
            web_strudel_compat: true,
            ..LintContext::default()
        }
    }

    #[test]
    fn pure_web_strudel_passes_compat_lint_and_is_not_rustel_dialect() {
        let source = r#"
setcpm(120/4)
$: note("c3 e3 g3 b3").s("sawtooth").lpf(1200).gain(0.4).delay(0.25).room(0.3)
$: s("bd*4, ~ sd ~ sd, hh*8").bank("RolandTR909").gain(0.7)
"#;
        assert!(!uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
    }

    #[test]
    fn register_and_custom_registered_helpers_remain_pure_strudel() {
        let source = r#"
register('myFilter', (freq, pat) => pat.lpf(freq).lpq(6))
$: note("c2 eb2 g2 bb2").s("sawtooth").myFilter(900)
"#;
        assert!(!is_rustel_only_name("register"));
        assert!(!uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
    }

    #[test]
    fn math_min_and_max_do_not_false_positive() {
        let source = r#"
const level = Math.min(0.8, Math.max(0.1, 0.5))
$: note("c3 e3").s("sine").gain(level)
"#;
        assert!(!uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
    }

    #[test]
    fn flags_rustel_only_host_calls_with_exact_spans() {
        let source = r#"loadCSound("instr 1\nendin")
$: note("c3 e3").csound("1").vsti("Surge XT").limit(-6)"#;
        assert!(uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        let flagged: Vec<&str> = diags.iter().map(|d| &source[d.from..d.to]).collect();
        assert!(
            flagged.contains(&"loadCSound"),
            "expected loadCSound in {diags:?}"
        );
        assert!(flagged.contains(&"csound"), "expected csound in {diags:?}");
        assert!(flagged.contains(&"vsti"), "expected vsti in {diags:?}");
        assert!(flagged.contains(&"limit"), "expected limit in {diags:?}");
        for d in &diags {
            assert_eq!(d.level, Level::Value);
            assert!(
                d.message.contains("Rustel-only"),
                "unexpected message: {}",
                d.message
            );
        }
    }

    #[test]
    fn flags_rustel_only_sounds_blue_and_in() {
        let source = r#"$: s("blue in")"#;
        assert!(uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        let flagged: Vec<&str> = diags.iter().map(|d| &source[d.from..d.to]).collect();
        assert_eq!(flagged, vec!["blue", "in"]);
    }

    #[test]
    #[cfg(feature = "extensions")]
    fn flags_shipped_extensions_from_catalog() {
        let source = r#"$: note("c2 eb2 g2").s("sawtooth").acidenv(0.5)"#;
        assert!(is_rustel_only_name("acidenv"));
        assert!(uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        assert_eq!(diags.len(), 1);
        assert_eq!(&source[diags[0].from..diags[0].to], "acidenv");
    }

    #[test]
    fn flags_non_strudel_languages_in_compat_mode() {
        let diags = lint_with("s \"bd sd\"", Language::Tidal, None, &compat_ctx());
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("'.tidal'"));
        assert!(diags[0].message.contains("Rustel-only"));
    }

    #[test]
    fn flags_tagged_template_notations_in_compat_mode() {
        let source = "$: tidal`bd sd`";
        assert!(uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        assert!(
            diags
                .iter()
                .any(|d| &source[d.from..d.to] == "tidal" && d.message.contains("Rustel-only")),
            "expected tidal tag diagnostic, got {diags:?}"
        );
    }

    #[test]
    fn flags_multi_operator_fm_matrix_controls() {
        let source = r#"$: note("c3").s("sine").fmi20(2).fmh2(1.5)"#;
        assert!(uses_rustel_only_features(source, Language::Strudel));
        let diags = lint_with(source, Language::Strudel, None, &compat_ctx());
        let flagged: Vec<&str> = diags.iter().map(|d| &source[d.from..d.to]).collect();
        assert!(flagged.contains(&"fmi20"));
        assert!(flagged.contains(&"fmh2"));
    }
}
