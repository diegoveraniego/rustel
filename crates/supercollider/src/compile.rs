//! SuperCollider (`sclang`) program compiler producing native [`ScProgramSpec`]
//! DSP engines, [`rustel_core::Pattern`] event streams, [`BufferRequest`]s, and
//! MIDI/OSC bridge registrations.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rustel_core::{OrderedMap, Pattern, Value};

use crate::ast::{
    Arg, AssignTarget, BinOp, CompClause, Expr, ExprKind, Param, Program, Stmt, UnaryOp,
};
use crate::dsp::{PersistentNodeSpec, ScProgramSpec};
use crate::jitlib::{
    JitState, MAX_BRIDGE_DEFS, MAX_JIT_ENTRIES, MidiDefKind, MidiDefSpec, MidiOutHandle,
    NDEF_ORDER_BASE, NetAddrHandle, OscDefSpec,
};
use crate::lexer::{Diagnostic, Span};
use crate::pattern::{
    EventPatternSpec, MAX_PAT_VAL_DEPTH, MAX_PAT_VAL_WEIGHT, MAX_PATTERN_PAIRS,
    MAX_PATTERN_STREAM_NODES, MAX_STREAM_DEPTH, MAX_STREAM_NODES, MaterializedEvent, PatFn, PatRng,
    PatVal, StreamBinOp, UnaryStreamOp, ValueStream, charge_pat_val,
    events_to_rustel_pattern_with_finite, fraction_from_f64, materialize_event_pattern_ex,
};
use crate::server::{
    AddAction, BufferRequest, BusHandle, GroupHandle, MAX_PERSISTENT_NODES, MAX_SCHEDULED_EVENTS,
    MAX_WAVETABLE_HARMONICS, NodeState, ScScale, ScTuning, ServerState, clump, flop, lace, mirror,
    pyramid, scramble,
};
use crate::ugen::{BusOutMode, Rate, SynthDef, SynthGraph, UgenOp};
use crate::ugen_compile::{
    DetRng, ImportedVal, compile_filter_block, compile_synthdef_block, compile_ugen_block,
    ident_name,
};

/// Cap on recursive playable-expression resolution (`a = a; a.play`, `Pdef` chains).
const MAX_PLAYABLE_DEPTH: usize = 32;
/// Cap on cumulative array/list elements built during compile-time evaluation.
pub(crate) const MAX_EVAL_VALUES: usize = 8_192;
/// Cap on structural nesting depth of compile-time values (`Array`, `Event`, `Closure`, `Composed`).
pub(crate) const MAX_VALUE_DEPTH: usize = 32;
/// Cap on byte length of strings produced during compile-time evaluation.
pub(crate) const MAX_STRING_BYTES: usize = 64 * 1024;
/// Cap on byte length of a single line emitted into the Post Window.
const MAX_POST_LINE_BYTES: usize = 4_096;
/// Cap on cumulative compile-time value-weight allocations/clones per compilation.
const MAX_CUMULATIVE_VALUES: usize = 262_144;
/// Cap on distinct `SynthDef`s registered per compilation.
const MAX_SYNTH_DEFS: usize = 64;
/// Cap on distinct compiled `ScProgramSpec`s emitted per compilation.
const MAX_PROGRAMS: usize = 96;
/// Cap on top-level stacked playable lanes per compilation.
const MAX_LANES: usize = 128;
/// Cap on cumulative leaf pattern layers in a single `Ppar`/`Ptpar`/`Pspawner` tree.
const MAX_PLAYABLE_LAYERS: usize = 256;
/// Cap on materialized events combined inside `Pseq`/`Pn`/`Psym`.
const MAX_SEQ_EVENTS: usize = 2_048;
/// Cap on total materialized events converted across all lanes in one compilation.
const MAX_TOTAL_MATERIALIZED_EVENTS: usize = 16_384;
/// Cap on source byte spans collected for Studio highlight feedback.
const MAX_SOURCE_SPANS: usize = 512;
/// Cap on total compile-time evaluation steps (guards nested `Array.fill`/loops).
const MAX_EVAL_STEPS: usize = 50_000;
/// Cap on recursive closure/callback call depth (prevents native stack overflow).
const MAX_CALL_DEPTH: usize = 24;
/// Cap on routine / `fork` loop iterations unrolled per score.
const MAX_ROUTINE_STEPS: usize = 256;
/// Cap on lines emitted into the SuperCollider Post Window per compilation.
const MAX_POST_LINES: usize = 256;

/// Deferred `Pdef(\name).play` invocation resolved at finalization.
struct DeferredPdefPlay {
    name: String,
    span: Span,
    tempo_bps: Option<f64>,
}

/// Complete output of compiling a `.scd` source document.
#[derive(Clone)]
pub struct CompiledProgram {
    pub synth_defs: Vec<SynthDef>,
    /// Native DSP programs indexed by `sc_synth` preset ID emitted on haps.
    pub programs: Vec<ScProgramSpec>,
    /// Human-readable synth/proxy names matching each `programs` entry (for Post Window display).
    pub program_names: Vec<String>,
    /// External/local buffer load requests referenced by `Buffer.read`/`alloc`/`LocalBuf`.
    pub buffer_requests: Vec<BufferRequest>,
    /// Registered `MIDIdef` / `MIDIFunc` bridge descriptors.
    pub midi_defs: Vec<MidiDefSpec>,
    /// Registered `OSCdef` / `OSCFunc` bridge descriptors.
    pub osc_defs: Vec<OscDefSpec>,
    /// Post Window lines captured from `.postln` / `.post` / `.postf` and server/interpreter status.
    pub post_lines: Vec<String>,
    /// Native Rustel `Pattern` that drives all SuperCollider voices, MIDI, and OSC lanes.
    pub pattern: Pattern,
    /// Whether the program scheduled at least one playable audio, MIDI, or OSC lane.
    pub has_pattern: bool,
    /// Optional score tempo in cycles per second (`TempoClock.default.tempo`).
    pub cps: Option<f64>,
    /// Source byte ranges of playable items for Studio highlight feedback.
    pub source_spans: Vec<(usize, usize)>,
}

impl std::fmt::Debug for CompiledProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledProgram")
            .field("synth_defs", &self.synth_defs.len())
            .field("programs", &self.programs.len())
            .field("buffer_requests", &self.buffer_requests.len())
            .field("midi_defs", &self.midi_defs.len())
            .field("osc_defs", &self.osc_defs.len())
            .field("post_lines", &self.post_lines.len())
            .field("has_pattern", &self.has_pattern)
            .field("cps", &self.cps)
            .finish()
    }
}

/// Parse and compile a SuperCollider program into native DSP specs and a `Pattern`.
pub fn compile(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    compile_program(&program)
}

/// Join multiple inline SuperCollider source snippets into one `.scd` document,
/// ensuring each non-empty snippet ends with `;`.
pub fn join_inline_sources(sources: &[String]) -> String {
    let mut joined = String::new();
    for src in sources {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined.push_str(trimmed);
        if !trimmed.ends_with(';') {
            joined.push(';');
        }
    }
    joined
}

/// Compile inline SuperCollider definitions (such as `SynthDef(\name, ...).add;`)
/// embedded in a Strudel score, ensuring every declared `SynthDef` is registered
/// as a named `ScProgramSpec` ready for `.s("name")` or `.scsynth("name")`.
pub fn compile_inline_synthdefs(source: &str) -> Result<CompiledProgram, Diagnostic> {
    let program = crate::parser::parse(source)?;
    let mut compiler = ProgramCompiler::new();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }
    let defined: Vec<String> = compiler
        .synth_def_list
        .iter()
        .map(|d| d.name.clone())
        .collect();
    for name in defined {
        let _ = compiler.register_instrument_program(&name, false, false);
    }
    compiler.finalize()
}

pub fn compile_program(program: &Program) -> Result<CompiledProgram, Diagnostic> {
    let mut compiler = ProgramCompiler::new();
    for stmt in &program.statements {
        compiler.eval_top_stmt(stmt)?;
    }
    compiler.finalize()
}

mod call;
mod eval;
mod event_pattern;
mod methods;
mod pfunc;
mod playable;
mod routine;
mod routing;
mod stmt;
mod synth;
mod value;
mod value_stream;

use routine::infer_callback_target;
use value::{
    TopVal, checked_array_index, collect_free_vars, const_pat_fn, eval_top_binary, is_prime_u64,
    parse_repeat_count, top_val_depth, top_val_eq, top_val_to_pat_val, top_val_weight,
    value_limit_err, wrap_index_f64,
};

struct ProgramCompiler {
    synth_defs: HashMap<String, SynthDef>,
    synth_def_list: Vec<SynthDef>,
    vars: HashMap<String, TopVal>,
    env_vars: HashMap<String, TopVal>,
    server: ServerState,
    jit: JitState,
    /// Persistent inline `{ ... }.play` graphs.
    inline_persistent: Vec<PersistentNodeSpec>,
    /// `Pdef(\name).play` calls made before `Pdef(\name, ...)` was defined.
    deferred_pdef_plays: Vec<DeferredPdefPlay>,
    /// Composite `Pdef` bodies (`Ppar`, `Ptpar`, `Pspawner`) compiled directly to `Pattern`.
    pdef_composites: HashMap<String, Pattern>,
    /// Leaf layer counts for `pdef_composites` to prevent exponential `Ppar` DAG growth.
    pdef_composite_weights: HashMap<String, usize>,
    /// Named value pattern proxies (`Pdefn(\key, stream)`).
    pdefns: HashMap<String, ValueStream>,
    /// Compiled `ScProgramSpec`s (indexed by `sc_synth` preset ID).
    programs: Vec<ScProgramSpec>,
    /// SynthDef / proxy names aligned with `programs`.
    program_names: Vec<String>,
    /// Cache `(synth_name, mono, external_amp) -> preset_id`.
    program_cache: HashMap<(String, bool, bool), usize>,
    /// Explicit audio output buses targeted by polyphonic events for each `preset_id`.
    program_out_buses: HashMap<usize, HashSet<usize>>,
    lanes: Vec<Pattern>,
    source_spans: Vec<(usize, usize)>,
    post_lines: Vec<String>,
    boot_posted: bool,
    eval_steps: usize,
    eval_value_budget: usize,
    total_materialized_events: usize,
    call_depth: usize,
    pfunc_locals: HashMap<String, usize>,
    rng: DetRng,
    pat_rng: PatRng,
}

impl ProgramCompiler {
    fn new() -> Self {
        Self {
            synth_defs: HashMap::new(),
            synth_def_list: Vec::new(),
            vars: HashMap::new(),
            env_vars: HashMap::new(),
            server: ServerState::default(),
            jit: JitState::default(),
            inline_persistent: Vec::new(),
            deferred_pdef_plays: Vec::new(),
            pdef_composites: HashMap::new(),
            pdef_composite_weights: HashMap::new(),
            pdefns: HashMap::new(),
            programs: Vec::new(),
            program_names: Vec::new(),
            program_cache: HashMap::new(),
            program_out_buses: HashMap::new(),
            lanes: Vec::new(),
            source_spans: Vec::new(),
            post_lines: Vec::new(),
            boot_posted: false,
            eval_steps: 0,
            eval_value_budget: 0,
            total_materialized_events: 0,
            call_depth: 0,
            pfunc_locals: HashMap::new(),
            rng: DetRng::new(),
            pat_rng: PatRng::new(0x5C01_CAFE_BABE_1234),
        }
    }

    /// Store a compiled `SynthDef`, deduplicating `synth_def_list` and dropping
    /// stale cached programs for its name.
    fn register_synth_def(&mut self, def: SynthDef, span: Span) -> Result<(), Diagnostic> {
        if !self.synth_defs.contains_key(&def.name) && self.synth_defs.len() >= MAX_SYNTH_DEFS {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_SYNTH_DEFS} SynthDef limit"),
                offset: Some(span.start),
            });
        }
        self.program_cache
            .retain(|(name, _, _), _| name != &def.name);
        if let Some(existing) = self.synth_def_list.iter_mut().find(|d| d.name == def.name) {
            *existing = def.clone();
        } else {
            self.synth_def_list.push(def.clone());
        }
        self.synth_defs.insert(def.name.clone(), def);
        Ok(())
    }

    fn ensure_weight(per_item: usize, count: usize, span: Span) -> Result<(), Diagnostic> {
        if per_item.saturating_mul(count) > MAX_EVAL_VALUES {
            return Err(value_limit_err(span));
        }
        Ok(())
    }

    fn ensure_depth(depth: usize, span: Span) -> Result<(), Diagnostic> {
        if depth > MAX_VALUE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: value nesting depth limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        Ok(())
    }

    fn ensure_stream(stream: &ValueStream, span: Span) -> Result<(), Diagnostic> {
        if stream.depth_capped(MAX_STREAM_DEPTH + 1) > MAX_STREAM_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: pattern nesting limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        if stream.node_count_capped(MAX_STREAM_NODES + 1) > MAX_STREAM_NODES {
            return Err(value_limit_err(span));
        }
        Ok(())
    }

    fn ensure_pattern_spec(spec: &EventPatternSpec, span: Span) -> Result<(), Diagnostic> {
        if spec.pairs.len() > MAX_PATTERN_PAIRS
            || spec.stream_node_count_capped(MAX_PATTERN_STREAM_NODES + 1)
                > MAX_PATTERN_STREAM_NODES
        {
            return Err(value_limit_err(span));
        }
        Ok(())
    }

    fn charge_value_budget(&mut self, weight: usize, span: Span) -> Result<(), Diagnostic> {
        self.eval_value_budget = self.eval_value_budget.saturating_add(weight);
        if self.eval_value_budget > MAX_CUMULATIVE_VALUES {
            return Err(value_limit_err(span));
        }
        Ok(())
    }

    fn snapshot_vars(&mut self, span: Span) -> Result<HashMap<String, TopVal>, Diagnostic> {
        let mut total = self.vars.len();
        for v in self.vars.values() {
            total = total.saturating_add(top_val_weight(v));
        }
        self.charge_value_budget(total, span)?;
        // Explicit clone to isolate routine/scheduled block mutations from outer lexical vars.
        Ok(self.vars.clone())
    }

    fn insert_pdefn(
        &mut self,
        name: String,
        stream: ValueStream,
        span: Span,
    ) -> Result<(), Diagnostic> {
        Self::ensure_stream(&stream, span)?;
        if !self.pdefns.contains_key(&name) && self.pdefns.len() >= MAX_JIT_ENTRIES {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Pdefn limit"),
                offset: Some(span.start),
            });
        }
        self.pdefns.insert(name, stream);
        Ok(())
    }

    fn insert_pdef(
        &mut self,
        name: String,
        spec: EventPatternSpec,
        span: Span,
    ) -> Result<(), Diagnostic> {
        Self::ensure_pattern_spec(&spec, span)?;
        if !self.jit.pdefs.contains_key(&name) && self.jit.pdefs.len() >= MAX_JIT_ENTRIES {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Pdef limit"),
                offset: Some(span.start),
            });
        }
        self.jit.pdefs.insert(name, spec);
        Ok(())
    }

    fn insert_pdef_composite(
        &mut self,
        name: String,
        lane: Pattern,
        weight: usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if !self.pdef_composites.contains_key(&name)
            && self.pdef_composites.len() >= MAX_JIT_ENTRIES
        {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Pdef limit"),
                offset: Some(span.start),
            });
        }
        self.pdef_composites.insert(name.clone(), lane);
        self.pdef_composite_weights.insert(name, weight);
        Ok(())
    }

    fn insert_tdef(
        &mut self,
        name: String,
        events: Vec<MaterializedEvent>,
        span: Span,
    ) -> Result<(), Diagnostic> {
        if !self.jit.tdefs.contains_key(&name) && self.jit.tdefs.len() >= MAX_JIT_ENTRIES {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Tdef limit"),
                offset: Some(span.start),
            });
        }
        self.jit.tdefs.insert(name, events);
        Ok(())
    }

    fn insert_pdef_quant(&mut self, name: String, q: f64, span: Span) -> Result<(), Diagnostic> {
        if !self.jit.pdef_quants.contains_key(&name)
            && self.jit.pdef_quants.len() >= MAX_JIT_ENTRIES
        {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_JIT_ENTRIES} Pdef quant limit"),
                offset: Some(span.start),
            });
        }
        self.jit.pdef_quants.insert(name, q);
        Ok(())
    }

    fn push_lane(&mut self, lane: Pattern, span: Span) -> Result<(), Diagnostic> {
        if self.lanes.len() >= MAX_LANES {
            return Err(Diagnostic {
                message: format!("supercollider: exceeds {MAX_LANES} playable lane limit"),
                offset: Some(span.start),
            });
        }
        self.lanes.push(lane);
        Ok(())
    }

    fn push_span(&mut self, span: Span) {
        if self.source_spans.len() < MAX_SOURCE_SPANS {
            self.source_spans.push((span.start, span.end));
        }
    }

    fn post_full(&self) -> bool {
        self.post_lines.len() >= MAX_POST_LINES
    }

    fn post(&mut self, line: impl Into<String>) {
        if self.post_lines.len() >= MAX_POST_LINES {
            return;
        }
        let text = line.into();
        for part in text.lines() {
            if self.post_lines.len() >= MAX_POST_LINES {
                break;
            }
            let end = part.floor_char_boundary(MAX_POST_LINE_BYTES.min(part.len()));
            self.post_lines.push(part[..end].to_owned());
        }
    }

    fn format_postf(&mut self, fmt: &str, args: &[Arg], span: Span) -> Result<String, Diagnostic> {
        let mut vals = Vec::with_capacity(args.len());
        let skip_fmt = fmt.len() > MAX_STRING_BYTES;
        if skip_fmt {
            return Err(value_limit_err(span));
        }
        for arg in args {
            vals.push(self.eval_top_value(&arg.value)?.format_post());
        }
        let mut out = String::with_capacity(fmt.len().min(1024));
        let mut idx = 0usize;
        let mut chars = fmt.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '%' {
                if chars.peek() == Some(&'%') {
                    chars.next();
                    if out.len().saturating_add(1) > MAX_STRING_BYTES {
                        return Err(value_limit_err(span));
                    }
                    out.push('%');
                } else if let Some(val) = vals.get(idx) {
                    if out.len().saturating_add(val.len()) > MAX_STRING_BYTES {
                        return Err(value_limit_err(span));
                    }
                    out.push_str(val);
                    idx += 1;
                }
            } else {
                if out.len().saturating_add(ch.len_utf8()) > MAX_STRING_BYTES {
                    return Err(value_limit_err(span));
                }
                out.push(ch);
            }
        }
        Ok(out)
    }

    fn bump_step(&mut self, span: Span) -> Result<(), Diagnostic> {
        self.bump_steps(1, span)
    }

    fn bump_steps(&mut self, count: usize, span: Span) -> Result<(), Diagnostic> {
        self.eval_steps = self.eval_steps.saturating_add(count);
        if self.eval_steps > MAX_EVAL_STEPS {
            return Err(Diagnostic {
                message: "supercollider: compile-time evaluation step limit exceeded".to_owned(),
                offset: Some(span.start),
            });
        }
        Ok(())
    }

    fn export_imported_vars(&self) -> HashMap<String, ImportedVal> {
        let mut memo = HashMap::new();
        let mut out = HashMap::with_capacity(self.vars.len() + self.env_vars.len());
        for (k, v) in &self.vars {
            if let Some(iv) = v.to_imported_memo(&mut memo) {
                out.insert(k.clone(), iv);
            }
        }
        for (k, v) in &self.env_vars {
            if let Some(iv) = v.to_imported_memo(&mut memo) {
                out.insert(format!("~{k}"), iv.clone());
                out.entry(k.clone()).or_insert(iv);
            }
        }
        out
    }

    fn default_synth_def(&self) -> SynthDef {
        // SuperCollider's classic default synth: warm detuned saw/sine with ASR envelope.
        let mut g = SynthGraph::new();
        let freq = g.push(Rate::Control, UgenOp::Freq).unwrap_or(0);
        let amp = g
            .push(
                Rate::Control,
                UgenOp::Param {
                    name: "amp".to_owned(),
                    default: 0.25,
                },
            )
            .unwrap_or(0);
        let gate = g.push(Rate::Control, UgenOp::Gate).unwrap_or(0);
        let saw = g.push(Rate::Audio, UgenOp::Saw { freq }).unwrap_or(0);
        let cutoff = g.push(Rate::Scalar, UgenOp::Const(2200.0)).unwrap_or(0);
        let filt = g
            .push(
                Rate::Audio,
                UgenOp::Lpf {
                    input: saw,
                    freq: cutoff,
                },
            )
            .unwrap_or(0);
        let env = g
            .push(
                Rate::Control,
                UgenOp::EnvGen {
                    shape: Arc::new(crate::ugen::EnvShape::Asr {
                        attack: 0.01,
                        sustain: 1.0,
                        release: 0.15,
                        curve: crate::ugen::EnvCurve::Numeric(-4.0),
                    }),
                    gate: Some(gate),
                    time_scale: None,
                    done_action: 2,
                },
            )
            .unwrap_or(0);
        let scaled = g.push(Rate::Audio, UgenOp::Mul(filt, env)).unwrap_or(0);
        let out = g.push(Rate::Audio, UgenOp::Mul(scaled, amp)).unwrap_or(0);
        let bus0 = g.push(Rate::Scalar, UgenOp::Const(0.0)).unwrap_or(0);
        let _ = g.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: bus0,
                channel: 0,
                input: out,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        );
        let _ = g.push(
            Rate::Audio,
            UgenOp::OutBus {
                bus: bus0,
                channel: 1,
                input: out,
                mode: BusOutMode::Add,
                xfade: None,
                is_control: false,
            },
        );
        g.writes_explicit_bus = true;
        SynthDef {
            name: "default".to_owned(),
            controls: vec![
                ("freq".to_owned(), 440.0),
                ("amp".to_owned(), 0.25),
                ("gate".to_owned(), 1.0),
            ],
            graph: g,
        }
    }

    fn register_instrument_program(
        &mut self,
        synth_name: &str,
        mono: bool,
        external_amp: bool,
    ) -> Option<(usize, Vec<String>)> {
        let resolved_name = if self.synth_defs.contains_key(synth_name) {
            synth_name
        } else {
            "default"
        };
        let key = (resolved_name.to_owned(), mono, external_amp);
        if let Some(&preset_id) = self.program_cache.get(&key) {
            let params = self.programs[preset_id]
                .synth_def
                .as_ref()
                .map(|d| d.graph.param_names().into_iter().map(|(k, _)| k).collect())
                .unwrap_or_default();
            return Some((preset_id, params));
        }
        if self.programs.len() >= MAX_PROGRAMS {
            return None;
        }
        let def = self
            .synth_defs
            .get(resolved_name)
            .cloned()
            .unwrap_or_else(|| self.default_synth_def());
        let param_names: Vec<String> = def
            .graph
            .param_names()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        let preset_id = self.programs.len();
        self.program_names.push(resolved_name.to_owned());
        self.programs.push(ScProgramSpec {
            synth_def: Some(def),
            post_filters: Vec::new(),
            persistent_nodes: Vec::new(),
            buffers: Arc::from([]),
            mono,
            external_amp,
        });
        self.program_cache.insert(key, preset_id);
        Some((preset_id, param_names))
    }

    fn finalize(mut self) -> Result<CompiledProgram, Diagnostic> {
        // Resolve any `Pdef(\name).play` calls that appeared before `Pdef(\name, ...)`.
        let deferred = std::mem::take(&mut self.deferred_pdef_plays);
        for DeferredPdefPlay {
            name,
            span,
            tempo_bps,
        } in deferred
        {
            let resolved_lane = if let Some(spec) = self.jit.pdefs.get(&name).cloned() {
                Some(self.materialize_spec_to_pattern(&spec))
            } else {
                self.pdef_composites.get(&name).cloned()
            };
            if let Some(mut lane) = resolved_lane {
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
                if self.lanes.len() < MAX_LANES {
                    self.lanes.push(lane);
                    self.push_span(span);
                }
            }
        }

        // Apply Ndef `<>>` routing before collecting persistent nodes.
        self.apply_ndef_routing();

        // Materialize local buffers (Alloc/Collection/SineTable/fallback Read) once and share via Arc.
        let shared_buffers: Arc<[crate::dsp::ScBuffer]> = Arc::from(
            self.server
                .buffer_requests
                .iter()
                .map(|req| req.materialize_local(48_000.0))
                .collect::<Vec<_>>(),
        );

        // Collect all persistent nodes: inline `{ ... }.play`, imperative `Synth(...)`, and playing `Ndef`s.
        let mut persistent_nodes = Vec::new();
        persistent_nodes.extend(std::mem::take(&mut self.inline_persistent));
        persistent_nodes.extend(self.server.active_persistent_nodes());
        persistent_nodes.extend(self.jit.playing_ndef_nodes());

        // Route persistent FX nodes (`In.ar` / `InFeedback.ar`) only to polyphonic programs that
        // write to the same audio bus, keeping standalone `Ndef` chains and bus-0 sources
        // in their own dedicated persistent engine.
        let resolve_bus_id = |graph: &crate::ugen::SynthGraph,
                              params: &[(String, f64)],
                              node_idx: usize|
         -> Option<usize> {
            match graph.nodes.get(node_idx).map(|n| &n.op) {
                Some(UgenOp::Const(v)) if v.is_finite() && *v >= 0.0 => Some(v.round() as usize),
                Some(UgenOp::Param { name, default }) => {
                    let val = params
                        .iter()
                        .rev()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| *v)
                        .unwrap_or(*default);
                    (val.is_finite() && val >= 0.0).then_some(val.round() as usize)
                }
                _ => None,
            }
        };

        let mut node_in_buses: Vec<Option<std::collections::HashSet<usize>>> =
            Vec::with_capacity(persistent_nodes.len());
        let mut node_out_buses: Vec<std::collections::HashSet<usize>> =
            Vec::with_capacity(persistent_nodes.len());
        let mut is_fx_node: Vec<bool> = Vec::with_capacity(persistent_nodes.len());
        let mut standalone_src_out_buses: std::collections::HashSet<usize> =
            std::collections::HashSet::new();

        for node in &persistent_nodes {
            let mut in_set = std::collections::HashSet::new();
            let mut any_in = false;
            let mut unknown_in = false;
            let mut out_set = std::collections::HashSet::new();
            for n in &node.graph.nodes {
                match &n.op {
                    UgenOp::In {
                        bus,
                        is_control: false,
                        ..
                    }
                    | UgenOp::InFeedback { bus, .. } => {
                        any_in = true;
                        match resolve_bus_id(&node.graph, &node.params, *bus) {
                            Some(b) => {
                                in_set.insert(b);
                            }
                            None => {
                                unknown_in = true;
                            }
                        }
                    }
                    UgenOp::OutBus {
                        bus,
                        is_control: false,
                        ..
                    } => {
                        if let Some(b) = resolve_bus_id(&node.graph, &node.params, *bus) {
                            out_set.insert(b);
                        }
                    }
                    _ => {}
                }
            }
            if !node.graph.writes_explicit_bus
                && out_set.is_empty()
                && !node.graph.outputs.is_empty()
            {
                out_set.insert(0);
            }
            if !any_in {
                standalone_src_out_buses.extend(out_set.iter().copied());
            }
            is_fx_node.push(any_in);
            node_in_buses.push(if unknown_in { None } else { Some(in_set) });
            node_out_buses.push(out_set);
        }

        // Transitively close standalone output buses across FX chains so downstream FX
        // nodes fed by `src -> fx1 -> fx2` stay in the standalone persistent engine.
        let mut bus_changed = true;
        while bus_changed {
            bus_changed = false;
            for idx in 0..persistent_nodes.len() {
                if !is_fx_node[idx] {
                    continue;
                }
                let fed = match &node_in_buses[idx] {
                    Some(in_set) => in_set.iter().any(|b| standalone_src_out_buses.contains(b)),
                    None => !standalone_src_out_buses.is_empty(),
                };
                if fed {
                    for &b in &node_out_buses[idx] {
                        if standalone_src_out_buses.insert(b) {
                            bus_changed = true;
                        }
                    }
                }
            }
        }

        let mut attached_preset_ids: Vec<usize> = Vec::new();
        let mut consumed_fx: Vec<bool> = vec![false; persistent_nodes.len()];
        let any_fx_node = is_fx_node.iter().any(|&v| v);

        if any_fx_node && !self.programs.is_empty() {
            for (preset_id, prog) in self.programs.iter_mut().enumerate() {
                let Some(def) = &prog.synth_def else {
                    continue;
                };
                let mut prog_buses = self
                    .program_out_buses
                    .get(&preset_id)
                    .cloned()
                    .unwrap_or_default();
                let mut prog_unknown_bus = false;
                if prog_buses.is_empty() {
                    let mut saw_out = false;
                    for n in &def.graph.nodes {
                        if let UgenOp::OutBus {
                            bus,
                            is_control: false,
                            ..
                        } = &n.op
                        {
                            saw_out = true;
                            match resolve_bus_id(&def.graph, &[], *bus) {
                                Some(b) => {
                                    prog_buses.insert(b);
                                }
                                None => {
                                    prog_unknown_bus = true;
                                }
                            }
                        }
                    }
                    if !saw_out && !def.graph.outputs.is_empty() {
                        prog_buses.insert(0);
                    }
                }

                // Transitively gather persistent FX nodes reading any bus written by `prog`.
                let mut active_buses = prog_buses;
                let mut matched_indices: Vec<usize> = Vec::new();
                let mut changed = true;
                while changed {
                    changed = false;
                    for idx in 0..persistent_nodes.len() {
                        if !is_fx_node[idx] || matched_indices.contains(&idx) {
                            continue;
                        }
                        let reads_match = match &node_in_buses[idx] {
                            None => prog_unknown_bus || !active_buses.is_empty(),
                            Some(in_set) => {
                                prog_unknown_bus || in_set.iter().any(|b| active_buses.contains(b))
                            }
                        };
                        if reads_match {
                            matched_indices.push(idx);
                            active_buses.extend(node_out_buses[idx].iter().copied());
                            changed = true;
                        }
                    }
                }

                if !matched_indices.is_empty() {
                    matched_indices.sort_unstable();
                    for idx in matched_indices {
                        prog.persistent_nodes.push(persistent_nodes[idx].clone());
                        // Mark consumed as poly-only FX if no standalone persistent source
                        // writes to its input buses.
                        let fed_by_standalone = match &node_in_buses[idx] {
                            Some(in_set) => {
                                in_set.iter().any(|b| standalone_src_out_buses.contains(b))
                            }
                            None => !standalone_src_out_buses.is_empty(),
                        };
                        if !fed_by_standalone {
                            consumed_fx[idx] = true;
                        }
                    }
                    attached_preset_ids.push(preset_id);
                }
            }
        }

        // Share local buffers across all instrument programs with zero deep-cloning.
        for prog in &mut self.programs {
            prog.buffers = Arc::clone(&shared_buffers);
        }

        // Keep attached persistent FX engines alive from frame 0 so `SuperColliderInsert`
        // renders reverb and delay tails between pattern notes without spamming Post Window.
        for preset_id in attached_preset_ids {
            if self.lanes.len() >= MAX_LANES {
                break;
            }
            let mut map = OrderedMap::new();
            map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
            map.insert("_sc_persistent".to_owned(), Value::F64(1.0));
            map.insert("_sc_fx_keepalive".to_owned(), Value::F64(1.0));
            map.insert("gain".to_owned(), Value::F64(1.0));
            self.lanes
                .push(rustel_core::pure(Value::Object(map)).fast(fraction_from_f64(32.0)));
        }

        // Emit a dedicated continuous lane for all remaining standalone persistent nodes
        // (e.g. `Ndef(\src) <>> Ndef(\filt)`, `{ ... }.play`, standalone drones/granular layers).
        let remaining_persistent: Vec<PersistentNodeSpec> = persistent_nodes
            .into_iter()
            .enumerate()
            .filter_map(|(idx, node)| (!consumed_fx[idx]).then_some(node))
            .collect();
        if !remaining_persistent.is_empty() {
            let preset_id = self.programs.len();
            let label = remaining_persistent
                .iter()
                .filter_map(|n| n.name.as_deref())
                .next()
                .unwrap_or("synth")
                .to_owned();
            self.program_names.push(label);
            self.programs.push(ScProgramSpec {
                synth_def: None,
                post_filters: Vec::new(),
                persistent_nodes: remaining_persistent,
                buffers: shared_buffers,
                mono: false,
                external_amp: false,
            });
            let mut map = OrderedMap::new();
            map.insert("sc_synth".to_owned(), Value::F64(preset_id as f64));
            map.insert("_sc_persistent".to_owned(), Value::F64(1.0));
            map.insert("gain".to_owned(), Value::F64(1.0));
            // Ping 32x per cycle (~62.5 ms at 120 BPM) with exact slot duration so live `Ndef`
            // edits crossfade cleanly with zero dropout and `.stop`/`.clear` releases quickly.
            self.lanes
                .push(rustel_core::pure(Value::Object(map)).fast(fraction_from_f64(32.0)));
        }

        // Convert any top-level `TempoClock.sched` / `NetAddr.sendMsg` / `MIDIOut` events.
        if !self.server.scheduled_events.is_empty() {
            let events = std::mem::take(&mut self.server.scheduled_events);
            let loop_beats = events
                .iter()
                .map(|e| e.start_beat + e.dur_beats)
                .fold(4.0_f64, f64::max);
            let lane = self.materialized_events_to_pattern(events, loop_beats, 0.0, false);
            if self.lanes.len() < MAX_LANES {
                self.lanes.push(lane);
            }
        }

        let has_pattern = !self.lanes.is_empty();
        let pattern = match self.lanes.len() {
            0 => rustel_core::silence(),
            1 => self.lanes.remove(0),
            _ => rustel_core::stack(self.lanes),
        };

        // TempoClock.default.tempo is beats/sec; Rustel cps = beats/sec / 4.0 (4 beats/cycle).
        let cps = self
            .server
            .tempo_bps
            .filter(|t| t.is_finite() && *t > 0.0)
            .map(|bps| (bps / 4.0).clamp(0.05, 8.0));

        Ok(CompiledProgram {
            synth_defs: self.synth_def_list,
            programs: self.programs,
            program_names: self.program_names,
            buffer_requests: self.server.buffer_requests,
            midi_defs: self.jit.midi_defs,
            osc_defs: self.jit.osc_defs,
            post_lines: self.post_lines,
            pattern,
            has_pattern,
            cps,
            source_spans: self.source_spans,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustel_fraction::Fraction;

    fn query_first_cycle(compiled: &CompiledProgram) -> Vec<Value> {
        compiled
            .pattern
            .query_arc(Fraction::new(0, 1), Fraction::new(1, 1))
            .into_iter()
            .map(|h| h.value)
            .collect()
    }

    #[test]
    fn rejects_recursive_and_exponential_top_level_payloads() {
        // C3: self-re-evaluating TopVal::Expr.
        let _ = compile("var f = 1; f = f.value; f.value;");
        // C4: deeply nested TopVal and Pdefn chains.
        let _ = compile("var a = 0; 32.do { 8.do { a = [a] } }; a.postln;");
        let _ = compile(
            "Pdefn(\\a, Pser([1], 1)); 20.do({ 4.do({ Pdefn(\\a, Pdefn(\\a).abs) }) }); Pbind(\\x, Pdefn(\\a)).play;",
        );
        // C7: exponential TopVal growth and Routine arr.put.
        for src in [
            "var a = [1, 2]; 25.do { a = a.mirror };",
            "var a = [1]; 30.do { a = a.add(a) };",
            "var a = 1; 30.do { a = a @ a };",
            "var f = 1; 30.do { f = f <> f };",
            "var e = (x: 1); 30.do { e = (a: e, b: e) };",
            "var a = [1, 2]; Routine({ 20.do({ a.put(0, a); a.put(1, a) }) });",
            "var a = Array.fill(255, 1); 5.do { a = a ++ a }; [[a]].lace(1024);",
        ] {
            let _ = compile(src);
        }
        // C8: exponential strings and uncapped split/post.
        for src in [
            "var s = \"aa\"; 5.do { s = s.replace(\"a\", s) };",
            "var s = \"abcd\"; 20.do { s = s ++ s };",
            "var s = \"%\"; 20.do { s = \"% %\".format(s, s) };",
        ] {
            assert!(compile(src).is_err(), "expected limit error for: {src}");
        }
        let big_str = "a".repeat(20_000);
        assert!(compile(&format!("\"{big_str}\".split(\"\");")).is_err());
        // C9: ValueStream / Pchain / Ppar exponential cloning.
        for src in [
            "Pdefn(\\a, Pser([1], 1)); 30.do({ Pdefn(\\a, Pser([Pdefn(\\a), Pdefn(\\a)], 1)) });",
            "Pdef(\\a, Pbind(\\dur, 1)); 30.do({ Pdef(\\a, Pchain(Pdef(\\a), Pdef(\\a))) });",
            "Pdef(\\a, Pbind(\\dur, 16)); 30.do({ Pdef(\\a, Ppar([Pdef(\\a), Pdef(\\a)])) });",
        ] {
            let _ = compile(src);
        }
        // C10: Pclump + Pstutter amplification.
        let _ = compile(
            "Pbind(\\x, Pclump(64, Pstutter(64, Pclump(64, Pstutter(64, Pclump(64, Pstutter(64, 1))))))).play;",
        );
        // C12: Pseq all_events cap.
        let entries = vec!["Pdef(\\a)"; 32].join(", ");
        let pseq = compile(&format!(
            "Pdef(\\a, Pbind(\\dur, 0.005, \\degree, (0..15))); Pseq([{entries}], 64).play;"
        ));
        if let Ok(c) = pseq {
            assert!(query_first_cycle(&c).len() <= 2_048);
        }
    }

    #[test]
    fn bounds_pfunc_dag_and_evaluates_vars_once() {
        // C11: 40-deep var DAG finishes instantly and caches `rand` per invocation.
        let mut decls = String::from("var a0 = 1");
        for i in 1..=40 {
            decls.push_str(&format!(", a{i} = a{} + a{}", i - 1, i - 1));
        }
        let dag_src = format!(
            "Pbind(\\freq, Pfunc({{ {decls}; (a40 > 1000).if(440, 220) }}), \\dur, 1).play;"
        );
        let c = compile(&dag_src).expect("compile 40-var Pfunc DAG");
        assert!(!query_first_cycle(&c).is_empty());

        let once_src =
            "Pbind(\\freq, Pfunc({ var r = 100.0.rand; 440 + r - r }), \\dur, 0.5).play;";
        let once = compile(once_src).expect("compile single-eval Pfunc");
        let haps = query_first_cycle(&once);
        assert!(!haps.is_empty());
        for h in haps {
            let f = h.get("freq").and_then(Value::as_f64).expect("freq");
            assert!((f - 440.0).abs() < 1e-9, "expected 440, got {f}");
        }

        // Low: distinct symbol equality in Pfunc must be false (not true).
        let sym_src = "Pbind(\\freq, Pfunc({ if(\\a == \\b, 880, 220) }), \\dur, 1).play;";
        let sym = compile(sym_src).expect("compile Pfunc symbol eq");
        let f = query_first_cycle(&sym)[0]
            .get("freq")
            .and_then(Value::as_f64)
            .expect("freq");
        assert!((f - 220.0).abs() < 1e-9, "expected 220, got {f}");
    }

    #[test]
    fn rejects_exponential_ugen_graph_and_caps_harmonics_and_envs() {
        // C5, C6, C14, C16, H8: all stay bounded without stack overflow or OOM.
        let deep_chain = format!("(s.(s){})", " <> s".repeat(120));
        let mut nested = deep_chain;
        for _ in 0..8 {
            nested = format!("({nested}{})", " <> s".repeat(40));
        }
        let _ = compile(&format!("{{ var f = {{ |s| {nested} }}; f.(f) }}.play;"));
        for src in [
            "{ var d = Dseq([1], inf); 16.do { 8.do { d = d.midicps } }; Duty.ar(0.01, 0, d) }.play;",
            "{ var a = Array.fill(256, 0); var b = Array.fill(256, a); var c = Array.fill(256, b); 0 }.play;",
            "{ var s = { 0 } ! 128; s = { s } ! 128; s = { s } ! 128; 0 }.play;",
            "{ var s = Array.series(63, 0, 1); 7.do { s = s ++ s }; s.collect(s); 0 }.play;",
            "{ var b = (0, 1..63); var a = 0; 5.do { a = {: a, x <- b } }; 0 }.play;",
            "{ var f = 1; 30.do { f = f <> f }; 0 }.play;",
            "{ var d = Dseq([1], inf); 30.do { d = Dswitch([d, d], 0) }; 0 }.play;",
            "{ var z = SinOsc.ar(220); var a = [z, z]; 8.do { a = a ++ a }; TWindex.ar(z, a) }.play;",
            "{ var e = Env.perc; 200.do { e = e.delay(0) }; EnvGen.kr(e) }.play;",
        ] {
            let _ = compile(src);
        }
        // C17: SineTable harmonics truncated to <= 256.
        let c = compile(
            "var a = Array.fill(255, { 1 }); 4.do({ a = a ++ a }); var b = Buffer.alloc(s, 512); b.sine1(a);",
        )
        .expect("compile bounded sine1");
        let has_capped = c.buffer_requests.iter().any(|r| {
            matches!(r, crate::server::BufferRequest::SineTable { amps, .. } if amps.len() <= 256)
        });
        assert!(has_capped);
    }

    #[test]
    fn handles_utf8_nan_prime_sort_event_keys_and_bridge_keys() {
        // H1: rewriteString with 3-byte UTF-8 chars crossing byte 64 never panics.
        let euros = "€".repeat(22);
        assert!(compile(&format!("\"{euros}\".rewriteString([], 1);")).is_ok());
        assert!(compile(&format!("{{ \"{euros}\".rewriteString([], 1); 0 }}.play;")).is_ok());

        // H2: empty array binary op and NaN/inverted bounds in patterns.
        for src in [
            "Pbind(\\freq, [] + [440]).play;",
            "Pbind(\\degree, Pbrown(10, 0, 1, 2)).play;",
            "Pbind(\\degree, Pbrown(inf - inf, 1, 1, 2)).play;",
            "Pbind(\\freq, Pcauchy(inf, inf, 1)).play;",
            "Pbind(\\freq, Pseq([440], 1).clip(inf - inf, inf - inf)).play;",
        ] {
            let c = compile(src).expect("pattern compiles without panic");
            let _ = query_first_cycle(&c);
        }

        // H3: NaN chunk/channel counts never panic.
        for src in [
            "{ [1, 2].clump(0 * 1e999); 0 }.play;",
            "{ Mix.new([Silent.ar((-1) ** 0.5)]) }.play;",
            "{ Mix.fill(2, { |i| [0, Silent.ar((-1) ** 0.5)][i] }) }.play;",
            "{ In.ar(0, (-1) ** 0.5) @ 0 }.play;",
        ] {
            let _ = compile(src);
        }

        // H10: largest 53-bit odd prime evaluates promptly and accurately.
        let prime = compile("9007199254740881.isPrime.postln;").expect("isPrime");
        assert_eq!(prime.post_lines, vec!["true"]);

        // H12: __ndef_kr_ max usize, huge Diwhite/Dibrown, huge Env releaseNode.
        for src in [
            "{ |__ndef_kr_18446744073709551615_x = 0| 0 }.play;",
            "{ Dseq([Diwhite(-1e20, 1e20, 2), Dibrown(1e20, 1e20, 1, 2)], 1); 0 }.play;",
            "{ Env.new([0, 1, 0], [0.1, 0.1], \\lin, 1e30).delay(0.1).kr }.play;",
        ] {
            let _ = compile(src);
        }

        // H13 & H14: Array.sort with NaN and deterministic Event.keys.
        assert!(compile("[1, inf - inf, 0].sort;").is_ok());
        let keys = compile("(c: 3, a: 1, b: 2).keys.postln;").expect("event keys");
        assert_eq!(keys.post_lines, vec!["[ a, b, c ]"]);

        // M5: MIDI emits `midiport`; OSC strips reserved routing keys.
        let midi = compile("Pbind(\\type, \\midi, \\midinote, 60, \\dur, 1).play;").expect("midi");
        let midi_hap = &query_first_cycle(&midi)[0];
        assert!(midi_hap.get("midiport").is_some());
        assert!(midi_hap.get("midi").is_none());

        let osc = compile(
            "Pbind(\\type, \\osc, \\cut, 4, \\sc_synth, 0, \\vst, 1, \\midiport, 1, \\dur, 1).play;",
        )
        .expect("osc");
        let osc_hap = &query_first_cycle(&osc)[0];
        assert!(osc_hap.get("cut").is_some());
        assert!(osc_hap.get("sc_synth").is_none());
        assert!(osc_hap.get("vst").is_none());
        assert!(osc_hap.get("midiport").is_none());

        // Low: trailing `$\` at EOF returns error, and empty ScScale does not panic.
        assert!(compile("$\\").is_err());
        let empty_scale = crate::tuning::ScScale {
            name: "empty".to_owned(),
            degrees: Vec::new(),
            pitches_per_octave: 12.0,
            tuning: crate::tuning::ScTuning::et(12),
        };
        assert_eq!(empty_scale.degree_to_semitone(0.0), 0.0);
    }
}
