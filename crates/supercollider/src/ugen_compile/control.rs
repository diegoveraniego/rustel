use super::*;

impl<'r> GraphBuilder<'r> {
    #[inline(never)]
    pub(super) fn eval_ugen_ctor_ext(
        &mut self,
        class: &str,
        rate: Rate,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match class {
            "FreeVerb2" => {
                let in_l = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let in_r = self.arg_or_const(args, 1, "in2", 0.0, span)?;
                let mix = self.arg_or_const(args, 2, "mix", 0.33, span)?;
                let room = self.arg_or_const(args, 3, "room", 0.5, span)?;
                let damp = self.arg_or_const(args, 4, "damp", 0.5, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let m = mix.first();
                let r = room.first();
                let d = damp.first();
                let l = self.push(
                    rate,
                    UgenOp::FreeVerb {
                        input: in_l.first(),
                        mix: m,
                        room: r,
                        damp: d,
                    },
                    span,
                )?;
                let r_out = self.push(
                    rate,
                    UgenOp::FreeVerb {
                        input: in_r.first(),
                        mix: m,
                        room: r,
                        damp: d,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Multi(vec![l, r_out]), mul, add, span)
            }
            "GVerb" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let roomsize = self.arg_or_const(args, 1, "roomsize", 10.0, span)?;
                let revtime = self.arg_or_const(args, 2, "revtime", 3.0, span)?;
                let damping = self.arg_or_const(args, 3, "damping", 0.5, span)?;
                let drylevel = self.arg_or_const(args, 6, "drylevel", 1.0, span)?;
                let earlyref = self.arg_or_const(args, 7, "earlyreflevel", 0.7, span)?;
                let tail = self.arg_or_const(args, 8, "taillevel", 0.5, span)?;
                let mul = self.arg_or_const(args, 10, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 11, "add", 0.0, span)?;
                let rs = roomsize.first();
                let rt = revtime.first();
                let dp = damping.first();
                let dl = drylevel.first();
                let er = earlyref.first();
                let tl = tail.first();
                let l = self.push(
                    rate,
                    UgenOp::GVerb {
                        input: input.first(),
                        roomsize: rs,
                        revtime: rt,
                        damping: dp,
                        drylevel: dl,
                        earlyref: er,
                        tail: tl,
                        channel: 0,
                    },
                    span,
                )?;
                let r = self.push(
                    rate,
                    UgenOp::GVerb {
                        input: input.channels().last().copied().unwrap_or(input.first()),
                        roomsize: rs,
                        revtime: rt,
                        damping: dp,
                        drylevel: dl,
                        earlyref: er,
                        tail: tl,
                        channel: 1,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Multi(vec![l, r]), mul, add, span)
            }
            "Lag" | "Lag2" | "Lag3" | "Ramp" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let time = self.arg_or_const(args, 1, "lagTime", 0.1, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let order = match class {
                    "Lag2" => 2,
                    "Lag3" => 3,
                    _ => 1,
                };
                let sig = self.map_binary_at(&input, &time, rate, span, |i, t| UgenOp::Lag {
                    input: i,
                    time: t,
                    order,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "AmpComp" => {
                // Psychoacoustic loudness compensation: `(root / freq.max(20)).pow(exp)`
                let freq = self.arg_or_const(args, 0, "freq", 261.6256, span)?;
                let root = self.arg_or_const(args, 1, "root", 261.6256, span)?;
                let exp = self.arg_or_const(args, 2, "exp", 0.3333, span)?;
                let floor20 = self.push_const(20.0, span)?;
                let r_id = root.first();
                let e_id = exp.first();
                self.map_unary_at(&freq, rate, span, |f| {
                    // Build `(root / max(f, 20)) ** exp` via inline nodes; `map_unary_at` expects one op,
                    // so we precompute per-channel below.
                    UgenOp::Max(f, floor20)
                })
                .and_then(|clamped| {
                    let ratio =
                        self.map_unary_at(&clamped, rate, span, |c| UgenOp::Div(r_id, c))?;
                    self.map_unary_at(&ratio, rate, span, |q| UgenOp::Pow(q, e_id))
                })
            }
            "AmpCompA" => {
                let freq = self.arg_or_const(args, 0, "freq", 1000.0, span)?;
                let root = self.arg_or_const(args, 1, "root", 0.0, span)?;
                let min_amp = self.arg_or_const(args, 2, "minAmp", 0.32, span)?;
                let root_amp = self.arg_or_const(args, 3, "rootAmp", 1.0, span)?;
                let r_id = root.first();
                let min_id = min_amp.first();
                let root_a_id = root_amp.first();
                self.map_unary_at(&freq, rate, span, |f| UgenOp::AmpCompA {
                    freq: f,
                    root: r_id,
                    min_amp: min_id,
                    root_amp: root_a_id,
                })
            }
            "LagUD" | "Lag2UD" | "Lag3UD" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let up = self.arg_or_const(args, 1, "lagTimeU", 0.1, span)?;
                let dn = self.arg_or_const(args, 2, "lagTimeD", 0.1, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let u = up.first();
                let d = dn.first();
                let stages = match class {
                    "Lag2UD" => 2,
                    "Lag3UD" => 3,
                    _ => 1,
                };
                let mut sig = input;
                for _ in 0..stages {
                    sig = self.map_unary_at(&sig, rate, span, |i| UgenOp::LagUD {
                        input: i,
                        up: u,
                        down: d,
                    })?;
                }
                self.apply_mul_add(sig, mul, add, span)
            }
            "VarLag" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let time = self.arg_or_const(args, 1, "time", 0.1, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &time, rate, span, |i, t| UgenOp::Lag {
                    input: i,
                    time: t,
                    order: 1,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "FreqShift" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 0.0, span)?;
                let phase = self.arg_or_const(args, 2, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let p_id = phase.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::FreqShift {
                        input: i,
                        freq: f,
                        phase: p_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Hilbert" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let src = input.first();
                let real = self.push(
                    rate,
                    UgenOp::Hilbert {
                        input: src,
                        imag: false,
                    },
                    span,
                )?;
                let imag = self.push(
                    rate,
                    UgenOp::Hilbert {
                        input: src,
                        imag: true,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Multi(vec![real, imag]), mul, add, span)
            }
            "Slew" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let up = self.arg_or_const(args, 1, "up", 1.0, span)?;
                let dn = self.arg_or_const(args, 2, "dn", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let u = up.first();
                let d = dn.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Slew {
                    input: i,
                    up: u,
                    down: d,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }

            // --- Triggers, Envelopes, Clocks, Demand ---
            "Impulse" => {
                let freq = self.arg_or_const(args, 0, "freq", 1.0, span)?;
                let phase = self.arg_or_const(args, 1, "phase", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&freq, &phase, rate, span, |f, p| {
                    UgenOp::Impulse { freq: f, phase: p }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "PulseDivider" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let div = self.arg_or_const(args, 1, "div", 2.0, span)?;
                let start = self.arg_or_const(args, 2, "start", 0.0, span)?;
                let d = div.first();
                let s = start.first();
                self.map_unary_at(&trig, rate, span, |t| UgenOp::PulseDivider {
                    trig: t,
                    div: d,
                    start: s,
                })
            }
            "PulseCount" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let reset = self.arg_or_const(args, 1, "reset", 0.0, span)?;
                self.map_binary_at(&trig, &reset, rate, span, |t, r| UgenOp::PulseCount {
                    trig: t,
                    reset: r,
                })
            }
            "CoinGate" => {
                let prob = self.arg_or_const(args, 0, "prob", 0.5, span)?;
                let trig = self.arg_or_const(args, 1, "in", 0.0, span)?;
                self.map_binary_at(&prob, &trig, rate, span, |p, t| UgenOp::CoinGate {
                    prob: p,
                    trig: t,
                })
            }
            "Changed" => {
                let input = self.arg_or_const(args, 0, "input", 0.0, span)?;
                let threshold = self.arg_or_const(args, 1, "threshold", 0.0, span)?;
                self.map_binary_at(&input, &threshold, rate, span, |i, th| UgenOp::Changed {
                    input: i,
                    threshold: th,
                })
            }
            "TDelay" => {
                let trig = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let dur = self.arg_or_const(args, 1, "dur", 0.1, span)?;
                self.map_binary_at(&trig, &dur, rate, span, |t, d| UgenOp::TDelay {
                    trig: t,
                    dur: d,
                })
            }
            "InRange" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let lo = self.arg_or_const(args, 1, "lo", 0.0, span)?.first();
                let hi = self.arg_or_const(args, 2, "hi", 1.0, span)?.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::InRange { input: i, lo, hi })
            }
            "DetectSilence" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let amp = self.arg_or_const(args, 1, "amp", 0.0001, span)?.first();
                let time = self.arg_or_const(args, 2, "time", 0.1, span)?.first();
                let done_action = find_arg(args, 3, "doneAction")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0) as u8;
                self.map_unary_at(&input, rate, span, |i| UgenOp::DetectSilence {
                    input: i,
                    amp,
                    time,
                    done_action,
                })
            }
            "FreeSelf" => {
                let trig = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let id = self.push(rate, UgenOp::FreeSelf { trig: trig.first() }, span)?;
                Ok(Signal::Mono(id))
            }
            "FreeSelfWhenDone" => {
                let src = self.arg_or_const(args, 0, "src", 0.0, span)?;
                let id = self.push(rate, UgenOp::FreeSelfWhenDone { src: src.first() }, span)?;
                Ok(Signal::Mono(id))
            }
            "DegreeToKey" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?.first();
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let octave = self.arg_or_const(args, 2, "octave", 12.0, span)?.first();
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::DegreeToKey {
                    bufnum,
                    input: i,
                    octave,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Linen" => {
                let gate = self.arg_or_const(args, 0, "gate", 1.0, span)?;
                let attack = self.arg_or_const(args, 1, "attackTime", 0.01, span)?;
                let sus_level = self.arg_or_const(args, 2, "susLevel", 1.0, span)?;
                let release = self.arg_or_const(args, 3, "releaseTime", 1.0, span)?;
                let done_action = find_arg(args, 4, "doneAction")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0) as u8;
                let a = attack.first();
                let s = sus_level.first();
                let r = release.first();
                self.map_unary_at(&gate, rate, span, |g| UgenOp::Linen {
                    gate: g,
                    attack: a,
                    sus_level: s,
                    release: r,
                    done_action,
                })
            }
            "Schmidt" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let lo = self.arg_or_const(args, 1, "lo", 0.0, span)?;
                let hi = self.arg_or_const(args, 2, "hi", 1.0, span)?;
                let l = lo.first();
                let h = hi.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Schmidt {
                    input: i,
                    lo: l,
                    hi: h,
                })
            }
            "Amplitude" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let attack = self.arg_or_const(args, 1, "attackTime", 0.01, span)?;
                let release = self.arg_or_const(args, 2, "releaseTime", 0.01, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let a = attack.first();
                let r = release.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Amplitude {
                    input: i,
                    attack: a,
                    release: r,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Peak" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 0.0, span)?;
                self.map_binary_at(&input, &trig, rate, span, |i, t| UgenOp::Peak {
                    input: i,
                    trig: t,
                })
            }
            "RunningMax" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 0.0, span)?;
                self.map_binary_at(&input, &trig, rate, span, |i, t| UgenOp::RunningMax {
                    input: i,
                    trig: t,
                })
            }
            "RunningMin" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 0.0, span)?;
                self.map_binary_at(&input, &trig, rate, span, |i, t| UgenOp::RunningMin {
                    input: i,
                    trig: t,
                })
            }
            "RunningSum" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let numsamp = clamp_count(
                    args.get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(40.0),
                    1,
                    65_536,
                    40,
                );
                self.map_unary_at(&input, rate, span, |i| UgenOp::RunningSum {
                    input: i,
                    num_samples: numsamp,
                })
            }
            "PeakFollower" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let decay = self.arg_or_const(args, 1, "decay", 0.999, span)?;
                self.map_binary_at(&input, &decay, rate, span, |i, d| UgenOp::PeakFollower {
                    input: i,
                    decay: d,
                })
            }
            "ZeroCrossing" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                self.map_unary_at(&input, rate, span, |i| UgenOp::ZeroCrossing { input: i })
            }
            "Pitch" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let init_freq = self.arg_or_const(args, 1, "initFreq", 440.0, span)?;
                let min_freq = self.arg_or_const(args, 2, "minFreq", 60.0, span)?;
                let max_freq = self.arg_or_const(args, 3, "maxFreq", 4000.0, span)?;
                let zc = self.push(
                    Rate::Audio,
                    UgenOp::ZeroCrossing {
                        input: input.first(),
                    },
                    span,
                )?;
                let att = self.push_const(0.01, span)?;
                let rel = self.push_const(0.05, span)?;
                let amp = self.push(
                    Rate::Control,
                    UgenOp::Amplitude {
                        input: input.first(),
                        attack: att,
                        release: rel,
                    },
                    span,
                )?;
                let lo = self.push_const(0.005, span)?;
                let hi = self.push_const(0.015, span)?;
                let has_freq =
                    self.push(Rate::Control, UgenOp::Schmidt { input: amp, lo, hi }, span)?;
                let clamped_lo =
                    self.push(Rate::Control, UgenOp::Max(zc, min_freq.first()), span)?;
                let clamped = self.push(
                    Rate::Control,
                    UgenOp::Min(clamped_lo, max_freq.first()),
                    span,
                )?;
                let one = self.push_const(1.0, span)?;
                let inv_hf = self.push(Rate::Control, UgenOp::Sub(one, has_freq), span)?;
                let f_trk = self.push(Rate::Control, UgenOp::Mul(clamped, has_freq), span)?;
                let f_init =
                    self.push(Rate::Control, UgenOp::Mul(init_freq.first(), inv_hf), span)?;
                let freq = self.push(Rate::Control, UgenOp::Add(f_trk, f_init), span)?;
                Ok(Signal::Multi(vec![freq, has_freq]))
            }
            "Decay" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let decay = self.arg_or_const(args, 1, "decayTime", 1.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &decay, rate, span, |i, d| UgenOp::Decay {
                    input: i,
                    decay: d,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Decay2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let attack = self.arg_or_const(args, 1, "attackTime", 0.01, span)?;
                let decay = self.arg_or_const(args, 2, "decayTime", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let a = attack.first();
                let d = decay.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Decay2 {
                    input: i,
                    attack: a,
                    decay: d,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Line" | "XLine" => {
                let is_exp = class == "XLine";
                let start =
                    self.arg_or_const(args, 0, "start", if is_exp { 1.0 } else { 0.0 }, span)?;
                let end =
                    self.arg_or_const(args, 1, "end", if is_exp { 2.0 } else { 1.0 }, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let done_action = clamp_count(
                    find_arg(args, 5, "doneAction")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(0.0),
                    0,
                    14,
                    0,
                ) as u8;
                let id = self.push(
                    rate,
                    UgenOp::Line {
                        start: start.first(),
                        end: end.first(),
                        dur: dur.first(),
                        exp: is_exp,
                        done_action,
                    },
                    span,
                )?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "LinExp" | "LinLin" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let srclo = self.arg_or_const(args, 1, "srclo", -1.0, span)?;
                let srchi = self.arg_or_const(args, 2, "srchi", 1.0, span)?;
                let dstlo = self.arg_or_const(
                    args,
                    3,
                    "dstlo",
                    if class == "LinExp" { 1.0 } else { 0.0 },
                    span,
                )?;
                let dsthi = self.arg_or_const(
                    args,
                    4,
                    "dsthi",
                    if class == "LinExp" { 2.0 } else { 1.0 },
                    span,
                )?;
                let sl = srclo.first();
                let sh = srchi.first();
                let dl = dstlo.channels();
                let dh = dsthi.channels();
                let inp = input.channels();
                if inp.is_empty() || dl.is_empty() || dh.is_empty() {
                    return Err(Diagnostic {
                        message: format!("supercollider: empty signal channel list in {class}"),
                        offset: Some(span.start),
                    });
                }
                let n = inp.len().max(dl.len()).max(dh.len());
                let make_op = |i_n, d_l, d_h| {
                    if class == "LinExp" {
                        UgenOp::LinExp {
                            input: i_n,
                            srclo: sl,
                            srchi: sh,
                            dstlo: d_l,
                            dsthi: d_h,
                        }
                    } else {
                        UgenOp::LinLin {
                            input: i_n,
                            srclo: sl,
                            srchi: sh,
                            dstlo: d_l,
                            dsthi: d_h,
                        }
                    }
                };
                if n == 1 {
                    let id = self.push(rate, make_op(inp[0], dl[0], dh[0]), span)?;
                    Ok(Signal::Mono(id))
                } else {
                    let mut out = Vec::with_capacity(n.min(crate::ugen::MAX_GRAPH_NODES));
                    for i in 0..n {
                        out.push(self.push(
                            rate,
                            make_op(inp[i % inp.len()], dl[i % dl.len()], dh[i % dh.len()]),
                            span,
                        )?);
                    }
                    Ok(Signal::Multi(out))
                }
            }
            "EnvGen" => {
                let ev = if let Some(env_arg) = args.first() {
                    if let Some(name) = ident_name(&env_arg.value)
                        && let Some(GraphVal::Env(s)) = self.lookup_var(name, env_arg.span)?
                    {
                        *s
                    } else if let ExprKind::EnvVar(name) = &env_arg.value.kind
                        && let Some(GraphVal::Env(s)) = self
                            .lookup_var(&format!("~{name}"), env_arg.span)?
                            .or(self.lookup_var(name, env_arg.span)?)
                    {
                        *s
                    } else if is_env_expr(&env_arg.value) {
                        *EnvVal::new(self.parse_env_shape_in_graph(&env_arg.value)?)
                    } else if let Ok(GraphVal::Env(s)) = self.eval_val(&env_arg.value) {
                        *s
                    } else {
                        *EnvVal::new(self.parse_env_shape_in_graph(&env_arg.value)?)
                    }
                } else {
                    *EnvVal::new(EnvShape::Perc {
                        attack: 0.01,
                        release: 0.5,
                        level: 1.0,
                        curve: EnvCurve::Numeric(-4.0),
                    })
                };
                let gate = match find_arg(args, 1, "gate") {
                    Some(e) => self.eval_optional_signal(e)?,
                    None => None,
                };
                let level_scale = self.arg_or_const(args, 2, "levelScale", 1.0, span)?;
                let level_bias = self.arg_or_const(args, 3, "levelBias", 0.0, span)?;
                let time_scale = match find_arg(args, 4, "timeScale") {
                    Some(e) => self.eval_optional_signal(e)?,
                    None => None,
                };
                let done_action = clamp_count(
                    find_arg(args, 5, "doneAction")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(0.0),
                    0,
                    14,
                    0,
                ) as u8;
                let id = self.push(
                    rate,
                    UgenOp::EnvGen {
                        shape: ev.shape,
                        gate,
                        time_scale,
                        done_action,
                    },
                    span,
                )?;
                let ranged =
                    self.apply_env_dyn_range(Signal::Mono(id), ev.dyn_range, rate, span)?;
                self.apply_mul_add(ranged, level_scale, level_bias, span)
            }
            "Phasor" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let p_rate = self.arg_or_const(args, 1, "rate", 1.0, span)?;
                let start = self.arg_or_const(args, 2, "start", 0.0, span)?;
                let end = self.arg_or_const(args, 3, "end", 1.0, span)?;
                let reset_pos = self.arg_or_const(args, 4, "resetPos", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::Phasor {
                        trig: trig.first(),
                        rate: p_rate.first(),
                        start: start.first(),
                        end: end.first(),
                        reset_pos: reset_pos.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "Sweep" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let s_rate = self.arg_or_const(args, 1, "rate", 1.0, span)?;
                self.map_binary_at(&trig, &s_rate, rate, span, |t, r| UgenOp::Sweep {
                    trig: t,
                    rate: r,
                })
            }
            "Latch" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 0.0, span)?;
                self.map_binary_at(&input, &trig, rate, span, |i, t| UgenOp::Latch {
                    input: i,
                    trig: t,
                })
            }
            "Gate" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let trig = self.arg_or_const(args, 1, "trig", 0.0, span)?;
                self.map_binary_at(&input, &trig, rate, span, |i, t| UgenOp::GateUgen {
                    input: i,
                    trig: t,
                })
            }
            "Trig" | "Trig1" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let dur = self.arg_or_const(args, 1, "dur", 0.1, span)?;
                let latch_amp = class == "Trig";
                self.map_binary_at(&input, &dur, rate, span, |i, d| UgenOp::Trig {
                    input: i,
                    dur: d,
                    latch_amp,
                })
            }
            "Stepper" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let reset = self.arg_or_const(args, 1, "reset", 0.0, span)?;
                let min = self.arg_or_const(args, 2, "min", 0.0, span)?;
                let max = self.arg_or_const(args, 3, "max", 7.0, span)?;
                let step = self.arg_or_const(args, 4, "step", 1.0, span)?;
                let resetval = match find_arg(args, 5, "resetval") {
                    Some(e) => self.eval_optional_signal(e)?.unwrap_or_else(|| min.first()),
                    None => min.first(),
                };
                let id = self.push(
                    rate,
                    UgenOp::Stepper {
                        trig: trig.first(),
                        reset: reset.first(),
                        min: min.first(),
                        max: max.first(),
                        step: step.first(),
                        resetval,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "ToggleFF" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                self.map_unary_at(&trig, rate, span, |t| UgenOp::ToggleFF { trig: t })
            }
            "SetResetFF" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let reset = self.arg_or_const(args, 1, "reset", 0.0, span)?;
                self.map_binary_at(&trig, &reset, rate, span, |t, r| UgenOp::SetResetFF {
                    trig: t,
                    reset: r,
                })
            }
            "Timer" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                self.map_unary_at(&trig, rate, span, |t| UgenOp::Timer { trig: t })
            }
            "Demand" => {
                let trig = self.arg_or_const(args, 0, "trig", 0.0, span)?;
                let reset = self.arg_or_const(args, 1, "reset", 0.0, span)?;
                if let Some(a) = args.get(2)
                    && let ExprKind::Array(items) = &a.value.kind
                {
                    let mut chs = Vec::with_capacity(items.len().min(MAX_DUP_VOICES));
                    for item in items.iter().take(MAX_DUP_VOICES) {
                        let spec = checked_demand(self.extract_demand_spec(item, 0)?, item.span)?;
                        chs.push(self.push(
                            rate,
                            UgenOp::Demand {
                                trig: trig.first(),
                                reset: reset.first(),
                                spec,
                            },
                            span,
                        )?);
                    }
                    return Ok(match Signal::from_ids(chs) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    });
                }
                let spec = match args.get(2) {
                    Some(a) => checked_demand(self.extract_demand_spec(&a.value, 0)?, span)?,
                    None => Arc::new(DemandSpec::Seq {
                        values: vec![0.0],
                        repeats: usize::MAX,
                    }),
                };
                let id = self.push(
                    rate,
                    UgenOp::Demand {
                        trig: trig.first(),
                        reset: reset.first(),
                        spec,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "Duty" | "TDuty" => {
                let dur_spec = match args.first() {
                    Some(a) => checked_demand(self.extract_demand_spec(&a.value, 0)?, span)?,
                    None => Arc::new(DemandSpec::Seq {
                        values: vec![1.0],
                        repeats: usize::MAX,
                    }),
                };
                let reset = self.arg_or_const(args, 1, "reset", 0.0, span)?;
                let level_spec = match args.get(2) {
                    Some(a) => checked_demand(self.extract_demand_spec(&a.value, 0)?, span)?,
                    None => Arc::new(DemandSpec::Seq {
                        values: vec![1.0],
                        repeats: usize::MAX,
                    }),
                };
                let done_action = clamp_count(
                    find_arg(args, 3, "doneAction")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(0.0),
                    0,
                    14,
                    0,
                ) as u8;
                let id = self.push(
                    rate,
                    UgenOp::Duty {
                        dur_spec,
                        level_spec,
                        reset: reset.first(),
                        trigger_mode: class == "TDuty",
                        done_action,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "SampleRate" => Ok(Signal::Mono(self.push(
                Rate::Scalar,
                UgenOp::SampleRate,
                span,
            )?)),
            "SampleDur" => Ok(Signal::Mono(self.push(
                Rate::Scalar,
                UgenOp::SampleDur,
                span,
            )?)),
            "ControlRate" => Ok(Signal::Mono(self.push(
                Rate::Scalar,
                UgenOp::ControlRate,
                span,
            )?)),
            "ControlDur" => Ok(Signal::Mono(self.push(
                Rate::Scalar,
                UgenOp::ControlDur,
                span,
            )?)),
            "BlockSize" => Ok(Signal::Mono(self.push_const(64.0, span)?)),
            "MouseX" | "MouseY" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let exp_warp = args
                    .get(2)
                    .and_then(|a| match &a.value.kind {
                        ExprKind::Symbol(s) | ExprKind::String(s) => Some(
                            s.eq_ignore_ascii_case("exponential") || s.eq_ignore_ascii_case("exp"),
                        ),
                        _ => self.eval_const_num_in_graph(&a.value).map(|n| n >= 0.5),
                    })
                    .unwrap_or(false);
                let mid = if exp_warp && lo > 0.0 && hi > 0.0 {
                    (lo * hi).sqrt()
                } else {
                    0.5 * (lo + hi)
                };
                Ok(Signal::Mono(self.push_const(mid, span)?))
            }
            "MouseButton" => {
                let min_v = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                Ok(Signal::Mono(self.push_const(min_v, span)?))
            }

            // --- Buffer UGens ---
            "PlayBuf" => {
                // `PlayBuf.ar(numChannels, bufnum, rate, trigger, startPos, loop, doneAction)`
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChannels")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(1.0),
                    1,
                    2,
                    1,
                );
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let p_rate = self.arg_or_const(args, 2, "rate", 1.0, span)?;
                let trig = self.arg_or_const(args, 3, "trigger", 1.0, span)?;
                let start_pos = self.arg_or_const(args, 4, "startPos", 0.0, span)?;
                let loop_flag = self.arg_or_const(args, 5, "loop", 0.0, span)?;
                let done_action = find_arg(args, 6, "doneAction")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0)
                    .clamp(0.0, 14.0) as u8;
                let id = self.push(
                    rate,
                    UgenOp::PlayBuf {
                        bufnum: bufnum.first(),
                        rate: p_rate.first(),
                        trig: trig.first(),
                        start_pos: start_pos.first(),
                        loop_flag: loop_flag.first(),
                        done_action,
                    },
                    span,
                )?;
                if num_ch == 2 {
                    Ok(Signal::Multi(vec![id, id]))
                } else {
                    Ok(Signal::Mono(id))
                }
            }
            "BufRd" => {
                // `BufRd.ar(numChannels, bufnum, phase, loop, interpolation)`
                let num_ch = clamp_count(
                    find_arg(args, 0, "numChannels")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(1.0),
                    1,
                    2,
                    1,
                );
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let phase = self.arg_or_const(args, 2, "phase", 0.0, span)?;
                let loop_flag = self.arg_or_const(args, 3, "loop", 1.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufRd {
                        bufnum: bufnum.first(),
                        phase: phase.first(),
                        loop_flag: loop_flag.first(),
                    },
                    span,
                )?;
                if num_ch == 2 {
                    Ok(Signal::Multi(vec![id, id]))
                } else {
                    Ok(Signal::Mono(id))
                }
            }
            "RecordBuf" => {
                // `RecordBuf.ar(inputArray, bufnum, offset, recLevel, preLevel, run, loop, trigger, doneAction)`
                let input = self.arg_or_const(args, 0, "inputArray", 0.0, span)?;
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let offset = self.arg_or_const(args, 2, "offset", 0.0, span)?;
                let rec_level = self.arg_or_const(args, 3, "recLevel", 1.0, span)?;
                let pre_level = self.arg_or_const(args, 4, "preLevel", 0.0, span)?;
                let run = self.arg_or_const(args, 5, "run", 1.0, span)?;
                let loop_flag = self.arg_or_const(args, 6, "loop", 1.0, span)?;
                let trig = self.arg_or_const(args, 7, "trigger", 1.0, span)?;
                let done_action = find_arg(args, 8, "doneAction")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.0) as u8;
                let id = self.push(
                    rate,
                    UgenOp::RecordBuf {
                        input: input.first(),
                        bufnum: bufnum.first(),
                        offset: offset.first(),
                        rec_level: rec_level.first(),
                        pre_level: pre_level.first(),
                        run: run.first(),
                        loop_flag: loop_flag.first(),
                        trig: trig.first(),
                        done_action,
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufWr" => {
                // `BufWr.ar(inputArray, bufnum, phase, loop)`
                let input = self.arg_or_const(args, 0, "inputArray", 0.0, span)?;
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let phase = self.arg_or_const(args, 2, "phase", 0.0, span)?;
                let loop_flag = self.arg_or_const(args, 3, "loop", 1.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufWr {
                        input: input.first(),
                        bufnum: bufnum.first(),
                        phase: phase.first(),
                        loop_flag: loop_flag.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufFrames" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufFrames {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufRateScale" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufRateScale {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufDur" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufDur {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufSampleRate" => {
                let bufnum = self.arg_or_const(args, 0, "bufnum", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::BufSampleRate {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                Ok(Signal::Mono(id))
            }
            "BufChannels" => {
                let id = self.push_const(1.0, span)?;
                Ok(Signal::Mono(id))
            }
            "DelTapWr" => {
                // `DelTapWr.ar(buffer, in)` -> writes input circularly into `buffer` and returns phase.
                let bufnum = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let zero = self.push_const(0.0, span)?;
                let one = self.push_const(1.0, span)?;
                let frames = self.push(
                    Rate::Scalar,
                    UgenOp::BufFrames {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                let phase = self.push(
                    rate,
                    UgenOp::Phasor {
                        trig: zero,
                        rate: one,
                        start: zero,
                        end: frames,
                        reset_pos: zero,
                    },
                    span,
                )?;
                let _wr = self.push(
                    rate,
                    UgenOp::BufWr {
                        input: input.first(),
                        bufnum: bufnum.first(),
                        phase,
                        loop_flag: one,
                    },
                    span,
                )?;
                Ok(Signal::Mono(phase))
            }
            "DelTapRd" => {
                // `DelTapRd.ar(buffer, phase, delTime, interp, mul, add)`
                let bufnum = self.arg_or_const(args, 0, "buffer", 0.0, span)?;
                let phase = self.arg_or_const(args, 1, "phase", 0.0, span)?;
                let del_time = self.arg_or_const(args, 2, "delTime", 0.01, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let sr = self.push(Rate::Scalar, UgenOp::SampleRate, span)?;
                let frames = self.push(
                    Rate::Scalar,
                    UgenOp::BufFrames {
                        bufnum: bufnum.first(),
                    },
                    span,
                )?;
                let one = self.push_const(1.0, span)?;
                let b_id = bufnum.first();
                let p_id = phase.first();
                let sig = self.map_unary_at(&del_time, rate, span, |dt| UgenOp::Mul(dt, sr))?;
                let mut chs = Vec::with_capacity(sig.channels().len());
                for d_samps in sig.channels() {
                    let raw = self.push(rate, UgenOp::Sub(p_id, d_samps), span)?;
                    let wrapped = self.push(rate, UgenOp::Mod(raw, frames), span)?;
                    let rd = self.push(
                        rate,
                        UgenOp::BufRd {
                            bufnum: b_id,
                            phase: wrapped,
                            loop_flag: one,
                        },
                        span,
                    )?;
                    chs.push(rd);
                }
                let out = if chs.len() == 1 {
                    Signal::Mono(chs[0])
                } else {
                    Signal::Multi(chs)
                };
                self.apply_mul_add(out, mul, add, span)
            }
            "LocalBuf" => {
                let frames = clamp_count(
                    args.first()
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(2048.0),
                    16,
                    480_000,
                    2048,
                );
                let channels = clamp_count(
                    args.get(1)
                        .and_then(|a| self.eval_const_num_in_graph(&a.value))
                        .unwrap_or(1.0),
                    1,
                    2,
                    1,
                );
                let bufnum = self.server.alloc_buffer(|id| BufferRequest::Alloc {
                    bufnum: id,
                    frames,
                    channels,
                });
                Ok(Signal::Mono(self.push_const(bufnum as f64, span)?))
            }

            // --- Scalar Random ---
            "Rand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let val = self.rng.range(lo, hi);
                Ok(Signal::Mono(self.push_const(val, span)?))
            }
            "ExpRand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.01);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let val = self.rng.exprange(lo, hi);
                Ok(Signal::Mono(self.push_const(val, span)?))
            }
            "IRand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(10.0);
                let val = self.rng.range(lo, hi + 0.999).floor();
                Ok(Signal::Mono(self.push_const(val, span)?))
            }
            "LinRand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_const_num_in_graph(&a.value))
                    .unwrap_or(1.0);
                let a = self.rng.unit();
                let b = self.rng.unit();
                let val = lo + (hi - lo) * a.min(b);
                Ok(Signal::Mono(self.push_const(val, span)?))
            }
            "FFT" => self.arg_or_const(args, 1, "in", 0.0, span),
            "IFFT" => self.arg_or_const(args, 0, "buffer", 0.0, span),
            pv if pv.starts_with("PV_") => self.arg_or_const(args, 0, "buffer", 0.0, span),
            _ => Err(Diagnostic {
                message: format!("supercollider: unsupported UGen `{class}`"),
                offset: Some(span.start),
            }),
        }
    }
}
