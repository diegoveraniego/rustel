use super::*;

impl ProgramCompiler {
    pub(super) fn emit_playable(
        &mut self,
        receiver: &Expr,
        span: Span,
        tempo_bps: Option<f64>,
    ) -> Result<(), Diagnostic> {
        // `{ ... }.play` -> native persistent DspGraph node!
        if let ExprKind::Block { params, body } = &receiver.kind {
            if self.inline_persistent.len() >= MAX_PERSISTENT_NODES {
                return Ok(());
            }
            let imported = self.export_imported_vars();
            let graph = compile_ugen_block(
                params,
                body,
                receiver.span,
                &imported,
                &mut self.server,
                &mut self.rng,
            )?;
            let order = 10_000_i32.saturating_add(self.inline_persistent.len() as i32);
            let temp_name = format!("temp__{}", self.inline_persistent.len());
            self.post(format!("-> Synth('{temp_name}')"));
            self.inline_persistent.push(PersistentNodeSpec {
                name: Some(temp_name),
                graph,
                previous_graph: None,
                filters: Vec::new(),
                params: Vec::new(),
                gain: 1.0,
                fade_time_secs: 0.0,
                order,
            });
            self.push_span(span);
            return Ok(());
        }

        // `Pdef(\name).play` or `Pdef(\name, pat).play` -> evaluate definition if provided,
        // and defer materialization to `finalize()` so later `Pdef(\name, ...)` / `Pbindef`
        // live redefinitions override what plays!
        if let ExprKind::Call { callee, args } = &receiver.kind
            && matches!(ident_name(callee), Some("Pdef") | Some("Pbindef"))
            && let Some(pdef_name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value))
        {
            if args.len() > 1 {
                let _ = self.eval_top_call(callee, args, receiver.span)?;
            }
            if let Some(existing) = self
                .deferred_pdef_plays
                .iter_mut()
                .find(|entry| entry.name == pdef_name)
            {
                existing.span = span;
                existing.tempo_bps = tempo_bps;
            } else {
                if self.deferred_pdef_plays.len() >= MAX_JIT_ENTRIES {
                    return Err(Diagnostic {
                        message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Pdef limit"),
                        offset: Some(span.start),
                    });
                }
                self.deferred_pdef_plays.push(DeferredPdefPlay {
                    name: pdef_name.clone(),
                    span,
                    tempo_bps,
                });
            }
            self.post(format!("-> Pdef('{pdef_name}')"));
            return Ok(());
        }

        // `Ndef(\name, { ... }).play` or `Ndef(\name).play` or `~proxy.play` in ProxySpace
        if let Some(ndef_name) = self.extract_ndef_name(receiver) {
            if let ExprKind::Call { args, .. } = &receiver.kind
                && let Some(block_arg) = args.get(1)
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
            self.jit.ensure_ndef(&ndef_name, span)?.playing = true;
            self.post(format!("-> Ndef('{ndef_name}')"));
            self.push_span(span);
            return Ok(());
        }

        // `(freq: 440, dur: 0.5, amp: 0.2).play` or chord `(degree: [0, 2, 4], scale: Scale.dorian).play`
        if let ExprKind::Event(_) = &receiver.kind
            && let TopVal::Event(map) = self.eval_top_value(receiver)?
        {
            let evs = self.event_map_to_materialized_list(&map);
            let loop_beats = evs
                .iter()
                .map(|e| e.start_beat + e.dur_beats)
                .fold(1.0_f64, f64::max);
            let lane = self.materialized_events_to_pattern(evs, loop_beats, 0.0, false);
            self.push_lane(lane, span)?;
            self.push_span(span);
            return Ok(());
        }

        // `SynthDef(\name, { ... }).play` shorthand
        if let ExprKind::Call { callee, args } = &receiver.kind
            && ident_name(callee) == Some("SynthDef")
        {
            if let Some(def) = self.compile_synthdef_args(args, receiver.span)? {
                self.post(format!("-> a SynthDef('{}')", def.name));
                self.register_synth_def(def.clone(), receiver.span)?;
                self.server.create_synth(
                    def.name,
                    def.graph,
                    Vec::new(),
                    None,
                    AddAction::AddToHead,
                );
                self.push_span(span);
            }
            return Ok(());
        }

        // `Tdef(\name, { ... }).play` / `Routine({ ... }).play` / `Task({ ... }).play`
        if let ExprKind::Call { callee, args } = &receiver.kind
            && matches!(
                ident_name(callee),
                Some("Routine") | Some("Task") | Some("Tdef")
            )
        {
            let val = self.eval_top_call(callee, args, receiver.span)?;
            if let TopVal::RoutineEvents(evs) = val {
                if !evs.is_empty() {
                    let loop_beats = evs
                        .iter()
                        .map(|e| e.start_beat + e.dur_beats)
                        .fold(4.0_f64, f64::max);
                    let mut lane = self.materialized_events_to_pattern(evs, loop_beats, 0.0, false);
                    if let Some(bps) = tempo_bps
                        && bps.is_finite()
                        && bps > 0.0
                    {
                        let base_bps = self
                            .server
                            .tempo_bps
                            .filter(|t| t.is_finite())
                            .unwrap_or(1.0)
                            .max(0.05);
                        let scale = (bps / base_bps).clamp(0.1, 8.0);
                        if (scale - 1.0).abs() > 1e-4 {
                            lane = lane.fast(fraction_from_f64(scale));
                        }
                    }
                    self.push_lane(lane, span)?;
                    self.push_span(span);
                }
                return Ok(());
            }
        }

        // General pattern playback (`Pbind`, `Pmono`, `Pdef`, `Pbindef`, `Ppar`, `Ptpar`, `Pchain`, `Pspawner`, vars).
        let (mut lane, _) = self.compile_playable_pattern_weighted(receiver, 0)?;
        if let Some(bps) = tempo_bps
            && bps.is_finite()
            && bps > 0.0
        {
            let base_bps = self
                .server
                .tempo_bps
                .filter(|t| t.is_finite())
                .unwrap_or(1.0)
                .max(0.05);
            let scale = (bps / base_bps).clamp(0.1, 8.0);
            if (scale - 1.0).abs() > 1e-4 {
                lane = lane.fast(fraction_from_f64(scale));
            }
        }
        self.push_lane(lane, span)?;
        self.post("-> an EventStreamPlayer");
        self.push_span(span);
        Ok(())
    }

    pub(super) fn compile_playable_pattern_weighted(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<(Pattern, usize), Diagnostic> {
        if depth >= MAX_PLAYABLE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: playable expression nesting limit exceeded".to_owned(),
                offset: Some(expr.span.start),
            });
        }
        match &expr.kind {
            // `Pdef(\name)` referencing a composite `Ppar`/`Ptpar`/`Pspawner` body.
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Pdef") => {
                if let Some(name) = args.first().and_then(|a| self.eval_sym_or_str(&a.value)) {
                    if let Some(pat_arg) = args.get(1)
                        && matches!(
                            &pat_arg.value.kind,
                            ExprKind::Call { callee: inner, .. }
                                if matches!(
                                    ident_name(inner),
                                    Some("Ppar" | "Ptpar" | "Pspawner" | "Pseq" | "Pn")
                                )
                        )
                    {
                        let (lane, weight) =
                            self.compile_playable_pattern_weighted(&pat_arg.value, depth + 1)?;
                        self.jit.pdefs.remove(&name);
                        self.insert_pdef_composite(name, lane.clone(), weight, expr.span)?;
                        return Ok((lane, weight));
                    }
                    if args.len() == 1
                        && let Some(lane) = self.pdef_composites.get(&name).cloned()
                    {
                        let weight = self.pdef_composite_weights.get(&name).copied().unwrap_or(1);
                        return Ok((lane, weight));
                    }
                }
                let spec = self.compile_event_pattern(expr, depth)?;
                Ok((self.materialize_spec_to_pattern(&spec), 1))
            }
            // `Ppar([pat1, pat2])`
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ppar") => {
                let Some(list_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let ExprKind::Array(items) = &list_arg.value.kind else {
                    return self.compile_playable_pattern_weighted(&list_arg.value, depth + 1);
                };
                let mut parts = Vec::with_capacity(items.len());
                let mut total_weight = 0usize;
                for item in items {
                    let (pat, w) = self.compile_playable_pattern_weighted(item, depth + 1)?;
                    total_weight = total_weight.saturating_add(w.max(1));
                    if total_weight > MAX_PLAYABLE_LAYERS {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: exceeds {MAX_PLAYABLE_LAYERS} parallel pattern layer limit"
                            ),
                            offset: Some(expr.span.start),
                        });
                    }
                    parts.push(pat);
                }
                Ok(if parts.is_empty() {
                    (rustel_core::silence(), 0)
                } else {
                    (rustel_core::stack(parts), total_weight)
                })
            }
            // `Ptpar([offset0, pat0, offset1, pat1])`
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ptpar") => {
                let Some(list_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let ExprKind::Array(items) = &list_arg.value.kind else {
                    return Ok((rustel_core::silence(), 0));
                };
                let mut parts = Vec::new();
                let mut i = 0;
                while i + 1 < items.len() {
                    if parts.len() >= MAX_PLAYABLE_LAYERS {
                        return Err(Diagnostic {
                            message: format!(
                                "supercollider: exceeds {MAX_PLAYABLE_LAYERS} parallel pattern layer limit"
                            ),
                            offset: Some(expr.span.start),
                        });
                    }
                    let offset = self
                        .eval_top_value(&items[i])?
                        .as_num()
                        .filter(|n| n.is_finite())
                        .unwrap_or(0.0)
                        .clamp(0.0, 1_048_576.0);
                    let mut spec = self.compile_event_pattern(&items[i + 1], depth + 1)?;
                    spec.beat_offset = (spec.beat_offset + offset).clamp(0.0, 1_048_576.0);
                    parts.push(self.materialize_spec_to_pattern(&spec));
                    i += 2;
                }
                let count = parts.len();
                Ok(if parts.is_empty() {
                    (rustel_core::silence(), 0)
                } else {
                    (rustel_core::stack(parts), count)
                })
            }
            // `Pspawner({ |sp| sp.par(Pbind(...)); sp.wait(2); ... })`
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Pspawner") => {
                let Some(block_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let ExprKind::Block { body, .. } = &block_arg.value.kind else {
                    return Ok((rustel_core::silence(), 0));
                };
                let mut parts = Vec::new();
                let mut beat_cursor = 0.0_f64;
                for s in body {
                    if let Stmt::Expr(Expr {
                        kind:
                            ExprKind::MethodCall {
                                method,
                                args: m_args,
                                ..
                            },
                        ..
                    }) = s
                    {
                        match method.as_str() {
                            "par" | "seq" => {
                                if parts.len() >= MAX_PLAYABLE_LAYERS {
                                    break;
                                }
                                if let Some(p_arg) = m_args.first() {
                                    let mut spec =
                                        self.compile_event_pattern(&p_arg.value, depth + 1)?;
                                    spec.beat_offset += beat_cursor;
                                    parts.push(self.materialize_spec_to_pattern(&spec));
                                    if method == "seq" {
                                        beat_cursor += spec
                                            .max_dur
                                            .filter(|d| d.is_finite())
                                            .unwrap_or(4.0)
                                            .clamp(0.0, 1024.0);
                                    }
                                }
                            }
                            "wait" => {
                                if let Some(w_arg) = m_args.first()
                                    && let Some(d) = self
                                        .eval_top_value(&w_arg.value)?
                                        .as_num()
                                        .filter(|n| n.is_finite())
                                {
                                    beat_cursor += d.clamp(0.0, 1024.0);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let count = parts.len();
                Ok(if parts.is_empty() {
                    (rustel_core::silence(), 0)
                } else {
                    (rustel_core::stack(parts), count)
                })
            }
            // `Psym(Pseq([\a, \b], inf))` sequencing named Pdefs by symbol
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Psym") => {
                let Some(sym_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let stream = self.compile_value_stream(&sym_arg.value, depth + 1)?;
                let mut cur = crate::pattern::StreamCursor::new(stream, &mut self.pat_rng);
                let empty = HashMap::new();
                let mut all_events: Vec<MaterializedEvent> = Vec::new();
                let mut beat_cursor = 0.0_f64;
                for _ in 0..16 {
                    let Some(val) = cur.next(&empty, beat_cursor, &mut self.pat_rng) else {
                        break;
                    };
                    if let PatVal::Sym(name) = val
                        && let Some(spec) = self.jit.pdefs.get(&name).cloned()
                    {
                        let target = spec.max_dur.unwrap_or(4.0);
                        let (evs, span_beats, _fin) =
                            materialize_event_pattern_ex(&spec, target, &mut self.pat_rng);
                        for mut ev in evs {
                            if all_events.len() >= MAX_SEQ_EVENTS {
                                break;
                            }
                            ev.start_beat += beat_cursor;
                            all_events.push(ev);
                        }
                        beat_cursor += span_beats.max(0.25);
                        if beat_cursor >= 64.0 || all_events.len() >= MAX_SEQ_EVENTS {
                            break;
                        }
                    }
                }
                if all_events.is_empty() {
                    Ok((rustel_core::silence(), 0))
                } else {
                    Ok((
                        self.materialized_events_to_pattern(
                            all_events,
                            beat_cursor.max(1.0),
                            0.0,
                            false,
                        ),
                        1,
                    ))
                }
            }
            // `Pseq([pat1, pat2, ...], repeats)` sequencing event patterns into sections
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Pseq") => {
                let Some(list_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let ExprKind::Array(items) = &list_arg.value.kind else {
                    return self.compile_playable_pattern_weighted(&list_arg.value, depth + 1);
                };
                let repeats = args.get(1).map_or(1usize, |a| {
                    if matches!(a.value.kind, ExprKind::Inf) {
                        usize::MAX
                    } else {
                        self.eval_top_value(&a.value)
                            .ok()
                            .and_then(|v| v.as_num())
                            .map_or(1, |n| parse_repeat_count(n, 1, 64))
                    }
                });
                if repeats == 0 {
                    return Ok((rustel_core::silence(), 0));
                }
                let finite = repeats != usize::MAX;
                let pass_count = if finite { repeats } else { 1 };
                let mut all_events: Vec<MaterializedEvent> = Vec::new();
                let mut beat_cursor = 0.0_f64;
                let mut any_mono = false;
                'passes: for _ in 0..pass_count {
                    for item in items {
                        if all_events.len() >= MAX_SEQ_EVENTS {
                            break 'passes;
                        }
                        let spec = self.compile_event_pattern(item, depth + 1)?;
                        any_mono |= spec.mono;
                        let target = spec.max_dur.unwrap_or(4.0);
                        let (evs, dur, _) =
                            materialize_event_pattern_ex(&spec, target, &mut self.pat_rng);
                        for mut ev in evs {
                            if all_events.len() >= MAX_SEQ_EVENTS {
                                break 'passes;
                            }
                            ev.start_beat += beat_cursor + spec.beat_offset;
                            all_events.push(ev);
                        }
                        beat_cursor += dur;
                    }
                }
                Ok((
                    self.materialized_events_to_pattern_with_finite(
                        all_events,
                        beat_cursor.max(0.25),
                        0.0,
                        any_mono,
                        finite,
                    ),
                    1,
                ))
            }
            // `Pn(pat, repeats)` repeating an event pattern
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Pn") => {
                let Some(inner_arg) = args.first() else {
                    return Ok((rustel_core::silence(), 0));
                };
                let repeats = args.get(1).map_or(usize::MAX, |a| {
                    if matches!(a.value.kind, ExprKind::Inf) {
                        usize::MAX
                    } else {
                        self.eval_top_value(&a.value)
                            .ok()
                            .and_then(|v| v.as_num())
                            .map_or(1, |n| parse_repeat_count(n, 1, 64))
                    }
                });
                if repeats == 0 {
                    return Ok((rustel_core::silence(), 0));
                }
                let spec = self.compile_event_pattern(&inner_arg.value, depth + 1)?;
                let finite = repeats != usize::MAX;
                let pass_count = if finite { repeats } else { 1 };
                let mut all_events = Vec::new();
                let mut beat_cursor = 0.0_f64;
                'passes: for _ in 0..pass_count {
                    if all_events.len() >= MAX_SEQ_EVENTS {
                        break;
                    }
                    let target = spec.max_dur.unwrap_or(4.0);
                    let (evs, dur, _) =
                        materialize_event_pattern_ex(&spec, target, &mut self.pat_rng);
                    for mut ev in evs {
                        if all_events.len() >= MAX_SEQ_EVENTS {
                            break 'passes;
                        }
                        ev.start_beat += beat_cursor + spec.beat_offset;
                        all_events.push(ev);
                    }
                    beat_cursor += dur;
                }
                Ok((
                    self.materialized_events_to_pattern_with_finite(
                        all_events,
                        beat_cursor.max(0.25),
                        0.0,
                        spec.mono,
                        finite,
                    ),
                    1,
                ))
            }
            // `Plazy({ Pbind(...) })`
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Plazy") => {
                if let Some(block_arg) = args.first()
                    && let ExprKind::Block { body, .. } = &block_arg.value.kind
                    && let Some(Stmt::Expr(last)) = body.last()
                {
                    return self.compile_playable_pattern_weighted(last, depth + 1);
                }
                Ok((rustel_core::silence(), 0))
            }
            // Variable holding a Routine, EventPattern, or AST expression
            ExprKind::Ident(name) => match self.vars.get(name).cloned() {
                Some(TopVal::EventPattern(spec)) => {
                    Ok((self.materialize_spec_to_pattern(&spec), 1))
                }
                Some(TopVal::RoutineEvents(evs)) => {
                    let loop_beats = evs
                        .iter()
                        .map(|e| e.start_beat + e.dur_beats)
                        .fold(4.0_f64, f64::max);
                    Ok((
                        self.materialized_events_to_pattern(evs, loop_beats, 0.0, false),
                        1,
                    ))
                }
                Some(TopVal::Expr(e)) => self.compile_playable_pattern_weighted(&e, depth + 1),
                _ => {
                    let spec = self.compile_event_pattern(expr, depth + 1)?;
                    Ok((self.materialize_spec_to_pattern(&spec), 1))
                }
            },
            ExprKind::EnvVar(name) => match self.env_vars.get(name).cloned() {
                Some(TopVal::EventPattern(spec)) => {
                    Ok((self.materialize_spec_to_pattern(&spec), 1))
                }
                Some(TopVal::RoutineEvents(evs)) => {
                    let loop_beats = evs
                        .iter()
                        .map(|e| e.start_beat + e.dur_beats)
                        .fold(4.0_f64, f64::max);
                    Ok((
                        self.materialized_events_to_pattern(evs, loop_beats, 0.0, false),
                        1,
                    ))
                }
                Some(TopVal::Expr(e)) => self.compile_playable_pattern_weighted(&e, depth + 1),
                _ => {
                    let spec = self.compile_event_pattern(expr, depth + 1)?;
                    Ok((self.materialize_spec_to_pattern(&spec), 1))
                }
            },
            _ => {
                let spec = self.compile_event_pattern(expr, depth)?;
                Ok((self.materialize_spec_to_pattern(&spec), 1))
            }
        }
    }

    pub(super) fn materialize_spec_to_pattern(&mut self, spec: &EventPatternSpec) -> Pattern {
        let target_beats = spec.max_dur.unwrap_or(16.0);
        let (events, loop_beats, finite) =
            materialize_event_pattern_ex(spec, target_beats, &mut self.pat_rng);
        self.materialized_events_to_pattern_with_finite(
            events,
            loop_beats,
            spec.beat_offset,
            spec.mono,
            finite,
        )
    }

    pub(super) fn materialized_events_to_pattern(
        &mut self,
        events: Vec<MaterializedEvent>,
        loop_beats: f64,
        beat_offset: f64,
        mono: bool,
    ) -> Pattern {
        self.materialized_events_to_pattern_with_finite(
            events,
            loop_beats,
            beat_offset,
            mono,
            false,
        )
    }

    pub(super) fn materialized_events_to_pattern_with_finite(
        &mut self,
        mut events: Vec<MaterializedEvent>,
        loop_beats: f64,
        beat_offset: f64,
        mono: bool,
        finite: bool,
    ) -> Pattern {
        let remaining =
            MAX_TOTAL_MATERIALIZED_EVENTS.saturating_sub(self.total_materialized_events);
        if remaining == 0 {
            return rustel_core::silence();
        }
        if events.len() > remaining {
            events.truncate(remaining);
        }
        self.total_materialized_events =
            self.total_materialized_events.saturating_add(events.len());
        type SetGroupEntry = (String, Vec<(String, f64)>, Vec<MaterializedEvent>);
        let mut by_instrument: HashMap<String, Vec<MaterializedEvent>> = HashMap::new();
        let mut set_groups: HashMap<usize, SetGroupEntry> = HashMap::new();
        let mut passthrough = Vec::new();
        for mut ev in events {
            if ev.event_type == "midi" || ev.event_type == "osc" {
                passthrough.push(ev);
            } else if ev.event_type == "set" {
                let req_id_entry = ev
                    .extra_params
                    .iter()
                    .find(|(k, _)| k == "id")
                    .map(|(_, v)| *v);
                let target_id = if let Some(raw_id) = req_id_entry {
                    if raw_id.is_finite() && raw_id >= 0.0 {
                        let id = raw_id.round() as usize;
                        self.server.synths.contains_key(&id).then_some(id)
                    } else {
                        None
                    }
                } else {
                    self.server.synths.keys().max().copied()
                };
                if let Some(node_id) = target_id
                    && let Some(synth) = self.server.synths.get_mut(&node_id)
                {
                    synth.state = NodeState::Freed;
                    let synth_name = synth.synth_name.clone();
                    let init_params = synth.params.clone();
                    ev.instrument = synth_name.clone();
                    ev.retrigger = false;
                    set_groups
                        .entry(node_id)
                        .or_insert_with(|| (synth_name, init_params, Vec::new()))
                        .2
                        .push(ev);
                } else if req_id_entry.is_none() {
                    by_instrument
                        .entry(ev.instrument.clone())
                        .or_default()
                        .push(ev);
                }
            } else {
                by_instrument
                    .entry(ev.instrument.clone())
                    .or_default()
                    .push(ev);
            }
        }
        let mut parts = Vec::new();
        let mut set_ids: Vec<usize> = set_groups.keys().copied().collect();
        set_ids.sort();
        for node_id in set_ids {
            if let Some((inst, init_params, mut group)) = set_groups.remove(&node_id) {
                for ev in &mut group {
                    for (k, v) in &init_params {
                        if k == "freq" || k == "amp" || k == "pan" {
                            continue;
                        }
                        if !ev.extra_params.iter().any(|(ek, _)| ek == k) {
                            ev.extra_params.push((k.clone(), *v));
                        }
                    }
                    if !ev.explicit_pitch
                        && let Some((_, init_freq)) = init_params.iter().find(|(k, _)| k == "freq")
                        && init_freq.is_finite()
                        && *init_freq > 0.0
                    {
                        ev.freq_hz = init_freq.clamp(1.0, 24_000.0);
                        ev.midi_note = crate::units::cps_midi(ev.freq_hz);
                    }
                    if !ev.explicit_amp
                        && let Some((_, init_amp)) = init_params.iter().find(|(k, _)| k == "amp")
                        && init_amp.is_finite()
                    {
                        ev.amp = *init_amp;
                        ev.explicit_amp = true;
                    }
                }
                let has_explicit_amp = group.iter().any(|e| e.explicit_amp);
                let Some((preset_id, param_names)) =
                    self.register_instrument_program(&inst, true, has_explicit_amp)
                else {
                    continue;
                };
                let pat = events_to_rustel_pattern_with_finite(
                    &group,
                    loop_beats,
                    beat_offset,
                    finite,
                    |ev| Some(build_synth_hap_controls(ev, preset_id, &param_names)),
                );
                parts.push(pat);
            }
        }
        let mut keys: Vec<String> = by_instrument.keys().cloned().collect();
        keys.sort();
        for inst in keys {
            if let Some(group) = by_instrument.remove(&inst) {
                let has_explicit_amp = group.iter().any(|e| e.explicit_amp);
                let Some((preset_id, param_names)) =
                    self.register_instrument_program(&inst, mono, has_explicit_amp)
                else {
                    continue;
                };
                for ev in &group {
                    for (k, v) in &ev.extra_params {
                        if (k == "out" || k == "outBus" || k == "bus") && v.is_finite() && *v >= 0.0
                        {
                            self.program_out_buses
                                .entry(preset_id)
                                .or_default()
                                .insert(v.round() as usize);
                        }
                    }
                }
                let pat = events_to_rustel_pattern_with_finite(
                    &group,
                    loop_beats,
                    beat_offset,
                    finite,
                    |ev| Some(build_synth_hap_controls(ev, preset_id, &param_names)),
                );
                parts.push(pat);
            }
        }
        if !passthrough.is_empty() {
            parts.push(events_to_rustel_pattern_with_finite(
                &passthrough,
                loop_beats,
                beat_offset,
                finite,
                |ev| Some(build_bridge_hap_controls(ev)),
            ));
        }
        match parts.len() {
            0 => rustel_core::silence(),
            1 => parts.remove(0),
            _ => rustel_core::stack(parts),
        }
    }
}

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn is_reserved_bridge_key(k: &str) -> bool {
    k.starts_with('^')
        || matches!(
            k,
            "osc"
                | "oscport"
                | "oschost"
                | "oscpath"
                | "busport"
                | "superdirt"
                | "sc_synth"
                | "scsynth"
                | "csound"
                | "vst"
                | "vsti"
                | "midi"
                | "midiport"
                | "serialport"
        )
}

pub(super) fn build_synth_hap_controls(
    ev: &MaterializedEvent,
    preset_id: usize,
    param_names: &[String],
) -> OrderedMap {
    let mut map = OrderedMap::new();
    map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
    map.insert("note".to_owned(), Value::F64(finite_or(ev.midi_note, 60.0)));
    map.insert(
        "freq".to_owned(),
        Value::F64(finite_or(ev.freq_hz, 440.0).clamp(1.0, 24_000.0)),
    );
    map.insert(
        "gain".to_owned(),
        Value::F64(finite_or(ev.amp, 0.5).clamp(0.0, 4.0)),
    );
    if let Some(pan) = ev.pan.filter(|p| p.is_finite()) {
        // Avoid double-panning when the SynthDef already declares its own `pan`
        // control (e.g. `Pan2.ar(sig, pan)`): route native `-1..1` pan solely via
        // `_sc_p_<idx>` and carry `_sc_pan` for Post Window display.
        map.insert("_sc_pan".to_owned(), Value::F64(pan.clamp(-1.0, 1.0)));
        if !param_names.iter().any(|p| p == "pan") {
            // SuperCollider pan is -1..1; Rustel orbit pan is 0..1.
            map.insert(
                "pan".to_owned(),
                Value::F64(((pan + 1.0) * 0.5).clamp(0.0, 1.0)),
            );
        }
    }
    if let Some(legato) = ev.legato.filter(|l| l.is_finite()) {
        map.insert("legato".to_owned(), Value::F64(legato.clamp(0.005, 16.0)));
    }
    if !ev.retrigger {
        map.insert("_sc_retrig".to_owned(), Value::F64(0.0));
    }
    for (k, v) in &ev.extra_params {
        if v.is_finite()
            && let Some(idx) = param_names.iter().position(|p| p == k)
        {
            map.insert(format!("_sc_p_{idx}"), Value::F64(*v));
        }
    }
    map
}

pub(super) fn build_bridge_hap_controls(ev: &MaterializedEvent) -> OrderedMap {
    let mut map = OrderedMap::new();
    if ev.event_type == "midi" {
        map.insert(
            "midiport".to_owned(),
            Value::Str(
                ev.midi_port
                    .clone()
                    .unwrap_or_else(|| "default".to_owned())
                    .into(),
            ),
        );
        map.insert("note".to_owned(), Value::F64(finite_or(ev.midi_note, 60.0)));
        map.insert(
            "velocity".to_owned(),
            Value::F64(finite_or(ev.amp, 0.5).clamp(0.0, 1.0)),
        );
        if let Some(ch) = ev.midi_chan.filter(|c| c.is_finite()) {
            map.insert("midichan".to_owned(), Value::F64(ch.clamp(0.0, 15.0)));
        }
    } else if ev.event_type == "osc" {
        map.insert("osc".to_owned(), Value::F64(1.0));
        if let Some(host) = &ev.osc_host {
            map.insert("oschost".to_owned(), Value::Str(host.clone().into()));
        }
        if let Some(port) = ev.osc_port {
            map.insert("oscport".to_owned(), Value::F64(f64::from(port)));
        }
        // Runtime's OSC bridge routes strictly to `/dirt/play` and ignores custom paths,
        // and user extra parameters must never overwrite routing keys.
        for (k, v) in &ev.extra_params {
            if v.is_finite() && !is_reserved_bridge_key(k) {
                map.insert(k.clone(), Value::F64(*v));
            }
        }
    }
    map
}
