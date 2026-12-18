use super::*;

impl ProgramCompiler {
    pub(super) fn eval_synth_ctor(
        &mut self,
        args: &[Arg],
        default_action: AddAction,
        target_first: bool,
        span: Span,
    ) -> Result<TopVal, Diagnostic> {
        // In SuperCollider:
        //   `Synth(\defName, args, target, addAction)` and `Synth.new(...)`
        //   `Synth.head(target, \defName, args)` / `.tail` / `.before` / `.after`
        let (synth_name, mut params, target_id, action) = if target_first {
            let target_id = args.first().and_then(|a| self.extract_node_id(&a.value));
            let synth_name = args
                .get(1)
                .and_then(|a| self.eval_sym_or_str(&a.value))
                .unwrap_or_else(|| "default".to_owned());
            let params = if let Some(arr_arg) = args.get(2) {
                self.parse_param_array(&arr_arg.value)?
            } else {
                Vec::new()
            };
            (synth_name, params, target_id, default_action)
        } else {
            let synth_name = args
                .first()
                .and_then(|a| self.eval_sym_or_str(&a.value))
                .unwrap_or_else(|| "default".to_owned());
            let params = if let Some(arr_arg) = args.get(1) {
                self.parse_param_array(&arr_arg.value)?
            } else {
                Vec::new()
            };
            let target_id = args.get(2).and_then(|a| self.extract_node_id(&a.value));
            let action = args
                .get(3)
                .and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) => Some(AddAction::from_symbol(s)),
                    _ => None,
                })
                .unwrap_or(default_action);
            (synth_name, params, target_id, action)
        };
        let def = self
            .synth_defs
            .get(&synth_name)
            .cloned()
            .unwrap_or_else(|| self.default_synth_def());
        // Preserve SynthDef default `|freq = 300|` on persistent Synths when `freq` is not passed.
        if !params.iter().any(|(k, _)| k == "freq")
            && let Some((_, default_freq)) = def.controls.iter().find(|(k, _)| k == "freq")
        {
            params.push(("freq".to_owned(), *default_freq));
        }
        let id = self
            .server
            .create_synth(synth_name.clone(), def.graph, params, target_id, action);
        self.post(format!("-> Synth('{synth_name}' : {id})"));
        self.push_span(span);
        Ok(TopVal::Synth {
            id,
            name: synth_name,
        })
    }

    pub(super) fn parse_param_array(
        &mut self,
        expr: &Expr,
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        let ExprKind::Array(items) = &expr.kind else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < items.len() {
            if let Some(k) = self.eval_sym_or_str(&items[i])
                && let Some(v) = self.eval_top_value(&items[i + 1])?.as_num()
            {
                out.push((k, v));
            }
            i += 2;
        }
        Ok(out)
    }

    pub(super) fn parse_param_pairs(
        &mut self,
        args: &[Arg],
    ) -> Result<Vec<(String, f64)>, Diagnostic> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < args.len() {
            if let Some(k) = self.eval_sym_or_str(&args[i].value)
                && let Some(v) = self.eval_top_value(&args[i + 1].value)?.as_num()
            {
                out.push((k, v));
            }
            i += 2;
        }
        Ok(out)
    }

    pub(super) fn extract_node_id(&self, expr: &Expr) -> Option<usize> {
        match &expr.kind {
            ExprKind::Ident(n) => match self.vars.get(n) {
                Some(TopVal::Group(g)) => Some(g.id),
                Some(TopVal::Synth { id, .. }) => Some(*id),
                _ => None,
            },
            ExprKind::EnvVar(n) => match self.env_vars.get(n) {
                Some(TopVal::Group(g)) => Some(g.id),
                Some(TopVal::Synth { id, .. }) => Some(*id),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn extract_ndef_name(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("Ndef") => {
                args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                })
            }
            ExprKind::EnvVar(name)
                if self.jit.proxy_space_active
                    && !matches!(
                        self.env_vars.get(name),
                        Some(TopVal::EventPattern(_) | TopVal::RoutineEvents(_))
                    ) =>
            {
                Some(name.clone())
            }
            _ => None,
        }
    }

    pub(super) fn extract_pdef_name(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Call { callee, args }
                if matches!(ident_name(callee), Some("Pdef") | Some("Pbindef")) =>
            {
                args.first().and_then(|a| match &a.value.kind {
                    ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    pub(super) fn eval_sym_or_str(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Symbol(s) | ExprKind::String(s) => Some(s.clone()),
            ExprKind::Ident(n) => self
                .vars
                .get(n)
                .and_then(TopVal::as_str_or_sym)
                .map(str::to_owned),
            ExprKind::EnvVar(n) => self
                .env_vars
                .get(n)
                .and_then(TopVal::as_str_or_sym)
                .map(str::to_owned),
            _ => None,
        }
    }

    pub(super) fn try_compile_synthdef(
        &mut self,
        expr: &Expr,
    ) -> Result<Option<SynthDef>, Diagnostic> {
        match &expr.kind {
            ExprKind::Call { callee, args } if ident_name(callee) == Some("SynthDef") => {
                self.compile_synthdef_args(args, expr.span)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } if ident_name(receiver) == Some("SynthDef") && method == "new" => {
                self.compile_synthdef_args(args, expr.span)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn compile_synthdef_args(
        &mut self,
        args: &[Arg],
        span: Span,
    ) -> Result<Option<SynthDef>, Diagnostic> {
        let Some(name_arg) = args.first() else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a symbol name".to_owned(),
                offset: Some(span.start),
            });
        };
        let name = self
            .eval_sym_or_str(&name_arg.value)
            .or_else(|| match self.eval_top_value(&name_arg.value).ok()? {
                TopVal::Sym(s) | TopVal::Str(s) => Some(s),
                _ => None,
            })
            .ok_or_else(|| Diagnostic {
                message: "supercollider: SynthDef name must be a symbol or string".to_owned(),
                offset: Some(name_arg.span.start),
            })?;
        let Some(func_arg) = args.get(1) else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef requires a UGen function block".to_owned(),
                offset: Some(span.start),
            });
        };
        let ExprKind::Block { params, body } = &func_arg.value.kind else {
            return Err(Diagnostic {
                message: "supercollider: SynthDef body must be a `{ ... }` function block"
                    .to_owned(),
                offset: Some(func_arg.span.start),
            });
        };
        let imported = self.export_imported_vars();
        let graph = compile_synthdef_block(
            params,
            body,
            func_arg.span,
            &imported,
            &mut self.server,
            &mut self.rng,
        )?;
        let controls = params
            .iter()
            .map(|p| {
                let default = p
                    .default
                    .as_ref()
                    .and_then(|e| self.eval_top_value(e).ok())
                    .and_then(|v| v.as_num())
                    .unwrap_or(match p.name.as_str() {
                        "freq" => 440.0,
                        "amp" => 0.25,
                        "gate" => 1.0,
                        "rq" => 0.3,
                        "cutoff" => 1200.0,
                        _ => 0.0,
                    });
                (p.name.clone(), default)
            })
            .collect();
        Ok(Some(SynthDef {
            name,
            controls,
            graph,
        }))
    }
}
