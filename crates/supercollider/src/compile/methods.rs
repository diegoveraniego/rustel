use super::*;

impl ProgramCompiler {
    pub(super) fn eval_top_method_value(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Arg],
        orig: &Expr,
    ) -> Result<TopVal, Diagnostic> {
        // Class constructors: `Bus.audio`, `Bus.control`, `Group.head`, `Synth.new`, `Buffer.read`, `Scale.minor`, `Tuning.just`, `NetAddr.new`, `MIDIOut.new`.
        if let Some(class) = ident_name(receiver) {
            match (class, method) {
                ("Dictionary" | "IdentityDictionary" | "Event", "new") => {
                    return Ok(TopVal::Event(HashMap::new()));
                }
                ("Dictionary" | "IdentityDictionary" | "Event", "newFrom") => {
                    let mut map = HashMap::new();
                    if let Some(a0) = args.first()
                        && let TopVal::Array(items) = self.eval_top_value(&a0.value)?
                    {
                        for pair in items.as_chunks::<2>().0 {
                            if let Some(k) = pair[0].as_str_or_sym() {
                                map.insert(k.to_owned(), pair[1].clone());
                            }
                        }
                    }
                    return Ok(TopVal::Event(map));
                }
                ("Set" | "IdentitySet", "newFrom") => {
                    let mut out = Vec::new();
                    if let Some(a0) = args.first()
                        && let TopVal::Array(items) = self.eval_top_value(&a0.value)?
                    {
                        for item in items {
                            if !out.iter().any(|existing| top_val_eq(existing, &item)) {
                                out.push(item);
                            }
                        }
                    }
                    return Ok(TopVal::Array(out));
                }
                ("List" | "Array" | "Order", "newFrom") => {
                    if let Some(a0) = args.first()
                        && let TopVal::Array(items) = self.eval_top_value(&a0.value)?
                    {
                        return Ok(TopVal::Array(items));
                    }
                    return Ok(TopVal::Array(Vec::new()));
                }
                ("List" | "Array" | "Set" | "IdentitySet" | "Order", "new") => {
                    return Ok(TopVal::Array(Vec::new()));
                }
                ("ProxySpace", "push" | "new") => {
                    self.jit.proxy_space_active = true;
                    return Ok(TopVal::Nil);
                }
                ("Bus", "audio") => {
                    let ch = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(2.0) as usize;
                    return Ok(TopVal::Bus(self.server.alloc_audio_bus(ch)));
                }
                ("Bus", "control") => {
                    let ch = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0) as usize;
                    return Ok(TopVal::Bus(self.server.alloc_control_bus(ch)));
                }
                ("Group", "new" | "head" | "tail" | "before" | "after") => {
                    let action = match method {
                        "head" => AddAction::AddToHead,
                        "tail" => AddAction::AddToTail,
                        "before" => AddAction::AddBefore,
                        "after" => AddAction::AddAfter,
                        _ => args
                            .get(1)
                            .and_then(|a| match &a.value.kind {
                                ExprKind::Symbol(s) => Some(AddAction::from_symbol(s)),
                                _ => None,
                            })
                            .unwrap_or(AddAction::AddToHead),
                    };
                    let target_id = args.first().and_then(|a| self.extract_node_id(&a.value));
                    return Ok(TopVal::Group(self.server.create_group(target_id, action)));
                }
                ("Synth", "new" | "head" | "tail" | "before" | "after") => {
                    let (action, target_first) = match method {
                        "head" => (AddAction::AddToHead, true),
                        "tail" => (AddAction::AddToTail, true),
                        "before" => (AddAction::AddBefore, true),
                        "after" => (AddAction::AddAfter, true),
                        _ => (AddAction::AddToHead, false),
                    };
                    return self.eval_synth_ctor(args, action, target_first, orig.span);
                }
                ("Buffer", "read" | "readChannel") => {
                    let path = args
                        .get(1)
                        .and_then(|a| self.eval_sym_or_str(&a.value))
                        .unwrap_or_else(|| "bd".to_owned());
                    let start_frame = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 2_000_000.0) as usize;
                    let num_frames = args
                        .get(3)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .map(|n| n.clamp(1.0, 2_000_000.0) as usize);
                    let id = self.server.alloc_buffer(|bufnum| BufferRequest::Read {
                        bufnum,
                        path,
                        start_frame,
                        num_frames,
                    });
                    return Ok(TopVal::Buffer(id));
                }
                ("Buffer", "alloc") => {
                    let frames = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(4096.0)
                        .clamp(16.0, 480_000.0) as usize;
                    let channels = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0)
                        .clamp(1.0, 2.0) as usize;
                    let id = self.server.alloc_buffer(|bufnum| BufferRequest::Alloc {
                        bufnum,
                        frames,
                        channels,
                    });
                    return Ok(TopVal::Buffer(id));
                }
                ("Buffer", "loadCollection") => {
                    let samples: Vec<f32> = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .map(|v| match v {
                            TopVal::Array(items) => items
                                .iter()
                                .filter_map(TopVal::as_num)
                                .map(|x| x as f32)
                                .collect(),
                            _ => Vec::new(),
                        })
                        .unwrap_or_default();
                    let channels = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0)
                        .clamp(1.0, 2.0) as usize;
                    let id = self
                        .server
                        .alloc_buffer(|bufnum| BufferRequest::Collection {
                            bufnum,
                            channels,
                            samples,
                        });
                    return Ok(TopVal::Buffer(id));
                }
                ("Buffer", "sine1" | "sine2" | "sine3") => {
                    let amps: Vec<f64> = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .map(|v| match v {
                            TopVal::Array(items) => {
                                items.iter().filter_map(TopVal::as_num).collect()
                            }
                            _ => vec![1.0],
                        })
                        .unwrap_or_else(|| vec![1.0]);
                    let id = self.server.alloc_buffer(|bufnum| BufferRequest::SineTable {
                        bufnum,
                        frames: 2048,
                        amps,
                    });
                    return Ok(TopVal::Buffer(id));
                }
                ("Buffer", "cheby") => {
                    let amps: Vec<f64> = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .map(|v| match v {
                            TopVal::Array(items) => {
                                items.iter().filter_map(TopVal::as_num).collect()
                            }
                            _ => vec![1.0],
                        })
                        .unwrap_or_else(|| vec![1.0]);
                    let id = self
                        .server
                        .alloc_buffer(|bufnum| BufferRequest::ChebyTable {
                            bufnum,
                            frames: 2048,
                            amps,
                        });
                    return Ok(TopVal::Buffer(id));
                }
                ("Buffer", "allocConsecutive") => {
                    let count = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(4.0)
                        .clamp(1.0, 16.0) as usize;
                    let frames = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(2048.0)
                        .clamp(16.0, 65_536.0) as usize;
                    let channels = args
                        .get(3)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0)
                        .clamp(1.0, 2.0) as usize;
                    let mut bufs = Vec::with_capacity(count);
                    for _ in 0..count {
                        let id = self.server.alloc_buffer(|bufnum| BufferRequest::Alloc {
                            bufnum,
                            frames,
                            channels,
                        });
                        bufs.push(TopVal::Buffer(id));
                    }
                    return Ok(TopVal::Array(bufs));
                }
                ("Scale", "new") => return self.eval_scale_new(args),
                ("Scale", scale_name) => return Ok(TopVal::Scale(ScScale::from_name(scale_name))),
                ("Tuning", "new") => return self.eval_tuning_new(args),
                ("Tuning", "et") => {
                    let n = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(12.0)
                        .round()
                        .clamp(1.0, 120.0) as usize;
                    return Ok(TopVal::Tuning(ScTuning::et(n)));
                }
                ("Tuning", tuning_name) => {
                    return Ok(TopVal::Tuning(ScTuning::from_name(tuning_name)));
                }
                ("NetAddr", "new") => return self.eval_top_call(receiver, args, orig.span),
                ("MIDIOut", "new" | "newByName") => {
                    return self.eval_top_call(receiver, args, orig.span);
                }
                ("Routine", "new") | ("Task", "new") => {
                    return self.eval_top_call(receiver, args, orig.span);
                }
                ("Array", "fill") => {
                    let n = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let mut out = Vec::with_capacity(n);
                    let mut weight = 1usize;
                    for i in 0..n {
                        self.bump_step(orig.span)?;
                        if let Some(fn_arg) = args.get(1) {
                            let val = self.eval_collection_callback(
                                &fn_arg.value,
                                TopVal::Num(i as f64),
                                i,
                            )?;
                            weight = weight.saturating_add(top_val_weight(&val));
                            if weight > MAX_EVAL_VALUES {
                                return Err(Diagnostic {
                                    message: "supercollider: expression value limit exceeded"
                                        .to_owned(),
                                    offset: Some(orig.span.start),
                                });
                            }
                            out.push(val);
                        }
                    }
                    return Ok(TopVal::Array(out));
                }
                ("Array", "series") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0);
                    let step = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let out = (0..size)
                        .map(|i| TopVal::Num(start + step * i as f64))
                        .collect();
                    return Ok(TopVal::Array(out));
                }
                ("Array", "fib") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let mut x = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0);
                    let mut y = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let mut out = Vec::with_capacity(size);
                    for _ in 0..size {
                        out.push(TopVal::Num(y));
                        let next = x + y;
                        x = y;
                        y = next;
                    }
                    return Ok(TopVal::Array(out));
                }
                ("Array", "geom") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let grow = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(2.0);
                    let out = (0..size)
                        .map(|i| TopVal::Num(start * libm::pow(grow, i as f64)))
                        .collect();
                    return Ok(TopVal::Array(out));
                }
                ("Array", "rand" | "exprand") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let lo = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(if method == "exprand" { 0.01 } else { 0.0 });
                    let hi = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let mut out = Vec::with_capacity(size);
                    for _ in 0..size {
                        let v = if method == "exprand" {
                            self.rng.exprange(lo, hi)
                        } else {
                            self.rng.range(lo, hi)
                        };
                        out.push(TopVal::Num(v));
                    }
                    return Ok(TopVal::Array(out));
                }
                ("Array", "interpolation") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let start = args
                        .get(1)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0);
                    let end = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    let out = (0..size)
                        .map(|i| {
                            let t = if size <= 1 {
                                0.0
                            } else {
                                i as f64 / (size - 1) as f64
                            };
                            TopVal::Num(start + (end - start) * t)
                        })
                        .collect();
                    return Ok(TopVal::Array(out));
                }
                ("Array", "iota") => {
                    let size = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(0.0)
                        .clamp(0.0, 256.0) as usize;
                    let out = (1..=size).map(|i| TopVal::Num(i as f64)).collect();
                    return Ok(TopVal::Array(out));
                }
                _ => {}
            }
        }

        let recv = self.eval_top_value(receiver)?;
        match method {
            "postln" | "post" | "postcs" => {
                self.post(recv.format_post());
                return Ok(recv);
            }
            "postf" => {
                if let Some(fmt) = recv.as_str_or_sym() {
                    let formatted = self.format_postf(fmt, args)?;
                    self.post(formatted);
                }
                return Ok(recv);
            }
            "if" => {
                let branch = if recv.as_bool() {
                    args.first()
                } else {
                    args.get(1)
                };
                return match branch {
                    Some(b) => self.eval_block_or_value(&b.value),
                    None => Ok(TopVal::Nil),
                };
            }
            _ => {}
        }
        match (recv, method) {
            (TopVal::Num(n), "dbamp") => Ok(TopVal::Num(crate::units::db_amp(n))),
            (TopVal::Num(n), "ampdb") => Ok(TopVal::Num(crate::units::amp_db(n))),
            (TopVal::Num(n), "midicps") => Ok(TopVal::Num(crate::units::midi_cps(n))),
            (TopVal::Num(n), "cpsmidi") => Ok(TopVal::Num(crate::units::cps_midi(n))),
            (TopVal::Num(n), "midiratio") => Ok(TopVal::Num(crate::units::midi_ratio(n))),
            (TopVal::Num(n), "ratiomidi") => Ok(TopVal::Num(crate::units::ratio_midi(n))),
            (TopVal::Num(n), "cpsoct") => Ok(TopVal::Num(crate::units::cps_oct(n))),
            (TopVal::Num(n), "octcps") => Ok(TopVal::Num(crate::units::oct_cps(n))),
            (TopVal::Num(n), "squared") => Ok(TopVal::Num(n * n)),
            (TopVal::Num(n), "cubed") => Ok(TopVal::Num(n * n * n)),
            (TopVal::Num(n), "sqrt") => Ok(TopVal::Num(n.max(0.0).sqrt())),
            (TopVal::Num(n), "abs") => Ok(TopVal::Num(n.abs())),
            (TopVal::Num(n), "neg") => Ok(TopVal::Num(-n)),
            (TopVal::Num(n), "sign") => Ok(TopVal::Num(if n > 0.0 {
                1.0
            } else if n < 0.0 {
                -1.0
            } else {
                0.0
            })),
            (TopVal::Num(n), "floor") => Ok(TopVal::Num(n.floor())),
            (TopVal::Num(n), "ceil") => Ok(TopVal::Num(n.ceil())),
            (TopVal::Num(n), "frac") => Ok(TopVal::Num(n - n.floor())),
            (TopVal::Num(n), "asFloat") => Ok(TopVal::Num(n)),
            (TopVal::Num(n), "asInteger") => Ok(TopVal::Num(n.trunc())),
            (TopVal::Num(n), "degrad") => Ok(TopVal::Num(n * std::f64::consts::PI / 180.0)),
            (TopVal::Num(n), "raddeg") => Ok(TopVal::Num(n * 180.0 / std::f64::consts::PI)),
            (TopVal::Num(n), "scurve") => {
                let t = n.clamp(0.0, 1.0);
                Ok(TopVal::Num(t * t * (3.0 - 2.0 * t)))
            }
            (TopVal::Num(n), "ramp") => Ok(TopVal::Num(n.clamp(0.0, 1.0))),
            (TopVal::Num(n), "isPositive") => Ok(TopVal::Bool(n >= 0.0)),
            (TopVal::Num(n), "isStrictlyPositive") => Ok(TopVal::Bool(n > 0.0)),
            (TopVal::Num(n), "isNegative") => Ok(TopVal::Bool(n < 0.0)),
            (TopVal::Num(n), "asBoolean") => Ok(TopVal::Bool(n != 0.0)),
            (TopVal::Num(n), "asString") => Ok(TopVal::Str(TopVal::Num(n).format_post())),
            (TopVal::Bool(b), "asInteger") => Ok(TopVal::Num(if b { 1.0 } else { 0.0 })),
            (TopVal::Bool(b), "not") => Ok(TopVal::Bool(!b)),
            (TopVal::Bool(b), "asString") => {
                Ok(TopVal::Str(if b { "true" } else { "false" }.to_owned()))
            }
            (TopVal::Num(n), "nextPowerOfTwo") => {
                let capped = if n.is_finite() {
                    n.clamp(1.0, (1u64 << 52) as f64).ceil() as u64
                } else {
                    1
                };
                let k = capped.next_power_of_two();
                Ok(TopVal::Num(k as f64))
            }
            (TopVal::Num(n), "factorial") => {
                let k = n.round().clamp(0.0, 20.0) as u64;
                let f: u64 = (1..=k).product();
                Ok(TopVal::Num(f as f64))
            }
            (TopVal::Num(n), "nthPrime") => {
                let target = n.round().clamp(0.0, 2000.0) as usize;
                let mut count = 0usize;
                let mut cand = 2u64;
                let ans = loop {
                    let mut is_p = true;
                    let mut d = 2u64;
                    while d * d <= cand {
                        if cand.is_multiple_of(d) {
                            is_p = false;
                            break;
                        }
                        d += 1;
                    }
                    if is_p {
                        if count == target {
                            break cand;
                        }
                        count += 1;
                    }
                    cand += 1;
                };
                Ok(TopVal::Num(ans as f64))
            }
            (TopVal::Num(n), "trunc") => {
                let q = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let out = if q.abs() > 1e-12 {
                    (n / q).trunc() * q
                } else {
                    n.trunc()
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "mod") => {
                let b = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(TopVal::Num(if b.abs() > 1e-12 {
                    n.rem_euclid(b)
                } else {
                    0.0
                }))
            }
            (TopVal::Num(n), "excess") => {
                let b = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0)
                    .abs();
                let clamped = if b.is_nan() { n } else { n.max(-b).min(b) };
                Ok(TopVal::Num(n - clamped))
            }
            (TopVal::Num(n), "hypot") => {
                let b = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                Ok(TopVal::Num(libm::hypot(n, b)))
            }
            (TopVal::Num(n), "atan2") => {
                let b = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(TopVal::Num(libm::atan2(n, b)))
            }
            (TopVal::Num(n), "bilin") => {
                let mut g = |i: usize, def: f64| -> f64 {
                    args.get(i)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(def)
                };
                let (in_c, in_lo, in_hi) = (g(0, 0.0), g(1, -1.0), g(2, 1.0));
                let (out_c, out_lo, out_hi) = (g(3, 0.0), g(4, -1.0), g(5, 1.0));
                let out = if n >= in_c {
                    let span = (in_hi - in_c).max(1e-12);
                    out_c + ((n - in_c) / span).clamp(0.0, 1.0) * (out_hi - out_c)
                } else {
                    let span = (in_c - in_lo).max(1e-12);
                    out_lo + ((n - in_lo) / span).clamp(0.0, 1.0) * (out_c - out_lo)
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "lincurve") => {
                let mut g = |i: usize, def: f64| -> f64 {
                    args.get(i)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(def)
                };
                let (in_lo, in_hi, out_lo, out_hi, curve) =
                    (g(0, 0.0), g(1, 1.0), g(2, 0.0), g(3, 1.0), g(4, -4.0));
                let t = ((n - in_lo) / (in_hi - in_lo)).clamp(0.0, 1.0);
                let out = if curve.abs() < 1e-4 {
                    out_lo + t * (out_hi - out_lo)
                } else {
                    let grow = libm::exp(curve);
                    let a = (out_hi - out_lo) / (1.0 - grow);
                    let b = out_lo + a;
                    b - a * libm::pow(grow, t)
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "curvelin") => {
                let mut g = |i: usize, def: f64| -> f64 {
                    args.get(i)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(def)
                };
                let (in_lo, in_hi, out_lo, out_hi, curve) =
                    (g(0, 0.0), g(1, 1.0), g(2, 0.0), g(3, 1.0), g(4, -4.0));
                let out = if curve.abs() < 1e-4 {
                    let t = ((n - in_lo) / (in_hi - in_lo)).clamp(0.0, 1.0);
                    out_lo + t * (out_hi - out_lo)
                } else {
                    let grow = libm::exp(curve);
                    let a = (in_hi - in_lo) / (1.0 - grow);
                    let b = in_lo + a;
                    let ratio = ((b - n) / a).max(1e-12);
                    let t = (libm::log(ratio) / curve).clamp(0.0, 1.0);
                    out_lo + t * (out_hi - out_lo)
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "degreeToKey") => {
                let scale: Vec<f64> = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Array(xs) => xs.iter().filter_map(TopVal::as_num).collect(),
                        TopVal::Scale(sc) => sc.degrees,
                        _ => vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0],
                    })
                    .unwrap_or_else(|| vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0]);
                let spo = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(12.0);
                if scale.is_empty() {
                    return Ok(TopVal::Num(n));
                }
                let len = scale.len();
                let deg = n.floor();
                let frac = n - deg;
                let oct = (deg / len as f64).floor();
                let idx = (deg.clamp(-9e15, 9e15) as isize).rem_euclid(len as isize) as usize;
                let base = scale[idx] + oct * spo;
                let next = if idx + 1 < len {
                    scale[idx + 1] + oct * spo
                } else {
                    scale[0] + (oct + 1.0) * spo
                };
                Ok(TopVal::Num(base + frac * (next - base)))
            }
            (TopVal::Num(n), "keyToDegree") => {
                let scale: Vec<f64> = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Array(xs) => xs.iter().filter_map(TopVal::as_num).collect(),
                        TopVal::Scale(sc) => sc.degrees,
                        _ => vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0],
                    })
                    .unwrap_or_else(|| vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0]);
                let spo = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(12.0)
                    .max(1.0);
                let oct = (n / spo).floor();
                let rem = n - oct * spo;
                let mut deg = 0.0;
                for (i, &s) in scale.iter().enumerate() {
                    if rem >= s {
                        deg = i as f64;
                    }
                }
                Ok(TopVal::Num(oct * scale.len() as f64 + deg))
            }
            (TopVal::Num(n), "reciprocal") => {
                Ok(TopVal::Num(if n.abs() > 1e-12 { 1.0 / n } else { 0.0 }))
            }
            (TopVal::Num(n), "sin") => Ok(TopVal::Num(libm::sin(n))),
            (TopVal::Num(n), "cos") => Ok(TopVal::Num(libm::cos(n))),
            (TopVal::Num(n), "tan") => Ok(TopVal::Num(libm::tan(n))),
            (TopVal::Num(n), "tanh") => Ok(TopVal::Num(libm::tanh(n))),
            (TopVal::Num(n), "exp") => Ok(TopVal::Num(libm::exp(n))),
            (TopVal::Num(n), "log") => Ok(TopVal::Num(libm::log(n.max(1e-12)))),
            (TopVal::Num(n), "log2") => Ok(TopVal::Num(libm::log2(n.max(1e-12)))),
            (TopVal::Num(n), "log10") => Ok(TopVal::Num(libm::log10(n.max(1e-12)))),
            (TopVal::Num(n), "round") => {
                let step = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let out = if step.abs() > 1e-12 {
                    (n / step).round() * step
                } else {
                    n.round()
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "rand") => Ok(TopVal::Num(self.rng.unit() * n)),
            (TopVal::Num(n), "rand2") => Ok(TopVal::Num(self.rng.range(-n, n))),
            (TopVal::Num(n), "bilinrand") => {
                Ok(TopVal::Num((self.rng.unit() - self.rng.unit()) * n))
            }
            (TopVal::Num(n), "clip") => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let (a, b) = (lo.min(hi), lo.max(hi));
                let out = if a.is_nan() || b.is_nan() {
                    n
                } else {
                    n.max(a).min(b)
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(n), "wrap") => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let (a, b) = (lo.min(hi), lo.max(hi));
                let range = b - a;
                Ok(TopVal::Num(if range > 1e-12 {
                    a + (n - a).rem_euclid(range)
                } else {
                    a
                }))
            }
            (TopVal::Num(n), "fold") => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let (a, b) = (lo.min(hi), lo.max(hi));
                let range = b - a;
                Ok(TopVal::Num(if range > 1e-12 {
                    let p = (n - a).rem_euclid(2.0 * range);
                    if p <= range { a + p } else { b - (p - range) }
                } else {
                    a
                }))
            }
            (TopVal::Num(n), "linlin" | "linexp" | "explin" | "expexp") => {
                let src_exp = method == "explin" || method == "expexp";
                let dst_exp = method == "linexp" || method == "expexp";
                let sl = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(if src_exp { 0.01 } else { 0.0 });
                let sh = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let dl = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(if dst_exp { 1.0 } else { 0.0 });
                let dh = args
                    .get(3)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(if dst_exp { 2.0 } else { 1.0 });
                let norm = if src_exp && sl > 0.0 && sh > 0.0 && n > 0.0 {
                    let d = libm::log(sh / sl);
                    if d.abs() > 1e-12 {
                        (libm::log(n / sl) / d).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                } else {
                    let span = sh - sl;
                    if span.abs() > 1e-12 {
                        ((n - sl) / span).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                };
                let out = if dst_exp && dl > 0.0 && dh > 0.0 {
                    dl * libm::pow(dh / dl, norm)
                } else {
                    dl + norm * (dh - dl)
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(lo), "rrand") => {
                let hi = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(TopVal::Num(self.rng.range(lo, hi)))
            }
            (TopVal::Num(lo), "exprand") => {
                let hi = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(TopVal::Num(self.rng.exprange(lo, hi)))
            }
            (TopVal::Num(p), "coin") => Ok(TopVal::Bool(self.rng.unit() < p)),
            (TopVal::Num(n), "dup") => {
                let count = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(2.0)
                    .clamp(1.0, 64.0) as usize;
                Ok(TopVal::Array(vec![TopVal::Num(n); count]))
            }
            (TopVal::Num(n), "isPrime") => {
                let k = n.round() as i64;
                let prime = if k < 2 {
                    false
                } else if k == 2 || k == 3 {
                    true
                } else if k % 2 == 0 || k % 3 == 0 {
                    false
                } else {
                    let mut d = 5i64;
                    let mut ok = true;
                    while d * d <= k {
                        if k % d == 0 || k % (d + 2) == 0 {
                            ok = false;
                            break;
                        }
                        d += 6;
                    }
                    ok
                };
                Ok(TopVal::Bool(prime))
            }
            (TopVal::Num(a), "gcd" | "lcm" | "div") => {
                let b = args
                    .first()
                    .and_then(|x| self.eval_top_value(&x.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let int_arg = |v: f64| -> i64 {
                    if v.is_finite() {
                        v.round()
                            .clamp(-9_007_199_254_740_992.0, 9_007_199_254_740_992.0)
                            as i64
                    } else {
                        0
                    }
                };
                let (ia, ib) = (int_arg(a), int_arg(b));
                let gcd_u = |mut x: u64, mut y: u64| -> u64 {
                    while y != 0 {
                        let t = x % y;
                        x = y;
                        y = t;
                    }
                    x.max(1)
                };
                let out = match method {
                    "gcd" => gcd_u(ia.unsigned_abs(), ib.unsigned_abs()) as f64,
                    "lcm" => {
                        let ua = ia.unsigned_abs();
                        let ub = ib.unsigned_abs();
                        let g = gcd_u(ua, ub);
                        (ua / g).saturating_mul(ub) as f64
                    }
                    _ => ia.checked_div_euclid(ib).unwrap_or(0) as f64,
                };
                Ok(TopVal::Num(out))
            }
            (TopVal::Num(a), "min" | "max") => {
                let b = args
                    .first()
                    .and_then(|x| self.eval_top_value(&x.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                Ok(TopVal::Num(if method == "min" {
                    a.min(b)
                } else {
                    a.max(b)
                }))
            }
            (TopVal::Bool(a), "and" | "or") => {
                let rhs = if let Some(arg) = args.first() {
                    if method == "and" && !a {
                        false
                    } else if method == "or" && a {
                        true
                    } else {
                        self.eval_block_or_value(&arg.value)?.as_bool()
                    }
                } else {
                    false
                };
                Ok(TopVal::Bool(if method == "and" {
                    a && rhs
                } else {
                    a || rhs
                }))
            }
            (TopVal::Bus(b), "index") => Ok(TopVal::Num(b.index as f64)),
            (TopVal::Buffer(id), "bufnum") => Ok(TopVal::Num(id as f64)),
            (TopVal::Buffer(id), "sine1" | "sine2" | "sine3" | "cheby" | "zero") => {
                let frames = self.server.buffer_frames(id);
                if method == "zero" {
                    self.server.replace_buffer(
                        id,
                        BufferRequest::Alloc {
                            bufnum: id,
                            frames,
                            channels: 1,
                        },
                    );
                } else {
                    let amps: Vec<f64> = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .map(|v| match v {
                            TopVal::Array(items) => {
                                items.iter().filter_map(TopVal::as_num).collect()
                            }
                            _ => vec![1.0],
                        })
                        .unwrap_or_else(|| vec![1.0]);
                    let req = if method == "cheby" {
                        BufferRequest::ChebyTable {
                            bufnum: id,
                            frames,
                            amps,
                        }
                    } else {
                        BufferRequest::SineTable {
                            bufnum: id,
                            frames,
                            amps,
                        }
                    };
                    self.server.replace_buffer(id, req);
                }
                Ok(TopVal::Buffer(id))
            }
            (TopVal::Scale(mut sc), "tuning_") => {
                if let Some(arg) = args.first() {
                    match self.eval_top_value(&arg.value)? {
                        TopVal::Tuning(t) => sc.tuning = t,
                        TopVal::Sym(name) | TopVal::Str(name) => {
                            sc.tuning = ScTuning::from_name(&name);
                        }
                        _ => {}
                    }
                }
                Ok(TopVal::Scale(sc))
            }
            (TopVal::Scale(sc), "tuning") => Ok(TopVal::Tuning(sc.tuning)),
            (TopVal::Scale(sc), "pitchesPerOctave") => Ok(TopVal::Num(sc.pitches_per_octave)),
            (TopVal::Scale(sc), "semitones") => Ok(TopVal::Array(
                sc.degrees
                    .iter()
                    .map(|d| TopVal::Num(sc.tuning.step_to_semitone(*d)))
                    .collect(),
            )),
            (TopVal::Scale(sc), "ratios") => Ok(TopVal::Array(
                sc.degrees
                    .iter()
                    .map(|d| TopVal::Num(libm::pow(2.0, sc.tuning.step_to_semitone(*d) / 12.0)))
                    .collect(),
            )),
            (TopVal::Scale(sc), "degreeToFreq") => {
                let d = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let root_freq = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(261.625_565_300_598_6);
                let octave = args
                    .get(2)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let oct_ratio = libm::pow(sc.tuning.octave_ratio.max(1.01), octave);
                Ok(TopVal::Num(root_freq * oct_ratio * sc.degree_to_ratio(d)))
            }
            (TopVal::Tuning(t), "semitones") => Ok(TopVal::Array(
                t.semitones.into_iter().map(TopVal::Num).collect(),
            )),
            (TopVal::Tuning(t), "ratios") => Ok(TopVal::Array(
                t.semitones
                    .into_iter()
                    .map(|s| TopVal::Num(libm::pow(2.0, s / 12.0)))
                    .collect(),
            )),
            (TopVal::Tuning(t), "size") => Ok(TopVal::Num(t.semitones.len() as f64)),
            (TopVal::Tuning(t), "octaveRatio") => Ok(TopVal::Num(t.octave_ratio)),
            (TopVal::Tuning(t), "at" | "wrapAt") if !t.semitones.is_empty() => {
                let raw = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .floor() as isize;
                let idx = raw.rem_euclid(t.semitones.len() as isize) as usize;
                Ok(TopVal::Num(t.semitones[idx]))
            }
            (TopVal::Scale(sc), "degrees") => Ok(TopVal::Array(
                sc.degrees.into_iter().map(TopVal::Num).collect(),
            )),
            (TopVal::Scale(sc), "degreeToRatio") => {
                let d = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                Ok(TopVal::Num(sc.degree_to_ratio(d)))
            }
            // Full sclang SequenceableCollection methods!
            (TopVal::Array(items), "size") => Ok(TopVal::Num(items.len() as f64)),
            (TopVal::Array(items), "sum") => {
                Ok(TopVal::Num(items.iter().filter_map(TopVal::as_num).sum()))
            }
            (TopVal::Array(items), "product") => Ok(TopVal::Num(
                items.iter().filter_map(TopVal::as_num).product(),
            )),
            (TopVal::Array(items), "normalize") => {
                let out_lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let out_hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                let nums: Vec<f64> = items.iter().filter_map(TopVal::as_num).collect();
                let lo = nums.iter().copied().fold(f64::INFINITY, f64::min);
                let hi = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let span = (hi - lo).max(1e-9);
                Ok(TopVal::Array(
                    nums.into_iter()
                        .map(|x| TopVal::Num(out_lo + ((x - lo) / span) * (out_hi - out_lo)))
                        .collect(),
                ))
            }
            (TopVal::Array(items), "normalizeSum") => {
                let nums: Vec<f64> = items.iter().filter_map(TopVal::as_num).collect();
                let total: f64 = nums.iter().copied().sum();
                let denom = if total.abs() > 1e-12 { total } else { 1.0 };
                Ok(TopVal::Array(
                    nums.into_iter().map(|x| TopVal::Num(x / denom)).collect(),
                ))
            }
            (TopVal::Array(mut items), "rotate") => {
                if !items.is_empty() {
                    let n = args
                        .first()
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0)
                        .round() as isize;
                    let len = items.len() as isize;
                    let k = n.rem_euclid(len) as usize;
                    items.rotate_right(k);
                }
                Ok(TopVal::Array(items))
            }
            (TopVal::Array(items), "flatten" | "flat") => {
                let mut out = Vec::new();
                fn push_flat(val: TopVal, out: &mut Vec<TopVal>) {
                    match val {
                        TopVal::Array(sub) => {
                            for s in sub {
                                push_flat(s, out);
                            }
                        }
                        other => out.push(other),
                    }
                }
                for it in items {
                    push_flat(it, &mut out);
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "mirror1") => {
                let w = items
                    .iter()
                    .fold(1usize, |a, it| a.saturating_add(top_val_weight(it)));
                Self::ensure_weight(w, 2, orig.span)?;
                let mut out = items.clone();
                if items.len() > 2 {
                    out.extend(items[1..items.len() - 1].iter().rev().cloned());
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "mirror2") => {
                let w = items
                    .iter()
                    .fold(1usize, |a, it| a.saturating_add(top_val_weight(it)));
                Self::ensure_weight(w, 2, orig.span)?;
                let mut out = items.clone();
                out.extend(items.iter().rev().cloned());
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "first") => Ok(items.first().cloned().unwrap_or(TopVal::Nil)),
            (TopVal::Array(items), "last") => Ok(items.last().cloned().unwrap_or(TopVal::Nil)),
            (TopVal::Array(items), "minItem") => Ok(TopVal::Num(
                items
                    .iter()
                    .filter_map(TopVal::as_num)
                    .fold(f64::INFINITY, f64::min),
            )),
            (TopVal::Array(items), "maxItem") => Ok(TopVal::Num(
                items
                    .iter()
                    .filter_map(TopVal::as_num)
                    .fold(f64::NEG_INFINITY, f64::max),
            )),
            (TopVal::Array(items), "minIndex") => {
                let mut best_i = 0usize;
                let mut best_v = f64::INFINITY;
                for (i, it) in items.iter().enumerate() {
                    if let Some(v) = it.as_num()
                        && v < best_v
                    {
                        best_v = v;
                        best_i = i;
                    }
                }
                Ok(TopVal::Num(best_i as f64))
            }
            (TopVal::Array(items), "maxIndex") => {
                let mut best_i = 0usize;
                let mut best_v = f64::NEG_INFINITY;
                for (i, it) in items.iter().enumerate() {
                    if let Some(v) = it.as_num()
                        && v > best_v
                    {
                        best_v = v;
                        best_i = i;
                    }
                }
                Ok(TopVal::Num(best_i as f64))
            }
            (TopVal::Array(items), "mean") => {
                let nums: Vec<f64> = items.iter().filter_map(TopVal::as_num).collect();
                let avg = if nums.is_empty() {
                    0.0
                } else {
                    nums.iter().sum::<f64>() / nums.len() as f64
                };
                Ok(TopVal::Num(avg))
            }
            (TopVal::Array(items), "asArray") => Ok(TopVal::Array(items)),
            (TopVal::Array(mut items), "sort") => {
                if let Some(cmp_arg) = args.first()
                    && matches!(cmp_arg.value.kind, ExprKind::Block { .. })
                {
                    // Insertion sort using the user's 2-arg comparator `{ |a, b| ... }` (bounded).
                    let limit = items.len().min(256);
                    for i in 1..limit {
                        let mut j = i;
                        while j > 0 {
                            let less = self
                                .eval_inject_callback(
                                    &cmp_arg.value,
                                    items[j].clone(),
                                    items[j - 1].clone(),
                                )
                                .map(|v| v.as_bool())
                                .unwrap_or(false);
                            if less {
                                items.swap(j, j - 1);
                                j -= 1;
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    items.sort_by(|a, b| {
                        a.as_num()
                            .unwrap_or(0.0)
                            .partial_cmp(&b.as_num().unwrap_or(0.0))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                }
                Ok(TopVal::Array(items))
            }
            (TopVal::Array(items), "keep") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(items.len() as f64)
                    .round() as isize;
                let out = if n >= 0 {
                    items.into_iter().take(n as usize).collect()
                } else {
                    let skip = items.len().saturating_sub(n.unsigned_abs());
                    items.into_iter().skip(skip).collect()
                };
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "drop") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .round() as isize;
                let out = if n >= 0 {
                    items.into_iter().skip(n as usize).collect()
                } else {
                    let keep = items.len().saturating_sub(n.unsigned_abs());
                    items.into_iter().take(keep).collect()
                };
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(mut items), "add") => {
                if let Some(a) = args.first() {
                    items.push(self.eval_top_value(&a.value)?);
                }
                Ok(TopVal::Array(items))
            }
            (TopVal::Array(items), "isEmpty") => Ok(TopVal::Bool(items.is_empty())),
            (TopVal::Array(items), "notEmpty") => Ok(TopVal::Bool(!items.is_empty())),
            (TopVal::Array(items), "copy") => Ok(TopVal::Array(items)),
            (TopVal::Array(items), "wrapExtend") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(items.len() as f64)
                    .clamp(0.0, 2048.0) as usize;
                let max_w = items.iter().map(top_val_weight).max().unwrap_or(1);
                Self::ensure_weight(max_w, n, orig.span)?;
                let out = if items.is_empty() {
                    Vec::new()
                } else {
                    (0..n).map(|i| items[i % items.len()].clone()).collect()
                };
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "clipExtend") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(items.len() as f64)
                    .clamp(0.0, 2048.0) as usize;
                let max_w = items.iter().map(top_val_weight).max().unwrap_or(1);
                Self::ensure_weight(max_w, n, orig.span)?;
                let out = if items.is_empty() {
                    Vec::new()
                } else {
                    (0..n)
                        .map(|i| items[i.min(items.len() - 1)].clone())
                        .collect()
                };
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "foldExtend") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(items.len() as f64)
                    .clamp(0.0, 2048.0) as usize;
                let max_w = items.iter().map(top_val_weight).max().unwrap_or(1);
                Self::ensure_weight(max_w, n, orig.span)?;
                let out = if items.is_empty() {
                    Vec::new()
                } else if items.len() == 1 {
                    vec![items[0].clone(); n]
                } else {
                    let period = (items.len() - 1) * 2;
                    (0..n)
                        .map(|i| {
                            let r = i % period;
                            let idx = if r < items.len() { r } else { period - r };
                            items[idx].clone()
                        })
                        .collect()
                };
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "indexOf") => {
                if let Some(a0) = args.first() {
                    let needle = self.eval_top_value(&a0.value)?;
                    if let Some(pos) = items.iter().position(|it| top_val_eq(it, &needle)) {
                        return Ok(TopVal::Num(pos as f64));
                    }
                }
                Ok(TopVal::Nil)
            }
            (TopVal::Array(items), "includes") => {
                let found = if let Some(a0) = args.first() {
                    let needle = self.eval_top_value(&a0.value)?;
                    items.iter().any(|it| top_val_eq(it, &needle))
                } else {
                    false
                };
                Ok(TopVal::Bool(found))
            }
            (TopVal::Array(items), "copyRange") => {
                if items.is_empty() {
                    return Ok(TopVal::Array(Vec::new()));
                }
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or((items.len() - 1) as f64)
                    .max(0.0) as usize;
                if lo >= items.len() || hi < lo {
                    Ok(TopVal::Array(Vec::new()))
                } else {
                    let end = hi.min(items.len() - 1);
                    Ok(TopVal::Array(items[lo..=end].to_vec()))
                }
            }
            (TopVal::Array(items), "join") => {
                let sep = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Str(s) | TopVal::Sym(s) => s,
                        TopVal::Num(n) => char::from_u32(n as u32)
                            .map(|c| c.to_string())
                            .unwrap_or_default(),
                        _ => String::new(),
                    })
                    .unwrap_or_default();
                let parts: Vec<String> = items.iter().map(TopVal::format_post).collect();
                Ok(TopVal::Str(parts.join(&sep)))
            }
            (
                TopVal::Array(items),
                "midicps" | "cpsmidi" | "dbamp" | "ampdb" | "midiratio" | "squared" | "reciprocal"
                | "neg" | "abs" | "round" | "floor" | "ceil",
            ) => {
                let out = items
                    .into_iter()
                    .map(|it| {
                        let Some(x) = it.as_num() else {
                            return it;
                        };
                        let y = match method {
                            "midicps" => crate::units::midi_cps(x),
                            "cpsmidi" => crate::units::cps_midi(x),
                            "dbamp" => crate::units::db_amp(x),
                            "ampdb" => crate::units::amp_db(x),
                            "midiratio" => crate::units::midi_ratio(x),
                            "squared" => x * x,
                            "reciprocal" => {
                                if x.abs() > 1e-12 {
                                    1.0 / x
                                } else {
                                    0.0
                                }
                            }
                            "neg" => -x,
                            "abs" => x.abs(),
                            "round" => x.round(),
                            "floor" => x.floor(),
                            "ceil" => x.ceil(),
                            _ => x,
                        };
                        TopVal::Num(y)
                    })
                    .collect();
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(mut items), "reverse") => {
                items.reverse();
                Ok(TopVal::Array(items))
            }
            (TopVal::Array(items), "mirror") => Ok(TopVal::Array(mirror(&items))),
            (TopVal::Array(items), "pyramid") => Ok(TopVal::Array(pyramid(&items))),
            (TopVal::Array(items), "scramble") => {
                Ok(TopVal::Array(scramble(&items, &mut self.pat_rng)))
            }
            (TopVal::Array(items), "clump") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(2.0)
                    .clamp(1.0, 256.0) as usize;
                Ok(TopVal::Array(
                    clump(&items, n).into_iter().map(TopVal::Array).collect(),
                ))
            }
            (TopVal::Array(items), "lace") => {
                let rows: Vec<Vec<TopVal>> = items
                    .into_iter()
                    .map(|v| match v {
                        TopVal::Array(sub) => sub,
                        other => vec![other],
                    })
                    .collect();
                let len = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .map(|n| n.clamp(0.0, MAX_EVAL_VALUES as f64) as usize);
                let out = lace(&rows, len);
                let weight: usize = out
                    .iter()
                    .fold(1usize, |acc, v| acc.saturating_add(top_val_weight(v)));
                if weight > MAX_EVAL_VALUES {
                    return Err(Diagnostic {
                        message: "supercollider: expression value limit exceeded".to_owned(),
                        offset: Some(orig.span.start),
                    });
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "flop") => {
                let rows: Vec<Vec<TopVal>> = items
                    .into_iter()
                    .map(|v| match v {
                        TopVal::Array(sub) => sub,
                        other => vec![other],
                    })
                    .collect();
                let max_len = rows.iter().map(Vec::len).max().unwrap_or(0);
                let max_w = rows.iter().flatten().map(top_val_weight).max().unwrap_or(1);
                Self::ensure_weight(max_w, rows.len().saturating_mul(max_len), orig.span)?;
                Ok(TopVal::Array(
                    flop(&rows).into_iter().map(TopVal::Array).collect(),
                ))
            }
            (TopVal::Array(items), "stutter" | "dup") => {
                let n = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(2.0)
                    .clamp(1.0, 32.0) as usize;
                let base_weight: usize = items
                    .iter()
                    .fold(1usize, |acc, v| acc.saturating_add(top_val_weight(v)));
                if base_weight.saturating_mul(n) > MAX_EVAL_VALUES {
                    return Err(Diagnostic {
                        message: "supercollider: expression value limit exceeded".to_owned(),
                        offset: Some(orig.span.start),
                    });
                }
                let mut out = Vec::with_capacity(items.len().saturating_mul(n));
                if method == "stutter" {
                    for item in items {
                        for _ in 0..n {
                            self.bump_step(orig.span)?;
                            out.push(item.clone());
                        }
                    }
                } else {
                    for _ in 0..n {
                        self.bump_step(orig.span)?;
                        out.push(TopVal::Array(items.clone()));
                    }
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "differentiate") => {
                let nums: Vec<f64> = items.iter().filter_map(TopVal::as_num).collect();
                let mut out = Vec::with_capacity(nums.len());
                let mut prev = 0.0;
                for x in nums {
                    out.push(TopVal::Num(x - prev));
                    prev = x;
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "integrate") => {
                let nums: Vec<f64> = items.iter().filter_map(TopVal::as_num).collect();
                let mut out = Vec::with_capacity(nums.len());
                let mut acc = 0.0;
                for x in nums {
                    acc += x;
                    out.push(TopVal::Num(acc));
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "at" | "wrapAt" | "clipAt" | "foldAt") if !items.is_empty() => {
                let raw = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0) as isize;
                let len = items.len() as isize;
                let idx = match method {
                    "wrapAt" => raw.rem_euclid(len) as usize,
                    "clipAt" => raw.clamp(0, len - 1) as usize,
                    "foldAt" => {
                        if len <= 1 {
                            0
                        } else {
                            let span = (len - 1) * 2;
                            let m = raw.rem_euclid(span);
                            if m < len {
                                m as usize
                            } else {
                                (span - m) as usize
                            }
                        }
                    }
                    _ => {
                        if raw < 0 || raw >= len {
                            return Ok(TopVal::Nil);
                        }
                        raw as usize
                    }
                };
                Ok(items[idx].clone())
            }
            (TopVal::Array(items), "blendAt") if !items.is_empty() => {
                let f = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .clamp(0.0, (items.len() - 1) as f64);
                let i0 = f.floor() as usize;
                let i1 = (i0 + 1).min(items.len() - 1);
                let frac = f - i0 as f64;
                let a = items[i0].as_num().unwrap_or(0.0);
                let b = items[i1].as_num().unwrap_or(a);
                Ok(TopVal::Num(a + (b - a) * frac))
            }
            (TopVal::Array(items), "choose") if !items.is_empty() => {
                let idx = (self.rng.next_u64() as usize) % items.len();
                Ok(items[idx].clone())
            }
            (TopVal::Array(items), "wchoose") if !items.is_empty() => {
                let weights: Vec<f64> = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Array(ws) => ws.iter().filter_map(TopVal::as_num).collect(),
                        _ => Vec::new(),
                    })
                    .unwrap_or_default();
                let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
                if total <= 0.0 {
                    return Ok(items[0].clone());
                }
                let mut target = self.rng.unit() * total;
                for (item, &w) in items.iter().zip(weights.iter()) {
                    target -= w.max(0.0);
                    if target <= 0.0 {
                        return Ok(item.clone());
                    }
                }
                Ok(items.last().cloned().unwrap_or(TopVal::Nil))
            }
            (TopVal::Array(items), "collect") => {
                let mut out = Vec::with_capacity(items.len());
                let mut weight = 1usize;
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        let val = self.eval_collection_callback(&cb.value, item, i)?;
                        weight = weight.saturating_add(top_val_weight(&val));
                        if weight > MAX_EVAL_VALUES {
                            return Err(Diagnostic {
                                message: "supercollider: expression value limit exceeded"
                                    .to_owned(),
                                offset: Some(orig.span.start),
                            });
                        }
                        out.push(val);
                    }
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "select" | "reject") => {
                let keep_true = method == "select";
                let mut out = Vec::new();
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        let pred = self
                            .eval_collection_callback(&cb.value, item.clone(), i)?
                            .as_bool();
                        if pred == keep_true {
                            out.push(item);
                        }
                    }
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Array(items), "inject") => {
                let mut acc = args
                    .first()
                    .map(|a| self.eval_top_value(&a.value))
                    .transpose()?
                    .unwrap_or(TopVal::Num(0.0));
                if let Some(cb) = args.get(1) {
                    for item in items {
                        self.bump_step(orig.span)?;
                        acc = self.eval_inject_callback(&cb.value, acc, item)?;
                    }
                }
                Ok(acc)
            }
            (TopVal::Array(items), "detect") => {
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        if self
                            .eval_collection_callback(&cb.value, item.clone(), i)?
                            .as_bool()
                        {
                            return Ok(item);
                        }
                    }
                }
                Ok(TopVal::Nil)
            }
            (TopVal::Array(items), "count") => {
                let mut hits = 0usize;
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        if self.eval_collection_callback(&cb.value, item, i)?.as_bool() {
                            hits += 1;
                        }
                    }
                }
                Ok(TopVal::Num(hits as f64))
            }
            (TopVal::Array(items), "any") => {
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        if self.eval_collection_callback(&cb.value, item, i)?.as_bool() {
                            return Ok(TopVal::Bool(true));
                        }
                    }
                }
                Ok(TopVal::Bool(false))
            }
            (TopVal::Array(items), "every") => {
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        if !self.eval_collection_callback(&cb.value, item, i)?.as_bool() {
                            return Ok(TopVal::Bool(false));
                        }
                    }
                }
                Ok(TopVal::Bool(true))
            }
            (TopVal::Event(map), "at") => {
                let key = args.first().and_then(|a| self.eval_sym_or_str(&a.value));
                Ok(key
                    .and_then(|k| map.get(&k).cloned())
                    .unwrap_or(TopVal::Nil))
            }
            (TopVal::Event(mut map), "put") => {
                if let (Some(k_arg), Some(v_arg)) = (args.first(), args.get(1))
                    && let Some(k) = self.eval_sym_or_str(&k_arg.value)
                {
                    let v = self.eval_top_value(&v_arg.value)?;
                    map.insert(k.clone(), v.clone());
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(TopVal::Event(target)) = slot {
                        target.insert(k, v);
                    }
                }
                Ok(TopVal::Event(map))
            }
            (TopVal::Event(mut map), "putAll") => {
                if let Some(a0) = args.first()
                    && let TopVal::Event(other) = self.eval_top_value(&a0.value)?
                {
                    for (k, v) in &other {
                        map.insert(k.clone(), v.clone());
                    }
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(TopVal::Event(target)) = slot {
                        target.extend(other);
                    }
                }
                Ok(TopVal::Event(map))
            }
            (TopVal::Event(mut map), "removeAt") => {
                let removed = if let Some(k_arg) = args.first()
                    && let Some(k) = self.eval_sym_or_str(&k_arg.value)
                {
                    let slot = match &receiver.kind {
                        ExprKind::Ident(n) => self.vars.get_mut(n),
                        ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                        _ => None,
                    };
                    if let Some(TopVal::Event(target)) = slot {
                        target.remove(&k);
                    }
                    map.remove(&k)
                } else {
                    None
                };
                Ok(removed.unwrap_or(TopVal::Nil))
            }
            (TopVal::Event(map), "includesKey") => {
                let has = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .is_some_and(|k| map.contains_key(&k));
                Ok(TopVal::Bool(has))
            }
            (TopVal::Event(map), "isEmpty") => Ok(TopVal::Bool(map.is_empty())),
            (TopVal::Event(map), "notEmpty") => Ok(TopVal::Bool(!map.is_empty())),
            (TopVal::Event(map), "copy") => Ok(TopVal::Event(map)),
            (TopVal::Event(map), "keys") => Ok(TopVal::Array(
                map.keys().cloned().map(TopVal::Sym).collect(),
            )),
            (TopVal::Event(map), "values") => Ok(TopVal::Array(map.values().cloned().collect())),
            (TopVal::Event(map), "size") => Ok(TopVal::Num(map.len() as f64)),
            (TopVal::Event(map), key) => Ok(map.get(key).cloned().unwrap_or(TopVal::Nil)),
            (TopVal::Sym(s), "asString") => Ok(TopVal::Str(s)),
            (TopVal::Sym(s), "asSymbol") => Ok(TopVal::Sym(s)),
            (TopVal::Str(s), "toUpper") => Ok(TopVal::Str(s.to_uppercase())),
            (TopVal::Str(s), "toLower") => Ok(TopVal::Str(s.to_lowercase())),
            (TopVal::Str(s), "size") => Ok(TopVal::Num(s.chars().count() as f64)),
            (TopVal::Str(s), "isEmpty") => Ok(TopVal::Bool(s.is_empty())),
            (TopVal::Str(s), "notEmpty") => Ok(TopVal::Bool(!s.is_empty())),
            (TopVal::Str(s), "asSymbol") => Ok(TopVal::Sym(s)),
            (TopVal::Str(s), "asString") => Ok(TopVal::Str(s)),
            (TopVal::Str(s), "asInteger") => {
                let n = s
                    .trim()
                    .parse::<i64>()
                    .map(|i| i as f64)
                    .or_else(|_| s.trim().parse::<f64>().map(f64::trunc))
                    .unwrap_or(0.0);
                Ok(TopVal::Num(n))
            }
            (TopVal::Str(s), "asFloat") => Ok(TopVal::Num(s.trim().parse::<f64>().unwrap_or(0.0))),
            (TopVal::Str(s), "contains") => {
                let needle = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                Ok(TopVal::Bool(s.contains(&needle)))
            }
            (TopVal::Str(s), "containsi") => {
                let needle = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                Ok(TopVal::Bool(
                    s.to_lowercase().contains(&needle.to_lowercase()),
                ))
            }
            (TopVal::Str(s), "replace") => {
                let from = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                let to = args
                    .get(1)
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_default();
                let out = if from.is_empty() {
                    s
                } else {
                    s.replace(&from, &to)
                };
                Ok(TopVal::Str(out))
            }
            (TopVal::Str(s), "split") => {
                let sep = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .map(|v| match v {
                        TopVal::Str(x) | TopVal::Sym(x) => x,
                        TopVal::Num(n) => char::from_u32(n as u32)
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "/".to_owned()),
                        _ => "/".to_owned(),
                    })
                    .unwrap_or_else(|| "/".to_owned());
                let parts = if sep.is_empty() {
                    s.chars().map(|c| TopVal::Str(c.to_string())).collect()
                } else {
                    s.split(&sep).map(|p| TopVal::Str(p.to_owned())).collect()
                };
                Ok(TopVal::Array(parts))
            }
            (TopVal::Str(s), "format") => Ok(TopVal::Str(self.format_postf(&s, args)?)),
            (TopVal::Array(items), "all") => Ok(TopVal::Array(items)),
            (TopVal::Array(items), "collectAs") => {
                let mut out = Vec::with_capacity(items.len());
                let mut total_weight = 1usize;
                if let Some(cb) = args.first() {
                    for (i, item) in items.into_iter().enumerate() {
                        self.bump_step(orig.span)?;
                        let v = self.eval_collection_callback(&cb.value, item, i)?;
                        total_weight = total_weight.saturating_add(top_val_weight(&v));
                        Self::ensure_weight(total_weight, 1, orig.span)?;
                        out.push(v);
                    }
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Str(s), "collect" | "collectAs") => {
                let mut out = Vec::new();
                let mut total_weight = 1usize;
                if let Some(cb) = args.first() {
                    for (i, ch) in s.chars().take(256).enumerate() {
                        self.bump_step(orig.span)?;
                        let v = self.eval_collection_callback(
                            &cb.value,
                            TopVal::Str(ch.to_string()),
                            i,
                        )?;
                        total_weight = total_weight.saturating_add(top_val_weight(&v));
                        Self::ensure_weight(total_weight, 1, orig.span)?;
                        out.push(v);
                    }
                }
                Ok(TopVal::Array(out))
            }
            (TopVal::Str(s), "digit") => {
                let d = s.chars().next().and_then(|c| c.to_digit(10)).unwrap_or(0) as f64;
                Ok(TopVal::Num(d))
            }
            (TopVal::Str(mut cur), "rewriteString") => {
                let level = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(4.0)
                    .clamp(0.0, 10.0) as usize;
                for _ in 0..level {
                    let mut next = String::with_capacity((cur.len() * 2).min(64));
                    for ch in cur.chars() {
                        if next.len() >= 64 {
                            break;
                        }
                        match ch {
                            '0' => next.push_str("01"),
                            '1' => next.push('0'),
                            other => next.push(other),
                        }
                    }
                    cur = next;
                    if cur.len() >= 64 {
                        cur.truncate(64);
                        break;
                    }
                }
                Ok(TopVal::Str(cur))
            }
            (val, "asString") => Ok(TopVal::Str(val.format_post())),
            _ => Ok(TopVal::Expr(orig.clone())),
        }
    }
}
