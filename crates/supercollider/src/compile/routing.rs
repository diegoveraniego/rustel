use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::*;

impl ProgramCompiler {
    pub(super) fn apply_ndef_routing(&mut self) {
        let mut routed_sources: Vec<(String, usize)> = self
            .jit
            .ndefs
            .values()
            .filter_map(|e| e.routed_out_bus.map(|b| (e.name.clone(), b)))
            .collect();
        routed_sources.sort();
        for (name, bus) in routed_sources {
            if let Some(entry) = self.jit.ndefs.get_mut(&name)
                && let Some(graph) = &mut entry.graph
                && !graph.writes_explicit_bus
                && !graph.outputs.is_empty()
            {
                let outs = graph.outputs.clone();
                if let Ok(b_node) = graph.push(Rate::Scalar, UgenOp::Const(bus as f64)) {
                    for (ch, out_id) in outs.into_iter().take(2).enumerate() {
                        let _ = graph.push(
                            Rate::Audio,
                            UgenOp::OutBus {
                                bus: b_node,
                                channel: ch,
                                input: out_id,
                                mode: BusOutMode::Replace,
                                xfade: None,
                                is_control: false,
                            },
                        );
                    }
                    graph.writes_explicit_bus = true;
                }
            }
        }
        let mut routed_dests: Vec<(String, usize)> = self
            .jit
            .ndefs
            .values()
            .filter_map(|e| e.routed_in_bus.map(|b| (e.name.clone(), b)))
            .collect();
        routed_dests.sort();
        for (name, bus) in routed_dests {
            if let Some(entry) = self.jit.ndefs.get_mut(&name)
                && let Some(graph) = &mut entry.graph
            {
                // Rewrite any `Param { name: "in" }` node to `InBus` using the fixed bus index.
                let mut in_ch = 0usize;
                for idx in 0..graph.nodes.len() {
                    let is_in_param = matches!(
                        &graph.nodes[idx].op,
                        UgenOp::Param { name, .. } if name == "in" || name == "input"
                    );
                    if is_in_param {
                        graph.nodes[idx].rate = Rate::Audio;
                        graph.nodes[idx].op = UgenOp::InBus {
                            bus,
                            channel: in_ch & 1,
                            is_control: false,
                        };
                        in_ch += 1;
                    }
                }
            }
        }

        // Resolve cross-proxy `Ndef.kr(\src, ch)` / `Ndef.ar(\src, ch)` references across all
        // Ndef graphs and inline `{ ... }.play` graphs, allocating private control/audio buses
        // and ordering each source before its consumers.
        let parse_ndef_marker = |param_name: &str| -> Option<(bool, usize, String)> {
            let (is_control, rest) = if let Some(r) = param_name.strip_prefix("__ndef_kr_") {
                (true, r)
            } else {
                let r = param_name.strip_prefix("__ndef_ar_")?;
                (false, r)
            };
            let (ch_str, src_name) = rest.split_once('_')?;
            let ch = ch_str.parse::<usize>().ok()?;
            if ch >= 16 {
                return None;
            }
            Some((is_control, ch, src_name.to_owned()))
        };

        let mut allocated_buses: HashMap<(String, bool), (usize, usize)> = HashMap::new();
        let mut bus_channels_needed: BTreeMap<(String, bool), usize> = BTreeMap::new();
        let mut consumer_deps: Vec<(Option<String>, String)> = Vec::new();
        let mut inline_deps: Vec<(usize, String)> = Vec::new();
        let mut active_ndefs: BTreeSet<String> = self
            .jit
            .ndefs
            .values()
            .filter(|e| e.playing)
            .map(|e| e.name.clone())
            .collect();

        // Pass 1: discover every `(src_name, is_control)` referenced and max channel count
        // in deterministic sorted order.
        let mut ndef_names: Vec<String> = self.jit.ndefs.keys().cloned().collect();
        ndef_names.sort();
        for consumer_name in &ndef_names {
            if let Some(graph) = self
                .jit
                .ndefs
                .get(consumer_name)
                .and_then(|e| e.graph.as_ref())
            {
                for node in &graph.nodes {
                    if let UgenOp::Param { name, .. } = &node.op
                        && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                    {
                        let entry = bus_channels_needed
                            .entry((src_name.clone(), is_ctrl))
                            .or_insert(1);
                        *entry = (*entry).max(ch.saturating_add(1));
                        consumer_deps.push((Some(consumer_name.clone()), src_name));
                    }
                }
            }
        }
        for (idx, spec) in self.inline_persistent.iter().enumerate() {
            for node in &spec.graph.nodes {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                {
                    let entry = bus_channels_needed
                        .entry((src_name.clone(), is_ctrl))
                        .or_insert(1);
                    *entry = (*entry).max(ch.saturating_add(1));
                    active_ndefs.insert(src_name.clone());
                    inline_deps.push((idx, src_name.clone()));
                    consumer_deps.push((None, src_name));
                }
            }
        }
        // Only activate referenced source `Ndef`s that feed a playing consumer.
        let mut changed = true;
        while changed {
            changed = false;
            for (consumer_opt, src_name) in &consumer_deps {
                if let Some(consumer_name) = consumer_opt
                    && active_ndefs.contains(consumer_name)
                    && active_ndefs.insert(src_name.clone())
                {
                    changed = true;
                }
            }
        }

        // Pass 2: allocate buses deterministically and attach `OutBus` writers to each source `Ndef`.
        for ((src_name, is_ctrl), ch_count) in bus_channels_needed {
            let bus = if is_ctrl {
                self.server.alloc_control_bus(ch_count.clamp(1, 16))
            } else {
                self.server.alloc_audio_bus(ch_count.clamp(1, 2))
            };
            allocated_buses.insert((src_name.clone(), is_ctrl), (bus.index, bus.channels));

            if let Some(entry) = self.jit.ndefs.get_mut(&src_name)
                && let Some(graph) = &mut entry.graph
                && !graph.outputs.is_empty()
            {
                let was_playing = entry.playing;
                if active_ndefs.contains(&src_name) {
                    entry.playing = true;
                }
                let outs = graph.outputs.clone();
                if let Ok(b_node) = graph.push(Rate::Scalar, UgenOp::Const(bus.index as f64)) {
                    let rate = if is_ctrl { Rate::Control } else { Rate::Audio };
                    for ch in 0..bus.channels {
                        let out_id = outs[ch % outs.len()];
                        let _ = graph.push(
                            rate,
                            UgenOp::OutBus {
                                bus: b_node,
                                channel: ch,
                                input: out_id,
                                mode: BusOutMode::Replace,
                                xfade: None,
                                is_control: is_ctrl,
                            },
                        );
                    }
                    if !was_playing {
                        graph.writes_explicit_bus = true;
                    } else if !graph.writes_explicit_bus && !is_ctrl {
                        // Source was also `.play`ed to speakers. Emit explicit bus 0 output too
                        // so `OutBus` to private bus does not mute speaker output.
                        if let Ok(b0) = graph.push(Rate::Scalar, UgenOp::Const(0.0)) {
                            for (ch, out_id) in outs.iter().copied().take(2).enumerate() {
                                let _ = graph.push(
                                    Rate::Audio,
                                    UgenOp::OutBus {
                                        bus: b0,
                                        channel: ch,
                                        input: out_id,
                                        mode: BusOutMode::Add,
                                        xfade: None,
                                        is_control: false,
                                    },
                                );
                            }
                            graph.writes_explicit_bus = true;
                        }
                    }
                }
            }
        }

        // Order dependent `Ndef`s topologically (Kahn) so chains of arbitrary length
        // run every source before its consumers, deterministically.
        let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
        for name in &ndef_names {
            indegree.insert(name.clone(), 0);
        }
        for (consumer_opt, src_name) in &consumer_deps {
            let Some(consumer_name) = consumer_opt else {
                continue;
            };
            if consumer_name == src_name
                || !self.jit.ndefs.contains_key(src_name)
                || !self.jit.ndefs.contains_key(consumer_name)
            {
                continue;
            }
            if adj
                .entry(src_name.clone())
                .or_default()
                .insert(consumer_name.clone())
            {
                *indegree.entry(consumer_name.clone()).or_insert(0) += 1;
            }
        }
        // Include `<>>` bus-routing edges so multi-hop and fan-out/fan-in chains order transitively.
        for src_name in &ndef_names {
            let Some(out_bus) = self.jit.ndefs.get(src_name).and_then(|e| e.routed_out_bus) else {
                continue;
            };
            for dst_name in &ndef_names {
                if dst_name == src_name {
                    continue;
                }
                if self
                    .jit
                    .ndefs
                    .get(dst_name)
                    .is_some_and(|e| e.routed_in_bus == Some(out_bus))
                    && adj
                        .entry(src_name.clone())
                        .or_default()
                        .insert(dst_name.clone())
                {
                    *indegree.entry(dst_name.clone()).or_insert(0) += 1;
                }
            }
        }
        if !adj.is_empty() {
            let mut ready: VecDeque<String> = indegree
                .iter()
                .filter(|&(_, &deg)| deg == 0)
                .map(|(k, _)| k.clone())
                .collect();
            let mut topo = Vec::with_capacity(ndef_names.len());
            while let Some(u) = ready.pop_front() {
                topo.push(u.clone());
                if let Some(neighbors) = adj.get(&u) {
                    for v in neighbors {
                        if let Some(deg) = indegree.get_mut(v) {
                            *deg = deg.saturating_sub(1);
                            if *deg == 0 {
                                ready.push_back(v.clone());
                            }
                        }
                    }
                }
            }
            // Enforce monotonic order along topological edges while preserving
            // unrelated Ndef orders.
            for u in &topo {
                let u_order = self.jit.ndefs.get(u).map(|e| e.order);
                if let (Some(uo), Some(neighbors)) = (u_order, adj.get(u)) {
                    for v in neighbors {
                        if let Some(dst) = self.jit.ndefs.get_mut(v)
                            && dst.order <= uo
                        {
                            dst.order = uo.saturating_add(10);
                        }
                    }
                }
            }
        }

        // Raise inline `{ ... }.play` consumers above every `Ndef` they read so `Ndef.ar/kr`
        // runs before the inline node in the same audio sample.
        for (idx, src_name) in inline_deps {
            if let Some(src) = self.jit.ndefs.get(&src_name) {
                let min_order = NDEF_ORDER_BASE
                    .saturating_add(src.order)
                    .saturating_add(10)
                    .saturating_add(idx as i32);
                if let Some(spec) = self.inline_persistent.get_mut(idx)
                    && spec.order < min_order
                {
                    spec.order = min_order;
                }
            }
        }

        // Pass 3: rewrite all `__ndef_kr_*` / `__ndef_ar_*` placeholder params to `UgenOp::InBus`.
        let rewrite_graph = |graph: &mut SynthGraph| {
            for node in &mut graph.nodes {
                if let UgenOp::Param { name, .. } = &node.op
                    && let Some((is_ctrl, ch, src_name)) = parse_ndef_marker(name)
                    && let Some(&(bus_idx, bus_ch)) = allocated_buses.get(&(src_name, is_ctrl))
                {
                    node.rate = if is_ctrl { Rate::Control } else { Rate::Audio };
                    node.op = UgenOp::InBus {
                        bus: bus_idx,
                        channel: ch.min(bus_ch.saturating_sub(1)),
                        is_control: is_ctrl,
                    };
                }
            }
        };

        for consumer_name in &ndef_names {
            if let Some(graph) = self
                .jit
                .ndefs
                .get_mut(consumer_name)
                .and_then(|e| e.graph.as_mut())
            {
                rewrite_graph(graph);
            }
        }
        for spec in &mut self.inline_persistent {
            rewrite_graph(&mut spec.graph);
        }
    }
}
