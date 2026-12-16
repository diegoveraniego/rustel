use rustel_core::Value;
use rustel_fraction::Fraction;
use rustel_supercollider::compile;
use rustel_supercollider::dsp::ScVoiceEngine;

#[test]
fn compiles_rich_ugens_and_renders_native_audio() {
    let src = r#"
        SynthDef(\rich, { |freq = 220, amp = 0.3, cutoff = 1400|
            var osc = VarSaw.ar(freq, 0, 0.3) + PMOsc.ar(freq, freq * 2, 1.5) * 0.3;
            var filt = MoogFF.ar(osc, cutoff, 2.2);
            var wet = CombL.ar(filt, 0.2, 0.04, 0.3) + FreeVerb.ar(filt, 0.25, 0.6, 0.4);
            var env = EnvGen.kr(Env.perc(0.01, 0.3), doneAction: 2);
            Out.ar(0, Pan2.ar(LeakDC.ar(wet) * env * amp, 0));
        }).add;
        Pbind(\instrument, \rich, \degree, Pseq([0, 2, 4, 7], inf), \scale, Scale.dorian, \dur, 0.25).play;
    "#;
    let compiled = compile(src).expect("compile rich UGen and pattern score");
    assert!(compiled.has_pattern);
    assert_eq!(compiled.programs.len(), 1);
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    engine.trigger_note(60.0, 0.5, 4800, true);
    let mut l = [0.0f32; 256];
    let mut r = [0.0f32; 256];
    engine.process_block(&mut l, &mut r);
    let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.01 && peak.is_finite(), "peak={peak}");
}

#[test]
fn compiles_pchain_pmono_pbindef_and_pkey() {
    let src = r#"
        SynthDef(\mono_bass, { |freq = 110, amp = 0.25, cutoff = 800|
            var sig = RLPF.ar(Saw.ar(freq), cutoff, 0.25);
            Out.ar(0, Pan2.ar(sig * amp, 0));
        }).add;
        Pdef(\bass, Pmono(\mono_bass, \degree, Pseq([0, 3, 5, 7], inf), \octave, 3, \dur, 0.25));
        Pbindef(\bass, \cutoff, Pkey(\degree) * 200 + 600);
        (Pbind(\ctranspose, 2) <> Pdef(\bass)).play;
    "#;
    let compiled = compile(src).expect("compile Pchain, Pmono, and Pbindef score");
    assert!(compiled.has_pattern);
    assert!(compiled.programs[0].mono);
}

#[test]
fn compiles_server_buses_buffers_and_routines() {
    let src = r#"
        s.waitForBoot {
            ~fxBus = Bus.audio(s, 2);
            ~buf = Buffer.sine1(s, [1, 0.5, 0.25]);
            ~srcGrp = Group.head(s);
            ~fxGrp = Group.after(~srcGrp);
            SynthDef(\tone, { |out = 0, freq = 220|
                Out.ar(out, Pan2.ar(Osc.ar(~buf, freq) * 0.25, 0));
            }).add;
            SynthDef(\fx, { |in = 2, out = 0|
                var sig = In.ar(in, 2);
                Out.ar(out, GVerb.ar(sig[0], 20, 1.5, 0.5) * 0.4 + sig);
            }).add;
            ~a = Synth(\tone, [\out, ~fxBus, \freq, 330], ~srcGrp);
            ~fx = Synth(\fx, [\in, ~fxBus, \out, 0], ~fxGrp);
            ~a.set(\freq, 440);
        };
    "#;
    let compiled = compile(src).expect("compile server buses, buffers, and routines");
    assert!(compiled.has_pattern);
    assert_eq!(compiled.buffer_requests.len(), 1);
    assert_eq!(compiled.programs.len(), 1);
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut l = [0.0f32; 512];
    let mut r = [0.0f32; 512];
    engine.process_block(&mut l, &mut r);
    let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05 && peak.is_finite(), "peak={peak}");
}

#[test]
fn compiles_jitlib_ndef_filter_routing_and_midi_osc() {
    let src = r#"
        Ndef(\src, { Saw.ar(110) * 0.25 });
        Ndef(\src).fadeTime = 1.5;
        Ndef(\fx, { |in| in });
        Ndef(\fx)[1] = \filter -> { |in| MoogFF.ar(in, 900, 1.8) };
        Ndef(\src) <>> Ndef(\fx);
        Ndef(\fx).play;
        MIDIdef.noteOn(\keys, { |vel, num| Synth(\default, [\freq, num.midicps]) });
        OSCdef(\ctrl, { |msg| Ndef(\fx).set(\cutoff, msg[1]) }, "/rustel/cutoff");
        ~net = NetAddr("127.0.0.1", 57120);
        ~net.sendMsg("/rustel/ping", 1);
    "#;
    let compiled = compile(src).expect("compile JITLib Ndef routing and MIDI/OSC");
    assert!(compiled.has_pattern);
    assert_eq!(compiled.midi_defs.len(), 1);
    assert_eq!(compiled.osc_defs.len(), 1);
}

#[test]
fn compiles_large_multivoice_synthdef_without_node_truncation() {
    let src = r#"
        SynthDef(\supersaw20, { |freq = 110, amp = 0.1, gate = 1|
            var detune = 1.03;
            var stack = {
                DelayN.ar(
                    Saw.ar(freq * ExpRand(detune, 1 / detune)),
                    0.01,
                    Rand(0, 0.01)
                )
            }.dup(20);
            var sig = (Splay.ar(stack) * 2.5).atan;
            var env = Env.asr(0.01, 1.0, 0.4).kr(2, gate);
            Out.ar(0, FreeVerb2.ar(sig[0], sig[1], 0.25, 0.8) * env * amp);
        }).add;
    "#;
    let compiled = compile(src).expect("compile 20-voice supersaw");
    assert_eq!(compiled.synth_defs.len(), 1);
    assert!(
        compiled.synth_defs[0].graph.nodes.len() > 200,
        "expected full 20-voice graph, got {} nodes",
        compiled.synth_defs[0].graph.nodes.len()
    );
}

#[test]
fn env_extra_times_does_not_panic_on_audio_thread() {
    let src = r#"
        SynthDef(\bad_env, { |freq = 220|
            var e = EnvGen.kr(Env([0, 1], [0.005, 0.005, 0.005]), doneAction: 2);
            Out.ar(0, SinOsc.ar(freq) * e);
        }).add;
        Pbind(\instrument, \bad_env, \dur, 0.25).play;
    "#;
    let compiled = compile(src).expect("compile extra-times Env");
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    engine.trigger_note(60.0, 0.8, 2400, true);
    let mut l = [0.0f32; 512];
    let mut r = [0.0f32; 512];
    for _ in 0..4 {
        engine.process_block(&mut l, &mut r);
    }
    assert!(l.iter().all(|s| s.is_finite()));
}

#[test]
fn pn_empty_seq_and_pseg_terminate_without_hanging() {
    let src = r#"
        Pbind(\degree, Pn(Pseq([], 1), inf), \dur, 0.25).play;
        Pbind(\degree, Pn(Pseg([0, 7], [0.5]), 2), \dur, 0.25).play;
    "#;
    let compiled = compile(src).expect("compile Pn(empty) and Pn(Pseg)");
    assert!(compiled.has_pattern);
}

#[test]
fn pclump_inf_and_nested_array_fill_are_bounded() {
    let clump_src = r#"Pbind(\degree, Pclump(inf, Pseq([0, 2, 4], 1)), \dur, 0.25).play;"#;
    let _ = compile(clump_src).expect("Pclump(inf) clamped cleanly");

    let fill_src = r#"var x = Array.fill(256, { |i| Array.fill(256, { |j| i + j }) });"#;
    let err = compile(fill_src).expect_err("nested Array.fill must hit evaluation budget");
    assert!(
        err.message.contains("limit"),
        "unexpected diagnostic: {}",
        err.message
    );
}

#[test]
fn sequential_closures_do_not_blow_up_exponentially() {
    let mut src = String::new();
    for i in 0..35 {
        src.push_str(&format!("var f{i} = {{ |x| x + {i} }};\n"));
    }
    src.push_str("{ SinOsc.ar(220) * 0.1 }.play;\n");
    let compiled = compile(&src).expect("35 sequential closures compile instantaneously");
    assert!(compiled.has_pattern);
}

#[test]
fn nested_pseq_and_pbindf_pkey_preserve_sc_semantics() {
    let src = r#"
        var base = Pbind(\degree, Pseq([Pseq([0, 2], 1), Pseq([4, 7], 1)], 1), \dur, 0.25);
        Pbindf(base, \degree, Pkey(\degree) + 12).play;
    "#;
    let compiled = compile(src).expect("compile nested Pseq + Pbindf");
    assert!(compiled.has_pattern);
    let mut haps = compiled.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 4),
    );
    haps.sort_by_key(|h| h.part().begin);
    let notes: Vec<f64> = haps
        .iter()
        .filter_map(|h| match h.value.as_object()?.get("note") {
            Some(Value::F64(n)) => Some(*n),
            _ => None,
        })
        .collect();
    // Scale.major degrees [0,2,4,7] + 12 degrees -> 4 distinct ascending MIDI notes: [81, 84, 88, 93]
    assert_eq!(notes, vec![81.0, 84.0, 88.0, 93.0]);
}

#[test]
fn out_kr_is_silent_on_speakers_and_control_bus_preserves_hz() {
    let src = r#"
        ~cb = Bus.control(s, 1);
        SynthDef(\lfo, { |out = 0|
            Out.kr(out, DC.kr(880));
        }).add;
        SynthDef(\tone, { |cIn = 0|
            var f = In.kr(cIn);
            Out.ar(0, SinOsc.ar(f) * 0.25);
        }).add;
        ~g1 = Group.head(s);
        ~g2 = Group.after(~g1);
        Synth.head(~g1, \lfo, [\out, ~cb]);
        Synth.tail(~g2, \tone, [\cIn, ~cb]);
    "#;
    let compiled = compile(src).expect("compile control bus + Synth.head/tail");
    assert!(compiled.has_pattern);
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut l = [0.0f32; 512];
    let mut r = [0.0f32; 512];
    engine.process_block(&mut l, &mut r);
    // Count zero-crossings to confirm ~880 Hz (not 64 Hz clamped!) and no DC offset from Out.kr.
    let mean: f32 = l.iter().sum::<f32>() / l.len() as f32;
    assert!(
        mean.abs() < 0.05,
        "Out.kr leaked DC into speakers: mean={mean}"
    );
    let mut crossings = 0usize;
    for w in l.windows(2) {
        if (w[0] <= 0.0 && w[1] > 0.0) || (w[0] >= 0.0 && w[1] < 0.0) {
            crossings += 1;
        }
    }
    // 880 Hz over 512/48000s = ~9.38 cycles -> ~18-19 zero crossings (64 Hz would be ~1-2).
    assert!(
        crossings >= 15,
        "control bus frequency should be ~880 Hz (~18 crossings), got {crossings}"
    );
}

#[test]
fn dry_and_send_and_deferred_pdef_and_lfpulse_unipolar() {
    let src = r#"
        ~rev = Bus.audio(s, 2);
        SynthDef(\drysend, { |freq = 300|
            var sig = SinOsc.ar(freq) * LFPulse.kr(4) * 0.25;
            Out.ar(0, Pan2.ar(sig, 0));
            Out.ar(~rev, Pan2.ar(sig * 0.3, 0));
        }).add;
        Pdef(\later).play;
        Pdef(\later, Pbind(\instrument, \drysend, \dur, 0.5));
        Pdef(\never_defined).play;
    "#;
    let compiled = compile(src).expect("compile dry+send + deferred Pdef + LFPulse");
    assert!(compiled.has_pattern);
    // Only the resolved `later` Pdef should have produced a playable program (not `never_defined`).
    assert_eq!(compiled.programs.len(), 1);
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    engine.trigger_note(60.0, 1.0, 2400, true);
    let mut l = [0.0f32; 256];
    let mut r = [0.0f32; 256];
    engine.process_block(&mut l, &mut r);
    let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(
        peak > 0.05,
        "dry Out.ar(0) must be audible alongside Out.ar(~rev), peak={peak}"
    );
}

#[test]
fn persistent_synth_respects_initial_freq_and_linen_finishes() {
    let src = r#"
        SynthDef(\linen_tone, { |freq = 440|
            var e = EnvGen.kr(Env.linen(0.002, 0.004, 0.002), doneAction: 2);
            Out.ar(0, SinOsc.ar(freq) * e * 0.3);
        }).add;
        Synth(\linen_tone, [\freq, 1000]);
    "#;
    let compiled = compile(src).expect("compile persistent Synth with freq + Env.linen");
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut l1 = [0.0f32; 256];
    let mut r1 = [0.0f32; 256];
    engine.process_block(&mut l1, &mut r1);
    // First 256 samples (~5.3ms) should have audible ~1000 Hz audio (~10 crossings)
    let mut crossings = 0usize;
    for w in l1.windows(2) {
        if (w[0] <= 0.0 && w[1] > 0.0) || (w[0] >= 0.0 && w[1] < 0.0) {
            crossings += 1;
        }
    }
    assert!(
        crossings >= 8,
        "expected ~1000 Hz (~10 crossings), got {crossings}"
    );
    // After ~16ms more, Env.linen (8ms total) must have finished (doneAction: 2).
    let mut l2 = [0.0f32; 512];
    let mut r2 = [0.0f32; 512];
    engine.process_block(&mut l2, &mut r2);
    l2.fill(0.0);
    r2.fill(0.0);
    engine.process_block(&mut l2, &mut r2);
    let tail_peak = l2.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(
        tail_peak < 1e-5,
        "Env.linen must finish and go silent, tail_peak={tail_peak}"
    );
}

#[test]
fn lfpulse_range_is_unipolar_and_synthdef_default_freq_and_pdef_redef_work() {
    // N3: LFPulse.kr(10).range(200, 400) must visit ~200 (low half) AND ~400 (high half).
    let src = r#"
        { LFPulse.kr(480).range(0.0, 1.0) }.play;
    "#;
    let compiled = compile(src).expect("compile LFPulse.range");
    let mut engine = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut l = [0.0f32; 256];
    let mut r = [0.0f32; 256];
    engine.process_block(&mut l, &mut r);
    let min_v = l.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = l.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(
        min_v < 0.05 && max_v > 0.95,
        "LFPulse.range(0,1) should span [0,1], got [{min_v}, {max_v}]"
    );

    // D-H2: SynthDef default `|freq = 1000|` applies on `Synth(\x)` without explicit freq arg.
    let def_src = r#"
        SynthDef(\hi, { |freq = 1000| Out.ar(0, SinOsc.ar(freq) * 0.25); }).add;
        Synth(\hi);
    "#;
    let def_compiled = compile(def_src).expect("compile default freq");
    let mut def_engine = ScVoiceEngine::new(&def_compiled.programs[0], 48_000.0);
    let mut dl = [0.0f32; 256];
    let mut dr = [0.0f32; 256];
    def_engine.process_block(&mut dl, &mut dr);
    let crossings = dl
        .windows(2)
        .filter(|w| (w[0] <= 0.0 && w[1] > 0.0) || (w[0] >= 0.0 && w[1] < 0.0))
        .count();
    assert!(
        crossings >= 8,
        "default freq=1000 Hz should give ~10 crossings, got {crossings}"
    );

    // S-H9: redefining Pdef(\x, ...) AFTER Pdef(\x, ...).play plays the updated definition.
    let redef_src = r#"
        Pdef(\x, Pbind(\midinote, 60, \dur, 1)).play;
        Pdef(\x, Pbind(\midinote, 72, \dur, 1));
    "#;
    let redef_compiled = compile(redef_src).expect("compile Pdef redefinition");
    let haps = redef_compiled.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let first_note = haps
        .iter()
        .filter_map(|h| match h.value.as_object()?.get("note") {
            Some(Value::F64(n)) => Some(*n),
            _ => None,
        })
        .next();
    assert_eq!(
        first_note,
        Some(72.0),
        "redefined Pdef must play MIDI 72, not 60"
    );

    // N2: 60-beat loop must not drift (15 cycles = 60 beats -> exactly 60 events in [0, 15)).
    let long_src = r#"
        Pbind(\degree, Pseq([0], 60), \dur, 1).play;
    "#;
    let long_compiled = compile(long_src).expect("compile 60-beat loop");
    let long_haps = long_compiled.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(15, 1),
    );
    assert_eq!(
        long_haps.len(),
        60,
        "60-beat loop must span exactly 15 cycles (60 events), got {}",
        long_haps.len()
    );
}

#[test]
fn captures_postln_postf_and_server_post_window_lines() {
    let src = r#"
        s.waitForBoot {
            "hello supercollider".postln;
            var freq = 440;
            "freq = % Hz".postf(freq);
            SynthDef(\bell, { |freq = 440| Out.ar(0, SinOsc.ar(freq) * 0.2); }).add;
            Synth(\bell, [\freq, 330]);
            [1, 2, 3].postln;
        };
    "#;
    let compiled = compile(src).expect("compile post window example");
    assert!(
        compiled
            .post_lines
            .iter()
            .any(|l| l.contains("Booting server")),
        "expected boot line: {:?}",
        compiled.post_lines
    );
    assert!(
        compiled
            .post_lines
            .iter()
            .any(|l| l == "hello supercollider"),
        "expected postln output: {:?}",
        compiled.post_lines
    );
    assert!(
        compiled.post_lines.iter().any(|l| l == "freq = 440 Hz"),
        "expected postf output: {:?}",
        compiled.post_lines
    );
    assert!(
        compiled
            .post_lines
            .iter()
            .any(|l| l == "-> a SynthDef('bell')"),
        "expected SynthDef post: {:?}",
        compiled.post_lines
    );
    assert!(
        compiled.post_lines.iter().any(|l| l == "[ 1, 2, 3 ]"),
        "expected array postln: {:?}",
        compiled.post_lines
    );
}

#[test]
fn env_var_done_freeself_mix_fill_concat_pexprand_and_pipe_args_compile() {
    let src = r#"
        var notes = [60, 62, 64] ++ [67, 69, 72];
        ("Notes: " ++ notes.size).postln;

        SynthDef(\organKeys, { |freq=220 amp=0.2 gate=1 cutoff=1400 out=0|
            var env = Env.adsr(0.01, 0.2, 0.5, 0.3);
            var eg = EnvGen.kr(env, gate, doneAction: Done.freeSelf);
            var harm = Mix.fill(4, { |i|
                SinOsc.ar(freq * (i + 1), 0, 1 / (i + 1))
            });
            var sig = RLPF.ar(harm, cutoff, 0.4, amp * 0.4);
            Out.ar(out, Pan2.ar(sig * eg, 0));
        }).add;

        Pbind(
            \instrument, \organKeys,
            \midinote, Pseq(notes, inf),
            \cutoff, Pexprand(500, 2800, inf),
            \dur, 0.25
        ).play;
    "#;
    let compiled = compile(src).expect("compile idiomatic synthdef and pbind");
    assert!(compiled.has_pattern);
    assert!(
        compiled.post_lines.iter().any(|l| l == "Notes: 6"),
        "expected ++ string concat output: {:?}",
        compiled.post_lines
    );
    // Verify Pexprand produced finite cutoff values strictly inside [500, 2800].
    let haps = compiled.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    assert!(!haps.is_empty());
    let mut saw_cutoff = false;
    for h in &haps {
        if let Value::Object(map) = &h.value {
            for (k, v) in map {
                if k.starts_with("_sc_p_")
                    && let Value::F64(val) = v
                    && *val >= 500.0
                    && *val <= 2800.0
                {
                    saw_cutoff = true;
                }
            }
        }
    }
    assert!(saw_cutoff, "expected Pexprand cutoff in [500, 2800]");
}

#[test]
fn ndef_and_pdef_stop_silence_proxies() {
    let ndef_stopped = compile(
        r#"
        Ndef(\drone, { SinOsc.ar(220) * 0.2 ! 2 }).play;
        Ndef(\drone).stop;
        "#,
    )
    .expect("compile stopped ndef");
    assert!(
        !ndef_stopped.has_pattern,
        "Ndef.stop must deactivate persistent playback"
    );

    let pdef_stopped = compile(
        r#"
        Pdef(\lead, Pbind(\midinote, Pseq([60, 64, 67], inf), \dur, 0.25)).play;
        Pdef(\lead).stop;
        "#,
    )
    .expect("compile stopped pdef");
    assert!(
        !pdef_stopped.has_pattern,
        "Pdef.stop must suppress scheduled pattern playback"
    );
}

#[test]
fn splay_honors_level_and_pan2_is_equal_power() {
    let splay_prog = compile(
        r#"
        {
            var sig = Saw.ar([220, 221, 330, 331.5]);
            Splay.ar(sig, 0.6, 0.15, 0.0);
        }.play;
        "#,
    )
    .expect("compile splay");
    let mut engine = ScVoiceEngine::new(&splay_prog.programs[0], 48_000.0);
    let mut l = vec![0.0f32; 2048];
    let mut r = vec![0.0f32; 2048];
    engine.process_block(&mut l, &mut r);
    let peak = l.iter().chain(r.iter()).fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(
        peak > 0.05 && peak < 0.35,
        "Splay level=0.15 must not clip to full scale, peak={peak}"
    );

    let pan_prog = compile("{ Pan2.ar(DC.ar(1.0), 1.0, 1.0) }.play;").expect("compile pan2");
    let mut pan_engine = ScVoiceEngine::new(&pan_prog.programs[0], 48_000.0);
    let mut pl = [0.0f32; 64];
    let mut pr = [0.0f32; 64];
    pan_engine.process_block(&mut pl, &mut pr);
    assert!(
        pl[63].abs() < 1e-4,
        "hard-right Pan2 left channel must be silent, got {}",
        pl[63]
    );
    assert!(
        (pr[63] - 1.0).abs() < 1e-3,
        "hard-right Pan2 right channel must be unity (equal power), got {}",
        pr[63]
    );
}

#[test]
fn patterns_chords_rests_methods_and_event_pseq_work() {
    let chord_and_rest = compile(
        r#"
        Pbind(
            \midinote, Pseq([[60, 64, 67], \rest, [62, 65, 69]], 1) + 12,
            \dur, 1.0
        ).play;
        "#,
    )
    .expect("compile chord arithmetic + rest preservation");
    let haps = chord_and_rest.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let mut notes: Vec<i32> = haps
        .iter()
        .filter_map(|h| match &h.value {
            Value::Object(m) => match m.get("note") {
                Some(Value::F64(n)) => Some(n.round() as i32),
                _ => None,
            },
            _ => None,
        })
        .collect();
    notes.sort();
    assert_eq!(
        notes,
        vec![72, 74, 76, 77, 79, 81],
        "chords must broadcast +12 and keep \\rest silent"
    );

    let advanced_streams = compile(
        r#"
        Pbind(
            \scale, Scale.whole,
            \degree, Pslide([0, 1, 2, 3, 4], 2, 3, 1, 0).trace,
            \amp, Pgauss(0.2, 0.04, inf).clip(0.05, 0.4),
            \dur, Pconst(4.0, Prorate(0.6, Pseq([0.5, 1.0], inf)))
        ).play;
        "#,
    )
    .expect("compile Pslide + Pgauss + Pconst + Prorate + Scale.whole + .trace");
    assert!(advanced_streams.has_pattern);
    let adv_haps = advanced_streams.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    assert!(
        adv_haps.len() >= 4,
        "expected events from Pslide/Pconst/Prorate, got {}",
        adv_haps.len()
    );

    let laced_and_filtered = compile(
        r#"
        Pbind(
            \midinote, Ppatlace([Pseq([60, 62, 64], inf), Pseq([72, 74, 76], inf)], inf)
                .collect({ |x| (x > 70).if({ x - 12 }, { x }) })
                .select({ |x| (x % 2) == 0 })
                .drop(1)
                .fin(4),
            \dur, 0.5
        ).play;
        "#,
    )
    .expect("compile Ppatlace + collect + .if + select + mod + drop + fin");
    let laced_haps = laced_and_filtered.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    assert_eq!(laced_haps.len(), 4, "expected 4 events from .fin(4)");

    let walk_clutch_if = compile(
        r#"
        Pbind(
            \degree, Pwalk([0, 2, 4, 5, 7], Pseq([1, 2], inf), Pseq([1, -1], inf), 0),
            \octave, Pclutch(Pseq([4, 5], inf), Pseq([1, 0, 1, 0], inf)),
            \amp, Pif(Pkey(\degree) > 3, 0.3, 0.15),
            \cutoff, Pseg(Pseq([300, 2400], inf), Pseq([2, 2], inf), \exp),
            \dur, 0.5
        ).play;
        "#,
    )
    .expect(r"compile Pwalk + Pclutch + Pif + Pseg(Pseq, \exp)");
    assert!(walk_clutch_if.has_pattern);

    let sectioned = compile(
        r#"
        var secA = Pfindur(2, Pbind(\midinote, Pseq([60, 62], inf), \dur, 1.0));
        var secB = Pfindur(2, Pbind(\midinote, Pseq([72, 74], inf), \dur, 1.0));
        Pdef(\song, Pseq([secA, secB], inf)).play;
        "#,
    )
    .expect("compile event-pattern Pseq inside Pdef");
    let sec_haps = sectioned.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let mut sec_notes: Vec<i32> = sec_haps
        .iter()
        .filter_map(|h| match &h.value {
            Value::Object(m) => match m.get("note") {
                Some(Value::F64(n)) => Some(n.round() as i32),
                _ => None,
            },
            _ => None,
        })
        .collect();
    sec_notes.sort();
    assert_eq!(
        sec_notes,
        vec![60, 62, 72, 74],
        "event-pattern Pseq must concatenate secA and secB cleanly"
    );
}

#[test]
fn sclang_idioms_control_flow_proxyspace_ndef_set_and_chord_events_work() {
    let idioms = compile(
        r#"
        var evens = (0, 2..10);
        var weights = [3, 2, 1].normalizeSum;
        var mode = switch(\dorian,
            \major, { 0 },
            \dorian, { 2 },
            { 7 }
        );
        var tier = case(
            { mode < 1 }, { 10 },
            { mode == 2 }, { 20 },
            { 30 }
        );
        var acc = 0;
        var k = 0;
        while({ k < 4 }, {
            acc = acc + evens[k];
            k = k + 1;
        });
        evens[0] = 12;
        var sum = 0;
        3.do({ |i| sum = sum + i });
        (mode == 2).if({ "branch ok".postln }, { "branch bad".postln });
        ("evens=" ++ evens.first ++ " tier=" ++ tier ++ " acc=" ++ acc ++ " sum=" ++ sum).postln;

        ProxySpace.push(s);
        ~pad = { |freq=110, cutoff=1200|
            RLPF.ar(Saw.ar(freq * [0.998, 1.002]), cutoff, 0.3) * 0.2
        };
        ~pad.fadeTime = 0.5;
        ~pad.set(\freq, 165, \cutoff, 1800);
        ~pad[1] = \filter -> { |in| FreeVerb.ar(in, 0.25, 0.7, 0.4) };
        ~pad.play;

        Ndef(\lead, { |freq=220, amp=0.2|
            SinOsc.ar(freq) * amp ! 2
        });
        Ndef(\lead)[1] = \set -> Pbind(
            \scale, Scale.dorian,
            \degree, Pwrand([0, 2, 4], weights, inf),
            \dur, 0.5
        );

        (degree: [0, 2, 4], scale: Scale.dorian, octave: 4, strum: 0.05, dur: 1.0).play;
        "#,
    )
    .expect("compile sclang idioms");

    assert!(idioms.has_pattern);
    assert!(
        idioms.post_lines.iter().any(|l| l == "branch ok"),
        "expected .if true branch: {:?}",
        idioms.post_lines
    );
    assert!(
        idioms
            .post_lines
            .iter()
            .any(|l| l == "evens=12 tier=20 acc=12 sum=3"),
        "expected stepped range, switch, case, while, index assign, and .do results: {:?}",
        idioms.post_lines
    );
    // Verify ~pad.set(\freq, 165, \cutoff, 1800) reached the persistent node params.
    let has_pad_params = idioms.programs.iter().any(|prog| {
        prog.persistent_nodes.iter().any(|node| {
            node.name.as_deref() == Some("pad")
                && node
                    .params
                    .iter()
                    .any(|(k, v)| k == "freq" && (*v - 165.0).abs() < 1e-6)
                && !node.filters.is_empty()
        })
    });
    assert!(
        has_pad_params,
        "expected ProxySpace ~pad.set params and filter on persistent node"
    );
    // Verify chord Event expanded all 3 notes [48, 51, 55] (C3, Eb3, G3 in Dorian oct 4 -> 48, 51, 55).
    let haps = idioms.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let notes: Vec<i32> = haps
        .iter()
        .filter_map(|h| match &h.value {
            Value::Object(m) => match m.get("note") {
                Some(Value::F64(n)) => Some(n.round() as i32),
                _ => None,
            },
            _ => None,
        })
        .collect();
    for expected in [48, 51, 55] {
        assert!(
            notes.contains(&expected),
            "expected chord event note {expected} in {notes:?}"
        );
    }
}

#[test]
fn rejects_gibberish_and_unknown_methods_in_pfunc_and_pbind() {
    let base_synth = r#"
        SynthDef(\ping, { |out=0, freq=220, pan=0, amp=0.2|
            var env = EnvGen.kr(Env.perc(0.005, 0.2), doneAction: 2);
            Out.ar(out, Pan2.ar(SinOsc.ar(freq) * env * amp, pan));
        }).add;
    "#;
    let bad_cases = [
        (
            "gibberish tokens in Pfunc #{}",
            r#"Pbind(\instrument, \ping, \pan, Pfunc #{ 0.7.raqwdwqdl qwldk lqwkd }, \dur, 0.25).play;"#,
        ),
        (
            "unknown method in Pfunc #{}",
            r#"Pbind(\instrument, \ping, \pan, Pfunc #{ 0.7.raqwdwqdl }, \dur, 0.25).play;"#,
        ),
        (
            "undefined identifier in Pfunc",
            r#"Pbind(\instrument, \ping, \pan, Pfunc { qwldk }, \dur, 0.25).play;"#,
        ),
        (
            "missing semicolon in Pfunc block",
            r#"Pbind(\instrument, \ping, \pan, Pfunc { 0.5 foo bar }, \dur, 0.25).play;"#,
        ),
        (
            "unknown method directly in Pbind",
            r#"Pbind(\instrument, \ping, \pan, 0.7.raqwdwqdl, \dur, 0.25).play;"#,
        ),
        (
            "unknown pattern class in Pbind",
            r#"Pbind(\instrument, \ping, \pan, Pbogus(1, 2), \dur, 0.25).play;"#,
        ),
    ];
    for (label, snippet) in bad_cases {
        let src = format!("{base_synth}\n{snippet}");
        let err = compile(&src)
            .err()
            .unwrap_or_else(|| panic!("{label} must fail compilation"));
        assert!(
            !err.message.is_empty(),
            "{label} diagnostic message must be non-empty"
        );
    }

    // Valid Pfunc expressions with real SC methods must still compile and evaluate.
    let valid = format!(
        "{base_synth}\n{}",
        r#"
        Pbind(
            \instrument, \ping,
            \degree, Pseq([0, 2, 4, 7], inf),
            \pan, Pfunc #{ 0.7.rand2 },
            \amp, Pfunc { |ev| (ev[\degree] + 1).linlin(1, 8, 0.1, 0.3) },
            \dur, 0.25
        ).play;
        "#
    );
    let compiled = compile(&valid).expect("valid Pfunc should compile");
    assert!(compiled.has_pattern);
}

#[test]
fn bus_targeted_fx_attachment_keeps_unrelated_synths_and_ndef_chains_clean() {
    let src = r#"
        ~fxBus = Bus.audio(s, 2);
        SynthDef(\kick, { |out=0, amp=0.4|
            Out.ar(out, SinOsc.ar(55) * Env.perc(0.001, 0.2).ar(2) * amp ! 2);
        }).add;
        SynthDef(\lead, { |out=0, freq=220, amp=0.2|
            Out.ar(out, Saw.ar(freq) * Env.perc(0.005, 0.2).ar(2) * amp ! 2);
        }).add;
        SynthDef(\dubfx, { |inBus=0, out=0|
            var dry = In.ar(inBus, 2);
            Out.ar(out, FreeVerb2.ar(dry[0], dry[1], 0.4, 0.7, 0.4));
        }).add;
        Synth.tail(nil, \dubfx, [\inBus, ~fxBus, \out, 0]);
        Ndef(\src, { SinOsc.ar(110) * 0.2 ! 2 });
        Ndef(\filt, { RLPF.ar(\in.ar([0, 0]), 800, 0.3) }).play;
        Ndef(\src) <>> Ndef(\filt);
        Pbind(\instrument, \kick, \dur, 1.0).play;
        Pbind(\instrument, \lead, \out, ~fxBus, \dur, 0.5).play;
    "#;
    let compiled = compile(src).expect("compile mixed bus FX + Ndef chain");
    let kick_idx = compiled
        .program_names
        .iter()
        .position(|n| n == "kick")
        .expect("kick program");
    let lead_idx = compiled
        .program_names
        .iter()
        .position(|n| n == "lead")
        .expect("lead program");
    assert!(
        compiled.programs[kick_idx].persistent_nodes.is_empty(),
        "kick writes bus 0 and must NOT inherit private-bus dubfx or Ndef chain, got {}",
        compiled.programs[kick_idx].persistent_nodes.len()
    );
    assert_eq!(
        compiled.programs[lead_idx].persistent_nodes.len(),
        1,
        "lead writes ~fxBus and must inherit ONLY dubfx (not Ndef chain)"
    );
    let standalone_count = compiled
        .programs
        .iter()
        .filter(|p| p.synth_def.is_none() && !p.persistent_nodes.is_empty())
        .count();
    assert_eq!(
        standalone_count, 1,
        "Ndef(\\src) <>> Ndef(\\filt) must remain in its own single standalone persistent engine"
    );
}

#[test]
fn sendmsg_snew_asarray_custom_sort_and_proxyspace_pbind_work() {
    let src = r#"
        SynthDef(\tone, { |out=0, freq=220, amp=0.2|
            Out.ar(out, SinOsc.ar(freq) * amp ! 2);
        }).add;
        var pairs = [[2, 330], [1, 220], [3, 440]];
        var sorted = pairs.asArray.sort({ |a, b| a[0] < b[0] });
        var freqs = sorted.flop[1];
        ("sorted=" ++ freqs[0] ++ "," ++ freqs[2]).postln;
        s.sendMsg("/s_new", "tone", -1, 0, 0, \freq, freqs[0], \amp, 0.25);
    "#;
    let compiled = compile(src).expect("compile sendMsg /s_new + asArray + custom sort");
    assert!(
        compiled.post_lines.iter().any(|l| l == "sorted=220,440"),
        "expected sorted=220,440, got {:?}",
        compiled.post_lines
    );
    assert!(
        compiled.has_pattern && !compiled.programs.is_empty(),
        "s.sendMsg(\"/s_new\", ...) must spawn audible persistent synth"
    );
    let mut eng = ScVoiceEngine::new(&compiled.programs[0], 48_000.0);
    let mut l = vec![0.0f32; 2048];
    let mut r = vec![0.0f32; 2048];
    eng.process_block(&mut l, &mut r);
    let pk = l.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    assert!(
        pk > 0.1,
        "s.sendMsg /s_new synth must render audio, pk={pk}"
    );

    let ps_src = r#"
        SynthDef(\blip, { |out=0, freq=220, amp=0.2|
            Out.ar(out, SinOsc.ar(freq) * Env.perc(0.002, 0.08).ar(2) * amp ! 2);
        }).add;
        p = ProxySpace.push(s);
        ~out.play;
        ~fish = Pbind(\instrument, \blip, \degree, Pseq([0, 4, 7], inf), \dur, 0.25);
        ~out = ~fish;
    "#;
    let ps_comp = compile(ps_src).expect("compile ProxySpace ~out = ~fish Pbind");
    assert!(
        ps_comp.has_pattern,
        "ProxySpace ~out = ~fish must emit pattern"
    );
}

#[test]
fn sclang_stdlib_methods_slicing_case_for_and_closure_value_work() {
    let src = r#"
        var deg = 180.degrad.round(0.01);
        var tr = 3.7.trunc(0.5);
        var md = (-1).mod(4);
        var ex = 12.excess(10);
        var sc = 0.25.scurve;
        var bi = 0.5.bilin(0, -1, 1, 10, 0, 100);
        var lc = 0.5.lincurve(0, 1, 0, 10, 4).round(0.01);
        var cl = 5.curvelin(0, 10, 0, 1, 4).round(0.01);
        var np = 13.nextPowerOfTwo;
        var fc = 5.factorial;
        var pr = 4.nthPrime;
        var hy = 3.hypot(4);
        var dk = 4.degreeToKey([0, 2, 4, 5, 7, 9, 11], 12);
        var kd = 7.keyToDegree([0, 2, 4, 5, 7, 9, 11], 12);
        var fl = [[1, 2], [3, [4, 5]]].flat.sum;
        var nm = [1, 2, 4].normalize(0, 10).sum.round(0.01);
        var mi = [5, 2, 8, 1, 9].minIndex;
        var mx = [5, 2, 8, 1, 9].maxIndex;
        var dt = [1, 3, 6, 8].detect({ |x| x > 4 });
        var ct = [1, 3, 6, 8, 2].count({ |x| x > 3 });
        var an = if([1, 3, 6].any({ |x| x > 5 }), { 1 }, { 0 });
        var ev = if([2, 4, 6].every({ |x| x > 1 }), { 1 }, { 0 });
        var fb = Array.fib(6, 1, 1).sum;
        var fa = [10, 20, 30].foldAt(3);
        var ba = [10, 20, 30].blendAt(0.5);
        var sl = [10, 20, 30, 40, 50][1..3].sum;
        var cs = case { 1 > 2 } { 10 } { 3 > 2 } { 42 } { 99 };
        var fr = { var s = 0; for(1, 5, { |i| s = s + i }); s }.value;
        var fby = { var s = 0; forBy(0, 10, 2, { |i| s = s + i }); s }.value;
        var wh = { var i = 0, s = 0; while({ i < 5 }, { i = i + 1; s = s + i }); s }.value;
        "res=%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%".postf(
            deg, tr, md, ex, sc, bi, lc, cl, np, fc, pr, hy, dk, kd,
            fl, nm, mi, mx, dt, ct, an, ev, fb, fa, ba, sl, cs, fr, fby, wh
        );
        { SinOsc.ar(220) * 0.1 ! 2 }.play;
    "#;
    let compiled = compile(src).expect("compile sclang stdlib methods");
    let want = "res=3.14/3.5/3/2/0.1562/55/1.19/0.83/16/120/11/5/7/4/15/13.33/3/4/6/2/1/1/32/20/15/90/42/15/30/15";
    assert!(
        compiled.post_lines.iter().any(|l| l == want),
        "expected {want}, got {:?}",
        compiled.post_lines
    );
}

#[test]
fn scale_tuning_and_microtonal_pbind_preserve_exact_pitches() {
    let src = r#"
        SynthDef(\ping, { |out=0, freq=220, amp=0.2|
            Out.ar(out, SinOsc.ar(freq) * Env.perc(0.002, 0.05).ar(2) * amp ! 2);
        }).add;
        ~sc = Scale.bhairav.tuning_(Tuning.just);
        Pbind(\instrument, \ping, \scale, ~sc, \octave, 4, \degree, Pseq([0, 2, 4], 1), \dur, 0.25).play;
    "#;
    let compiled = compile(src).expect("compile just-tuned Scale in Pbind");
    let events = compiled.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let freqs: Vec<f64> = events
        .iter()
        .filter_map(|h| h.value.get("freq").and_then(rustel_core::Value::as_f64))
        .collect();
    assert_eq!(
        freqs.len(),
        3,
        "expected 3 just-intonation notes, got {freqs:?}"
    );
    assert!((freqs[0] - 130.8128).abs() < 0.05, "C3 freq={}", freqs[0]);
    assert!((freqs[1] - 163.516).abs() < 0.05, "JI E3 freq={}", freqs[1]);
    assert!((freqs[2] - 196.219).abs() < 0.05, "JI G3 freq={}", freqs[2]);

    let src_19 = r#"
        SynthDef(\ping, { |out=0, freq=220, amp=0.2|
            Out.ar(out, SinOsc.ar(freq) * Env.perc(0.002, 0.05).ar(2) * amp ! 2);
        }).add;
        Pbind(
            \instrument, \ping,
            \scale, Scale.new([0, 4, 7, 11, 15], 19, Tuning.et(19)),
            \octave, 4,
            \degree, Pseq([0, 1, 2], 1),
            \dur, 0.25
        ).play;
    "#;
    let comp_19 = compile(src_19).expect("compile 19-EDO custom Scale.new in Pbind");
    let ev19 = comp_19.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let f19: Vec<f64> = ev19
        .iter()
        .filter_map(|h| h.value.get("freq").and_then(rustel_core::Value::as_f64))
        .collect();
    assert_eq!(f19.len(), 3);
    assert!((f19[0] - 130.8128).abs() < 0.05, "19edo 0={}", f19[0]);
    assert!((f19[1] - 151.3648).abs() < 0.05, "19edo 4={}", f19[1]);
    assert!((f19[2] - 168.8713).abs() < 0.05, "19edo 7={}", f19[2]);

    let src_spo = r#"
        SynthDef(\ping, { |out=0, freq=220, amp=0.2|
            Out.ar(out, SinOsc.ar(freq) * Env.perc(0.002, 0.05).ar(2) * amp ! 2);
        }).add;
        Pbind(\instrument, \ping, \note, Pseq([0, 4, 7], 1), \stepsPerOctave, 19, \octave, 4, \dur, 0.25).play;
    "#;
    let comp_spo = compile(src_spo).expect("compile stepsPerOctave 19 Pbind");
    let ev_spo = comp_spo.pattern.query_arc(
        rustel_fraction::Fraction::new(0, 1),
        rustel_fraction::Fraction::new(1, 1),
    );
    let f_spo: Vec<f64> = ev_spo
        .iter()
        .filter_map(|h| h.value.get("freq").and_then(rustel_core::Value::as_f64))
        .collect();
    assert_eq!(f_spo.len(), 3);
    assert!((f_spo[1] - 151.3648).abs() < 0.05, "spo19 4={}", f_spo[1]);
    assert!((f_spo[2] - 168.8713).abs() < 0.05, "spo19 7={}", f_spo[2]);
}

#[test]
fn string_dict_event_set_array_and_number_stdlib_work() {
    let src = r#"
        var s1 = "hello".toUpper;
        var s2 = "WORLD".toLower;
        var s3 = "a,b,c".split($,).size;
        var s4 = if("supercollider".contains("coll"), { 1 }, { 0 });
        var s5 = "a-b-c".replace("-", "_");
        var s6 = "42".asInteger + "3.5".asFloat;
        var s7 = "x=% y=%".format(10, 20);
        var s8 = \kick.asString.size;
        var d1 = { var d = Dictionary.new; d.put(\a, 10); d.put(\b, 20); d.at(\a) + d[\b] }.value;
        var d2 = { var d = Dictionary.newFrom([\a, 3, \b, 4]); d[\a] * d[\b] }.value;
        var d3 = { var d = (a: 1, b: 2); d.putAll((c: 5)); d.removeAt(\a); d.values.sum }.value;
        var d4 = { var d = (a: 1, b: 2); if(d.includesKey(\b), { 1 }, { 0 }) }.value;
        var e1 = { var e = (freq: 440, amp: 0.5); e.freq * e.amp }.value;
        var a1 = [1, 2, 3].wrapExtend(5).sum;
        var a2 = [1, 2, 3].clipExtend(5).sum;
        var a3 = [1, 2, 3].foldExtend(5).sum;
        var a4 = [10, 20, 30].indexOf(20);
        var a5 = if([10, 20, 30].includes(30), { 1 }, { 0 });
        var a6 = [10, 20, 30, 40, 50].copyRange(1, 3).sum;
        var a7 = [1, 2, 3].join("-");
        var st = Set[1, 2, 2, 3, 3, 3].size;
        var nb = 1.0.isPositive.asInteger + (-2).isNegative.asInteger + 0.isStrictlyPositive.asInteger;
        "aq=%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%/%".postf(
            s1, s2, s3, s4, s5, s6, s7, s8, d1, d2, d3, d4, e1, a1, a2, a3, a4, a5, a6, a7, st, nb
        );
        { SinOsc.ar(220) * 0.1 ! 2 }.play;
    "#;
    let compiled = compile(src).expect("compile string, dict, and collection stdlib");
    let want = "aq=HELLO/world/3/1/a_b_c/45.5/x=10 y=20/4/30/12/7/1/220/9/12/9/1/1/90/1-2-3/3/2";
    assert!(
        compiled.post_lines.iter().any(|l| l == want),
        "expected {want}, got {:?}",
        compiled.post_lines
    );
}

#[test]
fn array_keep_and_drop_accept_large_negative_counts() {
    let compiled = compile(
        r#"
        var n = -9223372036854775808;
        [1, 2, 3].keep(n).join(",").postln;
        [1, 2, 3].drop(n).size.postln;
        "#,
    )
    .expect("compile array slices");
    assert_eq!(compiled.post_lines, ["1,2,3", "0"]);
}

#[test]
fn non_ascii_char_literal_lexes_without_panicking() {
    let _ = compile(r#"var c = $\é; c.postln;"#);
}

#[test]
fn recursive_closure_hits_call_depth_limit_instead_of_stack_overflow() {
    let src = r#"
        var f;
        f = { |n| f.value(n + 1) };
        f.value(0);
    "#;
    let err = compile(src).expect_err("deep recursion must return an error");
    assert!(
        err.message.to_ascii_lowercase().contains("recursion")
            || err.message.to_ascii_lowercase().contains("depth"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn outer_local_mutation_survives_closure_call() {
    let src = r#"
        var total = 0;
        [1, 2, 3, 4].do { |x| total = total + x };
        total.postln;
    "#;
    let compiled = compile(src).expect("compile outer local mutation");
    assert_eq!(compiled.post_lines.last().map(String::as_str), Some("10"));
}

#[test]
fn pfunc_local_var_binds_inside_function_body() {
    let src = r#"
        SynthDef(\beep, { |freq = 220| Out.ar(0, SinOsc.ar(freq) * 0.1) }).add;
        Pbind(
            \instrument, \beep,
            \midinote, Pseq([60, 62], 1),
            \freq, Pfunc { |ev| var m = ev[\midinote]; m.midicps },
            \dur, 0.25
        ).play;
    "#;
    let compiled = compile(src).expect("compile pfunc with local var");
    let mut haps = compiled
        .pattern
        .query_arc(Fraction::new(0, 1), Fraction::new(1, 2));
    haps.sort_by_key(|h| h.part().begin);
    let notes: Vec<f64> = haps
        .iter()
        .filter_map(|h| match h.value.as_object()?.get("note") {
            Some(Value::F64(n)) => Some(*n),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 2);
    assert!((notes[0] - 60.0).abs() < 0.05, "got {:?}", notes);
    assert!((notes[1] - 62.0).abs() < 0.05, "got {:?}", notes);
}

#[test]
fn multikey_pbind_draws_single_tuple_for_all_keys() {
    let src = r#"
        SynthDef(\beep, { |freq = 220, amp = 0.2| Out.ar(0, SinOsc.ar(freq) * amp) }).add;
        Pbind(
            \instrument, \beep,
            [\midinote, \amp], Pseq([[60, 0.1], [67, 0.3]], 1),
            \dur, 0.25
        ).play;
    "#;
    let compiled = compile(src).expect("compile multikey pbind");
    let mut haps = compiled
        .pattern
        .query_arc(Fraction::new(0, 1), Fraction::new(1, 2));
    haps.sort_by_key(|h| h.part().begin);
    assert_eq!(haps.len(), 2);
    let note0 = match haps[0].value.as_object().and_then(|o| o.get("note")) {
        Some(Value::F64(n)) => *n,
        other => panic!("unexpected note0: {other:?}"),
    };
    let gain0 = match haps[0].value.as_object().and_then(|o| o.get("gain")) {
        Some(Value::F64(n)) => *n,
        other => panic!("unexpected gain0: {other:?}"),
    };
    let note1 = match haps[1].value.as_object().and_then(|o| o.get("note")) {
        Some(Value::F64(n)) => *n,
        other => panic!("unexpected note1: {other:?}"),
    };
    let gain1 = match haps[1].value.as_object().and_then(|o| o.get("gain")) {
        Some(Value::F64(n)) => *n,
        other => panic!("unexpected gain1: {other:?}"),
    };
    assert!((note0 - 60.0).abs() < 1e-4);
    assert!((gain0 - 0.1).abs() < 1e-4);
    assert!((note1 - 67.0).abs() < 1e-4);
    assert!((gain1 - 0.3).abs() < 1e-4);
}

#[test]
fn empty_named_control_array_does_not_panic() {
    let src = r#"
        SynthDef(\empty_kr, {
            var x = \x.kr([]);
            Out.ar(0, SinOsc.ar(220) * 0.1);
        }).add;
    "#;
    let _ = compile(src);
}

#[test]
fn degenerate_infinite_patterns_terminate_under_step_budget() {
    let src = r#"
        SynthDef(\beep, { |freq = 220| Out.ar(0, SinOsc.ar(freq) * 0.1) }).add;
        Pbind(\instrument, \beep, \degree, Pdup(0, Pseq([0, 2], inf)), \dur, 0.25).play;
    "#;
    let compiled = compile(src).expect("compile pdup(0)");
    let evs = compiled
        .pattern
        .query_arc(Fraction::new(0, 1), Fraction::new(1, 1));
    assert!(evs.is_empty());

    let src2 = r#"
        SynthDef(\beep, { |freq = 220| Out.ar(0, SinOsc.ar(freq) * 0.1) }).add;
        Pbind(\instrument, \beep, \degree, Pdrop(inf, Pseq([0, 2], inf)), \dur, 0.25).play;
    "#;
    let compiled2 = compile(src2).expect("compile pdrop(inf)");
    let evs2 = compiled2
        .pattern
        .query_arc(Fraction::new(0, 1), Fraction::new(1, 1));
    assert!(evs2.is_empty());
}

#[test]
fn ndef_count_cap_returns_diagnostic_instead_of_overwriting() {
    let mut src = String::new();
    for i in 0..65 {
        src.push_str(&format!("Ndef(\\n{i}, {{ SinOsc.ar(220) * 0.01 }});\n"));
    }
    let err = compile(&src).expect_err("65th Ndef must fail cleanly");
    assert!(
        err.message.to_ascii_lowercase().contains("ndef")
            || err.message.to_ascii_lowercase().contains("limit"),
        "unexpected error: {}",
        err.message
    );
}
