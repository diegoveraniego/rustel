//! Checking a score before it plays.
//!
//! Two levels of mistake end a set. A *syntax* error - a missing bracket, a
//! mini-notation string that does not parse - is refused by the engine, so
//! at least the last good score keeps playing. A *value* error - a sample
//! that does not exist, a scale or chord with a typo, `z1` for a note - is
//! accepted and plays silence, which on stage is worse: nothing says what
//! went wrong. This module finds both before an update, so the studio can
//! refuse the update and a watched set can refuse the save, exactly as they
//! already refuse a syntax error.
//!
//! Everything here is pure Rust and runs the same code the engine runs: the
//! transpiler, the mini-notation parser, `tonaljs::get_scale`, the voicing
//! dictionaries and the sample library's own knowledge of its banks. It
//! never evaluates the score, so it is safe from any thread and has nothing
//! to contend for - with one exception: the set of known function names is
//! built once, lazily, by booting a throwaway [`rustel_jsruntime::JsRuntime`]
//! and reading its globals (a heavier, permanently cached first call). What
//! it cannot know it does not guess: a score that
//! registers its own samples or voicings is checked only for what is still
//! certain.
//!
//! Setup files are checked with the same rules plus their own. What a setup
//! defined is accepted in the scores that follow it, so a helper library is
//! not eight unknown functions. What a setup may not do (set tempo, name a
//! MIDI input, open visuals) is refused in it, in the engine's own words.
//! And a top-level declaration there is a note: it reads like a definition
//! and reaches no score.

use rustel_transpiler::{Language, TranspileOptions, transpile};

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::samples::SampleLibrary;

mod input_channels;
mod room;
pub mod scan;
mod web_strudel;

pub use room::room_plays;
pub use web_strudel::{
    is_rustel_only_entry, is_rustel_only_name, is_rustel_only_sound, uses_rustel_only_features,
};

/// Diagnostics reported per check; a score with more problems than this
/// has one problem, and it is the first one.
const MAX_DIAGNOSTICS: usize = 8;

/// Which kind of mistake a finding is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    /// The score cannot be evaluated at all.
    Syntax,
    /// The score evaluates, and names something that does not exist.
    Value,
    /// Nothing is wrong: the score plays. This is something worth knowing
    /// about it. A note never refuses a score.
    Note,
}

/// One problem, at a byte range of the checked text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub level: Level,
    pub message: String,
    pub from: usize,
    pub to: usize,
}

/// What the checked text is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LintMode {
    /// A score: it plays, and may set tempo, name an input, open visuals.
    #[default]
    Score,
    /// A setup file: it defines things for the scores that follow it.
    Setup,
}

/// What the checker may take for granted beyond a fresh engine.
///
/// The engine's own name list is built from a runtime that has run nothing,
/// so a score calling a helper a prebake defined is an unknown function
/// unless the names come with it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LintContext {
    pub mode: LintMode,
    /// Names the setup that ran before this text defined.
    pub setup_names: Vec<String>,
    /// That setup defined names this could not read.
    pub setup_has_dynamic_names: bool,
    /// That setup defined dynamic global names (`globalThis`/`window`,
    /// computed `register()`, or `import()`).
    pub setup_has_dynamic_globals: bool,
    /// That setup defined dynamic `Pattern.prototype` methods (`Pattern.prototype`,
    /// computed `register()`, or `import()`).
    pub setup_has_dynamic_methods: bool,
    /// Verified channels on the active audio input device. Without a verified
    /// device, native input references still obey the engine's channel limit.
    pub input_channels: Option<usize>,
    /// The MIDI ports this machine last offered, so a score that names one
    /// that is not there can be told before it is evaluated in front of an
    /// audience. `None` is an unprobed machine, which judges nothing.
    pub midi_inputs: Option<Vec<String>>,
    pub midi_outputs: Option<Vec<String>>,
    /// Enforce strict compatibility with the Strudel web page: flag Rustel-only
    /// extensions, host plugins/engines, hardware I/O, and sounds as errors.
    pub web_strudel_compat: bool,
    /// The score is shared with other machines in a collaboration room: refuse
    /// local-only samples (`local:`, Settings packs, set folder, other scenes'
    /// imports) and personal setup helpers that peers do not have.
    pub room: bool,
    /// The bank aliases and voicings the setup registered.
    pub setup_registrations: rustel_transpiler::SoundRegistrations,
}

impl LintContext {
    /// Merge static or runtime-resolved setup definitions into this context.
    pub fn add_setup_definitions(&mut self, definitions: &rustel_transpiler::SetupDefinitions) {
        self.setup_names.extend(definitions.names.iter().cloned());
        self.setup_has_dynamic_globals |= definitions.has_dynamic_globals;
        self.setup_has_dynamic_methods |= definitions.has_dynamic_methods;
        self.setup_has_dynamic_names |= definitions.has_dynamic_names
            || definitions.has_dynamic_globals
            || definitions.has_dynamic_methods;
        self.setup_registrations = self.setup_registrations.and(definitions.registrations);
    }

    /// The context a text creates for itself and for whatever follows it.
    pub fn from_setup_sources<'a>(sources: impl IntoIterator<Item = &'a str>) -> Self {
        let mut context = Self::default();
        for source in sources {
            let definitions = rustel_transpiler::setup_definitions(source);
            context.add_setup_definitions(&definitions);
        }
        context
    }

    /// The context after evaluating setup sources in a session: runtime-defined
    /// names replace static dynamic-name uncertainty.
    pub fn from_evaluated_setup<'a>(
        runtime_names: impl IntoIterator<Item = String>,
        sources: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let mut context = Self::default();
        let mut seen = HashSet::new();
        for name in runtime_names {
            if seen.insert(name.clone()) {
                context.setup_names.push(name);
            }
        }
        for source in sources {
            let definitions = rustel_transpiler::setup_definitions(source);
            context.setup_registrations =
                context.setup_registrations.and(definitions.registrations);
            for name in definitions.names {
                if seen.insert(name.clone()) {
                    context.setup_names.push(name);
                }
            }
        }
        context
    }

    /// The same names, checking a setup file rather than a score.
    pub fn as_setup(mut self) -> Self {
        self.mode = LintMode::Setup;
        self
    }
}

/// Check one score. `library` lets sample and bank names be checked against
/// what the engine can actually play; without it, or while its manifests
/// are still arriving, sound names are not judged.
pub fn lint(source: &str, language: Language, library: Option<&SampleLibrary>) -> Vec<Diagnostic> {
    lint_with(source, language, library, &LintContext::default())
}

/// Report sample imports that the library could not read.
pub fn failed_samples_imports<'a>(
    imports: &'a [crate::sounds::SamplesImport],
    library: &'a SampleLibrary,
) -> impl Iterator<Item = Diagnostic> + 'a {
    imports.iter().filter_map(|import| {
        match library.samples_source_state(import.spec.as_deref()?)? {
            crate::samples::SourceState::Failed(reason) => Some(Diagnostic {
                level: Level::Value,
                message: format!("samples: {reason}"),
                from: import.from,
                to: import.to,
            }),
            _ => None,
        }
    })
}

/// Check one text against what a setup already defined, and - in
/// [`LintMode::Setup`] - against what a setup may not do.
///
/// A lint that panics finds nothing: it runs on every edit, in the studio's
/// interface thread too, and evaluation still judges the score.
pub fn lint_with(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
    context: &LintContext,
) -> Vec<Diagnostic> {
    crate::catch_score_panic(|| lint_with_scan(source, language, library, context))
        .unwrap_or_default()
}

fn lint_with_scan(
    source: &str,
    language: Language,
    library: Option<&SampleLibrary>,
    context: &LintContext,
) -> Vec<Diagnostic> {
    // Setup is JavaScript by definition, whatever the score's language.
    let language = match context.mode {
        LintMode::Score => language,
        LintMode::Setup => Language::Strudel,
    };
    let mut diagnostics = Vec::new();
    // Quiet guidance is appended after all refusal checks, so it cannot
    // consume the diagnostic budget before a real error is encountered.
    let mut notes = Vec::new();
    if language == Language::Mini {
        if context.web_strudel_compat {
            web_strudel::check_non_strudel_language(source, language, &mut diagnostics);
            return diagnostics;
        }
        if let Err(error) = rustel_mini::mini(source) {
            let from = clamp_boundary(source, error.offset);
            diagnostics.push(Diagnostic {
                level: Level::Syntax,
                message: error.to_string(),
                from,
                to: next_boundary(source, from),
            });
        }
        return diagnostics;
    }
    // A Mondo, Tidal, or SuperCollider score has none of the JavaScript forms
    // the checks below read.
    #[cfg(feature = "supercollider")]
    if language == Language::SuperCollider {
        if context.web_strudel_compat {
            web_strudel::check_non_strudel_language(source, language, &mut diagnostics);
            return diagnostics;
        }
        if context.room {
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message: rustel_jsruntime::SHARED_SCORE_POLICY.to_owned(),
                from: 0,
                to: next_boundary(source, 0),
            });
            return diagnostics;
        }
        if let Err(error) = rustel_supercollider::compile(source) {
            let (from, to) = character_at(source, error.offset.unwrap_or(0));
            diagnostics.push(Diagnostic {
                level: Level::Syntax,
                message: error.message,
                from,
                to,
            });
        }
        return diagnostics;
    }
    let parsed = match language {
        Language::Strudel | Language::Mini => None,
        Language::Mondo => Some(
            rustel_transpiler::parse_mondo(source, None, false)
                .map(drop)
                .map_err(|error| (error.message, error.offset)),
        ),
        Language::Tidal => Some(
            rustel_transpiler::parse_tidal(source)
                .map(drop)
                .map_err(|error| (error.message, error.offset)),
        ),
        #[cfg(feature = "supercollider")]
        Language::SuperCollider => None,
    };
    if let Some(parsed) = parsed {
        if context.web_strudel_compat {
            web_strudel::check_non_strudel_language(source, language, &mut diagnostics);
            return diagnostics;
        }
        if let Err((message, offset)) = parsed {
            // Marked where the parser stopped, or the whole score when it
            // does not say.
            let (from, to) =
                offset.map_or((0, source.len()), |offset| character_at(source, offset));
            diagnostics.push(Diagnostic {
                level: Level::Syntax,
                message,
                from,
                to,
            });
        }
        return diagnostics;
    }
    let output = transpile(
        source,
        &TranspileOptions {
            add_return: false,
            registered_languages: rustel_transpiler::builtin_languages(),
            ..TranspileOptions::default()
        },
    );
    // The parser reports an unterminated string at a byte inside it, not at
    // the quote and not at the end, so a mark placed there stays on one
    // letter while the string grows. The scanner below knows the string:
    // the mark runs from the opening quote to where the string stops, and
    // follows the typing.
    let mut open_strings = string_literals(source)
        .into_iter()
        .filter(|literal| literal.open)
        .map(|literal| literal.content);
    for diagnostic in &output.diagnostics {
        let mut from = clamp_boundary(source, diagnostic.offset.unwrap_or(0));
        let mut to = next_boundary(source, from);
        if diagnostic.message.starts_with("Unterminated string")
            && let Some(content) = open_strings.next()
        {
            from = content.start.saturating_sub(1);
            to = content.end.max(next_boundary(source, from));
        }
        diagnostics.push(Diagnostic {
            level: Level::Syntax,
            message: diagnostic.message.clone(),
            from,
            to,
        });
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            return diagnostics;
        }
    }

    // A slider whose numbers cannot be a control is refused here, where the
    // score is checked, rather than silently dropped when the layout is
    // built. Only an all-literal slider is judged: one with an expression in
    // it keeps its runtime semantics and is simply never a native control.
    for widget in &output.widgets {
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            return diagnostics;
        }
        if widget.widget_type != "slider" {
            continue;
        }
        let Some(value) = widget
            .value
            .as_deref()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
        else {
            continue;
        };
        let (Some(min), Some(max)) = (widget.min, widget.max) else {
            continue;
        };
        let fault = if min >= max {
            Some(format!("min {min} is not below max {max}"))
        } else if value < min || value > max {
            Some(format!("value {value} is outside {min} to {max}"))
        } else {
            widget
                .step
                .filter(|step| *step <= 0.0)
                .map(|step| format!("step {step} is not above zero"))
        };
        if let Some(fault) = fault {
            let from = clamp_boundary(source, widget.from);
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message: format!(
                    "this slider cannot be a control: {fault} - the order is \
                     slider(value, min?, max?, step?)"
                ),
                from,
                to: widget.to.max(next_boundary(source, from)),
            });
        }
    }

    // The lint cannot know what the score changes at evaluation time: its
    // voicings, its dictionary choice, and its samples until they arrive.
    // After the library registers a `samples("...")` source, the score is
    // held to the names it brings, like any other. An inline map's keys are
    // the names it brings, read off the text. A map that has not arrived,
    // or one that cannot be read here (a variable, a map still being
    // typed), leaves sound names alone.
    let imports = crate::sounds::samples_imports(source);
    #[cfg_attr(not(feature = "supercollider"), allow(unused_mut))]
    let mut map_names = imports
        .iter()
        .filter_map(|import| import.keys.as_deref())
        .flatten()
        .cloned()
        .collect::<Vec<_>>();
    let code = code_only(source);
    // Collect SynthDef names declared in inline `supercollider\`...\`` or `supercollider("...")`
    // blocks so `.s("acid")` is recognized as a score-defined sound without false unknown-sound errors.
    #[cfg(feature = "supercollider")]
    let sc_arguments = inline_sc_arguments(&code);
    #[cfg(feature = "supercollider")]
    for literal in string_literals(source) {
        if literal.open {
            continue;
        }
        let quote_pos = literal.content.start.saturating_sub(1);
        let is_inline_sc_tag = source.as_bytes().get(quote_pos) == Some(&b'`')
            && matches!(
                template_tag_before(&code, quote_pos),
                Some("supercollider" | "scd" | "loadSuperCollider")
            );
        let is_inline_sc_call = matches!(
            callee_before(source, quote_pos),
            Some("supercollider" | "scd" | "loadSuperCollider")
        ) || initializes_one_of(&code, &literal, &sc_arguments);
        if is_inline_sc_tag || is_inline_sc_call {
            if context.room {
                if diagnostics.len() < MAX_DIAGNOSTICS {
                    let from = clamp_boundary(source, quote_pos);
                    let to = clamp_boundary(source, literal.content.end)
                        .max(next_boundary(source, from));
                    diagnostics.push(Diagnostic {
                        level: Level::Value,
                        message: rustel_jsruntime::SHARED_SCORE_POLICY.to_owned(),
                        from,
                        to,
                    });
                }
                continue;
            }
            let raw_content = &source[literal.content.clone()];
            if raw_content.contains("${") {
                // Template contains JS `${...}` interpolation: scan declared `SynthDef(\name` /
                // `SynthDef("name"` identifiers directly so `.s("name")` still passes linting.
                for name in extract_inline_synthdef_names(raw_content) {
                    if !map_names.contains(&name) {
                        map_names.push(name);
                    }
                }
            } else {
                let unescaped;
                let unescaped_backticks;
                // A tagged template is raw. Any other text is read as the
                // engine reads it, escapes and all.
                let content = if !is_inline_sc_tag {
                    unescaped_backticks = false;
                    unescaped = unescape_js_string(raw_content);
                    unescaped.as_str()
                } else if raw_content.contains("\\`") {
                    unescaped_backticks = true;
                    unescaped = raw_content.replace("\\`", "`");
                    unescaped.as_str()
                } else {
                    unescaped_backticks = false;
                    raw_content
                };
                match rustel_supercollider::compile_inline_synthdefs(content) {
                    Ok(compiled) => {
                        for name in compiled.program_names {
                            if !map_names.contains(&name) {
                                map_names.push(name);
                            }
                        }
                    }
                    Err(err) if is_inline_sc_tag && diagnostics.len() < MAX_DIAGNOSTICS => {
                        let (from, to) = match err.offset {
                            Some(offset) => {
                                let (from, to) = character_at(content, offset);
                                let map_back = |pos: usize| {
                                    if !unescaped_backticks {
                                        return pos;
                                    }
                                    let bytes = raw_content.as_bytes();
                                    let mut raw_i = 0;
                                    let mut out_i = 0;
                                    while raw_i < bytes.len() && out_i < pos {
                                        if bytes[raw_i] == b'\\'
                                            && bytes.get(raw_i + 1) == Some(&b'`')
                                        {
                                            raw_i += 2;
                                        } else {
                                            raw_i += 1;
                                        }
                                        out_i += 1;
                                    }
                                    raw_i
                                };
                                let from =
                                    clamp_boundary(source, literal.content.start + map_back(from));
                                let to =
                                    clamp_boundary(source, literal.content.start + map_back(to))
                                        .max(next_boundary(source, from));
                                (from, to)
                            }
                            None => {
                                let from = clamp_boundary(source, literal.content.start);
                                (
                                    from,
                                    clamp_boundary(source, literal.content.end)
                                        .max(next_boundary(source, from)),
                                )
                            }
                        };
                        diagnostics.push(Diagnostic {
                            level: Level::Syntax,
                            message: err.message,
                            from,
                            to,
                        });
                    }
                    Err(_) => {}
                }
            }
        }
    }
    let registers_samples = imports.iter().any(|import| match &import.spec {
        Some(spec) => {
            !(context.room && crate::samples::is_local_folder_spec(spec))
                && !library.is_some_and(|library| library.knows_samples_source(spec))
        }
        None => import.keys.is_none(),
    });
    if context.room {
        let cap = MAX_DIAGNOSTICS.saturating_sub(diagnostics.len());
        diagnostics.extend(room::local_samples_imports(&imports).take(cap));
    }
    // The names a failed import would have brought are left alone, as under
    // a map still on its way.
    if let Some(library) = library {
        let room = MAX_DIAGNOSTICS.saturating_sub(diagnostics.len());
        diagnostics.extend(failed_samples_imports(&imports, library).take(room));
    }
    ignored_midi_options(source, &mut diagnostics);
    #[cfg(feature = "vst")]
    plugin_key_problems(source, &mut diagnostics);
    #[cfg(feature = "vst")]
    plugin_preset_problems(source, &mut diagnostics);
    let registrations =
        rustel_transpiler::SoundRegistrations::of(source).and(context.setup_registrations);
    let registers_voicings = registrations.voicings;
    let registers_bank_aliases = registrations.bank_aliases;
    let picks_dictionary = source.contains(".dict(") || registrations.dictionary;
    // Sound names are judged only by a library that has its banks; an empty
    // one, or one still fetching manifests, knows too little to say no.
    let sounds = library.filter(|library| library.manifests_pending() == 0 && library.has_banks());

    // Every string the transpiler turned into a pattern - it rewrites them
    // as `m('…', offset)`, offset being the opening quote - is parsed the
    // way the engine will parse it. The transpiler's own per-word locations
    // only exist for strings that parsed, so they cannot be the signal.
    let mini_quotes = mini_string_offsets(&output.output);
    let helpers = helper_arguments(&code, known_names());
    for literal in string_literals(source) {
        if diagnostics.len() >= MAX_DIAGNOSTICS {
            break;
        }
        let quote_pos = literal.content.start.saturating_sub(1);
        if source.as_bytes().get(quote_pos) == Some(&b'`')
            && let Some(tag) = template_tag_before(&code, quote_pos)
            && rustel_transpiler::BUILTIN_LANGUAGES.contains(&tag)
        {
            if !literal.open {
                let content = &source[literal.content.clone()];
                let syntax = match tag {
                    "tidal" => rustel_transpiler::parse_tidal(content)
                        .map(drop)
                        .map_err(|error| (error.message, error.offset)),
                    "mondo" | "mondolang" | "mondi" => {
                        rustel_transpiler::parse_mondo(content, None, tag == "mondi")
                            .map(drop)
                            .map_err(|error| (error.message, error.offset))
                    }
                    _ => Ok(()),
                };
                if let Err((message, offset)) = syntax {
                    let (from, to) = match offset {
                        Some(offset) => {
                            let (from, to) = character_at(content, offset);
                            (literal.content.start + from, literal.content.start + to)
                        }
                        None => {
                            let from = clamp_boundary(source, literal.content.start);
                            (from, literal.content.end.max(next_boundary(source, from)))
                        }
                    };
                    diagnostics.push(Diagnostic {
                        level: Level::Syntax,
                        message,
                        from,
                        to,
                    });
                }
            }
            continue;
        }
        let is_pattern = mini_quotes
            .iter()
            .any(|&quote| quote + 1 == literal.content.start)
            || output
                .mini_locations
                .iter()
                .any(|&(from, _)| from >= literal.content.start && from <= literal.content.end);
        // A single-quoted argument stays a plain JavaScript string rather
        // than `m(...)`, but `s('bd')` still names a sound and
        // `chord('am7')` a chord, so their names are judged too.
        let raw_named_argument = source.as_bytes()[literal.content.start - 1] == b'\''
            && matches!(
                callee_before(source, literal.content.start - 1)
                    .or_else(|| callee_after(source, literal.content.end + 1)),
                Some("s" | "sound" | "chord" | "voicing")
            );
        // A MIDI port is named in a plain single-quoted string, which is
        // never a pattern, so this check has to happen before the pattern
        // gate below or it would never run at all.
        check_midi_port(source, &literal, context, &mut diagnostics);
        if !is_pattern && !raw_named_argument {
            continue;
        }
        let content = &source[literal.content.clone()];
        if let Err(error) = rustel_mini::mini(content) {
            // Underline from the point the parser gave up to the end of the
            // string. An unclosed bracket fails at the very end, where a
            // one-character mark would sit on the closing quote.
            let mut from = clamp_boundary(source, literal.content.start + error.offset);
            if from >= literal.content.end || error.phase != rustel_mini::ErrorPhase::Parse {
                from = literal.content.start;
            }
            let to = literal.content.end.max(next_boundary(source, from));
            diagnostics.push(Diagnostic {
                level: Level::Syntax,
                message: error.to_string(),
                from,
                to,
            });
            continue;
        }
        // A string that parses can still name something that does not
        // exist. For the calls whose words the engine resolves by name, ask
        // the engine's own resolver, so the finding is the error an update
        // would produce.
        // The enclosing call usually owns the words, as in `s("bd sd")`, and a
        // method chained onto the string usually does not: `s("abcde".fast(2))`
        // still names a sound. The exception is a method that reads the words
        // as selectors into its own arguments, where the enclosing call never
        // sees them: `s("<a b>".pick({a: "bd(3,8)"}))` plays `bd`, so `a` is
        // a key and not a sound.
        let chained = callee_after(source, literal.content.end.saturating_add(1));
        let Some(callee) = literal_role(source, &literal) else {
            continue;
        };
        // The words as the engine builds them from the mini-notation: an
        // atom with every `:tail` hung on it, whether written on the atom
        // (`D:major`) or on a group it sits in (`<A1 D2>/4:minor`).
        let Some(words) = mini_words_of(content) else {
            continue;
        };
        if matches!(callee, "s" | "sound") {
            input_channels::check_literal(
                source,
                &literal,
                &words,
                context,
                &mut diagnostics,
                &mut notes,
            );
        }
        // The machines this string plays through: those of the bank that
        // applies to the pattern it builds, never a sibling's in a `stack`
        // and never one on another `$:`.
        let (banks, banked_opaquely) = literal_banks(source, &code, &literal);
        // A statement whose notes another instrument plays names that
        // instrument's sounds, not this engine's: see `plays_elsewhere`. So
        // may a pattern handed to a helper: see `helper_arguments`.
        let elsewhere = plays_elsewhere(&code, &literal)
            || helpers
                .iter()
                .any(|call| call.contains(&literal.content.start));
        let judge = |word: &str| -> Option<(Level, String)> {
            let head = word.split(':').next().unwrap_or(word);
            let numeric = head.parse::<f64>().is_ok();
            let refusal = |message: String| Some((Level::Value, message));
            let found = match callee {
                "scale" if numeric => None,
                // `"<c3 eb3 g3>".scale('C minor')` reads the other way
                // round: the string is the notes and the scale is the
                // argument. Judging its words as scale names reported
                // `c3` as an incomplete scale, which is a complaint about
                // text that is not a scale at all.
                "scale" if chained == Some("scale") => (!numeric
                    && !rustel_core::tonaljs::is_score_note(head))
                .then(|| format!("not a note: \"{head}\"")),
                "scale" => rustel_core::tonaljs::get_scale(word).err(),
                "note" => (!numeric && !rustel_core::tonaljs::is_score_note(head))
                    .then(|| format!("not a note: \"{head}\"")),
                // Native input is checked independently of sample manifests and
                // follows its own non-wrapping, floating-point channel rule.
                "s" | "sound" if head == "in" || numeric || registers_samples || elsewhere => None,
                "s" | "sound" => {
                    return sounds.and_then(|library| {
                        // A name the score's own map brings is the score's;
                        // its numbers cannot be counted before it arrives.
                        if map_names.iter().any(|name| name == head) {
                            return None;
                        }
                        // Under a `.bank()` the voice resolves `{bank}_{name}`
                        // and nothing else - a plain spelling is refused even
                        // when some bank's key merely ends with it, and even
                        // when the plain spelling is a bank of its own. The
                        // banked spelling is only askable when the bank names
                        // its machines in literal text: a `.bank(someVar)`
                        // leaves the words to the score, because which machine
                        // it names is not in this text at all.
                        if !banks.is_empty() || banked_opaquely {
                            // A bank this text cannot read (an unknown name or
                            // a `.bank(someVar)`) leaves the words to the
                            // score. An unknown bank is also the only error to
                            // report: every sound under it is unknown for the
                            // same reason, and that list would hide the typo.
                            if banked_opaquely || banks.iter().any(|bank| !library.knows_bank(bank))
                            {
                                return None;
                            }
                            // The machines that go without the voice. Every
                            // machine does: nothing of this sound sounds, and
                            // that is the refusal it always was. Only some do:
                            // their haps refuse while the rest play on, the
                            // way the engine skips a voice it cannot load, so
                            // which machines go without is said in a note and
                            // the score stays a playing score, as it is on
                            // strudel.cc.
                            let without = library.banks_missing_sound(head, &banks);
                            if without.len() == banks.len() {
                                return refusal(unknown_sound_message(
                                    head,
                                    library,
                                    &banks,
                                    &map_names,
                                    context.room.then_some(&imports[..]),
                                ));
                            }
                            if !without.is_empty() {
                                let plays_from = banks
                                    .iter()
                                    .filter(|bank| !without.iter().any(|missing| missing == *bank))
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                return Some((
                                    Level::Note,
                                    format!(
                                        "{head} not in {} - plays from {plays_from}",
                                        without.join(", ")
                                    ),
                                ));
                            }
                            if context.room {
                                let mut room_note: Option<(Level, String)> = None;
                                let mut any_room_playable = false;
                                let mut first_local_refusal: Option<(Level, String)> = None;
                                for bank in &banks {
                                    let full = format!("{bank}_{head}");
                                    if let Some(prov) = library.provenance_of(&full) {
                                        match room::check_sound_in_room(
                                            &full, &prov, &imports, library,
                                        ) {
                                            None => any_room_playable = true,
                                            Some((Level::Note, msg)) => {
                                                any_room_playable = true;
                                                room_note.get_or_insert((Level::Note, msg));
                                            }
                                            Some(err) => {
                                                first_local_refusal.get_or_insert(err);
                                            }
                                        }
                                    }
                                }
                                if !any_room_playable && let Some(err) = first_local_refusal {
                                    return Some(err);
                                }
                                if let Some(note) = room_note {
                                    return Some(note);
                                }
                            }
                        } else if !library.knows_sound(head) {
                            return refusal(unknown_sound_message(
                                head,
                                library,
                                &[],
                                &map_names,
                                context.room.then_some(&imports[..]),
                            ));
                        } else if context.room
                            && let Some(prov) = library.provenance_of(head)
                            && let Some(finding) =
                                room::check_sound_in_room(head, &prov, &imports, library)
                        {
                            return Some(finding);
                        }
                        let index = word.split(':').nth(1)?;
                        // `bus:drums` names a bus, as `.bus("drums")` does.
                        if head == "bus" {
                            return None;
                        }
                        // `bd:1ssd` is not a sample number, and the engine would
                        // drop every one of its onsets while the rest played on -
                        // a score that has quietly lost a track.
                        let Some(n) = crate::sounds::leading_number(index)
                            .filter(|(_, used)| *used == index.len())
                            .map(|(n, _)| n)
                        else {
                            return refusal(format!(
                                "\"{index}\" is not a sample number - {head}:0, {head}:1 …"
                            ));
                        };
                        // Under `.bank(...)` the sound is the machine's own -
                        // `RolandTR909_bd` - and so is the count. A machine the
                        // library cannot count is not judged.
                        let counted = if banks.is_empty() {
                            vec![(head.to_owned(), library.variants_of(head)?)]
                        } else {
                            banks
                                .iter()
                                .map(|bank| {
                                    let name = format!("{bank}_{head}");
                                    library.variants_of(&name).map(|variants| (name, variants))
                                })
                                .collect::<Option<Vec<_>>>()?
                        };
                        // A number the sound does not have still plays: the
                        // engine wraps it, as strudel.cc does. So it is a
                        // hint that says which sample sounds, not a refusal.
                        plays_instead(word, n, &counted).map(|message| (Level::Note, message))
                    });
                }
                "bank" if registers_samples || registers_bank_aliases => None,
                "bank" => sounds.and_then(|library| {
                    if !library.knows_bank(head) {
                        Some(unknown_bank_message(
                            head,
                            library,
                            context.room.then_some(&imports[..]),
                        ))
                    } else if context.room && !room::bank_plays_in_room(head, &imports, library) {
                        Some(format!(
                            "bank \"{head}\" plays only on this machine - the room cannot hear it"
                        ))
                    } else {
                        None
                    }
                }),
                // The LFO shapes the voice refuses by name: a word that is not
                // one of them silences the voice when it plays, so it is an
                // error now. A number picks a shape by its index.
                "wtshape" | "warpshape" | "lpshape" | "hpshape" | "bpshape"
                    if numeric && !word.contains(':') =>
                {
                    None
                }
                "wtshape" | "warpshape" | "lpshape" | "hpshape" | "bpshape" => {
                    // A `name:x` is a pair, which no voice reads as a shape.
                    let set = rustel_core::reference::reference_choices(callee, "shape")
                        .filter(|set| !set.choices.is_empty())?;
                    let names: Vec<&str> = set.choices.iter().map(|choice| choice.value).collect();
                    (word.contains(':') || (head != "tri" && !names.contains(&head))).then(|| {
                        format!(
                            "unknown {callee} \"{word}\" - one of {}, or a number",
                            names.join(", ")
                        )
                    })
                }
                "chord" | "voicing" if registers_voicings => None,
                // `chord("G:7b9")` is not one word to anybody: the colon is
                // mini-notation's, and the pair it makes - `["G", "7b9"]` -
                // voices nothing, on strudel.cc (`tokenizeChord` is handed
                // an array and throws into the caught `logger`) as here
                // (`render_voicing` wants a string and answers silence).
                // So there is nothing to refuse: the score plays, and its
                // chord control is inert. `G7b9`, the spelling that does
                // voice, is judged like any other.
                "chord" | "voicing" if word.contains(':') => None,
                "chord" | "voicing" if picks_dictionary => {
                    (!rustel_core::voicings::chord_symbol_in_any_dictionary(word))
                        .then(|| format!("unknown chord \"{word}\""))
                }
                "chord" | "voicing" => rustel_core::voicings::chord_lookup(word, None).err(),
                _ => None,
            };
            found.and_then(refusal)
        };
        let verdicts = words
            .iter()
            .map(|word| {
                is_plain_atom(&word.text)
                    .then(|| judge(&word.text))
                    .flatten()
            })
            .collect::<Vec<_>>();
        let refusals = verdicts
            .iter()
            .map(|verdict| {
                verdict
                    .as_ref()
                    .filter(|(level, _)| *level != Level::Note)
                    .map(|(_, message)| message.clone())
            })
            .collect::<Vec<_>>();
        push_word_diagnostics(&words, &refusals, literal.content.start, &mut diagnostics);
        for (word, verdict) in words.iter().zip(verdicts) {
            if let Some((Level::Note, message)) = verdict {
                notes.push(Diagnostic {
                    level: Level::Note,
                    message,
                    from: literal.content.start + word.from,
                    to: literal.content.start + word.to,
                });
            }
        }
    }
    // What a setup asks for and cannot have. The engine refuses these even
    // when the call is wrapped in a try/catch, so saying so before it runs
    // costs a set nothing and saves it the puzzle.
    if context.mode == LintMode::Setup {
        for (from, to, message) in refused_setup_calls(source) {
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message,
                from,
                to,
            });
        }
    }
    // A paste that replaces an engine name changes what every score that
    // follows means by that name. That is worth saying without standing in
    // the way: the write is kept, the engine runs it, and the hint says
    // which of its own names was replaced.
    for (from, to, message) in replaced_engine_names(source, context.mode) {
        notes.push(Diagnostic {
            level: Level::Note,
            message,
            from,
            to,
        });
    }

    // A call to a name nothing answers to fails the moment the update
    // runs (`lpff is not a function`), so it is a finding now, with the
    // nearest real name beside it.
    if diagnostics.len() < MAX_DIAGNOSTICS {
        let known = known_names();
        let mut registered = HashSet::new();
        // A score that opens a visuals window may call anything Hydra answers
        // to, and those names are not this engine's. Without them a working
        // sketch reads as eight unknown functions.
        //
        // Deliberately keyed on the source mentioning `initHydra` rather than
        // on the feature alone: in a build with no window, `.diff(...)` really
        // is a call nothing answers to, and saying so is the useful answer.
        //
        // Read from the code alone: a score that only mentions `initHydra` in
        // a comment has not called it, and its Hydra names really are unknown.
        #[cfg(feature = "hydra")]
        let hydra_score = context.mode == LintMode::Score && code.contains("initHydra");
        #[cfg(feature = "hydra")]
        if hydra_score {
            for name in rustel_hydra::hydra_names() {
                registered.insert(name.to_owned());
            }
        }
        // In a shared room, personal setup (prebake) helpers are not available
        // on peers' machines: keep them out of `registered` and flag them with
        // a dedicated setup-only error instead of silently accepting them.
        let mut setup_only = HashSet::new();
        for name in &context.setup_names {
            if context.room {
                setup_only.insert(name.to_owned());
                setup_only.insert(format!("_{name}"));
            } else {
                registered.insert(name.to_owned());
                registered.insert(format!("_{name}"));
            }
        }
        for name in &output.registrations.names {
            registered.insert(name.to_owned());
            // Public register() can also install a raw `_name` method on
            // Pattern.prototype. The checker does not execute the callback to
            // recover its runtime arity, so retain the valid candidate.
            registered.insert(format!("_{name}"));
        }
        // Collect static definitions from this text. Dynamic writes are scoped
        // by namespace (globals vs Pattern.prototype methods) and by position.
        // Inside a setup file, computed writes such as `window[name + 's'] = …`
        // create names for later scores and do not turn off unknown-name checks
        // in the setup itself. Only an external `import(…)` suppresses checks
        // for calls that follow it.
        let definitions = rustel_transpiler::setup_definitions(source);
        registered.extend(definitions.names);
        let legacy_dynamic = !context.room
            && context.setup_has_dynamic_names
            && !context.setup_has_dynamic_globals
            && !context.setup_has_dynamic_methods;
        let setup_dynamic_globals =
            (!context.room && context.setup_has_dynamic_globals) || legacy_dynamic;
        let setup_dynamic_methods =
            (!context.room && context.setup_has_dynamic_methods) || legacy_dynamic;
        let min_offset = |left: Option<usize>, right: Option<usize>| match (left, right) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let own_dynamic_global_from = match context.mode {
            LintMode::Setup => definitions.first_import_offset,
            LintMode::Score => min_offset(
                definitions.first_dynamic_global_offset,
                output.registrations.first_dynamic_offset,
            ),
        };
        let own_dynamic_method_from = match context.mode {
            LintMode::Setup => definitions.first_import_offset,
            LintMode::Score => min_offset(
                definitions.first_dynamic_method_offset,
                output.registrations.first_dynamic_offset,
            ),
        };
        let dynamic_global_at = |offset: usize| {
            setup_dynamic_globals || own_dynamic_global_from.is_some_and(|at| offset >= at)
        };
        let dynamic_method_at = |offset: usize| {
            setup_dynamic_methods || own_dynamic_method_from.is_some_and(|at| offset >= at)
        };
        // Use parser scopes so local bindings can shadow global names.
        let unresolved_reads = rustel_transpiler::unresolved_reads(source);
        // Only a call to the global initTidal installs the lane helpers.
        let tidal_from = unresolved_reads
            .iter()
            .find(|(name, span)| {
                name == "initTidal"
                    && code.as_bytes().get(scan::space_after(&code, span.end)) == Some(&b'(')
            })
            .map(|(_, span)| span.end);
        let tidal_lane = |name: &str, at: usize| {
            tidal_from.is_some_and(|start| at >= start)
                && rustel_jsruntime::TIDAL_LANE_NAMES.contains(&name)
        };
        // A KabelSalat graph has its own node names and local registrations.
        // The graph compiler resolves them when an event is queried. The
        // score checker does not execute graph code or guess its namespace.
        let in_graph = |at: usize| in_kabelsalat_graph(&output.kabelsalat_calls, at);
        let unknown: Vec<(usize, usize)> = unknown_calls(source, known, &registered)
            .into_iter()
            .filter(|&(from, to)| {
                if in_graph(from) {
                    return false;
                }
                let is_method = scan::dot_before(&code, from).is_some();
                if is_method {
                    !dynamic_method_at(from)
                } else {
                    !dynamic_global_at(from) && !tidal_lane(&source[from..to], from)
                }
            })
            .collect();
        // Resolve non-call references too: a stray word is valid JavaScript,
        // but reading an undefined global fails just as surely as calling one.
        // The parser knows scopes, destructuring and property keys; a token
        // scan would mistake those for undefined names.
        for (name, span) in &unresolved_reads {
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
            if dynamic_global_at(span.start)
                || tidal_lane(name, span.start)
                || known.contains(name.as_str())
                || registered.contains(name.as_str())
                || JAVASCRIPT_GLOBALS.contains(&name.as_str())
                || unknown.contains(&(span.start, span.end))
                || in_graph(span.start)
                || diagnostics
                    .iter()
                    .any(|d| d.from == span.start && d.to == span.end)
            {
                continue;
            }
            let message = if context.room && setup_only.contains(name.as_str()) {
                format!("'{name}' comes from your setup - the room does not have it")
            } else {
                format!("unknown name `{name}`")
            };
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message,
                from: span.start,
                to: span.end,
            });
        }
        for (from, to) in unknown {
            let name = &source[from..to];
            let message = hydra_without_init(name, {
                #[cfg(feature = "hydra")]
                {
                    hydra_score
                }
                #[cfg(not(feature = "hydra"))]
                {
                    false
                }
            })
            .unwrap_or_else(|| {
                if context.room && setup_only.contains(name) {
                    format!("'{name}' comes from your setup - the room does not have it")
                } else if scan::dot_before(source, from).is_none()
                    && pattern_method_only_names().contains(name)
                {
                    format!("`{name}` is a pattern method - write `.{name}()`, not `{name}(…)`")
                } else if scan::dot_before(source, from).is_some()
                    && global_only_names().contains(name)
                {
                    format!(
                        "`{name}` builds a pattern of its own - write `{name}(…)` first, not `.{name}(…)`, and chain the rest after it"
                    )
                } else {
                    match closest(
                        name,
                        known.iter().chain(registered.iter()).map(String::as_str),
                    ) {
                        Some(suggestion) => {
                            format!("unknown function `{name}` - did you mean `{suggestion}`?")
                        }
                        None => format!("unknown function `{name}`"),
                    }
                }
            });
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message,
                from,
                to,
            });
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
        }
        // `note("c").sine` reads `undefined`: a sound or a global value is not
        // a pattern method, and the pattern queries as silence.
        for name in values_read_off_patterns(&code, &unresolved_reads, &registered) {
            if in_graph(name.start) || dynamic_method_at(name.start) {
                continue;
            }
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
            let word = &source[name.clone()];
            let message = if rustel_voice::is_native_synth_sound(word) {
                format!(
                    "`.{word}` is not a pattern method - use `.s(\"{word}\")` to select that sound"
                )
            } else {
                format!("`.{word}` is not a pattern method")
            };
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message,
                from: name.start,
                to: name.end,
            });
        }
        for (from, to, param, callee) in pattern_methods_on_value_callbacks(source) {
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
            let method = &source[from..to];
            diagnostics.push(Diagnostic {
                level: Level::Value,
                message: format!(
                    "`{method}` is a pattern method - write `.{method}()` on the pattern, not `{param}.{method}()` inside `{callee}`"
                ),
                from,
                to,
            });
        }
    }
    // A top-level declaration in a setup file reads like a definition and is
    // gone the moment the file finishes: setup runs in its own scope, as it
    // does on strudel.cc. A note, never a refusal - the setup itself may be
    // using it perfectly well.
    if context.mode == LintMode::Setup && diagnostics.len() < MAX_DIAGNOSTICS {
        let definitions = rustel_transpiler::setup_definitions(source);
        let shared = definitions.names.iter().collect::<HashSet<_>>();
        for declaration in &definitions.top_level_declarations {
            if diagnostics.len() >= MAX_DIAGNOSTICS {
                break;
            }
            // One that is also handed to a global is doing the right thing:
            // `function riff() {}` then `globalThis.riff = riff`.
            if shared.contains(&declaration.name) {
                continue;
            }
            diagnostics.push(Diagnostic {
                level: Level::Note,
                message: format!(
                    "`{}` is a top-level {} of this setup, so no score can see it - \
                     assign `globalThis.{} = …` to share it",
                    declaration.name, declaration.kind, declaration.name
                ),
                from: declaration.from.min(source.len()),
                to: declaration.to.min(source.len()),
            });
        }
    }

    if context.web_strudel_compat && context.mode == LintMode::Score {
        let setup_names: &[String] = if context.room {
            &[]
        } else {
            &context.setup_names
        };
        web_strudel::check_strudel_compat(source, setup_names, &output, &mut diagnostics);
    }

    if diagnostics
        .iter()
        .all(|diagnostic| diagnostic.level == Level::Note)
    {
        let room = MAX_DIAGNOSTICS.saturating_sub(diagnostics.len());
        diagnostics.extend(notes.into_iter().take(room));
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.from);
    diagnostics
}

/// The message for a Hydra name in a score that never opened Hydra.
///
/// Without this, `contrast()` is an unknown function and the nearest real name
/// is `contract` - a stepwise function with nothing to do with visuals. The
/// name is not misspelled; the score is missing its first line.
fn hydra_without_init(name: &str, hydra_score: bool) -> Option<String> {
    #[cfg(not(feature = "hydra"))]
    {
        let _ = (name, hydra_score);
        None
    }
    #[cfg(feature = "hydra")]
    {
        if hydra_score || !rustel_hydra::hydra_names().any(|known| known == name) {
            return None;
        }
        Some(format!(
            "`{name}` is a Hydra function - did you forget `await initHydra()` at the top?"
        ))
    }
}

/// Names the engine answers to as a free call, versus only as a method on
/// a pattern. `log` is the second kind: `s("bd").log()` plays, `log(x)`
/// throws `ReferenceError: log is not defined`.
struct EngineNames {
    known: HashSet<String>,
    /// Pattern property names, including own fields and global aliases.
    pattern_methods: HashSet<String>,
    /// On a pattern, and not a global / registry / control function. A bare
    /// call of one of these throws `ReferenceError`.
    method_only: HashSet<String>,
    /// An extension's free function that builds a pattern of its own and is
    /// nowhere on `silence`'s prototype, such as `trancearp`. A call of
    /// `.trancearp(...)` on a pattern throws `not a function` when the
    /// update runs.
    global_only: HashSet<String>,
    /// Globals whose value is not a function: patterns such as `silence`
    /// and the signals, and objects such as `sliderValues`.
    values: HashSet<String>,
    /// Compatibility stand-in names installed because no native binding claimed
    /// them.
    compat_standins: HashSet<String>,
}

fn engine_names() -> &'static EngineNames {
    static NAMES: OnceLock<EngineNames> = OnceLock::new();
    NAMES.get_or_init(|| {
        let catalog = runtime_catalog();
        let mut globals = HashSet::new();
        #[cfg(feature = "extensions")]
        let registry = rustel_ext::default_registry();
        #[cfg(not(feature = "extensions"))]
        let registry = rustel_core::register::default_registry();
        for name in registry.names() {
            globals.insert(name.to_owned());
        }
        // A control is called by its first name or an alias. The other names
        // of a compound control, as `shapevol`, are fields of its value.
        for name in rustel_core::controls::default_control_registry().names() {
            globals.insert(name.to_owned());
        }
        for name in rustel_jsruntime::supported_global_names() {
            globals.insert(name.to_owned());
        }
        for method in rustel_transpiler::VISUAL_WIDGET_METHODS {
            globals.insert((*method).to_owned());
            globals.insert(method.trim_start_matches('_').to_owned());
        }
        globals.extend(catalog.globals.iter().cloned());

        let mut known = globals.clone();
        known.extend(catalog.proto.iter().cloned());

        let method_only = catalog
            .proto
            .iter()
            .filter(|name| !globals.contains(*name))
            .cloned()
            .collect();

        #[cfg(feature = "extensions")]
        let global_only = rustel_ext::pattern_callables()
            .filter(|callable| callable.surface.global && !callable.surface.method)
            .flat_map(|callable| callable.names.iter())
            .filter(|name| !catalog.proto.contains(**name))
            .map(|name| (*name).to_owned())
            .collect();
        #[cfg(not(feature = "extensions"))]
        let global_only = HashSet::new();

        EngineNames {
            known,
            pattern_methods: catalog.proto,
            method_only,
            global_only,
            values: catalog.values,
            compat_standins: catalog.compat_standins,
        }
    })
}

/// Find sound or global-value properties on known pattern chains.
/// Preserve registered methods and properties on other objects.
fn values_read_off_patterns(
    code: &str,
    unresolved_reads: &[(String, std::ops::Range<usize>)],
    registered: &HashSet<String>,
) -> Vec<std::ops::Range<usize>> {
    let names = engine_names();
    let mut found = Vec::new();
    for (dot, _) in code.match_indices('.') {
        let Some(name) = scan::identifier_at(code, scan::space_after(code, dot + 1)) else {
            continue;
        };
        let word = &code[name.clone()];
        if code
            .as_bytes()
            .get(name.end)
            .is_some_and(|byte| scan::continues_name(*byte))
            || names.pattern_methods.contains(word)
            || registered.contains(word)
            || !(rustel_voice::is_native_synth_sound(word) || names.values.contains(word))
        {
            continue;
        }
        let Some(mut link) = scan::link_before(code, name.start) else {
            continue;
        };
        loop {
            let receiver = &code[link.name.clone()];
            if !names.pattern_methods.contains(receiver) {
                break;
            }
            if scan::dot_before(code, link.name.start).is_none() {
                if !names.method_only.contains(receiver)
                    && unresolved_reads
                        .iter()
                        .any(|(read, span)| read == receiver && *span == link.name)
                {
                    found.push(name);
                }
                break;
            }
            let Some(previous) = scan::link_before(code, link.name.start) else {
                break;
            };
            link = previous;
        }
    }
    found
}

/// Every function name this engine answers to: the pattern registry, the
/// controls, the visual widgets, and - asked of a runtime once - every
/// global and pattern method the score's JavaScript can actually reach.
pub fn known_names() -> &'static HashSet<String> {
    &engine_names().known
}

/// Pattern methods that are not also free functions. `s("bd").log()` is
/// fine; `log(x)` inside a callback is not.
fn pattern_method_only_names() -> &'static HashSet<String> {
    &engine_names().method_only
}

/// Free functions that build a pattern of their own and are not pattern
/// methods. `trancearp(…).s("piano")` plays; `s("piano").trancearp(…)`
/// throws `not a function`.
fn global_only_names() -> &'static HashSet<String> {
    &engine_names().global_only
}

/// Globals a score reads as values rather than calls, as a fresh runtime
/// reports them: `silence`, `nothing`, the signals, `sliderValues`.
pub fn global_values() -> &'static HashSet<String> {
    &engine_names().values
}

/// Names installed as no-op strudel.cc compatibility stand-ins because no
/// native binding claimed them.
pub fn compat_standin_names() -> &'static HashSet<String> {
    &engine_names().compat_standins
}

struct RuntimeCatalog {
    globals: HashSet<String>,
    proto: HashSet<String>,
    values: HashSet<String>,
    compat_standins: HashSet<String>,
}

/// What a fresh runtime has on `globalThis`, and on `silence` and its
/// prototype chain, kept apart so a method is not mistaken for a global.
/// `silence`'s own fields count: every pattern has its own `query`.
fn runtime_catalog() -> RuntimeCatalog {
    let empty = || RuntimeCatalog {
        globals: HashSet::new(),
        proto: HashSet::new(),
        values: HashSet::new(),
        compat_standins: HashSet::new(),
    };
    let Ok(runtime) = rustel_jsruntime::JsRuntime::new() else {
        return empty();
    };
    // The same bindings a session installs before its first evaluation.
    if runtime.install_semantic_bindings().is_err() {
        return empty();
    }
    let _ = runtime.install_voicings_prebake();
    let compat_standins = runtime
        .compat_standin_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let script = r#"globalThis.__rustel_known_names = JSON.stringify((() => {
        const globals = [...Object.getOwnPropertyNames(globalThis)]
            .filter((name) => !name.startsWith('__'));
        const proto = [];
        let object = typeof silence === 'object' && silence ? silence : null;
        while (object && object !== Object.prototype) {
            for (const name of Object.getOwnPropertyNames(object)) {
                if (!name.startsWith('__')) proto.push(name);
            }
            object = Object.getPrototypeOf(object);
        }
        const values = globals.filter((name) => {
            try {
                return typeof globalThis[name] !== 'function';
            } catch (_) {
                return false;
            }
        });
        return { globals, proto, values };
    })());"#;
    if runtime.eval(script).is_err() {
        return empty();
    }
    #[derive(serde::Deserialize, Default)]
    struct Names {
        #[serde(default)]
        globals: Vec<String>,
        #[serde(default)]
        proto: Vec<String>,
        #[serde(default)]
        values: Vec<String>,
    }
    let names = runtime
        .get_string("__rustel_known_names")
        .and_then(|json| serde_json::from_str::<Names>(&json).ok())
        .unwrap_or_default();
    RuntimeCatalog {
        globals: names.globals.into_iter().collect(),
        proto: names.proto.into_iter().collect(),
        values: names.values.into_iter().collect(),
        compat_standins,
    }
}

/// A port named in `midin('…')`, `midikeys('…')` or `.midi('…')` that this
/// machine is not offering.
///
/// Worth saying because nothing else does: the platform's own "not found"
/// report reaches the CLI's live loop and nowhere else, so in the studio a
/// mistyped port name is silence with no explanation. Matched exactly the
/// way the platform matches - an in-range index, or a case-insensitive
/// substring of a port's name, and never an empty name - so `'Arturia'` for
/// "Arturia KeyStep 32" is not flagged, because it works, and `''` is,
/// because it opens nothing.
fn check_midi_port(
    source: &str,
    literal: &Literal,
    context: &LintContext,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let callee = callee_before(source, literal.content.start - 1);
    let ports = match callee {
        Some("midin" | "midikeys") => context.midi_inputs.as_deref(),
        Some("midi") => context.midi_outputs.as_deref(),
        _ => None,
    };
    // An unprobed machine, or one with nothing plugged in, knows too little
    // to refuse a name - the same rule an empty sample library follows.
    let Some(ports) = ports.filter(|ports| !ports.is_empty()) else {
        return;
    };
    let wanted = source[literal.content.clone()].trim();
    let kind = if matches!(callee, Some("midi")) {
        "output"
    } else {
        "input"
    };
    if wanted.is_empty() {
        // Still being typed: an auto-closed `''` is not a choice yet.
        if literal.open {
            return;
        }
        diagnostics.push(Diagnostic {
            level: Level::Value,
            message: format!(
                "an empty MIDI {kind} name opens no port - leave it out, or write 0, \
                 for the first one"
            ),
            from: literal.content.start,
            to: literal.content.end,
        });
        return;
    }
    if let Ok(index) = wanted.parse::<usize>() {
        if index < ports.len() {
            return;
        }
    } else {
        let folded = wanted.to_ascii_lowercase();
        if ports
            .iter()
            .any(|port| port.to_ascii_lowercase().contains(&folded))
        {
            return;
        }
    }
    let mut message = format!("no MIDI {kind} here is called \"{wanted}\"");
    if let Some(near) = closest(wanted, ports.iter().map(String::as_str)) {
        message.push_str(&format!(" - did you mean \"{near}\"?"));
    } else {
        message.push_str(&format!(" - plugged in: {}", ports.join(", ")));
    }
    diagnostics.push(Diagnostic {
        level: Level::Value,
        message,
        from: literal.content.start,
        to: literal.content.end,
    });
}

fn unknown_sound_message(
    head: &str,
    library: &SampleLibrary,
    banks: &[String],
    map_names: &[String],
    room_imports: Option<&[crate::sounds::SamplesImport]>,
) -> String {
    let mut matcher = ClosestOwned::new(head);
    if banks.is_empty() {
        if let Some(imports) = room_imports {
            library.visit_sound_names_with_provenance(|name, prov| {
                if prov.shadows_default || room::room_plays(name, &prov, imports, Some(library)) {
                    matcher.consider(name);
                }
            });
        } else {
            library.visit_sound_names(|name| matcher.consider(name));
        }
        for name in map_names {
            matcher.consider(name);
        }
    } else {
        if let Some(imports) = room_imports {
            library.visit_bank_sound_names_with_provenance(banks, |sound, full, prov| {
                if prov.shadows_default || room::room_plays(full, &prov, imports, Some(library)) {
                    matcher.consider(sound);
                }
            });
        } else {
            library.visit_bank_sound_names(banks, |name| matcher.consider(name));
        }
        if !map_names.is_empty() {
            for bank in banks {
                let bank_lower = bank.to_lowercase();
                for name in map_names {
                    if let Some(sound) = crate::samples::strip_bank_prefix(name, &bank_lower) {
                        matcher.consider(sound);
                    }
                }
            }
        }
    }
    match matcher.finish() {
        Some(near) => format!("unknown sound \"{head}\" - did you mean \"{near}\"?"),
        None => format!("unknown sound \"{head}\""),
    }
}

fn unknown_bank_message(
    head: &str,
    library: &SampleLibrary,
    room_imports: Option<&[crate::sounds::SamplesImport]>,
) -> String {
    let mut matcher = ClosestOwned::new(head);
    if let Some(imports) = room_imports {
        library.visit_bank_names_with_provenance(|bank, key, prov| {
            if prov.shadows_default || room::room_plays(key, &prov, imports, Some(library)) {
                matcher.consider(bank);
            }
        });
    } else {
        library.visit_bank_names(|name| matcher.consider(name));
    }
    match matcher.finish() {
        Some(near) => format!("unknown bank \"{head}\" - did you mean \"{near}\"?"),
        None => format!("unknown bank \"{head}\""),
    }
}

/// Reusable bounded OSA edit-distance search for [`closest`] and the streaming
/// sound and bank matchers.
struct ClosestSearch {
    word: Vec<char>,
    allowed: usize,
    candidate: Vec<char>,
    prev2: Vec<usize>,
    prev1: Vec<usize>,
    curr: Vec<usize>,
}

impl ClosestSearch {
    fn new(word: &str) -> Self {
        let word: Vec<char> = word.to_lowercase().chars().collect();
        let allowed = (word.len() / 3).max(1);
        Self {
            word,
            allowed,
            candidate: Vec::new(),
            prev2: Vec::new(),
            prev1: Vec::new(),
            curr: Vec::new(),
        }
    }

    /// Edit distance to `name` when it lies in `1..=limit`, else `None`.
    fn distance_within(&mut self, name: &str, limit: usize) -> Option<usize> {
        if name.is_ascii() && name.len().abs_diff(self.word.len()) > limit {
            return None;
        }
        self.candidate.clear();
        if name.is_ascii() {
            self.candidate
                .extend(name.bytes().map(|b| char::from(b.to_ascii_lowercase())));
        } else {
            self.candidate.extend(name.to_lowercase().chars());
        }
        let n = self.candidate.len();
        let m = self.word.len();
        if m.abs_diff(n) > limit {
            return None;
        }
        let cols = n + 1;
        self.prev2.clear();
        self.prev2.resize(cols, 0);
        self.prev1.clear();
        self.prev1.extend(0..cols);
        self.curr.clear();
        self.curr.resize(cols, 0);
        let mut prev1_min = 0usize;
        for i in 1..=m {
            self.curr[0] = i;
            let mut row_min = i;
            let left_ch = self.word[i - 1];
            for j in 1..=n {
                let right_ch = self.candidate[j - 1];
                let cost = usize::from(left_ch != right_ch);
                let mut best = (self.prev1[j] + 1)
                    .min(self.curr[j - 1] + 1)
                    .min(self.prev1[j - 1] + cost);
                if i > 1
                    && j > 1
                    && left_ch == self.candidate[j - 2]
                    && self.word[i - 2] == right_ch
                {
                    best = best.min(self.prev2[j - 2] + 1);
                }
                self.curr[j] = best;
                row_min = row_min.min(best);
            }
            // Row `i + 1` reads `curr` with cost >= 0 and `prev1` with cost +1
            // (transposition), so once both rows exceed `limit` no later cell
            // can reach `<= limit`.
            if row_min > limit && prev1_min >= limit {
                return None;
            }
            prev1_min = row_min;
            std::mem::swap(&mut self.prev2, &mut self.prev1);
            std::mem::swap(&mut self.prev1, &mut self.curr);
        }
        let distance = self.prev1[n];
        (distance > 0 && distance <= limit).then_some(distance)
    }
}

struct ClosestOwned {
    search: ClosestSearch,
    best: Option<(usize, String)>,
}

impl ClosestOwned {
    fn new(word: &str) -> Self {
        Self {
            search: ClosestSearch::new(word),
            best: None,
        }
    }

    fn consider(&mut self, name: &str) {
        if self.best.as_ref().is_some_and(|(_, best)| best == name) {
            return;
        }
        let limit = self.best.as_ref().map_or(self.search.allowed, |(d, _)| *d);
        let Some(distance) = self.search.distance_within(name, limit) else {
            return;
        };
        let better = match &self.best {
            None => true,
            Some((best_distance, best_name)) => {
                (distance, name.len(), name) < (*best_distance, best_name.len(), best_name.as_str())
            }
        };
        if better {
            match &mut self.best {
                Some((best_distance, best_name)) => {
                    *best_distance = distance;
                    best_name.clear();
                    best_name.push_str(name);
                }
                None => self.best = Some((distance, name.to_owned())),
            }
        }
    }

    fn finish(self) -> Option<String> {
        self.best.map(|(_, name)| name)
    }
}

/// The name closest to `word` among `names`, when one is close enough to
/// be a typing slip and not a different word: at most one edit for a short
/// word, and one edit per three characters for a longer one.
pub fn closest<'a>(word: &str, names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut search = ClosestSearch::new(word);
    let mut best: Option<(usize, &'a str)> = None;
    for name in names {
        let limit = best.map_or(search.allowed, |(distance, _)| distance);
        let Some(distance) = search.distance_within(name, limit) else {
            continue;
        };
        if best.is_none_or(|(best_distance, best_name)| {
            (distance, name.len(), name) < (best_distance, best_name.len(), best_name)
        }) {
            best = Some((distance, name));
        }
    }
    best.map(|(_, name)| name)
}

/// Edits between two words, a swap of neighbours counting as one.
pub fn edit_distance(left: &str, right: &str) -> usize {
    edits_between(left, right, true)
}

/// Edits between two words, a swap of neighbours counting as two: the
/// Levenshtein distance.
pub fn levenshtein_distance(left: &str, right: &str) -> usize {
    edits_between(left, right, false)
}

fn edits_between(left: &str, right: &str, swap_is_one_edit: bool) -> usize {
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    let mut rows = vec![vec![0usize; right.len() + 1]; left.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=left.len() {
        for j in 1..=right.len() {
            let cost = usize::from(left[i - 1] != right[j - 1]);
            let mut best = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + cost);
            if swap_is_one_edit
                && i > 1
                && j > 1
                && left[i - 1] == right[j - 2]
                && left[i - 2] == right[j - 1]
            {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[left.len()][right.len()]
}

/// The names passed bare to an inline SuperCollider call: `def` in
/// `supercollider(def)`.
#[cfg(feature = "supercollider")]
fn inline_sc_arguments(code: &str) -> HashSet<&str> {
    code.match_indices('(')
        .filter_map(|(open, _)| {
            let at = scan::space_after(code, open + 1);
            let name = scan::identifier_at(code, at)?;
            let closes = code.as_bytes().get(scan::space_after(code, name.end)) == Some(&b')');
            (closes
                && matches!(
                    callee_before(code, at),
                    Some("supercollider" | "scd" | "loadSuperCollider")
                ))
            .then(|| &code[name])
        })
        .collect()
}

/// Whether `literal` is the whole value given to one of `names`, as in
/// `const def = '...'`.
#[cfg(feature = "supercollider")]
fn initializes_one_of(code: &str, literal: &Literal, names: &HashSet<&str>) -> bool {
    let quote = literal.content.start.saturating_sub(1);
    let Some(before) = code[..quote].trim_end().strip_suffix('=') else {
        return false;
    };
    if before.ends_with(['=', '!', '<', '>']) {
        return false;
    }
    let before = before.trim_end();
    let after = code
        .get(literal.content.end + 1..)
        .unwrap_or_default()
        .trim_start_matches([' ', '\t']);
    (after.is_empty() || after.starts_with([';', '\n', '\r']))
        && names.contains(&before[scan::name_ending_at(before, before.len())])
}

/// Unescape a single-pass JavaScript string literal body without double-unescaping
/// sequences such as `\\noise` into `\n` + `oise`.
#[cfg(feature = "supercollider")]
fn unescape_js_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('`') => out.push('`'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Extract `SynthDef(\name` / `SynthDef("name"` / `SynthDef('name'` names from an inline
/// SuperCollider block containing JS `${...}` template interpolations that cannot be parsed as
/// standalone sclang until evaluation time.
#[cfg(feature = "supercollider")]
fn extract_inline_synthdef_names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = source;
    while let Some(pos) = rest.find("SynthDef") {
        rest = &rest[pos + "SynthDef".len()..];
        let trimmed = rest.trim_start();
        let after_paren = if let Some(s) = trimmed.strip_prefix('(') {
            s.trim_start()
        } else if let Some(s) = trimmed.strip_prefix(".new") {
            let s = s.trim_start();
            let Some(s) = s.strip_prefix('(') else {
                continue;
            };
            s.trim_start()
        } else {
            continue;
        };
        let parsed = if let Some(s) = after_paren.strip_prefix('\\') {
            let end = s
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(s.len());
            &s[..end]
        } else if let Some(s) = after_paren.strip_prefix('"') {
            let Some(end) = s.find('"') else {
                continue;
            };
            &s[..end]
        } else if let Some(s) = after_paren.strip_prefix('\'') {
            let Some(end) = s.find('\'') else {
                continue;
            };
            &s[..end]
        } else {
            continue;
        };
        if !parsed.is_empty() && !names.iter().any(|existing| existing == parsed) {
            names.push(parsed.to_owned());
        }
    }
    names
}

mod catalog;
mod extract;

/// Whether `at` is inside a KabelSalat graph's code. Its node names and
/// local registrations are the graph compiler's, resolved when an event is
/// queried; the score checks neither run graph code nor guess its names.
pub(super) fn in_kabelsalat_graph(calls: &[rustel_transpiler::KabelsalatSpan], at: usize) -> bool {
    let after = calls.partition_point(|call| call.stringified.start <= at);
    after > 0 && calls[after - 1].stringified.contains(&at)
}

#[cfg(test)]
mod tests;

pub use extract::{
    Blanked, MiniWord, NamedPlugin, NamedSound, applied_bank, blanked_at, callee_before, code_only,
    live_plugins, live_sound_names, mini_words_of, rejection, rejection_of, rejection_with,
    statement_around,
};
pub(crate) use extract::{Literal, callee_after, string_literals};

use catalog::{
    JAVASCRIPT_GLOBALS, pattern_methods_on_value_callbacks, refused_setup_calls,
    replaced_engine_names, unknown_calls,
};
use extract::{
    character_at, clamp_boundary, helper_arguments, ignored_midi_options, is_plain_atom,
    literal_banks, literal_role, mini_string_offsets, next_boundary, plays_elsewhere,
    plays_instead, push_word_diagnostics, template_tag_before,
};
#[cfg(feature = "vst")]
use extract::{plugin_key_problems, plugin_preset_problems};
