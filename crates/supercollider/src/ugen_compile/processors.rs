use super::*;

impl<'r> GraphBuilder<'r> {
    #[inline(never)]
    pub(super) fn eval_ugen_ctor_mid(
        &mut self,
        class: &str,
        rate: Rate,
        args: &[Arg],
        span: Span,
    ) -> Result<Signal, Diagnostic> {
        match class {
            "Klank" | "DynKlank" => {
                // `Klank.ar(`[[freqs], [amps], [ringtimes]], input, freqscale, freqoffset, decayscale)`
                // In SC3, `DynKlank` expands to a sum of `Ringz` (2x `Klank`'s 0.25x gain).
                let input = self.arg_or_const(args, 1, "input", 0.0, span)?;
                let freq_scale = self.arg_or_const(args, 2, "freqscale", 1.0, span)?;
                let freq_offset = self.arg_or_const(args, 3, "freqoffset", 0.0, span)?;
                let decay_scale = self.arg_or_const(args, 4, "decayscale", 1.0, span)?;
                let fs = freq_scale.first();
                let fo = freq_offset.first();
                let ds = decay_scale.first();
                // Evaluate the spec once; compile statically to `UgenOp::Klank` only when all
                // mode entries are literal constants (not `Param`s) and `freqoffset` is constant 0.
                let (freqs, amps, decays) = args
                    .first()
                    .map(|a| self.extract_dynamic_bank_spec(&a.value, span))
                    .transpose()?
                    .unwrap_or_default();
                let all_const = freqs.len() <= MAX_KLANK_MODES
                    && freqs.iter().all(|&id| self.const_val(id).is_some())
                    && amps.iter().all(|&id| self.const_val(id).is_some())
                    && decays.iter().all(|&id| self.const_val(id).is_some())
                    && self.const_val(fo).is_some_and(|v| v.abs() <= 1e-9);
                if !all_const {
                    let bank_gain = if class == "DynKlank" { 1.0 } else { 0.5 };
                    let bg_id = self.push_const(bank_gain, span)?;
                    let def_dec = self.push_const(1.0, span)?;
                    let chs = input.channels();
                    let mut out_chs = Vec::with_capacity(chs.len());
                    for inp in chs {
                        let mut acc: Option<usize> = None;
                        for (i, f0) in freqs.iter().copied().enumerate() {
                            let f_sc = self.push(rate, UgenOp::Mul(f0, fs), span)?;
                            let f = self.push(rate, UgenOp::Add(f_sc, fo), span)?;
                            let d0 = decays.get(i).copied().unwrap_or(def_dec);
                            let dec = self.push(rate, UgenOp::Mul(d0, ds), span)?;
                            let rz = self.push(
                                rate,
                                UgenOp::Ringz {
                                    input: inp,
                                    freq: f,
                                    decay: dec,
                                },
                                span,
                            )?;
                            let scaled = if let Some(&a_id) = amps.get(i) {
                                let t = self.push(rate, UgenOp::Mul(rz, a_id), span)?;
                                self.push(rate, UgenOp::Mul(t, bg_id), span)?
                            } else {
                                self.push(rate, UgenOp::Mul(rz, bg_id), span)?
                            };
                            acc = Some(match acc {
                                Some(prev) => self.push(rate, UgenOp::Add(prev, scaled), span)?,
                                None => scaled,
                            });
                        }
                        out_chs.push(match acc {
                            Some(id) => id,
                            None => self.push_const(0.0, span)?,
                        });
                    }
                    return Ok(match Signal::from_ids(out_chs) {
                        Some(s) => s,
                        None => Signal::Mono(self.push_const(0.0, span)?),
                    });
                }
                let freq_vals: Vec<f64> = if freqs.is_empty() {
                    vec![440.0, 880.0]
                } else {
                    freqs.iter().filter_map(|&id| self.const_val(id)).collect()
                };
                let amp_scale = if class == "DynKlank" { 2.0 } else { 1.0 };
                let modes: Vec<KlankMode> = freq_vals
                    .into_iter()
                    .take(MAX_KLANK_MODES)
                    .enumerate()
                    .map(|(i, freq)| KlankMode {
                        freq: freq.max(20.0),
                        amp: amps
                            .get(i)
                            .and_then(|&id| self.const_val(id))
                            .unwrap_or(1.0)
                            * amp_scale,
                        decay: decays
                            .get(i)
                            .and_then(|&id| self.const_val(id))
                            .unwrap_or(1.0)
                            .max(0.005),
                    })
                    .collect();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Klank {
                    input: i,
                    modes: modes.clone(),
                    freq_scale: fs,
                    decay_scale: ds,
                })
            }
            "GrainSin" => {
                // `GrainSin.ar(numChannels, trigger, dur, freq, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = find_arg(args, 0, "numChannels")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let freq = self.arg_or_const(args, 3, "freq", 440.0, span)?;
                let pan = self.arg_or_const(args, 4, "pan", 0.0, span)?;
                let mul = self.arg_or_const(args, 7, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 8, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::GrainSin {
                        trig: trig.first(),
                        dur: dur.first(),
                        freq: freq.first(),
                    },
                    span,
                )?;
                let sig = if num_ch >= 2 {
                    self.emit_pan2_stereo(id, pan.first(), rate, span)?
                } else {
                    Signal::Mono(id)
                };
                self.apply_mul_add(sig, mul, add, span)
            }
            "GrainFM" => {
                // `GrainFM.ar(numChannels, trigger, dur, carfreq, modfreq, index, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = find_arg(args, 0, "numChannels")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let car = self.arg_or_const(args, 3, "carfreq", 440.0, span)?;
                let modf = self.arg_or_const(args, 4, "modfreq", 200.0, span)?;
                let index = self.arg_or_const(args, 5, "index", 1.0, span)?;
                let pan = self.arg_or_const(args, 6, "pan", 0.0, span)?;
                let mul = self.arg_or_const(args, 9, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 10, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::GrainFM {
                        trig: trig.first(),
                        dur: dur.first(),
                        car_freq: car.first(),
                        mod_freq: modf.first(),
                        index: index.first(),
                    },
                    span,
                )?;
                let sig = if num_ch >= 2 {
                    self.emit_pan2_stereo(id, pan.first(), rate, span)?
                } else {
                    Signal::Mono(id)
                };
                self.apply_mul_add(sig, mul, add, span)
            }
            "GrainBuf" => {
                // `GrainBuf.ar(numChannels, trigger, dur, sndbuf, rate, pos, interp, pan, envbufnum, maxGrains, mul, add)`
                let num_ch = find_arg(args, 0, "numChannels")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(1.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.1, span)?;
                let bufnum = self.arg_or_const(args, 3, "sndbuf", 0.0, span)?;
                let g_rate = self.arg_or_const(args, 4, "rate", 1.0, span)?;
                let pos = self.arg_or_const(args, 5, "pos", 0.0, span)?;
                let pan = self.arg_or_const(args, 7, "pan", 0.0, span)?;
                let mul = self.arg_or_const(args, 10, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 11, "add", 0.0, span)?;
                let id = self.push(
                    rate,
                    UgenOp::GrainBuf {
                        trig: trig.first(),
                        dur: dur.first(),
                        bufnum: bufnum.first(),
                        rate: g_rate.first(),
                        pos: pos.first(),
                    },
                    span,
                )?;
                let sig = if num_ch >= 2 {
                    self.emit_pan2_stereo(id, pan.first(), rate, span)?
                } else {
                    Signal::Mono(id)
                };
                self.apply_mul_add(sig, mul, add, span)
            }
            "TGrains" => {
                let num_ch = find_arg(args, 0, "numChannels")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(2.0)
                    .clamp(1.0, 2.0) as usize;
                let trig = self.arg_or_const(args, 1, "trigger", 0.0, span)?;
                let bufnum = self.arg_or_const(args, 2, "bufnum", 0.0, span)?;
                let g_rate = self.arg_or_const(args, 3, "rate", 1.0, span)?;
                let center_pos = self.arg_or_const(args, 4, "centerPos", 0.0, span)?;
                let dur = self.arg_or_const(args, 5, "dur", 0.1, span)?;
                let pan = self.arg_or_const(args, 6, "pan", 0.0, span)?;
                let amp = self.arg_or_const(args, 7, "amp", 0.1, span)?;
                let b = bufnum.first();
                let bdur = self.push(Rate::Scalar, UgenOp::BufDur { bufnum: b }, span)?;
                let eps = self.push_const(1e-4, span)?;
                let safe_dur = self.push(Rate::Scalar, UgenOp::Max(bdur, eps), span)?;
                let pos = self.push(
                    Rate::Control,
                    UgenOp::Div(center_pos.first(), safe_dur),
                    span,
                )?;
                let raw = self.push(
                    rate,
                    UgenOp::GrainBuf {
                        trig: trig.first(),
                        dur: dur.first(),
                        bufnum: b,
                        rate: g_rate.first(),
                        pos,
                    },
                    span,
                )?;
                let scaled = self.push(rate, UgenOp::Mul(raw, amp.first()), span)?;
                if num_ch == 1 {
                    Ok(Signal::Mono(scaled))
                } else {
                    let one = self.push_const(1.0, span)?;
                    let frac_pi_4 = self.push_const(std::f64::consts::FRAC_PI_4, span)?;
                    let p_plus = self.push(Rate::Control, UgenOp::Add(pan.first(), one), span)?;
                    let angle = self.push(Rate::Control, UgenOp::Mul(p_plus, frac_pi_4), span)?;
                    let gl = self.push(Rate::Control, UgenOp::Cos(angle), span)?;
                    let gr = self.push(Rate::Control, UgenOp::Sin(angle), span)?;
                    let l = self.push(rate, UgenOp::Mul(scaled, gl), span)?;
                    let r = self.push(rate, UgenOp::Mul(scaled, gr), span)?;
                    Ok(Signal::Multi(vec![l, r]))
                }
            }
            "Warp1" => {
                let num_ch = find_arg(args, 0, "numChannels")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(1.0)
                    .clamp(1.0, 2.0) as usize;
                let bufnum = self.arg_or_const(args, 1, "bufnum", 0.0, span)?;
                let pointer = self.arg_or_const(args, 2, "pointer", 0.0, span)?;
                let freq_scale = self.arg_or_const(args, 3, "freqScale", 1.0, span)?;
                let win_size = self.arg_or_const(args, 4, "windowSize", 0.2, span)?;
                let overlaps = self.arg_or_const(args, 6, "overlaps", 8.0, span)?;
                let mul = self.arg_or_const(args, 9, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 10, "add", 0.0, span)?;
                let min_win = self.push_const(0.02, span)?;
                let safe_win =
                    self.push(Rate::Control, UgenOp::Max(win_size.first(), min_win), span)?;
                let trig_freq =
                    self.push(Rate::Control, UgenOp::Div(overlaps.first(), safe_win), span)?;
                let zero = self.push_const(0.0, span)?;
                let trig = self.push(
                    rate,
                    UgenOp::Impulse {
                        freq: trig_freq,
                        phase: zero,
                    },
                    span,
                )?;
                let raw = self.push(
                    rate,
                    UgenOp::GrainBuf {
                        trig,
                        dur: safe_win,
                        bufnum: bufnum.first(),
                        rate: freq_scale.first(),
                        pos: pointer.first(),
                    },
                    span,
                )?;
                let sig = if num_ch == 2 {
                    Signal::Multi(vec![raw, raw])
                } else {
                    Signal::Mono(raw)
                };
                self.apply_mul_add(sig, mul, add, span)
            }
            "SoundIn" | "AudioIn" => {
                let bus = self.arg_or_const(args, 0, "bus", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let z = self.push_const(0.0, span)?;
                let n = bus.channels().len().max(1);
                let sig = if n == 1 {
                    Signal::Mono(z)
                } else {
                    Signal::Multi(vec![z; n])
                };
                self.apply_mul_add(sig, mul, add, span)
            }

            // --- Noise & Chaos ---
            "WhiteNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::WhiteNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "PinkNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::PinkNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "BrownNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::BrownNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "GrayNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::GrayNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "ClipNoise" => {
                let mul = self.arg_or_const(args, 0, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 1, "add", 0.0, span)?;
                let id = self.push(rate, UgenOp::ClipNoise, span)?;
                self.apply_mul_add(Signal::Mono(id), mul, add, span)
            }
            "Dust" => {
                let density = self.arg_or_const(args, 0, "density", 1.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig =
                    self.map_unary_at(&density, rate, span, |d| UgenOp::Dust { density: d })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Dust2" => {
                let density = self.arg_or_const(args, 0, "density", 1.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig =
                    self.map_unary_at(&density, rate, span, |d| UgenOp::Dust2 { density: d })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "TRand" | "TExpRand" | "TIRand" => {
                let default_lo = if class == "TExpRand" { 0.01 } else { 0.0 };
                let lo = self.arg_or_const(args, 0, "lo", default_lo, span)?;
                let hi = self.arg_or_const(args, 1, "hi", 1.0, span)?;
                let trig = self.arg_or_const(args, 2, "trig", 0.0, span)?;
                let exp = class == "TExpRand";
                let integer = class == "TIRand";
                let lo_id = lo.first();
                let hi_id = hi.first();
                let sig = self.map_unary_at(&trig, rate, span, |t| UgenOp::TRand {
                    lo: lo_id,
                    hi: hi_id,
                    trig: t,
                    exp,
                    integer,
                })?;
                Ok(sig)
            }
            "LFNoise0" | "LFDNoise0" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::LfNoise0 { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFNoise1" | "LFDNoise1" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::LfNoise1 { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFNoise2" | "LFDNoise3" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&freq, rate, span, |f| UgenOp::LfNoise2 { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LFClipNoise" | "LFDClipNoise" => {
                let freq = self.arg_or_const(args, 0, "freq", 5.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig =
                    self.map_unary_at(&freq, rate, span, |f| UgenOp::LfClipNoise { freq: f })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Crackle" => {
                let chaos = self.arg_or_const(args, 0, "chaosParam", 1.5, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig =
                    self.map_unary_at(&chaos, rate, span, |c| UgenOp::Crackle { param: c })?;
                self.apply_mul_add(sig, mul, add, span)
            }

            // --- Filters & Dynamics ---
            "LPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Lpf {
                    input: i,
                    freq: f,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "HPF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Hpf {
                    input: i,
                    freq: f,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "RLPF" | "BLowPass" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 0.5, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Rlpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BLowPass4" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let s1 = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Rlpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                let s2 = self.map_binary_at(&s1, &freq, rate, span, |i, f| UgenOp::Rlpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(s2, mul, add, span)
            }
            "RHPF" | "BHiPass" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 0.5, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Rhpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BHiPass4" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let s1 = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Rhpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                let s2 = self.map_binary_at(&s1, &freq, rate, span, |i, f| UgenOp::Rhpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(s2, mul, add, span)
            }
            "BPF" | "BBandPass" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let rq = self.resolve_bp_rq(class == "BBandPass", args, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Bpf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BRF" | "BBandStop" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let rq = self.resolve_bp_rq(class == "BBandStop", args, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Brf {
                    input: i,
                    freq: f,
                    rq: rq_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BPeakEQ" | "MidEQ" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let rq_id = rq.first();
                let db_id = db.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BPeakEq {
                        input: i,
                        freq: f,
                        rq: rq_id,
                        db: db_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BAllPass" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rq = self.arg_or_const(args, 2, "rq", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let rq_id = rq.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BAllPass {
                        input: i,
                        freq: f,
                        rq: rq_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "HPZ1" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Hpz1)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LPZ1" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Lpz1)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "HPZ2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Hpz2)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "LPZ2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Lpz2)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BPZ2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Bpz2)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BRZ2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Brz2)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Delay1" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Delay1)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Delay2" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Delay2)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Hasher" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Hasher)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "MantissaMask" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let bits = self.arg_or_const(args, 1, "bits", 3.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let b = bits.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::MantissaMask {
                    input: i,
                    bits: b,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Integrator" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 1.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let c_id = coef.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Integrator {
                    input: i,
                    coef: c_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Slope" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 1, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 2, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, UgenOp::Slope)?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Normalizer" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let level = self.arg_or_const(args, 1, "level", 1.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.01, span)?;
                let l_id = level.first();
                let d_id = dur.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Limiter {
                    input: i,
                    level: l_id,
                    dur: d_id,
                    normalize: true,
                })
            }
            "PitchShift" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let win = self.arg_or_const(args, 1, "windowSize", 0.2, span)?;
                let ratio = self.arg_or_const(args, 2, "pitchRatio", 1.0, span)?;
                let mul = self.arg_or_const(args, 5, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 6, "add", 0.0, span)?;
                let w_id = win.first();
                let r_id = ratio.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::PitchShift {
                    input: i,
                    window_size: w_id,
                    pitch_ratio: r_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BLowShelf" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rs = self.arg_or_const(args, 2, "rs", 1.0, span)?;
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let rs_id = rs.first();
                let db_id = db.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BLowShelf {
                        input: i,
                        freq: f,
                        rs: rs_id,
                        db: db_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BHiShelf" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1200.0, span)?;
                let rs = self.arg_or_const(args, 2, "rs", 1.0, span)?;
                let db = self.arg_or_const(args, 3, "db", 0.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let rs_id = rs.first();
                let db_id = db.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::BHiShelf {
                        input: i,
                        freq: f,
                        rs: rs_id,
                        db: db_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Resonz" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let bwr = self.arg_or_const(args, 2, "bwr", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let bwr_id = bwr.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Resonz {
                    input: i,
                    freq: f,
                    bwr: bwr_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Ringz" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let decay = self.arg_or_const(args, 2, "decaytime", 1.0, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let dec_id = decay.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Ringz {
                    input: i,
                    freq: f,
                    decay: dec_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Formlet" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let attack = self.arg_or_const(args, 2, "attacktime", 0.01, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 0.1, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let a_id = attack.first();
                let d_id = decay.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::Formlet {
                        input: i,
                        freq: f,
                        attack: a_id,
                        decay: d_id,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "MoogFF" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 1000.0, span)?;
                let gain = self.arg_or_const(args, 2, "gain", 2.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let g_id = gain.first();
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::MoogFF {
                    input: i,
                    freq: f,
                    gain: g_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "MoogLadder" | "MoogVCF" | "RLPFD" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "ffreq", 440.0, span)?;
                let res = self.arg_or_const(args, 2, "res", 0.0, span)?;
                let mul_pos = if class == "RLPFD" { 4 } else { 3 };
                let mul = self.arg_or_const(args, mul_pos, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, mul_pos + 1, "add", 0.0, span)?;
                let scale = self.push_const(3.8, span)?;
                let g_id = self.push(Rate::Control, UgenOp::Mul(res.first(), scale), span)?;
                let sig = self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::MoogFF {
                    input: i,
                    freq: f,
                    gain: g_id,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "OnePole" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 0.5, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &coef, rate, span, |i, c| {
                    UgenOp::OnePole { input: i, coef: c }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "OneZero" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 0.5, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &coef, rate, span, |i, c| {
                    UgenOp::OneZero { input: i, coef: c }
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "TwoZero" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let radius = self.arg_or_const(args, 2, "radius", 0.8, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let r = radius.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::TwoZero {
                        input: i,
                        freq: f,
                        radius: r,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "TwoPole" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let freq = self.arg_or_const(args, 1, "freq", 440.0, span)?;
                let radius = self.arg_or_const(args, 2, "radius", 0.8, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let r = radius.first();
                let sig =
                    self.map_binary_at(&input, &freq, rate, span, |i, f| UgenOp::TwoPole {
                        input: i,
                        freq: f,
                        radius: r,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "FOS" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let a0 = self.arg_or_const(args, 1, "a0", 0.0, span)?.first();
                let a1 = self.arg_or_const(args, 2, "a1", 0.0, span)?.first();
                let b1 = self.arg_or_const(args, 3, "b1", 0.0, span)?.first();
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Fos {
                    input: i,
                    a0,
                    a1,
                    b1,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "SOS" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let a0 = self.arg_or_const(args, 1, "a0", 0.0, span)?.first();
                let a1 = self.arg_or_const(args, 2, "a1", 0.0, span)?.first();
                let a2 = self.arg_or_const(args, 3, "a2", 0.0, span)?.first();
                let b1 = self.arg_or_const(args, 4, "b1", 0.0, span)?.first();
                let b2 = self.arg_or_const(args, 5, "b2", 0.0, span)?.first();
                let mul = self.arg_or_const(args, 6, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 7, "add", 0.0, span)?;
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Sos {
                    input: i,
                    a0,
                    a1,
                    a2,
                    b1,
                    b2,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Median" => {
                let length = clamp_count(
                    find_arg(args, 0, "length")
                        .and_then(|e| self.eval_const_num_in_graph(e))
                        .unwrap_or(3.0),
                    3,
                    5,
                    3,
                ) as u8;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig =
                    self.map_unary_at(&input, rate, span, |i| UgenOp::Median { input: i, length })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Spring" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let spring = self.arg_or_const(args, 1, "spring", 1.0, span)?.first();
                let damp = self.arg_or_const(args, 2, "damp", 0.0, span)?.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Spring {
                    input: i,
                    spring,
                    damp,
                })
            }
            "TBall" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let gravity = self.arg_or_const(args, 1, "g", 10.0, span)?.first();
                let damp = self.arg_or_const(args, 2, "damp", 0.0, span)?.first();
                let friction = self.arg_or_const(args, 3, "friction", 0.01, span)?.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::TBall {
                    input: i,
                    gravity,
                    damp,
                    friction,
                })
            }
            "LeakDC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let coef = self.arg_or_const(args, 1, "coef", 0.995, span)?;
                let mul = self.arg_or_const(args, 2, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 3, "add", 0.0, span)?;
                let sig = self.map_binary_at(&input, &coef, rate, span, |i, c| UgenOp::LeakDc {
                    input: i,
                    coef: c,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "Limiter" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let level = self.arg_or_const(args, 1, "level", 1.0, span)?;
                let dur = self.arg_or_const(args, 2, "dur", 0.01, span)?;
                let lvl = level.first();
                let d = dur.first();
                self.map_unary_at(&input, rate, span, |i| UgenOp::Limiter {
                    input: i,
                    level: lvl,
                    dur: d,
                    normalize: false,
                })
            }
            "Compander" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let control = self.arg_or_const(args, 1, "control", 0.0, span)?;
                let thresh = self.arg_or_const(args, 2, "thresh", 0.5, span)?;
                let slope_below = self.arg_or_const(args, 3, "slopeBelow", 1.0, span)?;
                let slope_above = self.arg_or_const(args, 4, "slopeAbove", 0.5, span)?;
                let clamp_time = self.arg_or_const(args, 5, "clampTime", 0.01, span)?;
                let relax_time = self.arg_or_const(args, 6, "relaxTime", 0.1, span)?;
                let mul = self.arg_or_const(args, 7, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 8, "add", 0.0, span)?;
                let ctrl = control.first();
                let th = thresh.first();
                let sb = slope_below.first();
                let sa = slope_above.first();
                let ct = clamp_time.first();
                let rt = relax_time.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Compander {
                    input: i,
                    control: ctrl,
                    thresh: th,
                    slope_below: sb,
                    slope_above: sa,
                    clamp_time: ct,
                    relax_time: rt,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "CompanderD" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let thresh = self.arg_or_const(args, 1, "thresh", 0.5, span)?;
                let slope_below = self.arg_or_const(args, 2, "slopeBelow", 1.0, span)?;
                let slope_above = self.arg_or_const(args, 3, "slopeAbove", 0.5, span)?;
                let clamp_time = self.arg_or_const(args, 4, "clampTime", 0.01, span)?;
                let relax_time = self.arg_or_const(args, 5, "relaxTime", 0.1, span)?;
                let mul = self.arg_or_const(args, 6, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 7, "add", 0.0, span)?;
                let th = thresh.first();
                let sb = slope_below.first();
                let sa = slope_above.first();
                let ct = clamp_time.first();
                let rt = relax_time.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::Compander {
                    input: i,
                    control: i,
                    thresh: th,
                    slope_below: sb,
                    slope_above: sa,
                    clamp_time: ct,
                    relax_time: rt,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }

            // --- Delays, Combs, Allpass, Reverbs, Smoothers ---
            "DelayN" | "DelayL" | "DelayC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let maxdelay = find_arg(args, 1, "maxdelaytime")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.2);
                let delay_time = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let sig =
                    self.map_binary_at(&input, &delay_time, rate, span, |i, t| UgenOp::Delay {
                        input: i,
                        maxdelay,
                        time: t,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BufDelayN" | "BufDelayL" | "BufDelayC" => {
                let _buf = self.arg_or_const(args, 0, "buf", 0.0, span)?;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let delay_time = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let mul = self.arg_or_const(args, 3, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 4, "add", 0.0, span)?;
                let sig =
                    self.map_binary_at(&input, &delay_time, rate, span, |i, t| UgenOp::Delay {
                        input: i,
                        maxdelay: 2.0,
                        time: t,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BufCombN" | "BufCombL" | "BufCombC" => {
                let _buf = self.arg_or_const(args, 0, "buf", 0.0, span)?;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let delay = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 1.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let dec = decay.first();
                let sig = self.map_binary_at(&input, &delay, rate, span, |i, d| UgenOp::Comb {
                    input: i,
                    maxdelay: 2.0,
                    delay: d,
                    decay: dec,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "BufAllpassN" | "BufAllpassL" | "BufAllpassC" => {
                let _buf = self.arg_or_const(args, 0, "buf", 0.0, span)?;
                let input = self.arg_or_const(args, 1, "in", 0.0, span)?;
                let delay = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 1.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let dec = decay.first();
                let sig =
                    self.map_binary_at(&input, &delay, rate, span, |i, d| UgenOp::Allpass {
                        input: i,
                        maxdelay: 2.0,
                        delay: d,
                        decay: dec,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "CombN" | "CombL" | "CombC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let maxdelay = find_arg(args, 1, "maxdelaytime")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.2);
                let delay = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 1.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let dec = decay.first();
                let sig = self.map_binary_at(&input, &delay, rate, span, |i, d| UgenOp::Comb {
                    input: i,
                    maxdelay,
                    delay: d,
                    decay: dec,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "AllpassN" | "AllpassL" | "AllpassC" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let maxdelay = find_arg(args, 1, "maxdelaytime")
                    .and_then(|e| self.eval_const_num_in_graph(e))
                    .unwrap_or(0.2);
                let delay = self.arg_or_const(args, 2, "delaytime", 0.2, span)?;
                let decay = self.arg_or_const(args, 3, "decaytime", 1.0, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let dec = decay.first();
                let sig =
                    self.map_binary_at(&input, &delay, rate, span, |i, d| UgenOp::Allpass {
                        input: i,
                        maxdelay,
                        delay: d,
                        decay: dec,
                    })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            "FreeVerb" => {
                let input = self.arg_or_const(args, 0, "in", 0.0, span)?;
                let mix = self.arg_or_const(args, 1, "mix", 0.33, span)?;
                let room = self.arg_or_const(args, 2, "room", 0.5, span)?;
                let damp = self.arg_or_const(args, 3, "damp", 0.5, span)?;
                let mul = self.arg_or_const(args, 4, "mul", 1.0, span)?;
                let add = self.arg_or_const(args, 5, "add", 0.0, span)?;
                let m = mix.first();
                let r = room.first();
                let d = damp.first();
                let sig = self.map_unary_at(&input, rate, span, |i| UgenOp::FreeVerb {
                    input: i,
                    mix: m,
                    room: r,
                    damp: d,
                })?;
                self.apply_mul_add(sig, mul, add, span)
            }
            _ => self.eval_ugen_ctor_ext(class, rate, args, span),
        }
    }
}
