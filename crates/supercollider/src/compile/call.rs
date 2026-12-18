use super::*;

impl ProgramCompiler {
    pub(super) fn eval_top_call(
        &mut self,
        callee: &Expr,
        args: &[Arg],
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        let Some(name) = ident_name(callee) else {
            return Ok(TopVal::Nil);
        };
        match name {
            "SynthDef" => {
                if let Some(def) = self.compile_synthdef_args(args, span)? {
                    self.post(format!("-> a SynthDef('{}')", def.name));
                    self.register_synth_def(def, span)?;
                }
                Ok(TopVal::Nil)
            }
            "Synth" => self.eval_synth_ctor(args, AddAction::AddToHead, false, span),
            "Scale" => self.eval_scale_new(args),
            "Tuning" => self.eval_tuning_new(args),
            "Group" => {
                let target_id = args.first().and_then(|a| self.extract_node_id(&a.value));
                let action = args
                    .get(1)
                    .and_then(|a| match &a.value.kind {
                        ExprKind::Symbol(s) => Some(AddAction::from_symbol(s)),
                        _ => None,
                    })
                    .unwrap_or(AddAction::AddToHead);
                let grp = self.server.create_group(target_id, action);
                Ok(TopVal::Group(grp))
            }
            "Ndef" => {
                if let Some(ndef_name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value)) {
                    if let Some(block_arg) = args.get(1)
                        && let ExprKind::Block { params, body } = &block_arg.value.kind
                    {
                        let imported = self.export_imported_vars();
                        let graph = compile_ugen_block(
                            params,
                            body,
                            block_arg.value.span,
                            &imported,
                            &mut self.server,
                            &mut self.rng,
                        )?;
                        self.jit.ensure_ndef(&ndef_name, span)?.graph = Some(graph);
                    }
                    return Ok(TopVal::Sym(ndef_name));
                }
                Ok(TopVal::Nil)
            }
            "Pdef" => {
                if let Some(pdef_name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value)) {
                    if let Some(pat_arg) = args.get(1) {
                        if matches!(
                            &pat_arg.value.kind,
                            ExprKind::Call { callee, .. }
                                if matches!(
                                    ident_name(callee),
                                    Some("Ppar" | "Ptpar" | "Pspawner" | "Pseq" | "Pn")
                                )
                        ) {
                            let (lane, weight) =
                                self.compile_playable_pattern_weighted(&pat_arg.value, 0)?;
                            self.jit.pdefs.remove(&pdef_name);
                            self.insert_pdef_composite(pdef_name, lane, weight, span)?;
                            return Ok(TopVal::Nil);
                        }
                        let mut spec = self.compile_event_pattern(&pat_arg.value, 0)?;
                        if let Some(&q) = self.jit.pdef_quants.get(&pdef_name) {
                            spec.quant = Some(q);
                        }
                        self.pdef_composites.remove(&pdef_name);
                        self.pdef_composite_weights.remove(&pdef_name);
                        self.insert_pdef(pdef_name.clone(), spec.clone(), span)?;
                        return Ok(TopVal::EventPattern(spec));
                    }
                    if let Some(existing) = self.jit.pdefs.get(&pdef_name).cloned() {
                        return Ok(TopVal::EventPattern(existing));
                    }
                }
                Ok(TopVal::Nil)
            }
            "Pdefn" => {
                if let Some(name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value))
                    && let Some(val_arg) = args.get(1)
                {
                    let stream = self.compile_value_stream(&val_arg.value, 0)?;
                    self.insert_pdefn(name.clone(), stream, span)?;
                    self.post(format!("-> Pdefn('{name}')"));
                }
                Ok(TopVal::Nil)
            }
            "Pbindef" => {
                if let Some(pdef_name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value)) {
                    let mut spec = self.jit.pdefs.get(&pdef_name).cloned().unwrap_or_default();
                    let pairs = &args[1..];
                    self.apply_kv_pairs_to_spec(&mut spec, pairs)?;
                    if let Some(&q) = self.jit.pdef_quants.get(&pdef_name) {
                        spec.quant = Some(q);
                    }
                    self.insert_pdef(pdef_name, spec.clone(), span)?;
                    return Ok(TopVal::EventPattern(spec));
                }
                Ok(TopVal::Nil)
            }
            "Tdef" => {
                if let Some(tdef_name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value)) {
                    if let Some(block_arg) = args.get(1)
                        && let ExprKind::Block { body, .. } = &block_arg.value.kind
                    {
                        let events = self.unroll_routine_block(body, span)?;
                        self.insert_tdef(tdef_name.clone(), events.clone(), span)?;
                        return Ok(TopVal::RoutineEvents(events));
                    }
                    if let Some(existing) = self.jit.tdefs.get(&tdef_name).cloned() {
                        return Ok(TopVal::RoutineEvents(existing));
                    }
                }
                Ok(TopVal::Nil)
            }
            "Routine" | "Task" => {
                if let Some(block_arg) = args.first()
                    && let ExprKind::Block { body, .. } = &block_arg.value.kind
                {
                    let events = self.unroll_routine_block(body, span)?;
                    return Ok(TopVal::RoutineEvents(events));
                }
                Ok(TopVal::RoutineEvents(Vec::new()))
            }
            "play" => {
                if let Some(target) = args.first() {
                    self.emit_playable(&target.value, span, None)?;
                }
                Ok(TopVal::Nil)
            }
            "fork" => {
                if let Some(block_arg) = args.first()
                    && let ExprKind::Block { body, .. } = &block_arg.value.kind
                {
                    let events = self.unroll_routine_block(body, span)?;
                    if !events.is_empty() {
                        let loop_beats = events
                            .iter()
                            .map(|e| e.start_beat + e.dur_beats)
                            .fold(4.0_f64, f64::max);
                        let lane =
                            self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
                        self.push_lane(lane, span)?;
                        self.push_span(span);
                    }
                }
                Ok(TopVal::Nil)
            }
            "NetAddr" => {
                let host = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "127.0.0.1".to_owned());
                let port = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(57120.0)
                    .clamp(1.0, 65535.0) as u16;
                Ok(TopVal::NetAddr(NetAddrHandle { host, port }))
            }
            "MIDIOut" => {
                let port = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0)
                    .clamp(0.0, 255.0) as u8;
                Ok(TopVal::MidiOut(MidiOutHandle { port, channel: 0 }))
            }
            "OSCdef" => {
                let def_name = args
                    .first()
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "osc".to_owned());
                let path = args
                    .get(2)
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "/rustel".to_owned());
                let (target_synth, target_param) = args
                    .get(1)
                    .map(|a| infer_callback_target(&a.value))
                    .unwrap_or((None, None));
                if let Some(existing) = self.jit.osc_defs.iter_mut().find(|d| d.name == def_name) {
                    *existing = OscDefSpec {
                        name: def_name.clone(),
                        path: path.clone(),
                        port: None,
                        target_synth,
                        target_param,
                    };
                } else if self.jit.osc_defs.len() < MAX_BRIDGE_DEFS {
                    self.jit.osc_defs.push(OscDefSpec {
                        name: def_name.clone(),
                        path: path.clone(),
                        port: None,
                        target_synth,
                        target_param,
                    });
                }
                self.post(format!("-> OSCdef('{def_name}', '{path}')"));
                Ok(TopVal::Nil)
            }
            "OSCFunc" => {
                let (target_synth, target_param) = args
                    .first()
                    .map(|a| infer_callback_target(&a.value))
                    .unwrap_or((None, None));
                let path = args
                    .get(1)
                    .and_then(|a| self.eval_sym_or_str(&a.value))
                    .unwrap_or_else(|| "/rustel".to_owned());
                if self.jit.osc_defs.len() < MAX_BRIDGE_DEFS {
                    self.jit.osc_defs.push(OscDefSpec {
                        name: format!("oscfunc_{}", self.jit.osc_defs.len()),
                        path,
                        port: None,
                        target_synth,
                        target_param,
                    });
                }
                Ok(TopVal::Nil)
            }
            "postln" | "post" => {
                if let Some(arg) = args.first() {
                    let val = self.eval_top_value(&arg.value)?;
                    if !self.post_full() {
                        self.post(val.format_post());
                    }
                    return Ok(val);
                }
                Ok(TopVal::Nil)
            }
            "postf" => {
                if let Some(fmt_arg) = args.first()
                    && let Some(fmt) = self.eval_sym_or_str(&fmt_arg.value)
                {
                    if self.post_full() {
                        for a in &args[1..] {
                            let _ = self.eval_top_value(&a.value)?;
                        }
                    } else {
                        let formatted = self.format_postf(&fmt, &args[1..], span)?;
                        self.post(formatted);
                    }
                }
                Ok(TopVal::Nil)
            }
            "if" => {
                let cond = args
                    .first()
                    .map(|a| self.eval_top_value(&a.value))
                    .transpose()?
                    .is_some_and(|v| v.as_bool());
                let branch = if cond { args.get(1) } else { args.get(2) };
                if let Some(b) = branch {
                    self.eval_block_or_value(&b.value)
                } else {
                    Ok(TopVal::Nil)
                }
            }
            "switch" => {
                let target = args
                    .first()
                    .map(|a| self.eval_top_value(&a.value))
                    .transpose()?
                    .unwrap_or(TopVal::Nil);
                let mut i = 1;
                while i + 1 < args.len() {
                    let key = self.eval_top_value(&args[i].value)?;
                    if top_val_eq(&target, &key) {
                        return self.eval_block_or_value(&args[i + 1].value);
                    }
                    i += 2;
                }
                if i < args.len() {
                    return self.eval_block_or_value(&args[i].value);
                }
                Ok(TopVal::Nil)
            }
            "case" => {
                let mut i = 0;
                while i + 1 < args.len() {
                    let cond = self.eval_block_or_value(&args[i].value)?.as_bool();
                    if cond {
                        return self.eval_block_or_value(&args[i + 1].value);
                    }
                    i += 2;
                }
                if i < args.len() {
                    return self.eval_block_or_value(&args[i].value);
                }
                Ok(TopVal::Nil)
            }
            "while" => {
                let Some(cond_arg) = args.first() else {
                    return Ok(TopVal::Nil);
                };
                let body_arg = args.get(1);
                let mut last = TopVal::Nil;
                for _ in 0..512 {
                    self.bump_step(span)?;
                    if !self.eval_block_or_value(&cond_arg.value)?.as_bool() {
                        break;
                    }
                    if let Some(b) = body_arg {
                        last = self.eval_block_or_value(&b.value)?;
                    }
                }
                Ok(last)
            }
            "for" | "forBy" => {
                let start = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let end = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.0);
                let (step, fn_idx) = if name == "forBy" {
                    let st = args
                        .get(2)
                        .and_then(|a| self.eval_top_value(&a.value).ok())
                        .and_then(|v| v.as_num())
                        .unwrap_or(1.0);
                    (st, 3)
                } else {
                    (if end >= start { 1.0 } else { -1.0 }, 2)
                };
                if step == 0.0 {
                    return Ok(TopVal::Nil);
                }
                let Some(body_arg) = args.get(fn_idx) else {
                    return Ok(TopVal::Nil);
                };
                let mut cur = start;
                let mut iter = 0usize;
                let mut last = TopVal::Nil;
                while iter < 512 && ((step > 0.0 && cur <= end) || (step < 0.0 && cur >= end)) {
                    self.bump_step(span)?;
                    if let ExprKind::Block { params, body } = &body_arg.value.kind {
                        let saved_p0 = params.first().map(|p| {
                            (
                                p.name.clone(),
                                self.vars.insert(p.name.clone(), TopVal::Num(cur)),
                            )
                        });
                        let saved_p1 = params.get(1).map(|p| {
                            (
                                p.name.clone(),
                                self.vars.insert(p.name.clone(), TopVal::Num(iter as f64)),
                            )
                        });
                        let res = self.eval_block_stmts_in_scope(body);
                        for saved in [saved_p1, saved_p0].into_iter().flatten() {
                            match saved.1 {
                                Some(prev) => {
                                    self.vars.insert(saved.0, prev);
                                }
                                None => {
                                    self.vars.remove(&saved.0);
                                }
                            }
                        }
                        last = res?;
                    } else {
                        last = self.eval_block_or_value(&body_arg.value)?;
                    }
                    cur += step;
                    iter += 1;
                }
                Ok(last)
            }
            "rrand" => {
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
                Ok(TopVal::Num(self.rng.range(lo, hi)))
            }
            "exprand" => {
                let lo = args
                    .first()
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(0.01);
                let hi = args
                    .get(1)
                    .and_then(|a| self.eval_top_value(&a.value).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(1.0);
                Ok(TopVal::Num(self.rng.exprange(lo, hi)))
            }
            "Pbind" | "Pmono" | "PmonoArtic" | "Pchain" | "Pbindf" | "Pfindur" | "Pfin"
            | "Psync" | "Ppar" | "Ptpar" | "Padd" | "Paddp" | "Pmul" | "Pmulp" | "Pset"
            | "Psetp" | "Pstretch" | "Pstretchp" | "PfadeIn" | "PfadeOut" | "Psym" | "Pfx"
            | "Pfxb" | "Pgroup" | "Pbus" | "Plambda" => {
                let synthetic = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(callee.clone()),
                        args: args.to_vec(),
                    },
                    span,
                };
                let spec = self.compile_event_pattern(&synthetic, 0)?;
                Ok(TopVal::EventPattern(spec))
            }
            "Pseq" | "Pn" => {
                let synthetic = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(callee.clone()),
                        args: args.to_vec(),
                    },
                    span,
                };
                if let Ok(spec) = self.compile_event_pattern(&synthetic, 0) {
                    Ok(TopVal::EventPattern(spec))
                } else {
                    let stream = self.compile_value_stream(&synthetic, 0)?;
                    Ok(TopVal::ValueStream(Box::new(stream)))
                }
            }
            "Prout" | "Pser" | "Prand" | "Pxrand" | "Pwrand" | "Pshuf" | "Pwhite" | "Pexprand"
            | "Pbrown" | "Pgbrown" | "Pgauss" | "Pbeta" | "Pcauchy" | "Ppoisson" | "Pmeanrand"
            | "Pseries" | "Pgeom" | "Pseg" | "Penv" | "Pstep" | "Pstutter" | "Pdup" | "Pclump"
            | "Pclutch" | "Pslide" | "Pwalk" | "Pswitch" | "Pswitch1" | "Ppatlace" | "Pplace"
            | "Pindex" | "Pfunc" | "Pfuncn" | "Pkey" | "Pcollect" | "Pselect" | "Preject"
            | "Pdiff" | "Pwrap" | "Ptime" | "Plazy" | "Ptuple" | "Pconst" | "Prorate" | "Pdrop"
            | "Pfinval" | "Pif" | "Pgate" => {
                let synthetic = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(callee.clone()),
                        args: args.to_vec(),
                    },
                    span,
                };
                let stream = self.compile_value_stream(&synthetic, 0)?;
                Ok(TopVal::ValueStream(Box::new(stream)))
            }
            _ => Ok(TopVal::Nil),
        }
    }
}
