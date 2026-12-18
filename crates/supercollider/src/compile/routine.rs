use super::*;

impl ProgramCompiler {
    pub(super) fn unroll_prout_values(&mut self, expr: &Expr) -> (Vec<PatVal>, bool) {
        let ExprKind::Block { body, .. } = &expr.kind else {
            return (Vec::new(), false);
        };
        let Ok(saved_vars) = self.snapshot_vars(expr.span) else {
            return (Vec::new(), false);
        };
        let mut out = Vec::new();
        let mut looped = false;
        self.collect_yields(body, &mut out, &mut looped, 0);
        self.vars = saved_vars;
        (out, looped)
    }

    pub(super) fn collect_yields(
        &mut self,
        stmts: &[Stmt],
        out: &mut Vec<PatVal>,
        looped: &mut bool,
        depth: usize,
    ) {
        if depth > 16 || out.len() >= 128 || self.eval_steps > MAX_EVAL_STEPS {
            return;
        }
        for s in stmts {
            self.eval_steps = self.eval_steps.saturating_add(1);
            if out.len() >= 128 || self.eval_steps > MAX_EVAL_STEPS {
                return;
            }
            match s {
                Stmt::VarDecl { bindings, .. } => {
                    for (name, init) in bindings {
                        let v = init
                            .as_ref()
                            .and_then(|e| self.eval_top_value(e).ok())
                            .unwrap_or(TopVal::Num(0.0));
                        self.vars.insert(name.clone(), v);
                    }
                }
                Stmt::Expr(e) => match &e.kind {
                    ExprKind::Assign {
                        target: AssignTarget::Ident(name),
                        value,
                    } => {
                        if let Ok(v) = self.eval_top_value(value) {
                            self.vars.insert(name.clone(), v);
                        }
                    }
                    ExprKind::MethodCall {
                        receiver,
                        method,
                        args,
                    } => match method.as_str() {
                        "yield" => {
                            if let Ok(v) = self.eval_top_value(receiver) {
                                out.push(top_val_to_pat_val(v));
                            }
                        }
                        "do" => {
                            let items: Vec<TopVal> = match self.eval_top_value(receiver) {
                                Ok(TopVal::Num(n)) => (0..(n.clamp(0.0, 64.0) as usize))
                                    .map(|i| TopVal::Num(i as f64))
                                    .collect(),
                                Ok(TopVal::Array(arr)) => arr.into_iter().take(64).collect(),
                                _ => Vec::new(),
                            };
                            if let Some(b) = args.first()
                                && let ExprKind::Block { params, body } = &b.value.kind
                            {
                                for (i, item) in items.into_iter().enumerate() {
                                    if let Some(p0) = params.first() {
                                        self.vars.insert(p0.name.clone(), item);
                                    }
                                    if let Some(p1) = params.get(1) {
                                        self.vars.insert(p1.name.clone(), TopVal::Num(i as f64));
                                    }
                                    self.collect_yields(body, out, looped, depth + 1);
                                    if out.len() >= 128 {
                                        break;
                                    }
                                }
                            }
                        }
                        "loop" => {
                            if let ExprKind::Block { body, .. } = &receiver.kind {
                                *looped = true;
                                for _ in 0..16 {
                                    self.collect_yields(body, out, looped, depth + 1);
                                    if out.len() >= 128 {
                                        break;
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    ExprKind::Call { callee, args } if ident_name(callee) == Some("loop") => {
                        if let Some(b) = args.first()
                            && let ExprKind::Block { body, .. } = &b.value.kind
                        {
                            *looped = true;
                            for _ in 0..16 {
                                self.collect_yields(body, out, looped, depth + 1);
                                if out.len() >= 128 {
                                    break;
                                }
                            }
                        }
                    }
                    _ => {}
                },
            }
        }
    }

    /// Unroll a SuperCollider `Routine` / `Task` / `fork` / `Tdef` block into
    /// timed [`MaterializedEvent`]s (`Synth(...)`, `(freq: ...).play`, `wait`).
    pub(super) fn unroll_routine_block(
        &mut self,
        stmts: &[Stmt],
        span: Span,
    ) -> Result<Vec<MaterializedEvent>, Diagnostic> {
        let mut events = Vec::new();
        let mut beat = 0.0_f64;
        let saved_vars = self.snapshot_vars(span)?;
        let res = self.exec_routine_stmts(stmts, &mut beat, &mut events, 0, span);
        self.vars = saved_vars;
        res?;
        Ok(events)
    }

    pub(super) fn exec_routine_stmts(
        &mut self,
        stmts: &[Stmt],
        beat: &mut f64,
        events: &mut Vec<MaterializedEvent>,
        depth: usize,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        if depth > 8 || events.len() >= MAX_ROUTINE_STEPS || !beat.is_finite() || *beat >= 16.0 {
            return Ok(TopVal::Nil);
        }
        let mut last_val = TopVal::Nil;
        let stmt_count = stmts.len();
        for (stmt_idx, stmt) in stmts.iter().enumerate() {
            let is_last = stmt_idx + 1 == stmt_count;
            last_val = TopVal::Nil;
            self.bump_step(span)?;
            if events.len() >= MAX_ROUTINE_STEPS || *beat >= 16.0 {
                break;
            }
            match stmt {
                Stmt::VarDecl { bindings, .. } => {
                    for (name, init) in bindings {
                        if let Some(e) = init
                            && let Some(ev_idx) = self.try_routine_synth_expr(e, *beat, events)?
                        {
                            self.vars
                                .insert(name.clone(), TopVal::Sym(format!("__rs_{ev_idx}")));
                            continue;
                        }
                        let v = match init {
                            Some(e) => self.eval_top_value(e)?,
                            None => TopVal::Num(0.0),
                        };
                        self.vars.insert(name.clone(), v);
                    }
                }
                Stmt::Expr(expr) => match &expr.kind {
                    ExprKind::Assign {
                        target: AssignTarget::Ident(name),
                        value,
                    } => {
                        if let Some(ev_idx) = self.try_routine_synth_expr(value, *beat, events)? {
                            self.vars
                                .insert(name.clone(), TopVal::Sym(format!("__rs_{ev_idx}")));
                        } else {
                            let v = self.eval_top_value(value)?;
                            self.vars.insert(name.clone(), v);
                        }
                    }
                    ExprKind::Assign {
                        target: AssignTarget::EnvVar(name),
                        value,
                    } => {
                        if let Some(ev_idx) = self.try_routine_synth_expr(value, *beat, events)? {
                            self.env_vars
                                .insert(name.clone(), TopVal::Sym(format!("__rs_{ev_idx}")));
                        } else {
                            let v = self.eval_top_value(value)?;
                            self.env_vars.insert(name.clone(), v);
                        }
                    }
                    ExprKind::Call { callee, args } => match ident_name(callee) {
                        Some("Synth") => {
                            let ev = self.routine_synth_event(args, *beat)?;
                            events.push(ev);
                        }
                        Some("loop") => {
                            if let Some(b) = args.first()
                                && let ExprKind::Block { body, .. } = &b.value.kind
                            {
                                for _ in 0..32 {
                                    let before = *beat;
                                    self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                                    if (*beat - before).abs() < 1e-6 || *beat >= 16.0 {
                                        break;
                                    }
                                }
                            }
                        }
                        Some("if") => {
                            let cond = args
                                .first()
                                .map(|a| self.eval_top_value(&a.value))
                                .transpose()?
                                .is_some_and(|v| v.as_bool());
                            let branch = if cond { args.get(1) } else { args.get(2) };
                            if let Some(b) = branch
                                && let ExprKind::Block { body, .. } = &b.value.kind
                            {
                                self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                            }
                        }
                        Some("switch") => {
                            if let Some(target_arg) = args.first() {
                                let target = self.eval_top_value(&target_arg.value)?;
                                let mut k = 1;
                                while k + 1 < args.len() {
                                    let case_val = self.eval_top_value(&args[k].value)?;
                                    let matched = match (&target, &case_val) {
                                        (TopVal::Num(a), TopVal::Num(b)) => (a - b).abs() < 1e-9,
                                        (TopVal::Sym(a), TopVal::Sym(b)) => a == b,
                                        (TopVal::Str(a), TopVal::Str(b)) => a == b,
                                        _ => false,
                                    };
                                    if matched {
                                        if let ExprKind::Block { body, .. } =
                                            &args[k + 1].value.kind
                                        {
                                            self.exec_routine_stmts(
                                                body,
                                                beat,
                                                events,
                                                depth + 1,
                                                span,
                                            )?;
                                        }
                                        break;
                                    }
                                    k += 2;
                                }
                            }
                        }
                        _ => {}
                    },
                    ExprKind::MethodCall {
                        receiver,
                        method,
                        args,
                    } => match method.as_str() {
                        "postln" | "post" | "postcs" => {
                            let val = self.eval_top_value(receiver)?;
                            if !self.post_full() {
                                self.post(val.format_post());
                            }
                        }
                        "postf" => {
                            if !self.post_full()
                                && let Some(fmt) = self.eval_sym_or_str(receiver)
                            {
                                let formatted = self.format_postf(&fmt, args, span)?;
                                self.post(formatted);
                            }
                        }
                        "wait" | "yield" => {
                            let dt = self
                                .eval_top_value(receiver)?
                                .as_num()
                                .filter(|v| v.is_finite())
                                .unwrap_or(0.25)
                                .clamp(0.01, 1_024.0);
                            if let Some(last) = events.last_mut()
                                && (last.start_beat - *beat).abs() < 1e-6
                            {
                                last.dur_beats = dt;
                            }
                            *beat += dt;
                        }
                        "play" => {
                            if matches!(receiver.kind, ExprKind::Block { .. }) {
                                let _ = self.emit_playable(receiver, span, None);
                            } else if let TopVal::Event(map) = self.eval_top_value(receiver)? {
                                for mut ev in self.event_map_to_materialized_list(&map) {
                                    if events.len() >= MAX_ROUTINE_STEPS {
                                        break;
                                    }
                                    ev.start_beat += *beat;
                                    events.push(ev);
                                }
                            } else if let Ok(spec) = self.compile_event_pattern(receiver, 0) {
                                let target = spec.max_dur.unwrap_or(4.0);
                                let (evs, _, _) =
                                    materialize_event_pattern_ex(&spec, target, &mut self.pat_rng);
                                for mut ev in evs {
                                    if events.len() >= MAX_ROUTINE_STEPS {
                                        break;
                                    }
                                    ev.start_beat += *beat;
                                    events.push(ev);
                                }
                            }
                        }
                        "sched" | "schedAbs" => {
                            let delta = args
                                .first()
                                .and_then(|a| self.eval_top_value(&a.value).ok())
                                .and_then(|v| v.as_num())
                                .filter(|v| v.is_finite())
                                .unwrap_or(0.0)
                                .max(0.0);
                            if let Some(b) = args.get(1)
                                && let ExprKind::Block { body, .. } = &b.value.kind
                            {
                                let mut sub_beat = *beat + delta;
                                self.exec_routine_stmts(
                                    body,
                                    &mut sub_beat,
                                    events,
                                    depth + 1,
                                    span,
                                )?;
                            }
                        }
                        "bind" => {
                            if let Some(b) = args.first()
                                && let ExprKind::Block { body, .. } = &b.value.kind
                            {
                                self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                            }
                        }
                        "if" => {
                            let cond = self.eval_top_value(receiver)?.as_bool();
                            let branch = if cond { args.first() } else { args.get(1) };
                            if let Some(b) = branch
                                && let ExprKind::Block { body, .. } = &b.value.kind
                            {
                                self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                            }
                        }
                        "put" => {
                            if let (Some(idx_arg), Some(val_arg)) = (args.first(), args.get(1)) {
                                let idx_val = self.eval_top_value(&idx_arg.value)?;
                                let v = self.eval_top_value(&val_arg.value)?;
                                let val_weight = top_val_weight(&v);
                                let val_depth = top_val_depth(&v);
                                let slot = match &receiver.kind {
                                    ExprKind::Ident(n) => self.vars.get_mut(n),
                                    ExprKind::EnvVar(n) => self.env_vars.get_mut(n),
                                    _ => None,
                                };
                                if let Some(TopVal::Array(arr)) = slot
                                    && let Some(idx) = checked_array_index(&idx_val, arr.len())
                                {
                                    let cur_weight: usize = arr.iter().fold(1usize, |acc, item| {
                                        acc.saturating_add(top_val_weight(item))
                                    });
                                    let old_weight = top_val_weight(&arr[idx]);
                                    let new_weight = cur_weight
                                        .saturating_sub(old_weight)
                                        .saturating_add(val_weight);
                                    Self::ensure_weight(new_weight, 1, span)?;
                                    Self::ensure_depth(val_depth.saturating_add(1), span)?;
                                    arr[idx] = v;
                                }
                            }
                        }
                        "set" => {
                            if let TopVal::Sym(tag) = self.eval_top_value(receiver)?
                                && let Some(rest) = tag.strip_prefix("__rs_")
                                && let Ok(idx) = rest.parse::<usize>()
                                && idx < events.len()
                            {
                                let prev_start = events[idx].start_beat;
                                events[idx].dur_beats = (*beat - prev_start).max(0.05);
                                let mut next_ev = events[idx].clone();
                                next_ev.start_beat = *beat;
                                next_ev.dur_beats = 0.5;
                                let mut i = 0;
                                while i + 1 < args.len() {
                                    if let Some(k) = self.eval_sym_or_str(&args[i].value)
                                        && let Some(val) = self
                                            .eval_top_value(&args[i + 1].value)?
                                            .as_num()
                                            .filter(|v| v.is_finite())
                                    {
                                        match k.as_str() {
                                            "freq" => {
                                                next_ev.freq_hz = val.clamp(8.0, 20_000.0);
                                                next_ev.midi_note =
                                                    crate::units::cps_midi(next_ev.freq_hz);
                                            }
                                            "midinote" => {
                                                let midi = val.clamp(-24.0, 140.0);
                                                next_ev.midi_note = midi;
                                                next_ev.freq_hz = (440.0
                                                    * libm::pow(2.0, (midi - 69.0) / 12.0))
                                                .clamp(8.0, 20_000.0);
                                            }
                                            "amp" => {
                                                next_ev.amp = val.max(0.0);
                                                next_ev.explicit_amp = true;
                                            }
                                            "pan" => {
                                                next_ev.pan = Some(val.clamp(-1.0, 1.0));
                                            }
                                            _ => {
                                                if let Some(slot) = next_ev
                                                    .extra_params
                                                    .iter_mut()
                                                    .find(|(ek, _)| ek == &k)
                                                {
                                                    slot.1 = val;
                                                } else if next_ev.extra_params.len() < 128 {
                                                    next_ev.extra_params.push((k, val));
                                                }
                                            }
                                        }
                                    }
                                    i += 2;
                                }
                                let new_idx = events.len();
                                events.push(next_ev);
                                match &receiver.kind {
                                    ExprKind::Ident(n) => {
                                        self.vars.insert(
                                            n.clone(),
                                            TopVal::Sym(format!("__rs_{new_idx}")),
                                        );
                                    }
                                    ExprKind::EnvVar(n) => {
                                        self.env_vars.insert(
                                            n.clone(),
                                            TopVal::Sym(format!("__rs_{new_idx}")),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "release" | "free" => {
                            if let TopVal::Sym(tag) = self.eval_top_value(receiver)?
                                && let Some(rest) = tag.strip_prefix("__rs_")
                                && let Ok(idx) = rest.parse::<usize>()
                                && idx < events.len()
                            {
                                let prev_start = events[idx].start_beat;
                                events[idx].dur_beats = (*beat - prev_start).max(0.05);
                            }
                        }
                        "sendMsg" | "sendBundle" => {
                            let recv = self.eval_top_value(receiver)?;
                            if method == "sendMsg"
                                && let TopVal::NetAddr(addr) = recv
                            {
                                let path = args
                                    .first()
                                    .and_then(|a| self.eval_sym_or_str(&a.value))
                                    .unwrap_or_else(|| "/rustel".to_owned());
                                let mut ev = MaterializedEvent {
                                    start_beat: *beat,
                                    dur_beats: 0.25,
                                    event_type: "osc".to_owned(),
                                    osc_host: Some(addr.host),
                                    osc_port: Some(addr.port),
                                    osc_path: Some(path),
                                    ..MaterializedEvent::default()
                                };
                                for (i, a) in args.iter().skip(1).take(128).enumerate() {
                                    if let Some(n) = self
                                        .eval_top_value(&a.value)?
                                        .as_num()
                                        .filter(|v| v.is_finite())
                                    {
                                        ev.extra_params.push((format!("arg{i}"), n));
                                    }
                                }
                                events.push(ev);
                            } else {
                                // `s.sendMsg("/s_new", inst, ...)` or `s.sendBundle(lat, [\s_new, inst, ...])`
                                let msg_items: Vec<TopVal> = if method == "sendBundle" {
                                    args.get(1)
                                        .and_then(|a| self.eval_top_value(&a.value).ok())
                                        .map(|v| match v {
                                            TopVal::Array(items) => items,
                                            other => vec![other],
                                        })
                                        .unwrap_or_default()
                                } else {
                                    args.iter()
                                        .filter_map(|a| self.eval_top_value(&a.value).ok())
                                        .collect()
                                };
                                let cmd = msg_items.first().and_then(|v| match v {
                                    TopVal::Sym(s) | TopVal::Str(s) => Some(s.as_str()),
                                    _ => None,
                                });
                                if matches!(cmd, Some("/s_new" | "s_new"))
                                    && let Some(inst) = msg_items.get(1).and_then(|v| match v {
                                        TopVal::Sym(s) | TopVal::Str(s) => Some(s.clone()),
                                        _ => None,
                                    })
                                {
                                    let mut ev = MaterializedEvent {
                                        start_beat: *beat,
                                        dur_beats: 0.5,
                                        instrument: inst,
                                        ..MaterializedEvent::default()
                                    };
                                    let mut i = 5;
                                    while i + 1 < msg_items.len() {
                                        if let (TopVal::Sym(k) | TopVal::Str(k), Some(val)) = (
                                            &msg_items[i],
                                            msg_items[i + 1].as_num().filter(|v| v.is_finite()),
                                        ) {
                                            match k.as_str() {
                                                "freq" => {
                                                    ev.freq_hz = val.clamp(8.0, 20_000.0);
                                                    ev.midi_note =
                                                        crate::units::cps_midi(ev.freq_hz);
                                                }
                                                "amp" => {
                                                    ev.amp = val.max(0.0);
                                                    ev.explicit_amp = true;
                                                }
                                                "pan" => ev.pan = Some(val.clamp(-1.0, 1.0)),
                                                _ if ev.extra_params.len() < 128 => {
                                                    ev.extra_params.push((k.clone(), val));
                                                }
                                                _ => {}
                                            }
                                        }
                                        i += 2;
                                    }
                                    events.push(ev);
                                }
                            }
                        }
                        "do" => {
                            let recv = self.eval_top_value(receiver)?;
                            let items: Vec<TopVal> = match recv {
                                TopVal::Num(n) => (0..(n.clamp(0.0, 64.0) as usize))
                                    .map(|i| TopVal::Num(i as f64))
                                    .collect(),
                                TopVal::Array(arr) => arr,
                                _ => Vec::new(),
                            };
                            if let Some(b) = args.first()
                                && let ExprKind::Block { params, body } = &b.value.kind
                            {
                                for (idx, item) in items.into_iter().enumerate() {
                                    if let Some(p0) = params.first() {
                                        self.vars.insert(p0.name.clone(), item);
                                    }
                                    if let Some(p1) = params.get(1) {
                                        self.vars.insert(p1.name.clone(), TopVal::Num(idx as f64));
                                    }
                                    self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                                    if *beat >= 16.0 || events.len() >= MAX_ROUTINE_STEPS {
                                        break;
                                    }
                                }
                            }
                        }
                        "loop" => {
                            if let ExprKind::Block { body, .. } = &receiver.kind {
                                for _ in 0..32 {
                                    let before = *beat;
                                    self.exec_routine_stmts(body, beat, events, depth + 1, span)?;
                                    if (*beat - before).abs() < 1e-6 || *beat >= 16.0 {
                                        break;
                                    }
                                }
                            }
                        }
                        "new" if ident_name(receiver) == Some("Synth") => {
                            let ev = self.routine_synth_event(args, *beat)?;
                            events.push(ev);
                        }
                        "head" | "tail" | "before" | "after"
                            if ident_name(receiver) == Some("Synth") =>
                        {
                            let synth_args = if args.len() > 1 { &args[1..] } else { args };
                            let ev = self.routine_synth_event(synth_args, *beat)?;
                            events.push(ev);
                        }
                        _ => {
                            if is_last {
                                last_val = self.eval_top_value(expr).unwrap_or(TopVal::Nil);
                            }
                        }
                    },
                    _ => {
                        if is_last {
                            last_val = self.eval_top_value(expr).unwrap_or(TopVal::Nil);
                        }
                    }
                },
            }
        }
        Ok(last_val)
    }

    pub(super) fn try_routine_synth_expr(
        &mut self,
        expr: &Expr,
        beat: f64,
        events: &mut Vec<MaterializedEvent>,
    ) -> Result<Option<usize>, Diagnostic> {
        let synth_args: Option<&[Arg]> = match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Synth") => Some(args),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("Synth") && method == "new" => Some(args),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("Synth")
                && matches!(method.as_str(), "head" | "tail" | "before" | "after") =>
            {
                Some(if args.len() > 1 { &args[1..] } else { args })
            }
            _ => None,
        };
        if let Some(args) = synth_args {
            let ev = self.routine_synth_event(args, beat)?;
            let idx = events.len();
            events.push(ev);
            return Ok(Some(idx));
        }
        Ok(None)
    }

    pub(super) fn routine_synth_event(
        &mut self,
        args: &[Arg],
        beat: f64,
    ) -> Result<MaterializedEvent, Diagnostic> {
        let inst = args
            .first()
            .and_then(|a| self.eval_sym_or_str(&a.value))
            .unwrap_or_else(|| "default".to_owned());
        let params = if let Some(arr_arg) = args.get(1) {
            self.parse_param_array(&arr_arg.value)?
        } else {
            Vec::new()
        };
        let mut ev = MaterializedEvent {
            start_beat: beat,
            dur_beats: 0.5,
            instrument: inst,
            ..MaterializedEvent::default()
        };
        for (k, v) in params {
            if !v.is_finite() {
                continue;
            }
            match k.as_str() {
                "freq" if v > 0.0 => {
                    ev.freq_hz = v.clamp(8.0, 20_000.0);
                    ev.midi_note = crate::units::cps_midi(ev.freq_hz);
                    ev.explicit_pitch = true;
                }
                "midinote" => {
                    let midi = v.clamp(-24.0, 140.0);
                    ev.midi_note = midi;
                    ev.freq_hz =
                        (440.0 * libm::pow(2.0, (midi - 69.0) / 12.0)).clamp(8.0, 20_000.0);
                    ev.explicit_pitch = true;
                }
                "amp" => {
                    ev.amp = v.max(0.0);
                    ev.explicit_amp = true;
                }
                "db" => {
                    ev.amp = libm::pow(10.0, v.clamp(-120.0, 24.0) / 20.0);
                    ev.explicit_amp = true;
                }
                "pan" => ev.pan = Some(v.clamp(-1.0, 1.0)),
                "sustain" | "legato" => ev.legato = Some(v.clamp(0.0, 64.0)),
                _ if ev.extra_params.len() < 128 => ev.extra_params.push((k, v)),
                _ => {}
            }
        }
        Ok(ev)
    }

    pub(super) fn event_map_to_materialized_list(
        &self,
        map: &HashMap<String, TopVal>,
    ) -> Vec<MaterializedEvent> {
        let pat_map: HashMap<String, PatVal> = map
            .iter()
            .map(|(k, v)| (k.clone(), top_val_to_pat_val(v.clone())))
            .collect();
        let base = self.event_map_to_materialized_with_pat(map, &pat_map);
        if base.is_rest {
            return vec![base];
        }
        let pitches = crate::pattern::resolve_event_pitches(&pat_map);
        let strum = map
            .get("strum")
            .and_then(TopVal::as_num)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 64.0);
        if pitches.len() <= 1 {
            let mut single = base;
            if let Some(&(hz, midi)) = pitches.first() {
                single.freq_hz = hz;
                single.midi_note = midi;
            }
            return vec![single];
        }
        pitches
            .into_iter()
            .take(MAX_ROUTINE_STEPS)
            .enumerate()
            .map(|(i, (hz, midi))| {
                let mut ev = base.clone();
                ev.freq_hz = hz;
                ev.midi_note = midi;
                ev.start_beat += (i as f64) * strum;
                ev
            })
            .collect()
    }

    fn event_map_to_materialized_with_pat(
        &self,
        map: &HashMap<String, TopVal>,
        pat_map: &HashMap<String, PatVal>,
    ) -> MaterializedEvent {
        let mut ev = MaterializedEvent::default();
        if let Some(inst) = map.get("instrument").and_then(TopVal::as_str_or_sym) {
            ev.instrument = inst.to_owned();
        }
        if let Some(t) = map.get("type").and_then(TopVal::as_str_or_sym) {
            ev.event_type = t.to_owned();
        }
        if let Some(d) = map
            .get("dur")
            .and_then(TopVal::as_num)
            .filter(|v| v.is_finite())
        {
            ev.dur_beats = d.clamp(0.05, 1_024.0);
        }
        if ev.event_type == "rest"
            || ["dur", "freq", "midinote", "note", "degree"]
                .iter()
                .any(|k| pat_map.get(*k).is_some_and(PatVal::is_rest))
        {
            ev.is_rest = true;
        }
        ev.explicit_pitch = ["freq", "midinote", "note", "degree"]
            .iter()
            .any(|k| pat_map.contains_key(*k));
        if let Some(a) = map
            .get("amp")
            .and_then(TopVal::as_num)
            .filter(|v| v.is_finite())
        {
            ev.amp = a.max(0.0);
            ev.explicit_amp = true;
        } else if let Some(db) = map
            .get("db")
            .and_then(TopVal::as_num)
            .filter(|v| v.is_finite())
        {
            ev.amp = libm::pow(10.0, db.clamp(-120.0, 24.0) / 20.0);
            ev.explicit_amp = true;
        }
        if let Some(p) = map
            .get("pan")
            .and_then(TopVal::as_num)
            .filter(|v| v.is_finite())
        {
            ev.pan = Some(p.clamp(-1.0, 1.0));
        }
        if let Some((hz, midi)) = crate::pattern::resolve_event_pitches(pat_map)
            .into_iter()
            .next()
        {
            ev.freq_hz = hz;
            ev.midi_note = midi;
        }
        for (k, v) in map {
            if matches!(
                k.as_str(),
                "instrument"
                    | "type"
                    | "dur"
                    | "amp"
                    | "db"
                    | "pan"
                    | "freq"
                    | "midinote"
                    | "note"
                    | "degree"
                    | "scale"
                    | "tuning"
                    | "stepsPerOctave"
                    | "octave"
                    | "root"
                    | "mtranspose"
                    | "gtranspose"
                    | "ctranspose"
                    | "harmonic"
                    | "detune"
            ) {
                continue;
            }
            if let Some(n) = v.as_num().filter(|v| v.is_finite()) {
                ev.extra_params.push((k.clone(), n));
            }
        }
        ev.extra_params.sort_by(|a, b| a.0.cmp(&b.0));
        ev.extra_params.truncate(128);
        ev
    }
}

pub(super) fn infer_callback_target(expr: &Expr) -> (Option<String>, Option<String>) {
    let ExprKind::Block { body, .. } = &expr.kind else {
        return (None, None);
    };
    for stmt in body {
        let Stmt::Expr(e) = stmt else {
            continue;
        };
        match &e.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Synth") => {
                if let Some(a0) = args.first()
                    && let ExprKind::Symbol(name) | ExprKind::String(name) = &a0.value.kind
                {
                    return (Some(name.clone()), None);
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if method == "set" => {
                let target = match &receiver.kind {
                    ExprKind::Call { callee, args: ca } if ident_name(callee) == Some("Ndef") => {
                        ca.first().and_then(|a| match &a.value.kind {
                            ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                            _ => None,
                        })
                    }
                    ExprKind::EnvVar(name) | ExprKind::Ident(name) => Some(name.clone()),
                    _ => None,
                };
                let param = args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                });
                return (target, param);
            }
            _ => {}
        }
    }
    (None, None)
}
