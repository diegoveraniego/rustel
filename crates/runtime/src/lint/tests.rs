/// `latencyMs` on `.midi()` is a note at the option, not a refusal:
/// the score plays, the number does nothing here.
#[test]
fn a_midi_latency_option_is_noted_as_ignored() {
    let source = "$: note(\"c a\").midi('IAC', { latencyMs: 34, isController: false })\n";
    let diagnostics = super::lint(source, Language::Strudel, None);
    let note = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.contains("latencyMs"))
        .expect("the option is noted");
    assert_eq!(note.level, super::Level::Note);
    assert_eq!(&source[note.from..note.to], "latencyMs");
    let plain = super::lint("$: note(\"c a\").midi('IAC')\n", Language::Strudel, None);
    assert!(
        plain
            .iter()
            .all(|diagnostic| !diagnostic.message.contains("latencyMs"))
    );
}

use super::*;

#[test]
fn oscillator_property_on_a_pattern_is_a_value_error() {
    for signal in [
        "sine", "sawtooth", "square", "triangle", "saw", "tri", "supersaw",
    ] {
        for source in [
            format!("note(\"c e g\").{signal}"),
            format!("$: note(\"c e g\").slow(2).{signal}"),
            format!("stack(note(\"c\")).{signal}()"),
        ] {
            let findings = lint(&source, Language::Strudel, None);
            let finding = findings
                .iter()
                .find(|finding| finding.message.contains("is not a pattern method"))
                .unwrap_or_else(|| panic!("missing oscillator finding for {source}: {findings:?}"));
            assert_eq!(finding.level, Level::Value);
            assert_eq!(&source[finding.from..finding.to], signal);
            assert!(
                finding.message.contains(&format!(".s(\"{signal}\")")),
                "{finding:?}"
            );
            assert!(rejection_of(&source, &findings).is_some());
        }
    }
}

#[test]
fn a_global_value_read_off_a_pattern_is_a_value_error() {
    let source = "note(\"c e g\").cosine";
    let findings = lint(source, Language::Strudel, None);
    let finding = findings
        .iter()
        .find(|finding| finding.message.contains("is not a pattern method"))
        .unwrap_or_else(|| panic!("missing finding for {source}: {findings:?}"));
    assert_eq!(&source[finding.from..finding.to], "cosine");
    assert!(!finding.message.contains(".s("), "{finding:?}");
}

#[test]
fn a_method_the_score_registers_is_not_read_as_a_value() {
    let source = "register('saw', (pat) => pat)\nnote(\"c\").saw()";
    assert!(
        lint(source, Language::Strudel, None)
            .iter()
            .all(|finding| !finding.message.contains("is not a pattern method")),
        "false finding for {source}"
    );
}

#[test]
fn a_patterns_own_query_is_a_known_method() {
    let source = "new Pattern(state => pure('x').query(state)).take(2)";
    let findings = lint(source, Language::Strudel, None);
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn oscillator_property_check_leaves_other_javascript_properties_alone() {
    for source in [
        "const sound = { sine: 1 }; sound.sine",
        "const x = { note: () => ({ sine: 1 }) }; x.note().sine",
        "const x = { slow: () => ({ sine: 1 }) }; x.slow(2).sine",
        "const note = () => ({ sine: 1 }); note().sine; s('bd')",
        "// note('c').sine\nnote('c').s('sine')",
        "note('c').s('sine')",
    ] {
        assert!(
            lint(source, Language::Strudel, None)
                .iter()
                .all(|finding| !finding.message.contains("is not a pattern method")),
            "false oscillator finding for {source}"
        );
    }
}

#[test]
fn oscillator_property_check_respects_the_shadowed_call_scope() {
    let source = "{ const note = () => ({ sine: 1 }); note().sine; }\nnote('c').sine";
    let oscillator_findings = lint(source, Language::Strudel, None)
        .into_iter()
        .filter(|finding| finding.message.contains("is not a pattern method"))
        .collect::<Vec<_>>();
    assert_eq!(oscillator_findings.len(), 1, "{oscillator_findings:?}");
    assert_eq!(oscillator_findings[0].from, source.rfind("sine").unwrap());
}

#[test]
fn single_quoted_pattern_constructor_names_are_checked() {
    let source = "chord('am7').voicing()";
    let findings = lint(source, Language::Strudel, None);
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("unknown chord")),
        "missing unknown chord finding for {source}: {findings:?}"
    );
}

/// A score may call what the setup that ran before it defined.
#[test]
fn a_score_may_call_what_the_setup_defined() {
    let score = "$: liveHelper().fromSetup()";
    let bare = lint(score, Language::Strudel, None);
    assert!(
        bare.iter()
            .any(|finding| finding.message.contains("unknown function `liveHelper`")),
        "without the setup's names this really is unknown: {bare:?}"
    );
    assert!(rejection(score, Language::Strudel, None).is_some());

    let context = LintContext::from_setup_sources([
        "globalThis.liveHelper = () => note('c')\nregister('fromSetup', (pat) => pat)",
    ]);
    assert!(context.setup_names.iter().any(|name| name == "liveHelper"));
    assert!(
        lint_with(score, Language::Strudel, None, &context).is_empty(),
        "the setup's names were not taken: {:?}",
        lint_with(score, Language::Strudel, None, &context)
    );
    assert!(rejection_with(score, Language::Strudel, None, &context).is_none());
    // register() also installs a raw `_name`, and the checker keeps it.
    assert!(
        lint_with(
            "$: s(\"bd\")._fromSetup(1)",
            Language::Strudel,
            None,
            &context
        )
        .is_empty()
    );
}

/// A setup whose names cannot be read suppresses unknown checks only for
/// the namespace it writes to: dynamic globals leave unknown methods
/// caught, while dynamic registrations or imports cover both.
#[test]
fn a_setup_with_names_it_cannot_read_scopes_dynamic_checks_by_namespace() {
    let globals_only = LintContext::from_setup_sources(["Object.assign(globalThis, helpers)"]);
    assert!(globals_only.setup_has_dynamic_names);
    assert!(globals_only.setup_has_dynamic_globals);
    assert!(!globals_only.setup_has_dynamic_methods);
    assert!(
        lint_with(
            "$: wobblez(s(\"bd\"))",
            Language::Strudel,
            None,
            &globals_only
        )
        .is_empty(),
        "a dynamic global call was refused against a setup writing globals"
    );
    assert!(
        lint_with(
            "$: s(\"bd\").wobblez(2)",
            Language::Strudel,
            None,
            &globals_only
        )
        .iter()
        .any(|finding| finding.message.contains("unknown function `wobblez`")),
        "dynamic globals hid an unknown pattern method"
    );

    let dynamic_register = LintContext::from_setup_sources(["register(dynamicName, (pat) => pat)"]);
    assert!(dynamic_register.setup_has_dynamic_globals);
    assert!(dynamic_register.setup_has_dynamic_methods);
    assert!(
        lint_with(
            "$: s(\"bd\").wobblez(2)",
            Language::Strudel,
            None,
            &dynamic_register
        )
        .is_empty(),
        "a call was refused against a dynamic register() setup"
    );
    // A real syntax error is still a real syntax error.
    assert!(
        !lint_with(
            "$: s(\"bd [hh\")",
            Language::Strudel,
            None,
            &dynamic_register
        )
        .is_empty()
    );
}

/// A computed global write inside a prebake creates names for later scores
/// and does not disable unknown-function checking inside the prebake.
#[test]
fn a_prebake_with_computed_writes_still_catches_unknown_functions() {
    let setup = LintContext::default().as_setup();
    let after_write = "function add(name) { window[name + 's'] = () => s(name); }\n\
                       add('kick');\n\
                       missingHelper();\n";
    let findings = lint_with(after_write, Language::Strudel, None, &setup);
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("unknown function `missingHelper`")),
        "computed write hid unknown function in prebake: {findings:?}"
    );

    let before_write = "missingHelper();\n\
                        function add(name) { window[name + 's'] = () => s(name); }\n";
    assert!(
        lint_with(before_write, Language::Strudel, None, &setup)
            .iter()
            .any(|finding| finding.message.contains("unknown function `missingHelper`")),
        "computed write hid earlier unknown function in prebake"
    );

    let with_import = "missingBefore();\n\
                       await import('https://example.com/lib.js');\n\
                       fromImport();\n";
    let import_findings = lint_with(with_import, Language::Strudel, None, &setup);
    assert!(
        import_findings
            .iter()
            .any(|finding| finding.message.contains("unknown function `missingBefore`")),
        "import hid unknown call before it: {import_findings:?}"
    );
    assert!(
        import_findings
            .iter()
            .all(|finding| !finding.message.contains("fromImport")),
        "call after import was refused: {import_findings:?}"
    );
}

/// After a prebake runs, the session's runtime surface diff gives scores
/// the exact dynamically created names while still catching typos.
#[test]
fn an_evaluated_setup_exposes_runtime_names_and_catches_typos() {
    let mut session = crate::Session::new().expect("session");
    let setup_v1 = "function add(name) { window[name + 's'] = () => s(name); }\n\
                    add('kick');\n\
                    add('hat');\n";
    session.evaluate_prebake(setup_v1).expect("setup v1");
    let context_v1 = LintContext::from_evaluated_setup(
        session.defined_setup_names().iter().cloned(),
        [setup_v1],
    );
    assert!(
        lint_with(
            "$: stack(kicks(), hats())",
            Language::Strudel,
            None,
            &context_v1
        )
        .is_empty()
    );
    assert!(
        lint_with("$: kickss()", Language::Strudel, None, &context_v1)
            .iter()
            .any(|finding| finding.message.contains("unknown function `kickss`")),
        "typo slipped past evaluated setup"
    );

    // Re-evaluating an edited prebake keeps updated names and drops removed ones.
    let setup_v2 = "function add(name) { window[name + 's'] = () => s(name).fast(2); }\n\
                    add('kick');\n\
                    add('snare');\n";
    session.evaluate_prebake(setup_v2).expect("setup v2");
    let context_v2 = LintContext::from_evaluated_setup(
        session.defined_setup_names().iter().cloned(),
        [setup_v2],
    );
    assert!(
        lint_with(
            "$: stack(kicks(), snares())",
            Language::Strudel,
            None,
            &context_v2
        )
        .is_empty()
    );
    assert!(
        lint_with("$: hats()", Language::Strudel, None, &context_v2)
            .iter()
            .any(|finding| finding.message.contains("unknown function `hats`")),
        "removed dynamic name was still accepted after setup edit"
    );

    // Untouched properties of any JS tag from earlier setups never leak
    // into a subsequent prebake's diff.
    session
        .evaluate_prebake(
            "globalThis.prevFn = () => note('c');\n\
             globalThis.prevInt = 7;\n\
             globalThis.prevBool = true;\n\
             globalThis.prevNull = null;\n\
             globalThis.prevUndef = undefined;\n\
             globalThis.prevNan = NaN;\n\
             Object.defineProperty(globalThis, 'prevAcc', { get() { return 1; }, configurable: true });",
        )
        .expect("setup with diverse tags");
    session
        .evaluate_prebake("globalThis.onlyNew = () => note('e');")
        .expect("subsequent setup");
    assert_eq!(session.defined_setup_names(), ["onlyNew"]);
}

/// Global operator forms, raw `_name` methods, and strudel.cc stand-ins
/// are all known to the checker.
#[test]
fn strudel_compat_surface_passes_lint() {
    for score in [
        "$: pow(2, note('c4'))",
        "$: pure(3)._pow(2)",
        "$: s('bd').mqtt()._mqtt()",
        "$: accX.range(200, 2000)",
        "$: getPerformanceTimeSeconds()",
        "$: s('bd')\neach(x => x.fast(2))",
    ] {
        let findings = lint(score, Language::Strudel, None);
        assert!(
            findings.is_empty(),
            "unexpected lint finding for `{score}`: {findings:?}"
        );
    }
}

/// What a prebake may not do is refused in it, in the engine's words.
#[test]
fn what_a_prebake_may_not_do_is_refused_in_the_engines_own_words() {
    let source = "setcps(1)\nsetCpm(120)\nmidin('IAC')\nglobalThis.h = 1\n";
    let setup = LintContext::default().as_setup();
    let findings = lint_with(source, Language::Strudel, None, &setup);

    let refused = findings
        .iter()
        .filter(|finding| finding.level == Level::Value)
        .map(|finding| &source[finding.from..finding.to])
        .collect::<Vec<_>>();
    assert_eq!(refused, ["setcps", "setCpm", "midin"]);
    assert!(
        findings[0]
            .message
            .contains(rustel_jsruntime::TEMPO_SCOPE_POLICY),
        "the refusal invented its own words: {:?}",
        findings[0].message
    );
    assert!(
        findings[2]
            .message
            .contains(rustel_jsruntime::MIDI_INPUT_SCOPE_POLICY)
    );
    assert_eq!(
        rejection_with(source, Language::Strudel, None, &setup).as_deref(),
        Some(
            format!(
                "line 1: `setcps` cannot run in a prebake - {}",
                rustel_jsruntime::TEMPO_SCOPE_POLICY
            )
            .as_str()
        )
    );

    // A score may do all of it.
    assert!(
        lint(source, Language::Strudel, None)
            .iter()
            .all(|finding| !finding.message.contains("cannot run in a prebake")),
        "a score was held to the setup rules"
    );
}

/// Only real calls count: not a comment, not a method of something
/// else, and not the setup's own function of the same name.
#[test]
fn a_mentioned_name_is_not_a_refused_call() {
    let setup = LintContext::default().as_setup();
    for source in [
        "// setcps(1) is refused here\n",
        "globalThis.note = 'setcps(1)'\n",
        "clock.setCps(1)\n",
        "function setcps(x) { return x }\nsetcps(1)\n",
        "globalThis.tempo = setcps\n",
    ] {
        assert!(
            lint_with(source, Language::Strudel, None, &setup)
                .iter()
                .all(|finding| !finding.message.contains("cannot run in a prebake")),
            "a mention was read as a call: {source}"
        );
    }
}

/// A helper that wraps a refused call is setup defining a function, not
/// calling one. Community prebakes hand scores a `bpm` that wraps
/// `setcpm`, and the call runs when a score calls the helper - where a
/// tempo change is allowed. Refusing the definition used to reject the
/// whole prebake over the wrapper, and with it every helper the set
/// needed.
#[test]
fn a_prebake_helper_that_wraps_a_refused_call_is_not_refused() {
    let setup = LintContext::default().as_setup();
    // The line a shared prebake pastes, verbatim.
    let kt = "window.bpm=b=>setcpm(b/4)";
    for source in [
        kt,
        "const later = b => setcpm(b / 4)\n",
        "function bpm(b) { return setcpm(b / 4) }\n",
        "globalThis.helper = { run: () => setcps(2) }\n",
        "const wrap = () => { setcps(1) }\n",
        // A wrapper the setup calls itself runs in setup, and the
        // engine says so in the same words when the setup runs - the
        // lint reads syntax, not the bindings behind it.
        "const bpm = b => setcpm(b / 4)\nbpm(128)\n",
        "window.bpm = b => setcpm(b / 4)\nbpm(128)\n",
    ] {
        assert!(
            lint_with(source, Language::Strudel, None, &setup)
                .iter()
                .all(|finding| !finding.message.contains("cannot run in a prebake")),
            "a helper a setup only defines was read as its call: {source}"
        );
    }
    // A call the file makes itself, in the words the file writes it.
    for source in ["(() => setcps(1))()\n", "setcps(1)\n"] {
        assert!(
            lint_with(source, Language::Strudel, None, &setup)
                .iter()
                .any(|finding| finding.message.contains("cannot run in a prebake")),
            "a call the setup itself makes went unseen: {source}"
        );
    }
}

/// Writing over an engine name is a hint, never a refusal: the paste is
/// kept, runs, and the musician is told which native name it replaced.
#[test]
fn replacing_an_engine_name_is_a_hint_not_a_problem() {
    let setup = LintContext::default().as_setup();
    let source = "window.note = (p) => p";
    let findings = lint_with(source, Language::Strudel, None, &setup);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].level, Level::Note);
    assert_eq!(&source[findings[0].from..findings[0].to], "note");
    assert!(
        findings[0]
            .message
            .contains("`note` is the engine's own name - this write replaces it"),
        "{}",
        findings[0].message
    );
    assert!(
        rejection_with(source, Language::Strudel, None, &setup).is_none(),
        "a hint refused a prebake"
    );

    // Every surface counts: the global object, its alias, the pattern
    // methods, and both Object helpers that write through it.
    for source in [
        "globalThis.stack = () => note('c')",
        "Pattern.prototype.slow = (p) => p",
        "Object.assign(globalThis, { note: (p) => p })",
        "Object.defineProperty(window, 'hush', { value: 1 })",
    ] {
        let findings = lint_with(source, Language::Strudel, None, &setup);
        assert_eq!(findings.len(), 1, "{source}: {findings:?}");
        assert_eq!(findings[0].level, Level::Note, "{source}: {findings:?}");
    }

    // A name the engine does not answer to is a plain definition, and a
    // score that writes an engine name is told what its turn replaces.
    assert!(
        lint_with(
            "globalThis.riff = () => note('c')",
            Language::Strudel,
            None,
            &setup
        )
        .is_empty()
    );
    let findings = lint_with(
        "window.note = (p) => p",
        Language::Strudel,
        None,
        &LintContext::default(),
    );
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].message.contains("for the rest of this turn"));
}

/// A top-level declaration in a setup is a note: it reads like a
/// definition and reaches no score.
#[test]
fn a_top_level_declaration_in_a_prebake_is_a_note_not_a_refusal() {
    let source =
        "const helper = 1\nfunction f() {}\nglobalThis.f = f\nglobalThis.g = () => helper\n";
    let setup = LintContext::default().as_setup();
    let findings = lint_with(source, Language::Strudel, None, &setup);

    assert_eq!(findings.len(), 1, "only the unshared one: {findings:?}");
    assert_eq!(findings[0].level, Level::Note);
    assert_eq!(&source[findings[0].from..findings[0].to], "helper");
    assert!(findings[0].message.contains("globalThis.helper"));
    assert!(
        rejection_with(source, Language::Strudel, None, &setup).is_none(),
        "a note refused a prebake"
    );
    // The same text as a score says nothing of the kind.
    assert!(lint(source, Language::Strudel, None).is_empty());
}

#[test]
fn a_reason_from_findings_already_in_hand_matches_the_one_that_checks_again() {
    let source = "$: s(\"bd\")\n$: n(\"0\").scale(\"C:nope\")";
    assert_eq!(
        rejection_of(source, &lint(source, Language::Strudel, None)),
        rejection(source, Language::Strudel, None)
    );
}

fn check(source: &str) -> Vec<Diagnostic> {
    lint(source, Language::Strudel, None)
}

/// A port that is not plugged in is worth saying, because nothing else
/// says it: the platform's own "not found" report reaches the CLI's
/// live loop and nowhere else, so in the studio a mistyped port name
/// is silence with no explanation.
#[test]
fn a_midi_port_this_machine_does_not_have_is_named() {
    let context = LintContext {
        midi_inputs: Some(vec![
            "Bass Station II".to_owned(),
            "Arturia KeyStep 32".to_owned(),
        ]),
        midi_outputs: Some(vec!["IAC Driver Bus 1".to_owned()]),
        ..LintContext::default()
    };
    let checked = |source: &str| lint_with(source, Language::Strudel, None, &context);

    let found = checked("const keys = await midikeys('Bass Ststion II')\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].level, Level::Value);
    assert!(
        found[0].message.contains("no MIDI input") && found[0].message.contains("Bass Station II"),
        "{}",
        found[0].message
    );

    // A name nothing is near gets the list instead of a guess.
    let found = checked("const keys = await midikeys('Moog Subsequent 37')\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("plugged in:"), "{found:?}");

    // The platform accepts an index or a case-insensitive substring, so
    // an exact name, an abbreviation and an index are not flagged.
    for good in [
        "const k = await midikeys('Bass Station II')\n",
        "const k = await midikeys('Arturia')\n",
        "const k = await midikeys('Station')\n",
        "const k = await midikeys('bass station ii')\n",
        "const k = await midin('1')\n",
        "$: note(\"c\").midi('IAC Driver Bus 1')\n",
    ] {
        assert!(checked(good).is_empty(), "flagged a working name: {good}");
    }

    // An empty name opens nothing at the platform, so it is flagged.
    for empty in [
        "const k = await midin('')\n",
        "const k = await midikeys('   ')\n",
        "$: note(\"c\").midi('')\n",
    ] {
        let found = checked(empty);
        assert_eq!(found.len(), 1, "{empty}: {found:?}");
        assert!(found[0].message.contains("empty MIDI"), "{found:?}");
    }

    // An output name is judged against the outputs, not the inputs.
    let found = checked("$: note(\"c\").midi('Bass Station II')\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("no MIDI output"), "{found:?}");

    // An index past the end is a real failure at the platform too.
    assert_eq!(checked("const k = await midin('9')\n").len(), 1);

    // And an unprobed machine judges nothing, the way an empty sample
    // library refuses to call a sound unknown.
    assert!(
        lint_with(
            "const k = await midikeys('anything at all')\n",
            Language::Strudel,
            None,
            &LintContext::default(),
        )
        .is_empty()
    );
}

/// A slider whose numbers cannot be a control is reported like any other
/// score error. `slider(0, 0.1, 0.1, 1)` is written as if min came first.
#[test]
fn a_slider_with_impossible_numbers_is_refused_with_its_fault_named() {
    let source = "$: s(\"supersaw\").velocity(slider(0, 0.1, 0.1, 1))";
    let diagnostics = check(source);
    let finding = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.contains("slider"))
        .expect("the slider is a finding");
    assert_eq!(finding.level, Level::Value);
    assert!(
        finding.message.contains("min 0.1 is not below max 0.1"),
        "{}",
        finding.message
    );
    assert!(
        finding.message.contains("slider(value, min?, max?, step?)"),
        "the signature is the correction: {}",
        finding.message
    );
    // The mark sits on the slider's own bytes, not somewhere nearby.
    assert!(
        source[finding.from..finding.to].starts_with('0'),
        "marks the literal: {:?}",
        &source[finding.from..finding.to]
    );

    // Each way the numbers can be impossible is named for what it is.
    let value_out = check("$: s(\"bd\").gain(slider(2, 0, 1))");
    assert!(
        value_out
            .iter()
            .any(|d| d.message.contains("value 2 is outside 0 to 1")),
        "{value_out:?}"
    );
    let bad_step = check("$: s(\"bd\").gain(slider(0.5, 0, 1, 0))");
    assert!(
        bad_step
            .iter()
            .any(|d| d.message.contains("step 0 is not above zero")),
        "{bad_step:?}"
    );
}

/// The rule judges only what it can read: a slider with an expression in
/// it keeps its runtime meaning, and a well-formed one is left alone.
#[test]
fn sliders_the_rule_cannot_read_or_fault_are_not_findings() {
    let sliders = |source: &str| {
        check(source)
            .into_iter()
            .filter(|d| d.message.contains("slider"))
            .collect::<Vec<_>>()
    };
    assert_eq!(sliders("$: s(\"bd\").gain(slider(0.5, 0, 1, 0.05))"), []);
    assert_eq!(sliders("$: s(\"bd\").gain(slider(0.5))"), []);
    let x = "let x = 2\n$: s(\"bd\").gain(slider(x, 0, 1))";
    assert_eq!(sliders(x), []);
}

/// A score that forgot its first line names the line it forgot.
///
/// Without this the nearest real name to `contrast` is `contract`, a
/// stepwise function with nothing to do with visuals, and the refusal
/// sends the reader off to fix a spelling that was never wrong.
#[cfg(feature = "hydra")]
#[test]
fn a_hydra_name_without_init_hydra_says_which_line_is_missing() {
    let source = "osc(10).contrast(1.5).out(o0)";
    let diagnostics = check(source);
    let contrast = diagnostics
        .iter()
        .find(|diagnostic| &source[diagnostic.from..diagnostic.to] == "contrast")
        .expect("`contrast` is a finding");
    assert_eq!(
        contrast.message,
        "`contrast` is a Hydra function - did you forget `await initHydra()` at the top?"
    );

    // With the line in place the whole vocabulary is known and there is
    // nothing to say.
    let opened = "await initHydra()\nosc(10).contrast(1.5).out(o0)";
    assert!(
        !check(opened)
            .iter()
            .any(|diagnostic| diagnostic.message.contains("contrast")),
        "{:?}",
        check(opened)
    );

    // A mention in a comment is not a call, and does not open Hydra.
    let commented = "// await initHydra()\nosc(10).contrast(1.5).out(o0)";
    assert!(
        check(commented)
            .iter()
            .any(|diagnostic| diagnostic.message.contains("did you forget")),
        "{:?}",
        check(commented)
    );
}

/// A shared sketch is checked as it runs: the calls that need a browser
/// are known names, and so are the names that `setFunction` gives.
#[cfg(feature = "hydra")]
#[test]
fn a_shared_hydra_sketch_is_not_refused() {
    let source = "await initHydra()\n\
        setResolution(1280, 720)\n\
        update = () => {}\n\
        s0.initScreen()\n\
        a.setSmooth(0.8)\n\
        setFunction({ name: 'chroma', type: 'color', glsl: '' })\n\
        setFunction({ name: 'stars', type: 'src', glsl: '' })\n\
        stars(3).chroma().sum().rotate(() => mouse.x / width).out()";
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn a_call_to_a_name_nothing_answers_to_is_a_finding_with_the_nearest_name() {
    let source = "$: s(\"bd\").lpff(800).gian(.5)";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Value);
    assert_eq!(
        diagnostics[0].message,
        "unknown function `lpff` - did you mean `lpf`?"
    );
    assert_eq!(&source[diagnostics[0].from..diagnostics[0].to], "lpff");
    assert_eq!(
        diagnostics[1].message,
        "unknown function `gian` - did you mean `gain`?"
    );
    assert!(
        rejection(source, Language::Strudel, None)
            .unwrap()
            .contains("lpff")
    );
    // The second field of a compound control is no call of its own.
    let diagnostics = check("$: s(\"bd\").shapevol(0.5)");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(
        diagnostics[0]
            .message
            .starts_with("unknown function `shapevol`"),
        "{diagnostics:?}"
    );
}

#[test]
fn identifier_lint_respects_scopes_properties_and_shared_names() {
    let source = r#"
const { value: local, ...rest } = { value: 2 };
function helper({ value }, [other]) { return value + other + (() => arguments.length)(); }
const obj = { local, property: local, method(arg) { return arg; } };
try { obj.property; } catch (error) { error.message; }
globalThis.shared = local;
shared;
typeof (optionalHelper);
const café = local;
café;
$: note("c").gain(local).sometimes(pat => pat.rev())
"#;
    assert!(check(source).is_empty(), "{:?}", check(source));
    let source = "{ const scopedValue = 1; scopedValue; }\nscopedValue\nconst obj = { absent };\n`value ${missing}`\n(() => arguments)()";
    let names: Vec<_> = check(source)
        .into_iter()
        .filter(|d| d.message.starts_with("unknown name"))
        .map(|d| source[d.from..d.to].to_owned())
        .collect();
    assert_eq!(names, ["scopedValue", "absent", "missing", "arguments"]);
    let context = LintContext::from_setup_sources(["globalThis.customValue = 0.5"]);
    assert!(
        lint_with(
            "$: s('bd').gain(customValue)",
            Language::Strudel,
            None,
            &context
        )
        .is_empty()
    );
}

/// `log` is a method on a pattern. A bare `log(x)` inside a callback
/// throws `log is not defined` at query time; the checker used to treat
/// prototype names as free functions, so the score installed and the
/// filter fail-opened.
#[test]
fn a_pattern_method_used_as_a_free_function_is_a_finding() {
    let source = "$: s(\"bd\").filterValues(x => log(x))";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Value);
    assert_eq!(&source[diagnostics[0].from..diagnostics[0].to], "log");
    assert_eq!(
        diagnostics[0].message,
        "`log` is a pattern method - write `.log()`, not `log(…)`"
    );
    assert!(
        rejection(source, Language::Strudel, None)
            .unwrap()
            .contains("pattern method")
    );

    assert!(
        check("$: s(\"bd\").log()").is_empty(),
        "the method form is the valid one: {:?}",
        check("$: s(\"bd\").log()")
    );
    assert!(
        check("const log = (x) => x\n$: s(\"bd\").filterValues(x => log(x))").is_empty(),
        "a local of the same name is the score's: {:?}",
        check("const log = (x) => x\n$: s(\"bd\").filterValues(x => log(x))")
    );
    assert!(
        check("$: s(\"bd\").gain(0.5)").is_empty(),
        "a control that is also a free function must still be: {:?}",
        check("$: s(\"bd\").gain(0.5)")
    );
    let logged = check("console.log(1)\n$: s(\"bd\")");
    assert!(
        logged
            .iter()
            .all(|diagnostic| !diagnostic.message.contains("`log` is a pattern method")),
        "{logged:?}"
    );
}

/// A free call of `scrub`, `slice`, `chunkInto`, or `plyWith` is not a
/// finding. A free `splitQueries(…)` is.
#[test]
fn an_upstream_exported_curried_function_used_free_is_not_a_finding() {
    for source in [
        r#"$: s("bd").sometimesBy(1, scrub("0.5"))"#,
        r#"$: scrub("0.5", s("bd"))"#,
        r#"$: s("bd").sometimesBy(1, slice(4, "0 2"))"#,
        r#"$: s("bd sd ht lt").sometimesBy(.5, chunkInto(4, hurry(2)))"#,
        r#"$: chunkinto(4, p => p.rev(), s("bd sd ht lt"))"#,
        r#"$: s("bd").sometimesBy(1, plyWith(2, p => p.rev()))"#,
    ] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }

    let source = r#"$: splitQueries(s("bd"))"#;
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        &source[diagnostics[0].from..diagnostics[0].to],
        "splitQueries"
    );
    assert_eq!(
        diagnostics[0].message,
        "`splitQueries` is a pattern method - write `.splitQueries()`, not `splitQueries(…)`"
    );
}

/// `trancearp` is the prebake's global builder, not a pattern method:
/// `s("piano").trancearp(…)` threw `TypeError: not a function` at the
/// update, and the checker had nothing to say because `trancearp` is a
/// known name. The mirror of the bare-`log` footgun.
#[cfg(feature = "extensions")]
#[test]
fn a_global_builder_used_as_a_pattern_method_is_a_finding() {
    let source = "$: s(\"piano*8\").trancearp(['c','e','g','b'], 0, 0)";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Value);
    assert_eq!(&source[diagnostics[0].from..diagnostics[0].to], "trancearp");
    assert_eq!(
        diagnostics[0].message,
        "`trancearp` builds a pattern of its own - write `trancearp(…)` first, not `.trancearp(…)`, and chain the rest after it"
    );

    let global = "$: trancearp(['c','e','g','b'], 0, 0).s(\"piano*8\")";
    assert!(
        check(global).is_empty(),
        "the free-function form is the valid one: {:?}",
        check(global)
    );
    let own = "register('trancearp', (n, pat) => pat)\n$: s(\"bd\").trancearp(1)";
    assert!(
        check(own).is_empty(),
        "a registration of the same name is the score's: {:?}",
        check(own)
    );
    let method = "$: s(\"bd\").noisehat()";
    assert!(
        check(method).is_empty(),
        "a builder that also has a method form keeps it: {:?}",
        check(method)
    );
}

/// `filterValues` receives a hap VALUE. `.log()` on that value throws
/// `not a function`; the checker used to allow it because `log` is a
/// known pattern method.
#[test]
fn a_pattern_method_on_a_filtervalues_param_is_a_finding() {
    let source = r#"$: s("bd").filterValues(x => x.log()).s("hh:4")"#;
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Value);
    assert_eq!(&source[diagnostics[0].from..diagnostics[0].to], "log");
    assert!(
        diagnostics[0]
            .message
            .contains("not `x.log()` inside `filterValues`"),
        "{}",
        diagnostics[0].message
    );
    assert!(rejection(source, Language::Strudel, None).is_some());
    let midi = r#"const keys = await midikeys('keyboard')
$: keys(".5").filterValues(x => x.log()).s("hh:4")"#;
    assert!(
        check(midi)
            .iter()
            .any(|diagnostic| diagnostic.message.contains("not `x.log()`")),
        "{:?}",
        check(midi)
    );

    assert!(
        check(r#"$: s("bd").filterValues(v => v.s === "bd")"#).is_empty(),
        "reading a value field is valid: {:?}",
        check(r#"$: s("bd").filterValues(v => v.s === "bd")"#)
    );
    assert!(
        check("$: s(\"bd\").every(2, x => x.fast(2))").is_empty(),
        "every's callback receives a pattern: {:?}",
        check("$: s(\"bd\").every(2, x => x.fast(2))")
    );
    assert!(
        check("$: s(\"bd\").log()").is_empty(),
        "{:?}",
        check("$: s(\"bd\").log()")
    );
    // A hap callback may call what a hap has.
    for source in [
        "$: s(\"bd\").withHap(h => h.withContext(c => ({ ...c, ok: 1 })))",
        "$: s(\"bd\").filterHaps(h => h.setContext(h.context))",
    ] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }
}

/// A multi-byte character in a value callback's parameter must not make
/// the scanner slice mid-character: the score lints to an ordinary
/// answer. The `function`-spelling check inside the callback scan used
/// to panic on this source, because the parameter's `é` bytes fell
/// inside the eight-byte window it compared.
#[test]
fn a_multi_byte_param_in_a_value_callback_is_linted_not_panicked() {
    let source = "$: s(\"bd\").filterValues(aaaaaéé => x)";
    let diagnostics = check(source);
    for diagnostic in &diagnostics {
        assert!(
            source.is_char_boundary(diagnostic.from)
                && source.is_char_boundary(diagnostic.to)
                && diagnostic.from <= diagnostic.to
                && diagnostic.to <= source.len(),
            "{source:?}: a span cut mid-character: {diagnostic:?}"
        );
    }
    // The function spelling walks the same window first. Multi-byte
    // text in its body, outside any string the scan blanks, must neither
    // panic it nor hide the finding after it, and the finding's span
    // must still land on the method.
    let spelled_out = r#"$: s("bd").filterValues(function (v) { const café = 1; return v.log() })"#;
    let diagnostics = check(spelled_out);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(&spelled_out[diagnostics[0].from..diagnostics[0].to], "log");
    assert!(
        diagnostics[0]
            .message
            .contains("not `v.log()` inside `filterValues`"),
        "{}",
        diagnostics[0].message
    );
}

/// A value callback's parameter is the name its first parameter opens with,
/// so a default still names `x`. A destructured first parameter names
/// nothing, and a second one is not read.
#[test]
fn a_value_callbacks_parameter_is_read_up_to_its_default() {
    let source = r#"$: s("bd").filterValues((x = 1) => x.log())"#;
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(&source[diagnostics[0].from..diagnostics[0].to], "log");
    for source in [
        r#"$: s("bd").filterValues(({ x }) => x.log())"#,
        r#"$: s("bd").filterValues((y, x) => x.log())"#,
    ] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }
}

#[test]
fn score_level_register_names_are_valid_globals_methods_and_raw_methods() {
    let source = r#"
        register('inspire', (_scale, density, octaves, seed, bars, x) => {
          return x.n(rand.range(0, pure(12).mul(octaves)))
            .scale(_scale)
            .sometimesBy(pure(1).sub(density), x => x.mask(rand.round()))
            .early(rand2.range(-0.001, 0.001))
            .rev()
            .rib(seed, bars)
        })
        register(['bloom', 'flower'], (x) => x)
        $: s("piano").seg(8).inspire("<ab:major>", 0.4, 2, 10, 4)
        $: pure(1).bloom()
        $: flower(pure(1))._inspire('ab:major', 0.4, 2, 10, 4)
    "#;
    assert!(check(source).is_empty(), "{:?}", check(source));
    assert!(rejection(source, Language::Strudel, None).is_none());
}

#[test]
fn register_aliases_publish_methods_without_hiding_typos() {
    let source = "const rg = register; rg('startFrom', (c, p) => p.filterWhen(x => x.gte(c))); note('c3').startFrom(8)";
    assert!(check(source).is_empty(), "{:?}", check(source));
    assert!(rejection(source, Language::Strudel, None).is_none());
    let typo = source.replace(".startFrom(8)", ".stratFrom(8)");
    assert!(
        check(&typo)
            .iter()
            .any(|d| d.message.contains("unknown function `stratFrom`"))
    );
    let setup = LintContext::from_setup_sources([
        "const rg = register; rg('startFrom', (c, p) => p.filterWhen(x => x.gte(c)))",
    ]);
    assert!(lint_with("note('c3').startFrom(8)", Language::Strudel, None, &setup).is_empty());
}

#[test]
fn a_method_on_something_the_score_owns_is_not_read_as_an_engine_name() {
    // A local, a member chain, and `window` - the global object under
    // another name. None of them is the engine's, so what is called on
    // them is not the engine's to judge.
    let source = r#"
        const document = { getElementById: () => ({}), createElement: () => ({}) }
        const node = { summingNode: { gain: {} } }
        const box = document.getElementById('x')
        const slider = document.createElement('input')
        slider.addEventListener('input', (e) => {})
        window.thing = 1
        node.summingNode.gain.setValueAtTime(0.5, 0)
        $: s("bd")
    "#;
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn kabelsalat_oscillator_methods_are_not_pattern_properties() {
    for graph in [
        "n(sFreq).sine().out()",
        "noise().hold(impulse(4)).range(220, 660).sine().out()",
        "pick(sine(1).range(0, 3), 220, 330, 440).sine().out()",
    ] {
        for prefix in ["K", "note('c3').K"] {
            let source = format!("{prefix}(() => {graph})");
            let diagnostics = check(&source);
            assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        }
    }

    for source in [
        "note('c3').K(() => n(sFreq).sine().out()); n(0).sine()",
        "K(() => n(sFreq).sine().out(), n(0).sine())",
    ] {
        let diagnostics = check(source);
        let finding = diagnostics
            .iter()
            .find(|finding| finding.message.contains("is not a pattern method"))
            .unwrap_or_else(|| panic!("missing pattern finding for {source}: {diagnostics:?}"));
        assert_eq!(finding.from, source.rfind("sine").unwrap());
    }
}

/// The checker reports only the size refusal for a source past the
/// structural limit, even with a code `/` in it.
#[test]
fn an_oversized_source_with_a_division_is_refused() {
    let oversized = format!(
        "1/2;{}",
        "[".repeat(rustel_transpiler::MAX_STRUCTURAL_BYTES + 1)
    );
    let diagnostics = check(&oversized);
    let refusal = rustel_transpiler::check_nesting(&oversized).expect_err("over the size limit");
    assert_eq!(
        diagnostics
            .iter()
            .map(|d| d.message.as_str())
            .collect::<Vec<_>>(),
        [refusal.message.as_str()]
    );
}

#[test]
fn graph_names_are_checked_during_graph_compilation() {
    for source in ["$: K(K(x))", "$: K(foo(x))"] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }
}

#[test]
fn graph_names_do_not_hide_unknown_names_outside_the_graph() {
    let source = "$: K(sine(sFreq).out()).gain(missingGain)";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown name `missingGain`");

    let source = "const K = 1\n$: s(\"bd\").gain(K)";
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn dynamic_register_names_are_not_guessed_and_static_typos_still_are() {
    let dynamic = r#"
        const effectName = ['computed', 'Fx'].join('')
        register(effectName, (pat) => pat)
        $: pure(1).computedFx()
    "#;
    assert!(check(dynamic).is_empty(), "{:?}", check(dynamic));

    let typo = "register('inspire', (pat) => pat)\n$: pure(1).inpsire()";
    let diagnostics = check(typo);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown function `inpsire` - did you mean `inspire`?"
    );
}

/// A tagged template is a call, so an unknown tag is an unknown call,
/// while strudel.cc stand-in tags pass lint.
#[test]
fn an_unknown_tagged_template_is_an_unknown_call() {
    for source in ["$: unknownTag`c4 e4`", "$: zzzq`s hh*8`"] {
        let findings = check(source);
        assert_eq!(findings.len(), 1, "{source}: {findings:?}");
        assert!(
            findings[0].message.contains("unknown function"),
            "{source}: {:?}",
            findings[0].message
        );
    }
    // Backticks the engine knows (including compatibility stand-ins) pass,
    // and so does an ordinary template that tags nothing.
    for source in ["$: s(`bd*4`)", "$: tidal`c4 e4`", "$: mondo`s hh*8`"] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }
    let own = "const kit = (strings) => s(\"bd\")\n$: kit`anything`";
    assert!(check(own).is_empty(), "{:?}", check(own));
}

#[test]
fn function_declarations_and_methods_are_not_unknown_calls() {
    // ES function declaration, a class method, and an object-literal
    // method are the score's own - never "unknown function".
    let source = "function swell(p) { return p.lpf(800) }\n\
                  class Kit { hit(n) { return s(\"bd\").fast(n) } }\n\
                  const fx = { wobble(p) { return p.room(.3) } }\n\
                  $: swell(s(\"bd\"))";
    assert!(check(source).is_empty(), "{:?}", check(source));
    // A genuine unknown call is still caught.
    assert_eq!(check("$: s(\"bd\").wobblez(2)").len(), 1);
}

#[test]
fn the_scores_own_functions_and_javascripts_are_never_questioned() {
    let source = "const swell = (p) => p.lpf(sine.range(200, 2000))\n\
                  const beat = 2\n\
                  let mix = { dry: 0.5 }\n\
                  $: s(\"bd\").fast(Math.floor(beat)).gain([1, 2].map(x => x / 2)[0])\n\
                  $: swell(note(\"c3\")).room(mix.dry)\n\
                  $: console.log(JSON.stringify(mix))\n\
                  $: s(\"hh\").fast(2e3 > 1 ? 2 : 1)\n\
                  // lpff(1)\n\
                  $: s(\"sd\")._punchcard()";
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn a_clean_score_has_nothing_to_say() {
    assert!(check("$: s(\"bd hh\").lpf(800)\n$: note(\"c3 e3\")").is_empty());
    assert!(lint("bd hh sd hh", Language::Mini, None).is_empty());
    assert!(check("").is_empty());
}

#[test]
fn a_javascript_syntax_error_is_placed_where_the_parser_stopped() {
    let source = "$: s(\"bd\").lpf(\n$: note(\"c3\")";
    let diagnostics = check(source);
    assert!(!diagnostics.is_empty());
    let first = &diagnostics[0];
    assert_eq!(first.level, Level::Syntax);
    assert!(first.from < source.len(), "{first:?}");
    assert!(first.to > first.from);
    assert!(source.is_char_boundary(first.from) && source.is_char_boundary(first.to));
    assert!(!first.message.is_empty());
}

#[test]
fn a_broken_mini_notation_string_is_underlined_inside_its_quotes() {
    let source = "$: s(\"bd [hh sd\").gain(.5)";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let quote = source.find('"').unwrap();
    let close = source.rfind('"').unwrap();
    assert!(
        diagnostics[0].from > quote && diagnostics[0].to <= close,
        "{diagnostics:?}"
    );
    assert_eq!(
        diagnostics[0].to, close,
        "the underline runs to the end of the string"
    );
    assert!(
        diagnostics[0].message.contains("mini"),
        "{}",
        diagnostics[0].message
    );
}

#[test]
fn an_unknown_scale_name_is_reported_with_the_engines_own_message() {
    let source = "n(\"0 2 4\").scale(\"<C:major D:majorr>\")";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let bad = source.find("D:majorr").unwrap();
    assert_eq!(
        (diagnostics[0].from, diagnostics[0].to),
        (bad, bad + "D:majorr".len())
    );
    assert_eq!(diagnostics[0].level, Level::Value);
    assert!(
        diagnostics[0].message.contains("Invalid scale name"),
        "{}",
        diagnostics[0].message
    );
    assert!(check("n(\"0 2\").scale(\"C:major E:minor pentatonic\")").is_empty());
    assert!(check("n(\"0 2\").scale(\"C4:dorian ~ G:lydian*2\")").is_empty());
    // The same words in an unrelated call are not scales.
    assert!(check("lpf(\"D:majorr\")").is_empty());
}

/// strudel.cc's visual-feedback page opens with a scale hung on a
/// group, `<A1 D2>/4:minor:pentatonic`, which the engine plays as
/// `A1:minor:pentatonic` and `D2:minor:pentatonic`. Read token by token
/// it was two notes and a word, and refused.
#[test]
fn a_scale_tail_hung_on_a_group_applies_to_every_atom_in_it() {
    let highlighted = "n(\"<0 2 1 3 2>*8\")\n\
.scale(\"<A1 D2>/4:minor:pentatonic\")\n\
.s(\"supersaw\").lpf(300).lpenv(\"<4 3 2>*4\")";
    assert!(check(highlighted).is_empty(), "{:?}", check(highlighted));
    let coloured = "n(\"<0 2 1 3 2>*8\")\n\
.scale(\"<A1 D2>/4:minor:pentatonic\")\n\
.s(\"supersaw\").lpf(300).lpenv(\"<4 3 2>*4\")\n\
.color(\"cyan magenta\")";
    assert!(check(coloured).is_empty(), "{:?}", check(coloured));
    for accepted in [
        "n(\"0\").scale(\"[C D]:major\")",
        "n(\"0\").scale(\"<C D>/4:major\")",
        "n(\"0\").scale(\"<C D>*2:major:pentatonic\")",
        "n(\"0\").scale(\"C:<major minor>\")",
        "n(\"0\").scale(\"[C:major D:minor]:pentatonic\")",
    ] {
        assert!(
            check(accepted).is_empty(),
            "{accepted}: {:?}",
            check(accepted)
        );
    }

    // A tail the whole group shares is marked once, on the tail.
    let source = "n(\"0\").scale(\"<C D>:majorr\")";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let tail = source.find("majorr").unwrap();
    assert_eq!(
        (diagnostics[0].from, diagnostics[0].to),
        (tail, tail + "majorr".len())
    );
    assert!(diagnostics[0].message.contains("Invalid scale name"));
    let source = "n(\"0\").scale(\"C:<major minorr>\")";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let tail = source.find("minorr").unwrap();
    assert_eq!(
        (diagnostics[0].from, diagnostics[0].to),
        (tail, tail + "minorr".len())
    );
    // An atom that fails on its own is marked itself.
    let source = "n(\"0\").scale(\"<C H>:major\")";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let atom = source.find("H>").unwrap();
    assert_eq!((diagnostics[0].from, diagnostics[0].to), (atom, atom + 1));
}

#[test]
fn a_word_that_is_not_a_note_is_reported_in_note_strings() {
    let source = "note(\"c3 h3 [e3,g3]!2 <a3 b3?0.5> 60 ~\")";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let bad = source.find("h3").unwrap();
    assert_eq!((diagnostics[0].from, diagnostics[0].to), (bad, bad + 2));
    assert!(check("note(\"c3 eb4 f#2 bs-1 62.5\")").is_empty());
}

/// An LFO shape the voice refuses by name is an error before it plays;
/// a known name, `tri`, a number and a pattern of them pass.
#[test]
fn an_unknown_lfo_shape_name_is_refused() {
    let found = check("$: s(\"wt_digital\").wtshape(\"bogus\")");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].message.contains("unknown wtshape \"bogus\""),
        "{found:?}"
    );
    for control in ["warpshape", "lpshape", "hpshape", "bpshape"] {
        assert_eq!(
            check(&format!("$: s(\"bd\").{control}(\"nope\")")).len(),
            1,
            "{control}"
        );
    }
    for control in ["wtshape", "warpshape", "lpshape", "hpshape", "bpshape"] {
        let score = format!("$: s(\"bd\").{control}(\"<tri sine 2 square>\")");
        assert!(check(&score).is_empty(), "{control}");
    }
    // A pair is no shape.
    assert_eq!(check("$: s(\"bd\").wtshape(\"sine:square\")").len(), 1);
    // Tremolo falls back to its default shape: not this check's to refuse.
    assert!(check("$: s(\"bd\").tremoloshape(\"bogus\")").is_empty());
}

#[test]
fn unknown_chords_are_reported_from_the_voicing_dictionaries() {
    let source = "chord(\"<C^7 Dm7 Gmajorr>\").voicing()";
    let diagnostics = check(source);
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let bad = source.find("Gmajorr").unwrap();
    assert_eq!((diagnostics[0].from, diagnostics[0].to), (bad, bad + 7));
    assert!(diagnostics[0].message.contains("Gmajorr"));
    // A string the voicing is called on directly is a chord too.
    let direct = "\"<C^7 Dm7 Gmajorr>\".voicing()";
    assert_eq!(check(direct).len(), 1, "{:?}", check(direct));
    // A score that adds its own voicings is not second-guessed.
    assert!(check("addVoicings('mine', {})\nchord(\"Gmajorr\").voicing()").is_empty());
    // A score that picks a dictionary is checked against all of them.
    assert!(check("chord(\"Cm7\").dict('lefthand').voicing()").is_empty());
    assert_eq!(
        check("chord(\"Gmajorr\").dict('lefthand').voicing()").len(),
        1
    );
}

/// A chord written with mini-notation's colon is a pair of words to the
/// engine, not a chord symbol: it voices nothing here and nothing on
/// strudel.cc, so it is no reason to refuse a score that plays. The
/// joined spelling is the one that voices, and it is judged.
#[test]
fn a_chord_written_with_a_colon_is_two_words_and_refuses_nothing() {
    // The owner's score, which plays on strudel.cc.
    let owner = "$: note(\"c2 a2 eb2\")\n.chord(\"G:7b9\")\n.euclid(5,8)\n.fill(0.1)\n.lpenv(4).lpf(1000)\n._spiral({ steady: .96 }).color(\"blue\")";
    assert!(check(owner).is_empty(), "{:?}", check(owner));
    assert!(rejection(owner, Language::Strudel, None).is_none());

    // The colon spares the word whatever follows it, since none of it
    // reaches a dictionary.
    assert!(check("chord(\"G:majorr\").voicing()").is_empty());
    // Joined, the same chord is a symbol the dictionary knows - and a
    // typo in a joined chord is still refused.
    assert!(check("chord(\"G7b9\").voicing()").is_empty());
    assert_eq!(check("chord(\"G7b9x\").voicing()").len(), 1);
}

#[test]
fn sound_names_are_judged_only_by_a_library_that_knows_its_banks() {
    // No library, or an empty one: nothing to say about `s("abcde")`.
    assert!(check("s(\"abcde\")").is_empty());
    let empty = SampleLibrary::empty();
    assert!(lint("s(\"abcde\")", Language::Strudel, Some(&empty)).is_empty());

    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(
            r#"{"bd":["http://127.0.0.1:9/a.wav"],"RolandTR909_hh":["http://127.0.0.1:9/b.wav"],"Metal_cymbal":["http://127.0.0.1:9/c.wav"]}"#,
            None,
        )
        .expect("banks");
    let checked = |source: &str| lint(source, Language::Strudel, Some(&library));
    // Under the bank, `hh` is the machine's own and `sine` is a synth,
    // whose dispatch reads the raw name no bank touches.
    assert!(checked("s(\"hh sine\").bank(\"RolandTR909\")").is_empty());
    // `bd` is not the machine's: the plain bank of the same name does
    // not answer under a bank - the voice resolves `RolandTR909_bd`
    // and nothing else, and the eval says so instead of vouching.
    let diagnostics = checked("s(\"bd:3 hh sine\").bank(\"RolandTR909\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"bd\" - did you mean \"sbd\"?"
    );
    let diagnostics = checked("s(\"bd abcde\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown sound \"abcde\"");
    assert_eq!(diagnostics[0].level, Level::Value);
    let diagnostics = checked("s('bd abcde')");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown sound \"abcde\"");
    assert_eq!(diagnostics[0].level, Level::Value);
    let diagnostics = checked("s(\"bd\").bank(\"tr9099\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown bank \"tr9099\"");
    // A bank's key ending with the word does not make the bare word a
    // sound: the voice resolves `cymbal` exactly, refuses it at the
    // first hit, and the eval now says so instead of vouching.
    let diagnostics = checked("s(\"cymbal\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown sound \"cymbal\"");
    // With the bank on the sound's chain, the banked spelling is the one
    // the voice builds, and it resolves.
    assert!(checked("s(\"cymbal\").bank(\"Metal\")").is_empty());
    // A bank named by anything but literal text leaves the words to
    // the score: which machine it names is not in this source.
    assert!(checked("const someVar = 'Metal'; s(\"cymbal\").bank(someVar)").is_empty());
    // A score that registers samples of its own is not second-guessed.
    assert!(checked("samples('github:me/mine')\ns(\"abcde\")").is_empty());
    // A statement routed through `.osc()` names SuperDirt's sounds, past a
    // blank or comment line inside it too; a commented-out route exempts
    // nothing.
    assert!(checked("s(\"abcde\")\n\n  .osc()").is_empty());
    assert!(checked("s(\"abcde\")\n  // to SuperDirt\n  .osc()").is_empty());
    assert_eq!(checked("s(\"abcde\") // .osc()").len(), 1);
    // A helper may route what it is handed, past what this text shows.
    assert!(checked("const ghost = p => p.osc()\n$: ghost(s(\"abcde\"))").is_empty());
    assert_eq!(checked("$: stack(s(\"abcde\"))").len(), 1);
    // Csound and a plugin instrument read `s` their own way, or not at all.
    assert!(checked("note(\"c3\").csound(\"Meta\").s(\"pad\")").is_empty());
    assert!(checked("note(\"c3\").s(\"abcde\").vsti(\"dexed\")").is_empty());
    // A sibling in a stack keeps its own sounds.
    assert_eq!(
        checked("stack(s(\"abcde\"), note(\"c3\").vsti(\"dexed\"))").len(),
        1
    );

    // A bank control is a pattern: its machines alternate across the
    // haps, so a sound one machine lacks is refused on that machine's
    // turns while the others play on. The machines that go without are
    // said in a note - the score still plays, as it does where a
    // missing hap is logged and skipped - and only a sound no machine
    // holds is a refusal.
    let machines = SampleLibrary::empty();
    machines
        .register_trusted_custom(
            r#"{"BossDR110_bd":["http://127.0.0.1:9/a.wav"],"BossDR110_sd":["http://127.0.0.1:9/b.wav"],"AkaiXR10_ht":["http://127.0.0.1:9/c.wav"],"AkaiXR10_sd":["http://127.0.0.1:9/d.wav","http://127.0.0.1:9/e.wav"]}"#,
            None,
        )
        .expect("machines");
    let machines = |source: &str| lint(source, Language::Strudel, Some(&machines));
    // `ht` goes without on the Boss haps; the XR10 haps carry it.
    let diagnostics = machines("s(\"ht:0\").bank(\"BossDR110 AkaiXR10\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Note);
    assert_eq!(
        diagnostics[0].message,
        "ht not in BossDR110 - plays from AkaiXR10"
    );
    // A voice no machine holds never sounds: the refusal it always was.
    let diagnostics = machines("s(\"sh\").bank(\"BossDR110 AkaiXR10\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"sh\" - did you mean \"sd\"?"
    );
    // Both machines hold `sd`, so it is valid. The engine wraps an
    // out-of-range number (`sound_index`), so `sd:1` plays on both;
    // the machine with the most samples judges the number.
    assert!(machines("s(\"sd:0\").bank(\"BossDR110 AkaiXR10\")").is_empty());
    assert!(machines("s(\"sd:1\").bank(\"BossDR110 AkaiXR10\")").is_empty());
    // A bank is read without regard to case, as playback reads the
    // spelling it builds from it.
    assert!(machines("s(\"bd\").bank(\"bossdr110\")").is_empty());
    // The fold holds on the branches that say something too: the note
    // names the machines as written, and a sound no machine holds is
    // still refused through a folded spelling.
    let diagnostics = machines("s(\"ht\").bank(\"BOSSDR110 akaiXR10\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Note);
    assert_eq!(
        diagnostics[0].message,
        "ht not in BOSSDR110 - plays from akaiXR10"
    );
    let diagnostics = machines("s(\"sh\").bank(\"bossdr110 AKAIxr10\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"sh\" - did you mean \"sd\"?"
    );

    // A bank the General MIDI names alone carry is a bank all the same:
    // the voice builds `gm_pad_halo` out of `halo` and `gm_pad`.
    let fonts = SampleLibrary::load_default().expect("default library");
    let fonts = |source: &str| lint(source, Language::Strudel, Some(&fonts));
    assert!(fonts("s(\"halo choir\").bank(\"gm_pad\")").is_empty());
    let diagnostics = fonts("s(\"halo\").bank(\"gm_pads\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown bank \"gm_pads\" - did you mean \"gm_pad\"?"
    );
    let diagnostics = fonts("s(\"gm_acoustic_bass,gm_synth_bass\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"gm_synth_bass\" - did you mean \"gm_synth_bass_1\"?"
    );
    let diagnostics = fonts("s(\"superswa\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"superswa\" - did you mean \"supersaw\"?"
    );
}

/// A score that brings its own samples is held to them once they are
/// in: `b` is nobody's, in the score's map or any other.
#[test]
fn a_scores_own_samples_are_judged_once_they_have_arrived() {
    let library = SampleLibrary::empty();
    // The map `samples('github:me/mine')` fetched, and the note the
    // worker takes once it is in.
    library
        .register_trusted_custom(r#"{"bd":["http://127.0.0.1:9/a.wav"]}"#, None)
        .expect("map");
    library.note_samples_source_for_tests("github:me/mine");
    let diagnostics = lint(
        "samples('github:me/mine')\n$: s(\"bd b\")",
        Language::Strudel,
        Some(&library),
    );
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "unknown sound \"b\" - did you mean \"bd\"?"
    );
    // A map that has not arrived, a spec only built from a known one,
    // or a map the checker cannot read back: the names stay the score's.
    for score in [
        "samples('github:me/other')\n$: s(\"b\")",
        "samples('github:me/mine' + '/kits')\n$: s(\"b\")",
    ] {
        assert!(
            lint(score, Language::Strudel, Some(&library)).is_empty(),
            "{score}"
        );
    }
    // An inline map's keys are read off the text: the score is held
    // to the library's names and the map's, and a name in neither is
    // unknown.
    let object_form = lint(
        "samples({b: ['http://127.0.0.1:9/a.wav'], kick: 'k.wav'}, 'https://x/')\n$: s(\"b bd kick swpad\")",
        Language::Strudel,
        Some(&library),
    );
    assert_eq!(object_form.len(), 1, "{object_form:?}");
    assert_eq!(object_form[0].message, "unknown sound \"swpad\"");
    let object_typo = lint(
        "samples({kick: 'k.wav'}, 'https://x/')\n$: s(\"kik\")",
        Language::Strudel,
        Some(&library),
    );
    assert_eq!(object_typo.len(), 1, "{object_typo:?}");
    assert_eq!(
        object_typo[0].message,
        "unknown sound \"kik\" - did you mean \"kick\"?"
    );
    // A map this text cannot read leaves the names alone.
    let opaque = lint(
        "const banks = {}; samples(banks)\n$: s(\"swpad\")",
        Language::Strudel,
        Some(&library),
    );
    assert!(opaque.is_empty(), "{opaque:?}");
}

/// An import the library could not read is marked where it is written,
/// with the reason; the names it would have brought stay the score's.
#[test]
fn an_import_that_could_not_be_read_is_marked_where_it_is_written() {
    let library = SampleLibrary::empty();
    library.note_samples_source_state_for_tests(
        "github:me/gone",
        crate::samples::SourceState::Failed("no strudel.json at github:me/gone".into()),
    );
    library.note_samples_source_state_for_tests(
        "github:me/slow",
        crate::samples::SourceState::Loading,
    );
    let source = "samples('github:me/gone')\nsamples('github:me/slow')\n$: s(\"b\")";
    let diagnostics = lint(source, Language::Strudel, Some(&library));
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "samples: no strudel.json at github:me/gone"
    );
    assert_eq!(diagnostics[0].level, Level::Value);
    assert_eq!(
        &source[diagnostics[0].from..diagnostics[0].to],
        "github:me/gone",
        "the mark sits on the spec"
    );
}

/// A `samples("…")` inside a comment is no import: a refusal the library
/// holds for its spec marks nothing, so it cannot refuse the score.
#[test]
fn a_commented_out_import_that_could_not_be_read_refuses_nothing() {
    let library = SampleLibrary::empty();
    library.note_samples_source_state_for_tests(
        "github:me/gone",
        crate::samples::SourceState::Failed("no strudel.json at github:me/gone".into()),
    );
    let source = "// samples('github:me/gone')\n/* samples('github:me/gone') */\n$: s(\"sine\")";
    let diagnostics = lint(source, Language::Strudel, Some(&library));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(rejection_of(source, &diagnostics), None);
}

/// A sample number the sound does not have plays anyway, wrapped as
/// playback wraps it - as on strudel.cc - so it is a hint that says which
/// sample sounds, never a refusal.
#[test]
fn a_sample_number_past_the_last_one_is_a_hint_naming_what_plays() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(
            r#"{"bd":["http://127.0.0.1:9/a.wav","http://127.0.0.1:9/b.wav"],"RolandTR909_bd":["http://127.0.0.1:9/c.wav"]}"#,
            None,
        )
        .expect("banks");
    let checked = |source: &str| lint(source, Language::Strudel, Some(&library));
    let hint = |source: &str| {
        let diagnostics = checked(source);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
        assert_eq!(diagnostics[0].level, Level::Note, "{source}");
        assert_eq!(rejection_of(source, &diagnostics), None, "{source}");
        diagnostics[0].message.clone()
    };
    assert!(checked("s(\"bd:0 bd:1\")").is_empty());
    assert_eq!(
        hint("s(\"bd:10000\").seg(4)"),
        "bd:10000 plays bd:0 (\"bd\" has 2 samples: bd:0 … bd:1)"
    );
    // Negative and fractional numbers wrap and round as playback does.
    assert_eq!(
        hint("s(\"bd:-1\")"),
        "bd:-1 plays bd:1 (\"bd\" has 2 samples: bd:0 … bd:1)"
    );
    assert_eq!(
        hint("s(\"bd:0.6\")"),
        "bd:0.6 plays bd:1 (\"bd\" has 2 samples: bd:0 … bd:1)"
    );
    // `.bank(...)` renames every sound in the string, so the count is
    // the machine's own bank's.
    assert!(checked("s(\"bd:0\").bank(\"RolandTR909\")").is_empty());
    assert_eq!(
        hint("s(\"bd:3\").bank(\"RolandTR909\")"),
        "bd:3 plays RolandTR909_bd:0 (\"RolandTR909_bd\" has 1 sample: RolandTR909_bd:0)"
    );
    // A number that is not a number is refused whatever the bank: the
    // engine drops those onsets.
    let diagnostics = checked("s(\"bd:1ssd\").bank(\"RolandTR909\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].level, Level::Value);
    assert!(
        diagnostics[0].message.contains("not a sample number"),
        "{}",
        diagnostics[0].message
    );
    // `bus:drums` reads a named bus, as `s("bus").n("drums")` does.
    assert!(checked("$: s(\"bus:drums\")").is_empty());
    // A machine-prefixed bank name is one bank: the underscore is part
    // of the name, not a bank separator.
    assert_eq!(
        hint("$: s(\"RolandTR909_bd:20000\").seg(4)"),
        "RolandTR909_bd:20000 plays RolandTR909_bd:0 (\"RolandTR909_bd\" has 1 sample: RolandTR909_bd:0)"
    );
}

/// `bd:22` where `bd` has eight samples plays `bd:6`, on strudel.cc as
/// here: the score is not refused and each word carries the hint, and
/// hints never crowd out or sit beside a refusal.
#[test]
fn a_score_playing_bd_22_of_eight_is_not_refused_and_carries_the_hint() {
    let library = SampleLibrary::empty();
    let urls = (0..8)
        .map(|k| format!("\"http://127.0.0.1:9/{k}.wav\""))
        .collect::<Vec<_>>()
        .join(",");
    library
        .register_trusted_custom(&format!(r#"{{"bd":[{urls}]}}"#), None)
        .expect("bd");
    let source = "$: s(\"bd:22 - bd:22?0.72 bd:22?0.68\")\n  .delay(\"0.2 0.4\").dist(\"2.5:.8\").lpf(\"12000\").color(\"green\")";
    assert_eq!(rejection(source, Language::Strudel, Some(&library)), None);
    let diagnostics = lint(source, Language::Strudel, Some(&library));
    assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
    for diagnostic in &diagnostics {
        assert_eq!(diagnostic.level, Level::Note);
        assert_eq!(
            diagnostic.message,
            "bd:22 plays bd:6 (\"bd\" has 8 samples: bd:0 … bd:7)"
        );
        assert_eq!(&source[diagnostic.from..diagnostic.to], "bd:22");
    }
    // Hints never use up the room a refusal needs, and wait until the
    // score is otherwise clean.
    let crowded = format!("$: s(\"{} zzz\")", ["bd:22"; 9].join(" "));
    let diagnostics = lint(&crowded, Language::Strudel, Some(&library));
    assert_eq!(
        rejection_of(&crowded, &diagnostics).as_deref(),
        Some("line 1: unknown sound \"zzz\"")
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.level != Level::Note),
        "{diagnostics:?}"
    );
}

/// A sound is judged under the bank that applies to its own pattern: one
/// on its chain, before or after its call, or on a call or group wrapping
/// it, the last one winning. A sibling's bank in a `stack`, or one on
/// another `$:`, leaves the sound its plain spelling.
#[test]
fn a_bank_applies_to_its_own_chain_and_not_to_siblings() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(
            r#"{"bd":["http://127.0.0.1:9/a.wav"],"clave":["http://127.0.0.1:9/b.wav"],"rim":["http://127.0.0.1:9/c.wav"],"tr909_rim":["http://127.0.0.1:9/d.wav"],"tr909_bd":["http://127.0.0.1:9/e.wav"],"tr909_cp":["http://127.0.0.1:9/f.wav"]}"#,
            None,
        )
        .expect("banks");
    let checked = |source: &str| lint(source, Language::Strudel, Some(&library));
    let unknown_sounds = |source: &str| {
        checked(source)
            .into_iter()
            .filter(|diagnostic| diagnostic.message.contains("unknown sound"))
            .map(|diagnostic| diagnostic.message)
            .collect::<Vec<_>>()
    };
    assert!(
        checked("$: stack(\n  sound(\"rim\").bank(\"tr909\"),\n  sound(\"clave\"),\n)").is_empty()
    );
    let diagnostics = checked("$: stack(sound(\"zzz\"), sound(\"rim\").bank(\"tr909\"))");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].message, "unknown sound \"zzz\"");
    assert!(checked("$: stack(sound(\"bd\"), sound(\"rim\")).bank(\"tr909\")").is_empty());
    // A bank before the sound's own call applies too.
    assert!(checked("$: note(\"c\").bank(\"tr909\").s(\"cp\")").is_empty());
    assert!(checked("$: bank(\"tr909\").s(\"cp\")").is_empty());
    // A string heading its own chain plays through the banks on that chain.
    assert!(checked("$: \"cp\".s().bank(\"tr909\")").is_empty());
    assert_eq!(
        unknown_sounds("$: \"clave\".s().bank(\"tr909\")"),
        ["unknown sound \"clave\""]
    );
    assert!(checked("$: stack(\"cp\".s().bank(\"tr909\"), s(\"clave\"))").is_empty());
    // A bank after a group reaches what the group holds, and no sibling.
    assert!(checked("$: (s(\"cp\")).bank(\"tr909\")").is_empty());
    assert!(checked("$: ((s(\"cp\"))).bank(\"tr909\")").is_empty());
    assert_eq!(
        unknown_sounds("$: stack((s(\"cp\")), s(\"rim\").bank(\"tr909\"))"),
        ["unknown sound \"cp\""]
    );
    assert!(unknown_sounds("$: \"zzz\".s().bank(which)").is_empty());
    assert_eq!(
        unknown_sounds("$: s(\"cp\").bank(\"tr909\").bank(\"\")"),
        ["unknown sound \"cp\""]
    );
    let diagnostics =
        checked("$: stack(sound(\"bd\"), sound(\"rim\")).bank(\"tr909\")\n$: s(\"bd:5\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "bd:5 plays bd:0 (\"bd\" has 1 sample: bd:0)"
    );
    // An opaque bank leaves its own sounds to the score, not a sibling's.
    assert!(unknown_sounds("$: s(\"rim\").bank(which)").is_empty());
    assert_eq!(
        unknown_sounds("$: stack(sound(\"zzz\"), sound(\"rim\").bank(which))"),
        ["unknown sound \"zzz\""]
    );
}

/// A pitched bank, its files keyed by note, is not judged by sample
/// number; an array bank in the same score still is.
#[test]
fn a_pitched_bank_is_not_judged_by_sample_number() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(
            r#"{"kalimba":{"a4":"http://127.0.0.1:9/a.wav","c5":"http://127.0.0.1:9/c.wav"},"bd":["http://127.0.0.1:9/k.wav"]}"#,
            None,
        )
        .expect("banks");
    let checked = |source: &str| lint(source, Language::Strudel, Some(&library));
    assert!(checked("$: note(\"c\").sound(\"<kalimba:2, sine>\")").is_empty());
    assert!(checked("$: s(\"kalimba:11\")").is_empty());
    let diagnostics = checked("$: s(\"kalimba:2 bd:2\")");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].message,
        "bd:2 plays bd:0 (\"bd\" has 1 sample: bd:0)"
    );
}

/// Every place mini-notation lets a sample number ride on a name.
/// One library, one wrap - `bd:9` where bd has two - and the hint
/// must come from every spelling the engine would play.
#[test]
fn a_sample_number_past_the_last_one_is_caught_wherever_the_name_can_sit() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(
            r#"{"bd":["http://127.0.0.1:9/a.wav","http://127.0.0.1:9/b.wav"],"sd":["http://127.0.0.1:9/c.wav"],"hh":["http://127.0.0.1:9/d.wav"],"RolandTR909_bd":["http://127.0.0.1:9/e.wav"],"tr808_bd":["http://127.0.0.1:9/f.wav","http://127.0.0.1:9/g.wav","http://127.0.0.1:9/h.wav"]}"#,
            None,
        )
        .expect("banks");
    let slips = |source: &str| {
        lint(source, Language::Strudel, Some(&library))
            .into_iter()
            .filter(|diagnostic| {
                diagnostic.level == Level::Note && diagnostic.message.contains(" plays ")
            })
            .count()
    };
    let must_flag = [
        "s(\"bd:9\")",
        "sound(\"bd:9\")",
        "$: s(\"bd:9\")",
        "_$: s(\"bd:9\")",
        "note(\"c3\").s(\"bd:9\")",
        "\"bd:9\".s()",
        "s(`bd:9`)",
        "s('bd:9')",
        "s(\"bd:9*2\")",
        "s(\"bd:9@3\")",
        "s(\"bd:9!\")",
        "s(\"bd:9!2\")",
        "s(\"bd:9?\")",
        "s(\"bd:9?0.3\")",
        "s(\"bd:9(3,8)\")",
        "s(\"bd:9 sd\")",
        "s(\"sd bd:9\")",
        "s(\"[bd:9 sd]\")",
        "s(\"<bd:9 sd>\")",
        "s(\"{bd:9 sd}%4\")",
        "s(\"bd:9 . sd sd\")",
        "s(\"bd:9 | sd\")",
        "s(\"bd:9, hh\")",
        "s(\"[bd sd]:9\")",
        "s(\"<bd sd>:9\")",
        "s(\"bd:9:1\")",
        "s(\"bd:9/2\")",
        "s(\"bd:9 _ _\")",
        "s(\"~ bd:9\")",
        "s(\"bd:9\").gain(.8)",
        "s(\"bd:9\").fast(2).room(.3)",
        "stack(s(\"bd:9\"), s(\"hh\"))",
        "cat(s(\"hh\"), s(\"bd:9\"))",
        "s(\"hh\").layer(x => x.s(\"bd:9\"))",
        "$: stack(\n  s(\"bd:9\"),\n  s(\"hh\")\n)",
        // Under a bank the count is the machine's own.
        "s(\"bd:1\").bank(\"RolandTR909\")",
        "s(\"bd:3\").bank(\"tr808\")",
        "s(\"bd:5\").bank(\"<RolandTR909 tr808>\")",
        "$: s(\"bd\").bank(\"RolandTR909\")\n$: s(\"bd:9\")",
    ];
    let must_not_flag = [
        "s(\"bd:0 bd:1\")",
        "s(\"bd:1\")",
        "s(\"bd\")",
        "s(\"sine:9\")",
        "// s(\"bd:9\")",
        "s(\"bd:0\").bank(\"RolandTR909\")",
        "s(\"bd:2\").bank(\"tr808\")",
        "s(\"bd:2\").bank(\"<RolandTR909 tr808>\")",
        "s(\"bd\").n(9)",
        "samples('github:me/mine')\ns(\"bd:9\")",
        "s(\"bd:<0 1>\")",
    ];
    let missed = must_flag
        .iter()
        .filter(|source| slips(source) == 0)
        .collect::<Vec<_>>();
    let wrong = must_not_flag
        .iter()
        .filter(|source| slips(source) != 0)
        .collect::<Vec<_>>();
    assert!(
        missed.is_empty() && wrong.is_empty(),
        "missed: {missed:#?}\nwrongly flagged: {wrong:#?}"
    );
}

/// The string being typed is the one that is not closed yet. Its mark
/// runs from the quote to where the string stops, not from the byte
/// inside it that the parser reports.
#[test]
fn an_unterminated_string_is_marked_from_its_quote_to_where_it_stops() {
    for (source, quote, stop) in [
        ("samples('githu", 8, 14),
        ("samples('github:s", 8, 17),
        (
            "setGainCurve(x => Math.pow(x, 2))\nsamples('github:s",
            42,
            51,
        ),
        ("samples('github:s\n$: s(\"bd\")", 8, 17),
    ] {
        let diagnostics = check(source);
        let mark = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message.starts_with("Unterminated string"))
            .unwrap_or_else(|| panic!("{source:?}: {diagnostics:?}"));
        assert_eq!((mark.from, mark.to), (quote, stop), "{source:?}");
        assert!(source[mark.from..].starts_with('\''), "{source:?}");
    }
    // An incomplete mini string stays intact for the parser, including
    // when its last character occupies more than one UTF-8 byte.
    for source in ["s(\"bd", "s(\"é"] {
        let diagnostics = check(source);
        assert_eq!(
            (diagnostics[0].from, diagnostics[0].to),
            (2, source.len()),
            "{source:?}: {diagnostics:?}"
        );
    }
    // A closed string is nobody's problem.
    assert!(check("samples('github:tidalcycles/dirt-samples')").is_empty());
}

/// The score as written on strudel.cc: a lane whose chain breaks after
/// the dot and carries on below. One statement there, one here.
#[test]
fn a_lane_that_breaks_after_a_dot_is_one_clean_statement() {
    let score = "setcps(170/60/4)\n\n$: s(\"breaks/2\").fit().orbit(2)\n\n$: s(\"white!8\").decay(.08).\ngain(.4)";
    assert!(check(score).is_empty(), "{:?}", check(score));
}

#[test]
fn the_rejection_names_the_line_of_the_first_finding() {
    let source = "$: s(\"bd\")\n$: n(\"0\").scale(\"C:nope\")";
    let message = rejection(source, Language::Strudel, None).expect("a finding");
    assert!(message.starts_with("line 2: "), "{message}");
    assert!(message.contains("Invalid scale name"), "{message}");
    assert!(rejection("$: s(\"bd\")", Language::Strudel, None).is_none());
}

#[test]
fn single_quoted_strings_are_plain_text_and_left_alone() {
    let source = "const label = '[[[ not a pattern';\n$: s(\"bd\")";
    assert!(check(source).is_empty());
    let source = "const label = \"[[[ not a pattern\";\n$: s(\"bd\")";
    assert_eq!(check(source).len(), 1);
}

/// Each finding as its level and the source text it marks.
fn marks(source: &str) -> Vec<(Level, &str)> {
    check(source)
        .into_iter()
        .map(|diagnostic| (diagnostic.level, &source[diagnostic.from..diagnostic.to]))
        .collect()
}

/// Each string literal as its text and whether it was left open.
fn literal_texts(source: &str) -> Vec<(&str, bool)> {
    string_literals(source)
        .into_iter()
        .map(|literal| (&source[literal.content], literal.open))
        .collect()
}

/// The quotes inside a character class such as `/['"]/` are characters.
/// After the regex, an unknown call is still caught and a string is
/// still checked as mini-notation.
#[test]
fn a_character_class_holds_its_quotes_and_hides_nothing_after_it() {
    let source = r#"$: s("bd").every(8, x => x.replace(/['"]/g, "x")).label("zzzq(3,8)")"#;
    assert!(check(source).is_empty(), "{:?}", check(source));
    let source = r#"$: s("bd").every(8, x => x.replace(/['"]/g, "x")).s("bd [sd")"#;
    assert_eq!(marks(source), [(Level::Syntax, "bd [sd")]);
    let source = r#"$: s("bd").every(8, x => x.replace(/['"]/g, "x")).zzzq()"#;
    assert_eq!(marks(source), [(Level::Value, "zzzq")]);
    assert_eq!(check(source)[0].message, "unknown function `zzzq`");
    // A MIDI port named after it is a string too, judged against the
    // ports like any other.
    let context = LintContext {
        midi_outputs: Some(vec!["IAC Driver Bus 1".to_owned()]),
        ..LintContext::default()
    };
    let source = r#"$: note("c").every(2, x => x.replace(/['"]/g, "x")).midi('IAC Bus 9')"#;
    let found = lint_with(source, Language::Strudel, None, &context);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(&source[found[0].from..found[0].to], "IAC Bus 9");
    assert!(found[0].message.contains("no MIDI output"), "{found:?}");
}

/// An identifier inside a regex body is pattern text: what the regex
/// matches is not a call, and never becomes a finding.
///
/// The empty replacement `""` draws its own finding, on main and here
/// alike: the transpiler hands it to the engine as a pattern, and the
/// mini parser refuses an empty one. That refusal has nothing to do
/// with the regex beside it, so this test asks of the rejection only
/// that it is not about `zzzq`.
#[test]
fn an_identifier_inside_a_regex_literal_is_not_a_call() {
    let source = r#"$: s("bd").every(8, x => x.replace(/zzzq/, ""))"#;
    assert!(
        !check(source)
            .iter()
            .any(|diagnostic| diagnostic.message.contains("zzzq")),
        "{:?}",
        check(source)
    );
    assert!(
        !rejection(source, Language::Strudel, None).is_some_and(|reason| reason.contains("zzzq")),
        "{:?}",
        check(source)
    );
    assert_eq!(
        code_only("x.replace(/zzzq/, \"\")"),
        "x.replace(      ,   )"
    );
}

/// An escaped slash does not close a regex - and `/\//` holds no `//`
/// comment: the strings after it are still text, and still checked.
#[test]
fn an_escaped_slash_does_not_close_a_regex_literal() {
    let source = r#"$: s("bd").every(8, x => x.replace(/\//, "x")).label("zzzq(3,8)")"#;
    assert!(check(source).is_empty(), "{:?}", check(source));
    assert_eq!(
        code_only(source),
        r#"$: s(    ).every(8, x => x.replace(    ,    )).label(           )"#
    );
    let source = r#"$: s("bd").every(8, x => x.replace(/\//, "x")).s("bd [sd")"#;
    assert_eq!(marks(source), [(Level::Syntax, "bd [sd")]);
    // An escaped quote in the string after it is that string's own.
    let source = r#"$: s("bd").every(8, x => x.replace(/\//, "\"")).label("zzzq(")"#;
    assert_eq!(
        code_only(source),
        r#"$: s(    ).every(8, x => x.replace(    ,     )).label(       )"#
    );
    assert_eq!(
        marks(source),
        [(Level::Syntax, r#"\""#), (Level::Syntax, "zzzq(")]
    );
}

/// The transpiler reports one "Unterminated string", and the mark goes
/// to the first string the scanner saw left open. An odd quote count
/// in a regex on an earlier line leaves no string open: the mark lands
/// on the one being typed, not on the regex's line.
#[test]
fn a_quote_inside_a_regex_does_not_take_the_unterminated_string_mark() {
    let source = "$: s(\"bd\").every(8, x => x.replace(/\"/, \"x\"))\nsamples('github:s";
    let quote = source.find('\'').unwrap();
    let diagnostics = check(source);
    let mark = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.starts_with("Unterminated string"))
        .unwrap_or_else(|| panic!("{diagnostics:?}"));
    assert_eq!(
        (mark.from, mark.to),
        (quote, source.len()),
        "{diagnostics:?}"
    );
    assert_eq!(
        literal_texts(source),
        [("bd", false), ("x", false), ("github:s", true)]
    );
}

/// A JavaScript regex cannot hold a raw newline, so a `/` where a regex
/// could open but with no partner before the end of its line is the
/// division it reads as. Were the search to cross the newline, the `/`
/// in `3/2` would close a "regex" that blanked the next line's quotes
/// and its call.
#[test]
fn a_regex_never_runs_past_the_end_of_its_line() {
    // Mid-typing: the `+` puts the `/` where a regex could open.
    let source = "let a = 1 + /\n$: s(\"hh\").zzzq().slow(3/2)";
    assert_eq!(
        code_only(source),
        "let a = 1 + /\n$: s(    ).zzzq().slow(3/2)"
    );
    assert_eq!(literal_texts(source), [("hh", false)]);
    assert!(
        check(source)
            .iter()
            .any(|diagnostic| diagnostic.message == "unknown function `zzzq`"),
        "{:?}",
        check(source)
    );
    // An escape cannot carry it over the newline either.
    let source = "let a = 1 + /\\\n$: s(\"hh\").slow(3/2)";
    assert_eq!(code_only(source), "let a = 1 + /\\\n$: s(    ).slow(3/2)");
}

/// A word before a `/` makes it a regex only when the word takes an
/// expression next, and only when it is a keyword there: through a dot
/// it is a property, a value, and the slash divides it. The word is
/// read whole, a non-ASCII letter included, as `scan::starts_with_word` reads
/// one.
#[test]
fn a_slash_after_a_word_opens_a_regex_only_after_a_keyword() {
    assert_eq!(
        code_only(r#"f = s => { return /"/.test(s) }"#),
        "f = s => { return    .test(s) }"
    );
    assert_eq!(code_only(r#"t = typeof /"/"#), "t = typeof    ");
    for division in [
        "x = obj.return / 2 / 3",
        "x = o.in / 2 / 3",
        "x = kin / 2 / 3",
        "x = returns / 2 / 3",
        "x = için / 2 / 3",
    ] {
        assert_eq!(code_only(division), division);
    }
    // Through the whole check: the string after `return /"/` is text,
    // and the engine refuses it for the bracket it leaves open.
    let source = r#"$: s("bd").every(8, x => { return /"/.test("a") ? x : x }).s("bd [sd")"#;
    assert_eq!(marks(source), [(Level::Syntax, "bd [sd")]);
    let source = r#"$: s("bd").every(8, x => { return /"/.test("a") ? x : x }).s("bd [sd]")"#;
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn whole_buffer_mini_mode_reports_at_the_offending_offset() {
    let diagnostics = lint("bd [hh sd", Language::Mini, None);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].from <= "bd [hh sd".len());
}

#[test]
fn a_mondo_or_tidal_score_is_checked_in_its_language() {
    for (language, clean, broken) in [
        (Language::Mondo, "s [bd sd]", "s [bd sd"),
        (Language::Tidal, "d1 $ s \"bd sd\"", "d1 $ s \"bd sd"),
    ] {
        assert!(lint(clean, language, None).is_empty(), "{language:?}");
        let diagnostics = lint(broken, language, None);
        assert_eq!(diagnostics.len(), 1, "{language:?}");
        assert_eq!(diagnostics[0].level, Level::Syntax);
    }
}

#[test]
fn a_mondo_syntax_error_marks_its_place() {
    for (source, mark) in [
        ("s [bd sd", "["),
        ("s bd )", ")"),
        ("s \"bd", "\""),
        ("$: mondo`s <bd sd`", "<"),
        ("$: mondi`bd )`", ")"),
        // The bracket `mondi` adds closes this one, so no byte says where.
        ("$: mondi`bd [sd`", "bd [sd"),
    ] {
        let language = if source.starts_with("$:") {
            Language::Strudel
        } else {
            Language::Mondo
        };
        let diagnostics = lint(source, language, None);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
        let marked = &source[diagnostics[0].from..diagnostics[0].to];
        assert_eq!(marked, mark, "{source}");
    }
}

#[test]
fn a_tidal_syntax_error_marks_its_place() {
    for (source, mark) in [
        ("d1 $ s \"bd", "\""),
        ("d1 $ s \"bd\" )", ")"),
        ("d1 $ s \"bd\"\nd2 $ fast (2", "2"),
        ("$: tidal`d1 $ s \"bd`", "\""),
    ] {
        let language = if source.starts_with("$:") {
            Language::Strudel
        } else {
            Language::Tidal
        };
        let diagnostics = lint(source, language, None);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
        let marked = &source[diagnostics[0].from..diagnostics[0].to];
        assert_eq!(marked, mark, "{source}");
    }
}

/// The widened MIDI completion range and this check have to agree
/// about where a name ends, and neither may run past its line.
#[test]
fn a_port_name_check_stays_inside_its_own_string() {
    let context = LintContext {
        midi_inputs: Some(vec!["LPK25".to_owned()]),
        midi_outputs: Some(vec!["IAC Driver Bus 1".to_owned()]),
        ..LintContext::default()
    };
    // An unterminated string is a syntax error the parser reports; the
    // port check must not also panic or read off the end.
    for source in [
        "const k = await midikeys('LPK25\n",
        "const k = await midikeys('\n",
        "const k = await midikeys('')\n",
        "const k = await midikeys('   ')\n",
        "$: note(\"c\").midi('IAC Driver Bus 1') // midin('nope')\n",
        "const k = await midikeys('LPK25') // 'nope'\n",
    ] {
        let found = lint_with(source, Language::Strudel, None, &context);
        assert!(
            !found
                .iter()
                .any(|d| d.message.contains("no MIDI") && d.message.contains("nope")),
            "a name in a comment was judged: {source:?} -> {found:?}"
        );
        for diagnostic in &found {
            assert!(
                diagnostic.to <= source.len() && diagnostic.from <= diagnostic.to,
                "{source:?}: a span outside the text: {diagnostic:?}"
            );
        }
    }
    // A name with a multi-byte character in it does not panic and is
    // still judged against the list.
    let found = lint_with(
        "const k = await midikeys('Prophète ♥')\n",
        Language::Strudel,
        None,
        &context,
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("no MIDI input"), "{found:?}");
    assert!(
        source_slice_is_the_name("const k = await midikeys('Prophète ♥')\n", &found[0]),
        "the mark covers the name and nothing else"
    );
}

fn source_slice_is_the_name(source: &str, diagnostic: &Diagnostic) -> bool {
    source.is_char_boundary(diagnostic.from)
        && source.is_char_boundary(diagnostic.to)
        && &source[diagnostic.from..diagnostic.to] == "Prophète ♥"
}

/// The sounds a score's live code names, for a studio waiting on them:
/// comments, muted lanes, statements routed through `.osc()` and a bank
/// named by anything but a quoted string name nothing; a `.bank()` is
/// carried with the name it renames.
#[test]
fn live_sound_names_read_only_what_plays() {
    let names = |source: &str| {
        live_sound_names(source)
            .into_iter()
            .map(|sound| (sound.name, sound.n, sound.banks))
            .collect::<Vec<_>>()
    };
    let plain = |name: &str, n: f64| (name.to_owned(), n, Vec::<String>::new());
    assert_eq!(
        names("$: s(\"bd:3 ~ hh\")"),
        [plain("bd", 3.0), plain("hh", 0.0)]
    );
    assert_eq!(names("$: s(\"mlkr-grsl:3\")"), [plain("mlkr-grsl", 3.0)]);
    assert!(names("// s(\"bd\")").is_empty());
    assert!(names("/* $: s(\"bd\") */").is_empty());
    assert_eq!(names("_$: s(\"bd\")\n$: s(\"sd\")"), [plain("sd", 0.0)]);
    // Muted as the engine mutes a lane: its label starts or ends with `_`,
    // read after an indent, a space before the colon, or on the line above,
    // past the comments and blank lines inside the lane.
    for muted in [
        "$_: s(\"bd\")",
        "drums_ : s(\"bd\")",
        "  _kick: s(\"bd\")",
        "_drums:\n  s(\"bd\")",
        "_$: note(\"c e\")\n  .s(\"bd\")",
        "_$: stack(\n  s(\"bd\"),\n)",
        "_$: stack(\n  s(\"bd\"),\n  // hats\n\n  s(\"hh\"),\n)",
        "_$: note(\"c e\")\n  // .lpf(300)\n\n  .s(\"bd\")",
        "_$: \"<a b>\".pick({\n  a: s(\"bd\"),\n  b: s(\"hh\"),\n})",
    ] {
        assert_eq!(
            names(&format!("{muted}\n$: s(\"sd\")")),
            [plain("sd", 0.0)],
            "{muted}"
        );
    }
    assert_eq!(
        names("_$: s(\"bd\")\n$: stack(\n  // hats\n\n  s(\"hh\"),\n)"),
        [plain("hh", 0.0)]
    );
    assert_eq!(names("dr_ums: s(\"bd\")"), [plain("bd", 0.0)]);
    assert_eq!(
        names("s(\"bd\").bank(\"tr909\")"),
        [("bd".to_owned(), 0.0, vec!["tr909".to_owned()])]
    );
    assert!(names("s(\"bd\").bank(kit)").is_empty());
    assert!(names("s(\"superzow\").osc()").is_empty());
    assert!(names("s(\"superzow\").superdirt()").is_empty());
    assert!(names("s(\"superzow\").oscport(57120)").is_empty());
    assert!(names("s(\"superzow\")\n  // to SuperDirt\n  .osc()").is_empty());
    assert!(names("note(\"c3 e3\").s(\"in:1\")").is_empty());

    // The plugin calls of the live code, read the same way: the kind
    // and the preset.
    let score = "$: s(\"bd\").vst(\"ott\", { depth: \"0 1\", preset: \"Loud\" })\n\
                 // .vst(\"gone\")\n\
                 _$: note(\"c\").vsti(\"muted synth\")\n\
                 $: note(\"c\").vsti('serum 2').vst(name).vst(\"\")\n\
                 $: s(\"hh\").vst(\"ott\")";
    // `nth` counts the earlier calls with the same name.
    let plugin = |name: &str, nth: usize, instrument, preset: Option<&str>| NamedPlugin {
        name: name.to_owned(),
        name_at: {
            let (at, _) = score
                .match_indices(name)
                .nth(nth)
                .expect("the name in the score");
            at..at + name.len()
        },
        instrument,
        preset: preset.map(str::to_owned),
        preset_at: preset.map(|word| {
            let at = score.find(word).expect("the preset in the score");
            at..at + word.len()
        }),
        keys: Vec::new(),
    };
    let mut found = live_plugins(score);
    let keys = std::mem::take(&mut found[0].keys);
    assert_eq!(
        found,
        [
            plugin("ott", 0, false, Some("Loud")),
            plugin("serum 2", 0, true, None),
            plugin("ott", 1, false, None),
        ]
    );
    // The keys of the object, each at its place in the text. A key in
    // a value is no key of the call.
    let words = |score: &str| {
        let keys = live_plugins(score).remove(0).keys;
        keys.iter()
            .map(|key| score[key.clone()].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys.iter()
            .map(|key| &score[key.clone()])
            .collect::<Vec<_>>(),
        ["depth", "preset"]
    );
    // The place of the preset name sits between its quotes.
    assert_eq!(
        found_preset_at(score, "ott"),
        Some("Loud".to_owned()),
        "the preset name, not its quotes, is the place"
    );
    assert_eq!(
        found_preset_at("s(\"bd\").vst('a')", "a"),
        None,
        "no preset, no place"
    );
    assert_eq!(
        words("s(\"bd\").vst('a', { \"in gain\": 1, mix: f({ x: 1 }), 100: 0.5, tail })"),
        ["in gain", "mix", "100"]
    );
    assert!(words("s(\"bd\").vst('a').fm({ depth: 1 })").is_empty());
    // The first line of a call in a comment leaves a text with no call.
    assert!(live_plugins("// $: s(\"bd\").vst(\n  \"ott\", { depth: 1 })").is_empty());
    // A name or a preset the code builds is no name of the text.
    for score in [
        "s(\"bd\").vsti(\"serum\" + \" 2\")",
        "s(\"bd\").vst(`${name}`)",
        "s(\"bd\").vst(\"x_ott\".slice(2))",
    ] {
        assert!(live_plugins(score).is_empty(), "{score}");
    }
    assert_eq!(
        found_preset_at("s(\"bd\").vst(\"ott\", { preset: \"a\" + b })", "ott"),
        None
    );
}

/// The text the place of the preset of the first call of `plugin` holds.
fn found_preset_at(score: &str, plugin: &str) -> Option<String> {
    live_plugins(score)
        .into_iter()
        .find(|call| call.name == plugin)?
        .preset_at
        .map(|at| score[at].to_owned())
}

#[cfg(feature = "supercollider")]
#[test]
fn interpolated_inline_scd_synthdefs_are_recognized_as_valid_sounds() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(r#"{"bd":["http://127.0.0.1:9/bd.wav"]}"#, None)
        .expect("banks");
    let source = r#"
const drive = 2.4
scd`
SynthDef(\acid, { |out=0, freq=110, amp=0.25|
    Out.ar(out, Pan2.ar((Saw.ar(freq) * ${drive}).tanh * amp, 0));
}).add;
`
stack(s("bd*4"), note("c2 eb2").s("acid"))
"#;
    let diags = lint(source, Language::Strudel, Some(&library));
    assert!(
        diags.is_empty(),
        "interpolated inline scd SynthDef must not trigger unknown sound: {diags:?}"
    );
}

/// A SynthDef in an untagged template or in a text a name holds is read
/// as the engine reads it, escapes and all.
#[cfg(feature = "supercollider")]
#[test]
fn a_synthdef_given_as_a_plain_text_is_a_valid_sound() {
    let library = SampleLibrary::empty();
    library
        .register_trusted_custom(r#"{"bd":["http://127.0.0.1:9/bd.wav"]}"#, None)
        .expect("banks");
    let def = r"SynthDef(\\bell, { |out=0, freq=440| Out.ar(out, SinOsc.ar(freq) * 0.1) }).add;";
    for source in [
        format!("supercollider(`{def}`)\n$: note(\"c4\").s(\"bell\")"),
        format!("const def = '{def}';\nscd(def)\n$: note(\"c4\").s(\"bell\")"),
    ] {
        let diags = lint(&source, Language::Strudel, Some(&library));
        assert!(diags.is_empty(), "{source}: {diags:?}");
    }
    let unused = format!("const def = '{def}';\n$: note(\"c4\").s(\"bell\")");
    assert!(
        !lint(&unused, Language::Strudel, Some(&library)).is_empty(),
        "a text no SuperCollider call takes defines nothing"
    );
}

#[test]
fn init_tidal_lane_helpers_are_known_after_the_call() {
    let unknown = |source: &str| {
        lint(source, Language::Strudel, None)
            .into_iter()
            .any(|finding| finding.message.contains("unknown function"))
    };
    assert!(!unknown(
        "await initTidal()\nd1(note(\"c3 e3\"))\nd16(note(\"g3\"))\n"
    ));
    assert!(unknown("// initTidal\nd1(note(\"c3\"))\n"));
    assert!(unknown("const initTidalLater = true\nd1(s('bd'))"));
    assert!(unknown("d1(s('bd'))\nawait initTidal()"));
    assert!(unknown("await initTidal()\ns('bd').d1()"));
}
