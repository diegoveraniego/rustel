use super::*;

impl DspGraph {
    /// Evaluate a single node `idx` into `self.values[idx]` at rate `(dt, eff_sr)`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn eval_node_scalar(
        &mut self,
        idx: usize,
        eff_freq: f64,
        eff_gate: f64,
        voice_gain: f64,
        filter_in: [f64; 2],
        buses: &mut BusMatrix,
        buffers: &mut [ScBuffer],
        sr: f64,
        dt: f64,
        eff_sr: f64,
        wrote_audio_bus: &mut bool,
    ) {
        let out = match &self.graph.nodes[idx].op {
            UgenOp::Const(v) => *v,
            UgenOp::Freq => eff_freq,
            UgenOp::Gate => eff_gate,
            UgenOp::Param { default, .. } => self.param_map[idx]
                .and_then(|slot| self.param_values.get(slot).copied())
                .unwrap_or(*default),
            UgenOp::Add(a, b) => self.values[*a] + self.values[*b],
            UgenOp::Sub(a, b) => self.values[*a] - self.values[*b],
            UgenOp::Mul(a, b) => self.values[*a] * self.values[*b],
            UgenOp::Div(a, b) => {
                let d = self.values[*b];
                if d.abs() < 1e-12 {
                    0.0
                } else {
                    self.values[*a] / d
                }
            }
            UgenOp::Mod(a, b) => {
                let d = self.values[*b];
                if d.abs() < 1e-12 {
                    0.0
                } else {
                    self.values[*a].rem_euclid(d)
                }
            }
            UgenOp::Pow(a, b) => self.values[*a].powf(self.values[*b]),
            UgenOp::Min(a, b) => self.values[*a].min(self.values[*b]),
            UgenOp::Max(a, b) => self.values[*a].max(self.values[*b]),
            UgenOp::Neg(a) => -self.values[*a],
            UgenOp::Abs(a) => self.values[*a].abs(),
            UgenOp::Sqrt(a) => self.values[*a].max(0.0).sqrt(),
            UgenOp::Sin(a) => self.values[*a].sin(),
            UgenOp::Cos(a) => self.values[*a].cos(),
            UgenOp::Tan(a) => self.values[*a].tan(),
            UgenOp::Exp(a) => self.values[*a].clamp(-40.0, 40.0).exp(),
            UgenOp::Log(a) => self.values[*a].max(1e-12).ln(),
            UgenOp::Log2(a) => self.values[*a].max(1e-12).log2(),
            UgenOp::Log10(a) => self.values[*a].max(1e-12).log10(),
            UgenOp::Tanh(a) => self.values[*a].tanh(),
            UgenOp::SoftClip(a) => {
                let x = self.values[*a];
                if !x.is_finite() {
                    if x.is_nan() { 0.0 } else { x.signum() }
                } else if x.abs() <= 0.5 {
                    x
                } else {
                    (x.abs() - 0.25) / x
                }
            }
            UgenOp::MidiCps(a) => 440.0 * 2.0_f64.powf((self.values[*a] - 69.0) / 12.0),
            UgenOp::CpsMidi(a) => 69.0 + 12.0 * (self.values[*a].max(1e-6) / 440.0).log2(),
            UgenOp::MidiRatio(a) => 2.0_f64.powf(self.values[*a] / 12.0),
            UgenOp::DbAmp(a) => 10.0_f64.powf(self.values[*a] / 20.0),
            UgenOp::AmpDb(a) => 20.0 * self.values[*a].max(1e-9).log10(),
            UgenOp::Sign(a) => {
                let x = self.values[*a];
                if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }
            UgenOp::Atan(a) => self.values[*a].atan(),
            UgenOp::Distort(a) => {
                let x = self.values[*a];
                if !x.is_finite() {
                    if x.is_nan() { 0.0 } else { x.signum() }
                } else {
                    x / (1.0 + x.abs())
                }
            }
            UgenOp::Fold(a, b) => {
                let lim = self.values[*b].abs().max(1e-6);
                let mut x = self.values[*a];
                if x > lim || x < -lim {
                    let span = 2.0 * lim;
                    x = ((x + lim).rem_euclid(2.0 * span)) - lim;
                    if x > lim {
                        x = 2.0 * lim - x;
                    }
                }
                x
            }
            UgenOp::Clip(a, b) => {
                let lim = finite_or(self.values[*b], 0.0).abs();
                finite_or(self.values[*a], 0.0).clamp(-lim, lim)
            }
            UgenOp::Wrap(a, b) => {
                let lim = self.values[*b].abs().max(1e-6);
                (self.values[*a] + lim).rem_euclid(2.0 * lim) - lim
            }
            UgenOp::Range { input, lo, hi, exp } => {
                let norm = (self.values[*input] * 0.5 + 0.5).clamp(0.0, 1.0);
                let a = self.values[*lo];
                let b = self.values[*hi];
                if *exp && a > 0.0 && b > 0.0 {
                    a * (b / a).powf(norm)
                } else {
                    a + (b - a) * norm
                }
            }
            UgenOp::LinExp {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            } => {
                let sl = self.values[*srclo];
                let sh = self.values[*srchi];
                let dl = self.values[*dstlo].max(1e-6);
                let dh = self.values[*dsthi].max(1e-6);
                let span = sh - sl;
                let t = if span.abs() < 1e-9 {
                    0.0
                } else {
                    ((self.values[*input] - sl) / span).clamp(0.0, 1.0)
                };
                dl * (dh / dl).powf(t)
            }
            UgenOp::LinLin {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            } => {
                let sl = self.values[*srclo];
                let sh = self.values[*srchi];
                let dl = self.values[*dstlo];
                let dh = self.values[*dsthi];
                let span = sh - sl;
                let t = if span.abs() < 1e-9 {
                    0.0
                } else {
                    ((self.values[*input] - sl) / span).clamp(0.0, 1.0)
                };
                dl + (dh - dl) * t
            }
            UgenOp::ExpLin {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            } => {
                let sl = self.values[*srclo].max(1e-6);
                let sh = self.values[*srchi].max(1e-6);
                let dl = self.values[*dstlo];
                let dh = self.values[*dsthi];
                let x = self.values[*input].max(1e-6);
                let denom = (sh / sl).ln();
                let t = if denom.abs() < 1e-9 {
                    0.0
                } else {
                    ((x / sl).ln() / denom).clamp(0.0, 1.0)
                };
                dl + (dh - dl) * t
            }
            UgenOp::ExpExp {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
            } => {
                let sl = self.values[*srclo].max(1e-6);
                let sh = self.values[*srchi].max(1e-6);
                let dl = self.values[*dstlo].max(1e-6);
                let dh = self.values[*dsthi].max(1e-6);
                let x = self.values[*input].max(1e-6);
                let denom = (sh / sl).ln();
                let t = if denom.abs() < 1e-9 {
                    0.0
                } else {
                    ((x / sl).ln() / denom).clamp(0.0, 1.0)
                };
                dl * (dh / dl).powf(t)
            }
            UgenOp::LinCurve {
                input,
                srclo,
                srchi,
                dstlo,
                dsthi,
                curve,
                inverse,
            } => {
                let sl = self.values[*srclo];
                let sh = self.values[*srchi];
                let dl = self.values[*dstlo];
                let dh = self.values[*dsthi];
                let cv = finite_or(self.values[*curve], 0.0).clamp(-40.0, 40.0);
                let span = sh - sl;
                let t = if span.abs() < 1e-9 {
                    0.0
                } else {
                    ((self.values[*input] - sl) / span).clamp(0.0, 1.0)
                };
                if cv.abs() < 1e-4 {
                    dl + (dh - dl) * t
                } else if *inverse {
                    if span.abs() < 1e-9 {
                        dl
                    } else {
                        let grow = libm::exp(cv);
                        let a = span / (1.0 - grow);
                        let b = sl + a;
                        let ratio = ((b - self.values[*input]) / a).max(1e-9);
                        let u = (libm::log(ratio) / cv).clamp(0.0, 1.0);
                        dl + (dh - dl) * u
                    }
                } else {
                    let grow = libm::exp(cv);
                    let a = (dh - dl) / (1.0 - grow);
                    let b = dl + a;
                    b - a * libm::exp(cv * t)
                }
            }
            UgenOp::Floor(a) => self.values[*a].floor(),
            UgenOp::Ceil(a) => self.values[*a].ceil(),
            UgenOp::Frac(a) => {
                let v = self.values[*a];
                v - v.floor()
            }
            UgenOp::Round(a, q) => {
                let quant = self.values[*q];
                if quant.abs() < 1e-9 {
                    self.values[*a]
                } else {
                    (self.values[*a] / quant).round() * quant
                }
            }

            // --- Oscillators ---
            UgenOp::SinOsc { freq, phase } => {
                let f = self.values[*freq];
                let p = self.values[*phase];
                let st = &mut self.states[idx];
                let y = fast_sin(st.phase + p);
                st.phase = wrap_tau(st.phase + TAU * f * dt);
                y
            }
            UgenOp::SinOscFB { freq, feedback } => {
                let f = self.values[*freq];
                let fb = self.values[*feedback].clamp(-4.0, 4.0);
                let st = &mut self.states[idx];
                let y = fast_sin(st.phase + fb * st.z1);
                st.z1 = y;
                st.phase = wrap_tau(st.phase + TAU * f * dt);
                y
            }
            UgenOp::Saw { freq } => {
                let f = self.values[*freq];
                let inc = (f * dt).clamp(-0.49, 0.49);
                let st = &mut self.states[idx];
                let p = st.phase;
                // Bandlimited PolyBLEP saw at SuperCollider's +/-0.5 amplitude (-6.02 dB vs LFSaw).
                let y = (p - 0.5) - 0.5 * poly_blep(p, inc.abs());
                st.phase = wrap_01(p + inc);
                y
            }
            UgenOp::LfSaw { freq } => {
                let f = self.values[*freq];
                let st = &mut self.states[idx];
                let y = 2.0 * st.phase - 1.0;
                st.phase = wrap_01(st.phase + f * dt);
                y
            }
            UgenOp::Pulse { freq, width } => {
                let f = self.values[*freq];
                let w = self.values[*width].clamp(0.01, 0.99);
                let inc = (f * dt).clamp(-0.49, 0.49);
                let st = &mut self.states[idx];
                let p = st.phase;
                // DC-free PolyBLEP pulse matching SuperCollider `Pulse.ar` (+/-0.5 at w=0.5).
                let raw = if p < w { 1.0 - w } else { -w };
                let pw = if p >= w { p - w } else { p - w + 1.0 };
                let abs_inc = inc.abs();
                let y = raw + 0.5 * poly_blep(p, abs_inc) - 0.5 * poly_blep(pw, abs_inc);
                st.phase = wrap_01(p + inc);
                y
            }
            UgenOp::LfPulse { freq, width } => {
                let f = self.values[*freq];
                let w = self.values[*width].clamp(0.01, 0.99);
                let st = &mut self.states[idx];
                let y = if st.phase < w { 1.0 } else { 0.0 };
                st.phase = wrap_01(st.phase + f * dt);
                y
            }
            UgenOp::LfTri { freq } => {
                let f = self.values[*freq];
                let st = &mut self.states[idx];
                let p = st.phase;
                let y = if p < 0.25 {
                    4.0 * p
                } else if p < 0.75 {
                    2.0 - 4.0 * p
                } else {
                    4.0 * p - 4.0
                };
                st.phase = wrap_01(p + f * dt);
                y
            }
            UgenOp::LfPar { freq, iphase } => {
                let f = self.values[*freq];
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.phase = (self.values[*iphase] * 0.25).rem_euclid(1.0);
                }
                let p = st.phase;
                let y = if p < 0.5 {
                    let x = p * 4.0 - 1.0;
                    1.0 - x * x
                } else {
                    let x = (p - 0.5) * 4.0 - 1.0;
                    x * x - 1.0
                };
                st.phase = wrap_01(p + f * dt);
                y
            }
            UgenOp::LfCub { freq, iphase } => {
                let f = self.values[*freq];
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.phase = (self.values[*iphase] * 0.5).rem_euclid(1.0);
                }
                let p = st.phase;
                let y = if p < 0.5 {
                    let x = p * 2.0;
                    let s = x * x * (3.0 - 2.0 * x);
                    s * 2.0 - 1.0
                } else {
                    let x = (p - 0.5) * 2.0;
                    let s = x * x * (3.0 - 2.0 * x);
                    1.0 - s * 2.0
                };
                st.phase = wrap_01(p + f * dt);
                y
            }
            UgenOp::LfGauss {
                duration,
                width,
                iphase,
                loop_flag,
                done_action,
            } => {
                let dur = self.values[*duration].abs().max(1e-5);
                let w = self.values[*width].abs().max(1e-4);
                let ip = self.values[*iphase];
                let looping = self.values[*loop_flag] != 0.0;
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.phase = ip - 1.0;
                }
                let p = st.phase;
                let ratio = p / w;
                let y = if !looping && p >= 1.0 {
                    st.node_done = true;
                    if *done_action >= 2 {
                        self.done = true;
                    }
                    0.0
                } else {
                    (-0.5 * ratio * ratio).exp()
                };
                st.phase += (2.0 * dt) / dur;
                if looping && st.phase >= 1.0 {
                    st.phase = -1.0 + (st.phase + 1.0).rem_euclid(2.0);
                }
                y
            }
            UgenOp::Chaos {
                kind,
                freq,
                p1,
                p2,
                p3,
                p4,
            } => {
                let max_sr = eff_sr.max(0.1);
                let f = finite_or(self.values[*freq], 440.0).clamp(0.1, max_sr);
                let a = finite_or(self.values[*p1], 0.0);
                let b = finite_or(self.values[*p2], 0.0);
                let c = finite_or(self.values[*p3], 0.0);
                let d = finite_or(self.values[*p4], 0.0);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    match kind {
                        ChaosKind::Henon => {
                            st.z1 = c;
                            st.z2 = d;
                        }
                        ChaosKind::Lorenz => {
                            st.z1 = 0.1;
                            st.z2 = 0.0;
                            st.z3 = 0.0;
                        }
                        ChaosKind::Latoocarfian | ChaosKind::FbSine => {
                            st.z1 = 0.5;
                            st.z2 = 0.5;
                        }
                        ChaosKind::Quad | ChaosKind::LinCong => {
                            st.z1 = d;
                        }
                        ChaosKind::Cusp => {
                            st.z1 = c;
                        }
                        ChaosKind::Gbman => {
                            st.z1 = a;
                            st.z2 = b;
                        }
                        ChaosKind::Standard => {
                            st.z1 = b;
                            st.z2 = c;
                        }
                        ChaosKind::Gendy1 => {
                            st.z1 = 0.0;
                            st.z2 = 0.25;
                            st.z3 = f.max(20.0);
                        }
                    }
                }
                match kind {
                    ChaosKind::Gendy1 => {
                        let max_nyq = (eff_sr * 0.45).max(20.0);
                        let min_f = f.clamp(20.0, max_nyq);
                        let max_f = a.max(min_f).clamp(min_f, max_nyq);
                        let amp_sc = b.clamp(0.01, 1.0);
                        let dur_sc = c.clamp(0.01, 1.0);
                        st.phase = finite_or(st.phase + st.z3 * dt, 0.0);
                        if st.phase >= 1.0 {
                            st.phase -= st.phase.floor();
                            st.x1 = st.z1;
                            st.z1 = finite_or(st.z1 + st.next_rand_bipolar() * amp_sc, 0.0)
                                .clamp(-1.0, 1.0);
                            let mid = 0.5 * (min_f + max_f);
                            let span = (max_f - min_f).max(1.0);
                            st.z3 =
                                finite_or(mid + st.next_rand_bipolar() * 0.5 * span * dur_sc, mid)
                                    .clamp(min_f, max_f);
                        }
                        st.x1 + (st.z1 - st.x1) * st.phase.clamp(0.0, 1.0)
                    }
                    _ => {
                        st.phase += f * dt;
                        if st.phase >= 1.0 {
                            st.phase -= st.phase.floor();
                            st.x1 = st.z4;
                            match kind {
                                ChaosKind::Henon => {
                                    let xn = 1.0 - a * st.z1 * st.z1 + b * st.z2;
                                    let clamped = if xn.is_finite() && xn.abs() < 4.0 {
                                        xn
                                    } else {
                                        0.0
                                    };
                                    st.z2 = st.z1;
                                    st.z1 = clamped;
                                    st.z4 = clamped.clamp(-1.0, 1.0);
                                }
                                ChaosKind::Lorenz => {
                                    // 4 substeps keep Euler stably on the Lorenz butterfly attractor
                                    // even at SC3's default h=0.05 without hitting clamp rails.
                                    let h_sub = d.clamp(0.0001, 0.05) * 0.25;
                                    for _ in 0..4 {
                                        let dx = a * (st.z2 - st.z1);
                                        let dy = st.z1 * (b - st.z3) - st.z2;
                                        let dz = st.z1 * st.z2 - c * st.z3;
                                        st.z1 = (st.z1 + h_sub * dx).clamp(-60.0, 60.0);
                                        st.z2 = (st.z2 + h_sub * dy).clamp(-60.0, 60.0);
                                        st.z3 = (st.z3 + h_sub * dz).clamp(-60.0, 60.0);
                                    }
                                    st.z4 = (st.z1 * 0.04).clamp(-1.0, 1.0);
                                }
                                ChaosKind::Latoocarfian => {
                                    let xn = (st.z2 * b).sin() + c * (st.z1 * b).sin();
                                    let yn = (st.z1 * a).sin() + d * (st.z2 * a).sin();
                                    st.z1 = sanitize(xn).clamp(-2.0, 2.0);
                                    st.z2 = sanitize(yn).clamp(-2.0, 2.0);
                                    st.z4 = st.z1;
                                }
                                ChaosKind::FbSine => {
                                    let xn = (a * st.z2 + b * st.z1).sin();
                                    let yn = (c * st.z2 + d).rem_euclid(TAU);
                                    st.z1 = sanitize(xn);
                                    st.z2 = sanitize(yn);
                                    st.z4 = st.z1.clamp(-1.0, 1.0);
                                }
                                ChaosKind::Quad => {
                                    let xn = a * st.z1 * st.z1 + b * st.z1 + c;
                                    st.z1 = if xn.is_finite() && xn.abs() < 4.0 {
                                        xn
                                    } else {
                                        0.0
                                    };
                                    st.z4 = st.z1.clamp(-1.0, 1.0);
                                }
                                ChaosKind::LinCong => {
                                    let m = c.abs().max(1e-4);
                                    let xn = (a * st.z1 + b).rem_euclid(m);
                                    st.z1 = sanitize(xn);
                                    st.z4 = (st.z1 / m * 2.0 - 1.0).clamp(-1.0, 1.0);
                                }
                                ChaosKind::Cusp => {
                                    let xn = a - b * st.z1.abs().sqrt();
                                    st.z1 = if xn.is_finite() && xn.abs() < 4.0 {
                                        xn
                                    } else {
                                        0.0
                                    };
                                    st.z4 = st.z1.clamp(-2.0, 2.0);
                                }
                                ChaosKind::Gbman => {
                                    let xn = 1.0 - st.z2 + st.z1.abs();
                                    let yn = st.z1;
                                    st.z1 = if xn.is_finite() && xn.abs() < 16.0 {
                                        xn
                                    } else {
                                        1.2
                                    };
                                    st.z2 = yn;
                                    st.z4 = st.z1;
                                }
                                ChaosKind::Standard => {
                                    let yn = (st.z2 + a * st.z1.sin()).rem_euclid(TAU);
                                    let xn = (st.z1 + yn).rem_euclid(TAU);
                                    st.z1 = sanitize(xn);
                                    st.z2 = sanitize(yn);
                                    st.z4 = (st.z1 - PI) / PI;
                                }
                                ChaosKind::Gendy1 => {}
                            }
                        }
                        st.x1 + (st.z4 - st.x1) * st.phase
                    }
                }
            }
            UgenOp::VarSaw { freq, width } => {
                let f = self.values[*freq];
                let w = self.values[*width].clamp(0.001, 0.999);
                let st = &mut self.states[idx];
                let p = st.phase;
                let y = if p < w {
                    -1.0 + 2.0 * (p / w)
                } else {
                    1.0 - 2.0 * ((p - w) / (1.0 - w))
                };
                st.phase = (st.phase + f * dt).rem_euclid(1.0);
                y
            }
            UgenOp::SyncSaw {
                sync_freq,
                saw_freq,
            } => {
                let f_sync = self.values[*sync_freq].max(0.0);
                let f_saw = self.values[*saw_freq].max(0.0);
                let st = &mut self.states[idx];
                let y = 2.0 * st.phase2 - 1.0;
                st.phase += f_sync * dt;
                st.phase2 = (st.phase2 + f_saw * dt).rem_euclid(1.0);
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                    st.phase2 = 0.0;
                }
                y
            }
            UgenOp::Blip { freq, numharm } => {
                let f = finite_or(self.values[*freq], 440.0).clamp(0.1, (eff_sr * 0.45).max(0.1));
                let max_nh = ((eff_sr * 0.5) / f).floor().clamp(1.0, 200.0);
                let nh = finite_or(self.values[*numharm], 1.0)
                    .clamp(1.0, max_nh)
                    .floor();
                let st = &mut self.states[idx];
                let half = st.phase * 0.5;
                let denom = half.sin();
                let y = if denom.abs() < 1e-6 {
                    1.0
                } else {
                    (((nh + 0.5) * st.phase).sin() / denom - 1.0) / (2.0 * nh)
                };
                st.phase = wrap_tau(st.phase + TAU * f * dt);
                y
            }
            UgenOp::PmOsc {
                carfreq,
                modfreq,
                pmindex,
            } => {
                let cf = self.values[*carfreq];
                let mf = self.values[*modfreq];
                let idx_pm = self.values[*pmindex];
                let st = &mut self.states[idx];
                let m = st.phase2.sin() * idx_pm;
                let y = (st.phase + m).sin();
                st.phase = (st.phase + TAU * cf * dt).rem_euclid(TAU);
                st.phase2 = (st.phase2 + TAU * mf * dt).rem_euclid(TAU);
                y
            }
            UgenOp::Formant {
                fundfreq,
                formfreq,
                bwfreq,
            } => {
                // SuperCollider OscUGens.cpp Formant_next: Hann-windowed formant sine
                // over `[0, f0/bw)` of each fundamental cycle (peak amplitude = 2.0).
                let f0 = self.values[*fundfreq].max(1.0);
                let ff = self.values[*formfreq].max(f0);
                let bw = self.values[*bwfreq].max(f0);
                let st = &mut self.states[idx];
                let bw_phase = st.phase * (bw / f0);
                let y = if bw_phase < 1.0 {
                    (1.0 - (TAU * bw_phase).cos()) * (TAU * ff * (st.phase / f0)).sin()
                } else {
                    0.0
                };
                st.phase += f0 * dt;
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                }
                y
            }
            UgenOp::Pluck {
                input,
                trig,
                delay,
                decay,
                coef,
                ..
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let tr = finite_or(self.values[*trig], 0.0);
                let d_secs = finite_or(self.values[*delay], 0.005).clamp(0.0005, MAX_DELAY_SECS);
                let dec = finite_or(self.values[*decay], 0.0);
                let c = finite_or(self.values[*coef], 0.0).clamp(-0.99, 0.99);
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                let d_samples = (d_secs * eff_sr).max(2.0);
                if rising {
                    st.counter = (d_samples as usize).max(1);
                }
                if let Some(ring) = &mut st.delay {
                    let delayed = ring.read_linear(d_samples);
                    let g = if dec.abs() < 1e-6 {
                        0.0
                    } else {
                        let mag = 0.001_f64.powf(d_secs / dec.abs()).clamp(0.0, 0.9995);
                        if dec < 0.0 { -mag } else { mag }
                    };
                    let filtered = sanitize((1.0 - c.abs()) * delayed + c * ring.lp);
                    ring.lp = filtered;
                    let exc = if st.counter > 0 {
                        st.counter -= 1;
                        x
                    } else {
                        0.0
                    };
                    let next = exc + filtered * g;
                    ring.push(next);
                    delayed
                } else {
                    0.0
                }
            }
            UgenOp::Osc {
                bufnum,
                freq,
                phase,
            } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let f = self.values[*freq];
                let p_off = self.values[*phase];
                let st = &mut self.states[idx];
                let y = if let Some(buf) = buffers.get(b_idx)
                    && buf.frames() > 0
                {
                    let pos = ((st.phase + p_off / TAU).rem_euclid(1.0)) * buf.frames() as f64;
                    buf.read_linear(pos, 0, true)
                } else {
                    (st.phase * TAU + p_off).sin()
                };
                st.phase = (st.phase + f * dt).rem_euclid(1.0);
                y
            }
            UgenOp::VOsc {
                bufpos,
                freq,
                phase,
            } => {
                let bp = finite_or(self.values[*bufpos], 0.0).max(0.0);
                let b0 = bp.floor() as usize;
                let frac = finite_or(bp - bp.floor(), 0.0).clamp(0.0, 1.0);
                let f = self.values[*freq];
                let p_off = self.values[*phase];
                let st = &mut self.states[idx];
                let ph = wrap_01(st.phase + p_off / TAU);
                let s0 = buffers.get(b0).filter(|b| b.frames() > 0).map_or_else(
                    || (ph * TAU).sin(),
                    |b| b.read_linear(ph * b.frames() as f64, 0, true),
                );
                let s1 = b0
                    .checked_add(1)
                    .and_then(|b1| buffers.get(b1))
                    .filter(|b| b.frames() > 0)
                    .map_or(s0, |b| b.read_linear(ph * b.frames() as f64, 0, true));
                st.phase = wrap_01(st.phase + f * dt);
                s0 + (s1 - s0) * frac
            }
            UgenOp::Shaper { bufnum, input } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let x = self.values[*input].clamp(-1.0, 1.0);
                if let Some(buf) = buffers.get(b_idx)
                    && buf.frames() > 1
                {
                    let pos = (x * 0.5 + 0.5) * ((buf.frames() - 1) as f64);
                    buf.read_linear(pos, 0, false)
                } else {
                    x.tanh()
                }
            }
            UgenOp::Klank {
                input,
                modes,
                freq_scale,
                decay_scale,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let fs = finite_or(self.values[*freq_scale], 1.0).max(0.01);
                let ds = finite_or(self.values[*decay_scale], 1.0).max(0.001);
                let max_f = (eff_sr * 0.45).max(10.0);
                let st = &mut self.states[idx];
                let mut sum = 0.0;
                for (m, res) in modes.iter().zip(st.resonators.iter_mut()) {
                    let freq = finite_or(m.freq * fs, 100.0).clamp(10.0, max_f);
                    let decay = finite_or(m.decay * ds, 0.1).max(0.0005);
                    if freq != res.last_freq || decay != res.last_decay || eff_sr != res.last_sr {
                        let r = (-6.907_755_278_982_137 / (decay * eff_sr))
                            .exp()
                            .clamp(0.0, 0.999_999);
                        res.last_freq = freq;
                        res.last_decay = decay;
                        res.last_sr = eff_sr;
                        res.b1 = 2.0 * r * (TAU * freq / eff_sr).cos();
                        res.b2 = -(r * r);
                    }
                    let y0 = sanitize(x + res.b1 * res.y1 + res.b2 * res.y2);
                    let out = 0.25 * m.amp * (y0 - res.y2);
                    res.y2 = res.y1;
                    res.y1 = y0;
                    sum += out;
                }
                sum
            }
            UgenOp::GrainSin { trig, dur, freq } => {
                let tr = self.values[*trig];
                let d = self.values[*dur].max(0.002);
                let f = finite_or(self.values[*freq], 440.0).clamp(10.0, (eff_sr * 0.45).max(10.0));
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.env_time = 0.0;
                    st.held = d;
                    st.phase2 = f;
                    st.released = true;
                }
                if st.released && st.env_time < st.held {
                    let win = (PI * st.env_time / st.held.max(1e-4)).sin();
                    let y = st.phase.sin() * win;
                    st.phase = (st.phase + TAU * st.phase2 * dt).rem_euclid(TAU);
                    st.env_time += dt;
                    y
                } else {
                    0.0
                }
            }
            UgenOp::GrainFM {
                trig,
                dur,
                car_freq,
                mod_freq,
                index,
            } => {
                let tr = self.values[*trig];
                let d = self.values[*dur].max(0.002);
                let cf =
                    finite_or(self.values[*car_freq], 440.0).clamp(10.0, (eff_sr * 0.45).max(10.0));
                let mf =
                    finite_or(self.values[*mod_freq], 200.0).clamp(0.1, (eff_sr * 0.45).max(0.1));
                let idx_val = self.values[*index].clamp(-32.0, 32.0);
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.env_time = 0.0;
                    st.held = d;
                    st.phase = 0.0;
                    st.phase2 = 0.0;
                    st.z1 = cf;
                    st.z2 = mf;
                    st.z3 = idx_val;
                    st.released = true;
                }
                if st.released && st.env_time < st.held {
                    let win = (PI * st.env_time / st.held.max(1e-4)).sin();
                    let y = (st.phase + st.z3 * st.phase2.sin()).sin() * win;
                    st.phase = (st.phase + TAU * st.z1 * dt).rem_euclid(TAU);
                    st.phase2 = (st.phase2 + TAU * st.z2 * dt).rem_euclid(TAU);
                    st.env_time += dt;
                    y
                } else {
                    0.0
                }
            }
            UgenOp::GrainBuf {
                trig,
                dur,
                bufnum,
                rate: rate_id,
                pos: pos_id,
            } => {
                let tr = self.values[*trig];
                let d = self.values[*dur].max(0.002);
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let r_val = self.values[*rate_id];
                let p_norm = self.values[*pos_id].clamp(0.0, 1.0);
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.env_time = 0.0;
                    st.held = d;
                    st.phase = if let Some(buf) = buffers.get(b_idx) {
                        p_norm * buf.frames() as f64
                    } else {
                        0.0
                    };
                    st.phase2 = r_val;
                    st.released = true;
                }
                if st.released && st.env_time < st.held {
                    let win = (PI * st.env_time / st.held.max(1e-4)).sin();
                    let y = if let Some(buf) = buffers.get(b_idx) {
                        let s = buf.read_linear(st.phase, 0, true);
                        st.phase += st.phase2 * (buf.sample_rate / eff_sr);
                        s * win
                    } else {
                        0.0
                    };
                    st.env_time += dt;
                    y
                } else {
                    0.0
                }
            }

            // --- Noise and chaos ---
            UgenOp::WhiteNoise => self.states[idx].next_rand_bipolar(),
            UgenOp::PinkNoise => {
                let st = &mut self.states[idx];
                let w = st.next_rand_bipolar();
                st.z1 = 0.997 * st.z1 + w * 0.029;
                st.z2 = 0.985 * st.z2 + w * 0.032;
                st.z3 = 0.950 * st.z3 + w * 0.048;
                ((st.z1 + st.z2 + st.z3 + w * 0.18) * 0.5).clamp(-1.0, 1.0)
            }
            UgenOp::BrownNoise => {
                let st = &mut self.states[idx];
                st.z1 = (st.z1 + st.next_rand_bipolar() * 0.04).clamp(-1.0, 1.0);
                st.z1
            }
            UgenOp::GrayNoise => {
                let st = &mut self.states[idx];
                let bit = (st.next_rand_u64() & 31) as u32;
                st.counter ^= 1usize << (bit % (usize::BITS.min(32)));
                ((st.counter as u32) as f64 / (u32::MAX as f64)) * 2.0 - 1.0
            }
            UgenOp::ClipNoise => {
                let st = &mut self.states[idx];
                if (st.next_rand_u64() & 1) == 0 {
                    -1.0
                } else {
                    1.0
                }
            }
            UgenOp::Dust { density } => {
                let d = self.values[*density].max(0.0);
                let st = &mut self.states[idx];
                let thresh = d * dt;
                let u = st.next_rand_unit();
                if u < thresh { st.next_rand_unit() } else { 0.0 }
            }
            UgenOp::Dust2 { density } => {
                let d = self.values[*density].max(0.0);
                let st = &mut self.states[idx];
                let thresh = d * dt;
                let u = st.next_rand_unit();
                if u < thresh {
                    st.next_rand_bipolar()
                } else {
                    0.0
                }
            }
            UgenOp::TRand {
                lo,
                hi,
                trig,
                exp,
                integer,
            } => {
                let lo_v = self.values[*lo];
                let hi_v = self.values[*hi];
                let trig_v = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = st.counter == 0 || (st.z1 <= 0.0 && trig_v > 0.0);
                st.z1 = trig_v;
                if rising {
                    st.counter = 1;
                    let u = st.next_rand_unit();
                    st.held = if *exp {
                        let a = lo_v.max(1e-6);
                        let b = hi_v.max(1e-6);
                        a * libm::pow(b / a, u)
                    } else if *integer {
                        let a = lo_v.round();
                        let b = hi_v.round();
                        let (min_v, max_v) = if a <= b { (a, b) } else { (b, a) };
                        let span = (max_v - min_v + 1.0).max(1.0);
                        (min_v + (u * span).floor()).min(max_v)
                    } else {
                        lo_v + (hi_v - lo_v) * u
                    };
                }
                st.held
            }
            UgenOp::LfNoise0 { freq } => {
                let f = self.values[*freq].max(0.001);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.held = st.next_rand_bipolar();
                }
                st.phase += f * dt;
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                    st.held = st.next_rand_bipolar();
                }
                st.counter = 1;
                st.held
            }
            UgenOp::LfClipNoise { freq } => {
                let f = self.values[*freq].max(0.001);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.held = if st.next_rand_bipolar() >= 0.0 {
                        1.0
                    } else {
                        -1.0
                    };
                }
                st.phase += f * dt;
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                    st.held = if st.next_rand_bipolar() >= 0.0 {
                        1.0
                    } else {
                        -1.0
                    };
                }
                st.counter = 1;
                st.held
            }
            UgenOp::LfNoise1 { freq } => {
                let f = self.values[*freq].max(0.001);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.prev_held = st.next_rand_bipolar();
                    st.next_held = st.next_rand_bipolar();
                    st.counter = 1;
                }
                st.phase += f * dt;
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                    st.prev_held = st.next_held;
                    st.next_held = st.next_rand_bipolar();
                }
                st.prev_held + (st.next_held - st.prev_held) * st.phase
            }
            UgenOp::LfNoise2 { freq } => {
                let f = self.values[*freq].max(0.001);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.prev_held = st.next_rand_bipolar();
                    st.held = st.next_rand_bipolar();
                    st.next_held = st.next_rand_bipolar();
                    st.counter = 1;
                }
                st.phase += f * dt;
                if st.phase >= 1.0 {
                    st.phase -= st.phase.floor();
                    st.prev_held = st.held;
                    st.held = st.next_held;
                    st.next_held = st.next_rand_bipolar();
                }
                let t = st.phase;
                let m0 = 0.5 * (st.prev_held + st.held);
                let m1 = 0.5 * (st.held + st.next_held);
                let c0 = m0;
                let c1 = 2.0 * (st.held - m0);
                let c2 = m1 - 2.0 * st.held + m0;
                c0 + t * (c1 + t * c2)
            }
            UgenOp::Crackle { param } => {
                let p = self.values[*param].clamp(1.0, 2.0);
                let st = &mut self.states[idx];
                let y = (p * st.z1 - st.z2 - 0.05).abs();
                st.z2 = st.z1;
                st.z1 = y.clamp(-1.0, 1.0);
                st.z1
            }

            // --- Filters and dynamics ---
            UgenOp::Lpf { input, freq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    FRAC_1_SQRT_2,
                    0.0,
                    eff_sr,
                    BiquadMode::Lowpass,
                )
            }
            UgenOp::Hpf { input, freq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    FRAC_1_SQRT_2,
                    0.0,
                    eff_sr,
                    BiquadMode::Highpass,
                )
            }
            UgenOp::Bpf { input, freq, rq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::Bandpass,
                )
            }
            UgenOp::Brf { input, freq, rq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::Notch,
                )
            }
            UgenOp::Rlpf { input, freq, rq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::Lowpass,
                )
            }
            UgenOp::Rhpf { input, freq, rq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.02, 4.0)).clamp(0.25, 50.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::Highpass,
                )
            }
            UgenOp::BPeakEq {
                input,
                freq,
                rq,
                db,
            } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.05, 4.0)).clamp(0.25, 20.0);
                let gain_db = self.values[*db].clamp(-36.0, 36.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    gain_db,
                    eff_sr,
                    BiquadMode::PeakEq,
                )
            }
            UgenOp::BLowShelf {
                input,
                freq,
                rs,
                db,
            } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let s = 1.0 / finite_or(self.values[*rs], 1.0).clamp(0.25, 10.0);
                let gain_db = self.values[*db].clamp(-36.0, 36.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    s,
                    gain_db,
                    eff_sr,
                    BiquadMode::LowShelf,
                )
            }
            UgenOp::BHiShelf {
                input,
                freq,
                rs,
                db,
            } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let s = 1.0 / finite_or(self.values[*rs], 1.0).clamp(0.25, 10.0);
                let gain_db = self.values[*db].clamp(-36.0, 36.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    s,
                    gain_db,
                    eff_sr,
                    BiquadMode::HighShelf,
                )
            }
            UgenOp::BAllPass { input, freq, rq } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*rq].clamp(0.01, 4.0)).clamp(0.25, 100.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::AllPass,
                )
            }
            UgenOp::Hpz1(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.5 * (x - st.x1);
                st.x1 = x;
                y
            }
            UgenOp::Lpz1(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.5 * (x + st.x1);
                st.x1 = x;
                y
            }
            UgenOp::Hpz2(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.25 * (x - 2.0 * st.x1 + st.x2);
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Lpz2(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.25 * (x + 2.0 * st.x1 + st.x2);
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Bpz2(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.5 * (x - st.x2);
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Brz2(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = 0.5 * (x + st.x2);
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Delay1(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Delay2(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = st.x2;
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::Hasher(input) => {
                let mut z = (self.values[*input] as f32).to_bits();
                z = z.wrapping_add(0x9e37_79b9);
                z = (z ^ (z >> 16)).wrapping_mul(0x85eb_ca6b);
                z = (z ^ (z >> 13)).wrapping_mul(0xc2b2_ae35);
                z ^= z >> 16;
                ((z as f64) / (u32::MAX as f64)) * 2.0 - 1.0
            }
            UgenOp::MantissaMask { input, bits } => {
                let x = self.values[*input] as f32;
                let keep = (self.values[*bits].round() as i32).clamp(0, 23) as u32;
                let shift = 23u32.saturating_sub(keep);
                let mask = !((1u32 << shift).wrapping_sub(1));
                f32::from_bits(x.to_bits() & mask) as f64
            }
            UgenOp::Integrator { input, coef } => {
                let x = self.values[*input];
                let c = self.values[*coef].clamp(-0.9999, 0.9999);
                let st = &mut self.states[idx];
                st.z1 = sanitize_value(x + c * st.z1);
                st.z1
            }
            UgenOp::Slope(input) => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let y = (x - st.x1) * eff_sr;
                st.x1 = x;
                y
            }
            UgenOp::Resonz { input, freq, bwr } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(10.0, eff_sr * 0.45);
                let q = (1.0 / self.values[*bwr].clamp(0.005, 4.0)).clamp(0.25, 200.0);
                biquad_tick(
                    &mut self.states[idx],
                    x,
                    f,
                    q,
                    0.0,
                    eff_sr,
                    BiquadMode::Bandpass,
                )
            }
            UgenOp::Ringz { input, freq, decay } => {
                let x = finite_or(self.values[*input], 0.0);
                let f = finite_or(self.values[*freq], 440.0).clamp(10.0, (eff_sr * 0.45).max(10.0));
                let dec = finite_or(self.values[*decay], 0.1).max(0.0005);
                let st = &mut self.states[idx];
                if f != st.bq_freq || dec != st.bq_q || eff_sr != st.bq_sr {
                    let r = (-6.907_755_278_982_137 / (dec * eff_sr))
                        .exp()
                        .clamp(0.0, 0.999_999);
                    st.bq_freq = f;
                    st.bq_q = dec;
                    st.bq_sr = eff_sr;
                    st.bq_b1 = 2.0 * r * (TAU * f / eff_sr).cos();
                    st.bq_b2 = -(r * r);
                }
                let y0 = sanitize(x + st.bq_b1 * st.z1 + st.bq_b2 * st.z2);
                let out = 0.5 * (y0 - st.z2);
                st.z2 = st.z1;
                st.z1 = y0;
                out
            }
            UgenOp::Formlet {
                input,
                freq,
                attack,
                decay,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let f = finite_or(self.values[*freq], 440.0).clamp(10.0, (eff_sr * 0.45).max(10.0));
                let att = finite_or(self.values[*attack], 0.01).max(0.0005);
                let dec = finite_or(self.values[*decay], 0.1).max(0.0005);
                let st = &mut self.states[idx];
                if f != st.bq_freq || att != st.bq_q || dec != st.bq_db || eff_sr != st.bq_sr {
                    let cos_w = (TAU * f / eff_sr).cos();
                    let r_d = (-6.907_755_278_982_137 / (dec * eff_sr))
                        .exp()
                        .clamp(0.0, 0.999_999);
                    let r_a = (-6.907_755_278_982_137 / (att * eff_sr))
                        .exp()
                        .clamp(0.0, 0.999_999);
                    st.bq_freq = f;
                    st.bq_q = att;
                    st.bq_db = dec;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = 2.0 * r_d * cos_w;
                    st.bq_b1 = -(r_d * r_d);
                    st.bq_a1 = 2.0 * r_a * cos_w;
                    st.bq_a2 = -(r_a * r_a);
                }
                let yd0 = sanitize(x + st.bq_b0 * st.z1 + st.bq_b1 * st.z2);
                let out_d = 0.25 * (yd0 - st.z2);
                st.z2 = st.z1;
                st.z1 = yd0;
                let ya0 = sanitize(x + st.bq_a1 * st.z3 + st.bq_a2 * st.z4);
                let out_a = 0.25 * (ya0 - st.z4);
                st.z4 = st.z3;
                st.z3 = ya0;
                out_d - out_a
            }
            UgenOp::MoogFF { input, freq, gain } => {
                let x = finite_or(self.values[*input], 0.0);
                let fc =
                    finite_or(self.values[*freq], 1_000.0).clamp(20.0, (eff_sr * 0.45).max(20.0));
                let k = finite_or(self.values[*gain], 0.0).clamp(0.0, 4.0);
                let st = &mut self.states[idx];
                // Exact Fontana (2007) zero-delay-feedback bilinear ladder matching SC `MoogFF`.
                if fc != st.bq_freq || eff_sr != st.bq_sr {
                    let g = (PI * fc / eff_sr).tan();
                    let inv = 1.0 / (1.0 + g);
                    let b0 = g * inv;
                    let a1 = (g - 1.0) * inv;
                    let b0_2 = b0 * b0;
                    st.bq_freq = fc;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = b0;
                    st.bq_a1 = a1;
                    st.bq_b2 = b0_2 * b0_2;
                }
                let b0 = st.bq_b0;
                let a1 = st.bq_a1;
                let b0_4 = st.bq_b2;
                let past = b0 * (b0 * (b0 * st.z1 + st.z2) + st.z3) + st.z4;
                let y4 = (b0_4 * x + past) / (1.0 + k * b0_4);
                let u = x - k * y4;
                let y1 = b0 * u + st.z1;
                st.z1 = sanitize(b0 * u - a1 * y1);
                let y2 = b0 * y1 + st.z2;
                st.z2 = sanitize(b0 * y1 - a1 * y2);
                let y3 = b0 * y2 + st.z3;
                st.z3 = sanitize(b0 * y2 - a1 * y3);
                let out = b0 * y3 + st.z4;
                st.z4 = sanitize(b0 * y3 - a1 * out);
                out
            }
            UgenOp::OnePole { input, coef } => {
                let x = finite_or(self.values[*input], 0.0);
                let c = finite_or(self.values[*coef], 0.0).clamp(-0.9999, 0.9999);
                let st = &mut self.states[idx];
                st.z1 = sanitize_value((1.0 - c.abs()) * x + c * st.z1);
                st.z1
            }
            UgenOp::OneZero { input, coef } => {
                let x = self.values[*input];
                let c = self.values[*coef].clamp(-1.0, 1.0);
                let st = &mut self.states[idx];
                let y = (1.0 - c.abs()) * x + c * st.x1;
                st.x1 = x;
                y
            }
            UgenOp::TwoZero {
                input,
                freq,
                radius,
            } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(1.0, eff_sr * 0.49);
                let r = self.values[*radius].clamp(0.0, 1.0);
                let b1 = -2.0 * r * (TAU * f / eff_sr).cos();
                let b2 = r * r;
                let st = &mut self.states[idx];
                let y = x + b1 * st.x1 + b2 * st.x2;
                st.x2 = st.x1;
                st.x1 = x;
                y
            }
            UgenOp::TwoPole {
                input,
                freq,
                radius,
            } => {
                let x = self.values[*input];
                let f = self.values[*freq].clamp(1.0, eff_sr * 0.49);
                let r = self.values[*radius].clamp(0.0, 0.999);
                let a1 = 2.0 * r * (TAU * f / eff_sr).cos();
                let a2 = -(r * r);
                let st = &mut self.states[idx];
                let y = sanitize(x + a1 * st.z1 + a2 * st.z2).clamp(-10.0, 10.0);
                st.z2 = st.z1;
                st.z1 = y;
                y
            }
            UgenOp::Fos { input, a0, a1, b1 } => {
                let x = self.values[*input];
                let c0 = self.values[*a0];
                let c1 = self.values[*a1];
                let fb1 = self.values[*b1].clamp(-0.999, 0.999);
                let st = &mut self.states[idx];
                let y = sanitize(c0 * x + c1 * st.x1 + fb1 * st.z1).clamp(-10.0, 10.0);
                st.x1 = x;
                st.z1 = y;
                y
            }
            UgenOp::Sos {
                input,
                a0,
                a1,
                a2,
                b1,
                b2,
            } => {
                let x = self.values[*input];
                let c0 = self.values[*a0];
                let c1 = self.values[*a1];
                let c2 = self.values[*a2];
                let fb1 = self.values[*b1].clamp(-1.99, 1.99);
                let fb2 = self.values[*b2].clamp(-0.999, 0.999);
                let st = &mut self.states[idx];
                let y = sanitize(c0 * x + c1 * st.x1 + c2 * st.x2 + fb1 * st.z1 + fb2 * st.z2)
                    .clamp(-10.0, 10.0);
                st.x2 = st.x1;
                st.x1 = x;
                st.z2 = st.z1;
                st.z1 = y;
                y
            }
            UgenOp::Median { input, length } => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                if *length >= 5 {
                    st.z4 = st.z3;
                    st.z3 = st.z2;
                    st.z2 = st.z1;
                    st.z1 = st.x1;
                    st.x1 = x;
                    let mut arr = [st.x1, st.z1, st.z2, st.z3, st.z4];
                    arr.sort_by(|a, b| a.total_cmp(b));
                    arr[2]
                } else {
                    st.z2 = st.z1;
                    st.z1 = x;
                    let (a, b, c) = (st.z2, st.z1, st.x1);
                    st.x1 = st.z2;
                    let mut arr = [a, b, c];
                    arr.sort_by(|u, v| u.total_cmp(v));
                    arr[1]
                }
            }
            UgenOp::Spring {
                input,
                spring,
                damp,
            } => {
                let k = self.values[*spring].clamp(0.0, 50_000.0);
                let d = self.values[*damp].clamp(0.0, 1.0);
                let st = &mut self.states[idx];
                let force = sanitize_value(self.values[*input] - st.z1 * k);
                st.z2 = sanitize_value((st.z2 + force) * (1.0 - d)).clamp(-1e4, 1e4);
                st.z1 = sanitize_value(st.z1 + st.z2 * dt).clamp(-1e4, 1e4);
                force
            }
            UgenOp::TBall {
                input,
                gravity,
                damp,
                friction,
            } => {
                let sf = self.values[*input];
                let g = self.values[*gravity].max(0.01);
                let d = self.values[*damp].clamp(0.0, 0.999);
                let fr = self.values[*friction].clamp(0.0, 1.0);
                let st = &mut self.states[idx];
                // Rising impulse launches the ball upward; bounces emit crisp impulses.
                let rising = sf > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = sf;
                if rising {
                    st.z1 = sf.abs().max(0.5);
                    st.z2 = 0.0;
                }
                let mut imp = 0.0;
                if st.z1 > 0.0 || st.z2 > 0.0 {
                    let step = dt * 20.0;
                    st.z2 -= g * step;
                    st.z1 += st.z2 * step;
                    if st.z1 <= 0.0 && st.z2 < 0.0 {
                        st.z1 = 0.0;
                        imp = (-st.z2).clamp(0.0, 1.0);
                        st.z2 = -st.z2 * (1.0 - d) * (1.0 - fr * 0.5);
                        if st.z2 < 1e-4 {
                            st.z2 = 0.0;
                        }
                    }
                }
                imp
            }
            UgenOp::LeakDc { input, coef } => {
                let x = self.values[*input];
                let c = self.values[*coef].clamp(0.0, 0.9999);
                let st = &mut self.states[idx];
                let y = x - st.x1 + c * st.z1;
                st.x1 = x;
                st.z1 = sanitize(y);
                st.z1
            }
            UgenOp::Limiter {
                input,
                level,
                dur,
                normalize,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let lim = finite_or(self.values[*level], 1.0).abs().max(0.001);
                let rel = finite_or(self.values[*dur], 0.01).max(0.002);
                let st = &mut self.states[idx];
                if !st.z1.is_finite() {
                    st.z1 = 0.0;
                }
                if rel != st.bq_freq || eff_sr != st.bq_sr {
                    st.bq_freq = rel;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = (-1.0 / (rel * eff_sr)).exp();
                }
                let peak = x.abs().min(1e6);
                st.z1 = if peak > st.z1 {
                    peak
                } else {
                    peak + st.bq_b0 * (st.z1 - peak)
                };
                let gain = if *normalize {
                    if st.z1 > 1e-5 {
                        (lim / st.z1).min(1000.0)
                    } else {
                        0.0
                    }
                } else if st.z1 > lim {
                    lim / st.z1
                } else {
                    1.0
                };
                x * gain
            }
            UgenOp::Compander {
                input,
                control,
                thresh,
                slope_below,
                slope_above,
                clamp_time,
                relax_time,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let ctrl = finite_or(self.values[*control], 0.0).abs();
                let th = finite_or(self.values[*thresh], 0.5).abs().max(1e-5);
                let sb = finite_or(self.values[*slope_below], 1.0);
                let sa = finite_or(self.values[*slope_above], 1.0);
                let ct = finite_or(self.values[*clamp_time], 0.01).max(0.0005);
                let rt = finite_or(self.values[*relax_time], 0.1).max(0.001);
                let st = &mut self.states[idx];
                if !st.z1.is_finite() {
                    st.z1 = 0.0;
                }
                let coef = if ctrl > st.z1 {
                    (-1.0 / (ct * eff_sr)).exp()
                } else {
                    (-1.0 / (rt * eff_sr)).exp()
                };
                st.z1 = sanitize_value(ctrl + coef * (st.z1 - ctrl));
                let env = st.z1.max(1e-6);
                let ratio = env / th;
                let gain = if ratio < 1.0 {
                    ratio.powf(sb - 1.0)
                } else {
                    ratio.powf(sa - 1.0)
                };
                x * gain.clamp(0.0, 16.0)
            }

            // --- Delays, reverbs, smoothing, and spatial ---
            UgenOp::Delay { input, time, .. } => {
                let x = finite_or(self.values[*input], 0.0);
                let d = (finite_or(self.values[*time], 0.0).max(0.0) * eff_sr).max(1.0);
                let st = &mut self.states[idx];
                if let Some(ring) = &mut st.delay {
                    let y = ring.read_linear(d);
                    ring.push(x);
                    y
                } else {
                    x
                }
            }
            UgenOp::Comb {
                input,
                delay,
                decay,
                ..
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let d_secs = finite_or(self.values[*delay], 0.01).clamp(0.0001, MAX_DELAY_SECS);
                let dec = finite_or(self.values[*decay], 0.0);
                let d_samples = (d_secs * eff_sr).max(1.0);
                let fb = if dec.abs() < 1e-6 {
                    0.0
                } else {
                    let mag = 0.001_f64.powf(d_secs / dec.abs()).clamp(0.0, 0.999);
                    if dec < 0.0 { -mag } else { mag }
                };
                let st = &mut self.states[idx];
                if let Some(ring) = &mut st.delay {
                    let y = ring.read_linear(d_samples);
                    ring.push(x + y * fb);
                    y
                } else {
                    x
                }
            }
            UgenOp::Allpass {
                input,
                delay,
                decay,
                ..
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let d_secs = finite_or(self.values[*delay], 0.01).clamp(0.0001, MAX_DELAY_SECS);
                let dec = finite_or(self.values[*decay], 0.0);
                let d_samples = (d_secs * eff_sr).max(1.0);
                let g = if dec.abs() < 1e-6 {
                    0.0
                } else {
                    let mag = 0.001_f64.powf(d_secs / dec.abs()).clamp(0.0, 0.99);
                    if dec < 0.0 { -mag } else { mag }
                };
                let st = &mut self.states[idx];
                if let Some(ring) = &mut st.delay {
                    let delayed = ring.read_linear(d_samples);
                    let v = x + delayed * g;
                    ring.push(v);
                    delayed - v * g
                } else {
                    x
                }
            }
            UgenOp::FreeVerb {
                input,
                mix,
                room,
                damp,
            } => {
                let x = self.values[*input];
                let m = self.values[*mix].clamp(0.0, 1.0);
                let r = self.values[*room].clamp(0.0, 1.0);
                let d = self.values[*damp].clamp(0.0, 1.0);
                let wet = self.states[idx]
                    .reverb
                    .as_mut()
                    .map_or(0.0, |rev| rev.process(x, r, d));
                x * (1.0 - m) + wet * m
            }
            UgenOp::GVerb {
                input,
                roomsize,
                revtime,
                damping,
                drylevel,
                earlyref,
                tail,
                ..
            } => {
                let x = self.values[*input];
                let r = ((self.values[*roomsize] / 100.0) * 0.4
                    + (self.values[*revtime] / 10.0) * 0.6)
                    .clamp(0.1, 0.98);
                let d = self.values[*damping].clamp(0.0, 0.95);
                let dry = self.values[*drylevel].clamp(0.0, 2.0);
                let wet_gain = self.values[*earlyref].clamp(0.0, 2.0) * 1.7
                    + self.values[*tail].clamp(0.0, 2.0) * 3.2;
                let wet = self.states[idx]
                    .reverb
                    .as_mut()
                    .map_or(0.0, |rev| rev.process(x, r, d));
                x * dry + wet * wet_gain
            }
            UgenOp::Lag { input, time, order } => {
                let x = sanitize_value(self.values[*input]);
                let t = finite_or(self.values[*time], 0.1).max(1e-5);
                let st = &mut self.states[idx];
                if t != st.bq_freq || eff_sr != st.bq_sr {
                    st.bq_freq = t;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = (-6.907755 / (t * eff_sr)).exp().clamp(0.0, 0.99999);
                }
                if st.counter == 0 {
                    st.counter = 1;
                    st.z1 = x;
                    st.z2 = x;
                    st.z3 = x;
                } else {
                    let c = st.bq_b0;
                    st.z1 = sanitize_value(x + c * (st.z1 - x));
                    if *order >= 2 {
                        st.z2 = sanitize_value(st.z1 + c * (st.z2 - st.z1));
                    }
                    if *order >= 3 {
                        st.z3 = sanitize_value(st.z2 + c * (st.z3 - st.z2));
                    }
                }
                if *order >= 3 {
                    st.z3
                } else if *order >= 2 {
                    st.z2
                } else {
                    st.z1
                }
            }
            UgenOp::LagUD { input, up, down } => {
                let x = sanitize_value(self.values[*input]);
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.z1 = x;
                } else {
                    let t = if x >= st.z1 {
                        finite_or(self.values[*up], 0.1).max(1e-5)
                    } else {
                        finite_or(self.values[*down], 0.1).max(1e-5)
                    };
                    let c = (-6.907755 / (t * eff_sr)).exp().clamp(0.0, 0.99999);
                    st.z1 = sanitize_value(x + c * (st.z1 - x));
                }
                st.z1
            }
            UgenOp::Slew { input, up, down } => {
                let x = sanitize_value(self.values[*input]);
                let max_up = finite_or(self.values[*up], 1.0).max(0.0) * dt;
                let max_dn = finite_or(self.values[*down], 1.0).max(0.0) * dt;
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.z1 = x;
                } else {
                    let delta = x - st.z1;
                    st.z1 = sanitize_value(
                        st.z1
                            + if delta > max_up {
                                max_up
                            } else if delta < -max_dn {
                                -max_dn
                            } else {
                                delta
                            },
                    );
                }
                st.z1
            }
            UgenOp::FreqShift { input, freq, phase } => {
                let x = self.values[*input];
                let f = self.values[*freq];
                let p = self.values[*phase];
                let st = &mut self.states[idx];
                let (i_sig, q_sig) = st.hilbert.as_deref_mut().map_or((x, 0.0), |h| h.process(x));
                let ang = st.phase + p;
                let y = i_sig * ang.cos() - q_sig * ang.sin();
                st.phase = (st.phase + TAU * f * dt).rem_euclid(TAU);
                y
            }
            UgenOp::Hilbert { input, imag } => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                let (i_sig, q_sig) = st.hilbert.as_deref_mut().map_or((x, 0.0), |h| h.process(x));
                if *imag { q_sig } else { i_sig }
            }
            UgenOp::XFade2 { a, b, pan, level } => {
                let va = self.values[*a];
                let vb = self.values[*b];
                let p = (self.values[*pan].clamp(-1.0, 1.0) * 0.5 + 0.5) * FRAC_PI_2;
                let lvl = self.values[*level];
                (va * p.cos() + vb * p.sin()) * lvl
            }
            UgenOp::LinXFade2 { a, b, pan, level } => {
                let va = self.values[*a];
                let vb = self.values[*b];
                let p = self.values[*pan].clamp(-1.0, 1.0) * 0.5 + 0.5;
                let lvl = self.values[*level];
                (va * (1.0 - p) + vb * p) * lvl
            }
            UgenOp::PitchShift {
                input,
                window_size,
                pitch_ratio,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let ratio = finite_or(self.values[*pitch_ratio], 1.0).clamp(0.05, 8.0);
                let st = &mut self.states[idx];
                if let Some(ring) = st.delay.as_mut() {
                    let cap = ring.buf.len();
                    let win_samps = (finite_or(self.values[*window_size], 0.2).clamp(0.005, 0.9)
                        * eff_sr)
                        .clamp(64.0, (cap.saturating_sub(4)).max(64) as f64);
                    ring.push(x);
                    let rate_inc = (1.0 - ratio) / win_samps;
                    let p0 = st.phase;
                    let p1 = (p0 + 0.5).rem_euclid(1.0);
                    let g0 =
                        ring.read_linear(p0 * win_samps + 2.0) * (0.5 - 0.5 * (TAU * p0).cos());
                    let g1 =
                        ring.read_linear(p1 * win_samps + 2.0) * (0.5 - 0.5 * (TAU * p1).cos());
                    st.phase = (p0 + rate_inc).rem_euclid(1.0);
                    g0 + g1
                } else {
                    x
                }
            }
            UgenOp::Select {
                which,
                inputs,
                crossfade,
            } => {
                if inputs.is_empty() {
                    0.0
                } else if inputs.len() == 1 {
                    self.values[inputs[0]]
                } else {
                    let max_idx = (inputs.len() - 1) as f64;
                    let pos = self.values[*which].clamp(0.0, max_idx);
                    if *crossfade {
                        let i0 = (pos.floor() as usize).min(inputs.len() - 1);
                        let i1 = (i0 + 1).min(inputs.len() - 1);
                        let frac = (pos - i0 as f64).clamp(0.0, 1.0);
                        let angle = frac * FRAC_PI_2;
                        self.values[inputs[i0]] * angle.cos()
                            + self.values[inputs[i1]] * angle.sin()
                    } else {
                        let i = (pos.round() as usize).min(inputs.len() - 1);
                        self.values[inputs[i]]
                    }
                }
            }

            // --- Envelopes, triggers, and demand ---
            UgenOp::EnvGen {
                shape,
                gate: custom_gate,
                time_scale,
                done_action,
            } => {
                let g = custom_gate.map(|id| self.values[id]).unwrap_or(eff_gate);
                let ts = time_scale
                    .map(|id| finite_or(self.values[id], 1.0).clamp(1e-4, 1e4))
                    .unwrap_or(1.0);
                let st = &mut self.states[idx];
                let (y, finished) =
                    eval_env_step(shape, st, g, custom_gate.is_some(), dt / ts, &self.values);
                if finished {
                    st.node_done = true;
                    if *done_action >= 2 {
                        self.done = true;
                    }
                }
                y
            }
            UgenOp::Decay { input, decay } => {
                let x = finite_or(self.values[*input], 0.0);
                let d = finite_or(self.values[*decay], 0.1).max(1e-5);
                let st = &mut self.states[idx];
                if d != st.bq_freq || eff_sr != st.bq_sr {
                    st.bq_freq = d;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = (-6.907755 / (d * eff_sr)).exp();
                }
                st.z1 = sanitize_value(x + st.bq_b0 * st.z1);
                st.z1
            }
            UgenOp::Decay2 {
                input,
                attack,
                decay,
            } => {
                let x = finite_or(self.values[*input], 0.0);
                let a = finite_or(self.values[*attack], 0.01).max(1e-5);
                let d = finite_or(self.values[*decay], 0.1).max(1e-5);
                let st = &mut self.states[idx];
                if a != st.bq_freq || d != st.bq_q || eff_sr != st.bq_sr {
                    st.bq_freq = a;
                    st.bq_q = d;
                    st.bq_sr = eff_sr;
                    st.bq_b0 = (-6.907755 / (a * eff_sr)).exp();
                    st.bq_b1 = (-6.907755 / (d * eff_sr)).exp();
                }
                st.z1 = sanitize_value(x + st.bq_b1 * st.z1);
                st.z2 = sanitize_value(x + st.bq_b0 * st.z2);
                st.z1 - st.z2
            }
            UgenOp::Line {
                start,
                end,
                dur,
                exp,
                done_action,
            } => {
                let s = self.values[*start];
                let e = self.values[*end];
                let d = self.values[*dur].max(1e-5);
                let st = &mut self.states[idx];
                let t = (st.env_time / d).clamp(0.0, 1.0);
                st.env_time += dt;
                if st.env_time >= d {
                    st.node_done = true;
                    if *done_action >= 2 {
                        self.done = true;
                    }
                }
                if *exp && s > 0.0 && e > 0.0 {
                    s * (e / s).powf(t)
                } else {
                    s + (e - s) * t
                }
            }
            UgenOp::Impulse { freq, phase } => {
                let f = self.values[*freq].max(0.0);
                let p_init = self.values[*phase];
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.counter = 1;
                    st.phase = p_init.rem_euclid(1.0);
                    if st.phase < 1e-9 { 1.0 } else { 0.0 }
                } else {
                    st.phase += f * dt;
                    if st.phase >= 1.0 {
                        st.phase -= st.phase.floor();
                        1.0
                    } else {
                        0.0
                    }
                }
            }
            UgenOp::PulseDivider { trig, div, start } => {
                let t = self.values[*trig];
                let d = self.values[*div].max(1.0).round() as usize;
                let s = self.values[*start].max(0.0).round() as usize;
                let st = &mut self.states[idx];
                let rising = t > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = t;
                if rising {
                    let count = st.counter;
                    st.counter = count.wrapping_add(1);
                    if count >= s && (count - s).is_multiple_of(d) {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            }
            UgenOp::PulseCount { trig, reset } => {
                let tr = self.values[*trig];
                let rs = self.values[*reset];
                let st = &mut self.states[idx];
                let rising_r = rs > 0.0 && st.z1 <= 0.0;
                st.z1 = rs;
                if rising_r {
                    st.counter = 0;
                }
                let rising_t = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising_t {
                    st.counter = st.counter.wrapping_add(1);
                }
                st.counter as f64
            }
            UgenOp::CoinGate { prob, trig } => {
                let p = self.values[*prob].clamp(0.0, 1.0);
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising && st.next_rand_unit() < p {
                    1.0
                } else {
                    0.0
                }
            }
            UgenOp::Changed { input, threshold } => {
                let x = self.values[*input];
                let th = self.values[*threshold].abs();
                let st = &mut self.states[idx];
                let changed = st.counter > 0 && (x - st.x1).abs() > th;
                st.counter = 1;
                st.x1 = x;
                if changed { 1.0 } else { 0.0 }
            }
            UgenOp::TDelay { trig, dur } => {
                let tr = self.values[*trig];
                let d = finite_or(self.values[*dur], 0.0).max(0.0);
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if st.counter > 0 {
                    st.counter -= 1;
                    if st.counter == 0 { 1.0 } else { 0.0 }
                } else if rising {
                    let n = (d * eff_sr).round() as usize;
                    if n == 0 {
                        1.0
                    } else {
                        st.counter = n;
                        0.0
                    }
                } else {
                    0.0
                }
            }
            UgenOp::InRange { input, lo, hi } => {
                let x = self.values[*input];
                let l = self.values[*lo];
                let h = self.values[*hi];
                if x >= l && x <= h { 1.0 } else { 0.0 }
            }
            UgenOp::DetectSilence {
                input,
                amp,
                time,
                done_action,
            } => {
                let x = self.values[*input].abs();
                let thresh = self.values[*amp].abs();
                let dur = self.values[*time].max(0.0);
                let st = &mut self.states[idx];
                if x < thresh {
                    st.phase += dt;
                    if st.phase >= dur {
                        if *done_action >= 2 {
                            self.done = true;
                        }
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    st.phase = 0.0;
                    0.0
                }
            }
            UgenOp::FreeSelf { trig } => {
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    self.done = true;
                }
                tr
            }
            UgenOp::FreeSelfWhenDone { src } => {
                let src_idx = *src;
                if let Some(src_st) = self.states.get(src_idx)
                    && matches!(
                        self.graph.nodes.get(src_idx).map(|n| &n.op),
                        Some(
                            UgenOp::EnvGen { .. }
                                | UgenOp::Line { .. }
                                | UgenOp::PlayBuf { .. }
                                | UgenOp::Linen { .. }
                                | UgenOp::LfGauss { .. }
                                | UgenOp::RecordBuf { .. }
                                | UgenOp::Duty { .. }
                        )
                    )
                    && src_st.node_done
                {
                    self.done = true;
                }
                0.0
            }
            UgenOp::DegreeToKey {
                bufnum,
                input,
                octave,
            } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let deg = self.values[*input];
                let oct = self.values[*octave];
                if let Some(buf) = buffers.get(b_idx)
                    && buf.frames() > 0
                {
                    let n = buf.frames() as i64;
                    let d = deg.floor() as i64;
                    let oct_shift = d.div_euclid(n) as f64;
                    let idx_in = d.rem_euclid(n) as usize;
                    let key = buf.read_linear(idx_in as f64, 0, false);
                    oct_shift * oct + key
                } else {
                    deg
                }
            }
            UgenOp::Linen {
                gate,
                attack,
                sus_level,
                release,
                done_action,
            } => {
                let g = self.values[*gate];
                let att = self.values[*attack].max(1e-5);
                let sus = self.values[*sus_level].max(0.0);
                let rel = self.values[*release].max(1e-5);
                let st = &mut self.states[idx];
                // stage in st.counter: 0=idle, 1=attack (runs to sus even on short trigger), 2=sustain, 3=release
                match st.counter {
                    0 => {
                        if g > 0.0 {
                            st.counter = 1;
                            st.z1 = 1.0;
                            st.phase = (st.phase + (sus / att) * dt).min(sus);
                            if st.phase >= sus {
                                st.counter = if g > 0.0 { 2 } else { 3 };
                            }
                        }
                    }
                    1 => {
                        st.phase = (st.phase + (sus / att) * dt).min(sus);
                        if st.phase >= sus {
                            st.counter = if g > 0.0 { 2 } else { 3 };
                        }
                    }
                    2 => {
                        st.phase = sus;
                        if g <= 0.0 {
                            st.counter = 3;
                        }
                    }
                    _ => {
                        if g > 0.0 {
                            st.counter = 1;
                            st.phase = (st.phase + (sus / att) * dt).min(sus);
                        } else {
                            st.phase = (st.phase - (sus.max(1e-5) / rel) * dt).max(0.0);
                            if st.phase <= 0.0 {
                                st.counter = 0;
                                if st.z1 > 0.5 {
                                    st.node_done = true;
                                    if *done_action >= 2 {
                                        self.done = true;
                                    }
                                }
                            }
                        }
                    }
                }
                st.phase
            }
            UgenOp::Schmidt { input, lo, hi } => {
                let x = self.values[*input];
                let l = self.values[*lo];
                let h = self.values[*hi];
                let st = &mut self.states[idx];
                if x > h {
                    st.held = 1.0;
                } else if x < l {
                    st.held = 0.0;
                }
                st.held
            }
            UgenOp::Amplitude {
                input,
                attack,
                release,
            } => {
                let x = finite_or(self.values[*input], 0.0).abs();
                let att = finite_or(self.values[*attack], 0.01).max(1e-5);
                let rel = finite_or(self.values[*release], 0.01).max(1e-5);
                let st = &mut self.states[idx];
                if !st.z1.is_finite() {
                    st.z1 = 0.0;
                }
                let coef = if x > st.z1 {
                    (-1.0 / (att * eff_sr)).exp()
                } else {
                    (-1.0 / (rel * eff_sr)).exp()
                };
                st.z1 = sanitize_value(x + coef * (st.z1 - x));
                st.z1
            }
            UgenOp::Peak { input, trig } => {
                let x = self.values[*input].abs();
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising || st.counter == 0 {
                    st.counter = 1;
                    st.held = x;
                } else if x > st.held {
                    st.held = x;
                }
                st.held
            }
            UgenOp::RunningMax { input, trig } => {
                let x = self.values[*input];
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising || st.counter == 0 {
                    st.counter = 1;
                    st.held = x;
                } else if x > st.held {
                    st.held = x;
                }
                st.held
            }
            UgenOp::RunningMin { input, trig } => {
                let x = self.values[*input];
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising || st.counter == 0 {
                    st.counter = 1;
                    st.held = x;
                } else if x < st.held {
                    st.held = x;
                }
                st.held
            }
            UgenOp::RunningSum { input, num_samples } => {
                let x = sanitize_value(self.values[*input]);
                let st = &mut self.states[idx];
                if let Some(ring) = st.delay.as_mut() {
                    let win = (*num_samples).clamp(1, ring.buf.len());
                    let pos = st.counter % win;
                    let old = if pos < ring.written {
                        ring.buf[pos]
                    } else {
                        0.0
                    };
                    ring.buf[pos] = x;
                    ring.written = ring.written.max(pos + 1);
                    st.counter = (pos + 1) % win;
                    st.z1 = sanitize_value(st.z1 + x - old);
                    if st.counter == 0 {
                        let filled = win.min(ring.written);
                        st.z1 = sanitize_value(ring.buf[..filled].iter().copied().sum());
                    }
                    st.z1
                } else {
                    x
                }
            }
            UgenOp::AmpCompA {
                freq,
                root,
                min_amp,
                root_amp,
            } => {
                // SuperCollider FilterUGens.cpp IEC 61672 A-weighting compensation curve.
                const C1: f64 = 424.318_677_406_01;
                const C2: f64 = 11_589.093_052_022;
                const C3: f64 = 544_440.670_460_57;
                const C4: f64 = 148_698_928.243_09;
                const MAX_RA: f64 = 0.919_500_856_866_4;
                let a_level = |f: f64| -> f64 {
                    let r = f * f;
                    let d = (r + C1) * (r + C4) * ((r + C2) * (r + C3)).sqrt();
                    let ra = if d > 1e-12 { (C4 * r * r) / d } else { 0.0 };
                    (1.0 - ra / MAX_RA).max(0.0)
                };
                let f = self.values[*freq].abs();
                let r = self.values[*root].abs();
                let min_a = self.values[*min_amp];
                let root_a = self.values[*root_amp];
                let root_lvl = a_level(r).max(1e-6);
                let scale = (root_a - min_a) / root_lvl;
                sanitize_value(min_a + scale * a_level(f))
            }
            UgenOp::PeakFollower { input, decay } => {
                let x = finite_or(self.values[*input], 0.0).abs();
                let d = finite_or(self.values[*decay], 0.999).clamp(0.0, 0.999_999);
                let st = &mut self.states[idx];
                if !st.z1.is_finite() {
                    st.z1 = 0.0;
                }
                st.z1 = sanitize_value(if x >= st.z1 { x } else { st.z1 * d });
                st.z1
            }
            UgenOp::ZeroCrossing { input } => {
                let x = self.values[*input];
                let st = &mut self.states[idx];
                st.counter = st.counter.saturating_add(1);
                if st.x1 <= 0.0 && x > 0.0 {
                    st.z1 = eff_sr / (st.counter.max(1) as f64);
                    st.counter = 0;
                }
                st.x1 = x;
                st.z1
            }
            UgenOp::TWindex {
                trig,
                weights,
                normalize,
            } => {
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if (rising || st.counter == 0) && !weights.is_empty() {
                    st.counter = 1;
                    let mut total = 0.0;
                    for &w in weights {
                        total += self.values[w].max(0.0);
                    }
                    let u = st.next_rand_unit()
                        * if *normalize || total <= 0.0 {
                            total.max(1e-9)
                        } else {
                            1.0
                        };
                    let mut acc = 0.0;
                    let mut chosen = weights.len() - 1;
                    for (i, &w) in weights.iter().enumerate() {
                        acc += self.values[w].max(0.0);
                        if u <= acc {
                            chosen = i;
                            break;
                        }
                    }
                    st.held = chosen as f64;
                }
                st.held
            }
            UgenOp::Phasor {
                trig,
                rate: rate_id,
                start,
                end,
                reset_pos,
            } => {
                let tr = self.values[*trig];
                let r = self.values[*rate_id];
                let s = self.values[*start];
                let e = self.values[*end];
                let rp = self.values[*reset_pos];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if st.counter == 0 {
                    st.phase = s;
                    st.counter = 1;
                } else if rising {
                    st.phase = rp;
                }
                let y = st.phase;
                st.phase += r;
                let span = e - s;
                if span.abs() > 1e-9 {
                    if span > 0.0 && (st.phase >= e || st.phase < s) {
                        st.phase = s + (st.phase - s).rem_euclid(span);
                    } else if span < 0.0 && (st.phase <= e || st.phase > s) {
                        st.phase = s - (s - st.phase).rem_euclid(-span);
                    }
                }
                y
            }
            UgenOp::Sweep {
                trig,
                rate: rate_id,
            } => {
                let tr = self.values[*trig];
                let r = self.values[*rate_id];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.phase = 0.0;
                }
                let y = st.phase;
                st.phase += r * dt;
                y
            }
            UgenOp::Latch { input, trig } => {
                let x = self.values[*input];
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.held = x;
                }
                st.held
            }
            UgenOp::GateUgen { input, trig } => {
                let x = self.values[*input];
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                if tr > 0.0 {
                    st.held = x;
                }
                st.held
            }
            UgenOp::Trig {
                input,
                dur,
                latch_amp,
            } => {
                let tr = finite_or(self.values[*input], 0.0);
                let d = finite_or(self.values[*dur], dt).max(dt);
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.env_time = d;
                    st.held = if *latch_amp { tr } else { 1.0 };
                }
                if st.env_time > 0.0 {
                    st.env_time = (st.env_time - dt).max(0.0);
                    st.held
                } else {
                    0.0
                }
            }
            UgenOp::T2K { input } => {
                let x = finite_or(self.values[*input], 0.0);
                let st = &mut self.states[idx];
                if x > 0.0 && st.prev_trig <= 0.0 {
                    st.z1 = st.z1.max(x);
                }
                st.prev_trig = x;
                if self.kr_counter == 0 {
                    st.held = st.z1;
                    st.z1 = 0.0;
                }
                st.held
            }
            UgenOp::T2A { input } => {
                let x = finite_or(self.values[*input], 0.0);
                let st = &mut self.states[idx];
                let rising = x > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = x;
                if rising { x } else { 0.0 }
            }
            UgenOp::Stepper {
                trig,
                reset,
                min,
                max,
                step,
                resetval,
            } => {
                let tr = self.values[*trig];
                let rst = self.values[*reset];
                let lo = self.values[*min];
                let hi = self.values[*max];
                let step_v = self.values[*step];
                let rv = self.values[*resetval];
                let st = &mut self.states[idx];
                if st.counter == 0 {
                    st.held = rv;
                    st.counter = 1;
                }
                if rst > 0.0 && st.phase2 <= 0.0 {
                    st.held = rv;
                }
                st.phase2 = rst;
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.held += step_v;
                    if st.held > hi {
                        st.held = lo;
                    } else if st.held < lo {
                        st.held = hi;
                    }
                }
                st.held
            }
            UgenOp::ToggleFF { trig } => {
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.held = if st.held > 0.5 { 0.0 } else { 1.0 };
                }
                st.held
            }
            UgenOp::SetResetFF { trig, reset } => {
                let tr = self.values[*trig];
                let rst = self.values[*reset];
                let st = &mut self.states[idx];
                let t_rise = tr > 0.0 && st.prev_trig <= 0.0;
                let r_rise = rst > 0.0 && st.phase2 <= 0.0;
                st.prev_trig = tr;
                st.phase2 = rst;
                if r_rise {
                    st.held = 0.0;
                } else if t_rise {
                    st.held = 1.0;
                }
                st.held
            }
            UgenOp::Timer { trig } => {
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    st.held = st.env_time;
                    st.env_time = 0.0;
                }
                st.env_time += dt;
                st.held
            }
            UgenOp::Demand { trig, reset, spec } => {
                let tr = self.values[*trig];
                let rst = self.values[*reset];
                let st = &mut self.states[idx];
                if rst > 0.0 && st.phase2 <= 0.0 {
                    st.counter = 0;
                    st.demand_slots.fill(state::DemandSlot::default());
                }
                st.phase2 = rst;
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if rising {
                    let (val, done) = step_demand(spec, st);
                    st.held = val;
                    if done {
                        st.node_done = true;
                    }
                }
                st.held
            }
            UgenOp::Duty {
                dur_spec,
                level_spec,
                reset,
                trigger_mode,
                done_action,
            } => {
                let rst = self.values[*reset];
                let st = &mut self.states[idx];
                let rst_rising = rst > 0.0 && st.phase2 <= 0.0;
                st.phase2 = rst;
                if rst_rising {
                    st.counter = 0;
                    st.phase = 0.0;
                    st.node_done = false;
                    st.demand_slots.fill(state::DemandSlot::default());
                }
                let mut triggered = false;
                if !st.node_done && (st.counter == 0 || st.phase <= 0.0) {
                    let cur_idx = st.counter;
                    let dur_slots = dur_spec.state_slot_count();
                    let (raw_dur, dur_done) = eval_demand_at(dur_spec, cur_idx, st, 0);
                    let (lvl_val, lvl_done) = eval_demand_at(level_spec, cur_idx, st, dur_slots);
                    if dur_done || lvl_done {
                        st.node_done = true;
                        if *done_action >= 2 {
                            self.done = true;
                        }
                    } else {
                        st.counter = cur_idx.saturating_add(1);
                        st.phase = finite_or(raw_dur, dt).max(dt);
                        st.held = lvl_val;
                        triggered = true;
                    }
                }
                st.phase -= dt;
                if *trigger_mode {
                    if triggered { st.held } else { 0.0 }
                } else {
                    st.held
                }
            }
            UgenOp::SampleRate => sr,
            UgenOp::SampleDur => 1.0 / sr,
            UgenOp::ControlRate => sr / (CONTROL_BLOCK_SIZE as f64),
            UgenOp::ControlDur => (CONTROL_BLOCK_SIZE as f64) / sr,

            // --- Buffers, buses, and local feedback ---
            UgenOp::PlayBuf {
                bufnum,
                rate: rate_id,
                trig,
                start_pos,
                loop_flag,
                done_action,
            } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let r_val = self.values[*rate_id];
                let tr = self.values[*trig];
                let start = self.values[*start_pos].max(0.0);
                let looped = self.values[*loop_flag] > 0.5;
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if st.counter == 0 || rising {
                    st.phase = start;
                    st.counter = 1;
                }
                if let Some(buf) = buffers.get(b_idx)
                    && buf.frames() > 0
                {
                    let frames = buf.frames() as f64;
                    let y = buf.read_linear(st.phase, 0, looped);
                    st.phase = finite_or(st.phase + finite_or(r_val, 0.0), 0.0);
                    if looped {
                        st.phase = st.phase.rem_euclid(frames);
                    } else if st.phase >= frames || st.phase < 0.0 {
                        st.node_done = true;
                        if *done_action >= 2 {
                            self.done = true;
                        }
                    }
                    y
                } else {
                    0.0
                }
            }
            UgenOp::BufRd {
                bufnum,
                phase,
                loop_flag,
            } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let pos = self.values[*phase];
                let looped = self.values[*loop_flag] > 0.5;
                buffers
                    .get(b_idx)
                    .map_or(0.0, |buf| buf.read_linear(pos, 0, looped))
            }
            UgenOp::RecordBuf {
                input,
                bufnum,
                offset,
                rec_level,
                pre_level,
                run,
                loop_flag,
                trig,
                done_action,
            } => {
                let x = self.values[*input];
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let off = self.values[*offset].max(0.0);
                let rec = self.values[*rec_level];
                let pre = self.values[*pre_level];
                let running = self.values[*run] > 0.0;
                let looped = self.values[*loop_flag] > 0.5;
                let tr = self.values[*trig];
                let st = &mut self.states[idx];
                let rising = tr > 0.0 && st.prev_trig <= 0.0;
                st.prev_trig = tr;
                if st.counter == 0 {
                    st.counter = 1;
                    st.phase = off;
                    st.z2 = 0.0;
                } else if rising {
                    st.phase = off;
                    st.z2 = 0.0;
                }
                if running
                    && st.z2 < 0.5
                    && let Some(buf) = buffers.get_mut(b_idx)
                {
                    let frames = buf.frames();
                    if frames > 0 {
                        let f = st.phase as usize;
                        if f < frames {
                            buf.write_sample(f, 0, rec, pre, x);
                            st.phase += 1.0;
                        }
                        if st.phase >= frames as f64 {
                            if looped {
                                st.phase = 0.0;
                            } else {
                                st.z2 = 1.0;
                                st.node_done = true;
                                if *done_action >= 2 {
                                    self.done = true;
                                }
                            }
                        }
                    }
                }
                x
            }
            UgenOp::BufWr {
                input,
                bufnum,
                phase,
                loop_flag,
            } => {
                let x = self.values[*input];
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                let pos = self.values[*phase];
                let looped = self.values[*loop_flag] > 0.5;
                if let Some(buf) = buffers.get_mut(b_idx) {
                    let frames = buf.frames();
                    if frames > 0 {
                        if looped {
                            let f = pos.rem_euclid(frames as f64) as usize;
                            buf.write_sample(f, 0, 1.0, 0.0, x);
                        } else if pos >= 0.0 && (pos as usize) < frames {
                            buf.write_sample(pos as usize, 0, 1.0, 0.0, x);
                        }
                    }
                }
                x
            }
            UgenOp::BufFrames { bufnum } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                buffers.get(b_idx).map_or(0.0, |b| b.frames() as f64)
            }
            UgenOp::BufRateScale { bufnum } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                buffers.get(b_idx).map_or(1.0, |b| b.sample_rate / sr)
            }
            UgenOp::BufDur { bufnum } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                buffers.get(b_idx).map_or(0.0, ScBuffer::duration_secs)
            }
            UgenOp::BufSampleRate { bufnum } => {
                let b_idx = self.values[*bufnum].max(0.0) as usize;
                buffers.get(b_idx).map_or(sr, |b| b.sample_rate)
            }
            UgenOp::LocalIn { channel, default } => {
                let ch = *channel % MAX_LOCAL_CHANNELS;
                if !self.scalar_initialized {
                    *default
                } else if self.graph.nodes[idx].rate == Rate::Control {
                    self.local_kr_prev[ch]
                } else {
                    self.local_prev[ch]
                }
            }
            UgenOp::LocalOut { channel, input } => {
                let ch = *channel % MAX_LOCAL_CHANNELS;
                if self.graph.nodes[idx].rate == Rate::Control {
                    self.local_kr_next[ch] = sanitize_value(self.values[*input]);
                } else {
                    self.local_next[ch] = sanitize(self.values[*input]);
                }
                0.0
            }
            UgenOp::In {
                bus,
                channel,
                is_control,
            } => {
                let b_idx = finite_or(self.values[*bus], 0.0).max(0.0) as usize;
                if *is_control {
                    buses.read_control(b_idx.saturating_add(*channel))
                } else {
                    buses.read_audio(b_idx, *channel)
                }
            }
            UgenOp::InBus {
                bus,
                channel,
                is_control,
            } => {
                if *is_control {
                    buses.read_control(bus.saturating_add(*channel))
                } else {
                    buses.read_audio(*bus, *channel)
                }
            }
            UgenOp::InFeedback { bus, channel } => {
                let b_idx = finite_or(self.values[*bus], 0.0).max(0.0) as usize;
                buses.read_audio_feedback(b_idx, *channel)
            }
            UgenOp::OutBus {
                bus,
                channel,
                input,
                mode,
                xfade,
                is_control,
            } => {
                let b_idx = finite_or(self.values[*bus], 0.0).max(0.0) as usize;
                let sig = self.values[*input];
                let xf = xfade.map(|id| self.values[id]).unwrap_or(0.5);
                if *is_control {
                    buses.write_control(b_idx.saturating_add(*channel), sig, *mode, xf);
                } else {
                    buses.write_audio(b_idx, *channel, sig * voice_gain, *mode, xf);
                    *wrote_audio_bus = true;
                }
                sig
            }
            UgenOp::FilterInput { channel } => filter_in[*channel & 1],
        };

        self.values[idx] = sanitize_value(out);
    }
}
