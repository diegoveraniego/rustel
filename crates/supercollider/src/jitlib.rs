//! JITLib live-coding proxies (`ProxySpace`, `Ndef`, `Pdef`, `Tdef`)
//! and MIDI/OSC bridges (`MIDIdef`, `MIDIFunc`, `MIDIOut`, `OSCdef`, `OSCFunc`,
//! `NetAddr`).

use std::collections::HashMap;

use crate::dsp::PersistentNodeSpec;
use crate::lexer::{Diagnostic, Span};
use crate::pattern::{EventPatternSpec, MaterializedEvent};
use crate::ugen::SynthGraph;

/// Maximum distinct `Ndef` proxies tracked per `.scd` score.
const MAX_NDEFS: usize = 64;
/// Maximum `\filter` slots per `Ndef` proxy.
const MAX_NDEF_FILTERS: usize = 16;
/// Maximum stored parameters per `Ndef` proxy.
const MAX_NDEF_PARAMS: usize = 128;
/// Maximum entries stored in JITLib pattern registries (`Pdef`, `Tdef`, `Pdefn`).
pub(crate) const MAX_JIT_ENTRIES: usize = 128;
/// Maximum `MIDIdef` or `OSCdef` registrations tracked per score.
pub(crate) const MAX_BRIDGE_DEFS: usize = 64;
/// Base execution order for `Ndef` nodes so they never collide with `ServerState` tree orders.
pub(crate) const NDEF_ORDER_BASE: i32 = 20_000;

/// One `Ndef(\name)` proxy slot supporting live `fadeTime` crossfading,
/// indexed `\filter -> { |in| ... }` chains, and `<>>` audio-bus routing.
#[derive(Clone, Debug)]
pub struct NdefEntry {
    pub name: String,
    pub graph: Option<SynthGraph>,
    /// Ordered filter slots (`Ndef(\fx)[1] = \filter -> { |in| ... }`).
    pub filters: Vec<(usize, SynthGraph)>,
    /// Live parameter overrides (`Ndef(\x).set(\freq, 220)` / `.xset(...)`).
    pub params: Vec<(String, f64)>,
    pub fade_time_secs: f64,
    pub gain: f64,
    pub playing: bool,
    /// Optional explicit output audio bus assigned by `Ndef(\a) <>> Ndef(\b)`.
    pub routed_out_bus: Option<usize>,
    /// Optional explicit input audio bus assigned when another proxy routes into this one.
    pub routed_in_bus: Option<usize>,
    pub order: i32,
}

impl NdefEntry {
    pub fn new(name: String, order: i32) -> Self {
        Self {
            name,
            graph: None,
            filters: Vec::new(),
            params: Vec::new(),
            fade_time_secs: 0.02,
            gain: 1.0,
            playing: false,
            routed_out_bus: None,
            routed_in_bus: None,
            order,
        }
    }

    pub fn set_filter(&mut self, slot: usize, graph: SynthGraph) {
        if let Some(existing) = self.filters.iter_mut().find(|(s, _)| *s == slot) {
            existing.1 = graph;
        } else if self.filters.len() < MAX_NDEF_FILTERS {
            self.filters.push((slot, graph));
            self.filters.sort_by_key(|(s, _)| *s);
        }
    }

    pub fn clear_filter(&mut self, slot: usize) {
        self.filters.retain(|(s, _)| *s != slot);
    }

    pub fn set_params(&mut self, updates: &[(String, f64)]) {
        for (key, value) in updates {
            if let Some(existing) = self.params.iter_mut().find(|(k, _)| k == key) {
                existing.1 = *value;
            } else if self.params.len() < MAX_NDEF_PARAMS {
                self.params.push((key.clone(), *value));
            }
        }
    }

    pub fn to_persistent_node(&self) -> Option<PersistentNodeSpec> {
        let graph = self.graph.clone()?;
        Some(PersistentNodeSpec {
            name: Some(self.name.clone()),
            graph,
            previous_graph: None,
            filters: self.filters.iter().map(|(_, g)| g.clone()).collect(),
            params: self.params.clone(),
            gain: self.gain,
            fade_time_secs: self.fade_time_secs,
            order: NDEF_ORDER_BASE.saturating_add(self.order),
        })
    }
}

/// Kind of MIDI message bound by `MIDIdef` / `MIDIFunc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiDefKind {
    NoteOn,
    NoteOff,
    ControlChange,
    Bend,
    Program,
}

/// Registered `MIDIdef` / `MIDIFunc` handler bridge metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct MidiDefSpec {
    pub name: String,
    pub kind: MidiDefKind,
    pub channel: Option<u8>,
    pub cc_num: Option<u8>,
    /// Target `SynthDef` name triggered or modulated by incoming MIDI events.
    pub target_synth: Option<String>,
    /// Target control parameter name modulated by CC events (e.g. `"cutoff"`).
    pub target_param: Option<String>,
    pub param_min: f64,
    pub param_max: f64,
}

/// Registered `OSCdef` / `OSCFunc` receiver handler metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct OscDefSpec {
    pub name: String,
    pub path: String,
    pub port: Option<u16>,
    /// Target `SynthDef` or `Ndef` name triggered/modulated by incoming OSC messages.
    pub target_synth: Option<String>,
    pub target_param: Option<String>,
}

/// `NetAddr(host, port)` handle used for outbound `sendMsg(path, args...)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetAddrHandle {
    pub host: String,
    pub port: u16,
}

/// `MIDIOut(port)` handle used for outbound `noteOn` / `noteOff` / `control`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiOutHandle {
    pub port: u8,
    pub channel: u8,
}

/// Compiled JITLib state across a `.scd` evaluation.
#[derive(Clone, Debug, Default)]
pub struct JitState {
    pub proxy_space_active: bool,
    pub ndefs: HashMap<String, NdefEntry>,
    pub pdefs: HashMap<String, EventPatternSpec>,
    pub pdef_quants: HashMap<String, f64>,
    pub tdefs: HashMap<String, Vec<MaterializedEvent>>,
    pub midi_defs: Vec<MidiDefSpec>,
    pub osc_defs: Vec<OscDefSpec>,
    next_order: i32,
}

impl JitState {
    pub fn ensure_ndef(&mut self, name: &str, span: Span) -> Result<&mut NdefEntry, Diagnostic> {
        if !self.ndefs.contains_key(name) {
            if self.ndefs.len() >= MAX_NDEFS {
                return Err(Diagnostic {
                    message: format!("supercollider: exceeds {MAX_NDEFS} Ndef proxy limit"),
                    offset: Some(span.start),
                });
            }
            let order = self.next_order;
            self.next_order = self.next_order.saturating_add(20);
            self.ndefs
                .insert(name.to_owned(), NdefEntry::new(name.to_owned(), order));
        }
        Ok(self
            .ndefs
            .get_mut(name)
            .expect("ndef inserted immediately above"))
    }

    /// Connect `source_name <>> dest_name` over a dedicated audio bus and ensure
    /// `dest` runs after `source`.
    pub fn route_ndef(
        &mut self,
        source_name: &str,
        dest_name: &str,
        bus_index: usize,
        span: Span,
    ) -> Result<(), Diagnostic> {
        let src_order = self.ensure_ndef(source_name, span)?.order;
        if let Some(src) = self.ndefs.get_mut(source_name) {
            src.routed_out_bus = Some(bus_index);
            src.playing = true;
        }
        let dst = self.ensure_ndef(dest_name, span)?;
        dst.routed_in_bus = Some(bus_index);
        if dst.order <= src_order {
            dst.order = src_order.saturating_add(10);
        }
        Ok(())
    }

    pub fn playing_ndef_nodes(&self) -> Vec<PersistentNodeSpec> {
        let mut entries: Vec<&NdefEntry> = self
            .ndefs
            .values()
            .filter(|e| e.playing && e.graph.is_some())
            .collect();
        entries.sort_by_key(|e| (e.order, e.name.as_str()));
        entries
            .into_iter()
            .filter_map(NdefEntry::to_persistent_node)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndef_routing_orders_destination_after_source_and_preserves_filters() {
        let mut jit = JitState::default();
        let span = Span { start: 0, end: 0 };
        jit.ensure_ndef("src", span).unwrap().graph = Some(SynthGraph::new());
        jit.ensure_ndef("src", span).unwrap().fade_time_secs = 1.5;
        jit.ensure_ndef("fx", span).unwrap().graph = Some(SynthGraph::new());
        jit.ensure_ndef("fx", span)
            .unwrap()
            .set_filter(2, SynthGraph::new());
        jit.ensure_ndef("fx", span)
            .unwrap()
            .set_filter(1, SynthGraph::new());
        jit.ensure_ndef("fx", span).unwrap().playing = true;
        jit.route_ndef("src", "fx", 3, span).unwrap();

        let nodes = jit.playing_ndef_nodes();
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].order < nodes[1].order);
        assert!((nodes[0].fade_time_secs - 1.5).abs() < 1e-6);
        assert_eq!(nodes[1].filters.len(), 2);
    }
}
