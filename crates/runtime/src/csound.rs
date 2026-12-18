//! Orchestra definitions and score events for one session.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rustel_audio::{InsertControls, InsertKey, InsertProvider};
use rustel_csound::{Event, Instrument, Program};
use rustel_jsruntime::CsoundSource;
use rustel_voice::{CsoundRequest, SampleLookup};
#[cfg(test)]
use rustel_voice::{SampleResolution, SpeechRequest};
use serde_json::{Map, Value};

use crate::score_import::{ImportRefusal, ScoreImportAccess};
use crate::session::RuntimeError;

/// Orchestra text retained for a fresh export session. Native instances are
/// rebuilt at the output sample rate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsoundSnapshot(Arc<SnapshotData>);

impl Default for CsoundSnapshot {
    fn default() -> Self {
        static EMPTY: std::sync::OnceLock<Arc<SnapshotData>> = std::sync::OnceLock::new();
        Self(Arc::clone(
            EMPTY.get_or_init(|| Arc::new(SnapshotData::default())),
        ))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SnapshotData {
    sources: Vec<String>,
    urls: BTreeSet<String>,
    initialized: bool,
}

impl CsoundSnapshot {
    /// Whether this snapshot holds what a new store holds: no source, no
    /// url and no load.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.sources.is_empty() && self.0.urls.is_empty() && !self.0.initialized
    }

    /// A snapshot of one orchestra source, for the tests of the rules that
    /// keep a snapshot.
    #[cfg(test)]
    pub(crate) fn of_source(source: &str) -> Self {
        Self(Arc::new(SnapshotData {
            sources: vec![source.to_owned()],
            urls: BTreeSet::new(),
            initialized: true,
        }))
    }

    /// Keep definitions from both snapshots, with newer definitions last.
    pub fn merge(&mut self, newer: &Self) -> Result<(), RuntimeError> {
        let mut merged = self.clone();
        let data = Arc::make_mut(&mut merged.0);
        for source in &newer.0.sources {
            data.sources.retain(|earlier| earlier != source);
            data.sources.push(source.clone());
        }
        data.urls.extend(newer.0.urls.iter().cloned());
        data.initialized |= newer.0.initialized;
        validate_snapshot_size(data)?;
        *self = merged;
        Ok(())
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn retained_snapshot_bytes(&self, limit: usize) -> Option<usize> {
        let data = &self.0;
        let mut bytes = std::mem::size_of::<SnapshotData>()
            .checked_add(2 * std::mem::size_of::<usize>())?
            .checked_add(
                data.sources
                    .capacity()
                    .checked_mul(std::mem::size_of::<String>())?,
            )?;
        if bytes > limit {
            return None;
        }
        for source in &data.sources {
            bytes = bytes.checked_add(source.capacity())?;
            if bytes > limit {
                return None;
            }
        }
        // Charge a full tree node per URL, including spare keys and edges.
        let node_bytes = 11 * std::mem::size_of::<String>() + 16 * std::mem::size_of::<usize>();
        for url in &data.urls {
            bytes = bytes.checked_add(node_bytes)?.checked_add(url.capacity())?;
            if bytes > limit {
                return None;
            }
        }
        Some(bytes)
    }
}

fn validate_snapshot_size(data: &SnapshotData) -> Result<(), RuntimeError> {
    if data.sources.len() > 256
        || data.urls.len() > 256
        || data.sources.iter().map(String::len).sum::<usize>()
            + data.urls.iter().map(String::len).sum::<usize>()
            > 16 * 1024 * 1024
    {
        Err(RuntimeError::ResourceLimit(
            "Csound orchestra history exceeds 256 sources or 16 MiB".into(),
        ))
    } else {
        Ok(())
    }
}

#[derive(Default)]
struct Store {
    allowed: bool,
    orchestra: Orchestra,
    revisions: HashMap<InsertKey, Program>,
    chains: HashSet<u64>,
    errors: Vec<String>,
    render_timeline: Option<RenderTimeline>,
    #[cfg(feature = "device-audio")]
    prepared: Option<HashMap<(InsertKey, u64), Option<f64>>>,
}

impl Store {
    /// Commits `snapshot`. A program compiled from the same sources stays,
    /// so its instances play on, and `compiled` is dropped. Else `compiled`
    /// plays the snapshot. With no program, the orchestra is pending.
    fn adopt(&mut self, snapshot: CsoundSnapshot, compiled: Option<Program>) {
        collect_errors(self);
        let program = self
            .orchestra
            .compiled_from(&snapshot.0.sources)
            .cloned()
            .or(compiled);
        prune_revisions(self, program.as_ref().map(Program::key));
        self.orchestra = match program {
            Some(program) => {
                self.revisions.insert(program.key(), program.clone());
                Orchestra::Compiled { snapshot, program }
            }
            None => Orchestra::Pending(snapshot),
        };
    }

    /// The program of the orchestra. A pending orchestra compiles here, and
    /// its snapshot keeps its value. A failed compile leaves it pending.
    fn program(&mut self) -> Result<Program, String> {
        let snapshot = match &self.orchestra {
            Orchestra::Pending(snapshot) => snapshot.clone(),
            Orchestra::Compiled { program, .. } => return Ok(program.clone()),
        };
        let program = Program::compile(&snapshot.0.sources)?;
        self.revisions.insert(program.key(), program.clone());
        self.orchestra = Orchestra::Compiled {
            snapshot,
            program: program.clone(),
        };
        Ok(program)
    }
}

/// The committed orchestra of a store.
enum Orchestra {
    /// The sources of the snapshot are not compiled. [`Store::program`]
    /// compiles them.
    Pending(CsoundSnapshot),
    /// `program` is compiled from the sources of `snapshot`. Its key is in
    /// the revisions of the store.
    Compiled {
        snapshot: CsoundSnapshot,
        program: Program,
    },
}

impl Default for Orchestra {
    fn default() -> Self {
        Self::Pending(CsoundSnapshot::default())
    }
}

impl Orchestra {
    fn snapshot(&self) -> &CsoundSnapshot {
        match self {
            Self::Pending(snapshot) | Self::Compiled { snapshot, .. } => snapshot,
        }
    }

    fn key(&self) -> Option<InsertKey> {
        match self {
            Self::Pending(_) => None,
            Self::Compiled { program, .. } => Some(program.key()),
        }
    }

    /// The program, when it is compiled from `sources`.
    fn compiled_from(&self, sources: &[String]) -> Option<&Program> {
        match self {
            Self::Compiled { snapshot, program } if snapshot.0.sources == sources => Some(program),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct RenderTimeline {
    saves: Arc<[(f64, CsoundSnapshot)]>,
    current: usize,
}

impl RenderTimeline {
    /// Makes the save that plays at `target_time` current. Gives the
    /// snapshot of that save when the current save changes.
    fn seek(&mut self, target_time: f64) -> Option<CsoundSnapshot> {
        let index = self
            .saves
            .partition_point(|(at, _)| *at <= target_time)
            .saturating_sub(1);
        if index == self.current {
            return None;
        }
        self.current = index;
        Some(self.saves[index].1.clone())
    }
}

#[derive(Clone, Default)]
pub(crate) struct State(
    Arc<Mutex<Store>>,
    #[cfg(feature = "supercollider")] crate::supercollider::State,
);

/// Explicit SuperCollider state transition staged inside a [`Candidate`].
#[cfg(feature = "supercollider")]
pub(crate) enum ScChange {
    /// Leave the active SuperCollider state unchanged (for Csound-only updates or restores).
    Keep,
    /// Replace the score-layer SuperCollider programs while keeping setup SynthDefs.
    Replace(crate::supercollider::Candidate),
    /// Update the persistent setup-layer SynthDefs from setup/prebake evaluation.
    ReplaceSetup(crate::supercollider::Candidate),
    /// Clear the score-layer SuperCollider programs while keeping setup SynthDefs.
    Clear,
}

pub(crate) struct Candidate {
    snapshot: CsoundSnapshot,
    program: Option<Program>,
    #[cfg(feature = "supercollider")]
    supercollider: ScChange,
}

impl Candidate {
    #[cfg(feature = "supercollider")]
    pub(crate) fn has_supercollider(&self) -> bool {
        matches!(
            self.supercollider,
            ScChange::Replace(_) | ScChange::ReplaceSetup(_)
        )
    }

    #[cfg(feature = "supercollider")]
    pub(crate) fn supercollider_preset_names(&self) -> &[String] {
        match &self.supercollider {
            ScChange::Replace(cand) | ScChange::ReplaceSetup(cand) => cand.preset_names(),
            ScChange::Keep | ScChange::Clear => &[],
        }
    }
}

impl State {
    pub(crate) fn new(allowed: bool) -> Self {
        Self(
            Arc::new(Mutex::new(Store {
                allowed,
                ..Store::default()
            })),
            #[cfg(feature = "supercollider")]
            crate::supercollider::State::default(),
        )
    }

    pub(crate) fn set_allowed(&self, allowed: bool) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .allowed = allowed;
    }

    pub(crate) fn require_permission(&self) -> Result<(), RuntimeError> {
        if self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .allowed
        {
            Ok(())
        } else {
            Err(RuntimeError::CsoundPermission)
        }
    }

    pub(crate) fn for_render(&self) -> Self {
        let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        Self(
            Arc::new(Mutex::new(Store {
                allowed: store.allowed,
                orchestra: Orchestra::Pending(store.orchestra.snapshot().clone()),
                render_timeline: store.render_timeline.clone(),
                ..Store::default()
            })),
            #[cfg(feature = "supercollider")]
            self.1.for_render(),
        )
    }

    pub(crate) fn with_render_timeline(
        &self,
        saves: Vec<(f64, CsoundSnapshot)>,
        #[cfg(feature = "supercollider")] sc_saves: Vec<(
            f64,
            Arc<crate::supercollider::ScRegistry>,
        )>,
    ) -> Self {
        let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        Self(
            Arc::new(Mutex::new(Store {
                allowed: store.allowed,
                orchestra: Orchestra::Pending(
                    saves
                        .first()
                        .map(|(_, snapshot)| snapshot)
                        .unwrap_or(store.orchestra.snapshot())
                        .clone(),
                ),
                render_timeline: (!saves.is_empty()).then(|| RenderTimeline {
                    saves: saves.into(),
                    current: 0,
                }),
                ..Store::default()
            })),
            #[cfg(feature = "supercollider")]
            self.1.with_render_timeline(sc_saves),
        )
    }

    pub(crate) fn snapshot(&self) -> CsoundSnapshot {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .orchestra
            .snapshot()
            .clone()
    }

    pub(crate) fn restore(&self, snapshot: &CsoundSnapshot) {
        self.commit(Some(Candidate {
            snapshot: snapshot.clone(),
            program: None,
            #[cfg(feature = "supercollider")]
            supercollider: ScChange::Keep,
        }));
    }

    pub(crate) fn stage(
        &self,
        effects: &[CsoundSource],
        access: &ScoreImportAccess,
    ) -> Result<Option<Candidate>, RuntimeError> {
        if effects.is_empty() {
            return Ok(None);
        }
        self.stage_from_snapshot(&self.snapshot(), effects, access)
    }

    pub(crate) fn stage_from_snapshot(
        &self,
        accepted: &CsoundSnapshot,
        effects: &[CsoundSource],
        access: &ScoreImportAccess,
    ) -> Result<Option<Candidate>, RuntimeError> {
        if !effects.is_empty() {
            self.require_permission()?;
        }
        let mut snapshot = accepted.clone();
        let data = Arc::make_mut(&mut snapshot.0);
        for effect in effects {
            let source = match effect {
                CsoundSource::Code(source) => source.clone(),
                CsoundSource::Url(specifier) => {
                    if data.urls.contains(specifier) {
                        continue;
                    }
                    let url = specifier
                        .strip_prefix("github:")
                        .map(|path| format!("https://raw.githubusercontent.com/{path}"))
                        .unwrap_or_else(|| specifier.clone());
                    let source = if url.starts_with("https:") || url.starts_with("http:") {
                        let url = access.approve(&url).map_err(|error| match error {
                            ImportRefusal::Untrusted { origin } => {
                                RuntimeError::UntrustedImport { origin }
                            }
                            ImportRefusal::Invalid(message) => RuntimeError::Message(message),
                        })?;
                        crate::score_import::fetch(&url).map_err(RuntimeError::Message)?
                    } else {
                        access
                            .local_orchestra(&url)
                            .map_err(RuntimeError::Message)?
                    };
                    data.urls.insert(specifier.clone());
                    source
                }
            };
            if !source.is_empty() && data.sources.last() != Some(&source) {
                data.sources.retain(|earlier| earlier != &source);
                data.sources.push(source);
            }
        }
        data.initialized |= !effects.is_empty();
        let kept = {
            let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if *data == *store.orchestra.snapshot().0 {
                return Ok(None);
            }
            // The commit keeps a program compiled from these sources.
            store.orchestra.compiled_from(&data.sources).is_some()
        };
        validate_snapshot_size(data)?;
        let program = if !effects.is_empty() && !kept {
            Some(Program::compile(&data.sources).map_err(RuntimeError::Message)?)
        } else {
            None
        };
        Ok(Some(Candidate {
            snapshot,
            program,
            #[cfg(feature = "supercollider")]
            supercollider: ScChange::Keep,
        }))
    }

    #[cfg(feature = "supercollider")]
    pub(crate) fn stage_supercollider(
        &self,
        compiled: rustel_supercollider::CompiledProgram,
        access: &ScoreImportAccess,
    ) -> Candidate {
        let snapshot = self.snapshot();
        let sc_cand = self.1.stage(compiled, access);
        Candidate {
            snapshot,
            program: None,
            supercollider: ScChange::Replace(sc_cand),
        }
    }

    #[cfg(feature = "supercollider")]
    pub(crate) fn attach_inline_supercollider(
        &self,
        existing: Option<Candidate>,
        sources: &[String],
        access: &ScoreImportAccess,
        is_setup: bool,
    ) -> Result<(Option<Candidate>, Option<rustel_core::Pattern>), RuntimeError> {
        if sources.is_empty() {
            return Ok((existing, None));
        }
        let joined = rustel_supercollider::join_inline_sources(sources);
        if joined.is_empty() {
            return Ok((existing, None));
        }
        let mut compiled = rustel_supercollider::compile_inline_synthdefs(&joined)
            .map_err(|diag| RuntimeError::Message(diag.message))?;
        let inline_pattern = compiled
            .has_pattern
            .then(|| std::mem::replace(&mut compiled.pattern, rustel_core::silence()));
        let sc_cand = self.1.stage(compiled, access);
        let change = if is_setup {
            ScChange::ReplaceSetup(sc_cand)
        } else {
            ScChange::Replace(sc_cand)
        };
        let mut candidate = existing.unwrap_or_else(|| Candidate {
            snapshot: self.snapshot(),
            program: None,
            supercollider: ScChange::Keep,
        });
        candidate.supercollider = change;
        Ok((Some(candidate), inline_pattern))
    }

    /// Stage a score-layer clear when the newly evaluated score contains no SuperCollider blocks.
    #[cfg(feature = "supercollider")]
    pub(crate) fn clear_supercollider_if_active(
        &self,
        existing: Option<Candidate>,
    ) -> Option<Candidate> {
        if !self.1.has_active_score_programs() {
            return existing;
        }
        let mut candidate = existing.unwrap_or_else(|| Candidate {
            snapshot: self.snapshot(),
            program: None,
            supercollider: ScChange::Keep,
        });
        if matches!(candidate.supercollider, ScChange::Keep) {
            candidate.supercollider = ScChange::Clear;
        }
        Some(candidate)
    }

    #[cfg(feature = "supercollider")]
    pub(crate) fn supercollider_state(&self) -> &crate::supercollider::State {
        &self.1
    }

    pub(crate) fn commit(&self, candidate: Option<Candidate>) {
        let Some(candidate) = candidate else { return };
        {
            let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
            store.adopt(candidate.snapshot, candidate.program);
        }
        #[cfg(feature = "supercollider")]
        match candidate.supercollider {
            ScChange::Keep => {}
            ScChange::Replace(sc_cand) => self.1.commit(sc_cand),
            ScChange::ReplaceSetup(sc_cand) => self.1.commit_setup(sc_cand),
            ScChange::Clear => self.1.clear_score_if_active(),
        }
    }

    pub(crate) fn score_changed(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .chains
            .clear();
    }

    pub(crate) fn ensure_ready(&self) -> Result<(), String> {
        self.program().map(|_| ())
    }

    pub(crate) fn take_errors(&self) -> Vec<String> {
        let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        collect_errors(&mut store);
        let current = store.orchestra.key();
        prune_revisions(&mut store, current);
        std::mem::take(&mut store.errors)
    }

    pub(crate) fn record_chain(&self, controls: &rustel_audio::OscillatorControls) {
        if controls.instrument.is_some_and(|instrument| {
            #[cfg(feature = "supercollider")]
            if instrument.key.plugin == rustel_supercollider::PLUGIN_ID {
                return false;
            }
            instrument.score().is_some()
        }) {
            self.0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .chains
                .insert(controls.insert_chain());
        }
    }

    /// The orbits of the Csound chains of the session. A Csound note with no
    /// plugin plays on the chain of its orbit. A Csound note with a plugin
    /// plays on a plugin chain, and that chain counts with the plugin chains.
    #[cfg(feature = "vst")]
    pub(crate) fn orbit_chains(&self) -> Vec<u64> {
        let store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let orbits = store.chains.iter().copied();
        orbits
            .filter(|chain| *chain < rustel_audio::MAX_ORBITS as u64)
            .collect()
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn named_chains(&self) -> Vec<u64> {
        #[cfg_attr(not(feature = "supercollider"), allow(unused_mut))]
        let mut out: Vec<u64> = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .chains
            .iter()
            .copied()
            .collect();
        #[cfg(feature = "supercollider")]
        out.extend(self.1.named_chains());
        out
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn discard(&self, controls: &rustel_audio::OscillatorControls) {
        let Some((key, id)) = score_key(controls) else {
            return;
        };
        let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(prepared) = &mut store.prepared {
            prepared.remove(&(key, id));
        }
        if let Some(program) = store.revisions.get(&key) {
            program.discard(id);
        }
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn track_live_events(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prepared
            .get_or_insert_with(HashMap::new);
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn admit(
        &self,
        event: &rustel_audio::AudioEvent,
        sample_rate: u32,
        queued_through: f64,
        render_frontier: impl FnOnce() -> f64,
    ) {
        let Some(key) = score_key(&event.controls) else {
            return;
        };
        let deadline = (event.target_frame as f64 / f64::from(sample_rate))
            .max(queued_through)
            .max(render_frontier());
        let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(target) = store
            .prepared
            .as_mut()
            .and_then(|events| events.get_mut(&key))
        {
            *target = Some(deadline);
        }
    }

    #[cfg(feature = "device-audio")]
    pub(crate) fn retain_queued<'a>(
        &self,
        controls: impl Iterator<Item = &'a rustel_audio::OscillatorControls>,
    ) {
        let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mut prepared) = store.prepared.take() else {
            return;
        };
        if prepared.is_empty() {
            store.prepared = Some(prepared);
            return;
        }
        let queued: HashSet<_> = controls.filter_map(score_key).collect();
        prepared.retain(|key, target| {
            let keep = target.is_some() || queued.contains(key);
            if !keep && let Some(program) = store.revisions.get(&key.0) {
                program.discard(key.1);
            }
            keep
        });
        store.prepared = Some(prepared);
    }

    /// The completed event-intake clock proves that each older score ID was either
    /// taken by its worker or discarded by the output queue.
    #[cfg(feature = "device-audio")]
    pub(crate) fn reap_completed(&self, seconds: f64) {
        let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mut prepared) = store.prepared.take() else {
            return;
        };
        prepared.retain(|key, target| {
            let keep = target.is_none_or(|target| target >= seconds);
            if !keep && let Some(program) = store.revisions.get(&key.0) {
                program.discard(key.1);
            }
            keep
        });
        store.prepared = Some(prepared);
    }

    fn program(&self) -> Result<Program, String> {
        self.require_permission()
            .map_err(|error| error.to_string())?;
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .program()
    }

    fn program_at(&self, target_time: f64) -> Result<Program, String> {
        {
            let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(snapshot) = store
                .render_timeline
                .as_mut()
                .and_then(|timeline| timeline.seek(target_time))
            {
                store.adopt(snapshot, None);
            }
        }
        self.program()
    }

    /// The copy of the Csound program of `key` at `rate`. A copy that does
    /// not start gives its error to [`Self::take_errors`].
    fn instance(&self, key: InsertKey, rate: u32) -> Option<Box<dyn rustel_audio::OrbitInsert>> {
        let program = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .revisions
            .get(&key)
            .cloned()?;
        match program.instance(rate) {
            Ok(instance) => Some(instance),
            Err(message) => {
                let mut store = self.0.lock().unwrap_or_else(|error| error.into_inner());
                if store.errors.len() < 64 && !store.errors.contains(&message) {
                    store.errors.push(message);
                }
                None
            }
        }
    }

    /// [`Self::provider`] for a render to a file: each plugin key goes to the
    /// render provider of the plugin host, which waits for each build while
    /// `stop` gives false. See [`crate::vst::render_provider`].
    #[cfg(feature = "vst")]
    pub(crate) fn render_provider(
        &self,
        stop: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<InsertProvider> {
        let (state, plugins) = (self.clone(), crate::vst::render_provider(stop));
        Arc::new(move |key, rate, slot| {
            if key.plugin == rustel_csound::PLUGIN_ID {
                return state.instance(key, rate);
            }
            #[cfg(feature = "supercollider")]
            if key.plugin == rustel_supercollider::PLUGIN_ID {
                return state.supercollider_state().instance(key, rate);
            }
            plugins.as_ref()?(key, rate, slot)
        })
    }

    #[cfg(any(feature = "device-audio", not(feature = "vst")))]
    pub(crate) fn provider(&self, wait: bool) -> Arc<InsertProvider> {
        let state = self.clone();
        Arc::new(move |key, rate, slot| {
            if key.plugin == rustel_csound::PLUGIN_ID {
                return state.instance(key, rate);
            }
            #[cfg(feature = "supercollider")]
            if key.plugin == rustel_supercollider::PLUGIN_ID {
                return state.supercollider_state().instance(key, rate);
            }
            #[cfg(feature = "vst")]
            {
                crate::vst::started()?.insert(key, rate, slot, wait)
            }
            #[cfg(not(feature = "vst"))]
            {
                let _ = (slot, wait);
                None
            }
        })
    }
}

pub(crate) struct Lookup<'a> {
    pub(crate) samples: &'a dyn SampleLookup,
    pub(crate) state: &'a State,
}

impl SampleLookup for Lookup<'_> {
    crate::delegate_sample_lookup_methods!(
        samples;
        resolve,
        time_stretch,
        note_range,
        bus_names,
        insert,
        insert_param,
        insert_speech,
    );

    fn csound(&self, request: &CsoundRequest<'_>) -> Result<InsertControls, String> {
        let program = self.state.program_at(request.target_time)?;
        let event = score_event(request)?;
        let id = program.prepare(event)?;
        #[cfg(feature = "device-audio")]
        if let Some(prepared) = &mut self
            .state
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .prepared
        {
            prepared.insert((program.key(), id), None);
        }
        Ok(InsertControls::new(program.key()).with_score(id))
    }

    #[cfg(feature = "supercollider")]
    fn supercollider(
        &self,
        request: &rustel_voice::ScVoiceRequest<'_>,
    ) -> Result<InsertControls, String> {
        self.state
            .supercollider_state()
            .registry_at(request.target_time)
            .resolve_request(request)
    }

    #[cfg(feature = "supercollider")]
    fn has_supercollider_synth(&self, name: &str, target_time: f64) -> bool {
        self.state
            .supercollider_state()
            .registry_at(target_time)
            .has_synth(name)
    }

    #[cfg(feature = "supercollider")]
    fn supercollider_consumed_controls(
        &self,
        value: &serde_json::Map<String, serde_json::Value>,
        target_time: f64,
    ) -> rustel_voice::ScConsumedControls {
        self.state
            .supercollider_state()
            .registry_at(target_time)
            .synth_consumed_controls(value)
    }
}

pub(crate) struct ValidationLookup<'a> {
    inner: &'a dyn SampleLookup,
    #[cfg(feature = "supercollider")]
    staged_sc_synths: &'a [String],
}

impl<'a> ValidationLookup<'a> {
    #[cfg(any(test, not(feature = "supercollider")))]
    pub(crate) fn new(inner: &'a dyn SampleLookup) -> Self {
        Self {
            inner,
            #[cfg(feature = "supercollider")]
            staged_sc_synths: &[],
        }
    }

    #[cfg(feature = "supercollider")]
    pub(crate) fn with_staged_sc(
        inner: &'a dyn SampleLookup,
        staged_sc_synths: &'a [String],
    ) -> Self {
        Self {
            inner,
            staged_sc_synths,
        }
    }
}

impl SampleLookup for ValidationLookup<'_> {
    crate::delegate_sample_lookup_methods!(
        inner;
        resolve,
        time_stretch,
        note_range,
        bus_names,
        insert,
        insert_param,
        insert_speech,
    );

    fn csound(&self, request: &CsoundRequest<'_>) -> Result<InsertControls, String> {
        score_event(request)?.validate()?;
        Ok(InsertControls::new(InsertKey::default()))
    }

    #[cfg(feature = "supercollider")]
    fn supercollider(
        &self,
        _request: &rustel_voice::ScVoiceRequest<'_>,
    ) -> Result<InsertControls, String> {
        Ok(InsertControls::new(InsertKey::default()))
    }

    #[cfg(feature = "supercollider")]
    fn has_supercollider_synth(&self, name: &str, target_time: f64) -> bool {
        self.staged_sc_synths.iter().any(|s| s == name)
            || self.inner.has_supercollider_synth(name, target_time)
    }

    #[cfg(feature = "supercollider")]
    fn supercollider_consumed_controls(
        &self,
        value: &serde_json::Map<String, serde_json::Value>,
        target_time: f64,
    ) -> rustel_voice::ScConsumedControls {
        self.inner
            .supercollider_consumed_controls(value, target_time)
    }
}

fn collect_errors(store: &mut Store) {
    for program in store.revisions.values() {
        for message in program.take_errors() {
            if store.errors.len() < 64 && !store.errors.contains(&message) {
                store.errors.push(message);
            }
        }
    }
}

fn prune_revisions(store: &mut Store, current: Option<InsertKey>) {
    let mut retired = Vec::new();
    store.revisions.retain(|key, program| {
        let keep = Some(*key) == current
            || program.pending_events() != 0
            || program.active_instances() != 0;
        if !keep {
            retired.push(program.clone());
        }
        keep
    });
    for program in retired {
        for message in program.take_errors() {
            if store.errors.len() < 64 && !store.errors.contains(&message) {
                store.errors.push(message);
            }
        }
    }
}

#[cfg(feature = "device-audio")]
fn score_key(controls: &rustel_audio::OscillatorControls) -> Option<(InsertKey, u64)> {
    let instrument = controls.instrument?;
    #[cfg(feature = "supercollider")]
    if instrument.key.plugin == rustel_supercollider::PLUGIN_ID {
        return None;
    }
    Some((instrument.key, instrument.score()?))
}

fn score_event(request: &CsoundRequest<'_>) -> Result<Event, String> {
    let value = request.value;
    let midi = value.contains_key("csoundm");
    let instrument = value
        .get(if midi { "csoundm" } else { "csound" })
        .ok_or("Csound instrument is missing")?;
    let instrument = match instrument {
        Value::String(name) => Instrument::Named(name.clone()),
        Value::Number(number) if midi => {
            Instrument::Number(number.as_f64().ok_or("invalid Csound instrument")?)
        }
        _ => return Err("Csound instrument must be a name or a csoundm number".into()),
    };
    let number = |key: &str, default: f64| -> Result<f64, String> {
        match value.get(key) {
            None => Ok(default),
            Some(value) => control_number(value)
                .filter(|value| value.is_finite())
                .ok_or_else(|| format!("Csound {key} must be a finite number")),
        }
    };
    let (p4, p5, frequency_key, frequency) = if midi {
        (
            12.0 * (request.frequency / 261.62558).log2() + 60.0,
            127.0 * number("gain", 1.0)? * number("velocity", 0.9)?,
            "frequency",
            request.frequency,
        )
    } else {
        (
            request.frequency.round(),
            number("gain", 0.8)? * 0.2,
            "freq",
            request.frequency.round(),
        )
    };
    let mut controls = value.clone();
    controls.shift_remove("csound");
    controls.shift_remove("csoundm");
    controls.insert(frequency_key.into(), Value::from(frequency));
    Ok(Event {
        instrument,
        p4,
        p5,
        p6: control_map(&controls),
        duration: request.duration_secs,
    })
}

fn control_map(value: &Map<String, Value>) -> String {
    value
        .iter()
        .flat_map(|(key, value)| [key.clone(), control_text(value)])
        .collect::<Vec<_>>()
        .join("/")
}

fn control_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value
            .as_f64()
            .map_or_else(|| value.to_string(), |value| value.to_string()),
        Value::String(value) => value.clone(),
        Value::Array(values) => values
            .iter()
            .map(|value| {
                if value.is_null() {
                    String::new()
                } else {
                    control_text(value)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn control_number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => Some(0.0),
        Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        Value::Number(value) => value.as_f64(),
        Value::String(_) | Value::Array(_) => {
            let text = control_text(value);
            let text = text.trim();
            if text.is_empty() {
                Some(0.0)
            } else {
                text.parse().ok()
            }
        }
        Value::Object(_) => None,
    }
}

/// Whether a note value plays a Csound instrument, built in or from an
/// orchestra.
pub(crate) fn plays_csound(value: &serde_json::Value) -> bool {
    value.get("csound").is_some() || value.get("csoundm").is_some()
}

#[cfg(test)]
mod tests {

    use super::*;

    #[cfg(feature = "device-audio")]
    #[test]
    fn snapshot_budget_includes_source_capacity_and_cached_urls() {
        let empty = CsoundSnapshot::default();
        let baseline = empty.retained_snapshot_bytes(usize::MAX).unwrap();
        let mut source = String::with_capacity(4_096);
        source.push_str("instr probe\nendin");
        let snapshot = CsoundSnapshot(Arc::new(SnapshotData {
            sources: vec![source],
            urls: BTreeSet::from(["https://example.test/probe.orc".to_owned()]),
            initialized: true,
        }));
        let bytes = snapshot.retained_snapshot_bytes(usize::MAX).unwrap();
        assert!(bytes > baseline + 4_096);
        assert_eq!(snapshot.retained_snapshot_bytes(bytes), Some(bytes));
        assert_eq!(snapshot.retained_snapshot_bytes(bytes - 1), None);
        assert_eq!(empty.retained_snapshot_bytes(0), None);
    }

    #[cfg(feature = "device-audio")]
    #[test]
    fn pending_scores_survive_until_output_completes_or_the_backlog_drops_them() {
        let state = State::new(true);
        let program = match state.program() {
            Ok(program) => program,
            Err(error)
                if std::env::var_os("RUSTEL_CSOUND_LIBRARY").is_none()
                    && error.contains("Csound 6 is not available") =>
            {
                return;
            }
            Err(error) => panic!("native Csound failed: {error}"),
        };
        state.track_live_events();
        let lookup = Lookup {
            samples: &rustel_voice::BundledOnly,
            state: &state,
        };
        let value = serde_json::json!({"csound": "triangle"});
        let controls = || rustel_audio::OscillatorControls {
            instrument: Some(
                lookup
                    .csound(&CsoundRequest {
                        value: value.as_object().unwrap(),
                        frequency: 440.0,
                        duration_secs: 0.1,
                        target_time: 0.0,
                    })
                    .unwrap(),
            ),
            ..Default::default()
        };
        let queued = controls();
        let _refused = controls();
        assert_eq!(program.pending_events(), 2);
        state.retain_queued(std::iter::once(&queued));
        assert_eq!(program.pending_events(), 1);
        let event = rustel_audio::AudioEvent {
            onset_id: 1,
            generation: 1,
            ui_visuals: 0,
            target_frame: 8_000,
            onset_lead: 0.0,
            freq_hz: 440.0,
            gain: 1.0,
            duration_secs: 0.1,
            controls: queued,
            sample: None,
            wavetable: None,
            synth: None,
            cut: None,
        };
        state.admit(&event, 8_000, 1.0, || 0.5);
        state.retain_queued(std::iter::empty());
        state.reap_completed(1.0);
        assert_eq!(program.pending_events(), 1);
        state.reap_completed(1.001);
        assert_eq!(program.pending_events(), 0);
        let late = rustel_audio::AudioEvent {
            controls: controls(),
            ..event
        };
        state.admit(&late, 8_000, 1.0, || 2.0);
        state.reap_completed(1.5);
        assert_eq!(program.pending_events(), 1);
        state.reap_completed(2.0);
        assert_eq!(program.pending_events(), 1);
        state.reap_completed(2.001);
        assert_eq!(program.pending_events(), 0);
        let held = rustel_audio::AudioEvent {
            controls: controls(),
            ..event
        };
        state.admit(&held, 8_000, 4.0, || 2.0);
        state.reap_completed(3.0);
        assert_eq!(program.pending_events(), 1);
        state.reap_completed(4.0);
        assert_eq!(program.pending_events(), 1);
        state.reap_completed(4.001);
        assert_eq!(program.pending_events(), 0);
        let dropped = controls();
        let other = CsoundSnapshot(Arc::new(SnapshotData {
            sources: vec!["instr other\nendin".into()],
            ..SnapshotData::default()
        }));
        state.restore(&other);
        assert_eq!(state.snapshot(), other);
        {
            let store = state.0.lock().unwrap();
            assert!(matches!(store.orchestra, Orchestra::Pending(_)));
            assert!(store.revisions.contains_key(&program.key()));
        }
        assert_eq!(program.pending_events(), 1);
        state.discard(&dropped);
        assert_eq!(program.pending_events(), 0);
        assert!(state.take_errors().is_empty());
        assert!(state.0.lock().unwrap().revisions.is_empty());
    }

    /// A rollback, a commit or a recovery to the sources in play keeps the
    /// program that plays them, so its notes ring on. A stage to those
    /// sources compiles no program. The first note does not change the
    /// committed snapshot.
    #[test]
    fn the_sources_in_play_keep_their_program() {
        let state = State::new(true);
        let seed = state.snapshot();
        let program = match state.program() {
            Ok(program) => program,
            Err(error)
                if std::env::var_os("RUSTEL_CSOUND_LIBRARY").is_none()
                    && error.contains("Csound 6 is not available") =>
            {
                return;
            }
            Err(error) => panic!("native Csound failed: {error}"),
        };
        let key = |state: &State| state.program().map(|program| program.key());
        let in_revisions = |state: &State| {
            let store = state.0.lock().unwrap();
            store.revisions.contains_key(&program.key())
        };
        let access = ScoreImportAccess::default();
        let rollback = state.stage_from_snapshot(&seed, &[], &access).unwrap();
        state.commit(rollback);
        assert_eq!(key(&state), Ok(program.key()));
        assert_eq!(state.snapshot(), seed);
        let initialized = state
            .stage(&[CsoundSource::Code(String::new())], &access)
            .unwrap();
        assert!(
            initialized
                .as_ref()
                .is_some_and(|candidate| candidate.program.is_none())
        );
        state.commit(initialized);
        assert!(in_revisions(&state));
        assert_ne!(state.snapshot(), seed);
        assert_eq!(key(&state), Ok(program.key()));
        state.restore(&seed);
        assert!(in_revisions(&state));
        assert_eq!(state.snapshot(), seed);
        assert_eq!(key(&state), Ok(program.key()));
    }

    #[test]
    fn score_conventions_preserve_custom_controls() {
        let value = serde_json::json!({"csound": "pad", "cutoff": 2400, "gain": "0.5", "optional": null, "values": [1,null,2]});
        let request = CsoundRequest {
            value: value.as_object().unwrap(),
            frequency: 440.4,
            duration_secs: 0.25,
            target_time: 0.0,
        };
        let event = score_event(&request).unwrap();
        assert_eq!(event.p4, 440.0);
        assert_eq!(event.p5, 0.1);
        assert_eq!(event.duration, 0.25);
        assert!(event.p6.contains("cutoff/2400"));
        assert!(event.p6.contains("freq/440"));
        assert!(!event.p6.contains("csound/"));
        assert!(event.p6.contains("optional//values/1,,2"));
        let value = serde_json::json!({"csoundm": 1.25, "gain": 0.5, "velocity": 0.8});
        let request = CsoundRequest {
            value: value.as_object().unwrap(),
            frequency: 440.4,
            duration_secs: 0.25,
            target_time: 0.0,
        };
        let event = score_event(&request).unwrap();
        assert!((event.p4 - 69.0157).abs() < 0.0001);
        assert!((event.p5 - 50.8).abs() < 0.0001);
        assert!(event.p6.contains("frequency/440.4"));
        assert!(!event.p6.contains("csoundm/"));
    }

    /// A lookup that only answers speech, to prove the wrappers hand a
    /// speech request to the bank they wrap instead of answering it
    /// themselves with the no-speech default.
    struct SpeechSpy {
        seen: std::cell::Cell<bool>,
    }

    impl SampleLookup for SpeechSpy {
        fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> SampleResolution {
            SampleResolution::Unknown
        }

        fn insert_speech(&self, _request: &SpeechRequest<'_>) -> Result<SampleResolution, String> {
            self.seen.set(true);
            Ok(SampleResolution::Loading)
        }
    }

    #[test]
    fn wrapped_lookups_forward_speech_to_the_bank_they_wrap() {
        let request = SpeechRequest {
            text: "hello",
            params: rustel_talkit::params::Params::default(),
        };
        let spy = SpeechSpy {
            seen: std::cell::Cell::new(false),
        };
        assert!(matches!(
            ValidationLookup::new(&spy).insert_speech(&request),
            Ok(SampleResolution::Loading)
        ));
        assert!(spy.seen.get());
        spy.seen.set(false);
        let state = State::new(false);
        let lookup = Lookup {
            samples: &spy,
            state: &state,
        };
        assert!(matches!(
            lookup.insert_speech(&request),
            Ok(SampleResolution::Loading)
        ));
        assert!(spy.seen.get());
    }
}
