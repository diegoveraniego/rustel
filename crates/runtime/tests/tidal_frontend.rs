//! Observable end-to-end tests for the native `tidal` notation frontend.

use rustel_fraction::Fraction;
use rustel_runtime::{Language, Session, SessionConfig};

#[test]
fn tidal_evaluates_lanes_operators_sections_lambdas_bindings_and_offsets() {
    let mut session = Session::new().expect("session");

    // Multi-lane d1/d2 block with indentation, comments, and Tidal operators.
    session
        .evaluate(
            r#"
              tidal`
                -- drums and hats
                d1 $ s "bd*2" # gain 0.8
                d2 $ s "hh*4" # gain 0.5
              `
            "#,
        )
        .expect("evaluate multi-lane tidal");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query multi-lane");
    assert_eq!(haps.len(), 6, "2 kicks + 4 hats = 6 haps per cycle");
    assert!(
        haps.iter().any(|h| h
            .value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("bd")),
        "expected bd haps"
    );
    assert!(
        haps.iter().any(|h| h
            .value
            .as_object()
            .and_then(|m| m.get("s"))
            .and_then(|v| v.as_str())
            == Some("hh")),
        "expected hh haps"
    );

    // Operator sections, function composition, curried helper bindings, and let..in.
    session
        .evaluate(
            r#"
              tidal`
                boost x p = p # gain x
                let f = fast 2 . (# speed 2)
                in every 1 f $ boost 0.9 $ s "bd sd"
              `
            "#,
        )
        .expect("evaluate bindings, composition, sections");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query composed");
    assert_eq!(haps.len(), 4, "fast 2 on 2 sounds yields 4 haps");
    for h in &haps {
        let obj = h.value.as_object().expect("control object");
        assert_eq!(obj.get("gain").and_then(|v| v.as_f64()), Some(0.9));
        assert_eq!(obj.get("speed").and_then(|v| v.as_f64()), Some(2.0));
    }

    // List constructors (`stack [...]`), arithmetic operators (`|+`, `<~`, `~>`), and lambdas.
    session
        .evaluate(
            r#"
              tidal`
                stack [note "0 2" |+ note 60, note "7" |+ note 60]
              `
            "#,
        )
        .expect("evaluate stack list and alignment op");
    let stacked = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query stacked");
    assert_eq!(stacked.len(), 3);
    let notes: Vec<f64> = stacked
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert!(
        notes.contains(&60.0) && notes.contains(&62.0) && notes.contains(&67.0),
        "{notes:?}"
    );

    // `t ~> p` plays `p` later by `t` and `t <~ p` earlier, and a section
    // of either is a function, as in `every 1 (0.25 <~)`.
    for (score, bd) in [
        (r#"tidal`0.25 ~> s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`(0.25 ~>) $ s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`"<0.25>" ~> s "bd sn"`"#, Fraction::new(1, 4)),
        (r#"tidal`0.25 <~ s "bd sn"`"#, Fraction::new(3, 4)),
        (
            r#"tidal`every 1 (0.25 <~) $ s "bd sn"`"#,
            Fraction::new(3, 4),
        ),
    ] {
        session.evaluate(score).expect(score);
        let haps = session.query(Fraction::ZERO, Fraction::ONE).expect(score);
        let starts: Vec<Fraction> = haps
            .iter()
            .filter(|h| h.value.as_object().and_then(|o| o.get("s")?.as_str()) == Some("bd"))
            .filter_map(|h| h.whole().map(|whole| whole.begin))
            .filter(|begin| *begin >= Fraction::ZERO)
            .collect();
        assert_eq!(starts, [bd], "{score}");
    }

    // Every operator family takes its side from the bars, and `1%4` is a
    // ratio.
    for (score, expected) in [
        ("if 1 > 2 then n 1 else n 2", &[2.0][..]),
        ("if 2 > 1 then n 1 else n 2", &[1.0]),
        ("n 1 > n 2", &[2.0]),
        (r#"n "0 1" |< n "5 6 7""#, &[0.0, 1.0]),
        (r#"n "0 1" <| n "5 6 7""#, &[0.0, 0.0, 1.0]),
        (r#"n ("0 5" |% 3)"#, &[0.0, 2.0]),
        (r#"n ("2" |** 3)"#, &[8.0]),
        (r#"n "0 1" ||+ n "10 20""#, &[10.0, 20.0, 11.0, 21.0]),
        (r#"n ("1 2" * 2 |+ (1%4))"#, &[2.25, 4.25]),
    ] {
        let score = format!("tidal`{score}`");
        session.evaluate(&score).expect(&score);
        let mut haps = session.query(Fraction::ZERO, Fraction::ONE).expect(&score);
        haps.sort_by_key(|h| h.whole().map(|whole| whole.begin));
        let values: Vec<f64> = haps
            .iter()
            .filter(|h| h.has_onset())
            .filter_map(|h| h.value.as_object()?.get("n")?.as_f64())
            .collect();
        assert_eq!(values, expected, "{score}");
    }

    // A type annotation or signature reads as nothing more than its value.
    for score in [
        "let pat = \"0 2\" :: Pattern Double\nn pat # s \"insect\"",
        "pat :: Pattern Double\npat = \"0 2\"\nn (pat :: Pattern Double) # s \"insect\"",
        "do\n  let pat :: Pattern Double\n      pat = \"0 2\"\n  d1 $ n pat # s \"insect\"",
    ] {
        let score = format!("tidal`{score}`");
        session.evaluate(&score).expect(&score);
        let notes: Vec<f64> = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect(&score)
            .iter()
            .filter_map(|h| h.value.as_object()?.get("n")?.as_f64())
            .collect();
        assert_eq!(notes, [0.0, 2.0], "{score}");
    }

    // `up` is Tidal's word for `note`.
    session
        .evaluate(r#"tidal`up "0 12" # s "arpy"`"#)
        .expect("evaluate up");
    let notes: Vec<f64> = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query up")
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(notes, [0.0, 12.0]);

    // `superimpose` takes one function, Haskell-style.
    session
        .evaluate(r#"tidal`superimpose (fast 2 . rev) $ s "bd sn hh cp"`"#)
        .expect("evaluate superimpose");
    let layered = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query superimpose");
    assert_eq!(layered.len(), 12, "4 sounds plus 8 from the fast layer");

    // Source locations inside tagged `tidal` template point into the original score.
    let source = "// café\ntidal`s \"bd sd\"`";
    session
        .evaluate(source)
        .expect("evaluate tidal with offsets");
    let located = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query located");
    assert_eq!(located.len(), 2);
    let (bd_start, bd_end) = located[0].context.first().expect("bd location");
    assert_eq!(&source[bd_start..bd_end], "bd");
    let (sd_start, sd_end) = located[1].context.first().expect("sd location");
    assert_eq!(&source[sd_start..sd_end], "sd");
}

#[test]
fn tidal_renders_audio_and_init_tidal_exposes_d1_through_d9() {
    let mut session = Session::with_config(SessionConfig::default()).expect("session");
    session
        .evaluate(
            r#"
              await initTidal()
              d1(s("bd*2"))
              tidal`d2 $ note "c3 e3 g3" # s "sawtooth" # gain 0.3`
            "#,
        )
        .expect("evaluate initTidal + tidal");
    let pcm = session.render_pcm(1.0).expect("render tidal pcm");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible tidal output, got peak {peak}"
    );
}

#[test]
fn tidal_layer_and_fmap_call_the_library_methods() {
    let mut session = Session::new().expect("session");
    session
        .evaluate(r#"tidal`d1 $ layer [rev, fast 2] $ note "c3 e3"`"#)
        .expect("evaluate layer");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query layer");
    assert_eq!(haps.len(), 6, "2 reversed notes and 4 fast notes");

    session
        .evaluate(r#"tidal`d1 $ note (fmap (+ 12) "48 52 55")`"#)
        .expect("evaluate fmap");
    let notes: Vec<f64> = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query fmap")
        .iter()
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(notes, [60.0, 64.0, 67.0]);
}

#[test]
fn tidal_refuses_invalid_and_oversized_inputs_cleanly() {
    let mut session = Session::new().expect("session");
    assert!(session.evaluate(r#"tidal`s "unterminated`"#).is_err());
    assert!(session.evaluate(r#"tidal`noSuchFn "bd"`"#).is_err());

    let deep = format!("tidal`{}s \"bd\"{}`", "(".repeat(80), ")".repeat(80));
    assert!(session.evaluate(&deep).is_err());
}

#[test]
fn tidal_refuses_unbounded_lambda_recursion_cleanly() {
    // Scores evaluate on a worker with this stack, as in the CLI and Studio.
    std::thread::Builder::new()
        .stack_size(rustel_runtime::QUERY_WORKER_STACK_BYTES)
        .spawn(|| {
            let mut session = Session::new().expect("session");
            for source in [
                "tidal`let f x = f x\nd1 $ f (note \"c3\")`",
                "tidal`let a x = b x\n    b x = a x\nd1 $ a (note \"c3\")`",
            ] {
                let error = session.evaluate(source).expect_err("recursion is refused");
                assert!(
                    error.to_string().contains("evaluation depth exceeded"),
                    "{source}: {error}"
                );
            }
        })
        .expect("score thread")
        .join()
        .expect("recursion is refused without a panic");
}

#[test]
fn a_tidal_score_is_one_tidal_program() {
    let mut session = Session::new().expect("session");
    let source = "-- @by café\nd1 $ s \"bd sd\" # gain 0.8\nd2 $ s \"hh*2\"\n";
    session
        .evaluate_as(source, Language::Tidal)
        .expect("evaluate a tidal score");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query tidal score");
    let mut sounds: Vec<&str> = haps
        .iter()
        .map(|hap| {
            let controls = hap.value.as_object().expect("controls");
            let sound = controls.get("s").and_then(|v| v.as_str()).expect("sound");
            let tokens: Vec<&str> = hap.context.iter().map(|(s, e)| &source[s..e]).collect();
            assert!(tokens.contains(&sound), "expected {sound} in {tokens:?}");
            sound
        })
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "hh", "sd"]);

    let layout =
        rustel_runtime::ui_events::visual_layout_with_live_numbers(source, Language::Tidal, 1, &[])
            .expect("visual layout");
    let marked: Vec<&str> = layout
        .ui_layout
        .mini_locations
        .iter()
        .map(|&(s, e)| &source[s..e])
        .collect();
    assert!(
        ["bd", "sd", "hh"].iter().all(|leaf| marked.contains(leaf)),
        "expected editor marks on every sound, got {marked:?}"
    );

    // A fault on the third line names no line, rather than line 1.
    let error = session
        .evaluate_as(
            "-- @title x\nd1 $ s \"bd\"\nd2 $ sund \"hh\"\n",
            Language::Tidal,
        )
        .expect_err("an unknown name");
    assert!(error.to_string().contains("sund"), "{error}");
    assert!(!error.to_string().contains(" - line "), "{error}");
}

#[test]
fn tidal_supports_do_where_let_if_tuples_cons_negatives_and_backticks() {
    let mut session = Session::new().expect("session");

    // Indented do block with let statement, hush (clears d3), and multiple lanes.
    session
        .evaluate_as(
            "d3 $ s \"cp\"\ndo\n  hush\n  let kick = \"bd*2\"\n  d1 $ s kick\n  d2 $ s \"hh*2\"\n",
            Language::Tidal,
        )
        .expect("evaluate indented do");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query do");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "bd", "hh", "hh"]);

    // Braced do block with arithmetic tempo calculation.
    session
        .evaluate_as(
            r#"do { setcps (120/60/4); d1 $ s "bd"; d2 $ s "sd" }"#,
            Language::Tidal,
        )
        .expect("evaluate braced do");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query braced do");
    assert_eq!(haps.len(), 2);

    // Inline and block where clauses plus multi-arg top-level let.
    session
        .evaluate_as(
            "let mk f pat = fast f $ s pat\nd1 $ mk n p # gain g\n  where\n    n = 2\n    p = \"bd\"\n    g = 0.7\nd2 $ s hat where hat = \"hh\"\n",
            Language::Tidal,
        )
        .expect("evaluate where and multi-arg let");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query where");
    assert_eq!(haps.len(), 3);
    let bd_gains: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("bd"))
        .filter_map(|h| h.value.as_object()?.get("gain")?.as_f64())
        .collect();
    assert_eq!(bd_gains, [0.7, 0.7]);

    // if/then/else, tuples (fst/snd and within), cons `:`, negative args, backtick infix.
    session
        .evaluate_as(
            r#"
              let pair = (0, 0.5)
              let chosen = if not False && 1 + 1 == 2 then "bd sd" else "cp"
              d1 $ within pair (fast 2) $ s chosen # pan (-0.5)
              d2 $ 2 `fast` (note (-12) # s "sawtooth")
              d3 $ stack (s "hh" : [s "rim"])
            "#,
            Language::Tidal,
        )
        .expect("evaluate sugar features");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query sugar");
    let bd_pans: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("bd"))
        .filter_map(|h| h.value.as_object()?.get("pan")?.as_f64())
        .collect();
    assert_eq!(bd_pans, [-0.5, -0.5]);
    let saw_notes: Vec<f64> = haps
        .iter()
        .filter(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("sawtooth"))
        .filter_map(|h| h.value.as_object()?.get("note")?.as_f64())
        .collect();
    assert_eq!(saw_notes, [-12.0, -12.0]);
    assert!(
        haps.iter()
            .any(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("hh"))
    );
    assert!(
        haps.iter()
            .any(|h| h.value.as_object().and_then(|m| m.get("s")?.as_str()) == Some("rim"))
    );

    // Negative parenthesized arguments negate values rather than forming right sections.
    session
        .evaluate_as(r#"d1 $ s "bd" # speed (-1) # pan (- 0.5)"#, Language::Tidal)
        .expect("evaluate negative control args");
    let neg_haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query negative control args");
    assert_eq!(neg_haps.len(), 1);
    let neg_obj = neg_haps[0].value.as_object().expect("control object");
    assert_eq!(neg_obj.get("speed").and_then(|v| v.as_f64()), Some(-1.0));
    assert_eq!(neg_obj.get("pan").and_then(|v| v.as_f64()), Some(-0.5));
}

#[test]
fn tidal_concat_joins_string_patterns_and_lists() {
    let mut session = Session::new().expect("session");

    // `"bd*2 " ++ "sn"` joins patterns (`bd` at 0 and 1/4, `sn` at 1/2), never `"bdsn"`.
    session
        .evaluate_as(r#"d1 $ s ("bd*2 " ++ "sn")"#, Language::Tidal)
        .expect("evaluate string pattern concat");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query string pattern concat");
    haps.sort_by_key(|h| h.part().begin);
    let sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    assert_eq!(sounds, ["bd", "bd", "sn"]);
    let onsets: Vec<Fraction> = haps.iter().map(|h| h.part().begin).collect();
    assert_eq!(
        onsets,
        [Fraction::ZERO, Fraction::new(1, 4), Fraction::new(1, 2)]
    );

    // Pattern-level `++` joins two sound patterns in sequence.
    session
        .evaluate_as(r#"d1 $ s "bd*2" ++ s "sn""#, Language::Tidal)
        .expect("evaluate pattern concat");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query pattern concat");
    haps.sort_by_key(|h| h.part().begin);
    let sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    assert_eq!(sounds, ["bd", "bd", "sn"]);

    // List `++` concatenates arrays.
    session
        .evaluate_as(
            r#"d1 $ stack ([s "bd"] ++ [s "sn", s "hh"])"#,
            Language::Tidal,
        )
        .expect("evaluate list concat");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query list concat");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "sn"]);
}

#[test]
fn tidal_supports_d1_through_d16_and_named_p_lanes() {
    let mut session = Session::new().expect("session");

    session
        .evaluate_as(
            r#"
              d1 $ s "cp"
              p 1 $ s "bd"
              d10 $ s "sd"
              d16 $ s "hh"
              p "perc" $ s "rim"
            "#,
            Language::Tidal,
        )
        .expect("evaluate d1..d16 and p lanes");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query lanes");
    let mut sounds: Vec<&str> = haps
        .iter()
        .filter_map(|h| h.value.as_object()?.get("s")?.as_str())
        .collect();
    sounds.sort_unstable();
    assert_eq!(sounds, ["bd", "hh", "rim", "sd"]);

    // Strudel scope does not expose Tidal's `d1`..`d16` before `initTidal()`,
    // and Strudel's own `p(...)` extension stays untouched.
    session
        .evaluate(
            r#"
              if (typeof d1 !== 'undefined' || typeof d16 !== 'undefined') {
                throw new Error('Tidal lane helpers leaked into Strudel global scope');
              }
              p(s("bd"), s("sd"))
            "#,
        )
        .expect("Strudel p(...) works and d1..d16 do not leak before initTidal");
    let strudel_p_haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query strudel p");
    assert_eq!(strudel_p_haps.len(), 2);

    session
        .evaluate(
            r#"
              await initTidal()
              d16(s("bd"))
            "#,
        )
        .expect("initTidal exposes d16");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query d16 via initTidal");
    assert_eq!(haps.len(), 1);
}

#[test]
fn tidal_theme_works_with_hash_and_as_function() {
    let mut session = Session::new().expect("session");

    // `# theme "<q1 q2>"` changes theme across cycles.
    session
        .evaluate_as(r#"d1 $ s "hh*4" # theme "<q1 q2>""#, Language::Tidal)
        .expect("evaluate # theme alternating cycles");
    assert_eq!(session.score_theme(), None);
    let c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(c0.len(), 4);
    assert_eq!(c1.len(), 4);
    for hap in &c0 {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
        assert_eq!(hap.ui_theme(), Some("q1"));
    }
    for hap in &c1 {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
        assert_eq!(hap.ui_theme(), Some("q2"));
    }

    // `# theme "z1 z2"` changes theme per event.
    session
        .evaluate_as(r#"d1 $ s "hh*4" # theme "z1 z2""#, Language::Tidal)
        .expect("evaluate # theme per event");
    assert_eq!(session.score_theme(), None);
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    haps.sort_by_key(|h| h.part().begin);
    assert_eq!(haps.len(), 4);
    let themes: Vec<Option<&str>> = haps.iter().map(|h| h.ui_theme()).collect();
    assert_eq!(themes, [Some("z1"), Some("z1"), Some("z2"), Some("z2")]);
    for hap in &haps {
        assert_eq!(
            hap.value.as_object().and_then(|m| m.get("s")?.as_str()),
            Some("hh")
        );
    }

    // `theme "<t1 t2>" $ s "hh*4"` applies theme as a function.
    session
        .evaluate_as(r#"d1 $ theme "<t1 t2>" $ s "hh*4""#, Language::Tidal)
        .expect("evaluate theme as function");
    assert_eq!(session.score_theme(), None);
    let c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert_eq!(c0.len(), 4);
    assert_eq!(c1.len(), 4);
    assert!(c0.iter().all(|h| h.ui_theme() == Some("t1")));
    assert!(c1.iter().all(|h| h.ui_theme() == Some("t2")));

    // Chained `#` after `# theme`, right section, and standalone `theme "paper"`.
    session
        .evaluate_as(
            r#"d1 $ s "hh*4" # theme "z1 z2" # gain 0.6"#,
            Language::Tidal,
        )
        .expect("evaluate # theme followed by # gain");
    let mut haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    haps.sort_by_key(|h| h.part().begin);
    assert_eq!(
        haps.iter().map(|h| h.ui_theme()).collect::<Vec<_>>(),
        [Some("z1"), Some("z1"), Some("z2"), Some("z2")]
    );
    assert!(
        haps.iter()
            .all(|h| h.value.as_object().and_then(|m| m.get("gain")?.as_f64()) == Some(0.6))
    );

    session
        .evaluate_as(
            r#"d1 $ every 2 (# theme "z1 z2") $ s "hh*4""#,
            Language::Tidal,
        )
        .expect("evaluate right-section # theme");
    let mut c0 = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("cycle 0");
    c0.sort_by_key(|h| h.part().begin);
    assert_eq!(
        c0.iter().map(|h| h.ui_theme()).collect::<Vec<_>>(),
        [Some("z1"), Some("z1"), Some("z2"), Some("z2")]
    );
    let c1 = session
        .query(Fraction::ONE, Fraction::int(2))
        .expect("cycle 1");
    assert!(c1.iter().all(|h| h.ui_theme().is_none()));

    session
        .evaluate_as("theme \"paper\"\nd1 $ s \"hh*4\"\n", Language::Tidal)
        .expect("evaluate standalone theme");
    assert_eq!(session.score_theme(), Some("paper"));

    // A patterned theme on its own line is rejected instead of sticking on one cycle.
    assert!(
        session
            .evaluate_as("theme \"<a a b>\"\nd1 $ s \"hh*4\"\n", Language::Tidal)
            .is_err()
    );
}

#[test]
fn tidal_list_functions_spread_their_list_as_the_library_call_does() {
    let count = |source: &str| {
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("evaluate");
        session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query")
            .len()
    };
    for (name, list) in [
        ("zip", r#""c4 d4", "e4 f4 g4""#),
        ("stackCenter", r#""bd sd cp", "hh hh""#),
        ("polymeter", r#""bd sd cp", "hh hh""#),
        ("stepcat", r#""bd sd cp", "hh hh", "cb""#),
        ("stepalt", r#""c4 d4", "e4 f4 g4""#),
        ("tour", r#""c4 d4", "e4 f4 g4""#),
    ] {
        assert_eq!(
            count(&format!("tidal`d1 $ s $ {name} [{list}]`")),
            count(&format!("$: s({name}({list}))")),
            "{name}"
        );
    }
}
