use super::*;

impl ScoreSampleAccess {
    pub fn denied() -> Self {
        Self::default()
    }

    /// Allow one source: a domain such as `example.com`, or an address such
    /// as `https://example.com/kits/`. See [`SourceRule`].
    pub fn permit_source(&mut self, source: &str) -> Result<(), String> {
        let rule = SourceRule::parse(source)?;
        if !self.sources.contains(&rule) {
            self.sources = self.sources.iter().cloned().chain([rule]).collect();
        }
        Ok(())
    }

    /// Allow the domains of [`BUILTIN_SOURCES`], which the `github:`,
    /// `bubo:` and `shabda:` shorthands, the default banks and freesound
    /// sounds read.
    pub fn permit_builtin_sources(&mut self) {
        for source in BUILTIN_SOURCES {
            self.permit_source(source)
                .expect("a built-in source is a domain");
        }
    }

    /// Approve `file`, an entry of a map read from `folder` beneath the
    /// local root, as the file URL it is read from. A leading `/` means the
    /// root, as it does on a sample server. Names are taken as written, not
    /// as URLs, so `C#3.wav` is a file name. The read stays confined to the
    /// root.
    pub(super) fn approve_local(
        &self,
        folder: &str,
        file: &str,
    ) -> Result<(Arc<str>, ScoreFetchAccess), String> {
        let root = self.local_root.as_ref().ok_or_else(|| {
            self.note_local_refused();
            "samples('local:') requires a host-selected local sample root (--allow-local-samples, or the Studio Permissions page)".to_owned()
        })?;
        let refused =
            || format!("local sample {file:?} must be a file inside the permitted folder");
        let (folder, file) = match file.strip_prefix('/') {
            Some(from_root) => ("", from_root),
            None => (folder, file),
        };
        // `//host/kick.wav`, and `\\kick.wav` on Windows, name no file here.
        if file.starts_with(LOCAL_PATH_SEPARATORS) {
            return Err(refused());
        }
        let mut named = local_path_parts(file).peekable();
        // `""` and `"."` name the map's own folder, not a sample.
        if named.peek().is_none() {
            return Err(refused());
        }
        let relative: PathBuf = local_path_parts(folder).chain(named).collect();
        if !crate::sample_server::relative_sample_path_allowed(&relative) {
            return Err(refused());
        }
        let url = Url::from_file_path(root.path().join(relative)).map_err(|()| refused())?;
        Ok((
            Arc::from(url.as_str()),
            ScoreFetchAccess::Local {
                root: Arc::clone(root),
            },
        ))
    }

    /// The sources this policy allows, in the order they were given.
    pub fn sources(&self) -> &[SourceRule] {
        &self.sources
    }

    /// The source that allows `raw`, or `None` when no source does. It does
    /// not note a refusal, so a host can ask before it fetches.
    pub fn source_for(&self, raw: &str) -> Result<Option<&SourceRule>, String> {
        let parsed = sample_fetch::wire_url(raw)?;
        Ok(self.sources.iter().find(|rule| rule.allows(&parsed)))
    }

    /// Permit `samples('local:...')` beneath one host-selected directory.
    pub fn permit_local_root(&mut self, root: impl AsRef<Path>) -> Result<(), String> {
        let root = root.as_ref();
        self.local_root = Some(Arc::new(crate::sample_server::ServedRoot::open(root)?));
        Ok(())
    }

    /// Whether `samples('local:')` has a root to read.
    pub fn has_local_root(&self) -> bool {
        self.local_root.is_some()
    }

    /// The sources this policy refused since the last call, newest last,
    /// each written as the [`SourceRule`] that allows the refused file's
    /// folder, or as [`LOCAL_FILES`] for `local:` files with no folder.
    pub fn take_refused_sources(&self) -> Vec<String> {
        self.refused.take()
    }

    /// Note that a score asked for `local:` files with no folder chosen.
    pub(super) fn note_local_refused(&self) {
        self.refused.note(LOCAL_FILES.to_owned());
    }

    fn note_refused(&self, url: &Url) {
        // An opaque address, such as a `data:` URL, has no source to allow.
        if let Some(rule) = SourceRule::folder_of(url) {
            self.refused.note(rule.to_string());
        }
    }

    pub fn is_denied(&self) -> bool {
        self.local_root.is_none() && self.sources.is_empty()
    }

    /// Narrow this policy for a score from a shared session: drop local disk
    /// access, keep only HTTPS rules on [`BUILTIN_SOURCES`], and detach the
    /// refused-source list so remote text cannot prompt the host for grants.
    pub fn for_shared(&self) -> Self {
        let sources: Arc<[SourceRule]> = self
            .sources
            .iter()
            .filter(|rule| match rule {
                SourceRule::Domain(domain) => BUILTIN_SOURCES.contains(&domain.as_str()),
                SourceRule::Address { .. } => rule.url().is_some_and(|url| {
                    url.scheme() == "https"
                        && url.port().is_none()
                        && !crate::sample_fetch::url_names_loopback(&url)
                        && matches!(
                            url.host(),
                            Some(url::Host::Domain(host))
                                if BUILTIN_SOURCES.contains(&host)
                        )
                }),
            })
            .cloned()
            .collect();
        Self {
            local_root: None,
            sources,
            refused: RefusedSources::default(),
        }
    }

    pub(super) fn approve_remote(&self, raw: &str) -> Result<(Arc<str>, ScoreFetchAccess), String> {
        let parsed = sample_fetch::wire_url(raw)
            .map_err(|error| format!("samples() URL is invalid: {error}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("samples() URL contains credentials".to_owned());
        }
        if !self.sources.iter().any(|rule| rule.allows(&parsed)) {
            self.note_refused(&parsed);
            let grant = SourceRule::folder_of(&parsed)
                .map(|rule| format!(" Allow it with --allow-sample-origin {rule} or on the Studio Permissions page."))
                .unwrap_or_default();
            return Err(format!(
                "{} is not an allowed sample source.{grant}",
                parsed.origin().ascii_serialization()
            ));
        }
        let normalized: Arc<str> = Arc::from(parsed.as_str());
        let sources = Arc::clone(&self.sources);
        Ok((normalized, ScoreFetchAccess::Remote { sources }))
    }

    /// The grant this policy gives `url` in place of `grant`, which an
    /// earlier policy gave: `Withdrawn` when nothing here allows it any more.
    /// A remote grant takes this policy's sources, which judge its redirects.
    pub(super) fn regrant(&self, url: &str, grant: &ScoreFetchAccess) -> ScoreFetchAccess {
        match grant {
            // A source allowed again gives back the files it was taken from.
            ScoreFetchAccess::Remote { .. } | ScoreFetchAccess::Withdrawn
                if matches!(self.source_for(url), Ok(Some(_))) =>
            {
                ScoreFetchAccess::Remote {
                    sources: Arc::clone(&self.sources),
                }
            }
            ScoreFetchAccess::Local { root } if self.local_root.as_ref() == Some(root) => {
                grant.clone()
            }
            _ => ScoreFetchAccess::Withdrawn,
        }
    }

    pub(super) fn local_root_arc(&self) -> Option<Arc<crate::sample_server::ServedRoot>> {
        self.local_root.clone()
    }

    /// Apply the same sources to a score's Hydra image or video, and give
    /// them back. One of them must also allow every redirect.
    #[cfg(feature = "hydra")]
    pub(crate) fn approve_hydra_media_url(
        &self,
        raw: &str,
        media: sample_fetch::HydraMedia,
    ) -> Result<Arc<[SourceRule]>, String> {
        match self.approve_remote(raw) {
            Ok((_, ScoreFetchAccess::Remote { sources })) => Ok(sources),
            Ok(_) => Err(format!("{} URL is not a network address", media.label())),
            Err(error) => Err(error.replacen(
                "an allowed sample source",
                &format!("an allowed source for a {}", media.label()),
                1,
            )),
        }
    }

    /// Read a score's Hydra image or video from the local sample root, the
    /// folder `samples('local:')` reads. `path` is relative to that root,
    /// under the same rules: no absolute path, no `..`, no hidden or linked
    /// entry, and no read outside the root.
    #[cfg(feature = "hydra")]
    pub(crate) fn read_hydra_local_media(
        &self,
        path: &str,
        media: sample_fetch::HydraMedia,
    ) -> Result<Vec<u8>, String> {
        let root = self.local_root.as_ref().ok_or_else(|| {
            self.note_local_refused();
            format!(
                "{} {path:?} is a local file; keep it in the set folder, or grant its folder with --allow-local-samples or on the Studio Permissions page",
                media.label()
            )
        })?;
        read_local_media(root, path, media)
    }

    /// The textual half of approval, run at enqueue time so a refused source
    /// string answers the evaluation that named it instead of racing process
    /// exit on the manifest worker. The worker re-runs the full approval and
    /// stays the authority; shapes that need fetched context (bank maps,
    /// nested manifests) are left to it - this must never touch the network.
    pub(super) fn preapprove_effect(&self, map_json: &str) -> Result<(), String> {
        let Ok(serde_json::Value::String(source)) = serde_json::from_str(map_json) else {
            return Ok(());
        };
        match read_source(&source, GITHUB_SAMPLE_MANIFEST) {
            SampleSource::LocalFolder(_) => {
                if self.local_root.is_none() {
                    self.note_local_refused();
                    return Err(
                        "samples('local:') requires a host-selected local sample root (--allow-local-samples, or the Studio Permissions page)".to_owned(),
                    );
                }
                Ok(())
            }
            SampleSource::Url(url) => self.approve_remote(&url).map(|_| ()),
        }
    }
}

/// Read a Hydra image or video at `path` beneath `root`. The path is
/// relative and made of plain names: no absolute path, no `..`, and no
/// hidden entry. The open is confined to the root the same way a local
/// sample's is, so a link or a rename cannot lead a read outside it.
#[cfg(feature = "hydra")]
pub(crate) fn read_local_media(
    root: &crate::sample_server::ServedRoot,
    path: &str,
    media: sample_fetch::HydraMedia,
) -> Result<Vec<u8>, String> {
    let label = media.label();
    // `./clip.webm` names the same file as `clip.webm`.
    let relative = Path::new(path);
    let relative = relative.strip_prefix(".").unwrap_or(relative);
    if !crate::sample_server::relative_sample_path_allowed(relative) {
        // A hidden name is its own refusal, in a path that is otherwise
        // plain names: a `..` or a root is refused for being one.
        let plain = relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        let hidden = plain
            && relative.components().any(|part| {
                matches!(part, std::path::Component::Normal(name) if name.to_string_lossy().starts_with('.'))
            });
        return Err(if hidden {
            format!(
                "{label} {path:?} names a hidden entry, one that starts with `.`, which a score cannot read"
            )
        } else {
            format!("{label} {path:?} must be a relative path inside the folder, without `..`")
        });
    }
    let (file, length) = root
        .open_score_file(&root.path().join(relative))
        .map_err(|_| format!("{label} {path:?} is not a file in the permitted folder"))?;
    let limit = media.limit();
    let too_large = || format!("{label} {path:?} exceeds the {} MiB limit", limit >> 20);
    if length > limit as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length as usize)
        .map_err(|_| format!("{label} {path:?} exceeds host memory"))?;
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("{label} {path:?} could not be read"))?;
    if bytes.len() > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

pub(super) fn fetch_manifest_located_with_budget(
    url: &str,
    budget: &sample_fetch::FetchBudget,
) -> Result<Vec<u8>, String> {
    budget.check()?;
    if url.starts_with("file://") {
        let path = url.trim_start_matches("file://");
        let file = std::fs::File::open(path).map_err(|error| format!("read {path}: {error}"))?;
        let mut bytes = Vec::new();
        file.take(sample_fetch::MAX_REMOTE_MANIFEST_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read {path}: {error}"))?;
        if bytes.len() > sample_fetch::MAX_REMOTE_MANIFEST_BYTES {
            return Err(format!("{path} exceeds the sample manifest size limit"));
        }
        budget.check()?;
        return Ok(bytes);
    }
    sample_fetch::fetch_manifest_with_budget(url, budget)
}

/// Read a sample cache entry of at most `limit` bytes through
/// [`open_regular_cache_entry`], so a link at its name is refused; callers
/// treat any `Err` as a miss.
pub(super) fn read_sample_cache(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let file = open_regular_cache_entry(path)?
        .ok_or_else(|| format!("read sample cache {}: not found", path.display()))?;
    let mut reader = file.take(limit as u64 + 1);
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|error| format!("read sample cache {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        let next = bytes
            .len()
            .checked_add(read)
            .ok_or_else(|| format!("{} exceeds the sample size limit", path.display()))?;
        if next > limit {
            return Err(format!("{} exceeds the sample size limit", path.display()));
        }
        bytes
            .try_reserve_exact(read)
            .map_err(|_| "sample cache exceeds host memory".to_owned())?;
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

/// Fetch a score source through the score cache when its grant may store
/// it. A local grant reads the file where it lies, and a server on this
/// machine serves a folder that can change between runs. A copy of either
/// would go stale, so both are read again each time.
pub(super) fn fetch_score_source_cached_with_budget<T>(
    cache: &ScoreCache,
    url: &str,
    access: &ScoreFetchAccess,
    kind: ScoreCacheKind,
    limit: usize,
    scope: CacheFetchScope<'_>,
    validate: impl Fn(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let stored = matches!(access, ScoreFetchAccess::Remote { .. })
        && !sample_fetch::wire_url(url)
            .is_ok_and(|parsed| sample_fetch::url_names_loopback(&parsed));
    if stored {
        return fetch_score_source_stored(cache, url, access, kind, limit, scope, validate);
    }
    scope.budget.check()?;
    let value = validate(&fetch_score_source_with_budget(
        url,
        access,
        limit,
        scope.budget,
        || {},
    )?)?;
    scope.budget.check()?;
    Ok(value)
}

/// Fetch a remote score source through the score cache, and store what the
/// network gives.
pub(super) fn fetch_score_source_stored<T>(
    cache: &ScoreCache,
    url: &str,
    access: &ScoreFetchAccess,
    kind: ScoreCacheKind,
    limit: usize,
    scope: CacheFetchScope<'_>,
    validate: impl Fn(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    use std::io::Read;

    let CacheFetchScope {
        budget,
        publication,
    } = scope;
    budget.check()?;
    let parsed = sample_fetch::wire_url(url)?;
    if !access.allows(&parsed) {
        return Err(format!("sample URL {url:?} is outside its allowed source"));
    }

    let path = cache.path(url, kind);
    if let Some(file) = cache.open(&path)? {
        budget.check()?;
        let mut bytes = Vec::new();
        if file
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .is_ok_and(|_| bytes.len() <= limit)
        {
            budget.check()?;
            match validate(&bytes) {
                Ok(value) => {
                    budget.check()?;
                    return Ok(value);
                }
                // A stored entry that no longer parses or decodes is worse
                // than no entry: it would answer every future request with the
                // same bad bytes. Drop it and go to the network ONCE.
                Err(_) => {
                    cache.remove(&path)?;
                }
            }
        } else {
            cache.remove(&path)?;
        }
    }

    // Before score-selected bytes had a dedicated namespace they shared the
    // host-trusted cache root. Keep offline renders working across the
    // transition: a valid legacy hit is copied under both quotas. The old
    // namespace is never removed during migration. If admission is full it
    // still serves this run from its original location.
    let legacy = cache_path(&cache.base, url);
    if let Some(bytes) = cache.read_legacy(&legacy, limit)?
        && let Ok(value) = validate(&bytes)
    {
        budget.check()?;
        cache.copy_legacy_with_publication(&path, &bytes, publication, budget);
        budget.check()?;
        return Ok(value);
    }

    let bytes = fetch_score_source_with_budget(url, access, limit, budget, || {})?;
    // Validate BEFORE committing, so an error page served with status 200, or
    // a truncated body, cannot become the permanent answer for this URL.
    let value = validate(&bytes)?;
    // Written through a temporary in the same directory and renamed, so a
    // reader never sees a half-written body and a crash leaves no torn entry.
    budget.check()?;
    let _ = cache.admit_with_publication(&path, &bytes, publication, budget);
    budget.check()?;
    Ok(value)
}

#[cfg(test)]
pub(super) fn fetch_score_source(
    url: &str,
    access: &ScoreFetchAccess,
    limit: usize,
) -> Result<Vec<u8>, String> {
    fetch_score_source_with_budget(
        url,
        access,
        limit,
        &sample_fetch::FetchBudget::for_one_fetch(),
        || {},
    )
}

pub(super) fn fetch_score_source_with_budget(
    url: &str,
    access: &ScoreFetchAccess,
    limit: usize,
    budget: &sample_fetch::FetchBudget,
    before_local_open: impl FnOnce(),
) -> Result<Vec<u8>, String> {
    use std::io::Read;

    budget.check()?;
    match access {
        ScoreFetchAccess::Local { root } => {
            let parsed = Url::parse(url)
                .map_err(|error| format!("invalid local sample URL {url:?}: {error}"))?;
            if parsed.scheme() != "file" {
                return Err(format!("local sample URL {url:?} is not a file URL"));
            }
            let path = parsed
                .to_file_path()
                .map_err(|_| format!("local sample URL {url:?} is not a valid file path"))?;
            let (file, len) = root.open_score_sample_with(&path, before_local_open)?;
            if len > limit as u64 {
                // A sound or a video past its own ceiling says which
                // setting raises it.
                let own = FileLimit::of(url);
                return Err(if own.bytes == limit {
                    own.refusal(Some(len))
                } else {
                    format!("{} exceeds the sample size limit", path.display())
                });
            }
            // The length is known and inside the limit: one allocation,
            // not a buffer that doubles on the way.
            let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0).saturating_add(1));
            file.take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| format!("read {}: {error}", path.display()))?;
            if bytes.len() > limit {
                return Err(format!("{} exceeds the sample size limit", path.display()));
            }
            budget.check()?;
            Ok(bytes)
        }
        ScoreFetchAccess::Withdrawn => Err(format!("{url}: its source was turned off")),
        ScoreFetchAccess::Remote { .. } => {
            let mut current = sample_fetch::wire_url(url)?;
            for redirects in 0..=5 {
                budget.check()?;
                if !access.allows(&current) {
                    return Err(format!(
                        "sample URL {current:?} is outside its allowed source"
                    ));
                }
                // The guarded agent, not a bare one: the source check above is
                // text, and says nothing about the address the name resolves
                // to. An allowed name can still point at a private target,
                // and can point somewhere different on the next lookup.
                let response = sample_fetch::guarded_single_hop_get(&current, budget)?;
                if (300..400).contains(&response.status()) {
                    if redirects == 5 {
                        return Err(format!("GET {url}: too many redirects"));
                    }
                    let location = response
                        .header("Location")
                        .ok_or_else(|| format!("GET {current}: redirect has no Location header"))?;
                    let next = current.join(location).map_err(|error| {
                        format!("GET {current}: invalid redirect target: {error}")
                    })?;
                    if !access.allows(&next) {
                        return Err(format!(
                            "GET {current}: redirect target {} is not an allowed sample source",
                            next.origin().ascii_serialization()
                        ));
                    }
                    current = next;
                    continue;
                }
                let mut bytes = Vec::new();
                budget
                    .body(response)
                    .take(limit as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| format!("read {current}: {error}"))?;
                budget.check()?;
                if bytes.len() > limit {
                    return Err(format!("{current} exceeds the sample size limit"));
                }
                return Ok(bytes);
            }
            unreachable!("redirect loop returns on success or refusal")
        }
    }
}

impl Shorthand {
    /// What follows this shorthand in `source`, or `None` when the row is
    /// not what was written.
    ///
    /// Prefixes without a trailing separator need a boundary check so
    /// `shabda/speechify` is not mistaken for `shabda/speech`.
    pub(super) fn read<'a>(&self, source: &'a str) -> Option<&'a str> {
        let rest = source.strip_prefix(self.prefix)?;
        if self.prefix.ends_with(':') || rest.is_empty() {
            return Some(rest);
        }
        rest.starts_with([':', '/']).then_some(rest)
    }
}

/// Whether `spec` names a local filesystem folder or `local:` / `file:` source
/// that remote peers in a shared room cannot load.
pub fn is_local_folder_spec(spec: &str) -> bool {
    let trimmed = spec.trim_ascii();
    trimmed.to_ascii_lowercase().starts_with("file:")
        || matches!(read_source(trimmed, ""), SampleSource::LocalFolder(_))
        || source_is_local(trimmed)
        || Url::parse(trimmed).is_ok_and(|url| crate::sample_fetch::url_names_loopback(&url))
}

/// Read a source string the way every caller needs it: spellings resolved
/// first, then either a folder or a URL. `subpath` is what a `github:`
/// shorthand asks for - the manifest name when a map is being fetched, and
/// nothing when the answer is a base for other paths to hang off.
pub(super) fn read_source(source: &str, subpath: &str) -> SampleSource {
    let mut source = repo_page_source(source).unwrap_or_else(|| source.to_owned());
    // A spelling can expand into another spelling - `bubo:` expands into
    // `github:` - so this walks. Bounded by the table's own length: a row
    // added in a cycle must not hang the score that named it.
    for _ in 0..SHORTHANDS.len() {
        // Longest match, so a row cannot be shadowed by a shorter one that
        // happens to be written above it.
        let Some((found, rest)) = SHORTHANDS
            .iter()
            .filter_map(|shorthand| shorthand.read(&source).map(|rest| (shorthand, rest)))
            .max_by_key(|(shorthand, _)| shorthand.prefix.len())
        else {
            break;
        };
        // A folder's text is its callers' to trim. An address is trimmed
        // here, what a shorthand expands and the plain URL below alike: the
        // newline that ends a multi-line template literal would otherwise
        // land inside every address built from it - a shorthand's path, or
        // each file a base is joined to.
        let trimmed_rest = rest.trim_ascii();
        match found.kind {
            ShorthandKind::LocalFolder => return SampleSource::LocalFolder(rest.to_owned()),
            ShorthandKind::GitHub => return SampleSource::Url(github_path(trimmed_rest, subpath)),
            ShorthandKind::Speech {
                pattern,
                language,
                gender,
            } => return SampleSource::Url(speech_path(trimmed_rest, pattern, language, gender)),
            ShorthandKind::Spelling(pattern) => source = pattern.replace("{}", trimmed_rest),
        }
    }
    SampleSource::Url(source.trim_ascii().to_owned())
}

/// `[/<language>/<gender>]:<words>` - what shabda's speech form says after
/// its prefix.
///
/// Language and gender are optional and positional, language first. A colon
/// separates settings from words; without one, the entire input is words.
fn speech_path(rest: &str, pattern: &str, language: &str, gender: &str) -> String {
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    // Only the first colon separates settings from words, preserving word
    // counts such as `hello:2` on the right.
    let (params, words) = match rest.split_once(':') {
        Some((params, words)) => (params, words),
        None => ("", rest),
    };
    let mut parts = params.split('/').filter(|part| !part.is_empty());
    let language = parts.next().unwrap_or(language);
    // A language without a gender still uses the shorthand's default voice.
    let gender = parts.next().unwrap_or(gender);
    pattern
        .replace("{words}", words)
        .replace("{language}", language)
        .replace("{gender}", gender)
}

/// A repository page in [`REPO_PAGES`] as the shorthand that reads it.
///
/// The repository itself, a folder in it (`tree/<branch>/<dir>`) and a file
/// in it (`blob/` or `raw/`) map to `<shorthand>user/repo[/branch[/path]]`.
/// Anything else, such as an issue page or a URL with a login or a port,
/// is `None` and is fetched as written.
pub(super) fn repo_page_source(source: &str) -> Option<String> {
    let url = Url::parse(source.trim_ascii()).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let page = REPO_PAGES.iter().find(|page| page.host == host)?;
    let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
    let user = segments.next()?;
    let repo = segments.next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let mut path = vec![user, repo];
    match segments.next() {
        None => {}
        Some(kind @ ("tree" | "blob" | "raw")) => {
            let start = path.len();
            path.extend(segments);
            // The branch is what these pages name first, and a file page
            // reads only when the file is a map.
            let names_a_map = path
                .last()
                .is_some_and(|name| name.to_ascii_lowercase().ends_with(".json"));
            if path.len() == start || (kind != "tree" && !names_a_map) {
                return None;
            }
        }
        Some(_) => return None,
    }
    Some(format!("{}{}", page.shorthand, path.join("/")))
}

/// `user[/repo[/branch[/path]]]` under raw.githubusercontent. A path that
/// names a `.json` file is the map itself, so `subpath` is not added to it.
fn github_path(path: &str, subpath: &str) -> String {
    let path = path.strip_suffix('/').unwrap_or(path);
    let mut components = path.split('/');
    let user = components.next().unwrap_or("");
    let repo = components.next().unwrap_or("samples");
    let branch = components.next().unwrap_or("main");
    let mut other: Vec<&str> = components.collect();
    let names_a_map = other
        .last()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".json"));
    if !names_a_map {
        other.push(subpath);
    }
    format!(
        "https://raw.githubusercontent.com/{user}/{repo}/{branch}/{}",
        other.join("/")
    )
}

impl SampleScanLimits {
    pub(crate) const DEFAULT: Self = Self {
        examined_entries: MAX_SAMPLE_SCAN_ENTRIES,
        manifest_entries: MAX_SAMPLE_MANIFEST_ENTRIES,
        manifest_bytes: MAX_SAMPLE_MANIFEST_BYTES,
        working_bytes: MAX_SAMPLE_SCAN_WORK_BYTES,
    };
}

impl SampleFolderScanError {
    pub(crate) fn is_limit(&self) -> bool {
        matches!(self, Self::Limit { .. })
    }
}

impl std::fmt::Display for SampleFolderScanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) | Self::Empty(message) => formatter.write_str(message),
            // What a player can do about it, not only what the scanner
            // counted. A library of fifty thousand files is an ordinary
            // thing to own, and the row used to say only that some number
            // had been passed.
            Self::Limit { resource, limit } => {
                write!(
                    formatter,
                    "local samples: {resource} passed its limit of {limit} - import the \
                     subfolders separately, or a folder further in"
                )
            }
        }
    }
}

/// The directory a relative sample path is resolved against.
///
/// The last slash is the cut only when the URL has a path. A bare origin
/// such as `http://localhost:5432`, which the sample server gives, has its
/// last slash inside `http://`, and a cut there gives the base `http:/`.
pub(super) fn base_url(url: &str) -> String {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    match after_scheme.find('/') {
        // No path at all: the origin itself is the directory.
        None => format!("{url}/"),
        Some(_) => match url.rfind('/') {
            Some(cut) => url[..=cut].to_owned(),
            None => format!("{url}/"),
        },
    }
}

/// Whether a url points at a sample server on this machine.
///
/// `@strudel/sampler` defaults to port 5432, but the port is configurable and
/// the host is what actually identifies it: nothing on localhost is a CDN, and
/// a failed fetch there means the server is not running rather than the
/// network being down.
pub(super) fn is_local_sampler(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    rest.starts_with("localhost")
        || rest.starts_with("127.0.0.1")
        || rest.starts_with("[::1]")
        || rest.starts_with("0.0.0.0")
}

/// A base may itself be a shorthand (processSampleMap).
pub(super) fn expand_base(base: &str) -> String {
    match read_source(base, "") {
        SampleSource::Url(url) => url,
        // A base is a prefix the entries hang off, not a folder to scan, so
        // a `local:` base is handed back as it was written.
        SampleSource::LocalFolder(rest) => format!("local:{rest}"),
    }
}

pub(super) fn join_url(base: &str, entry: &str) -> String {
    if entry.starts_with("http://") || entry.starts_with("https://") {
        return entry.to_owned();
    }
    let entry = repair_vcsl_relative(base, entry);
    // `@strudel/sampler` writes its paths with a leading slash and its callers
    // hand over a base with a trailing one, so a naive concatenation doubles
    // the separator. Harmless over HTTP, wrong for a `file://` path.
    if base.ends_with('/') && entry.starts_with('/') {
        return format!("{base}{}", entry.trim_start_matches('/'));
    }
    format!("{base}{entry}")
}

/// The pinned VCSL map omits the `Membranophones/` parent on a handful of
/// Tom 1 Mallet paths, so those URLs 404 forever and a pack's row can never
/// reach a full cache. Put the parent back when the base is VCSL's.
fn repair_vcsl_relative<'a>(base: &str, entry: &'a str) -> std::borrow::Cow<'a, str> {
    let base_l = base.to_ascii_lowercase();
    if !base_l.contains("/vcsl/") && !base_l.ends_with("/vcsl") {
        return std::borrow::Cow::Borrowed(entry);
    }
    let broken = entry.starts_with("Struck%20Membranophones/")
        || entry.starts_with("Struck Membranophones/");
    if broken {
        std::borrow::Cow::Owned(format!("Membranophones/{entry}"))
    } else {
        std::borrow::Cow::Borrowed(entry)
    }
}

/// The separators a `local:` path is split on. Windows also takes `\\`.
pub(super) const LOCAL_PATH_SEPARATORS: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };

/// The named parts of a `local:` path, without empty and `.` parts, so
/// `kits//808/./q.json/` is `kits`, `808`, `q.json`.
pub(super) fn local_path_parts(path: &str) -> impl Iterator<Item = &str> {
    path.split(LOCAL_PATH_SEPARATORS)
        .filter(|part| !part.is_empty() && *part != ".")
}

/// Whether a map entry is a whole web address. Schemes ignore case.
fn is_web_address(entry: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| {
        entry
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// What the relative entries of a map hang off.
#[derive(Clone, Copy)]
pub(super) enum EntryBase<'a> {
    /// An address prefix such as `https://example.com/kits/`.
    Web(&'a str),
    /// A folder beneath the local root, for a map read from that root.
    /// Only a map read with `local:` gets one, so a fetched map never
    /// reaches local files.
    Local(&'a str),
}

fn approve_score_url(
    base: EntryBase<'_>,
    file: &str,
    access: &ScoreSampleAccess,
    sources: &mut Vec<(Arc<str>, ScoreFetchAccess)>,
) -> Result<Arc<str>, String> {
    if sources.len() >= MAX_SCORE_SAMPLE_FILES {
        return Err(format!(
            "samples() map exceeds the {MAX_SCORE_SAMPLE_FILES}-file limit"
        ));
    }
    sources
        .try_reserve(1)
        .map_err(|_| "not enough host memory for sample sources".to_owned())?;
    let (url, source_access) = match base {
        EntryBase::Local(folder) if !is_web_address(file) => access.approve_local(folder, file)?,
        EntryBase::Local(_) => access.approve_remote(file)?,
        EntryBase::Web(base) => access.approve_remote(&join_url(base, file))?,
    };
    sources.push((url.clone(), source_access));
    Ok(url)
}

pub(super) fn parse_score_bank(
    entry: &serde_json::Value,
    base: EntryBase<'_>,
    access: &ScoreSampleAccess,
    sources: &mut Vec<(Arc<str>, ScoreFetchAccess)>,
) -> Result<Option<Bank>, String> {
    match entry {
        serde_json::Value::String(file) => Ok(Some(Bank::Array(vec![approve_score_url(
            base, file, access, sources,
        )?]))),
        serde_json::Value::Array(files) => {
            let count = files.iter().filter(|file| file.is_string()).count();
            if sources.len().saturating_add(count) > MAX_SCORE_SAMPLE_FILES {
                return Err(format!(
                    "samples() map exceeds the {MAX_SCORE_SAMPLE_FILES}-file limit"
                ));
            }
            let mut urls = Vec::new();
            urls.try_reserve(count)
                .map_err(|_| "not enough host memory for sample URLs".to_owned())?;
            for file in files.iter().filter_map(serde_json::Value::as_str) {
                urls.push(approve_score_url(base, file, access, sources)?);
            }
            Ok((!urls.is_empty()).then_some(Bank::Array(urls)))
        }
        serde_json::Value::Object(keys) => {
            if keys.len() > SAMPLE_BANK_CAPACITY - 1 {
                return Err(format!(
                    "samples() note map exceeds the {}-entry limit",
                    SAMPLE_BANK_CAPACITY - 1
                ));
            }
            let mut notes = Vec::new();
            notes
                .try_reserve(keys.len())
                .map_err(|_| "not enough host memory for sample notes".to_owned())?;
            for (key, files) in keys {
                if key.starts_with('_') {
                    continue;
                }
                let Some(midi) = rustel_core::util::note_to_midi(key, 3).ok() else {
                    return Ok(None);
                };
                let mut urls = Vec::new();
                match files {
                    serde_json::Value::String(file) => {
                        urls.push(approve_score_url(base, file, access, sources)?);
                    }
                    serde_json::Value::Array(files) => {
                        let count = files.iter().filter(|file| file.is_string()).count();
                        if sources.len().saturating_add(count) > MAX_SCORE_SAMPLE_FILES {
                            return Err(format!(
                                "samples() map exceeds the {MAX_SCORE_SAMPLE_FILES}-file limit"
                            ));
                        }
                        urls.try_reserve(count)
                            .map_err(|_| "not enough host memory for sample URLs".to_owned())?;
                        for file in files.iter().filter_map(serde_json::Value::as_str) {
                            urls.push(approve_score_url(base, file, access, sources)?);
                        }
                    }
                    _ => return Ok(None),
                }
                if midi.is_nan() || urls.is_empty() {
                    return Ok(None);
                }
                notes.push((midi, urls));
            }
            Ok((!notes.is_empty()).then_some(Bank::Notes(notes)))
        }
        _ => Ok(None),
    }
}

/// `getSoundIndex(n, numSounds)` - round, NaN falls back to 0, euclid wrap.
/// An empty list wraps to 0 rather than dividing by zero; a caller that
/// indexes with the result has to check for emptiness itself.
pub(crate) fn sound_index(n: f64, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let n = if n.is_nan() { 0.0 } else { n };
    let rounded = crate::samples::js_round(n) as i64;
    rounded.rem_euclid(len as i64) as usize
}

/// `Math.round`: floor(x + 0.5), including negative halves.
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Every registered name also answers to itself lowercased.
///
/// A bank name in the catalogue has mixed case, such as `RolandMC303`, and a
/// score can write it in another case: `.bank('Rolandmc303')` names the same
/// bank. Aliases are registered lowercased and match in any case. This
/// function gives the canonical names the same behaviour.
///
/// The lowercase key is registered, so the exact lookup stays one hash of
/// the given name. Existing keys are never overwritten, so of two banks
/// that differ only by case, the first registered keeps the key.
pub(super) fn expand_case_insensitive(banks: &mut HashMap<String, Bank>) {
    let lowered: Vec<(String, Bank)> = banks
        .iter()
        .filter(|(key, _)| key.chars().any(char::is_uppercase))
        .map(|(key, bank)| (key.to_lowercase(), Bank::clone(bank)))
        .collect();
    for (key, bank) in lowered {
        banks.entry(key).or_insert(bank);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tried address says what it loaded in words a player reads.
    /// A refusal names the folder of the refused file once, for every clone
    /// of the policy, and allowing that folder lets the same URL through.
    #[test]
    fn refused_sources_are_noted_once_and_allowing_one_clears_the_refusal() {
        let mut access = ScoreSampleAccess::denied();
        access.permit_builtin_sources();
        let clone = access.clone();
        for url in [
            "http://samples.example/a.json",
            "http://samples.example/b.json",
            "https://127.0.0.1/kit.json",
            "https://cdn.public.example/kits/808/kit.json",
        ] {
            assert!(clone.approve_remote(url).is_err(), "{url}");
        }
        assert!(
            access
                .approve_remote("https://raw.githubusercontent.com/a/b/main/strudel.json")
                .is_ok()
        );
        assert_eq!(
            access.take_refused_sources(),
            [
                "http://samples.example",
                "127.0.0.1/",
                "cdn.public.example/kits/808/"
            ]
        );
        assert!(access.take_refused_sources().is_empty(), "taken once");

        access
            .permit_source("http://samples.example")
            .expect("an address");
        assert!(
            access
                .approve_remote("http://samples.example/a.json")
                .is_ok()
        );
        assert_eq!(
            access.source_for("https://cdn.strudel.b-cdn.net/x.wav"),
            Ok(Some(&SourceRule::parse("strudel.b-cdn.net").unwrap()))
        );
        assert!(
            access.take_refused_sources().is_empty(),
            "asking notes nothing"
        );

        // `local:` files with no folder chosen are noted as such.
        assert!(access.preapprove_effect("\"local:kit\"").is_err());
        assert_eq!(access.take_refused_sources(), [LOCAL_FILES]);
    }

    #[cfg(test)]
    mod base_url_tests {
        use super::{
            GITHUB_SAMPLE_MANIFEST, SHORTHANDS, SampleSource, base_url, expand_base, read_source,
        };

        /// Every shorthand goes through the one table, and a spelling that
        /// expands into another shorthand is followed.
        #[test]
        fn the_table_is_the_only_place_a_shorthand_is_known() {
            let url = |source: &str| match read_source(source, GITHUB_SAMPLE_MANIFEST) {
                SampleSource::Url(url) => url,
                SampleSource::LocalFolder(rest) => panic!("{source} read as the folder {rest:?}"),
            };
            assert_eq!(
                url("github:user/repo"),
                "https://raw.githubusercontent.com/user/repo/main/strudel.json"
            );
            // bubo: is a spelling of github:, and the walk follows it.
            assert_eq!(url("bubo:drum"), url("github:Bubobubobubobubo/dough-drum"));
            // A URL is not a shorthand, and neither is an unknown prefix: both
            // are handed back to be fetched, not rewritten.
            assert_eq!(
                url("https://example.com/map.json"),
                "https://example.com/map.json"
            );
            assert_eq!(url("nosuch:thing"), "nosuch:thing");
            assert!(matches!(
                read_source("local: kit ", GITHUB_SAMPLE_MANIFEST),
                SampleSource::LocalFolder(rest) if rest == " kit "
            ));
            // A base wants the folder, not the manifest, and a local base is
            // a prefix rather than a folder to scan.
            assert_eq!(
                expand_base("github:user/repo"),
                "https://raw.githubusercontent.com/user/repo/main/"
            );
            assert_eq!(expand_base("local:kit"), "local:kit");

            // shabda finds sounds by word. The plain form substitutes; nothing
            // is escaped, because the comma and the colon in `bass:2,kick` are
            // the service's own grammar.
            assert_eq!(
                url("shabda:bass,kick"),
                "https://shabda.ndre.gr/bass,kick.json?strudel=1"
            );

            // The speech form has a grammar instead: `[/language/gender]:words`,
            // both optional, language first.
            assert_eq!(
                url("shabda/speech/en-US/m:music,vocode"),
                "https://shabda.ndre.gr/speech/music,vocode.json\
             ?gender=m&language=en-US&strudel=1"
            );
            assert_eq!(
                url("shabda/speech:hello"),
                "https://shabda.ndre.gr/speech/hello.json?gender=f&language=en-GB&strudel=1",
                "no parameters is the row's own default voice"
            );
            assert_eq!(
                url("shabda/speech/de-DE:wort"),
                "https://shabda.ndre.gr/speech/wort.json?gender=f&language=de-DE&strudel=1",
                "a language with no gender beside it keeps the default gender; \
             upstream sends the word `undefined` here and gets another file"
            );
            // Only the first colon divides settings from words, so a count
            // stays with the word it belongs to.
            assert_eq!(
                url("shabda/speech:hello:2"),
                "https://shabda.ndre.gr/speech/hello:2.json?gender=f&language=en-GB&strudel=1"
            );
            // The boundary is checked, so a longer word beginning with the
            // prefix is not read as the prefix and a stray language.
            assert_eq!(url("shabda/speechify:x"), "shabda/speechify:x");

            assert_eq!(SHORTHANDS.len(), 5, "a new shorthand is a row, and a test");
        }

        /// A repository page reads as the `github:` shorthand, so both
        /// spellings fetch the same map.
        #[test]
        fn a_repository_page_reads_as_its_shorthand() {
            let url = |source: &str| match read_source(source, GITHUB_SAMPLE_MANIFEST) {
                SampleSource::Url(url) => url,
                SampleSource::LocalFolder(rest) => panic!("{source} read as the folder {rest:?}"),
            };
            let repo = url("github:terefang/strudel-tunes");
            assert_eq!(
                repo,
                "https://raw.githubusercontent.com/terefang/strudel-tunes/main/strudel.json"
            );
            for page in [
                "https://github.com/terefang/strudel-tunes",
                "https://github.com/terefang/strudel-tunes/",
                "https://www.github.com/terefang/strudel-tunes.git",
                "http://github.com/terefang/strudel-tunes?tab=readme#top",
                " https://github.com/terefang/strudel-tunes\n",
            ] {
                assert_eq!(url(page), repo, "{page}");
            }
            assert_eq!(
                url("https://github.com/me/kit/tree/dev/drums"),
                "https://raw.githubusercontent.com/me/kit/dev/drums/strudel.json"
            );
            assert_eq!(
                url("https://github.com/me/kit/blob/dev/maps/mine.json"),
                "https://raw.githubusercontent.com/me/kit/dev/maps/mine.json"
            );
            assert_eq!(
                url("github:me/kit/dev/maps/mine.json"),
                "https://raw.githubusercontent.com/me/kit/dev/maps/mine.json",
                "a shorthand naming a map is that map"
            );
            // A base is the folder, from either spelling.
            assert_eq!(
                expand_base("https://github.com/me/kit"),
                expand_base("github:me/kit")
            );
            // Pages that are not a repository, and URLs with a login or a
            // port, are fetched as written.
            for other in [
                "https://github.com/me",
                "https://github.com/me/kit/issues/1",
                "https://github.com/me/kit/tree",
                "https://github.com/me/kit/blob/main/README.md",
                "https://user@github.com/me/kit",
                "https://github.com:8443/me/kit",
                "https://example.com/me/kit",
                "ftp://github.com/me/kit",
            ] {
                assert_eq!(url(other), other.trim_ascii(), "{other}");
            }
        }

        #[test]
        fn a_bare_origin_is_its_own_directory() {
            // What `samples('http://localhost:5432')` and the sample server give.
            assert_eq!(base_url("http://localhost:5432"), "http://localhost:5432/");
            assert_eq!(base_url("http://127.0.0.1:5432"), "http://127.0.0.1:5432/");
        }
    }

    /// A hidden Hydra file is refused for being hidden, and a path that
    /// climbs out is refused for its `..`.
    #[cfg(feature = "hydra")]
    #[test]
    fn a_hidden_media_file_is_refused_for_being_hidden() {
        let folder = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir(folder.path().join("media")).expect("media folder");
        std::fs::write(folder.path().join("media/.hid.png"), b"png").expect("hidden file");
        let root = crate::sample_server::ServedRoot::open(folder.path()).expect("root");
        let image = sample_fetch::HydraMedia::Image;
        let hidden = read_local_media(&root, "media/.hid.png", image).unwrap_err();
        assert!(hidden.contains("names a hidden entry"), "{hidden}");
        assert!(!hidden.contains("`..`"), "{hidden}");
        for climbing in ["../x.png", "../.hid.png", "/.hid.png"] {
            let refused = read_local_media(&root, climbing, image).unwrap_err();
            assert!(refused.contains("without `..`"), "{climbing}: {refused}");
        }
    }
}
