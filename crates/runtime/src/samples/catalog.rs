use super::*;

/// Video clips one set may keep pictures for. Each strip is bounded by its
/// own budget, and the count is bounded so a score cannot ask for a
/// picture of a whole sample folder.
#[cfg(feature = "video")]
const MAX_TRACKED_VIDEO_CLIPS: usize = 8;

/// Drop the clips no host shows: a strip only this table holds, a
/// refusal, and a sound with no picture. A decode under way stays.
#[cfg(feature = "video")]
fn make_room_for_a_clip(videos: &mut HashMap<Arc<str>, VideoClip>) {
    videos.retain(|_, clip| match clip {
        VideoClip::Decoding => true,
        VideoClip::Ready(strip) => Arc::strong_count(strip) > 1,
        VideoClip::Refused { .. } | VideoClip::NotVideo => false,
    });
}

/// Picture decodes that run at once. Each takes a few cores beside the
/// audio engine, so a set of many clips decodes them a few at a time.
#[cfg(feature = "video")]
const MAX_PICTURE_DECODES: usize = 2;

/// The picture decodes running now, and the wait for a free one.
#[cfg(feature = "video")]
static PICTURE_DECODES: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// One of the [`MAX_PICTURE_DECODES`] turns, given back on drop.
#[cfg(feature = "video")]
struct PictureTurn;

#[cfg(feature = "video")]
impl PictureTurn {
    fn take() -> Self {
        let (running, freed) = &PICTURE_DECODES;
        let mut running = running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *running >= MAX_PICTURE_DECODES {
            running = freed
                .wait(running)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *running += 1;
        Self
    }
}

#[cfg(feature = "video")]
impl Drop for PictureTurn {
    fn drop(&mut self) {
        let (running, freed) = &PICTURE_DECODES;
        *running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) -= 1;
        freed.notify_one();
    }
}

/// Fetch a video sample's container bytes the way the loader fetches a
/// sample, then decode its picture.
///
/// A file read where it lies goes straight to the picture. A fetched
/// one is checked by its audio decode first, as for any sample: the
/// picture decode refuses codecs this build cannot read, and a refused
/// picture must not evict cache bytes the sound still plays from. A
/// container with no video track has no picture: `None`.
#[cfg(feature = "video")]
fn decode_video_picture(
    shared: &Shared,
    url: &Arc<str>,
) -> Result<Option<crate::video::VideoThumbnails>, String> {
    let _turn = PictureTurn::take();
    let budget = sample_fetch::FetchBudget::for_transfer(
        FileLimit::of(url).bytes,
        shared.publication.cancellation(),
    );
    let score_access = shared
        .score_sources
        .read()
        .expect("score sample sources")
        .get(url)
        .cloned();
    let extension = match codec_for(url) {
        Codec::Mp4 => "mp4",
        Codec::Matroska => "mkv",
        _ => return Err(format!("{url} is not a video container")),
    };
    let validated = |bytes: &[u8]| codecs::decode_guarded(url, bytes, None).map(|_| bytes.to_vec());
    let bytes = match score_access {
        // A file where it lies is its own cache: nothing to guard, so the
        // sound need not decode first, and the bytes are not copied.
        Some(access @ ScoreFetchAccess::Local { .. }) => {
            fetch_score_source_with_budget(url, &access, FileLimit::of(url).bytes, &budget, || {})
        }
        None if url.starts_with("file://") => fetch_located(url),
        Some(access) => fetch_score_source_cached_with_budget(
            &shared.score_cache,
            url,
            &access,
            ScoreCacheKind::Audio,
            FileLimit::of(url).bytes,
            CacheFetchScope {
                budget: &budget,
                publication: &shared.publication,
            },
            validated,
        ),
        None => fetch_cached_decoded_with_budget(
            &shared.host_cache,
            url,
            &budget,
            &shared.publication,
            validated,
        ),
    }?;
    crate::video::decode_thumbnails(bytes, extension, &shared.publication.cancellation())
}

/// A pack's base as a prefix its files start with: with the slash, so
/// `…/piano` does not claim `…/piano-two/`.
pub(super) fn source_prefix(base: &str) -> std::borrow::Cow<'_, str> {
    if base.ends_with('/') {
        std::borrow::Cow::Borrowed(base)
    } else {
        std::borrow::Cow::Owned(format!("{base}/"))
    }
}

pub(super) fn default_categories() -> &'static DefaultCategories {
    static CATEGORIES: std::sync::OnceLock<DefaultCategories> = std::sync::OnceLock::new();
    CATEGORIES.get_or_init(|| {
        let Ok(pinned) = serde_json::from_str::<PinnedFile>(PINNED_BANKS) else {
            return Vec::new();
        };
        let mut declared: Vec<(String, SoundCategory)> = pinned
            .sources
            .iter()
            .filter_map(|source| {
                let base = source.base.as_deref()?;
                let category = source.category?;
                Some((source_prefix(base).to_lowercase(), category))
            })
            .chain(
                pinned
                    .inline
                    .category
                    .map(|category| (source_prefix(&pinned.inline.base).to_lowercase(), category)),
            )
            .collect();
        declared.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| b.0.cmp(&a.0)));
        declared
    })
}

/// Cache presence for a pack or sound on local disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheState {
    Cached,
    Partial,
    Uncached,
}

impl CacheState {
    pub fn from_counts(cached_files: usize, total_files: usize) -> Self {
        if total_files > 0 && cached_files >= total_files {
            Self::Cached
        } else if cached_files > 0 {
            Self::Partial
        } else {
            Self::Uncached
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cached => "cached",
            Self::Partial => "partial",
            Self::Uncached => "uncached",
        }
    }
}

/// Load state of the manifest behind a pack in [`SampleCatalogue`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestState {
    #[default]
    Ready,
    Loading,
    Failed,
}

impl ManifestState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Loading => "loading",
            Self::Failed => "failed",
        }
    }
}

/// Summary of one sample pack or imported source in [`SampleCatalogue`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SampleCataloguePack {
    pub pack: String,
    pub category: SoundCategory,
    pub source: String,
    pub shortcut: Option<String>,
    pub import: Option<String>,
    pub built_in: bool,
    pub sounds: usize,
    pub files: usize,
    pub cached_files: usize,
    pub cached_bytes: u64,
    pub cache_state: CacheState,
    pub manifest_state: ManifestState,
    pub manifest_error: Option<String>,
}

/// One sound entry in [`SampleCatalogue`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SampleCatalogueSound {
    pub pack: String,
    pub sound: String,
    pub variants: usize,
    pub files: usize,
    pub pitched: bool,
    pub category: SoundCategory,
    pub origin: SoundOrigin,
    pub source: String,
    pub shortcut: Option<String>,
    pub import: Option<String>,
    pub cached_files: usize,
    pub cached_bytes: u64,
    pub cache_state: CacheState,
    pub variant_names: Vec<String>,
}

/// Machine-readable snapshot of sample packs, sounds, variant counts, and disk cache state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SampleCatalogue {
    pub complete: bool,
    pub warnings: Vec<String>,
    pub packs: Vec<SampleCataloguePack>,
    pub sounds: Vec<SampleCatalogueSound>,
}

impl Default for SampleCatalogue {
    fn default() -> Self {
        Self {
            complete: true,
            warnings: Vec::new(),
            packs: Vec::new(),
            sounds: Vec::new(),
        }
    }
}

/// Format a `samples(...)` score expression for `spec`, preferring a valid
/// shorthand such as `github:user/repo` when one applies.
pub fn samples_import_hint(spec: &str) -> String {
    let shortcut = source_shortcut(spec);
    let preferred = shortcut.as_deref().unwrap_or(spec);
    let quoted = serde_json::to_string(preferred).unwrap_or_else(|_| format!("{preferred:?}"));
    format!("samples({quoted})")
}

/// Return a `samples(...)` shorthand for `source` when one exists.
///
/// Preserves existing shorthands (`github:`, `bubo:`, `shabda:`, `local:`),
/// maps GitHub repository pages, and turns pinned `raw.githubusercontent.com`
/// manifest URLs back into their `github:` shorthand.
pub fn source_shortcut(source: &str) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    if SHORTHANDS
        .iter()
        .any(|shorthand| shorthand.read(trimmed).is_some())
    {
        return Some(trimmed.to_owned());
    }
    if let Some(shorthand) = repo_page_source(trimmed) {
        return Some(shorthand);
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("raw.githubusercontent.com") {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 4 {
        return None;
    }
    let user = segments[0];
    let repo = segments[1];
    let branch = segments[2];
    let rest = &segments[3..];
    if rest == [GITHUB_SAMPLE_MANIFEST] {
        return Some(if branch == "main" {
            format!("github:{user}/{repo}")
        } else {
            format!("github:{user}/{repo}/{branch}")
        });
    }
    if rest.last() == Some(&GITHUB_SAMPLE_MANIFEST) {
        let dir = rest[..rest.len() - 1].join("/");
        return Some(format!("github:{user}/{repo}/{branch}/{dir}"));
    }
    if rest
        .last()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".json"))
    {
        let tail = rest.join("/");
        return Some(format!("github:{user}/{repo}/{branch}/{tail}"));
    }
    None
}

pub(super) fn inline_pack_name(base: &str) -> String {
    base.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("built-in")
        .to_owned()
}

/// The shipped packs a pin file and a font map describe. Only the packs
/// that bring files: an alias-only pin has no row's worth of anything.
pub(super) fn default_sources_from(pinned_banks: &str, pinned_fonts: &str) -> Vec<DefaultSource> {
    let mut sources = Vec::new();
    if let Ok(pinned) = serde_json::from_str::<PinnedFile>(pinned_banks) {
        for source in pinned.sources {
            if let Some(base) = source.base {
                sources.push(DefaultSource {
                    name: source.name,
                    url: source.url,
                    base,
                    category: source.category.unwrap_or(SoundCategory::Other),
                });
            }
        }
        if !pinned.inline.banks.is_empty() {
            let base = pinned.inline.base;
            sources.push(DefaultSource {
                name: inline_pack_name(&base),
                url: base.clone(),
                base,
                category: pinned.inline.category.unwrap_or(SoundCategory::Other),
            });
        }
    }
    if let Ok(fonts) = serde_json::from_str::<PinnedFonts>(pinned_fonts)
        && !fonts.fonts.is_empty()
    {
        sources.push(DefaultSource {
            name: "gm soundfonts".to_owned(),
            url: fonts.base.clone(),
            base: fonts.base,
            category: SoundCategory::Font,
        });
    }
    sources
}

/// Banks baked into the pin file - Dirt-Samples and friends - not fetched
/// from a remote manifest.
pub(super) fn inline_banks_from(pinned: &PinnedFile) -> HashMap<String, Bank> {
    pinned
        .inline
        .banks
        .iter()
        .map(|(name, files)| {
            let urls = files
                .iter()
                .map(|file| Arc::from(join_url(&pinned.inline.base, file)))
                .collect();
            (name.clone(), Bank::Array(urls))
        })
        .collect()
}

/// What the pin file says an inline pack holds, when its banks are not
/// in the live map yet - after a refresh cleared them, or before the
/// first poll.
fn pinned_inline_files(source: &DefaultSource) -> Option<(usize, HashSet<Arc<str>>)> {
    let pinned: PinnedFile = serde_json::from_str(PINNED_BANKS).ok()?;
    if pinned.inline.banks.is_empty()
        || source_prefix(&source.base) != source_prefix(&pinned.inline.base)
    {
        return None;
    }
    let mut files = HashSet::new();
    for file_list in pinned.inline.banks.values() {
        for file in file_list {
            files.insert(Arc::from(join_url(&pinned.inline.base, file)));
        }
    }
    Some((pinned.inline.banks.len(), files))
}

impl SoundEntry {
    pub fn variant_label(&self, variant: usize) -> String {
        let indexed = format!("{}:{variant}", self.name);
        self.variant_names
            .get(variant)
            .filter(|name| !name.is_empty())
            .map_or(indexed.clone(), |name| format!("{indexed} ({name})"))
    }
}

pub(super) fn local_sample_file_stem(location: &str) -> Option<String> {
    let path = location.strip_prefix("file://")?;
    std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
}

pub(super) fn local_variant_names(bank: &Bank) -> Vec<String> {
    let names: Vec<String> = match bank {
        Bank::Array(urls) => urls
            .iter()
            .map(|url| local_sample_file_stem(url).unwrap_or_default())
            .collect(),
        Bank::Notes(notes) => {
            let variants = notes.iter().map(|(_, urls)| urls.len()).max().unwrap_or(0);
            (0..variants)
                .map(|index| {
                    notes
                        .iter()
                        .find_map(|(_, urls)| urls.get(index))
                        .and_then(|url| local_sample_file_stem(url))
                        .unwrap_or_default()
                })
                .collect()
        }
    };
    if names.iter().any(|name| !name.is_empty()) {
        names
    } else {
        Vec::new()
    }
}

/// Whether a Settings source is a folder already on this machine, so
/// there is nothing to download: a path, or a `local:` folder.
pub fn source_is_local(spec: &str) -> bool {
    folder_of_spec(spec).is_some()
}

/// Keep the least-specific enabled local folders. An enabled parent owns all
/// banks below it, so retaining a child would only scan and list the same
/// files twice. Two remote rows that read one map are one source too.
/// Other remote sources and disabled roots that no enabled row owns are
/// preserved in their order.
pub fn deduplicated_global_sources(sources: &[GlobalSource]) -> Vec<GlobalSource> {
    deduplicated_global_sources_with_owners(sources).0
}

/// Deduplicate sources and report each removed source's surviving owner.
/// Preferences use the ownership pairs to move source-scoped bank aliases
/// before the redundant child row disappears.
pub fn deduplicated_global_sources_with_owners(
    sources: &[GlobalSource],
) -> (Vec<GlobalSource>, Vec<(String, String)>) {
    let local_paths: Vec<(usize, String, bool)> = sources
        .iter()
        .enumerate()
        .filter_map(|(index, source)| {
            let folder = folder_of_spec(&source.spec)?;
            let path = Path::new(&folder).canonicalize().ok()?;
            // Not folded to one case: on a filesystem that folds, the
            // canonical form already spells the folder the one way it is
            // written, and on one that does not, `Kit` and `kit` are two
            // folders whose sounds must both survive.
            let key = path
                .to_string_lossy()
                .trim_end_matches(['/', '\\'])
                .to_owned();
            Some((index, key, source.enabled))
        })
        .collect();
    let mut enabled: Vec<(usize, String)> = local_paths
        .iter()
        .filter(|(_, _, enabled)| *enabled)
        .map(|(index, path, _)| (*index, path.clone()))
        .collect();
    enabled.sort_by_key(|(_, path)| (path.len(), path.clone()));
    let mut accepted: Vec<(usize, String)> = Vec::new();
    for (index, path) in enabled {
        let is_covered = accepted.iter().any(|(_, parent)| {
            path == *parent
                || path
                    .strip_prefix(parent)
                    .is_some_and(|rest| rest.starts_with(['/', '\\']))
        });
        if !is_covered {
            accepted.push((index, path));
        }
    }
    let mut owners: HashMap<usize, usize> = local_paths
        .iter()
        .filter_map(|(index, path, _)| {
            accepted
                .iter()
                .find(|(parent_index, parent)| {
                    index != parent_index
                        && (path == parent
                            || path
                                .strip_prefix(parent)
                                .is_some_and(|rest| rest.starts_with(['/', '\\'])))
                })
                .map(|(parent_index, _)| (*index, *parent_index))
        })
        .collect();
    owners.extend(same_remote_owners(sources));
    let kept = sources
        .iter()
        .enumerate()
        .filter(|(index, _)| !owners.contains_key(index))
        .map(|(_, source)| source.clone())
        .collect();
    let mut ownership_indices: Vec<(usize, usize)> = owners.into_iter().collect();
    ownership_indices.sort_by_key(|(child, _)| *child);
    let ownership = ownership_indices
        .into_iter()
        .filter_map(|(child, parent)| {
            let child = sources.get(child)?.spec.clone();
            let parent = sources.get(parent)?.spec.clone();
            (child != parent).then_some((child, parent))
        })
        .collect();
    (kept, ownership)
}

/// Remote rows that read the same map, such as `github:user/repo` and
/// `https://github.com/user/repo`, each paired with the first enabled row
/// of that map, which owns them. A map no enabled row reads keeps its rows.
fn same_remote_owners(sources: &[GlobalSource]) -> Vec<(usize, usize)> {
    let map_of =
        |source: &GlobalSource| match read_source(source.spec.trim(), GITHUB_SAMPLE_MANIFEST) {
            SampleSource::Url(url) if folder_of_spec(&source.spec).is_none() => Some(url),
            _ => None,
        };
    let maps: Vec<Option<String>> = sources.iter().map(map_of).collect();
    let mut owners = Vec::new();
    for (index, map) in maps.iter().enumerate() {
        let Some(map) = map else { continue };
        let owner = sources
            .iter()
            .zip(&maps)
            .position(|(source, other)| source.enabled && other.as_ref() == Some(map));
        if let Some(owner) = owner.filter(|owner| *owner != index) {
            owners.push((index, owner));
        }
    }
    owners
}

/// The distinct file URLs a bank names.
pub(super) fn cmp_ascii_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
        .then_with(|| a.cmp(b))
}

pub(super) fn bank_file_urls(bank: &Bank) -> Vec<&Arc<str>> {
    match bank {
        Bank::Array(urls) => urls.iter().collect(),
        Bank::Notes(notes) => notes.iter().flat_map(|(_, urls)| urls.iter()).collect(),
    }
}

fn source_sort_key(slot: &GlobalSlot) -> String {
    folder_of_spec(&slot.spec)
        .and_then(|folder| Path::new(&folder).canonicalize().ok())
        .map(|path| path.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| slot.spec.to_ascii_lowercase())
}

/// Rebuild the flat imported layer from the rows. Banks with the same name
/// get stable source-scoped aliases rather than silently replacing one another.
pub(super) fn rebuild_global(shared: &Shared, global: &RwLock<HashMap<String, Bank>>) {
    let global_rows = shared.global_rows.lock().expect("global source rows");
    let renames = shared.renames.read().expect("bank renames");
    let source_renames = shared.source_renames.read().expect("source bank renames");
    let mut auto_aliases = shared.auto_aliases.write().expect("automatic bank aliases");
    let mut flat: HashMap<String, Bank> = HashMap::new();
    let mut source_of: HashMap<String, Arc<str>> = HashMap::new();
    let mut rows: Vec<&GlobalSlot> = global_rows.slots.iter().collect();
    rows.sort_by_key(|slot| (source_sort_key(slot), slot.row));
    for slot in rows {
        // An Off row brings nothing. Every other row brings what it holds:
        // a row still on its way keeps what it brought last time.
        if matches!(slot.stage, RowStage::Off) {
            continue;
        }
        let mut banks: Vec<_> = slot.banks.iter().collect();
        banks.sort_by_key(|(name, _)| *name);
        for (original, bank) in banks {
            let identity = (slot.spec.clone(), original.clone());
            let manual = source_renames
                .get(&identity)
                .or_else(|| renames.get(original));
            let requested = manual.cloned().unwrap_or_else(|| original.clone());
            let remembered = manual
                .is_none()
                .then(|| auto_aliases.get(&identity).cloned())
                .flatten();
            let name = if remembered
                .as_ref()
                .is_some_and(|name| !flat.contains_key(name))
            {
                remembered.expect("checked above")
            } else if !flat.contains_key(&requested) {
                requested.clone()
            } else {
                let mut suffix = 1usize;
                loop {
                    let candidate = format!("{requested}_{suffix}");
                    if !flat.contains_key(&candidate)
                        && !auto_aliases.values().any(|alias| alias == &candidate)
                    {
                        break candidate;
                    }
                    suffix += 1;
                }
            };
            if name != requested {
                auto_aliases.insert(identity, name.clone());
            }
            source_of.insert(name.clone(), Arc::from(slot.spec.as_str()));
            flat.insert(name, bank.clone());
        }
    }
    drop(auto_aliases);
    drop(source_renames);
    drop(renames);
    drop(global_rows);
    // One write each, so the browser never sees a moment with the old
    // sources gone and the new ones not yet in.
    let mut global = global.write().expect("global banks");
    *shared.global_file_names.write().expect("global filenames") =
        local_names::index(flat.values());
    *global = flat;
    drop(global);
    *shared.global_source_of.write().expect("global sources") = source_of;
}

/// What one imported folder holds, and how its row should read: missing
/// when the folder is not there, failed when it is there and will not
/// read.
pub(super) fn walk_global_folder(folder: &str) -> (Vec<(String, Bank)>, RowStage) {
    let root = Path::new(folder.trim());
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) => {
            let why = format!("cannot read {}: {error}", root.display());
            let stage = if error.kind() == std::io::ErrorKind::NotFound {
                RowStage::Missing(why)
            } else {
                RowStage::Failed(why)
            };
            return (Vec::new(), stage);
        }
    };
    match folder_banks(&root, &[]) {
        Ok(banks) => (banks, RowStage::Ready),
        Err(error) => (Vec::new(), RowStage::Failed(error)),
    }
}

/// Whether a source spelling is a folder on this machine: a bare absolute
/// path, or the `local:` spelling a score would use. A drop and the
/// picker hand over bare paths; nothing tells anyone to type `local:`.
pub fn folder_of_spec(spec: &str) -> Option<String> {
    let spec = spec.trim();
    if Path::new(spec).is_absolute() {
        return Some(spec.to_owned());
    }
    match read_source(spec, "") {
        SampleSource::LocalFolder(folder) => Some(folder),
        SampleSource::Url(_) => None,
    }
}

impl SampleLibrary {
    /// Take the open set's own folder up as sample banks.
    ///
    /// A set is a folder of scores, and audio a player drops beside them is
    /// theirs: it belongs in the browser and in `s(...)` with nothing
    /// written and no flag passed. `samples('local:...')` asks a host grant
    /// to do exactly this, which is why the grant is the studio's to give
    /// rather than the score's to ask for.
    ///
    /// A file in a subfolder is a variant of that folder's bank, so
    /// `kicks/1.wav` and `kicks/2.wav` are `s("kicks")` and `s("kicks:1")`.
    /// Files directly inside the set folder form one bank named after that
    /// folder (see `folder_banks`). A local file also has a filename
    /// address when `local_names::index` accepts its stem, so
    /// `deep_bass.wav` is `s("deep_bass")`.
    ///
    /// `sessions/` and `exports/` are skipped: those are the set's takes,
    /// its tapes and its bounces, and last night's recording is not an
    /// instrument.
    ///
    /// A bank takes the name it is given, so a set holding a `bd` folder plays
    /// its own `bd` - the precedence a score's `samples()` already has over
    /// the pinned banks. The browser files it under `set`, so which one is
    /// sounding is on screen rather than a surprise. Answering again
    /// replaces the last set's banks: they belong to that set, and leaving
    /// them behind would let one set's `kicks` play in another. What each of
    /// them displaced goes back on the way out, so a `bd` this set took over
    /// from a score's import is the score's again at the next one.
    pub fn adopt_set_folder(&self, folder: &Path) -> Result<usize, String> {
        self.adopt_set_folder_inner(folder, false)
    }

    /// Re-read the open set's folder, so the set holds what is on disk now.
    /// Unlike switching sets, a refresh that fails leaves the current banks
    /// in place, and a name a score or prebake redefined stays theirs.
    pub fn refresh_set_folder(&self, folder: &Path) -> Result<usize, String> {
        self.adopt_set_folder_inner(folder, true)
    }

    /// The open set's folder, canonical, as the last set change read it.
    pub fn set_folder(&self) -> Option<PathBuf> {
        self.shared.set_folder.read().expect("set folder").clone()
    }

    fn adopt_set_folder_inner(&self, folder: &Path, refresh: bool) -> Result<usize, String> {
        // Read before either lock is taken: the folder is walked on the
        // thread that opened the set, and the browser reads these two at
        // the other end of them.
        let root = folder
            .canonicalize()
            .map_err(|error| format!("set samples: cannot read {}: {error}", folder.display()));
        let staged: Result<Vec<(String, Bank)>, String> = root
            .clone()
            .and_then(|root| set_folder_banks(&root))
            .map(|banks| {
                banks
                    .into_iter()
                    .map(|(name, bank)| (self.renamed(name), bank))
                    .collect()
            });
        if refresh && let Err(error) = &staged {
            return Err(error.clone());
        }
        let mut custom = self.custom.write().expect("custom banks");
        let mut owners = self.shared.bank_owners.write().expect("bank owners");
        // A refresh leaves alone a name the session holds outside this set:
        // a score or prebake registered it, and only opening a set takes a
        // name over (see `publish_score_custom`).
        let staged = staged.map(|banks| {
            banks
                .into_iter()
                .filter(|(name, _)| {
                    !refresh
                        || owners.get(name).is_some_and(BankOwner::is_set)
                        || !custom.contains_key(name)
                })
                .collect::<Vec<_>>()
        });
        let limit = SAMPLE_BANK_CAPACITY - 1;
        // The session's size once this set's banks are put down and the
        // folder's are taken up, counted the way `publish_score_custom`
        // counts it: a name already held is replaced rather than added, and
        // the session's total is what the limit is on - not anything the
        // set's folder is responsible for. It is counted before either map
        // changes, so a refresh that does not fit changes nothing.
        let full = staged
            .as_ref()
            .is_ok_and(|banks| {
                let held = |name: &str| {
                    custom.contains_key(name)
                        && !matches!(owners.get(name), Some(BankOwner::Set { displaced: None }))
                };
                let kept = custom.keys().filter(|name| held(name)).count();
                let additional = banks.iter().filter(|(name, _)| !held(name)).count();
                kept.saturating_add(additional) > limit
            })
            .then(|| format!("the session holds more than the {limit}-bank limit"));
        if refresh && let Some(error) = full {
            return Err(error);
        }
        // Switching sets closes the previous one even when the new folder
        // does not read or does not fit: one set's `kicks` never plays in
        // the next. What a set bank hid comes back under its import.
        let closed: Vec<(String, BankOwner)> =
            owners.extract_if(|_, owner| owner.is_set()).collect();
        for (name, owner) in closed {
            match owner {
                BankOwner::Set {
                    displaced: Some(Displaced { bank, import }),
                } => {
                    custom.insert(name.clone(), bank);
                    if let Some(import) = import {
                        owners.insert(name, BankOwner::Import(import));
                    }
                }
                _ => {
                    custom.remove(&name);
                }
            }
        }
        *self
            .shared
            .custom_file_names
            .write()
            .expect("custom filenames") = local_names::index(custom.values());
        // The folder belongs to the open set even when its samples do not
        // fit, so its images and videos stay readable.
        *self.shared.set_folder.write().expect("set folder") = root.ok();
        let staged = staged?;
        if let Some(error) = full {
            return Err(error);
        }
        for (name, bank) in staged {
            let previous = custom.insert(name.clone(), bank);
            let import = match owners.remove(&name) {
                Some(BankOwner::Import(import)) => Some(import),
                _ => None,
            };
            let displaced = previous.map(|bank| Displaced { bank, import });
            owners.insert(name, BankOwner::Set { displaced });
        }
        *self
            .shared
            .custom_file_names
            .write()
            .expect("custom filenames") = local_names::index(custom.values());
        Ok(owners.values().filter(|owner| owner.is_set()).count())
    }

    /// Rename imported banks, by the name they arrived under.
    ///
    /// Only the imported layers answer to this - the set's own folder and
    /// the sources in Settings. The pinned banks are shared vocabulary: a
    /// score that says `bd` means the same thing on anybody's machine, and
    /// a local rename of one would quietly stop being true the moment the
    /// set was handed over.
    pub fn set_bank_renames(&self, renames: HashMap<String, String>) {
        *self.shared.renames.write().expect("bank renames") = renames;
        // The imported layer answers to the overlay too, and its rows are
        // still here to be read through it again.
        rebuild_global(&self.shared, &self.global);
    }

    /// Apply aliases using the source plus original name as the identity.
    pub fn set_source_bank_renames(&self, renames: HashMap<(String, String), String>) {
        *self
            .shared
            .source_renames
            .write()
            .expect("source bank renames") = renames;
        rebuild_global(&self.shared, &self.global);
    }

    pub fn alias_for_import(&self, spec: &str, original: &str) -> String {
        {
            let source_renames = self
                .shared
                .source_renames
                .read()
                .expect("source bank renames");
            if !source_renames.is_empty()
                && let Some(alias) = source_renames.get(&(spec.to_owned(), original.to_owned()))
            {
                return alias.clone();
            }
        }
        {
            let auto_aliases = self
                .shared
                .auto_aliases
                .read()
                .expect("automatic bank aliases");
            if !auto_aliases.is_empty()
                && let Some(alias) = auto_aliases.get(&(spec.to_owned(), original.to_owned()))
            {
                return alias.clone();
            }
        }
        self.shared
            .renames
            .read()
            .expect("bank renames")
            .get(original)
            .cloned()
            .unwrap_or_else(|| original.to_owned())
    }

    pub fn original_for_import_alias(&self, spec: &str, alias: &str) -> Option<String> {
        self.banks_for_import(spec)
            .into_iter()
            .find(|original| self.alias_for_import(spec, original) == alias)
    }

    /// The name an imported bank goes by, after the player's renames.
    pub(super) fn renamed(&self, name: String) -> String {
        self.shared
            .renames
            .read()
            .expect("bank renames")
            .get(&name)
            .cloned()
            .unwrap_or(name)
    }

    /// Register the sources the player added in Settings, replacing the
    /// ones registered before.
    ///
    /// A folder is walked on the manifest worker, and a URL pack is a
    /// manifest the loader fetches. Both arrive later: the state is
    /// `Loading` until then, and the source keeps the banks of its previous
    /// adoption in the meantime. A folder that does not exist is reported
    /// as `Missing` at once. All names go in the `global` layer, below the
    /// open set's folder and above the pinned banks.
    ///
    /// A source that cannot be read is reported and skipped. It is never
    /// fatal: a folder on an unplugged drive must not stop the studio from
    /// opening, and the sound browser shows the source as missing.
    ///
    /// When a later adoption begins before this one puts its rows down,
    /// this one changes nothing.
    pub fn adopt_global_sources(&self, sources: &[GlobalSource]) -> Vec<GlobalSourceReport> {
        // The rows of the last adoption stay up while this one plans its
        // own, and no job of the last adoption lands in the meantime.
        let generation = self
            .shared
            .global_rows
            .lock()
            .expect("global source rows")
            .begin();
        let sources = deduplicated_global_sources(sources);
        let mut slots: Vec<GlobalSlot> = Vec::with_capacity(sources.len());
        let mut packs: Vec<(usize, String)> = Vec::new();
        let mut folders: Vec<String> = Vec::new();
        for (row, source) in sources.iter().enumerate() {
            let spec = source.spec.trim();
            if spec.is_empty() {
                continue;
            }
            let slot = |kind, stage| GlobalSlot {
                row,
                spec: spec.to_owned(),
                kind,
                banks: HashMap::new(),
                stage,
            };
            if !source.enabled {
                let kind = if folder_of_spec(spec).is_some() {
                    GlobalKind::Folder
                } else {
                    GlobalKind::Pack
                };
                slots.push(slot(kind, RowStage::Off));
                continue;
            }
            if let Some(folder) = folder_of_spec(spec) {
                // A folder that is not there has nothing to walk: its row
                // says so at once, and nothing waits in line for it.
                if matches!(Path::new(folder.trim()).try_exists(), Ok(false)) {
                    slots.push(slot(
                        GlobalKind::Folder,
                        RowStage::Missing("no such folder".to_owned()),
                    ));
                    continue;
                }
                // The walk happens on the manifest worker, exactly as a
                // pack's fetch does. A folder keeps what it brought last
                // time until the new walk lands, so re-adopting - which
                // every add, remove and reorder does - never silences a
                // library for the length of a directory scan.
                slots.push(slot(GlobalKind::Folder, RowStage::WalkQueued));
                folders.push(spec.to_owned());
                continue;
            }
            // A pack keeps what it brought last time until its new list
            // lands: a refetch must not silence it in the meantime.
            slots.push(slot(GlobalKind::Pack, RowStage::Fetching));
            packs.push((row, spec.to_owned()));
        }
        #[cfg(test)]
        tests::adoption_planned();
        let installed = self
            .shared
            .global_rows
            .lock()
            .expect("global source rows")
            .install(generation, slots);
        if !installed {
            // A later adoption began while this one planned. The rows are
            // that adoption's to put down.
            return self.global_source_reports();
        }
        rebuild_global(&self.shared, &self.global);
        if !folders.is_empty()
            && let Err(error) = self.enqueue_manifest_work_async_locked(
                ManifestWork::Folders {
                    specs: folders,
                    generation,
                },
                MANIFEST_BATCH_TIMEOUT,
            )
        {
            // The queue refused the walk, so nothing will ever fill these
            // rows: say so on them rather than leaving `fetching…` up for
            // the rest of the session.
            self.shared
                .global_rows
                .lock()
                .expect("global source rows")
                .refuse(generation, GlobalKind::Folder, &error);
        }
        if !packs.is_empty() {
            let (failed, queued) = self.register_global_packs(&packs, generation);
            let mut rows = self.shared.global_rows.lock().expect("global source rows");
            // Only the rows that would not read fail with their own reason,
            // first, so a refused queue does not take it from them.
            for (row, error) in failed {
                rows.fail_row(generation, row, &error);
            }
            if let Err(error) = queued {
                rows.refuse(generation, GlobalKind::Pack, &error);
            }
        }
        self.global_source_reports()
    }

    /// Adopt, and wait for every folder walk to land.
    ///
    /// For tests that want the settled reading rather than the one on the
    /// way to it. A studio never waits: its rows say `fetching…` and the
    /// half-second poll picks them up.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn adopt_global_sources_settled(
        &self,
        sources: &[GlobalSource],
    ) -> Vec<GlobalSourceReport> {
        let _ = self.adopt_global_sources(sources);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.shared.manifest_pending.load(Ordering::Acquire) != 0 && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.global_source_reports()
    }

    /// How every imported source stands right now, in row order - for the
    /// sources page, which asks again as packs land.
    pub fn global_source_reports(&self) -> Vec<GlobalSourceReport> {
        self.shared
            .global_rows
            .lock()
            .expect("global source rows")
            .reports()
    }

    /// The fetch policy the host gives a score, so an imported pack is
    /// granted no less: a pack on one host whose samples live on another is
    /// as ordinary as a score that does the same.
    pub fn set_import_policy(&self, access: ScoreSampleAccess) {
        *self.shared.import_policy.lock().expect("import policy") = Some(access);
        // A source the old policy refused may be allowed now: forget that
        // refusal, so the next ask fetches it at once instead of waiting
        // out the rest a failed fetch earns. A failure the network caused
        // keeps its standing and its rest.
        self.shared
            .source_tables
            .lock()
            .expect("samples source tables")
            .states
            .retain(|_, standing| {
                !matches!(&standing.state, SourceState::Failed(why) if is_policy_refusal(why))
            });
    }

    /// How many score policies this library has taken. A host that reads it
    /// before it sends policies knows they are in force once it has moved by
    /// as many.
    pub fn policies_taken(&self) -> u64 {
        self.shared.policies_taken.load(Ordering::Acquire)
    }

    /// Take back what a score's sources no longer allow under `access`: each
    /// bank a score registered from a source that is gone, and the grant of
    /// its files, so none of them is fetched again. A file already in the
    /// loader's line is refused when the loader reaches it. The open set's
    /// folder and the sources of Settings are the player's own and stay.
    pub fn withdraw_sources(&self, access: &ScoreSampleAccess) {
        self.take_policy(access);
        // A source allowed again: the maps it brought before are fetched
        // anew, and until then a check does not judge the names they bring.
        // Forgotten after the policy is stored, so a map asked for again is
        // published under it.
        {
            let mut tables = self
                .shared
                .source_tables
                .lock()
                .expect("samples source tables");
            let back = tables
                .withdrawn
                .iter()
                .filter(|map| !map_refused(access, map))
                .cloned()
                .collect::<HashSet<_>>();
            tables.forget(|map| back.contains(map));
        }
        self.shared.policies_taken.fetch_add(1, Ordering::Release);
    }

    fn take_policy(&self, access: &ScoreSampleAccess) {
        let mut own: HashSet<Arc<str>> = HashSet::new();
        for bank in self.global.read().expect("global banks").values() {
            own.extend(bank_file_urls(bank).into_iter().cloned());
        }
        {
            let custom = self.custom.read().expect("custom banks");
            let owners = self.shared.bank_owners.read().expect("bank owners");
            for (name, owner) in owners.iter() {
                if owner.is_set()
                    && let Some(bank) = custom.get(name)
                {
                    own.extend(bank_file_urls(bank).into_iter().cloned());
                }
            }
        }
        // The lock order of `publish_score_custom`: grants, banks, owners.
        let mut grants = self
            .shared
            .score_sources
            .write()
            .expect("score sample sources");
        // Stored under the lock of the grants, so a registration that
        // publishes after this reads it: see [`under_current_policy`].
        *self.shared.score_policy.lock().expect("score policy") = Some(access.clone());
        let mut withdrawn = HashSet::new();
        let mut withdrawn_local = false;
        for (url, grant) in grants.iter_mut().filter(|(url, _)| !own.contains(*url)) {
            let was_local = matches!(grant, ScoreFetchAccess::Local { .. });
            *grant = access.regrant(url, grant);
            if *grant == ScoreFetchAccess::Withdrawn {
                withdrawn.insert(Arc::clone(url));
                withdrawn_local |= was_local;
            }
        }
        // Withdraw any custom SF2 soundfonts whose remote/local grant was revoked.
        {
            let mut revoked_keys: Vec<Arc<str>> = Vec::new();
            let mut revoked_cache_keys: Vec<String> = Vec::new();
            {
                let mut custom_sf2 = self
                    .shared
                    .custom_soundfonts
                    .write()
                    .expect("custom soundfonts");
                custom_sf2.retain(|_, entry| {
                    let next = access.regrant(&entry.source_url, &entry.access);
                    if next == ScoreFetchAccess::Withdrawn {
                        revoked_keys.extend(entry.preset_keys.iter().cloned());
                        revoked_cache_keys.push(entry.cache_key.clone());
                        false
                    } else {
                        entry.access = next;
                        true
                    }
                });
            }
            if !revoked_cache_keys.is_empty() {
                let mut cache = self
                    .shared
                    .custom_soundfont_cache
                    .lock()
                    .expect("custom soundfont cache");
                for key in revoked_cache_keys {
                    cache.remove(&key);
                }
            }
            if !revoked_keys.is_empty() {
                let mut revoked_ids: Vec<SampleId> = Vec::new();
                {
                    let mut fonts = self.shared.fonts.write().expect("font table");
                    for key in revoked_keys {
                        if let Some(FontState::Ready(zones)) = fonts.remove(&key) {
                            revoked_ids.extend(zones.iter().map(|zone| zone.id));
                        }
                    }
                }
                if !revoked_ids.is_empty() {
                    let revoked_set: HashSet<SampleId> = revoked_ids.into_iter().collect();
                    let mut ready = self.shared.ready.lock().expect("ready samples");
                    for id in &revoked_set {
                        if let Some(slot) = ready.identities.get_mut(id.0 as usize) {
                            *slot = DecodedIdentity::Forgotten;
                        }
                    }
                    ready.samples.retain(|(id, _)| !revoked_set.contains(id));
                }
            }
        }
        if withdrawn.is_empty() {
            return;
        }
        let taken = |bank: &Bank| {
            bank_file_urls(bank)
                .into_iter()
                .any(|url| withdrawn.contains(url))
        };
        let mut custom = self.custom.write().expect("custom banks");
        let mut owners = self.shared.bank_owners.write().expect("bank owners");
        // A bank the set hid comes back when the set closes, but not one
        // taken back.
        for owner in owners.values_mut() {
            if let BankOwner::Set { displaced } = owner
                && displaced.as_ref().is_some_and(|hidden| taken(&hidden.bank))
            {
                *displaced = None;
            }
        }
        custom.retain(|name, bank| {
            let keep = owners.get(name).is_some_and(BankOwner::is_set) || !taken(bank);
            if !keep {
                owners.remove(name);
            }
            keep
        });
        *self
            .shared
            .custom_file_names
            .write()
            .expect("custom filenames") = local_names::index(custom.values());
        drop((owners, custom, grants));
        // A map that was in when its source went keeps its standing while
        // the source is off: its names were the score's. Its banks are gone,
        // so it is marked, and fetched anew once the source is back.
        let packs: HashSet<String> = self
            .shared
            .global_rows
            .lock()
            .expect("global rows")
            .slots
            .iter()
            .map(|slot| serde_json::to_string(&slot.spec).unwrap_or_default())
            .collect();
        let mut tables = self
            .shared
            .source_tables
            .lock()
            .expect("samples source tables");
        let SourceTables {
            sources, withdrawn, ..
        } = &mut *tables;
        withdrawn.extend(
            sources
                .iter()
                .filter(|map| !packs.contains(*map) && map_refused(access, map))
                .cloned(),
        );
        // If the local sample folder switched directly from one directory to
        // another, drop cached `local:` map standings so they re-read from the
        // new root immediately.
        if withdrawn_local && access.has_local_root() {
            tables.forget(|map| !packs.contains(map) && is_local_map(map));
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn import_policy_for_test(&self) -> Option<ScoreSampleAccess> {
        self.shared
            .import_policy
            .lock()
            .expect("import policy")
            .clone()
    }

    /// Ask the loader for the packs the player named in Settings, in one
    /// job.
    ///
    /// A URL that the player types in Settings is a grant, like
    /// `--allow-sample-origin` for a score from another author. Each pack's
    /// origin is allowed, in addition to the sources a score gets.
    /// A pack's `_base` can then point at a CDN, as a score's imports can.
    /// Fetch the packs of an adoption. A spec that will not read or is not
    /// permitted fails its own row, given back with the reason; the others
    /// are fetched. The second part is the queue's own refusal, which leaves
    /// every pack row still waiting unfilled.
    fn register_global_packs(
        &self,
        packs: &[(usize, String)],
        generation: u64,
    ) -> (Vec<(usize, String)>, Result<(), String>) {
        let mut access = self
            .shared
            .import_policy
            .lock()
            .expect("import policy")
            .clone()
            .unwrap_or_else(|| {
                let mut access = ScoreSampleAccess::denied();
                access.permit_builtin_sources();
                access
            });
        let mut effects = Vec::with_capacity(packs.len());
        let mut failed = Vec::new();
        for (row, spec) in packs {
            let checked = (|| {
                let SampleSource::Url(url) = read_source(spec, "") else {
                    return Err(format!("{spec}: not a URL source"));
                };
                let origin = Url::parse(&url)
                    .map_err(|error| format!("{spec}: invalid sample source: {error}"))?
                    .origin()
                    .ascii_serialization();
                access.permit_source(&origin)?;
                serde_json::to_string(spec).map_err(|error| error.to_string())
            })();
            match checked {
                Ok(effect) => effects.push((effect, None)),
                Err(error) => failed.push((*row, error)),
            }
        }
        let queued = if effects.is_empty() {
            Ok(())
        } else {
            self.register_batch_async_into(
                BankLayer::Global { generation },
                effects,
                &[],
                ManifestAccess::Score(access),
            )
            .map(|_| ())
        };
        (failed, queued)
    }

    /// Forget a pack's cached list, so the next adoption asks for it again
    /// rather than answering out of the cache: Enter on the row means "go
    /// and get it", and a `shabda:` source means a fresh draw.
    pub fn forget_manifest(&self, spec: &str) {
        let SampleSource::Url(url) = read_source(spec.trim(), "") else {
            return;
        };
        self.forget_manifest_url(&url);
        let map = serde_json::to_string(spec.trim()).unwrap_or_default();
        self.shared
            .source_tables
            .lock()
            .expect("samples source tables")
            .forget_state(&map);
    }

    /// Drop a pinned default pack's cached manifest so the next load asks
    /// the network again. Sample files already on disk are kept.
    pub fn forget_default_manifest(&self, url: &str) {
        self.forget_manifest_url(url);
    }

    /// Refetch every shipped pack's list from the network and merge what
    /// changed. Banks under those packs are cleared first so a refresh
    /// does not stack duplicate names.
    pub fn refresh_default_sources(&self) -> Result<(), String> {
        let pinned: PinnedFile = serde_json::from_str(PINNED_BANKS)
            .map_err(|error| format!("pinned sample-banks.json: {error}"))?;
        for source in &pinned.sources {
            self.forget_default_manifest(&source.url);
        }
        let bases: Vec<String> = Self::default_sources()
            .iter()
            .filter(|source| !self.is_font_source(source))
            .map(|source| source.base.clone())
            .collect();
        {
            let mut banks = self.banks.write().expect("default banks");
            banks.retain(|_, bank| {
                bank_file_urls(bank).first().is_none_or(|url| {
                    !bases
                        .iter()
                        .any(|base| url.starts_with(&*source_prefix(base)))
                })
            });
            banks.extend(inline_banks_from(&pinned));
        }
        self.shared
            .init_default_manifests(&pinned.sources, &HashSet::new());
        self.enqueue_manifest_work_async(ManifestWork::Defaults {
            sources: pinned.sources,
            cache_dir: self.shared.host_cache.clone(),
        })
    }

    /// How many of these urls are on disk, and the bytes they take.
    pub fn count_cached_urls<'a>(
        &self,
        urls: impl IntoIterator<Item = &'a Arc<str>>,
    ) -> (usize, u64) {
        let mut held = 0usize;
        let mut bytes = 0u64;
        for url in urls {
            if let Some(len) = cache_entry_bytes(&self.shared.host_cache, url) {
                held += 1;
                bytes = bytes.saturating_add(len);
            }
        }
        (held, bytes)
    }

    fn forget_manifest_url(&self, url: &str) {
        let path = cache_path(&self.shared.host_cache, url);
        let _ = std::fs::remove_file(&path);
        let cache = &self.shared.score_cache;
        let path = cache.path(url, ScoreCacheKind::Manifest);
        let _ = with_score_cache_lock(&cache.base, || match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("forget {}: {error}", path.display())),
        });
    }

    /// Whether the set's own folder already answers `name`.
    ///
    /// Consolidating must not write over audio the player put in the set: a
    /// `bd` folder beside the scores is the set's `bd`, and the pinned bank
    /// must not replace it.
    pub fn set_folder_holds(&self, root: &Path, name: &str) -> bool {
        // The prefix is spelled the way `folder_banks` writes its URLs: the
        // raw path, not a percent-encoded URL, so a set path with a space
        // still matches. The separator is this platform's, because
        // `root.join(...)` builds those URLs and joins with a backslash on
        // Windows.
        let spelled =
            |root: &Path| format!("{}{}", local_file_url(root), std::path::MAIN_SEPARATOR);
        // Both spellings are tried, because the URLs carry whatever root the
        // caller handed `folder_banks` and this is handed one that may not be
        // the same text. Canonicalising is what reconciles them on Unix, where
        // the usual difference is a symlinked temporary directory. On Windows
        // `canonicalize` answers in the `\\?\` verbatim form, which
        // `local_file_url` strips from both sides, so the two spellings meet
        // in the middle. Accepting either is what makes "does this folder
        // hold that bank" mean the same thing on both.
        let mut prefixes = vec![spelled(root)];
        if let Ok(canonical) = root.canonicalize() {
            let canonical = spelled(&canonical);
            if !prefixes.contains(&canonical) {
                prefixes.push(canonical);
            }
        }
        let under = |url: &str| prefixes.iter().any(|prefix| url.starts_with(prefix));
        let holds = |bank: &Bank| match bank {
            Bank::Array(urls) => urls.iter().any(|url| under(url)),
            Bank::Notes(notes) => notes
                .iter()
                .any(|(_, urls)| urls.iter().any(|url| under(url))),
        };
        // Only the set's own layer is asked, not the whole chain: a name
        // the score's `samples()` took over is not the folder's.
        self.custom
            .read()
            .expect("custom banks")
            .get(name)
            .is_some_and(holds)
    }

    /// Copy every file behind `name` into `root`, under a folder of its
    /// own, and report how many landed.
    ///
    /// The naming is the scan's own rule read backwards: files inside a
    /// folder become a bank called after the folder, so `name/0.wav`,
    /// `name/1.wav` is what makes the copied bank answer to `name` - and
    /// `n` still picks between them, in the order the bank had.
    ///
    /// The copy is refused if `name` is not one folder name or the destination
    /// escapes `root` through a path or link.
    ///
    /// Only what is already downloaded is copied. A sound whose files have
    /// never been fetched is reported as nothing copied rather than
    /// silently reaching the network in the middle of a file operation.
    pub fn copy_bank_into(&self, name: &str, root: &Path) -> Result<usize, String> {
        enum Copyable {
            Files(Vec<Arc<str>>),
            Keyed,
            Font,
        }
        let Some(found) = self.look_up(name, |named| match named {
            Named::Bank(Bank::Array(urls)) => Copyable::Files(urls.to_vec()),
            // A keyed bank picks its file by the note nearest the key it is
            // filed under; laid out as a row the scan would read it back
            // by `n`, transposed from C3 - the same name, a different
            // instrument. It is left where it is rather than copied wrong.
            Named::Bank(Bank::Notes(_)) => Copyable::Keyed,
            // A soundfont is a font file and a decode of it, not a set of
            // samples with names: there is nothing to lay in a folder that
            // would play the same way.
            Named::Font(_) => Copyable::Font,
        }) else {
            return Ok(0);
        };
        let urls = match found {
            Copyable::Files(urls) => urls,
            Copyable::Keyed => {
                return Err(format!(
                    "{name} is a keyed bank and cannot be laid out as a row; it stays where it is"
                ));
            }
            Copyable::Font => return Ok(0),
        };
        if urls.is_empty() {
            return Ok(0);
        }
        // All or nothing: a bank copied with gaps is re-read by the scan
        // with the gaps closed, and `s("bd:7")` plays what used to be
        // `bd:9`. Better to say what is missing than to change the score's
        // meaning in the act of making it portable.
        let mut files = Vec::with_capacity(urls.len());
        let mut missing = 0usize;
        for url in &urls {
            match self.cached_bytes_for(url) {
                Some(bytes) => files.push((url.clone(), bytes)),
                None => missing += 1,
            }
        }
        if missing > 0 {
            return Err(format!(
                "{missing} of {} files are not downloaded yet - play it once, or turn on fetch imports",
                urls.len()
            ));
        }
        let mut components = Path::new(name).components();
        if !matches!(
            components.next(),
            Some(std::path::Component::Normal(component))
                if component == std::ffi::OsStr::new(name)
        ) || components.next().is_some()
        {
            return Err(format!(
                "cannot copy {name}: a bank name must be one folder name"
            ));
        }
        std::fs::create_dir_all(root)
            .map_err(|error| format!("create {}: {error}", root.display()))?;
        let root = root
            .canonicalize()
            .map_err(|error| format!("read {}: {error}", root.display()))?;
        let folder = root.join(name);
        if std::fs::symlink_metadata(&folder)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(format!(
                "cannot copy {name}: the bank folder is a symbolic link"
            ));
        }
        std::fs::create_dir_all(&folder)
            .map_err(|error| format!("create {}: {error}", folder.display()))?;
        let folder = folder
            .canonicalize()
            .map_err(|error| format!("read {}: {error}", folder.display()))?;
        if folder.parent() != Some(root.as_path()) {
            return Err(format!(
                "cannot copy {name}: the bank folder leaves the destination"
            ));
        }
        // Zero-padded, because the scan orders a bank's files by name and
        // `10.wav` sorts before `2.wav`.
        let width = urls.len().to_string().len();
        let mut copied = 0usize;
        for (index, (url, bytes)) in files.iter().enumerate() {
            // The extension the scan will accept, read the way the decoder
            // reads it: from the path, not from a query or a fragment.
            let extension = match codec_for(url) {
                Codec::Mp3 => "mp3",
                Codec::Ogg => "ogg",
                Codec::Mp4 => "mp4",
                Codec::Matroska => "mkv",
                Codec::Wav => "wav",
            };
            let into = folder.join(format!("{index:0width$}.{extension}"));
            if std::fs::symlink_metadata(&into)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                return Err(format!(
                    "cannot copy {name}: {} is a symbolic link",
                    into.display()
                ));
            }
            std::fs::write(&into, bytes)
                .map_err(|error| format!("write {}: {error}", into.display()))?;
            copied += 1;
        }
        Ok(copied)
    }

    /// The bytes behind a url, if this machine already has them: a local
    /// file read straight, a downloaded one out of the cache.
    ///
    /// Never a fetch. Consolidating is a file operation the player asked
    /// for, and one that quietly went to the network in the middle would
    /// be a very different thing from the one they asked for.
    fn cached_bytes_for(&self, url: &str) -> Option<Vec<u8>> {
        // Check score source grants first so score `local:` banks stay
        // confined to `ServedRoot` and withdrawn grants cannot be read.
        let grant = self
            .shared
            .score_sources
            .read()
            .expect("score sample sources")
            .get(url)
            .cloned();
        match grant {
            Some(access @ ScoreFetchAccess::Local { .. }) => {
                let budget = sample_fetch::FetchBudget::for_one_fetch_with_cancellation(
                    self.shared.publication.cancellation(),
                );
                fetch_score_source_with_budget(
                    url,
                    &access,
                    FileLimit::of(url).bytes,
                    &budget,
                    || {},
                )
                .ok()
            }
            Some(ScoreFetchAccess::Remote { .. }) => read_sample_cache(
                &self.shared.score_cache.path(url, ScoreCacheKind::Audio),
                FileLimit::of(url).bytes,
            )
            .ok(),
            Some(ScoreFetchAccess::Withdrawn) => None,
            None if url.starts_with("file://") => fetch_located(url).ok(),
            None => read_sample_cache(
                &cache_path(&self.shared.host_cache, url),
                FileLimit::of(url).bytes,
            )
            .ok(),
        }
    }

    /// Every sound a score can name right now, for a browser: banks from
    /// the pinned manifests, banks a score registered, and the General MIDI
    /// fonts, each with how many numbered variants `n` can pick from.
    /// Banks a Settings import brought, under the names they play as.
    pub fn banks_for_import(&self, spec: &str) -> Vec<String> {
        // Read original names from the source row. An alias must not erase
        // the identity used to edit that same alias again.
        let rows = self.shared.global_rows.lock().expect("global source rows");
        let mut names: Vec<String> = rows
            .slots
            .iter()
            .filter(|slot| slot.spec == spec)
            .flat_map(|slot| slot.banks.keys().cloned())
            .collect();
        drop(rows);
        // Score-shaped imports may exist outside a Settings source slot.
        let owners = self.shared.bank_owners.read().expect("bank owners");
        names.extend(
            owners
                .iter()
                .filter(|(_, owner)| {
                    matches!(owner, BankOwner::Import(import) if import.as_ref() == spec)
                })
                .map(|(name, _)| name.clone()),
        );
        drop(owners);
        names.sort();
        names.dedup();
        names
    }

    /// Automatic collision aliases currently assigned to one Settings source.
    pub fn automatic_aliases_for_import(&self, spec: &str) -> Vec<(String, String)> {
        let aliases = self
            .shared
            .auto_aliases
            .read()
            .expect("automatic bank aliases");
        let mut found: Vec<_> = aliases
            .iter()
            .filter(|((source, _), _)| source == spec)
            .map(|((_, original), alias)| (original.clone(), alias.clone()))
            .collect();
        found.sort();
        found
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_catalogue_lock_for_tests<T>(&self, f: impl FnOnce() -> T) -> T {
        let _banks = self.custom.write().expect("custom banks");
        f()
    }

    pub fn catalogue(&self) -> Vec<SoundEntry> {
        let mut entries = Vec::new();
        let variants = |bank: &Bank| match bank {
            Bank::Array(urls) => urls.len(),
            Bank::Notes(notes) => notes.iter().map(|(_, urls)| urls.len()).max().unwrap_or(1),
        };
        let location = |bank: &Bank| match bank {
            Bank::Array(urls) => urls.first().map(|url| url.to_string()),
            Bank::Notes(notes) => notes
                .iter()
                .find_map(|(_, urls)| urls.first())
                .map(|url| url.to_string()),
        };
        // One order for the two, and the same one `publish_score_custom`
        // and `adopt_set_folder` take them in: `custom`, then the owners.
        // The browser reads them on the studio's thread while the loader
        // writes them on the worker's, and a pair taken in both orders is a
        // pair that can wait on itself.
        let custom = self.custom.read().expect("custom banks");
        let owners = self.shared.bank_owners.read().expect("bank owners");
        for (name, bank) in custom.iter() {
            let owner = owners.get(name);
            // The set's own folder brought this one, so say so: a `bd` that
            // is the set's rather than the pinned one is the difference
            // between a surprise and a choice.
            let set = owner.is_some_and(BankOwner::is_set);
            entries.push(SoundEntry {
                name: name.clone(),
                variants: variants(bank),
                variant_names: local_variant_names(bank),
                origin: if set {
                    SoundOrigin::Set
                } else {
                    SoundOrigin::Score
                },
                category: if set {
                    SoundCategory::Set
                } else {
                    SoundCategory::Score
                },
                location: location(bank),
                import: match owner {
                    Some(BankOwner::Import(import)) => Some(import.to_string()),
                    _ => None,
                },
            });
        }
        drop(owners);
        drop(custom);
        let mut names: HashSet<String> = entries.iter().map(|entry| entry.name.clone()).collect();
        let source_of = self.shared.global_source_of.read().expect("global sources");
        for (name, bank) in self.global.read().expect("global banks").iter() {
            if !names.insert(name.clone()) {
                continue;
            }
            entries.push(SoundEntry {
                name: name.clone(),
                variants: variants(bank),
                variant_names: local_variant_names(bank),
                origin: SoundOrigin::Global,
                category: SoundCategory::Mine,
                location: location(bank),
                import: source_of.get(name).map(|spec| spec.to_string()),
            });
        }
        drop(source_of);
        for (name, bank) in self.banks.read().expect("default banks").iter() {
            if !names.insert(name.clone()) {
                continue;
            }
            let location = location(bank);
            entries.push(SoundEntry {
                name: name.clone(),
                variants: variants(bank),
                variant_names: local_variant_names(bank),
                origin: SoundOrigin::Default,
                category: SoundCategory::of_location(location.as_deref()),
                location,
                import: None,
            });
        }
        for (name, fonts) in self.gm.iter() {
            if !names.insert(name.clone()) {
                continue;
            }
            entries.push(SoundEntry {
                name: name.clone(),
                variants: fonts.len(),
                variant_names: Vec::new(),
                origin: SoundOrigin::Font,
                category: SoundCategory::Font,
                location: None,
                import: None,
            });
        }
        // The synths, unless a bank has taken the name - a bank wins at
        // play time, so the browser says the same.
        for name in rustel_voice::NATIVE_SYNTH_SOUNDS {
            if !names.insert((*name).to_owned()) {
                continue;
            }
            entries.push(SoundEntry {
                name: (*name).to_owned(),
                variants: 1,
                variant_names: Vec::new(),
                origin: SoundOrigin::Synth,
                category: SoundCategory::Synth,
                location: None,
                import: None,
            });
        }
        // The audio input stands with the synths: what `s("…")` plays
        // without a sample. Its channels are its variants, and how many
        // there are is the device's to say - a browser with a device sets
        // the count; here it is one, the channel `in` alone plays.
        if names.insert("in".to_owned()) {
            entries.push(SoundEntry {
                name: "in".to_owned(),
                variants: 1,
                variant_names: Vec::new(),
                origin: SoundOrigin::Input,
                category: SoundCategory::Synth,
                location: None,
                import: None,
            });
        }
        // Case-insensitive lookup registers a lower-case key beside a
        // canonical mixed-case bank. They are two spellings of the same
        // sound, not two browser rows. Keep the canonical spelling while
        // leaving genuinely distinct banks that happen to differ by case.
        let mut visible: Vec<SoundEntry> = Vec::with_capacity(entries.len());
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for entry in entries {
            let candidates = by_name.entry(entry.name.to_ascii_lowercase()).or_default();
            let same = candidates.iter().copied().find(|&index| {
                let shown = &visible[index];
                shown.variants == entry.variants
                    && shown.origin == entry.origin
                    && shown.category == entry.category
                    && shown.location == entry.location
                    && shown.import == entry.import
            });
            if let Some(index) = same {
                let shown = &mut visible[index];
                let shown_has_case = shown.name.chars().any(char::is_uppercase);
                let entry_has_case = entry.name.chars().any(char::is_uppercase);
                if entry_has_case && !shown_has_case {
                    *shown = entry;
                }
            } else {
                candidates.push(visible.len());
                visible.push(entry);
            }
        }
        let mut entries = visible;
        // Synths first, then the banks by name: the browser groups the
        // synths under one heading at the top.
        entries.sort_by_key(|entry| {
            (
                !matches!(entry.origin, SoundOrigin::Synth | SoundOrigin::Input),
                entry.name.to_lowercase(),
            )
        });
        entries
    }

    /// Where one sound stands, and - for a name that is known but not yet
    /// fetched - the request that fetches it. Asking is what starts the
    /// download, so a score can be warmed as its names are typed. Asked as
    /// a bet: it queues behind what plays, and does not retry a failure.
    pub fn readiness(&self, name: &str, n: f64) -> SoundReadiness {
        self.readiness_at(name, n, 36.0)
    }

    /// [`Self::readiness`] for the file a note picks: in a bank keyed by
    /// note, `midi` chooses the key.
    pub fn readiness_at(&self, name: &str, n: f64, midi: f64) -> SoundReadiness {
        if rustel_voice::is_synth_only_sound(name) {
            return SoundReadiness::Ready;
        }
        match self.resolve_with_priority(name, n, midi, LoadPriority::Bet) {
            SampleResolution::Found { .. } => SoundReadiness::Ready,
            SampleResolution::Loading => SoundReadiness::Loading,
            // A font that loaded is ready, though it has no note at this
            // one: `gm_clarinet` starts at midi 48.
            SampleResolution::Failed if self.note_range(name, n).is_some() => SoundReadiness::Ready,
            SampleResolution::Failed => SoundReadiness::Failed,
            // `one` or `blue` with no sample of the name plays its synth.
            SampleResolution::Unknown if rustel_voice::is_native_synth_sound(name) => {
                SoundReadiness::Ready
            }
            SampleResolution::Unknown => SoundReadiness::Unknown,
        }
    }

    /// The keys of a bank whose files are picked by note, as MIDI numbers;
    /// `None` for any other kind of sound, or a name not known yet.
    pub fn note_keys(&self, name: &str) -> Option<Vec<f64>> {
        self.look_up(name, |named| match named {
            Named::Bank(Bank::Notes(notes)) => Some(notes.iter().map(|(key, _)| *key).collect()),
            _ => None,
        })
        .flatten()
    }

    /// The shape of the sample `s("name")` would play, and how long it
    /// lasts.
    ///
    /// `name` is spelled the way a browser spells it: `bd`, or `bd:3` for
    /// a numbered variant. `None` until the sample has been decoded once,
    /// because the shape is measured at decode - the only moment the
    /// library holds the audio. A soundfont has no one shape and answers
    /// nothing.
    pub fn sound_shape(&self, name: &str) -> Option<(Arc<[u8]>, f64)> {
        let (bank, n) = match name.rsplit_once(':') {
            Some((head, tail)) => match tail.parse::<f64>() {
                Ok(n) if !head.is_empty() => (head, n),
                _ => (name, 0.0),
            },
            None => (name, 0.0),
        };
        let url = self.look_up(bank, |named| match named {
            // A browser preview carries no `note`, so the sampler uses its
            // ordinary MIDI 36 default. This must choose the same key as the
            // voice: MIDI 60 can be another file in a note-keyed bank, whose
            // shape was never decoded by the preview we just heard.
            Named::Bank(bank) => pick_from_bank(bank, n, 36.0).map(|(url, _)| url),
            Named::Font(_) => None,
        })??;
        let shape = self
            .shared
            .shapes
            .lock()
            .expect("sample shapes")
            .by_url
            .get(&url)
            .cloned()?;
        let duration = match self
            .shared
            .by_url
            .read()
            .expect("sample url table")
            .get(&url)
        {
            Some(UrlState::Ready { duration_secs, .. }) => *duration_secs,
            _ => return None,
        };
        Some((shape, duration))
    }

    /// The picture of the video sample `s("name")` names, as thumbnails.
    ///
    /// `None` while no bank has the name, which a bank on its way can
    /// still give. [`VideoPicture::NotVideo`] for a sound with no picture:
    /// a file that is no video container, a font, or a synth. The
    /// first ask for a url starts one decode on a library thread and
    /// answers [`VideoPicture::Decoding`]; a later poll reads what it
    /// produced. The strip stays while a host holds it, so a stopped set
    /// keeps its picture. A strip only the library holds, or a refusal,
    /// gives its place to a new clip when the table is full.
    ///
    /// A bank the note picks from answers [`crate::video::VideoPicture::ByNote`]
    /// to its name. `name note:60` is the clip of the key MIDI 60 picks, the
    /// way the voice picks it. A sound name from a score has no space.
    #[cfg(feature = "video")]
    pub fn video_thumbnails(&self, name: &str) -> Option<crate::video::VideoPicture> {
        let (name, midi) = match name.rsplit_once(" note:") {
            Some((head, tail)) => match tail.parse::<f64>() {
                Ok(midi) if midi.is_finite() && !head.is_empty() => (head, Some(midi)),
                _ => (name, None),
            },
            None => (name, None),
        };
        let (bank, n) = match name.rsplit_once(':') {
            Some((head, tail)) => match tail.parse::<f64>() {
                Ok(n) if !head.is_empty() => (head, n),
                _ => (name, 0.0),
            },
            None => (name, 0.0),
        };
        let Some(url) = self.look_up(bank, |named| match named {
            Named::Bank(Bank::Notes(notes)) if midi.is_none() => Err(
                crate::video::VideoPicture::ByNote(notes.iter().map(|(key, _)| *key).collect()),
            ),
            // A browser preview carries no note, so it shows the clip of
            // the sampler's MIDI 36 default, as it sounds.
            Named::Bank(bank) => {
                Ok(pick_from_bank(bank, n, midi.unwrap_or(36.0)).map(|(url, _)| url))
            }
            Named::Font(_) => Ok(None),
        }) else {
            // The voice makes a synth's sound by itself, so no bank on its
            // way gives it a picture. `one` and `blue` may still get a bank
            // while a manifest loads.
            let settled = self.shared.manifest_pending.load(Ordering::Acquire) == 0;
            return (rustel_voice::is_synth_only_sound(bank)
                || rustel_voice::is_native_synth_sound(bank) && settled)
                .then_some(crate::video::VideoPicture::NotVideo);
        };
        let url = match url {
            Ok(url) => url,
            Err(by_note) => return Some(by_note),
        };
        let Some(url) = url.filter(|url| matches!(codec_for(url), Codec::Mp4 | Codec::Matroska))
        else {
            return Some(crate::video::VideoPicture::NotVideo);
        };
        // Read before the decode reads the ceiling, so a refusal never
        // carries a count newer than the ceiling that refused it.
        let ceiling_moves = file_limit::video_ceiling_moves();
        {
            let mut videos = self.shared.videos.lock().expect("video thumbnails");
            match videos.get(&url) {
                // A new ceiling may take a clip the old one refused.
                Some(VideoClip::Refused {
                    ceiling_moves: refused_at,
                    ..
                }) if *refused_at != ceiling_moves => {}
                Some(clip) => return Some(clip.picture()),
                None => {}
            }
            if videos.len() >= MAX_TRACKED_VIDEO_CLIPS {
                make_room_for_a_clip(&mut videos);
            }
            if videos.len() >= MAX_TRACKED_VIDEO_CLIPS {
                return Some(crate::video::VideoPicture::Failed(
                    "too many video clips in one set".to_owned(),
                ));
            }
            videos.insert(Arc::clone(&url), VideoClip::Decoding);
        }
        // The decode reads the container through the loader's own paths,
        // on a thread of its own so a poll never decodes. A weak handle,
        // like the loader workers: the library can drop mid-decode.
        let shared = Arc::downgrade(&self.shared);
        let decoding = Arc::clone(&url);
        if std::thread::Builder::new()
            .name("video-thumbnails".into())
            .spawn(move || {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let clip = match decode_video_picture(&shared, &decoding) {
                    Ok(Some(strip)) => VideoClip::Ready(Arc::new(strip)),
                    Ok(None) => VideoClip::NotVideo,
                    Err(message) => VideoClip::Refused {
                        message,
                        ceiling_moves,
                    },
                };
                let mut videos = shared.videos.lock().expect("video thumbnails");
                // A decode the library cancelled is not the clip's answer.
                if shared.publication.cancellation().load(Ordering::Acquire) {
                    videos.remove(&decoding);
                } else {
                    videos.insert(decoding, clip);
                }
            })
            .is_err()
        {
            // A thread that never started must not leave the url claimed
            // as decoding, or the clip is stuck and the slot is spent.
            self.shared
                .videos
                .lock()
                .expect("video thumbnails")
                .remove(&url);
            return None;
        }
        Some(crate::video::VideoPicture::Decoding)
    }

    /// How many sample maps have come in, a score's or a Settings pack's. It
    /// moves when a map arrives, also one that came in before and was
    /// fetched again.
    pub fn maps_in(&self) -> u64 {
        self.shared.maps_in.load(Ordering::Acquire)
    }

    /// Whether a `samples(...)` the score wrote - its string argument, as
    /// written - has been registered and published. A string argument
    /// reaches the library as the JSON text it stringifies to, so both
    /// spellings are tried.
    pub fn knows_samples_source(&self, spec: &str) -> bool {
        let tables = self
            .shared
            .source_tables
            .lock()
            .expect("samples source tables");
        let sources = &tables.sources;
        sources.contains(spec)
            || serde_json::to_string(spec).is_ok_and(|quoted| sources.contains(&quoted))
    }

    /// Whether a registered `samples(spec)` import (or a Settings pack with
    /// the exact same spec) brought sound `name` (matched case-insensitively).
    pub fn import_brought_sound(&self, spec: &str, name: &str) -> bool {
        {
            let tables = self
                .shared
                .source_tables
                .lock()
                .expect("samples source tables");
            let list = tables.brought.get(spec).or_else(|| {
                serde_json::to_string(spec)
                    .ok()
                    .and_then(|quoted| tables.brought.get(&quoted))
            });
            if let Some(names) = list
                && names.iter().any(|entry| entry.eq_ignore_ascii_case(name))
            {
                return true;
            }
        }
        // Also check Settings global packs when the score explicitly writes
        // the same remote spec as a configured Settings pack.
        let source_of = self.shared.global_source_of.read().expect("global sources");
        source_of
            .iter()
            .any(|(key, src)| key.eq_ignore_ascii_case(name) && src.as_ref() == spec)
    }

    /// Source status for the Studio catalogue worker's next snapshot.
    pub fn browser_source_states(&self) -> HashMap<String, SourceState> {
        self.shared
            .source_tables
            .lock()
            .expect("samples source tables")
            .states
            .iter()
            .map(|(map, standing)| (map.clone(), standing.state.clone()))
            .collect()
    }

    /// Where a `samples("…")` the score wrote stands - its string argument,
    /// as written - or None for one nobody has asked the library for.
    pub fn samples_source_state(&self, spec: &str) -> Option<SourceState> {
        let tables = self
            .shared
            .source_tables
            .lock()
            .expect("samples source tables");
        let states = &tables.states;
        states
            .get(spec)
            .or_else(|| {
                serde_json::to_string(spec)
                    .ok()
                    .and_then(|quoted| states.get(&quoted))
            })
            .map(|standing| standing.state.clone())
    }

    /// Whether a `samples("…")` whose map failed may be asked for again:
    /// the failure has rested, and the loader has nothing else in hand, so
    /// a retry never waits in line behind another. An ask rests
    /// [`FAILED_RETRY_AFTER`]; a `background` one also waits out a rest that
    /// doubles with each failure in a row, up to [`FAILED_RETRY_LONGEST`].
    pub fn samples_source_rested(&self, spec: &str, background: bool) -> bool {
        let Ok(map) = serde_json::to_string(spec) else {
            return false;
        };
        self.manifests_pending() == 0
            && self
                .shared
                .source_tables
                .lock()
                .expect("samples source tables")
                .states
                .get(&map)
                .is_some_and(|standing| {
                    let rest = if background {
                        standing.rest()
                    } else {
                        FAILED_RETRY_AFTER
                    };
                    standing.failed() && standing.since.elapsed() >= rest
                })
    }

    /// Mark `map` as on its way. A failure keeps its reason until the job's
    /// verdict replaces it, so asking again does not lift the refusal the
    /// failure explains.
    pub(super) fn mark_source_loading(&self, map: &str) {
        let mut tables = self
            .shared
            .source_tables
            .lock()
            .expect("samples source tables");
        if !tables.states.get(map).is_some_and(Standing::failed) {
            tables.note(map, SourceState::Loading);
        }
    }

    /// Ask for a `samples("…")` a score names before the score is
    /// evaluated, as the checker sees it: its map is fetched under the same
    /// grant an evaluation would use, so its banks are in the browser to
    /// look at, and its names judged, while the score is still being
    /// typed. A spec nobody has asked for is asked, and one whose failure
    /// has rested is asked again ([`Self::samples_source_rested`]); one on
    /// its way or in is left as it stands. A refusal is recorded as the
    /// spec's failure, so a checker can show it.
    pub fn look_up_samples_source(
        &self,
        spec: &str,
        access: &ScoreSampleAccess,
    ) -> Result<(), String> {
        let map = serde_json::to_string(spec).map_err(|error| error.to_string())?;
        let failures = || {
            self.shared
                .source_tables
                .lock()
                .expect("samples source tables")
                .states
                .get(&map)
                .map(|standing| standing.failures)
        };
        let asked = failures();
        if asked.is_some() && !self.samples_source_rested(spec, false) {
            return Ok(());
        }
        self.register_batch_async_into_with_intent(
            BankLayer::Score,
            vec![(map.clone(), None)],
            &[],
            ManifestAccess::Score(access.clone()),
            PrefetchIntent::Explicit,
        )
        .map(|_| ())
        .inspect_err(|error| {
            // A job the line refused has already counted as the map's
            // failure; an ask turned away before that counts here.
            if failures() == asked {
                self.shared
                    .note_source_standing(&map, SourceState::Failed(error.clone()));
            }
        })
    }

    /// What the manifest worker notes for a score's `samples("…")` once its
    /// map is in - the argument as JSON.stringify writes it - for tests
    /// that cannot fetch.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn note_samples_source_for_tests(&self, spec: &str) {
        let map = serde_json::to_string(spec).expect("a string");
        self.shared.note_source_standing(&map, SourceState::Ready);
    }

    /// Record which sound names a `samples(spec)` import brought, for offline
    /// tests that register banks via `register_trusted_custom`.
    #[cfg(test)]
    pub(crate) fn note_samples_source_brought_for_tests(&self, spec: &str, names: &[&str]) {
        self.note_samples_source_for_tests(spec);
        let boxed: Box<[Arc<str>]> = names.iter().map(|&n| Arc::<str>::from(n)).collect();
        {
            let mut tables = self
                .shared
                .source_tables
                .lock()
                .expect("samples source tables");
            if let Ok(quoted) = serde_json::to_string(spec) {
                tables.brought.insert(quoted, boxed.clone());
            }
            tables.brought.insert(spec.to_owned(), boxed);
        }
        let mut owners = self.shared.bank_owners.write().expect("bank owners");
        for &name in names {
            owners.insert(name.to_owned(), BankOwner::Import(Arc::from(spec)));
        }
    }

    /// Where a `samples("…")` stands, for tests that cannot fetch.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn note_samples_source_state_for_tests(&self, spec: &str, state: SourceState) {
        let map = serde_json::to_string(spec).expect("a string");
        if state == SourceState::Ready {
            self.note_samples_source_for_tests(spec);
        } else {
            self.shared.note_source_standing(&map, state);
        }
    }

    /// Age a `samples("…")`'s standing by [`FAILED_RETRY_AFTER`], as if
    /// that long had passed.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn rest_samples_source_for_tests(&self, spec: &str) {
        let map = serde_json::to_string(spec).expect("a string");
        if let Some(standing) = self
            .shared
            .source_tables
            .lock()
            .expect("samples source tables")
            .states
            .get_mut(&map)
        {
            standing.since -= FAILED_RETRY_AFTER;
        }
    }

    /// Whether any bank has been registered yet. A library with none knows
    /// too little to say a sound does not exist.
    pub fn has_banks(&self) -> bool {
        !self.banks.read().expect("default banks").is_empty()
            || !self.custom.read().expect("custom banks").is_empty()
            || !self.global.read().expect("global banks").is_empty()
    }

    /// The packs the studio ships with, in the order the pin file lists
    /// them: each pinned manifest that brings files, the inline banks, and
    /// the General MIDI soundfonts last.
    ///
    /// A pin that only maps aliases onto another pack's banks brings no
    /// files of its own, so it is not a row: there would be nothing to
    /// count and nothing to cache under it.
    pub fn default_sources() -> &'static [DefaultSource] {
        static SOURCES: std::sync::OnceLock<Vec<DefaultSource>> = std::sync::OnceLock::new();
        SOURCES.get_or_init(|| default_sources_from(PINNED_BANKS, PINNED_GM_FONTS))
    }

    /// What a shipped pack holds right now: how many sounds this library
    /// knows under it, and how many distinct files they name. Zero of
    /// both until its manifest has landed.
    pub fn default_source_holds(&self, source: &DefaultSource) -> (usize, usize) {
        let (sounds, files) = self.default_source_files(source);
        (sounds, files.len())
    }

    /// Fetch every file of one shipped pack onto disk, skipping what is
    /// there already. `Enter` on its row, and one pass of `c` for the
    /// whole library: what the row then counts down is
    /// [`Self::pending_cache_under`] its base.
    pub fn cache_default_source(&self, source: &DefaultSource) -> CacheRequest {
        if self.is_font_source(source) {
            let fonts = self.default_font_files();
            let queued = fonts
                .iter()
                .filter(|font| queue_font_cache(&self.shared, font))
                .count();
            return CacheRequest {
                sounds: self.gm.len(),
                files: fonts.len(),
                queued,
            };
        }
        let (sounds, files) = self.default_source_files(source);
        let queued = files
            .iter()
            .filter(|url| ensure_cached_shared(&self.shared, url))
            .count();
        CacheRequest {
            sounds,
            files: files.len(),
            queued,
        }
    }

    /// Disk-cache fetches still in the line, or in a loader's hand, for
    /// files under `base`: the number a pack's row counts down while the
    /// library is being cached. A fetch counts until its outcome is
    /// recorded.
    pub fn pending_cache_under(&self, base: &str) -> usize {
        let prefix = source_prefix(base);
        self.shared
            .jobs
            .disk_claims(|url| url.starts_with(&*prefix))
    }

    /// How much of a shipped pack is already on disk: files held, files
    /// named, and the bytes those held files take in the host cache.
    pub fn default_source_cached(&self, source: &DefaultSource) -> (usize, usize, u64) {
        if self.is_font_source(source) {
            let fonts = self.default_font_files();
            let total = fonts.len();
            let mut held = 0usize;
            let mut bytes = 0u64;
            for font in fonts {
                let url = font_file_url(&self.shared.font_base, &font);
                if let Some(len) = cache_entry_bytes(&self.shared.host_cache, &url) {
                    held += 1;
                    bytes = bytes.saturating_add(len);
                }
            }
            return (held, total, bytes);
        }
        let (_, files) = self.default_source_files(source);
        let total = files.len();
        let mut held = 0usize;
        let mut bytes = 0u64;
        for url in files {
            if let Some(len) = cache_entry_bytes(&self.shared.host_cache, &url) {
                held += 1;
                bytes = bytes.saturating_add(len);
            }
        }
        (held, total, bytes)
    }

    /// Whether a file in a loader's hand belongs to the pack at `base`.
    pub fn loading_under(&self, base: &str) -> Option<String> {
        let prefix = source_prefix(base);
        self.shared
            .jobs
            .in_hand(|url| url.starts_with(&*prefix))
            .map(|url| file_name_of_url(&url))
    }

    fn is_font_source(&self, source: &DefaultSource) -> bool {
        !self.shared.font_base.is_empty()
            && source_prefix(&source.base) == source_prefix(&self.shared.font_base)
    }

    /// The sounds under a shipped pack and the distinct files they name.
    /// Distinct, because the case-insensitive and alias copies of a bank
    /// point at the same files, and a count that took each copy as its own
    /// download would have a bar reach the end at half way.
    pub fn default_source_files(&self, source: &DefaultSource) -> (usize, HashSet<Arc<str>>) {
        if self.is_font_source(source) {
            let files = self
                .default_font_files()
                .into_iter()
                .map(|font| Arc::from(font_file_url(&self.shared.font_base, &font)))
                .collect();
            return (self.gm.len(), files);
        }
        let prefix = source_prefix(&source.base);
        let mut files = HashSet::new();
        let mut sounds = 0;
        // Snapshot only this pack so catalogue and manifest work can keep
        // using the table while its files are collected. Matching lowercase
        // copies share the first URL and therefore stay in the same snapshot.
        let banks: Vec<_> = self
            .banks
            .read()
            .expect("default banks")
            .iter()
            .filter_map(|(name, bank)| {
                let first = match bank {
                    Bank::Array(urls) => urls.first(),
                    Bank::Notes(notes) => notes.iter().find_map(|(_, urls)| urls.first()),
                };
                first
                    .is_some_and(|url| url.starts_with(&*prefix))
                    .then(|| (name.clone(), bank.clone()))
            })
            .collect();
        let mut lookup_copies: HashMap<String, HashSet<Vec<&Arc<str>>>> = HashMap::new();
        for (name, bank) in &banks {
            let lowercase = name.to_lowercase();
            if lowercase != *name {
                lookup_copies
                    .entry(lowercase)
                    .or_default()
                    .insert(bank_file_urls(bank));
            }
        }
        for (name, bank) in banks.iter() {
            let urls = bank_file_urls(bank);
            let lowercase_lookup_copy = lookup_copies.get(name).is_some_and(|copies| {
                !name.chars().any(char::is_uppercase) && copies.contains(&urls)
            });
            if !lowercase_lookup_copy {
                sounds += 1;
            }
            files.extend(urls.into_iter().cloned());
        }
        if sounds == 0
            && let Some((pinned_sounds, pinned_files)) = pinned_inline_files(source)
        {
            return (pinned_sounds, pinned_files);
        }
        (sounds, files)
    }

    /// What a user import holds right now: sounds this library knows under
    /// it, and how many distinct files they name. Zero of both until its
    /// list has landed.
    pub fn import_source_holds(&self, spec: &str) -> (usize, usize) {
        let (sounds, files) = self.import_source_files(spec);
        (sounds, files.len())
    }

    /// Fetch every remote file of one user import onto disk, skipping what
    /// is there already. Local folders queue nothing: they are the cache.
    pub fn cache_import_source(&self, spec: &str) -> CacheRequest {
        if source_is_local(spec) {
            let (sounds, files) = self.import_source_files(spec);
            return CacheRequest {
                sounds,
                files: files.len(),
                queued: 0,
            };
        }
        let (sounds, files) = self.import_source_files(spec);
        let queued = files
            .iter()
            .filter(|url| ensure_cached_shared(&self.shared, url))
            .count();
        CacheRequest {
            sounds,
            files: files.len(),
            queued,
        }
    }

    /// How much of a user import is already on disk: files held, files
    /// named, and the bytes those held files take in the host cache.
    /// Local folders report every file as held, sized from the folder.
    pub fn import_source_cached(&self, spec: &str) -> (usize, usize, u64) {
        let (_, files) = self.import_source_files(spec);
        let total = files.len();
        let mut held = 0usize;
        let mut bytes = 0u64;
        for url in files {
            if let Some(len) = cache_entry_bytes(&self.shared.host_cache, &url) {
                held += 1;
                bytes = bytes.saturating_add(len);
            }
        }
        (held, total, bytes)
    }

    /// Disk-cache fetches still in the line, or in a loader's hand, for
    /// this exact set of files. User packs do not share a CDN prefix the
    /// way shipped packs do, so the row counts the URLs it named rather
    /// than a base string.
    pub fn pending_cache_of(&self, files: &HashSet<Arc<str>>) -> usize {
        self.shared.jobs.disk_claims(|url| files.contains(url))
    }

    /// Disk-cache fetches still in the line for a user import, counted
    /// from the files that pack currently names.
    pub fn pending_cache_for_import(&self, spec: &str) -> usize {
        let (_, files) = self.import_source_files(spec);
        self.pending_cache_of(&files)
    }

    /// Whether a file in a loader's hand belongs to this set of URLs.
    pub fn loading_among(&self, files: &HashSet<Arc<str>>) -> Option<String> {
        self.shared
            .jobs
            .in_hand(|url| files.contains(url))
            .map(|url| file_name_of_url(&url))
    }

    /// The file in hand for a user import, when the loader has one.
    pub fn loading_for_import(&self, spec: &str) -> Option<String> {
        let (_, files) = self.import_source_files(spec);
        self.loading_among(&files)
    }

    /// True when `name` is a bank a score or Settings import brought -
    /// not a shipped default, a font, or a synth. Fetch imports caches
    /// these when the score names them; `c` on a pack caches the rest.
    pub fn is_imported_sound(&self, name: &str) -> bool {
        self.custom.read().expect("custom banks").contains_key(name)
            || self.global.read().expect("global banks").contains_key(name)
    }

    /// The sounds under a user import and the distinct files they name.
    pub fn import_source_files(&self, spec: &str) -> (usize, HashSet<Arc<str>>) {
        let spec = spec.trim();
        let banks: Vec<Bank> = {
            let rows = self.shared.global_rows.lock().expect("global source rows");
            let Some(slot) = rows.slots.iter().find(|slot| slot.spec == spec) else {
                return (0, HashSet::new());
            };
            slot.banks.values().cloned().collect()
        };
        let mut files = HashSet::new();
        let mut sounds = 0;
        for bank in &banks {
            let urls = bank_file_urls(bank);
            if urls.is_empty() {
                continue;
            }
            sounds += 1;
            files.extend(urls.into_iter().cloned());
        }
        (sounds, files)
    }

    /// Every soundfont file the General MIDI names reach, once each: the
    /// fonts share files across instruments.
    fn default_font_files(&self) -> HashSet<Arc<str>> {
        self.gm.values().flatten().cloned().collect()
    }

    /// Size in bytes of `url` on local disk, checking local paths, the host
    /// sample cache, and the score-selected cache namespace.
    fn cached_bytes_for_url(&self, url: &str) -> Option<u64> {
        if let Some(path) = url.strip_prefix("file://") {
            if let Ok(meta) = std::fs::metadata(path)
                && meta.is_file()
            {
                return Some(meta.len());
            }
            if let Ok(parsed) = Url::parse(url)
                && let Ok(file_path) = parsed.to_file_path()
                && let Ok(meta) = std::fs::metadata(&file_path)
                && meta.is_file()
            {
                return Some(meta.len());
            }
            return None;
        }
        if let Some(bytes) = cache_entry_bytes(&self.shared.host_cache, url) {
            return Some(bytes);
        }
        let score_path = self.shared.score_cache.path(url, ScoreCacheKind::Audio);
        let file = open_regular_cache_entry(&score_path).ok().flatten()?;
        let len = file.metadata().ok()?.len();
        (len > 0).then_some(len)
    }

    /// Machine-readable catalogue of sample packs, sounds, variant counts,
    /// source/import metadata, and disk cache state.
    ///
    /// Pass `Some(packs)` to restrict shipped default packs (including `Some(&[])`
    /// to inspect only custom/imported sources); pass `None` to include every
    /// shipped pack in [`Self::default_sources`].
    pub fn detailed_catalogue(&self, default_packs: Option<&[DefaultSource]>) -> SampleCatalogue {
        let mut url_bytes: HashMap<Arc<str>, Option<u64>> = HashMap::new();
        let mut cached_len = |url: &Arc<str>| -> Option<u64> {
            if let Some(&cached) = url_bytes.get(url) {
                return cached;
            }
            let len = self.cached_bytes_for_url(url);
            url_bytes.insert(Arc::clone(url), len);
            len
        };

        let mut complete = true;
        let mut warnings = Vec::new();
        let mut packs = Vec::new();
        let mut sounds = Vec::new();

        // 1. Imported / score-registered sources (`self.custom`).
        {
            struct GroupedBank {
                name: String,
                bank: Bank,
                origin: SoundOrigin,
                category: SoundCategory,
                import_spec: Option<String>,
            }
            let custom = self.custom.read().expect("custom banks");
            let owners = self.shared.bank_owners.read().expect("bank owners");
            // Group custom banks by their import label so each external source
            // produces one pack summary and a sorted sound list.
            let mut grouped: BTreeMap<String, Vec<GroupedBank>> = BTreeMap::new();
            for (name, bank) in custom.iter() {
                let (pack_name, origin, category, import_spec) = match owners.get(name) {
                    Some(BankOwner::Import(spec)) => (
                        spec.to_string(),
                        SoundOrigin::Score,
                        SoundCategory::Score,
                        Some(spec.to_string()),
                    ),
                    Some(BankOwner::Set { .. }) => {
                        ("set".to_owned(), SoundOrigin::Set, SoundCategory::Set, None)
                    }
                    None => (
                        "custom".to_owned(),
                        SoundOrigin::Score,
                        SoundCategory::Score,
                        None,
                    ),
                };
                grouped.entry(pack_name).or_default().push(GroupedBank {
                    name: name.clone(),
                    bank: bank.clone(),
                    origin,
                    category,
                    import_spec,
                });
            }
            drop(owners);
            drop(custom);

            for (pack_name, mut entries) in grouped {
                entries.sort_by(|a, b| cmp_ascii_case_insensitive(&a.name, &b.name));
                let first_category = entries[0].category;
                let import_spec = entries[0].import_spec.clone();
                let source = import_spec.clone().unwrap_or_else(|| pack_name.clone());
                let shortcut = source_shortcut(&source);
                let import = import_spec.as_deref().map(samples_import_hint);
                let mut pack_urls: HashSet<Arc<str>> = HashSet::new();
                let mut sound_count = 0usize;

                for entry in entries {
                    let GroupedBank {
                        name,
                        bank,
                        origin,
                        category,
                        ..
                    } = entry;
                    let variants = match &bank {
                        Bank::Array(urls) => urls.len(),
                        Bank::Notes(notes) => {
                            notes.iter().map(|(_, urls)| urls.len()).max().unwrap_or(1)
                        }
                    };
                    let pitched = matches!(bank, Bank::Notes(_));
                    let distinct_urls: HashSet<Arc<str>> =
                        bank_file_urls(&bank).into_iter().cloned().collect();
                    let files = distinct_urls.len();
                    let mut cached_files = 0usize;
                    let mut cached_bytes = 0u64;
                    for url in &distinct_urls {
                        if let Some(len) = cached_len(url) {
                            cached_files += 1;
                            cached_bytes = cached_bytes.saturating_add(len);
                        }
                    }
                    pack_urls.extend(distinct_urls);
                    sound_count += 1;
                    sounds.push(SampleCatalogueSound {
                        pack: pack_name.clone(),
                        sound: name,
                        variants,
                        files,
                        pitched,
                        category,
                        origin,
                        source: source.clone(),
                        shortcut: shortcut.clone(),
                        import: import.clone(),
                        cached_files,
                        cached_bytes,
                        cache_state: CacheState::from_counts(cached_files, files),
                        variant_names: local_variant_names(&bank),
                    });
                }

                let total_files = pack_urls.len();
                let mut pack_cached_files = 0usize;
                let mut pack_cached_bytes = 0u64;
                for url in &pack_urls {
                    if let Some(len) = cached_len(url) {
                        pack_cached_files += 1;
                        pack_cached_bytes = pack_cached_bytes.saturating_add(len);
                    }
                }
                packs.push(SampleCataloguePack {
                    pack: pack_name,
                    category: first_category,
                    source,
                    shortcut,
                    import,
                    built_in: false,
                    sounds: sound_count,
                    files: total_files,
                    cached_files: pack_cached_files,
                    cached_bytes: pack_cached_bytes,
                    cache_state: CacheState::from_counts(pack_cached_files, total_files),
                    manifest_state: ManifestState::Ready,
                    manifest_error: None,
                });
            }
        }

        // 2. Shipped default packs (pinned manifests, inline Dirt-Samples, GM fonts).
        let shipped = match default_packs {
            Some(packs) => packs,
            None => Self::default_sources(),
        };
        if !shipped.is_empty() {
            let manifest_states: HashMap<String, DefaultManifestEntry> = self
                .shared
                .default_manifest_states
                .lock()
                .expect("default manifest states")
                .clone();
            // Snapshot default banks once so we never hold the RwLock during disk stat calls.
            let default_banks: Vec<(String, Bank)> = self
                .banks
                .read()
                .expect("default banks")
                .iter()
                .map(|(name, bank)| (name.clone(), bank.clone()))
                .collect();

            // Match each default bank to the shipped pack with the longest matching base prefix.
            let mut prefixes: Vec<(usize, String)> = shipped
                .iter()
                .enumerate()
                .filter(|(_, pack)| !self.is_font_source(pack))
                .map(|(index, pack)| (index, source_prefix(&pack.base).into_owned()))
                .collect();
            prefixes.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

            let mut banks_by_pack: Vec<Vec<(String, Bank)>> = vec![Vec::new(); shipped.len()];
            for (name, bank) in default_banks {
                let first_url = match &bank {
                    Bank::Array(urls) => urls.first(),
                    Bank::Notes(notes) => notes.iter().find_map(|(_, urls)| urls.first()),
                };
                if let Some(first_url) = first_url
                    && let Some(&(pack_index, _)) = prefixes
                        .iter()
                        .find(|(_, prefix)| first_url.starts_with(prefix.as_str()))
                {
                    banks_by_pack[pack_index].push((name, bank));
                }
            }

            for (pack_index, pack) in shipped.iter().enumerate() {
                let shortcut = source_shortcut(&pack.url);
                if self.is_font_source(pack) {
                    let mut gm_entries: Vec<(&String, &Vec<Arc<str>>)> = self.gm.iter().collect();
                    gm_entries.sort_by(|a, b| cmp_ascii_case_insensitive(a.0, b.0));
                    let mut pack_urls: HashSet<Arc<str>> = HashSet::new();
                    for (name, fonts) in &gm_entries {
                        let distinct_urls: HashSet<Arc<str>> = fonts
                            .iter()
                            .map(|font| Arc::from(font_file_url(&self.shared.font_base, font)))
                            .collect();
                        let files = distinct_urls.len();
                        let mut cached_files = 0usize;
                        let mut cached_bytes = 0u64;
                        for url in &distinct_urls {
                            if let Some(len) = cached_len(url) {
                                cached_files += 1;
                                cached_bytes = cached_bytes.saturating_add(len);
                            }
                        }
                        pack_urls.extend(distinct_urls);
                        sounds.push(SampleCatalogueSound {
                            pack: pack.name.clone(),
                            sound: (*name).clone(),
                            variants: fonts.len(),
                            files,
                            pitched: true,
                            category: SoundCategory::Font,
                            origin: SoundOrigin::Font,
                            source: pack.url.clone(),
                            shortcut: shortcut.clone(),
                            import: None,
                            cached_files,
                            cached_bytes,
                            cache_state: CacheState::from_counts(cached_files, files),
                            variant_names: Vec::new(),
                        });
                    }
                    let total_files = pack_urls.len();
                    let mut pack_cached_files = 0usize;
                    let mut pack_cached_bytes = 0u64;
                    for url in &pack_urls {
                        if let Some(len) = cached_len(url) {
                            pack_cached_files += 1;
                            pack_cached_bytes = pack_cached_bytes.saturating_add(len);
                        }
                    }
                    packs.push(SampleCataloguePack {
                        pack: pack.name.clone(),
                        category: pack.category,
                        source: pack.url.clone(),
                        shortcut,
                        import: None,
                        built_in: true,
                        sounds: gm_entries.len(),
                        files: total_files,
                        cached_files: pack_cached_files,
                        cached_bytes: pack_cached_bytes,
                        cache_state: CacheState::from_counts(pack_cached_files, total_files),
                        manifest_state: ManifestState::Ready,
                        manifest_error: None,
                    });
                    continue;
                }

                let pack_banks = &banks_by_pack[pack_index];
                // Mirror `default_source_files`: omit lowercase lookup copies
                // whose ordered URL list matches a canonical mixed-case bank.
                let mut lookup_copies: HashMap<String, HashSet<Vec<&Arc<str>>>> = HashMap::new();
                for (name, bank) in pack_banks {
                    let lowercase = name.to_lowercase();
                    if lowercase != *name {
                        lookup_copies
                            .entry(lowercase)
                            .or_default()
                            .insert(bank_file_urls(bank));
                    }
                }
                let mut visible: Vec<&(String, Bank)> = pack_banks
                    .iter()
                    .filter(|(name, bank)| {
                        !lookup_copies.get(name).is_some_and(|copies| {
                            !name.chars().any(char::is_uppercase)
                                && copies.contains(&bank_file_urls(bank))
                        })
                    })
                    .collect();
                visible.sort_by(|a, b| cmp_ascii_case_insensitive(&a.0, &b.0));

                let mut pack_urls: HashSet<Arc<str>> = HashSet::new();
                for (name, bank) in &visible {
                    let variants = match bank {
                        Bank::Array(urls) => urls.len(),
                        Bank::Notes(notes) => {
                            notes.iter().map(|(_, urls)| urls.len()).max().unwrap_or(1)
                        }
                    };
                    let pitched = matches!(bank, Bank::Notes(_));
                    let distinct_urls: HashSet<Arc<str>> =
                        bank_file_urls(bank).into_iter().cloned().collect();
                    let files = distinct_urls.len();
                    let mut cached_files = 0usize;
                    let mut cached_bytes = 0u64;
                    for url in &distinct_urls {
                        if let Some(len) = cached_len(url) {
                            cached_files += 1;
                            cached_bytes = cached_bytes.saturating_add(len);
                        }
                    }
                    pack_urls.extend(distinct_urls);
                    sounds.push(SampleCatalogueSound {
                        pack: pack.name.clone(),
                        sound: name.clone(),
                        variants,
                        files,
                        pitched,
                        category: pack.category,
                        origin: SoundOrigin::Default,
                        source: pack.url.clone(),
                        shortcut: shortcut.clone(),
                        import: None,
                        cached_files,
                        cached_bytes,
                        cache_state: CacheState::from_counts(cached_files, files),
                        variant_names: local_variant_names(bank),
                    });
                }

                let total_files = pack_urls.len();
                let mut pack_cached_files = 0usize;
                let mut pack_cached_bytes = 0u64;
                for url in &pack_urls {
                    if let Some(len) = cached_len(url) {
                        pack_cached_files += 1;
                        pack_cached_bytes = pack_cached_bytes.saturating_add(len);
                    }
                }
                let (manifest_state, manifest_error) = match manifest_states.get(&pack.url) {
                    None
                    | Some(DefaultManifestEntry {
                        state: SourceState::Ready,
                        ..
                    }) => (ManifestState::Ready, None),
                    Some(DefaultManifestEntry {
                        state: SourceState::Loading,
                        ..
                    }) => {
                        complete = false;
                        warnings.push(format!("{}: manifest is still loading", pack.name));
                        (ManifestState::Loading, None)
                    }
                    Some(DefaultManifestEntry {
                        state: SourceState::Failed(error),
                        ..
                    }) => {
                        complete = false;
                        warnings.push(format!("{}: manifest failed to load: {error}", pack.name));
                        (ManifestState::Failed, Some(error.clone()))
                    }
                };
                packs.push(SampleCataloguePack {
                    pack: pack.name.clone(),
                    category: pack.category,
                    source: pack.url.clone(),
                    shortcut,
                    import: None,
                    built_in: true,
                    sounds: visible.len(),
                    files: total_files,
                    cached_files: pack_cached_files,
                    cached_bytes: pack_cached_bytes,
                    cache_state: CacheState::from_counts(pack_cached_files, total_files),
                    manifest_state,
                    manifest_error,
                });
            }

            let mut alias_entries: Vec<&DefaultManifestEntry> = manifest_states
                .values()
                .filter(|entry| {
                    entry.alias_only
                        && (default_packs.is_none()
                            || shipped
                                .iter()
                                .any(|pack| entry.name.starts_with(&pack.name)))
                })
                .collect();
            alias_entries.sort_by(|a, b| a.name.cmp(&b.name));
            for entry in alias_entries {
                match &entry.state {
                    SourceState::Ready => {}
                    SourceState::Loading => {
                        complete = false;
                        warnings.push(format!("{}: alias manifest is still loading", entry.name));
                    }
                    SourceState::Failed(error) => {
                        complete = false;
                        warnings.push(format!(
                            "{}: alias manifest failed to load: {error}",
                            entry.name
                        ));
                    }
                }
            }
        }

        SampleCatalogue {
            complete,
            warnings,
            packs,
            sounds,
        }
    }
}

/// The grants and banks of a score registration under the policy the last
/// [`SampleLibrary::withdraw_sources`] took. A registration that was on its
/// way when a source was turned off loses what that source allowed, as the
/// registrations before it did. A file `held` already grants keeps that
/// grant: the withdrawal judged it, and kept the files of the player's own
/// banks. The caller holds the write lock of `held`, the grants, so no
/// withdrawal runs between this and the publication.
/// Whether `why` is a policy refusal that a new grant may resolve immediately.
fn is_policy_refusal(why: &str) -> bool {
    why.contains("is not an allowed sample source")
        || why.contains("requires a host-selected local sample root")
        || why.contains("without a host grant")
}

/// Whether `map` (JSON-encoded score spec) names a `local:` sample source.
fn is_local_map(map: &str) -> bool {
    serde_json::from_str::<String>(map).is_ok_and(|spec| {
        matches!(
            read_source(&spec, GITHUB_SAMPLE_MANIFEST),
            SampleSource::LocalFolder(_)
        )
    })
}

/// Whether `access` refuses the source a score's `samples("…")` map names,
/// expanding shorthands (`github:`, `bubo:`, `shabda:`, `local:`) and GitHub
/// repository pages the same way `preapprove_effect` and manifest fetches do.
fn map_refused(access: &ScoreSampleAccess, map: &str) -> bool {
    let Ok(spec) = serde_json::from_str::<String>(map) else {
        return false;
    };
    match read_source(&spec, GITHUB_SAMPLE_MANIFEST) {
        SampleSource::LocalFolder(_) => !access.has_local_root(),
        SampleSource::Url(url) => matches!(access.source_for(&url), Ok(None)),
    }
}

/// Judge a publication by the policy in force. True when it held banks back.
pub(super) fn under_current_policy(
    shared: &Shared,
    held: &HashMap<Arc<str>, ScoreFetchAccess>,
    sources: &mut [(Arc<str>, ScoreFetchAccess)],
    staged: &mut Vec<(String, Bank)>,
) -> bool {
    let policy = shared.score_policy.lock().expect("score policy").clone();
    let Some(policy) = policy else {
        return false;
    };
    for (url, grant) in sources.iter_mut() {
        *grant = match held.get(url) {
            Some(judged) => judged.clone(),
            None => policy.regrant(url, grant),
        };
    }
    let withdrawn: HashSet<&str> = sources
        .iter()
        .filter(|(_, grant)| *grant == ScoreFetchAccess::Withdrawn)
        .map(|(url, _)| url.as_ref())
        .collect();
    if withdrawn.is_empty() {
        return false;
    }
    staged.retain(|(_, bank)| {
        !bank_file_urls(bank)
            .into_iter()
            .any(|url| withdrawn.contains(url.as_ref()))
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The step a test runs on this thread once an adoption has planned
        /// its rows and before it puts them down.
        static WHEN_PLANNED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Run the step a test set for this moment of an adoption, once.
    pub(super) fn adoption_planned() {
        if let Some(step) = WHEN_PLANNED.with(|slot| slot.borrow_mut().take()) {
            step();
        }
    }

    /// A folder turned off while its walk waits in line plays nothing of
    /// that walk, also when the walk lands while the next adoption plans
    /// its rows.
    #[test]
    fn a_walk_that_lands_while_the_next_adoption_plans_brings_nothing() {
        let root = tempfile::tempdir().expect("folder");
        std::fs::create_dir(root.path().join("kick")).expect("kick folder");
        std::fs::write(root.path().join("kick/0.wav"), b"kick").expect("a file");
        let spec = root.path().display().to_string();
        let library = Arc::new(SampleLibrary::empty_without_loading());
        // The rows are staged straight on: an adoption would queue a real
        // walk, and the worker could land it before the step below.
        let first = {
            let mut rows = library
                .shared
                .global_rows
                .lock()
                .expect("global source rows");
            let first = rows.begin();
            assert!(rows.install(
                first,
                vec![GlobalSlot {
                    row: 0,
                    spec: spec.clone(),
                    kind: GlobalKind::Folder,
                    banks: HashMap::new(),
                    stage: RowStage::WalkQueued,
                }],
            ));
            first
        };
        let (heard, played) = std::sync::mpsc::channel();
        let during = Arc::clone(&library);
        let specs = vec![spec.clone()];
        WHEN_PLANNED.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let budget = sample_fetch::FetchBudget::for_one_fetch();
                during
                    .run_folders_work_for_test(&specs, first, &budget)
                    .expect("the walk of the first adoption");
                let _ = heard.send(during.knows("kick"));
            }));
        });

        let reports = library.adopt_global_sources(&[GlobalSource {
            spec,
            enabled: false,
        }]);
        assert_eq!(
            played.try_recv(),
            Ok(false),
            "the folder turned off played while the next rows were planned"
        );
        assert_eq!(reports[0].state, GlobalSourceState::Off);
        assert!(!library.knows("kick"));
    }

    #[test]
    fn two_spellings_of_one_remote_map_stay_one_source() {
        let source = |spec: &str, enabled| GlobalSource {
            spec: spec.to_owned(),
            enabled,
        };
        let sources = [
            source("https://github.com/me/kit", false),
            source("github:me/kit", true),
            source("https://github.com/me/kit/", true),
            source("github:me/other", true),
        ];
        let (kept, ownership) = deduplicated_global_sources_with_owners(&sources);
        let specs: Vec<&str> = kept.iter().map(|source| source.spec.as_str()).collect();
        assert_eq!(specs, ["github:me/kit", "github:me/other"]);
        assert_eq!(
            ownership,
            [
                (
                    "https://github.com/me/kit".to_owned(),
                    "github:me/kit".to_owned()
                ),
                (
                    "https://github.com/me/kit/".to_owned(),
                    "github:me/kit".to_owned()
                ),
            ]
        );
        // With no enabled row of the map, every row of it stays.
        let off = [
            source("github:me/kit", false),
            source("https://github.com/me/kit", false),
        ];
        assert_eq!(deduplicated_global_sources(&off).len(), 2);
    }

    #[test]
    fn the_dedup_keeps_case_distinct_folders_and_folds_same_folder_spellings() {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(root.path().join("Kit")).expect("first folder");
        // On a filesystem that folds case, the second folder IS the first
        // one and the create fails; on one that does not, both exist.
        let folded = std::fs::create_dir(root.path().join("kit")).is_err();
        let sources = ["Kit", "kit"]
            .into_iter()
            .map(|name| GlobalSource {
                spec: root.path().join(name).to_string_lossy().into_owned(),
                enabled: true,
            })
            .collect::<Vec<_>>();
        let kept = deduplicated_global_sources(&sources);
        if folded {
            assert_eq!(kept.len(), 1, "two spellings of one folder stay one source");
        } else {
            assert_eq!(kept.len(), 2, "Kit and kit are two folders, not one");
        }
    }

    /// A full table of clips makes room from the strips no host holds and
    /// from refusals, never from a strip in use or a decode under way.
    #[cfg(feature = "video")]
    #[test]
    fn a_full_clip_table_gives_back_what_no_host_shows() {
        use crate::video::VideoThumbnails;
        let strip = || {
            Arc::new(VideoThumbnails::from_frames(1, 1, vec![(0.0, vec![0; 4])]).expect("strip"))
        };
        let shown = strip();
        let mut videos: HashMap<Arc<str>, VideoClip> = HashMap::new();
        videos.insert("shown".into(), VideoClip::Ready(Arc::clone(&shown)));
        videos.insert("left".into(), VideoClip::Ready(strip()));
        videos.insert(
            "refused".into(),
            VideoClip::Refused {
                message: "no".into(),
                ceiling_moves: 0,
            },
        );
        videos.insert("decoding".into(), VideoClip::Decoding);
        make_room_for_a_clip(&mut videos);
        let mut kept: Vec<&str> = videos.keys().map(|url| &**url).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["decoding", "shown"]);
    }

    /// A sound file and a synth answer that they have no picture, so a
    /// painter stops asking for them and lists only the clips. A name no
    /// bank has yet may still arrive as a clip.
    #[cfg(feature = "video")]
    #[test]
    fn a_sound_with_no_picture_says_so() {
        use crate::video::VideoPicture;
        let library = SampleLibrary::with_unasked_banks_for_test(&["bd"]);
        assert!(matches!(
            library.video_thumbnails("bd"),
            Some(VideoPicture::NotVideo)
        ));
        assert!(matches!(
            library.video_thumbnails("sine"),
            Some(VideoPicture::NotVideo)
        ));
        assert!(
            library.video_thumbnails("clip").is_none(),
            "a bank on its way"
        );
        assert!(matches!(
            library.video_thumbnails("blue"),
            Some(VideoPicture::NotVideo)
        ));
        library
            .shared
            .manifest_pending
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        assert!(
            library.video_thumbnails("blue").is_none(),
            "a manifest may still bring a clip named blue"
        );
    }

    /// A bank the note picks from names its keys, and each key's clip is
    /// the file the voice plays for a note nearest it.
    #[cfg(feature = "video")]
    #[test]
    fn a_bank_keyed_by_note_shows_the_clip_of_each_key() {
        use crate::video::{VideoPicture, VideoThumbnails};
        let library = SampleLibrary::empty_without_loading();
        let low: Arc<str> = Arc::from("https://clips.example/c2.webm");
        let high: Arc<str> = Arc::from("https://clips.example/c4.webm");
        library.banks.write().expect("banks").insert(
            "keys".to_owned(),
            Bank::Notes(vec![(36.0, vec![low.clone()]), (60.0, vec![high.clone()])]),
        );
        let strip = || {
            Arc::new(VideoThumbnails::from_frames(1, 1, vec![(0.0, vec![0; 4])]).expect("strip"))
        };
        let (low_strip, high_strip) = (strip(), strip());
        {
            let mut videos = library.shared.videos.lock().expect("video thumbnails");
            videos.insert(low, VideoClip::Ready(Arc::clone(&low_strip)));
            videos.insert(high, VideoClip::Ready(Arc::clone(&high_strip)));
        }
        assert!(matches!(
            library.video_thumbnails("keys"),
            Some(VideoPicture::ByNote(keys)) if keys == [36.0, 60.0]
        ));
        let shows = |name: &str, expected: &Arc<VideoThumbnails>| {
            matches!(
                library.video_thumbnails(name),
                Some(VideoPicture::Ready(strip)) if Arc::ptr_eq(&strip, expected)
            )
        };
        assert!(
            shows("keys note:60", &high_strip),
            "the voice plays c4 at MIDI 60"
        );
        assert!(shows("keys note:36", &low_strip));
        assert!(
            shows("keys:1 note:60", &high_strip),
            "n wraps in the key's files"
        );
    }

    /// A refusal that a decode reaches after the video ceiling moved, from
    /// a fetch that began under the old ceiling, does not stand: the next
    /// ask decodes the clip again.
    #[cfg(feature = "video")]
    #[test]
    fn a_refusal_from_before_the_ceiling_moved_does_not_stand() {
        use crate::samples::manifest_worker_tests::drain_request;
        use crate::video::VideoPicture;
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind server");
        let url = format!(
            "http://{}/clip-{}.mp4",
            listener.local_addr().expect("address"),
            std::process::id()
        );
        let (asked, first_asked) = std::sync::mpsc::sync_channel(1);
        let (release, released) = std::sync::mpsc::sync_channel(1);
        let server = std::thread::spawn(move || {
            let answer = |stream: std::net::TcpStream, status: &str| {
                let mut stream = drain_request(stream);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            };
            let first = listener.accept().expect("the first ask").0;
            asked.send(()).expect("announce the first ask");
            released.recv().expect("release the first answer");
            answer(first, "404 Not Found");
            let second = listener.accept().expect("the next ask").0;
            answer(second, "410 Gone");
        });
        let cache = tempfile::tempdir().expect("host cache");
        let library = SampleLibrary::with_background_loaders_at(
            HashMap::new(),
            Vec::new(),
            HashMap::new(),
            String::new(),
            cache.path().to_owned(),
            Loading::NotStarted,
        )
        .expect("library");
        library.banks.write().expect("banks").insert(
            "clip".to_owned(),
            Bank::Array(vec![Arc::from(url.as_str())]),
        );
        assert!(matches!(
            library.video_thumbnails("clip"),
            Some(VideoPicture::Decoding)
        ));
        first_asked
            .recv_timeout(Duration::from_secs(10))
            .expect("the decode asked for the clip");
        file_limit::count_video_ceiling_move_for_test();
        assert!(
            matches!(
                library.video_thumbnails("clip"),
                Some(VideoPicture::Decoding)
            ),
            "a poll after the move, while the decode still runs"
        );
        release.send(()).expect("release the first answer");

        let deadline = Instant::now() + Duration::from_secs(20);
        let answer = loop {
            match library.video_thumbnails("clip") {
                Some(VideoPicture::Decoding) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => break other,
            }
        };
        assert!(
            matches!(&answer, Some(VideoPicture::Failed(why)) if !why.contains("status code 404")),
            "the refusal from before the move stands: {answer:?}"
        );
        server.join().expect("server");
    }

    #[cfg(test)]
    mod loading_name_tests {
        use super::file_name_of_url;

        #[test]
        fn the_file_in_hand_is_named_by_its_last_segment() {
            assert_eq!(
                file_name_of_url("https://example.org/packs/drums/kick%20one.wav?raw=1"),
                "kick one.wav"
            );
            assert_eq!(
                file_name_of_url("file:///tmp/my%20drums/snare.wav"),
                "snare.wav"
            );
            assert_eq!(file_name_of_url("snare.wav"), "snare.wav");
            assert_eq!(file_name_of_url("bad%zz.wav"), "bad%zz.wav");
            assert_eq!(file_name_of_url("dir/"), "");
        }
    }

    fn serve_once_json(
        body_for_origin: impl FnOnce(&str) -> String,
    ) -> (String, std::thread::JoinHandle<()>) {
        use crate::samples::manifest_worker_tests::drain_request;
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind server");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        let body = body_for_origin(&origin);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut stream = drain_request(stream);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("write response");
        });
        (origin, server)
    }

    fn access_allowing(origins: &[&str]) -> ScoreSampleAccess {
        let mut access = ScoreSampleAccess::denied();
        for origin in origins {
            access.permit_source(origin).expect("permit test origin");
        }
        access
    }

    /// A source turned off takes its banks with it, and the grant of each
    /// of their files. The source still allowed keeps its bank, and a pack
    /// imported in Settings keeps loading.
    #[test]
    fn a_withdrawn_source_takes_its_banks_and_leaves_the_rest() {
        let (origin, server) =
            serve_once_json(|origin| format!(r#"{{"_base":"{origin}/","pack":"p.wav"}}"#));
        let library = SampleLibrary::empty();
        let reports = library.adopt_global_sources_settled(&[GlobalSource {
            spec: format!("{origin}/withdraw-{}.json", std::process::id()),
            enabled: true,
        }]);
        server.join().expect("server");
        assert!(library.knows("pack"), "{reports:?}");

        let before = access_allowing(&["http://kit.invalid", "http://kept.invalid"]);
        for (map, base) in [
            (r#"{"kit":"a.wav"}"#, "http://kit.invalid/"),
            (r#"{"kept":"b.wav"}"#, "http://kept.invalid/"),
        ] {
            library
                .register_score_custom(map, Some(base), &before)
                .expect("an allowed bank");
        }
        let after = access_allowing(&["http://kept.invalid"]);
        library.withdraw_sources(&after);

        assert!(!library.knows("kit"), "the bank of the source turned off");
        assert!(library.knows("kept") && library.knows("pack"));
        let grant = |url: &str| library.shared.score_sources.read().unwrap()[url].clone();
        let error = fetch_score_source(
            "http://kit.invalid/a.wav",
            &grant("http://kit.invalid/a.wav"),
            64,
        )
        .expect_err("no request for a file of the source turned off");
        assert!(error.contains("turned off"), "{error}");
        let kept = "http://kept.invalid/b.wav";
        assert_eq!(grant(kept), after.approve_remote(kept).unwrap().1);
        let pack = grant(&format!("{origin}/p.wav"));
        assert!(matches!(pack, ScoreFetchAccess::Remote { .. }), "{pack:?}");
    }

    /// One spec that will not read fails its own row: the pack beside it
    /// still loads and keeps its count.
    #[test]
    fn one_bad_source_fails_only_its_own_row() {
        let (origin, server) =
            serve_once_json(|origin| format!(r#"{{"_base":"{origin}/","pack":"p.wav"}}"#));
        let library = SampleLibrary::empty();
        let good = format!("{origin}/one-bad-{}.json", std::process::id());
        let reports = library.adopt_global_sources_settled(&[
            GlobalSource {
                spec: good.clone(),
                enabled: true,
            },
            GlobalSource {
                spec: "zzz".into(),
                enabled: true,
            },
        ]);
        // The server is not joined: a fetch that never comes would hang it.
        drop(server);
        assert!(library.knows("pack"), "{reports:?}");
        let state = |spec: &str| {
            reports
                .iter()
                .find(|report| report.spec == spec)
                .map(|report| report.state.clone())
                .expect("a row")
        };
        assert!(
            matches!(state(&good), GlobalSourceState::Ready { banks: 1 }),
            "{reports:?}"
        );
        assert!(
            matches!(state("zzz"), GlobalSourceState::Failed(ref why) if why.starts_with("zzz:")),
            "{reports:?}"
        );
    }

    /// Every map that comes in moves the count a checker reads, also one
    /// that was in before; a failure does not.
    #[test]
    fn a_map_that_comes_in_moves_the_count() {
        let library = SampleLibrary::empty();
        let before = library.maps_in();
        library.note_samples_source_for_tests("http://kit.invalid/strudel.json");
        library.note_samples_source_for_tests("http://kit.invalid/strudel.json");
        assert_eq!(library.maps_in(), before + 2);
        library.note_samples_source_state_for_tests(
            "http://kit.invalid/other.json",
            SourceState::Failed("gone".into()),
        );
        assert_eq!(library.maps_in(), before + 2);
    }

    /// A map that was in when its source was turned off keeps its standing
    /// while the source is off. Once the source is back it is fetched anew,
    /// and its files are given back: its banks went with the source. A map
    /// of a source still allowed, and one no URL names, keep their standing.
    #[test]
    fn a_source_allowed_again_fetches_its_map_anew() {
        let library = SampleLibrary::empty();
        for spec in [
            "http://kit.invalid/strudel.json",
            "http://kept.invalid/strudel.json",
            "github:me/mine",
        ] {
            library.note_samples_source_for_tests(spec);
        }
        let both = access_allowing(&["http://kit.invalid", "http://kept.invalid"]);
        library
            .register_score_custom(r#"{"kit":"a.wav"}"#, Some("http://kit.invalid/"), &both)
            .expect("an allowed bank");
        let kept = access_allowing(&["http://kept.invalid"]);
        let standing = |spec: &str| library.samples_source_state(spec);

        library.withdraw_sources(&kept);
        assert!(!library.knows("kit"));
        assert_eq!(
            standing("http://kit.invalid/strudel.json"),
            Some(SourceState::Ready)
        );
        library.withdraw_sources(&both);
        assert_eq!(standing("http://kit.invalid/strudel.json"), None);
        assert!(!library.knows_samples_source("http://kit.invalid/strudel.json"));
        // Its files are given back: the map fetched again brings the bank.
        library
            .register_score_custom(r#"{"kit":"a.wav"}"#, Some("http://kit.invalid/"), &both)
            .expect("an allowed bank");
        assert!(library.knows("kit"));
        for spec in ["http://kept.invalid/strudel.json", "github:me/mine"] {
            assert_eq!(standing(spec), Some(SourceState::Ready), "{spec}");
        }
    }

    /// A source that failed - refused under the old policy - is forgotten
    /// when the policy changes, so the next ask fetches it at once; a source
    /// that loaded keeps its standing.
    #[test]
    fn a_new_policy_forgets_a_failed_source() {
        let library = SampleLibrary::empty();
        library.note_samples_source_state_for_tests(
            "http://127.0.0.1:9/strudel.json",
            SourceState::Failed("http://127.0.0.1:9 is not an allowed sample source.".into()),
        );
        library.note_samples_source_state_for_tests(
            "http://127.0.0.1:9/flaky.json",
            SourceState::Failed("connection refused".into()),
        );
        library.note_samples_source_state_for_tests(
            "http://127.0.0.1:9/kept.json",
            SourceState::Ready,
        );
        library.set_import_policy(ScoreSampleAccess::denied());
        assert_eq!(
            library.samples_source_state("http://127.0.0.1:9/strudel.json"),
            None
        );
        assert_eq!(
            library.samples_source_state("http://127.0.0.1:9/kept.json"),
            Some(SourceState::Ready)
        );
        // A failure the network caused keeps its rest.
        assert!(matches!(
            library.samples_source_state("http://127.0.0.1:9/flaky.json"),
            Some(SourceState::Failed(_))
        ));
    }

    /// A registration that was on its way under the policy before a source
    /// was turned off, and publishes after, brings no bank of that source
    /// back and no grant that reads its files. A file of a pack imported in
    /// Settings that it names keeps the grant of the pack.
    #[test]
    fn a_registration_armed_before_a_withdrawal_publishes_under_the_new_policy() {
        let (origin, server) =
            serve_once_json(|origin| format!(r#"{{"_base":"{origin}/","pack":"p.wav"}}"#));
        let library = SampleLibrary::empty();
        let reports = library.adopt_global_sources_settled(&[GlobalSource {
            spec: format!("{origin}/late-{}.json", std::process::id()),
            enabled: true,
        }]);
        server.join().expect("server");
        assert!(library.knows("pack"), "{reports:?}");

        let before = access_allowing(&["http://kit.invalid", "http://kept.invalid", &origin]);
        let after = access_allowing(&["http://kept.invalid"]);
        library.withdraw_sources(&after);

        let pack_map = r#"{"also":"p.wav"}"#;
        let pack_base = format!("{origin}/");
        for (map, base) in [
            (r#"{"late":"c.wav"}"#, "http://kit.invalid/"),
            (r#"{"kept":"b.wav"}"#, "http://kept.invalid/"),
            (pack_map, pack_base.as_str()),
        ] {
            library
                .register_score_custom(map, Some(base), &before)
                .expect("a registration armed under the old policy");
        }
        assert!(!library.knows("late"), "the bank of the source turned off");
        assert!(library.knows("kept"));
        let grant = |url: &str| library.shared.score_sources.read().unwrap()[url].clone();
        let late = "http://kit.invalid/c.wav";
        let error = fetch_score_source(late, &grant(late), 64)
            .expect_err("no request for a file of the source turned off");
        assert!(error.contains("turned off"), "{error}");
        let kept = "http://kept.invalid/b.wav";
        assert_eq!(grant(kept), after.approve_remote(kept).unwrap().1);
        let pack = grant(&format!("{origin}/p.wav"));
        assert!(matches!(pack, ScoreFetchAccess::Remote { .. }), "{pack:?}");
        assert!(library.knows("also") && library.knows("pack"));
    }

    /// A set that takes a name over from a score's import files that name
    /// under the set alone, and the import stops counting it. The next set
    /// gives the score's bank back under its import.
    #[test]
    fn a_set_bank_over_an_imported_name_is_not_filed_under_the_import() {
        let (origin, server) = serve_once_json(|_| r#"{"bd":"bd.wav"}"#.to_owned());
        let library = SampleLibrary::empty();
        let access = access_allowing(&[&origin]);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let import = format!("{origin}/kit-{}-{unique}.json", std::process::id());
        let map = serde_json::to_string(&import).expect("a quoted import");
        library
            .register_score_custom(&map, None, &access)
            .expect("the import");
        server.join().expect("server");
        assert_eq!(library.banks_for_import(&import), ["bd"]);

        let set = tempfile::tempdir().expect("set folder");
        std::fs::create_dir(set.path().join("bd")).expect("bd folder");
        std::fs::write(set.path().join("bd/0.wav"), b"").expect("set file");
        library.adopt_set_folder(set.path()).expect("the set");
        let bd = |library: &SampleLibrary| {
            library
                .catalogue()
                .into_iter()
                .find(|entry| entry.name == "bd")
                .expect("a bd bank")
        };
        let taken = bd(&library);
        assert_eq!(
            (taken.origin, taken.import),
            (SoundOrigin::Set, None),
            "the set's own bd is filed under the set"
        );
        assert!(
            library.banks_for_import(&import).is_empty(),
            "the import does not count the set's bd"
        );

        let next = tempfile::tempdir().expect("next set folder");
        std::fs::write(next.path().join("song.strudel"), b"").expect("a score");
        library.adopt_set_folder(next.path()).expect("the next set");
        let given_back = bd(&library);
        assert_eq!(
            (given_back.origin, given_back.import.as_deref()),
            (SoundOrigin::Score, Some(import.as_str())),
            "the score's bd comes back under its import"
        );
    }

    /// A host registration over a name the open set took up makes the name
    /// the host's. Closing the set leaves the host's bank in place.
    #[test]
    fn a_host_bank_over_a_set_name_stays_when_the_set_closes() {
        let library = SampleLibrary::empty();
        let set = tempfile::tempdir().expect("set folder");
        std::fs::create_dir(set.path().join("bd")).expect("bd folder");
        std::fs::write(set.path().join("bd/0.wav"), b"").expect("set file");
        library.adopt_set_folder(set.path()).expect("the set");
        library
            .register_trusted_custom(r#"{"bd":["http://127.0.0.1:9/host.wav"]}"#, None)
            .expect("the host bank");

        let next = tempfile::tempdir().expect("next set folder");
        library.adopt_set_folder(next.path()).expect("the next set");
        let bd = library
            .catalogue()
            .into_iter()
            .find(|entry| entry.name == "bd")
            .expect("the host's bd");
        assert_eq!(
            (bd.origin, bd.location.as_deref()),
            (SoundOrigin::Score, Some("http://127.0.0.1:9/host.wav"))
        );
    }

    /// A set bank hides a name an import brought, and the import is taken
    /// back. The next set does not file the name under the import.
    #[test]
    fn a_withdrawn_import_under_a_set_bank_files_nothing_once_the_set_closes() {
        let (origin, server) = serve_once_json(|_| r#"{"bd":"bd.wav"}"#.to_owned());
        let library = SampleLibrary::empty();
        let access = access_allowing(&[&origin]);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let import = format!("{origin}/withdrawn-{}-{unique}.json", std::process::id());
        let map = serde_json::to_string(&import).expect("a quoted import");
        library
            .register_score_custom(&map, None, &access)
            .expect("the import");
        server.join().expect("server");
        let set = tempfile::tempdir().expect("set folder");
        std::fs::create_dir(set.path().join("bd")).expect("bd folder");
        std::fs::write(set.path().join("bd/0.wav"), b"").expect("set file");
        library.adopt_set_folder(set.path()).expect("the set");

        library.withdraw_sources(&ScoreSampleAccess::denied());
        let next = tempfile::tempdir().expect("next set folder");
        library.adopt_set_folder(next.path()).expect("the next set");
        assert!(
            library.banks_for_import(&import).is_empty(),
            "the import files a name it no longer brings"
        );
    }

    #[test]
    fn map_refused_and_import_policy_handle_shorthands_repo_urls_and_local_maps() {
        let local_root = tempfile::tempdir().expect("local sample root");
        let mut with_raw_and_local = ScoreSampleAccess::denied();
        with_raw_and_local
            .permit_source("raw.githubusercontent.com")
            .expect("raw github");
        with_raw_and_local
            .permit_local_root(local_root.path())
            .expect("local root");
        let denied = ScoreSampleAccess::denied();

        for spec in [
            "github:user/repo",
            "https://github.com/user/repo",
            "local:kits/q.json",
        ] {
            let map = serde_json::to_string(spec).expect("json spec");
            assert!(
                !map_refused(&with_raw_and_local, &map),
                "{spec} should be allowed when its resolved source is permitted"
            );
            assert!(
                map_refused(&denied, &map),
                "{spec} should be refused when its resolved source is denied"
            );
        }

        // `set_import_policy` clears local-root and host-grant failures as well
        // as remote-origin failures so re-granting retries immediately.
        let library = SampleLibrary::empty();
        library.note_samples_source_state_for_tests(
            "local:kits/q.json",
            SourceState::Failed(
                "samples('local:') requires a host-selected local sample root".into(),
            ),
        );
        library.note_samples_source_state_for_tests(
            "github:user/repo",
            SourceState::Failed(
                "score-level samples() cannot access files or the network without a host grant"
                    .into(),
            ),
        );
        library.set_import_policy(with_raw_and_local);
        let tables = library
            .shared
            .source_tables
            .lock()
            .expect("samples source tables");
        assert!(
            tables.states.is_empty(),
            "policy refusals must be cleared on new grant: {:?}",
            tables.states.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn detailed_catalogue_reports_shortcuts_imports_variants_and_cache_states() {
        assert_eq!(
            source_shortcut("https://raw.githubusercontent.com/user/pack/main/strudel.json")
                .as_deref(),
            Some("github:user/pack")
        );
        assert_eq!(
            source_shortcut("https://raw.githubusercontent.com/user/pack/dev/drums/strudel.json")
                .as_deref(),
            Some("github:user/pack/dev/drums")
        );
        assert_eq!(
            source_shortcut("https://github.com/user/pack").as_deref(),
            Some("github:user/pack")
        );
        assert_eq!(source_shortcut("local:kits").as_deref(), Some("local:kits"));
        assert_eq!(
            samples_import_hint("https://raw.githubusercontent.com/user/pack/main/strudel.json"),
            "samples(\"github:user/pack\")"
        );
        assert_eq!(
            samples_import_hint("https://example.com/samples.json"),
            "samples(\"https://example.com/samples.json\")"
        );

        // Local custom source via `load_for_sources` reports shortcut, import hint,
        // variant stems, and full cached status.
        let local_root = tempfile::tempdir().expect("local root");
        let kick_dir = local_root.path().join("kits").join("kick");
        std::fs::create_dir_all(&kick_dir).expect("kick dir");
        std::fs::write(kick_dir.join("01_punch.wav"), b"RIFF0000").expect("wav 1");
        std::fs::write(kick_dir.join("02_sub.wav"), b"RIFF1111").expect("wav 2");

        let mut access = ScoreSampleAccess::denied();
        access
            .permit_local_root(local_root.path())
            .expect("permit local root");
        let local_lib = SampleLibrary::load_for_sources(
            &["local:kits".to_owned()],
            &access,
            std::time::Duration::from_secs(5),
            || false,
        )
        .expect("load local source");
        let local_cat = local_lib.detailed_catalogue(Some(&[]));
        assert_eq!(local_cat.packs.len(), 1);
        assert_eq!(local_cat.packs[0].pack, "local:kits");
        assert!(!local_cat.packs[0].built_in);
        assert_eq!(local_cat.packs[0].shortcut.as_deref(), Some("local:kits"));
        assert_eq!(
            local_cat.packs[0].import.as_deref(),
            Some("samples(\"local:kits\")")
        );
        assert_eq!(local_cat.packs[0].cache_state, CacheState::Cached);
        assert_eq!(local_cat.sounds.len(), 1);
        assert_eq!(local_cat.sounds[0].sound, "kick");
        assert_eq!(local_cat.sounds[0].variants, 2);
        assert_eq!(local_cat.sounds[0].variant_names, ["01_punch", "02_sub"]);
        assert_eq!(local_cat.sounds[0].cache_state, CacheState::Cached);

        // Shipped pack cache states transition from uncached -> partial -> cached.
        let cache = tempfile::tempdir().expect("cache dir");
        let base = "https://example.invalid/test-pack/";
        let url_a = format!("{base}hat/0.wav");
        let url_b = format!("{base}hat/1.wav");
        let mut banks = HashMap::new();
        banks.insert(
            "hat".to_owned(),
            Bank::Array(vec![Arc::from(url_a.as_str()), Arc::from(url_b.as_str())]),
        );
        let lib = SampleLibrary::with_background_loaders_at(
            banks,
            Vec::new(),
            HashMap::new(),
            String::new(),
            cache.path().to_path_buf(),
            Loading::InBackground,
        )
        .expect("library with temp cache");
        let shipped = [DefaultSource {
            name: "Test-Pack".to_owned(),
            url: base.to_owned(),
            base: base.to_owned(),
            category: SoundCategory::Drums,
        }];

        let uncached = lib.detailed_catalogue(Some(&shipped));
        assert_eq!(uncached.packs[0].cache_state, CacheState::Uncached);
        assert_eq!(uncached.sounds[0].cache_state, CacheState::Uncached);
        assert!(uncached.sounds[0].import.is_none());

        let path_a = cache_path(cache.path(), &url_a);
        std::fs::create_dir_all(path_a.parent().expect("parent")).expect("dir");
        std::fs::write(&path_a, b"12345678").expect("cache a");
        let partial = lib.detailed_catalogue(Some(&shipped));
        assert_eq!(partial.packs[0].cache_state, CacheState::Partial);
        assert_eq!(partial.sounds[0].cached_files, 1);
        assert_eq!(partial.sounds[0].cached_bytes, 8);
        assert_eq!(partial.sounds[0].cache_state, CacheState::Partial);

        let path_b = cache_path(cache.path(), &url_b);
        std::fs::create_dir_all(path_b.parent().expect("parent")).expect("dir");
        std::fs::write(&path_b, b"1234").expect("cache b");
        let cached = lib.detailed_catalogue(Some(&shipped));
        assert!(cached.complete);
        assert!(cached.warnings.is_empty());
        assert_eq!(cached.packs[0].cache_state, CacheState::Cached);
        assert_eq!(cached.packs[0].manifest_state, ManifestState::Ready);
        assert!(cached.packs[0].manifest_error.is_none());
        assert_eq!(cached.sounds[0].cached_files, 2);
        assert_eq!(cached.sounds[0].cached_bytes, 12);
        assert_eq!(cached.sounds[0].cache_state, CacheState::Cached);
    }

    #[test]
    fn detailed_catalogue_reports_failed_loading_and_alias_default_manifests() {
        use crate::samples::manifest_worker_tests::drain_request;
        use std::io::Write;

        let digest = |bytes: &[u8]| -> String {
            let mut hasher = Sha256::new();
            hasher.update(bytes);
            hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };

        // 1. Mixed partial failure: healthy remote pack + failing remote pack
        //    + failing alias-only pin + inline pack.
        let good_body = r#"{"good_kick":"good/0.wav"}"#;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind server");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let good_response = good_body.to_owned();
        let server = std::thread::spawn(move || {
            // Two runs (async + blocking) * 3 URLs = 6 requests.
            for _ in 0..6 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req = Vec::new();
                let mut chunk = [0u8; 512];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let Ok(n) = stream.read(&mut chunk) else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&req);
                let first_line = head.lines().next().unwrap_or("");
                if first_line.contains("/good.json") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{good_response}",
                        good_response.len()
                    );
                } else if first_line.contains("/bad-alias.json") {
                    let wrong = r#"{"wrong":true}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wrong}",
                        wrong.len()
                    );
                } else {
                    let body = "not found";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });

        let pinned = serde_json::json!({
            "sources": [
                {
                    "name": "bad-pack",
                    "url": format!("{origin}/bad.json"),
                    "base": format!("{origin}/bad/"),
                    "category": "drums",
                    "sha256": digest(b"{}")
                },
                {
                    "name": "good-pack",
                    "url": format!("{origin}/good.json"),
                    "base": format!("{origin}/good/"),
                    "category": "drums",
                    "sha256": digest(good_body.as_bytes())
                },
                {
                    "name": "good-pack-alias",
                    "url": format!("{origin}/bad-alias.json"),
                    "base": null,
                    "sha256": digest(b"{}")
                }
            ],
            "inline": {
                "base": "https://example.invalid/Inline-Pack/",
                "category": "dirt",
                "banks": {
                    "casio": ["casio/0.wav"]
                }
            }
        })
        .to_string();
        let fonts = r#"{"base":"","fonts":{}}"#;
        let shipped = default_sources_from(&pinned, fonts);

        let async_cache = tempfile::tempdir().expect("async cache");
        let async_lib = SampleLibrary::load_default_from(
            &pinned,
            fonts,
            true,
            async_cache.path().to_path_buf(),
        )
        .expect("async library starts");
        async_lib.set_direct_diagnostic_logging(false);
        async_lib.wait_until_idle(Duration::from_secs(5));
        let cat = async_lib.detailed_catalogue(Some(&shipped));
        assert!(!cat.complete);
        assert!(
            cat.warnings
                .iter()
                .any(|warning| warning.starts_with("bad-pack: manifest failed to load:")),
            "warnings: {:?}",
            cat.warnings
        );
        assert!(
            cat.warnings
                .iter()
                .any(|warning| warning
                    .starts_with("good-pack-alias: alias manifest failed to load:")),
            "warnings: {:?}",
            cat.warnings
        );

        let good = cat
            .packs
            .iter()
            .find(|pack| pack.pack == "good-pack")
            .expect("good-pack");
        assert_eq!(good.manifest_state, ManifestState::Ready);
        assert!(good.manifest_error.is_none());
        assert_eq!(good.sounds, 1);

        let inline = cat
            .packs
            .iter()
            .find(|pack| pack.pack == "Inline-Pack")
            .expect("Inline-Pack");
        assert_eq!(inline.manifest_state, ManifestState::Ready);
        assert!(inline.manifest_error.is_none());
        assert_eq!(inline.sounds, 1);

        let bad = cat
            .packs
            .iter()
            .find(|pack| pack.pack == "bad-pack")
            .expect("bad-pack");
        assert_eq!(bad.manifest_state, ManifestState::Failed);
        assert!(bad.manifest_error.as_deref().is_some_and(|e| !e.is_empty()));
        assert_eq!(bad.sounds, 0);

        // Blocking `load_default_from` preserves its error return on manifest failure.
        let blocking_cache = tempfile::tempdir().expect("blocking cache");
        assert!(
            SampleLibrary::load_default_from(
                &pinned,
                fonts,
                false,
                blocking_cache.path().to_path_buf(),
            )
            .is_err()
        );
        drop(async_lib);
        server.join().expect("partial-failure server");

        // 2. Stalled manifest transitions cleanly from Loading (incomplete) to Ready (complete).
        let slow_body = r#"{"slow_hat":"slow/0.wav"}"#;
        let slow_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind slow");
        let slow_origin = format!("http://{}", slow_listener.local_addr().expect("addr"));
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let slow_resp = slow_body.to_owned();
        let slow_server = std::thread::spawn(move || {
            let (stream, _) = slow_listener.accept().expect("accept slow");
            let mut stream = drain_request(stream);
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{slow_resp}",
                slow_resp.len()
            );
        });
        let slow_pinned = serde_json::json!({
            "sources": [{
                "name": "slow-pack",
                "url": format!("{slow_origin}/slow.json"),
                "base": format!("{slow_origin}/slow/"),
                "category": "drums",
                "sha256": digest(slow_body.as_bytes())
            }],
            "inline": { "base": "", "banks": {} }
        })
        .to_string();
        let slow_shipped = default_sources_from(&slow_pinned, fonts);
        let slow_cache = tempfile::tempdir().expect("slow cache");
        let slow_lib = SampleLibrary::load_default_from(
            &slow_pinned,
            fonts,
            true,
            slow_cache.path().to_path_buf(),
        )
        .expect("slow async library");
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("slow request arrived");

        let loading_cat = slow_lib.detailed_catalogue(Some(&slow_shipped));
        assert!(!loading_cat.complete);
        assert_eq!(loading_cat.packs[0].manifest_state, ManifestState::Loading);
        assert!(loading_cat.packs[0].manifest_error.is_none());
        assert_eq!(
            loading_cat.warnings,
            ["slow-pack: manifest is still loading"]
        );

        release_tx.send(()).expect("release slow server");
        slow_server.join().expect("slow server");
        slow_lib.wait_until_idle(Duration::from_secs(5));

        let ready_cat = slow_lib.detailed_catalogue(Some(&slow_shipped));
        assert!(ready_cat.complete);
        assert!(ready_cat.warnings.is_empty());
        assert_eq!(ready_cat.packs[0].manifest_state, ManifestState::Ready);
        assert!(ready_cat.packs[0].manifest_error.is_none());
        assert_eq!(ready_cat.packs[0].sounds, 1);
    }

    #[test]
    fn cached_bytes_for_honors_served_root_and_withdrawn_grants() {
        let dir = tempfile::tempdir().expect("local root");
        let outside = tempfile::tempdir().expect("outside dir");
        let inside_file = dir.path().join("c# kick.wav");
        let outside_file = outside.path().join("secret.wav");
        std::fs::write(&inside_file, b"RIFFinside").expect("write inside");
        std::fs::write(&outside_file, b"RIFFoutside").expect("write outside");

        let library = SampleLibrary::empty();
        let root = Arc::new(crate::sample_server::ServedRoot::open(dir.path()).expect("root"));
        let inside_url: Arc<str> = url::Url::from_file_path(root.path().join("c# kick.wav"))
            .expect("inside url")
            .to_string()
            .into();
        let outside_url: Arc<str> =
            url::Url::from_file_path(outside_file.canonicalize().expect("canonical outside"))
                .expect("outside url")
                .to_string()
                .into();
        {
            let mut grants = library
                .shared
                .score_sources
                .write()
                .expect("score sample sources");
            grants.insert(
                Arc::clone(&inside_url),
                ScoreFetchAccess::Local {
                    root: Arc::clone(&root),
                },
            );
            grants.insert(
                Arc::clone(&outside_url),
                ScoreFetchAccess::Local {
                    root: Arc::clone(&root),
                },
            );
        }

        // Percent-encoded filename inside the permitted root succeeds via ServedRoot.
        assert_eq!(
            library.cached_bytes_for(&inside_url).as_deref(),
            Some(b"RIFFinside".as_slice())
        );
        // A file outside the permitted root is refused even with a `file://` URL.
        assert!(library.cached_bytes_for(&outside_url).is_none());

        // Withdrawn grants are never served from disk or cache.
        library
            .shared
            .score_sources
            .write()
            .expect("score sample sources")
            .insert(Arc::clone(&inside_url), ScoreFetchAccess::Withdrawn);
        assert!(library.cached_bytes_for(&inside_url).is_none());
    }
}
