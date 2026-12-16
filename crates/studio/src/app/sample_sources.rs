//! The Settings Sources page and the sample library behind it: rows for shipped
//! packs and user imports, handing imported sources to the library, and
//! refreshing or downloading packs to disk (one pack, the sounds a score names,
//! or the whole library). Also covers measuring and clearing the sample cache,
//! the status and log lines for sources that finished loading or whose banks
//! another import hides, and the list of running background jobs that these
//! downloads feed.

use super::*;

/// How often the cache-size row remeasures while downloads are writing
/// files - a full walk is costly, but a static MiB while packing grows is
/// worse.
const CACHE_MEASURE_WHILE_DOWNLOADING: Duration = Duration::from_secs(2);

/// What to say when imports finish: one line for the footer, and one line
/// per source for the log.
///
/// They are not the same sentence. The footer is short, shortens paths to
/// the setting, and can afford to point at the log. The log is where the
/// pointing ends: it gets the whole path and the actual reason, because a
/// log line that says "see Log" is a line that says nothing to the only
/// person reading it. A failure's line carries its source's alert key.
pub(super) struct SettledSources {
    pub(super) status: Option<String>,
    pub(super) log: Vec<(LogLevel, String, Option<String>)>,
}

/// One pack the studio ships with, as its row on Sources reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShippedSource {
    pub(super) source: rustel_runtime::samples::DefaultSource,
    /// Sounds the library knows under it; zero until its list is in.
    pub(super) sounds: usize,
    /// Distinct files those sounds name.
    pub(super) files: usize,
    /// Files of those already on disk in the host cache.
    pub(super) cached_files: usize,
    /// Bytes those cached files take on disk.
    pub(super) cache_bytes: u64,
    /// Counts have been measured since startup or the last completed
    /// download, and the pack has files or no manifest was on its way.
    pub(super) counts_ready: bool,
    /// Every file url this pack has named across refreshes - so a row can
    /// show more on disk than the current manifest lists.
    pub(super) seen_files: HashSet<Arc<str>>,
    /// Its files on their way onto disk, once asked for. Cleared when
    /// done, so the row reads its cached count instead.
    pub(super) cache: Option<super::super::settings::SourceCacheProgress>,
}

impl ShippedSource {
    /// The state column at rest: what the pack holds, or that its list is
    /// not in yet.
    fn state(&self, library_loading: bool) -> String {
        let empty = self.sounds == 0 && self.files == 0 && self.cached_files == 0;
        if empty && library_loading {
            "fetching its list…".to_owned()
        } else if !self.counts_ready {
            "checking files…".to_owned()
        } else if empty {
            "-".to_owned()
        } else {
            super::super::settings::source_cache_state(
                self.sounds,
                self.cached_files,
                self.files,
                self.cache_bytes,
            )
        }
    }

    fn row(&self, library_loading: bool) -> super::super::settings::SourceRow {
        super::super::settings::SourceRow {
            spec: self.source.url.clone(),
            label: self.source.name.clone(),
            state: self.state(library_loading),
            dimmed: self.sounds == 0,
            shipped: true,
            local: false,
            cache_fill: (self.counts_ready && (self.files > 0 || self.cached_files > 0))
                .then_some((self.cached_files, self.files)),
            cache: self.cache.clone(),
        }
    }
}

/// A user import as the Sources page follows it: local folders skip the
/// cache counts; remote packs show the same fraction a shipped pack does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UserSource {
    pub(super) spec: String,
    pub(super) local: bool,
    pub(super) sounds: usize,
    files: usize,
    cached_files: usize,
    cache_bytes: u64,
    counts_ready: bool,
    seen_files: HashSet<Arc<str>>,
    pub(super) cache: Option<super::super::settings::SourceCacheProgress>,
}

/// Source counts measured away from the event loop. Rows carry their seen URLs
/// into the next walk, but download progress belongs to the UI.
struct SourceRows {
    shipped: Vec<ShippedSource>,
    users: Vec<UserSource>,
}

impl SourceRows {
    /// The counts of each row. The walk opens a cache file for each file of
    /// a pack, so it ends early once `stop` is true: no one reads its rows.
    fn measure(
        mut self,
        library: &rustel_runtime::samples::SampleLibrary,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Self {
        let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
        let manifests_settled = library.manifests_pending() == 0;
        let reports = library.global_source_reports();
        for shipped in &mut self.shipped {
            if stopped() {
                return self;
            }
            let (sounds, urls) = library.default_source_files(&shipped.source);
            shipped.sounds = sounds;
            shipped.files = urls.len();
            shipped.seen_files.extend(urls);
            let seen = shipped.seen_files.iter().take_while(|_| !stopped());
            (shipped.cached_files, shipped.cache_bytes) = library.count_cached_urls(seen);
            shipped.counts_ready = shipped.files > 0 || manifests_settled;
        }
        for user in &mut self.users {
            if stopped() {
                return self;
            }
            let (sounds, urls) = library.import_source_files(&user.spec);
            user.sounds = sounds;
            user.files = urls.len();
            if user.local {
                user.cached_files = user.files;
                user.cache_bytes = 0;
            } else {
                user.seen_files.extend(urls);
                let seen = user.seen_files.iter().take_while(|_| !stopped());
                (user.cached_files, user.cache_bytes) = library.count_cached_urls(seen);
            }
            // A refetch keeps the previous banks while its new list loads.
            user.counts_ready = user.local
                || reports
                    .iter()
                    .find(|report| report.spec == user.spec)
                    .is_none_or(|report| {
                        report.state != rustel_runtime::samples::GlobalSourceState::Loading
                    });
        }
        self
    }
}

/// One source walk at a time. Invalidated work is drained before another starts.
/// The walk stops when its measurement drops, as at the end of the app: the
/// walk holds the sample library, and so the loader threads of the library.
pub(super) struct SourceMeasurement {
    receiver: std::sync::mpsc::Receiver<SourceRows>,
    invalidated: bool,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl SourceMeasurement {
    fn spawn(
        measure: impl FnOnce(&std::sync::atomic::AtomicBool) -> SourceRows + Send + 'static,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("sample-source-counts".into())
            .spawn(move || {
                let _ = sender.send(measure(&stopped));
            })?;
        Ok(Self {
            receiver,
            invalidated: false,
            stop,
        })
    }
}

impl Drop for SourceMeasurement {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Requests made during a walk are combined for its next turn.
#[derive(Default)]
pub(super) struct SourceRefresh {
    shipped: bool,
    users: bool,
}

/// What to say when imports that were still being read have landed.
///
/// `None` while nothing settled this poll. One source names itself; more
/// than one is counted, because a studio starting with a shelf of them
/// should not print a paragraph.
pub(super) fn settled_sources(
    before: &[rustel_runtime::samples::GlobalSourceReport],
    now: &[rustel_runtime::samples::GlobalSourceReport],
    full_paths: bool,
    quiet: Option<&str>,
) -> Option<SettledSources> {
    use rustel_runtime::samples::GlobalSourceState;
    let was_loading = |spec: &str| {
        before
            .iter()
            .any(|report| report.spec == spec && report.state == GlobalSourceState::Loading)
    };
    let settled: Vec<&rustel_runtime::samples::GlobalSourceReport> = now
        .iter()
        .filter(|report| report.state != GlobalSourceState::Loading && was_loading(&report.spec))
        .collect();
    let (mut sounds, mut failed) = (0usize, 0usize);
    let count = |settled: &[&rustel_runtime::samples::GlobalSourceReport],
                 sounds: &mut usize,
                 failed: &mut usize| {
        for report in settled {
            match &report.state {
                GlobalSourceState::Ready { banks } => *sounds += banks,
                GlobalSourceState::Missing(_) | GlobalSourceState::Failed(_) => *failed += 1,
                GlobalSourceState::Loading | GlobalSourceState::Off => {}
            }
        }
    };
    // Every source that settled says what happened to it, by its whole
    // name, in the log. A batch of five that half worked is five lines
    // here and one line in the footer.
    let log: Vec<(LogLevel, String, Option<String>)> = settled
        .iter()
        .filter_map(|report| match &report.state {
            GlobalSourceState::Ready { banks } => Some((
                LogLevel::Info,
                format!("{} - {banks} sound(s) imported", report.spec),
                None,
            )),
            GlobalSourceState::Missing(_) => {
                Some((LogLevel::Info, missing_source(&report.spec), None))
            }
            GlobalSourceState::Failed(why) => Some((
                LogLevel::Warn,
                format!("{} could not be imported: {why}", report.spec),
                Some(super::super::engine::import_alert(&report.spec)),
            )),
            GlobalSourceState::Loading | GlobalSourceState::Off => None,
        })
        .collect();
    // The log above covers every source that settled. The status line is
    // the one a take may have already claimed, so a quiet source is left
    // out of the sentence - and a batch of nothing else has none to say.
    let speaking: Vec<&rustel_runtime::samples::GlobalSourceReport> = settled
        .iter()
        .copied()
        .filter(|report| quiet != Some(report.spec.as_str()))
        .collect();
    count(&speaking, &mut sounds, &mut failed);
    let status = match speaking.as_slice() {
        [] => {
            return (!log.is_empty()).then_some(SettledSources { status: None, log });
        }
        [only] => match &only.state {
            GlobalSourceState::Ready { banks } => format!(
                "{} - {banks} sound(s) imported",
                status_sample_source(&only.spec, full_paths)
            ),
            GlobalSourceState::Missing(why) | GlobalSourceState::Failed(why) => {
                status_sample_source_error(&only.spec, why, full_paths)
            }
            GlobalSourceState::Loading | GlobalSourceState::Off => return None,
        },
        many if failed == 0 => format!("{} source(s) imported - {sounds} sound(s)", many.len()),
        many => format!(
            "{} of {} source(s) imported - {sounds} sound(s); see Log",
            many.len() - failed,
            many.len()
        ),
    };
    Some(SettledSources {
        status: Some(status),
        log,
    })
}

/// The log's line for a local source whose folder is not there. Not a
/// warning: the folder may be on a drive that is unplugged, and the row
/// stays on Sources until it is removed there.
pub(super) fn missing_source(spec: &str) -> String {
    format!("{spec} is missing - Settings → Samples to remove it")
}

/// Imports that brought banks the catalogue is filing under some other
/// import: the spec, how many it lost, and how many it claimed.
///
/// Banks are keyed by name across every import and the last row in wins,
/// so a folder and one of its own subfolders - the obvious second thing to
/// try when the first drop did not show what you expected - leave one of
/// the two with a heading, a count it earned, and no rows under it.
pub(super) fn shadowed_banks(
    reports: &[rustel_runtime::samples::GlobalSourceReport],
    catalogue: &[rustel_runtime::samples::SoundEntry],
) -> Vec<(String, usize, usize)> {
    let mut showing: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for entry in catalogue {
        if entry.origin != rustel_runtime::samples::SoundOrigin::Global {
            continue;
        }
        if let Some(import) = entry.import.as_deref() {
            *showing.entry(import).or_default() += 1;
        }
    }
    reports
        .iter()
        .filter_map(|report| {
            let rustel_runtime::samples::GlobalSourceState::Ready { banks } = report.state else {
                return None;
            };
            let listed = showing.get(report.spec.as_str()).copied().unwrap_or(0);
            let lost = banks.checked_sub(listed).filter(|lost| *lost > 0)?;
            Some((report.spec.clone(), lost, banks))
        })
        .collect()
}

/// The folder a local source names: a `local:` spec, or an absolute path.
pub(super) fn sample_source_folder(spec: &str) -> Option<&std::path::Path> {
    let spec = spec.trim();
    if let Some(folder) = spec.strip_prefix("local:") {
        Some(std::path::Path::new(folder.trim()))
    } else {
        let path = std::path::Path::new(spec);
        path.is_absolute().then_some(path)
    }
}

/// Remote source names remain useful addresses; local folders follow the
/// same privacy setting as saved files, without changing the stored source.
pub(super) fn status_sample_source(spec: &str, full: bool) -> String {
    if !full && let Some(folder) = sample_source_folder(spec) {
        status_file_path(folder, false)
    } else {
        spec.trim().to_owned()
    }
}

pub(super) fn status_sample_source_error(spec: &str, reason: &str, full: bool) -> String {
    let label = status_sample_source(spec, full);
    // Filesystem diagnostics can contain canonical paths or nested names
    // that differ from the source spelling. Their full detail stays in Log.
    if !full && sample_source_folder(spec).is_some() {
        format!("{label} - could not import; see Log")
    } else {
        format!("{label}: {reason}")
    }
}

/// A sound that failed to load is said as its URL, then why. A local file
/// keeps only its file name on the status line, as saved files do, so the
/// reason fits the line; the Log keeps the whole URL. Any other shape is
/// shown as it came.
pub(super) fn status_sample_failure(message: &str, full: bool) -> String {
    if full {
        return message.to_owned();
    }
    match message
        .strip_prefix("file://")
        .and_then(|rest| rest.split_once(": "))
    {
        Some((path, reason)) => format!(
            "{}: {reason}",
            status_file_path(std::path::Path::new(path), false)
        ),
        None => message.to_owned(),
    }
}

impl App {
    /// Show the report already observed for this import. A local scan can
    /// finish before adoption returns, so its receipt must not wait for a
    /// later poll to observe a state change that has already happened.
    pub(super) fn show_sample_source_status(&mut self, spec: &str, pending: &str) {
        use rustel_runtime::samples::GlobalSourceState;
        let Some(state) = self
            .source_reports
            .iter()
            .find(|report| report.spec == spec.trim())
            .map(|report| &report.state)
        else {
            return;
        };
        let label = status_sample_source(spec, self.ui_settings.show_full_paths);
        self.status = match state {
            GlobalSourceState::Ready { banks } => {
                format!("{label} - {banks} sound(s) imported")
            }
            GlobalSourceState::Loading => format!("{label} - {pending}"),
            GlobalSourceState::Missing(why) | GlobalSourceState::Failed(why) => {
                status_sample_source_error(spec, why, self.ui_settings.show_full_paths)
            }
            GlobalSourceState::Off => return,
        };
    }

    /// The imported sources as the Sources page reads them: what each one
    /// is, and what it brought or why it did not.
    pub(super) fn source_rows(&self) -> Vec<super::super::settings::SourceRow> {
        use rustel_runtime::samples::GlobalSourceState;
        let mut rows: Vec<super::super::settings::SourceRow> = self
            .prefs
            .sample_sources
            .iter()
            .map(|source| {
                let spec = source.spec.trim();
                let tracked = self.user_sources.iter().find(|user| user.spec == spec);
                let local = tracked.is_some_and(|user| user.local)
                    || rustel_runtime::samples::source_is_local(spec);
                let state = self
                    .source_reports
                    .iter()
                    .find(|report| report.spec == spec)
                    .map(|report| report.state.clone());
                // Each renamed bank under the name it plays as, the
                // player's alias or the automatic one. Only a ready row
                // reads it.
                let alias_detail = || {
                    self.worker.library().and_then(|library| {
                        let mut banks: Vec<String> = library
                            .automatic_aliases_for_import(spec)
                            .into_iter()
                            .map(|(from, _)| from)
                            .collect();
                        if let Some(manual) = self.prefs.sample_source_renames.get(&source.spec) {
                            banks.extend(manual.keys().cloned());
                        }
                        banks.sort();
                        banks.dedup();
                        let aliases: Vec<String> = banks
                            .into_iter()
                            .filter_map(|from| {
                                let to = library.alias_for_import(spec, &from);
                                (to != from).then(|| format!("{from}→{to}"))
                            })
                            .collect();
                        (!aliases.is_empty()).then(|| aliases.join(", "))
                    })
                };
                let (state, dimmed, cache_fill) = match state {
                    Some(GlobalSourceState::Ready { banks }) => {
                        let decorate = |state: String| {
                            alias_detail()
                                .map_or(state.clone(), |aliases| format!("{state} · {aliases}"))
                        };
                        if local {
                            (decorate(format!("{banks} sound(s)")), false, None)
                        } else if tracked.is_some_and(|user| !user.counts_ready) {
                            (decorate("checking files…".into()), false, None)
                        } else if let Some(user) = tracked.filter(|user| user.files > 0) {
                            (
                                decorate(super::super::settings::source_cache_state(
                                    user.sounds.max(banks),
                                    user.cached_files,
                                    user.files,
                                    user.cache_bytes,
                                )),
                                false,
                                Some((user.cached_files, user.files)),
                            )
                        } else {
                            (decorate(format!("{banks} sound(s)")), false, None)
                        }
                    }
                    Some(GlobalSourceState::Loading) => ("fetching…".to_owned(), false, None),
                    Some(GlobalSourceState::Missing(why)) => {
                        (format!("missing - {why}"), true, None)
                    }
                    Some(GlobalSourceState::Failed(why)) => (format!("failed - {why}"), true, None),
                    Some(GlobalSourceState::Off) | None if !source.enabled => {
                        ("off".to_owned(), true, None)
                    }
                    _ => ("-".to_owned(), true, None),
                };
                super::super::settings::SourceRow {
                    spec: source.spec.clone(),
                    label: String::new(),
                    state,
                    dimmed,
                    shipped: false,
                    local,
                    cache_fill,
                    cache: tracked.and_then(|user| user.cache.clone()),
                }
            })
            .collect();
        // Named as a set: what makes one folder's name enough is the other
        // folders it is listed with.
        let labels = super::super::reference::source_labels(
            &rows.iter().map(|row| row.spec.clone()).collect::<Vec<_>>(),
        );
        for (row, label) in rows.iter_mut().zip(labels) {
            row.label = label;
        }
        // Then the packs the studio ships with, after the player's own:
        // they are the library's, listed so their download can be asked
        // for and followed pack by pack, and drawn apart from the imports.
        rows.extend(
            self.shipped_sources
                .iter()
                .map(|shipped| shipped.row(self.library_loading)),
        );
        rows
    }

    fn refresh_shipped_sources(&mut self) {
        self.source_refresh.shipped = true;
        self.measure_source_rows();
    }

    fn refresh_user_sources(&mut self) {
        self.reconcile_user_sources();
        self.source_refresh.users = true;
        self.measure_source_rows();
    }

    /// Membership follows preferences immediately, even while counts are pending.
    fn reconcile_user_sources(&mut self) {
        if self.user_sources.len() == self.prefs.sample_sources.len()
            && self
                .user_sources
                .iter()
                .zip(&self.prefs.sample_sources)
                .all(|(user, source)| user.spec == source.spec.trim())
        {
            return;
        }
        let mut previous = std::mem::take(&mut self.user_sources);
        self.user_sources = self
            .prefs
            .sample_sources
            .iter()
            .map(|source| {
                let spec = source.spec.trim().to_owned();
                if let Some(at) = previous.iter().position(|user| user.spec == spec) {
                    return previous.remove(at);
                }
                UserSource {
                    local: rustel_runtime::samples::source_is_local(&spec),
                    spec,
                    sounds: 0,
                    files: 0,
                    cached_files: 0,
                    cache_bytes: 0,
                    counts_ready: false,
                    seen_files: HashSet::new(),
                    cache: None,
                }
            })
            .collect();
        self.dirty_frame = true;
    }

    /// Library enumeration and cache-file probes run off the UI thread, including
    /// the first poll after startup. Requests share a single background walk.
    fn measure_source_rows(&mut self) {
        if self.source_measure.is_some()
            || self.cache_clear.is_some()
            || !(self.source_refresh.shipped || self.source_refresh.users)
        {
            return;
        }
        let Some(library) = self.worker.library() else {
            return;
        };
        let rows = SourceRows {
            shipped: if self.source_refresh.shipped {
                self.shipped_sources.clone()
            } else {
                Vec::new()
            },
            users: if self.source_refresh.users {
                self.user_sources.clone()
            } else {
                Vec::new()
            },
        };
        if let Ok(measurement) = SourceMeasurement::spawn(move |stop| rows.measure(&library, stop))
        {
            self.source_measure = Some(measurement);
            self.source_refresh = SourceRefresh::default();
        }
    }

    fn poll_source_measurement(&mut self) {
        let Some(measurement) = &self.source_measure else {
            self.measure_source_rows();
            return;
        };
        let result = match measurement.receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            result => result,
        };
        let invalidated = measurement.invalidated;
        self.source_measure = None;
        if let Ok(rows) = result
            && !invalidated
        {
            self.reconcile_user_sources();
            for mut measured in rows.shipped {
                if let Some(current) = self
                    .shipped_sources
                    .iter_mut()
                    .find(|current| current.source == measured.source)
                {
                    measured.cache = current.cache.clone();
                    if *current != measured {
                        *current = measured;
                        self.dirty_frame = true;
                    }
                }
            }
            for mut measured in rows.users {
                if let Some(current) = self
                    .user_sources
                    .iter_mut()
                    .find(|current| current.spec == measured.spec)
                {
                    measured.cache = current.cache.clone();
                    if *current != measured {
                        *current = measured;
                        self.dirty_frame = true;
                    }
                }
            }
        }
        self.measure_source_rows();
    }

    /// Cache mutations make an older count unusable. Keep its worker in flight
    /// until it finishes, then measure the current rows again.
    fn invalidate_source_measurement(&mut self) {
        if let Some(measurement) = &mut self.source_measure {
            measurement.invalidated = true;
        }
        self.source_refresh = SourceRefresh {
            shipped: true,
            users: true,
        };
    }

    /// Fetch one shipped pack onto disk, from `c` on its row: the files
    /// it names that are not there already, behind whatever a score is
    /// about to play. Its row counts them down.
    ///
    /// Queuing thousands of files is a directory walk and must not run on
    /// the UI thread, or repeated `c` presses freeze the sheet. A pack that
    /// is already caching ignores further presses until it finishes.
    pub(super) fn cache_default_source(&mut self, at: usize) {
        let Some(library) = self.worker.library() else {
            self.status = "the sample library is not up yet".into();
            self.dirty_frame = true;
            return;
        };
        self.poll_source_measurement();
        let Some(shipped) = self.shipped_sources.get(at) else {
            return;
        };
        let name = shipped.source.name.clone();
        if !shipped.counts_ready {
            self.status = format!("{name} - file counts are not in yet; try again in a moment");
            self.dirty_frame = true;
            return;
        }
        if shipped.sounds == 0 {
            self.status = format!("{name} - its list of sounds is not in yet");
            self.dirty_frame = true;
            return;
        }
        if shipped
            .cache
            .as_ref()
            .is_some_and(|progress| !progress.done())
        {
            self.status = format!("{name} - still caching; wait for the row to finish");
            self.dirty_frame = true;
            return;
        }
        let source = shipped.source.clone();
        let files = shipped.files.max(1);
        let left = files.saturating_sub(shipped.cached_files).max(1);
        if let Some(shipped) = self.shipped_sources.get_mut(at) {
            // Claim the row before the walk starts so a held `c` cannot
            // stack another walk on the UI thread.
            shipped.cache = Some(super::super::settings::SourceCacheProgress {
                total: files,
                left,
                loading: None,
            });
        }
        self.invalidate_source_measurement();
        let library = std::sync::Arc::clone(&library);
        std::thread::Builder::new()
            .name("cache-pack".into())
            .spawn(move || {
                let _ = library.cache_default_source(&source);
            })
            .ok();
        self.status = format!("{name} - caching {left} left");
        self.log.push(
            LogLevel::Info,
            "samples",
            format!("caching {name}: {files} file(s), in the background"),
        );
        self.dirty_frame = true;
    }

    /// Fetch one remote user pack onto disk, from `c` on its row. A local
    /// folder is already here - `c` is taken so it cannot fall through to
    /// the score, and nothing is queued.
    pub(super) fn cache_user_source(&mut self, at: usize) {
        let Some(library) = self.worker.library() else {
            self.status = "the sample library is not up yet".into();
            self.dirty_frame = true;
            return;
        };
        let Some(source) = self.prefs.sample_sources.get(at) else {
            return;
        };
        let spec = source.spec.trim().to_owned();
        let label = status_sample_source(&spec, self.ui_settings.show_full_paths);
        if rustel_runtime::samples::source_is_local(&spec) {
            self.status = format!("{label} is already on this machine");
            self.dirty_frame = true;
            return;
        }
        self.poll_source_measurement();
        self.refresh_user_sources();
        let Some(user) = self.user_sources.iter().find(|user| user.spec == spec) else {
            return;
        };
        if !user.counts_ready {
            self.status = format!("{label} - file counts are not in yet; try again in a moment");
            self.dirty_frame = true;
            return;
        }
        if user.sounds == 0 && user.files == 0 {
            self.status = format!("{label} - its list of sounds is not in yet");
            self.dirty_frame = true;
            return;
        }
        if user.cache.as_ref().is_some_and(|progress| !progress.done()) {
            self.status = format!("{label} - still caching; wait for the row to finish");
            self.dirty_frame = true;
            return;
        }
        let files = user.files.max(1);
        let left = files.saturating_sub(user.cached_files).max(1);
        if let Some(user) = self.user_sources.iter_mut().find(|user| user.spec == spec) {
            user.cache = Some(super::super::settings::SourceCacheProgress {
                total: files,
                left,
                loading: None,
            });
        }
        self.invalidate_source_measurement();
        let library = std::sync::Arc::clone(&library);
        let cache_spec = spec.clone();
        std::thread::Builder::new()
            .name("cache-pack".into())
            .spawn(move || {
                let _ = library.cache_import_source(&cache_spec);
            })
            .ok();
        self.status = format!("{label} - caching {left} left");
        self.log.push(
            LogLevel::Info,
            "samples",
            format!("caching {label}: {files} file(s), in the background"),
        );
        self.dirty_frame = true;
    }

    /// Every shipped pack's row, brought up to date with the loader: files
    /// of its still in the line, and the one in hand. Only for packs whose
    /// download was asked for - the others' rows say what they hold.
    fn follow_shipped_caches(&mut self) {
        let Some(library) = self.worker.library() else {
            return;
        };
        let mut changed = false;
        let mut finished_a_pack = false;
        for shipped in &mut self.shipped_sources {
            let Some(progress) = shipped.cache.as_mut() else {
                continue;
            };
            // Down only, like the library's own bar: a score's loads share
            // the line, and a count that climbed would read as a download
            // starting over.
            let left = library
                .pending_cache_under(&shipped.source.base)
                .min(progress.left);
            let loading = library.loading_under(&shipped.source.base);
            if left != progress.left || loading != progress.loading {
                progress.left = left;
                progress.loading = loading;
                changed = true;
            }
            if progress.done() {
                shipped.cache = None;
                shipped.counts_ready = false;
                changed = true;
                finished_a_pack = true;
            }
        }
        if finished_a_pack {
            // Pack finished writing files: refresh the clear-cache size.
            self.cache_measure_due = Some(Instant::now());
            self.invalidate_source_measurement();
        }
        self.dirty_frame |= changed;
    }

    /// User remote packs' rows, brought up to date with the loader the
    /// same way the shipped ones are.
    fn follow_user_caches(&mut self) {
        let Some(library) = self.worker.library() else {
            return;
        };
        let mut changed = false;
        let mut finished_a_pack = false;
        for user in &mut self.user_sources {
            if user.local {
                continue;
            }
            let Some(progress) = user.cache.as_mut() else {
                continue;
            };
            let left = library
                .pending_cache_for_import(&user.spec)
                .min(progress.left);
            let loading = library.loading_for_import(&user.spec);
            if left != progress.left || loading != progress.loading {
                progress.left = left;
                progress.loading = loading;
                changed = true;
            }
            if progress.done() {
                user.cache = None;
                user.counts_ready = false;
                changed = true;
                finished_a_pack = true;
            }
        }
        if finished_a_pack {
            self.cache_measure_due = Some(Instant::now());
            self.invalidate_source_measurement();
        }
        self.dirty_frame |= changed;
    }

    /// The Sources page's rows, brought up to date on the readiness poll:
    /// the pre-cache's, the shipped packs', the user imports', and the
    /// cache size while downloads write files. `loading` is whether the
    /// library still had manifests on the way when the poll sampled it.
    pub(super) fn poll_source_rows(&mut self, loading: bool) {
        self.poll_source_measurement();
        self.follow_precache();
        // The shipped packs' rows: what each holds while a manifest is on its
        // way or its counts are not ready, and how far each download is while
        // one runs. A walk keeps a row's counts not ready while its list can
        // still land. A list that settled with no sounds asks for no walk.
        if loading || self.shipped_sources.iter().any(|s| !s.counts_ready) {
            self.refresh_shipped_sources();
        }
        self.follow_shipped_caches();
        let sources_open = self
            .settings_sheet
            .is_some_and(|sheet| sheet.shows_sources());
        if sources_open
            || loading
            || self.user_sources.len() != self.prefs.sample_sources.len()
            || self.user_sources.iter().any(|user| !user.counts_ready)
        {
            self.refresh_user_sources();
        }
        self.follow_user_caches();
        // Remeasure on-disk size while downloads write files, so the clear-
        // cache row's MiB keeps up without walking the folder every frame.
        if self.downloads_active()
            && self.cache_measure.is_none()
            && self
                .cache_measure_due
                .is_none_or(|due| Instant::now() >= due)
        {
            self.measure_sample_cache();
            self.cache_measure_due = Some(Instant::now() + CACHE_MEASURE_WHILE_DOWNLOADING);
        }
    }

    /// Forget the sources left inside sets that are gone from the sets
    /// folder, saying so in the log.
    pub(super) fn forget_sources_in_gone_sets(&mut self) {
        let gone = self.prefs.forget_sources_in_gone_sets();
        for spec in &gone {
            self.log.push(
                LogLevel::Info,
                "samples",
                format!("{spec} is no longer a source - the set it was in is gone"),
            );
        }
        if !gone.is_empty() {
            self.save_prefs_soon();
        }
    }

    /// Hand the imported sources to the library, replacing what it had.
    ///
    /// Every set sees these, so this runs once at startup and again
    /// whenever the list changes - not when a set opens, which is what
    /// `adopt_set_samples` is for.
    pub(super) fn adopt_global_sources(&mut self) {
        if self.prefs.deduplicate_sample_sources() {
            self.save_prefs_soon();
        }
        let Some(library) = self.worker.library() else {
            return;
        };
        self.invalidate_source_measurement();
        for user in &mut self.user_sources {
            user.counts_ready = false;
        }
        // The renames are an overlay on what a source brings, so they have
        // to be in place before it brings anything.
        library.set_bank_renames(self.prefs.bank_renames());
        library.set_source_bank_renames(self.prefs.source_bank_renames());
        let before =
            self.replace_source_reports(library.adopt_global_sources(&self.prefs.global_sources()));
        let assigned: Vec<(String, String, String)> = self
            .prefs
            .sample_sources
            .iter()
            .flat_map(|source| {
                library
                    .automatic_aliases_for_import(&source.spec)
                    .into_iter()
                    .map(move |(from, to)| (source.spec.clone(), from, to))
            })
            .collect();
        let mut kept_assignment = false;
        for (source, from, to) in assigned {
            let aliases = self.prefs.sample_source_renames.entry(source).or_default();
            if let std::collections::btree_map::Entry::Vacant(entry) = aliases.entry(from) {
                entry.insert(to);
                kept_assignment = true;
            }
        }
        if kept_assignment {
            library.set_source_bank_renames(self.prefs.source_bank_renames());
            self.save_prefs_soon();
        }
        // A pack's list lands on the loader's own schedule; warming it now
        // would find nothing to warm. The poll pays the pre-cache once every
        // manifest is in.
        self.precache_owed = self.ui_settings.precache_sources;
        self.refresh_user_sources();
        // Every source, every time, with the whole path - the log is the
        // one place a spec is written out in full, since the browser has
        // to shorten it to fit a column. A source that came back Ready and
        // shows nothing in the tree is a difference you can only see if
        // both numbers are written down somewhere.
        for report in &self.source_reports {
            use rustel_runtime::samples::GlobalSourceState;
            match &report.state {
                // Said once while it stays missing, not at every adoption.
                GlobalSourceState::Missing(_) => {
                    let known = before.iter().any(|earlier| {
                        earlier.spec == report.spec
                            && matches!(earlier.state, GlobalSourceState::Missing(_))
                    });
                    self.log.push(
                        if known {
                            LogLevel::Debug
                        } else {
                            LogLevel::Info
                        },
                        "samples",
                        missing_source(&report.spec),
                    )
                }
                GlobalSourceState::Failed(why) => self.log.push_alert(
                    LogLevel::Warn,
                    "samples",
                    format!("{} was not imported: {why}", report.spec),
                    super::super::engine::import_alert(&report.spec),
                ),
                GlobalSourceState::Ready { banks } => self.log.push(
                    LogLevel::Debug,
                    "samples",
                    format!("{} - {banks} bank(s)", report.spec),
                ),
                GlobalSourceState::Loading => self.log.push(
                    LogLevel::Debug,
                    "samples",
                    format!("{} - fetching its list", report.spec),
                ),
                GlobalSourceState::Off => {
                    self.log
                        .push(LogLevel::Debug, "samples", format!("{} - off", report.spec))
                }
            }
        }
        self.report_shadowed_banks(&library);
        self.refresh_catalogue();
        self.dirty_frame = true;
    }

    /// Make `reports` the ones the Sources page reads, and return the ones
    /// they replace. A source that reads Ready has nothing left to warn
    /// about: its earlier import failure, if it had one, is resolved.
    fn replace_source_reports(
        &mut self,
        reports: Vec<rustel_runtime::samples::GlobalSourceReport>,
    ) -> Vec<rustel_runtime::samples::GlobalSourceReport> {
        for report in &reports {
            if matches!(
                report.state,
                rustel_runtime::samples::GlobalSourceState::Ready { .. }
            ) {
                self.log
                    .resolve_alert(&super::super::engine::import_alert(&report.spec));
            }
        }
        std::mem::replace(&mut self.source_reports, reports)
    }

    /// The sample sources' part of the readiness poll, in three steps: fold
    /// in the library's source reports when they have changed, pay a
    /// pre-cache asked for before the packs' lists were in once nothing is
    /// still on its way, and, when the reports changed, keep in the
    /// preferences the bank names the library gave an import on its own.
    pub(super) fn poll_source_reports_precache_and_aliases(&mut self) {
        let mut sources_changed = false;
        if let Some(library) = self.worker.library() {
            sources_changed = self.fold_in_source_reports(&library);
            self.pay_owed_precache(&library);
        }
        if sources_changed {
            self.persist_automatic_bank_aliases();
        }
    }

    /// Take the library's source reports when they differ from the ones
    /// the Sources page has, so it follows the packs as they land: the
    /// catalogue is refreshed, and an import that settled is logged and
    /// said on the status line. Returns whether the reports changed.
    fn fold_in_source_reports(&mut self, library: &rustel_runtime::samples::SampleLibrary) -> bool {
        let reports = library.global_source_reports();
        if reports != self.source_reports {
            // A folder is walked off this thread, so the receipt for
            // an import arrives here rather than at the keypress that
            // asked for it. Without this the status said "fetching its
            // list of sounds" and never said anything again.
            let settled = settled_sources(
                &self.source_reports,
                &reports,
                self.ui_settings.show_full_paths,
                self.quiet_settled_source.as_deref(),
            );
            self.replace_source_reports(reports);
            self.refresh_catalogue();
            if let Some(settled) = settled {
                for (level, line, alert) in settled.log {
                    self.log.push_with(level, "samples", line, alert);
                }
                if let Some(status) = settled.status {
                    self.status = status;
                }
                // Whatever the take asked to stay quiet about has now
                // settled and been logged; the next import speaks for
                // itself again.
                self.quiet_settled_source = None;
            }
            self.dirty_frame = true;
            return true;
        }
        false
    }

    /// Pay the pre-cache asked for before the packs' lists were in, once
    /// the library has no manifest left on its way.
    fn pay_owed_precache(&mut self, library: &rustel_runtime::samples::SampleLibrary) {
        if self.precache_owed && library.manifests_pending() == 0 {
            self.precache_owed = false;
            self.precache_sources();
        }
    }

    /// Keep in the preferences the bank names the library gave an import
    /// on its own, and hand the library the renames when one was new.
    fn persist_automatic_bank_aliases(&mut self) {
        let assigned: Vec<(String, String, String)> = {
            let Some(library) = self.worker.library() else {
                return;
            };
            self.prefs
                .sample_sources
                .iter()
                .flat_map(|source| {
                    library
                        .automatic_aliases_for_import(&source.spec)
                        .into_iter()
                        .map(move |(from, to)| (source.spec.clone(), from, to))
                })
                .collect()
        };
        let mut changed = false;
        for (source, from, to) in assigned {
            let aliases = self.prefs.sample_source_renames.entry(source).or_default();
            if let std::collections::btree_map::Entry::Vacant(entry) = aliases.entry(from) {
                entry.insert(to);
                changed = true;
            }
        }
        if changed {
            if let Some(library) = self.worker.library() {
                library.set_source_bank_renames(self.prefs.source_bank_renames());
            }
            self.save_prefs_soon();
        }
    }

    /// Say when an import that succeeded is nevertheless showing nothing.
    ///
    /// Banks are keyed by name across every import, and the last row wins.
    /// Drop a pack and then one of its own subfolders - which is the
    /// obvious thing to try when the first drop did not show what you
    /// expected - and every bank in the second is a bank the first already
    /// had, so one of the two ends up with a heading, a count it earned,
    /// and no rows underneath. Nothing failed, so the import looked broken.
    /// The warning names the import and counts its banks that are listed
    /// under another one.
    fn report_shadowed_banks(&mut self, library: &rustel_runtime::samples::SampleLibrary) {
        for (spec, lost, banks) in shadowed_banks(&self.source_reports, &library.catalogue()) {
            self.log.push(
                LogLevel::Warn,
                "samples",
                format!(
                    "{spec}: {lost} of {banks} bank(s) share a name with another import and are listed under it"
                ),
            );
        }
    }

    /// Refetch every remote pack's list - shipped defaults and user URL
    /// imports - so new files show up in the fractions before cache all.
    pub(super) fn refresh_all_sample_packs(&mut self) {
        let Some(library) = self.worker.library() else {
            self.status = "the sample library is not up yet".into();
            self.dirty_frame = true;
            return;
        };
        for source in &self.prefs.sample_sources {
            if !source.enabled {
                continue;
            }
            let spec = source.spec.trim();
            if rustel_runtime::samples::source_is_local(spec) {
                continue;
            }
            library.forget_manifest(spec);
        }
        if let Err(why) = library.refresh_default_sources() {
            self.status = format!("could not refresh the default packs - {why}");
            self.dirty_frame = true;
            return;
        }
        self.adopt_global_sources();
        self.status = "refreshing every remote pack's list…".into();
        self.dirty_frame = true;
    }

    /// Fetch what a source holds into the cache now, from Enter on its row.
    pub(super) fn refresh_sample_source(&mut self, at: usize) {
        let Some(source) = self.prefs.sample_sources.get(at).cloned() else {
            return;
        };
        let label = status_sample_source(&source.spec, self.ui_settings.show_full_paths);
        if !source.enabled {
            self.status = format!("{label} is off - Space turns it on");
            return;
        }
        // Re-adopting walks a folder again, so files added since are picked
        // up. A pack answers out of the cache unless the cache is told to
        // forget it, so that comes first: Enter means "go and get it", and
        // for a `shabda:` source it means a fresh draw.
        if let Some(library) = self.worker.library() {
            library.forget_manifest(&source.spec);
        }
        self.adopt_global_sources();
        let missing = self
            .source_reports
            .iter()
            .find_map(|report| match &report.state {
                rustel_runtime::samples::GlobalSourceState::Missing(why)
                    if report.spec == source.spec.trim() =>
                {
                    Some(why.clone())
                }
                _ => None,
            });
        if let Some(why) = missing {
            self.status = format!("{label} is missing - {why}");
            return;
        }
        // Enter on a row means its files too, whether or not background
        // pre-caching is on: that switch is about every source all the
        // time, this is about this one now. Paid when the list is in.
        self.precache_owed = true;
        self.status = format!("{label} - fetching again");
        self.show_sample_source_status(&source.spec, "fetching again");
    }

    /// Cache the imported sounds the current score actually names: the
    /// same as `c` on a pack, but only the files those names reach. Fetch
    /// imports is this, automatic. Progress lives on the pack rows, not
    /// on the switch.
    pub(super) fn precache_sources(&mut self) {
        let Some(library) = self.worker.library() else {
            return;
        };
        let source = self.scenes.current().editor.source();
        self.cache_score_imports(&source, &library);
    }

    /// Put each imported sound the score names onto disk. Bank-prefixed
    /// and bare names are both tried, matching how a note looks them up.
    /// Defaults and fonts are left alone: those are `c` / cache all.
    pub(super) fn cache_score_imports(
        &self,
        source: &str,
        library: &rustel_runtime::samples::SampleLibrary,
    ) {
        let banks = rustel_runtime::sounds::banks_in_score(source);
        for sound in rustel_runtime::sounds::in_score(source) {
            let (name, index) = match sound.split_once(':') {
                Some((name, index)) => (name, index.parse::<f64>().ok()),
                None => (sound.as_str(), None),
            };
            for candidate in rustel_runtime::sounds::spellings(name, &banks) {
                if !library.is_imported_sound(&candidate) {
                    continue;
                }
                let spec = match index {
                    Some(n) => format!("{candidate}:{n}"),
                    None => candidate,
                };
                let _ = library.cache_to_disk(&spec);
                break;
            }
        }
    }

    /// Every remote pack - shipped defaults and user URL imports - fetched
    /// once onto disk. Local folders are already here. Pack by pack, so
    /// each row on Sources follows its own files.
    pub(super) fn cache_whole_library(&mut self) {
        let Some(library) = self.worker.library() else {
            self.status = "the sample library is not up yet".into();
            self.dirty_frame = true;
            return;
        };
        self.poll_source_measurement();
        self.refresh_user_sources();
        if library.manifests_pending() > 0 && self.shipped_sources.iter().all(|s| s.sounds == 0) {
            self.status = "the packs' lists are not in yet - try again in a moment".into();
            self.dirty_frame = true;
            return;
        }
        if self.shipped_sources.iter().any(|shipped| {
            shipped
                .cache
                .as_ref()
                .is_some_and(|progress| !progress.done())
        }) || self
            .user_sources
            .iter()
            .any(|user| user.cache.as_ref().is_some_and(|progress| !progress.done()))
        {
            self.status = "still caching packs - wait for the rows to finish".into();
            self.dirty_frame = true;
            return;
        }
        // A newly settled manifest can be ready before its background count.
        // Do not silently skip that pack while claiming to cache every source.
        if self
            .shipped_sources
            .iter()
            .any(|shipped| !shipped.counts_ready)
            || self
                .user_sources
                .iter()
                .any(|user| !user.local && !user.counts_ready)
        {
            self.status = "the packs' file counts are not in yet - try again in a moment".into();
            self.dirty_frame = true;
            return;
        }
        let mut total_files = 0usize;
        let mut sources = Vec::with_capacity(self.shipped_sources.len());
        for shipped in &mut self.shipped_sources {
            if shipped.files == 0 || shipped.cached_files >= shipped.files {
                shipped.cache = None;
                continue;
            }
            let files = shipped.files;
            let left = files.saturating_sub(shipped.cached_files).max(1);
            total_files = total_files.saturating_add(files);
            shipped.cache = Some(super::super::settings::SourceCacheProgress {
                total: files,
                left,
                loading: None,
            });
            sources.push(shipped.source.clone());
        }
        let mut import_specs = Vec::new();
        for user in &mut self.user_sources {
            if user.local || user.files == 0 || user.cached_files >= user.files {
                user.cache = None;
                continue;
            }
            let files = user.files;
            let left = files.saturating_sub(user.cached_files).max(1);
            total_files = total_files.saturating_add(files);
            user.cache = Some(super::super::settings::SourceCacheProgress {
                total: files,
                left,
                loading: None,
            });
            import_specs.push(user.spec.clone());
        }
        if total_files == 0 {
            let any_remote = self.shipped_sources.iter().any(|shipped| shipped.files > 0)
                || self
                    .user_sources
                    .iter()
                    .any(|user| !user.local && user.files > 0);
            self.status = if any_remote {
                "every remote pack is already on disk".into()
            } else {
                "the remote packs have nothing to cache yet".into()
            };
            self.dirty_frame = true;
            return;
        }
        self.invalidate_source_measurement();
        self.precache = Some(super::super::settings::PrecacheProgress {
            kind: super::super::settings::PrecacheKind::Library,
            total: total_files.max(1),
            left: total_files.max(1),
            loading: None,
        });
        let library = std::sync::Arc::clone(&library);
        std::thread::Builder::new()
            .name("cache-library".into())
            .spawn(move || {
                for source in &sources {
                    let _ = library.cache_default_source(source);
                }
                for spec in &import_specs {
                    let _ = library.cache_import_source(spec);
                }
                // Strays: default banks under no pack's base.
                let claimed: std::collections::HashSet<String> =
                    sources.iter().map(|source| source.base.clone()).collect();
                let under_a_pack = |location: &str| {
                    claimed
                        .iter()
                        .any(|base| location.starts_with(base.trim_end_matches('/')))
                };
                for entry in library.catalogue() {
                    if entry.origin == rustel_runtime::samples::SoundOrigin::Default
                        && !entry.location.as_deref().is_some_and(&under_a_pack)
                    {
                        let _ = library.cache_to_disk(&entry.name);
                    }
                }
            })
            .ok();
        self.status =
            "caching every remote pack onto disk - each row counts its own files down".into();
        self.log.push(
            LogLevel::Info,
            "samples",
            format!("caching all remote packs: {total_files} file(s), in the background"),
        );
        self.dirty_frame = true;
    }

    /// The pre-cache's row, brought up to date: files left in the line
    /// and the one in hand. The count only ever goes down - a score's own
    /// loads join the same line, and a bar that climbs back up reads as a
    /// download starting over. When the last file is in, the log says so
    /// and the cache row is measured again.
    fn follow_precache(&mut self) {
        let Some(library) = self.worker.library() else {
            return;
        };
        let Some(progress) = self.precache.as_mut() else {
            return;
        };
        if progress.done() {
            return;
        }
        let left = library.pending_loads().min(progress.left);
        let loading = library.loading_now();
        if left == progress.left && loading == progress.loading {
            return;
        }
        progress.left = left;
        progress.loading = loading;
        self.dirty_frame = true;
        if progress.done() {
            let total = progress.total;
            let message = match progress.kind {
                super::super::settings::PrecacheKind::Imports => {
                    format!("fetch imports done - {total} file(s)")
                }
                super::super::settings::PrecacheKind::Library => {
                    format!("remote packs cached - {total} file(s)")
                }
            };
            self.log.push(LogLevel::Info, "samples", message);
            self.measure_sample_cache();
        }
    }

    /// Walk the sample cache and remember what it holds.
    ///
    /// Once when the sheet opens, while downloads run, and after it is
    /// emptied - never on a frame: it is a directory walk, and the number
    /// it produces changes about as often as you download a sample bank.
    pub(super) fn measure_sample_cache(&mut self) {
        if self.cache_measure.is_some() || self.cache_clear.is_some() {
            return;
        }
        // Off the UI thread: a large cache is a directory walk of tens of
        // thousands of entries, and the sheet should not open a frame late
        // for a number that says "-" perfectly well until it arrives.
        let (tx, rx) = std::sync::mpsc::channel();
        self.cache_measure = Some(rx);
        std::thread::Builder::new()
            .name("sample-cache-measure".into())
            .spawn(move || {
                let _ = tx.send(rustel_runtime::samples::sample_cache_usage());
            })
            .ok();
    }

    /// Files are still landing in the sample cache - pack `c`/`C`, fetch
    /// imports, or the loader's ordinary line.
    pub(super) fn downloads_active(&self) -> bool {
        self.caching_samples > 0
            || self
                .precache
                .as_ref()
                .is_some_and(|progress| !progress.done())
            || self.shipped_sources.iter().any(|shipped| {
                shipped
                    .cache
                    .as_ref()
                    .is_some_and(|progress| !progress.done())
            })
            || self
                .user_sources
                .iter()
                .any(|user| user.cache.as_ref().is_some_and(|progress| !progress.done()))
    }

    /// What the cache row reads.
    pub(super) fn sample_cache_label(&self) -> String {
        let Some(bytes) = self.sample_cache_bytes else {
            return "-".to_owned();
        };
        super::super::settings::format_cache_bytes(bytes)
    }

    /// Empty the sample cache, after a confirmed Enter on its row.
    ///
    /// Off the UI thread: emptying can be a walk of thousands of files and
    /// must not freeze the sheet. Pack rows are zeroed at once so they do
    /// not keep reading as fully cached while the folder is still being
    /// cleared.
    pub(super) fn clear_sample_cache(&mut self) {
        let Some(done) = self.begin_cache_clear() else {
            return;
        };
        std::thread::Builder::new()
            .name("sample-cache-clear".into())
            .spawn(move || {
                let _ = done.send(rustel_runtime::samples::clear_sample_cache());
            })
            .ok();
    }

    fn begin_cache_clear(&mut self) -> Option<std::sync::mpsc::SyncSender<Result<(), String>>> {
        if self.cache_clear.is_some() {
            self.status = "still clearing the cache…".into();
            self.dirty_frame = true;
            return None;
        }
        self.invalidate_source_measurement();
        for shipped in &mut self.shipped_sources {
            shipped.cached_files = 0;
            shipped.cache_bytes = 0;
            shipped.seen_files.clear();
            shipped.cache = None;
        }
        for user in &mut self.user_sources {
            user.cached_files = 0;
            user.cache_bytes = 0;
            user.seen_files.clear();
            user.cache = None;
        }
        self.cache_measure = None;
        self.sample_cache_bytes = None;
        self.precache = None;
        let (done, result) = std::sync::mpsc::sync_channel(1);
        self.cache_clear = Some(result);
        self.status = "clearing the cache…".into();
        self.dirty_frame = true;
        Some(done)
    }

    /// The cache walk and the cache clear run on their own threads, and
    /// what they come back with is picked up on the readiness poll: the
    /// size for the cache row, and a clear's outcome for the status line.
    pub(super) fn poll_cache_results(&mut self) {
        if let Some(rx) = &self.cache_measure {
            match rx.try_recv() {
                Ok(bytes) => {
                    self.sample_cache_bytes = Some(bytes);
                    self.cache_measure = None;
                    self.dirty_frame = true;
                }
                Err(TryRecvError::Disconnected) => self.cache_measure = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let Some(rx) = &self.cache_clear else { return };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("cache worker stopped".into()),
        };
        self.cache_clear = None;
        self.measure_sample_cache();
        self.refresh_shipped_sources();
        match outcome {
            Ok(()) => self.status = "cache cleared - files download again when needed".into(),
            Err(error) => {
                self.status = format!("cache not cleared: {error}");
                self.log.push(LogLevel::Warn, "samples", error);
            }
        }
        self.dirty_frame = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::app_over;

    fn receive_source_rows(app: &mut App, ready: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(app) && Instant::now() < deadline {
            app.poll_source_measurement();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(ready(app), "the background source walk finishes");
    }

    #[test]
    fn a_blocked_source_walk_keeps_polling_and_preserves_download_progress() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        app.worker
            .set_library(Arc::new(rustel_runtime::samples::SampleLibrary::empty()));
        app.source_refresh = SourceRefresh::default();
        let mut rows = SourceRows {
            shipped: app.shipped_sources.clone(),
            users: Vec::new(),
        };
        rows.shipped[0].sounds = 77;
        rows.shipped[0].files = 80;
        rows.shipped[0].counts_ready = true;
        let (release, blocked) = std::sync::mpsc::channel();
        app.source_measure = Some(
            SourceMeasurement::spawn(move |_| {
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                rows
            })
            .unwrap(),
        );
        let progress = super::super::super::settings::SourceCacheProgress {
            total: 80,
            left: 42,
            loading: None,
        };
        app.shipped_sources[0].cache = Some(progress.clone());
        for _ in 0..3 {
            app.refresh_shipped_sources();
            app.poll_source_measurement();
            assert_eq!(app.shipped_sources[0].sounds, 0);
            assert!(app.source_measure.is_some());
            assert!(app.source_refresh.shipped);
        }
        release.send(()).unwrap();
        receive_source_rows(&mut app, |app| app.shipped_sources[0].sounds == 77);
        assert_eq!(app.shipped_sources[0].files, 80);
        assert_eq!(app.shipped_sources[0].cache, Some(progress));
        assert!(app.source_measure.is_some(), "one follow-up walk is queued");
        assert!(!app.source_refresh.shipped);
    }

    /// A walk ends when its measurement drops, as at the end of the app: a
    /// walk left to run holds the library and its loader threads.
    #[test]
    fn a_source_walk_ends_with_its_measurement() {
        let (ended, end) = std::sync::mpsc::channel();
        let measurement = SourceMeasurement::spawn(move |stop| {
            let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !stopped() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = ended.send(stopped());
            SourceRows {
                shipped: Vec::new(),
                users: Vec::new(),
            }
        })
        .unwrap();
        drop(measurement);
        assert_eq!(end.recv_timeout(Duration::from_secs(2)), Ok(true));
    }

    #[test]
    fn source_results_follow_current_membership_and_keep_seen_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        app.worker
            .set_library(Arc::new(rustel_runtime::samples::SampleLibrary::empty()));
        let source = |spec: &str| crate::prefs::SampleSourcePref {
            spec: spec.into(),
            enabled: true,
        };
        app.prefs.sample_sources = vec![
            source("https://example.test/old.json"),
            source("https://example.test/keep.json"),
        ];
        app.reconcile_user_sources();
        let mut rows = SourceRows {
            shipped: Vec::new(),
            users: app.user_sources.clone(),
        };
        rows.users[1].sounds = 3;
        rows.users[1]
            .seen_files
            .insert(Arc::from("https://example.test/kick.wav"));
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        app.source_refresh = SourceRefresh::default();
        app.prefs.sample_sources = vec![
            source("https://example.test/keep.json"),
            source("https://example.test/new.json"),
        ];
        sender.send(rows).unwrap();
        app.poll_source_measurement();
        assert_eq!(app.user_sources[0].spec, "https://example.test/keep.json");
        assert_eq!(app.user_sources[0].sounds, 3);
        assert!(
            app.user_sources[0]
                .seen_files
                .contains("https://example.test/kick.wav")
        );
        assert_eq!(app.user_sources[1].spec, "https://example.test/new.json");
        assert_eq!(app.user_sources[1].sounds, 0);
        assert_eq!(app.user_sources.len(), 2);
    }

    #[test]
    fn cache_all_waits_for_newly_ready_counts_then_accepts_a_retry() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let library = Arc::new(rustel_runtime::samples::SampleLibrary::empty());
        app.worker.set_library(Arc::clone(&library));
        std::fs::write(
            directory.path().join("kick.wav"),
            include_bytes!("../../../audio/assets/bd.wav"),
        )
        .unwrap();
        app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
            spec: directory.path().display().to_string(),
            enabled: true,
        }];
        assert!(matches!(
            library.adopt_global_sources_settled(&app.prefs.global_sources())[0].state,
            rustel_runtime::samples::GlobalSourceState::Ready { banks: 1 }
        ));
        app.reconcile_user_sources();
        // Give this ready fixture the UI state of a remote pack, without HTTP.
        app.user_sources[0].local = false;
        // Its first settled background count has not reached the UI yet.
        app.user_sources[0].counts_ready = false;
        app.source_reports.clear();
        for shipped in &mut app.shipped_sources {
            shipped.files = 1;
            shipped.cached_files = 1;
            shipped.counts_ready = true;
        }
        let mut rows = SourceRows {
            shipped: Vec::new(),
            users: app.user_sources.clone(),
        };
        rows.users[0].sounds = 1;
        rows.users[0].files = 1;
        rows.users[0].counts_ready = true;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        app.source_refresh = SourceRefresh::default();

        app.cache_whole_library();
        assert!(
            app.status.contains("file counts are not in yet"),
            "{}",
            app.status
        );
        assert!(app.precache.is_none());
        assert!(app.user_sources[0].cache.is_none());

        sender.send(rows).unwrap();
        app.cache_whole_library();
        assert!(
            app.status.starts_with("caching every remote pack"),
            "{}",
            app.status
        );
        assert_eq!(app.precache.as_ref().unwrap().total, 1);
        assert_eq!(app.user_sources[0].cache.as_ref().unwrap().total, 1);
        assert!(
            app.source_measure.is_some(),
            "a periodic refresh does not block caching"
        );
    }

    #[test]
    fn cache_all_waits_for_shipped_counts_after_manifests_settle() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let library = Arc::new(rustel_runtime::samples::SampleLibrary::empty());
        app.worker.set_library(Arc::clone(&library));
        app.shipped_sources.truncate(1);
        app.shipped_sources[0].source.base = "https://example.test/empty/".into();
        assert_eq!(library.manifests_pending(), 0);
        let rows = SourceRows {
            shipped: app.shipped_sources.clone(),
            users: Vec::new(),
        }
        .measure(&library, &std::sync::atomic::AtomicBool::new(false));
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        app.source_refresh = SourceRefresh::default();

        app.cache_whole_library();
        assert!(app.status.contains("file counts are not in yet"));
        assert!(app.precache.is_none());

        sender.send(rows).unwrap();
        app.cache_whole_library();
        assert_eq!(app.status, "the remote packs have nothing to cache yet");
        assert!(app.shipped_sources.iter().all(|source| source.counts_ready));
        assert!(app.precache.is_none());
    }

    /// A bank the player aliased reads under that alias on its row, not
    /// under the automatic one it had before.
    #[test]
    fn a_source_row_shows_the_players_alias_over_the_automatic_one() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let library = Arc::new(rustel_runtime::samples::SampleLibrary::empty());
        app.worker.set_library(Arc::clone(&library));
        let specs: Vec<String> = ["alpha", "beta"]
            .into_iter()
            .map(|name| {
                let bank = directory.path().join(name).join("kick");
                std::fs::create_dir_all(&bank).unwrap();
                std::fs::write(
                    bank.join("0.wav"),
                    include_bytes!("../../../audio/assets/bd.wav"),
                )
                .unwrap();
                directory.path().join(name).display().to_string()
            })
            .collect();
        app.prefs.sample_sources = specs
            .iter()
            .map(|spec| crate::prefs::SampleSourcePref {
                spec: spec.clone(),
                enabled: true,
            })
            .collect();
        app.source_reports = library.adopt_global_sources_settled(&app.prefs.global_sources());
        app.reconcile_user_sources();
        let beta = |app: &App| app.source_rows()[1].state.clone();
        assert!(beta(&app).contains("kick→kick_1"), "{}", beta(&app));

        app.prefs
            .sample_source_renames
            .entry(specs[1].clone())
            .or_default()
            .insert("kick".into(), "thump".into());
        library.set_source_bank_renames(app.prefs.source_bank_renames());
        let state = beta(&app);
        assert!(state.contains("kick→thump"), "{state}");
        assert!(!state.contains("kick_1"), "{state}");
    }

    #[test]
    fn refetching_a_cached_pack_waits_for_its_new_file_counts() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let library = Arc::new(rustel_runtime::samples::SampleLibrary::empty());
        app.worker.set_library(Arc::clone(&library));
        std::fs::write(
            directory.path().join("kick.wav"),
            include_bytes!("../../../audio/assets/bd.wav"),
        )
        .unwrap();
        app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
            spec: directory.path().display().to_string(),
            enabled: true,
        }];
        app.source_reports = library.adopt_global_sources_settled(&app.prefs.global_sources());
        app.reconcile_user_sources();
        app.shipped_sources.clear();
        app.settings_sheet = None;
        // Give the local fixture a fully cached remote row, without HTTP.
        let user = &mut app.user_sources[0];
        user.local = false;
        user.sounds = 1;
        user.files = 1;
        user.cached_files = 1;
        user.counts_ready = true;
        let old_rows = SourceRows {
            shipped: Vec::new(),
            users: app.user_sources.clone(),
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        app.source_refresh = SourceRefresh::default();
        std::fs::write(
            directory.path().join("snare.wav"),
            include_bytes!("../../../audio/assets/bd.wav"),
        )
        .unwrap();
        let hold = library.hold_manifest_worker_for_test();
        app.adopt_global_sources();
        assert!(!app.user_sources[0].counts_ready);
        sender.send(old_rows).unwrap();
        receive_source_rows(&mut app, |app| app.source_measure.is_none());
        assert_eq!(app.user_sources[0].files, 1, "old banks stay playable");
        assert!(!app.user_sources[0].counts_ready);
        app.cache_whole_library();
        assert!(app.status.contains("not in yet"), "{}", app.status);
        assert!(app.precache.is_none());
        receive_source_rows(&mut app, |app| app.source_measure.is_none());

        drop(hold);
        library.wait_until_idle(Duration::from_secs(5));
        app.poll_source_rows(false);
        assert!(
            app.source_measure.is_some(),
            "a closed Sources page retries"
        );
        receive_source_rows(&mut app, |app| app.user_sources[0].counts_ready);
        assert_eq!(app.user_sources[0].files, 2);
    }

    /// A pack whose list did not come and an import that is off have
    /// settled with no sounds. The poll counts them once, and while no
    /// list is on its way it does not walk them again.
    #[test]
    fn rows_that_settled_with_no_sounds_are_not_walked_on_every_poll() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        app.worker
            .set_library(Arc::new(rustel_runtime::samples::SampleLibrary::empty()));
        // The walk that startup asked of the engine's own library ends here.
        app.source_measure = None;
        app.source_refresh = SourceRefresh::default();
        app.settings_sheet = None;

        app.poll_source_rows(false);
        assert!(
            app.source_measure.is_some(),
            "rows not counted yet are walked"
        );
        receive_source_rows(&mut app, |app| app.source_measure.is_none());
        assert!(
            app.shipped_sources
                .iter()
                .any(|shipped| shipped.counts_ready && shipped.sounds == 0),
            "a pack whose list settled with no sounds"
        );
        app.poll_source_rows(false);
        assert!(
            app.source_measure.is_none(),
            "a pack with no sounds is not walked again"
        );

        app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
            spec: "https://example.test/pack.json".into(),
            enabled: false,
        }];
        app.adopt_global_sources();
        receive_source_rows(&mut app, |app| app.source_measure.is_none());
        let user = &app.user_sources[0];
        assert!(
            user.counts_ready && !user.local && user.sounds == 0,
            "a remote import that is off"
        );
        app.poll_source_rows(false);
        assert!(
            app.source_measure.is_none(),
            "an import that is off is not walked again"
        );
    }

    /// A pack walked while a list was on its way is walked again once none
    /// is, though the poll after it sees nothing loading.
    #[test]
    fn a_pack_counted_while_its_list_could_land_is_walked_again() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        let library = Arc::new(rustel_runtime::samples::SampleLibrary::empty());
        app.worker.set_library(Arc::clone(&library));
        // The walk that startup asked of the engine's own library ends here.
        app.source_measure = None;
        app.source_refresh = SourceRefresh::default();
        app.settings_sheet = None;
        app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
            spec: directory.path().display().to_string(),
            enabled: true,
        }];
        let hold = library.hold_manifest_worker_for_test();
        app.adopt_global_sources();
        assert!(library.manifests_pending() > 0, "a list is on its way");
        receive_source_rows(&mut app, |app| app.source_measure.is_none());
        assert!(
            app.shipped_sources
                .iter()
                .any(|shipped| !shipped.counts_ready),
            "a pack with no files waits for the list"
        );

        drop(hold);
        library.wait_until_idle(Duration::from_secs(5));
        app.poll_source_rows(false);
        assert!(app.source_measure.is_some(), "it is walked again");
        receive_source_rows(&mut app, |app| app.source_measure.is_none());
        assert!(
            app.shipped_sources
                .iter()
                .all(|shipped| shipped.counts_ready)
        );
    }

    #[test]
    fn finished_pack_rows_wait_for_fresh_counts_before_caching_again() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        app.worker
            .set_library(Arc::new(rustel_runtime::samples::SampleLibrary::empty()));
        let spec = "https://example.test/pack.json";
        app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
            spec: spec.into(),
            enabled: true,
        }];
        app.reconcile_user_sources();
        app.source_reports = vec![rustel_runtime::samples::GlobalSourceReport {
            spec: spec.into(),
            state: rustel_runtime::samples::GlobalSourceState::Ready { banks: 1 },
        }];
        for shipped in &mut app.shipped_sources {
            shipped.counts_ready = true;
        }
        let progress = super::super::super::settings::SourceCacheProgress {
            total: 10,
            left: 1,
            loading: None,
        };
        let shipped = &mut app.shipped_sources[0];
        shipped.sounds = 1;
        shipped.files = 10;
        shipped.cached_files = 3;
        shipped.cache = Some(progress.clone());
        let user = &mut app.user_sources[0];
        user.sounds = 1;
        user.files = 10;
        user.cached_files = 3;
        user.counts_ready = true;
        user.cache = Some(progress);

        app.follow_shipped_caches();
        app.follow_user_caches();
        assert!(app.shipped_sources[0].cache.is_none());
        assert!(app.user_sources[0].cache.is_none());
        for loading in [false, true] {
            app.library_loading = loading;
            let rows = app.source_rows();
            for row in [&rows[0], &rows[1]] {
                assert_eq!(row.state, "checking files…");
                assert_eq!(row.cache_fill, None);
            }
        }

        let mut rows = SourceRows {
            shipped: app.shipped_sources.clone(),
            users: app.user_sources.clone(),
        };
        rows.shipped[0].cached_files = 10;
        rows.shipped[0].counts_ready = true;
        rows.users[0].cached_files = 10;
        rows.users[0].counts_ready = true;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        app.source_refresh = SourceRefresh::default();

        app.cache_whole_library();
        assert!(app.status.contains("file counts are not in yet"));
        assert!(app.shipped_sources[0].cache.is_none());
        assert!(app.user_sources[0].cache.is_none());
        sender.send(rows).unwrap();
        app.cache_whole_library();
        assert_eq!(app.status, "every remote pack is already on disk");
        assert!(app.shipped_sources[0].cache.is_none());
        assert!(app.user_sources[0].cache.is_none());
    }

    #[test]
    fn clearing_the_cache_discards_pending_counts_and_waits_before_remeasuring() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        app.worker
            .set_library(Arc::new(rustel_runtime::samples::SampleLibrary::empty()));
        let mut rows = SourceRows {
            shipped: app.shipped_sources.clone(),
            users: Vec::new(),
        };
        rows.shipped[0].cached_files = 10;
        rows.shipped[0].cache_bytes = 1_000;
        rows.shipped[0]
            .seen_files
            .insert(Arc::from("https://example.test/kick.wav"));
        let (sender, receiver) = std::sync::mpsc::channel();
        app.source_measure = Some(SourceMeasurement {
            receiver,
            invalidated: false,
            stop: Arc::default(),
        });
        let cleared = app.begin_cache_clear().unwrap();
        sender.send(rows).unwrap();
        app.poll_source_measurement();
        assert_eq!(app.shipped_sources[0].cached_files, 0);
        assert_eq!(app.shipped_sources[0].cache_bytes, 0);
        assert!(app.shipped_sources[0].seen_files.is_empty());
        assert!(
            app.source_measure.is_none(),
            "the clear still owns the cache"
        );
        assert!(app.source_refresh.shipped && app.source_refresh.users);
        cleared.send(Ok(())).unwrap();
        app.poll_cache_results();
        assert!(app.status.starts_with("cache cleared"));
        assert!(
            app.source_measure.is_some(),
            "counts resume after the clear"
        );
    }

    #[test]
    fn cache_clear_can_be_retried_if_the_worker_stops() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = app_over(directory.path());
        drop(app.begin_cache_clear().unwrap());
        app.poll_cache_results();
        assert_eq!(app.status, "cache not cleared: cache worker stopped");
        assert!(app.begin_cache_clear().is_some());
    }

    mod sample_refresh_receipt {
        //! A source scan that finishes before the refresh command reports it.

        use crate::app::*;
        use rustel_runtime::samples::{GlobalSourceState, SampleLibrary};

        #[test]
        fn a_refresh_already_ready_before_its_status_step_keeps_the_receipt() {
            let directory = tempfile::tempdir().unwrap();
            let mut app = crate::app::tests::support::app_over(directory.path());
            let folder = directory.path().join("local drums");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(
                folder.join("kick.wav"),
                include_bytes!("../../../audio/assets/bd.wav"),
            )
            .unwrap();
            let spec = folder.display().to_string();
            let library = Arc::new(SampleLibrary::empty());
            app.worker.set_library(Arc::clone(&library));
            app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
                spec: spec.clone(),
                enabled: true,
            }];

            // Wait for the real folder walk to finish before the command
            // consumes its adoption reports.
            app.source_reports = library.adopt_global_sources_settled(&app.prefs.global_sources());
            assert_eq!(
                app.source_reports[0].state,
                GlobalSourceState::Ready { banks: 1 }
            );
            assert_eq!(library.manifests_pending(), 0);
            for full in [false, true] {
                app.ui_settings.show_full_paths = full;
                app.status = "previous action".into();
                app.show_sample_source_status(&spec, "fetching again");
                let receipt = format!(
                    "{} - 1 sound(s) imported",
                    status_sample_source(&spec, full)
                );
                assert_eq!(app.status, receipt);

                // There is no later Loading→Ready transition to rescue a stale
                // 'fetching again' message: the poll receives the same Ready report.
                app.poll_source_reports_precache_and_aliases();
                assert_eq!(app.source_reports, library.global_source_reports());
                assert_eq!(app.status, receipt);
            }
        }
    }

    mod sample_sources {
        //! Tests for `app/sample_sources.rs`.

        use crate::app::sample_sources::*;
        use crate::app::tests::support::*;
        use rustel_runtime::samples::{GlobalSourceReport, GlobalSourceState};

        /// A failed import writes its reason to the log. For a local folder the
        /// footer says "could not import; see Log", so the log line gives the
        /// real reason and does not repeat the footer's sentence.
        #[test]
        fn a_failed_import_says_why_in_the_log() {
            use rustel_runtime::samples::{GlobalSourceReport, GlobalSourceState};

            let report = |spec: &str, state: GlobalSourceState| GlobalSourceReport {
                spec: spec.to_owned(),
                state,
            };
            let loading = |spec: &str| report(spec, GlobalSourceState::Loading);
            // Use an absolute path for this platform. `Path::is_absolute` decides
            // whether a spec is a local folder, and on Windows it needs a drive
            // prefix.
            let folder = {
                let mut path = std::path::PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" });
                for component in [
                    "Users",
                    "somebody",
                    "Dropbox",
                    "Projects Musicaux",
                    "Samples",
                ] {
                    path.push(component);
                }
                path.display().to_string()
            };
            let why = "local samples: audio-file count passed its limit of 16384 - \
               import the subfolders separately, or a folder further in";

            let settled = settled_sources(
                &[loading(&folder)],
                &[report(&folder, GlobalSourceState::Failed(why.to_owned()))],
                false,
                None,
            )
            .expect("a source settled");

            // The footer stays short and may point at the log.
            let status = settled.status.clone().expect("a source that speaks");
            assert!(status.contains("could not import"), "{status:?}");
            // The log does not point anywhere. It says the path and the reason.
            assert_eq!(settled.log.len(), 1);
            let (level, line, alert) = &settled.log[0];
            assert_eq!(*level, LogLevel::Warn, "a failed import is not chatter");
            assert_eq!(
                alert.as_deref(),
                Some(crate::engine::import_alert(&folder).as_str())
            );
            assert!(line.contains(&folder), "the whole path: {line}");
            assert!(line.contains("16384"), "and the actual reason: {line}");
            assert!(
                !line.contains("see Log"),
                "the log must not send its reader to the log: {line}"
            );

            // Several at once: one line each, whatever the footer settles on.
            let others = [
                report("/kit/one", GlobalSourceState::Ready { banks: 9 }),
                report(
                    "/kit/two",
                    GlobalSourceState::Failed("permission denied".into()),
                ),
            ];
            let settled = settled_sources(
                &[loading("/kit/one"), loading("/kit/two")],
                &others,
                false,
                None,
            )
            .expect("two sources settled");
            assert_eq!(settled.log.len(), 2, "{:?}", settled.log);
            assert!(
                settled.log[0].1.contains("/kit/one") && settled.log[0].1.contains("9 sound(s)")
            );
            assert_eq!(settled.log[1].0, LogLevel::Warn);
            assert!(
                settled.log[1].1.contains("permission denied"),
                "{:?}",
                settled.log[1]
            );
            let status = settled.status.expect("a source that speaks");
            assert!(status.contains("1 of 2"), "{status}");
        }

        /// A take registers a source for itself and has already put the word to
        /// type in the footer. When that source settles a moment later its receipt
        /// belongs in the log, not over the top of the name nobody else will
        /// repeat.
        #[test]
        fn a_takes_own_source_settles_into_the_log_without_taking_the_status_line() {
            use rustel_runtime::samples::{GlobalSourceReport, GlobalSourceState};
            let report = |spec: &str, state: GlobalSourceState| GlobalSourceReport {
                spec: spec.to_owned(),
                state,
            };
            let loading = |spec: &str| report(spec, GlobalSourceState::Loading);
            let absolute = |parts: &[&str]| {
                let mut path = std::path::PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" });
                path.extend(parts);
                path.display().to_string()
            };
            let take = absolute(&["sessions", "session-one.wav"]);
            let other = absolute(&["kit", "two"]);
            let settled = settled_sources(
                &[loading(&take)],
                &[report(&take, GlobalSourceState::Ready { banks: 1 })],
                false,
                Some(&take),
            )
            .expect("the take's source settled");
            assert_eq!(settled.status, None, "{:?}", settled.status);
            assert_eq!(settled.log.len(), 1);
            assert!(
                settled.log[0].1.contains("session-one.wav"),
                "{:?}",
                settled.log[0]
            );

            // Any other source in the same batch still speaks for itself.
            let both = settled_sources(
                &[loading(&take), loading(&other)],
                &[
                    report(&take, GlobalSourceState::Ready { banks: 1 }),
                    report(&other, GlobalSourceState::Ready { banks: 9 }),
                ],
                false,
                Some(&take),
            )
            .expect("both settled");
            let status = both.status.expect("the other source speaks");
            assert!(
                status.contains("two") && status.contains("9 sound(s)"),
                "{status}"
            );
            assert!(!status.contains(&other), "{status}");
            assert_eq!(both.log.len(), 2);
        }

        #[test]
        fn parent_sample_sources_silently_replace_and_absorb_children() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let parent = directory.path().join("samples");
            let child = parent.join("drums");
            std::fs::create_dir_all(&child).expect("sample folders");
            std::fs::write(child.join("kick.wav"), b"fixture").expect("sample");
            let parent = parent.display().to_string();
            let child = child.display().to_string();

            assert_eq!(app.add_sample_sources(std::slice::from_ref(&parent)), 1);
            app.status = "quiet".into();
            assert_eq!(
                app.add_sample_sources(std::slice::from_ref(&child)),
                0,
                "an owned child is not another source"
            );
            assert_eq!(app.status, "quiet", "deduplication has no receipt");
            assert_eq!(app.prefs.sample_sources.len(), 1);
            assert_eq!(app.prefs.sample_sources[0].spec, parent);

            app.prefs.sample_sources.clear();
            assert_eq!(app.add_sample_sources(std::slice::from_ref(&child)), 1);
            assert_eq!(app.add_sample_sources(std::slice::from_ref(&parent)), 1);
            assert_eq!(app.prefs.sample_sources.len(), 1);
            assert_eq!(app.prefs.sample_sources[0].spec, parent);
        }

        /// A folder is dropped, and then one of its subfolders. Every bank in
        /// the second is already in the first, so one of the two shows a
        /// heading and no rows. The import succeeds, and the studio must still
        /// report this.
        #[test]
        fn an_import_whose_banks_another_import_took_says_so() {
            let parent = "/packs/Sounds of KSHMR";
            let child = "/packs/Sounds of KSHMR/percussions";
            let reports = [
                GlobalSourceReport {
                    spec: parent.into(),
                    state: GlobalSourceState::Ready { banks: 3 },
                },
                GlobalSourceReport {
                    spec: child.into(),
                    state: GlobalSourceState::Ready { banks: 2 },
                },
            ];
            // The later row won both of the names they share.
            let catalogue = [
                bank("KSHMR_Kick_Enhancer_01", parent),
                bank("KSHMR_Orchestral_Drums", child),
                bank("KSHMR_Orchestral_Taiko", child),
            ];
            assert_eq!(
                shadowed_banks(&reports, &catalogue),
                [(parent.to_owned(), 2, 3)],
                "the folder that lost them is named, with what it lost"
            );

            // Nothing to say when every import is showing what it brought.
            let apart = [bank("kick", parent), bank("snare", child)];
            let even = [
                GlobalSourceReport {
                    spec: parent.into(),
                    state: GlobalSourceState::Ready { banks: 1 },
                },
                GlobalSourceReport {
                    spec: child.into(),
                    state: GlobalSourceState::Ready { banks: 1 },
                },
            ];
            assert!(shadowed_banks(&even, &apart).is_empty());

            // A source still fetching has no count to be short of yet.
            let loading = [GlobalSourceReport {
                spec: "github:tidalcycles/dirt-samples".into(),
                state: GlobalSourceState::Loading,
            }];
            assert!(shadowed_banks(&loading, &[]).is_empty());
        }

        /// A source whose folder is missing at start is not a warning and adds
        /// nothing to the header's badge. The log reports it once as information,
        /// and the row stays on Sources as missing. A second adoption of the
        /// sources does not report it again.
        #[test]
        fn a_source_whose_folder_is_gone_at_start_is_said_once_and_is_not_a_warning() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let gone = directory
                .path()
                .join(rustel_runtime::product::SESSIONS_DIRECTORY_NAME)
                .display()
                .to_string();
            app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
                spec: gone.clone(),
                enabled: true,
            }];
            let warnings = app.log.unseen();
            let said = |app: &App, level: LogLevel| {
                app.log
                    .lines()
                    .iter()
                    .filter(|line| line.level == level && line.text.contains(&gone))
                    .count()
            };

            app.adopt_global_sources();
            app.settle_sample_sources();

            assert_eq!(app.log.unseen(), warnings, "no warning badge");
            assert_eq!(said(&app, LogLevel::Warn), 0);
            assert_eq!(said(&app, LogLevel::Info), 1);
            let line = app
                .log
                .lines()
                .iter()
                .find(|line| line.level == LogLevel::Info && line.text.contains(&gone))
                .map(|line| line.text.clone())
                .unwrap_or_default();
            assert_eq!(
                line,
                format!("{gone} is missing - Settings → Samples to remove it")
            );
            assert_eq!(app.prefs.sample_sources.len(), 1, "the row stays");
            let rows = app.source_rows();
            assert!(rows[0].state.starts_with("missing"), "{:?}", rows[0].state);

            app.adopt_global_sources();
            app.settle_sample_sources();
            assert_eq!(said(&app, LogLevel::Info), 1, "said once");
            assert_eq!(app.log.unseen(), warnings);

            app.refresh_sample_source(0);
            assert!(app.status.contains("is missing"), "{}", app.status);
        }

        /// A source that is there and will not read as a folder, here a file, is
        /// a real failure: it still warns, and its row reads failed rather than
        /// missing.
        #[test]
        fn a_source_that_is_there_but_will_not_read_still_warns() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let not_a_folder = directory.path().join("notes.txt");
            std::fs::write(&not_a_folder, "not a folder").expect("fixture");
            let spec = not_a_folder.display().to_string();
            let warnings = app.log.unseen();

            app.add_sample_sources(std::slice::from_ref(&spec));
            app.settle_sample_sources();

            assert_eq!(app.log.unseen(), warnings + 1, "a warning badge");
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.level == LogLevel::Warn && line.text.contains(&spec)),
                "the log warns about it"
            );
            let rows = app.source_rows();
            assert!(rows[0].state.starts_with("failed"), "{:?}", rows[0].state);
        }

        /// A folder waiting for its first samples is still a valid source. Its row
        /// reports zero sounds and the import does not raise a warning badge.
        #[test]
        fn an_empty_sample_folder_has_a_ready_row_without_a_warning() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let empty = directory.path().join("empty-kit");
            std::fs::create_dir(&empty).expect("fixture");
            let spec = empty.display().to_string();
            let warnings = app.log.unseen();

            app.add_sample_sources(std::slice::from_ref(&spec));
            app.settle_sample_sources();

            assert_eq!(
                app.source_reports[0].state,
                GlobalSourceState::Ready { banks: 0 }
            );
            let rows = app.source_rows();
            assert_eq!(rows[0].state, "0 sound(s)");
            assert!(!rows[0].dimmed);
            assert_eq!(app.log.unseen(), warnings, "an empty folder does not warn");
        }

        /// A source left inside a set that is gone from the sets folder - deleted
        /// or renamed outside the studio - is forgotten at start with an
        /// information line. One inside a set that is still there stays, even
        /// when its own folder is missing.
        #[test]
        fn a_source_inside_a_deleted_set_is_forgotten_at_start() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            let sets = directory.path().join("sets");
            let kept = sets.join("tuesday").join("kit");
            std::fs::create_dir_all(&kept).expect("a set that is there");
            let gone = sets
                .join("monday")
                .join(rustel_runtime::product::SESSIONS_DIRECTORY_NAME);
            let missing = sets.join("tuesday").join("unplugged");
            app.prefs.sets_directory = Some(sets.display().to_string());
            app.prefs.sample_sources = [&gone, &kept, &missing]
                .into_iter()
                .map(|folder| crate::prefs::SampleSourcePref {
                    spec: folder.display().to_string(),
                    enabled: true,
                })
                .collect();
            let gone = gone.display().to_string();
            app.prefs
                .sample_source_renames
                .entry(gone.clone())
                .or_default()
                .insert("sessions".into(), "old".into());

            app.forget_sources_in_gone_sets();

            let specs: Vec<&str> = app
                .prefs
                .sample_sources
                .iter()
                .map(|source| source.spec.as_str())
                .collect();
            assert_eq!(
                specs,
                [
                    kept.display().to_string().as_str(),
                    missing.display().to_string().as_str()
                ]
            );
            assert!(app.prefs.sample_source_renames.is_empty());
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.level == LogLevel::Info
                        && line.text.contains(&gone)
                        && line.text.contains("the set it was in is gone")),
                "the log says what went"
            );
        }

        /// A source that is there and could not be imported counts on the header's
        /// warning chip until it comes in; its line stays in the log, resolved.
        #[test]
        fn a_failed_source_stops_counting_once_it_comes_in() {
            let directory = tempfile::tempdir().expect("temp dir");
            let mut app = app_over(directory.path());
            // A file where the folder should be: there, and will not read.
            let kit = directory.path().join("kit");
            std::fs::write(&kit, "not a folder").expect("fixture");
            let spec = kit.display().to_string();
            app.prefs.sample_sources = vec![crate::prefs::SampleSourcePref {
                spec: spec.clone(),
                enabled: true,
            }];
            let unseen = app.log.unseen();
            app.adopt_global_sources();
            app.settle_sample_sources();
            assert!(
                matches!(app.source_reports[0].state, GlobalSourceState::Failed(_)),
                "{:?}",
                app.source_reports
            );
            assert_eq!(app.log.unseen(), unseen + 1, "the chip counts it");

            std::fs::remove_file(&kit).expect("the file goes");
            std::fs::create_dir(&kit).expect("the kit arrives");
            std::fs::write(kit.join("kick.wav"), b"fixture").expect("sample");
            let library = app.worker.library().expect("the engine's library");
            library.adopt_global_sources_settled(&app.prefs.global_sources());
            app.settle_sample_sources();
            assert!(
                matches!(app.source_reports[0].state, GlobalSourceState::Ready { .. }),
                "{:?}",
                app.source_reports
            );
            assert_eq!(app.log.unseen(), unseen, "the chip counts it down");
            assert!(
                app.log
                    .lines()
                    .iter()
                    .any(|line| line.resolved && line.text.contains(&spec)),
                "the line stays, resolved"
            );
        }
    }
}
