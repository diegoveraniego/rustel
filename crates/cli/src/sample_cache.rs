use super::*;

/// The packs `samples cache` works on, resolved from the names a user gave.
///
/// Matching is case-insensitive on any substring, the way `midi-list` ports
/// and device names match: the pin carries CDN directory names a person
/// should not have to type in full. An unknown name says so and lists what
/// there was to pick from rather than quietly caching nothing.
fn resolve_packs(
    requested: &[String],
) -> Result<Vec<rustel_runtime::samples::DefaultSource>, String> {
    let all = rustel_runtime::samples::SampleLibrary::default_sources();
    if requested.is_empty() {
        return Ok(all.to_vec());
    }
    let mut found = Vec::new();
    for request in requested {
        let needle = request.to_lowercase();
        let matches: Vec<&rustel_runtime::samples::DefaultSource> = all
            .iter()
            .filter(|pack| pack.name.to_lowercase().contains(&needle))
            .collect();
        match matches.len() {
            0 => {
                let known = all
                    .iter()
                    .map(|pack| pack.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "no pack matches {request:?}: the shipped packs are {known}"
                ));
            }
            1 => {}
            _ => {
                // The first match wins, as a substring search on a shorter
                // name does elsewhere; say the choice rather than leave it
                // to be discovered from the output.
                let names = matches
                    .iter()
                    .map(|pack| pack.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let selected = &matches[0].name;
                notice(
                    serde_json::json!({ "samples_cache_selection": {
                        "request": request, "matches": names, "selected": selected,
                    } }),
                    || format!("{request:?} matches several packs ({names}); caching {selected}"),
                );
            }
        }
        // Two requests can name one pack, as `pi` and `piano` do: it is
        // listed once.
        let selected = matches[0];
        if !found
            .iter()
            .any(|pack: &rustel_runtime::samples::DefaultSource| pack.name == selected.name)
        {
            found.push(selected.clone());
        }
    }
    Ok(found)
}

fn parse_sound_category(input: &str) -> Result<rustel_runtime::samples::SoundCategory, String> {
    let needle = input.trim().to_ascii_lowercase();
    for category in rustel_runtime::samples::SoundCategory::ALL {
        if category.label() == needle {
            return Ok(category);
        }
    }
    let known = rustel_runtime::samples::SoundCategory::ALL
        .iter()
        .map(|category| category.label())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "unknown sample category {input:?}: valid categories are {known}"
    ))
}

pub(super) fn apply_manifest_wait_timeout(
    catalogue: &mut rustel_runtime::samples::SampleCatalogue,
    timed_out: bool,
) {
    if !timed_out {
        return;
    }
    const TIMEOUT_REASON: &str = "timed out waiting for manifest";
    for pack in &mut catalogue.packs {
        if pack.manifest_state == rustel_runtime::samples::ManifestState::Loading {
            pack.manifest_error = Some(TIMEOUT_REASON.to_owned());
        }
    }
    for warning in &mut catalogue.warnings {
        if let Some(prefix) = warning.strip_suffix(": manifest is still loading") {
            *warning = format!("{prefix}: {TIMEOUT_REASON}");
        } else if let Some(prefix) = warning.strip_suffix(": alias manifest is still loading") {
            *warning = format!("{prefix}: timed out waiting for alias manifest");
        }
    }
    if catalogue.complete {
        catalogue.complete = false;
        catalogue.warnings.push(TIMEOUT_REASON.to_owned());
    }
}

pub(super) fn filter_samples_catalogue(
    catalogue: &mut rustel_runtime::samples::SampleCatalogue,
    requested_packs: &[String],
    wanted_category: Option<rustel_runtime::samples::SoundCategory>,
    cached_only: bool,
    has_sources: bool,
) {
    if has_sources && !requested_packs.is_empty() {
        let needles: Vec<String> = requested_packs
            .iter()
            .map(|pack| pack.to_lowercase())
            .collect();
        catalogue.sounds.retain(|sound| {
            let lower = sound.pack.to_lowercase();
            needles.iter().any(|needle| lower.contains(needle))
        });
    }
    if let Some(wanted) = wanted_category {
        catalogue.sounds.retain(|sound| sound.category == wanted);
    }
    if cached_only {
        catalogue.sounds.retain(|sound| sound.cached_files > 0);
    }

    // Keep pack summaries aligned with any sound-level filter while leaving
    // `catalogue.complete` and `catalogue.warnings` untouched.
    let filtered =
        wanted_category.is_some() || cached_only || (has_sources && !requested_packs.is_empty());
    if filtered {
        let mut totals: std::collections::HashMap<&str, (usize, usize, usize, u64)> =
            std::collections::HashMap::new();
        for sound in &catalogue.sounds {
            let entry = totals.entry(sound.pack.as_str()).or_default();
            entry.0 += 1;
            entry.1 += sound.files;
            entry.2 += sound.cached_files;
            entry.3 = entry.3.saturating_add(sound.cached_bytes);
        }
        catalogue.packs.retain_mut(|pack| {
            let Some(&(sounds, files, cached_files, cached_bytes)) = totals.get(pack.pack.as_str())
            else {
                return false;
            };
            pack.sounds = sounds;
            pack.files = files;
            pack.cached_files = cached_files;
            pack.cached_bytes = cached_bytes;
            pack.cache_state =
                rustel_runtime::samples::CacheState::from_counts(cached_files, files);
            sounds > 0
        });
    }
}

pub(super) fn samples_list_json_snapshot(
    catalogue: &rustel_runtime::samples::SampleCatalogue,
    sample_cache: &std::path::Path,
) -> serde_json::Value {
    let packs_json: Vec<serde_json::Value> = catalogue
        .packs
        .iter()
        .map(|pack| {
            serde_json::json!({
                "pack": pack.pack,
                "category": pack.category.label(),
                "source": pack.source,
                "shortcut": pack.shortcut,
                "import": pack.import,
                "built_in": pack.built_in,
                "sounds": pack.sounds,
                "files": pack.files,
                "cached_files": pack.cached_files,
                "cached_bytes": pack.cached_bytes,
                "cache_state": pack.cache_state.label(),
                "manifest_state": pack.manifest_state.label(),
                "manifest_error": pack.manifest_error,
            })
        })
        .collect();
    let sounds_json: Vec<serde_json::Value> = catalogue
        .sounds
        .iter()
        .map(|sound| {
            let mut object = serde_json::json!({
                "pack": sound.pack,
                "sound": sound.sound,
                "variants": sound.variants,
                "files": sound.files,
                "pitched": sound.pitched,
                "category": sound.category.label(),
                "origin": sound.origin.label(),
                "source": sound.source,
                "shortcut": sound.shortcut,
                "import": sound.import,
                "cached_files": sound.cached_files,
                "cached_bytes": sound.cached_bytes,
                "cache_state": sound.cache_state.label(),
            });
            if !sound.variant_names.is_empty() {
                object["variant_names"] = serde_json::json!(sound.variant_names);
            }
            object
        })
        .collect();
    serde_json::json!({
        "version": 1,
        "complete": catalogue.complete,
        "warnings": catalogue.warnings,
        "sample_cache": sample_cache.display().to_string(),
        "packs": packs_json,
        "sounds": sounds_json,
    })
}

pub(super) fn format_samples_list_text(
    catalogue: &rustel_runtime::samples::SampleCatalogue,
    on: bool,
) -> (Vec<String>, Vec<String>) {
    use rustel_runtime::samples::ManifestState;

    let mut lines = Vec::new();
    let warnings: Vec<String> = catalogue
        .warnings
        .iter()
        .map(|warning| format!("warning: {}", style::safe_source(warning)))
        .collect();
    let has_incomplete_packs = catalogue
        .packs
        .iter()
        .any(|pack| pack.manifest_state != ManifestState::Ready);
    if catalogue.sounds.is_empty() && !has_incomplete_packs {
        lines.push(style::dim(on, "No matching sounds."));
        return (lines, warnings);
    }

    let mut sounds_by_pack: std::collections::HashMap<
        &str,
        Vec<&rustel_runtime::samples::SampleCatalogueSound>,
    > = std::collections::HashMap::new();
    for sound in &catalogue.sounds {
        sounds_by_pack
            .entry(sound.pack.as_str())
            .or_default()
            .push(sound);
    }
    for (index, pack) in catalogue.packs.iter().enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        let manifest_note = match pack.manifest_state {
            ManifestState::Ready => String::new(),
            ManifestState::Loading => format!("  {}", style::yellow(on, "manifest loading")),
            ManifestState::Failed => format!("  {}", style::yellow(on, "manifest failed")),
        };
        lines.push(format!(
            "{}  [{}]  {} sound(s)  {}/{} files  {}{}",
            style::bold(on, &style::safe_source(&pack.pack)),
            pack.category.label(),
            pack.sounds,
            pack.cached_files,
            pack.files,
            pack.cache_state.label(),
            manifest_note,
        ));
        if let Some(error) = &pack.manifest_error {
            lines.push(format!(
                "  {}",
                style::yellow(
                    on,
                    &format!("manifest error: {}", style::safe_source(error))
                )
            ));
        }
        if let Some(import) = &pack.import {
            lines.push(format!(
                "  {}",
                style::dim(on, &format!("import: {}", style::safe_source(import)))
            ));
        } else if let Some(shortcut) = &pack.shortcut {
            lines.push(format!(
                "  {}",
                style::dim(on, &format!("shortcut: {}", style::safe_source(shortcut)))
            ));
        }
        if let Some(entries) = sounds_by_pack.get(pack.pack.as_str()) {
            for entry in entries {
                let kind = if entry.pitched { "pitched" } else { "variants" };
                lines.push(format!(
                    "  {:<28} {:>3} {:<8} {:>4}/{:<4} {:<8}",
                    style::safe_source(&entry.sound),
                    entry.variants,
                    kind,
                    entry.cached_files,
                    entry.files,
                    entry.cache_state.label(),
                ));
            }
        }
    }
    (lines, warnings)
}

/// `rustel samples list`: emit a machine-readable or human-readable catalogue
/// of sample packs, sounds, variant counts, import hints, and cache states.
pub(super) fn run_samples_list(
    requested_packs: &[String],
    category: Option<&str>,
    cached_only: bool,
    sources: &[String],
    sample_access: &SampleAccessArgs,
    json: bool,
) -> Result<(), RuntimeError> {
    let wanted_category = category
        .map(parse_sound_category)
        .transpose()
        .map_err(RuntimeError::Message)?;

    let mut catalogue = if !sources.is_empty() {
        let access =
            with_sample_access(SessionConfig::default(), sample_access)?.score_sample_access;
        let library = rustel_runtime::samples::SampleLibrary::load_for_sources(
            sources,
            &access,
            std::time::Duration::from_secs(30),
            || interrupted_by().is_some(),
        )
        .map_err(|error| {
            if interrupted_by().is_some() {
                RuntimeError::Cancelled
            } else {
                RuntimeError::Message(error)
            }
        })?;
        library.detailed_catalogue(Some(&[]))
    } else {
        let packs = resolve_packs(requested_packs).map_err(RuntimeError::Message)?;
        let selected_names: Vec<&str> = packs.iter().map(|pack| pack.name.as_str()).collect();
        let library = rustel_runtime::samples::SampleLibrary::load_default_sources_async(
            (!requested_packs.is_empty()).then_some(selected_names.as_slice()),
        )
        .map_err(|error| {
            RuntimeError::Message(format!("the sample library could not start: {error}"))
        })?;
        library.set_direct_diagnostic_logging(false);
        library.wait_until_idle_cancellable(std::time::Duration::from_secs(30), || {
            interrupted_by().is_some()
        });
        if interrupted_by().is_some() {
            return Err(RuntimeError::Cancelled);
        }
        let timed_out = library.manifests_pending() > 0;
        let mut catalogue = library.detailed_catalogue(Some(&packs));
        apply_manifest_wait_timeout(&mut catalogue, timed_out);
        catalogue
    };

    filter_samples_catalogue(
        &mut catalogue,
        requested_packs,
        wanted_category,
        cached_only,
        !sources.is_empty(),
    );

    if json {
        let snapshot = samples_list_json_snapshot(&catalogue, &sample_cache_dir());
        outln!(
            "{}",
            serde_json::to_string_pretty(&snapshot).map_err(json_err)?
        );
        return Ok(());
    }

    let (lines, warnings) = format_samples_list_text(&catalogue, style::stdout_on());
    for line in lines {
        outln!("{line}");
    }
    if !quiet_asked() {
        let err_on = style::stderr_on();
        for warning in warnings {
            eprintln!("{}", style::yellow(err_on, &warning));
        }
    }
    Ok(())
}

/// `rustel samples cache`: fetch the shipped sample packs onto disk.
///
/// One pass of the studio's own pack caching, walked from a terminal: the
/// library queues every file the pack names that is not on disk already,
/// behind whatever a playing score asks for, and this command draws one
/// progress bar for all the packs while the loaders work. Ctrl-C stops
/// the waiting; the files that landed stay, and the next run fetches only
/// what is missing.
pub(super) fn run_samples_cache(
    requested: &[String],
    list: bool,
    json: bool,
) -> Result<(), RuntimeError> {
    let packs = resolve_packs(requested).map_err(RuntimeError::Message)?;
    // A session brings the default library up; this borrows the same
    // constructors so the cache it fills is the cache a session reads.
    let mut session = Session::new().map_err(|error| {
        RuntimeError::Message(format!("the sample library could not start: {error}"))
    })?;
    session.set_direct_diagnostic_logging(false);
    session.enable_default_samples().map_err(|error| {
        RuntimeError::Message(format!("the sample library could not start: {error}"))
    })?;
    let library = session
        .sample_library()
        .cloned()
        .expect("enable_default_samples put a library in place");

    // The pack lists are pinned manifests that may still be on their way;
    // the file counts they bring are the ones the bars are drawn against.
    library.wait_until_idle(std::time::Duration::from_secs(30));

    let on = style::stdout_on();
    let rows: Vec<PackRow> = packs
        .iter()
        .map(|pack| {
            let (sounds, files) = library.default_source_holds(pack);
            let (cached, total, bytes) = library.default_source_cached(pack);
            PackRow {
                name: pack.name.clone(),
                sounds,
                files: files.max(total),
                cached,
                bytes,
            }
        })
        .collect();
    if list {
        if json {
            outln!(
                "{}",
                serde_json::json!({
                    "sample_cache": sample_cache_dir().display().to_string(),
                    "packs": rows.iter().map(PackRow::json).collect::<Vec<_>>(),
                })
            );
        } else {
            outln!("{}", style::bold(on, "Shipped sample packs"));
            outln!(
                "{}",
                style::dim(on, &format!("cache: {}", sample_cache_dir().display()))
            );
            for row in &rows {
                outln!(
                    "  {:<26} {:>4} sounds {:>5}/{:<5} files {:>8}",
                    row.name,
                    row.sounds,
                    row.cached,
                    row.files,
                    style::cyan(on, &bytes_label(row.bytes)),
                );
            }
            outln!(
                "{}",
                style::dim(on, "`rustel samples cache [PACK…]` fetches what is missing")
            );
        }
        return Ok(());
    }

    // Ask each pack for what it is missing before drawing anything: the
    // walk of a pack's files is a directory-sized queue and belongs on the
    // loader, exactly as the studio's own `c` key does it.
    let mut queued_total = 0usize;
    let mut missing_total = 0usize;
    for pack in &packs {
        let request = library.cache_default_source(pack);
        missing_total += request.files;
        queued_total += request.queued;
    }
    let bases: Vec<String> = packs.iter().map(|pack| pack.base.clone()).collect();
    let pack_names: Vec<String> = packs.iter().map(|pack| pack.name.clone()).collect();
    let caches_pending = |library: &rustel_runtime::samples::SampleLibrary| -> usize {
        bases
            .iter()
            .map(|base| library.pending_cache_under(base))
            .sum::<usize>()
            .min(missing_total)
    };
    let file_in_hand = |library: &rustel_runtime::samples::SampleLibrary| -> Option<String> {
        bases.iter().find_map(|base| library.loading_under(base))
    };

    if json {
        // One line per change, on stderr, then the summary on stdout: the
        // same split as the live event stream, so a script reading stdout
        // gets the report and nothing else.
        let started = std::time::Instant::now();
        let mut last = 0usize;
        let mut failures: Vec<String> = Vec::new();
        while wait_for_cache_to_settle(&library, &bases, started) {
            let left = caches_pending(&library);
            let loading = file_in_hand(&library);
            let done = missing_total.saturating_sub(left);
            if done != last {
                let mut event = serde_json::json!({
                    "samples_cache": {
                        "done": done,
                        "total": missing_total,
                        "left": left,
                    }
                });
                if let Some(file) = loading {
                    event["samples_cache"]["file"] = serde_json::json!(file);
                }
                if !quiet_asked() {
                    eprintln!("{event}");
                }
                last = done;
            }
            failures.extend(library.take_failures());
        }
        failures.extend(library.take_failures());
        let summary = serde_json::json!({
            "samples_cache": {
                "status": "done",
                "packs": pack_names,
                "fetched": queued_total,
                "already_cached": missing_total.saturating_sub(queued_total),
                "failures": failures,
                "cache": sample_cache_dir().display().to_string(),
            }
        });
        outln!("{summary}");
        if !failures.is_empty() {
            return Err(RuntimeError::Message(format!(
                "{} file(s) failed to fetch; see the failures in the report",
                failures.len()
            )));
        }
        return Ok(());
    }

    if queued_total == 0 {
        outln!(
            "{} {}",
            style::green(on, "✓"),
            style::bold(
                on,
                &format!(
                    "all {missing_total} file(s) of {} pack(s) are on disk",
                    pack_names.len()
                )
            )
        );
        return Ok(());
    }

    // The bar. One line, redrawn in place: a pack's left count climbs down
    // while the loaders fetch, the file in a loader's hand is named, and the
    // line is left on "done" rather than wiped, because a terminal scrollback
    // that ends on the outcome is the one a person reads.
    let progress = style::stderr_on() && !quiet_asked();
    let draw = |done: usize, file: Option<&str>| {
        if !progress {
            return;
        }
        let on = style::stderr_on();
        let width = 28;
        let fraction = if missing_total == 0 {
            1.0
        } else {
            (done as f64 / missing_total as f64).clamp(0.0, 1.0)
        };
        let filled = (fraction * width as f64).round() as usize;
        let bar = format!("{}{}", "━".repeat(filled), "─".repeat(width - filled));
        let file = file.unwrap_or("");
        // Only a capable stderr terminal receives redraw controls.
        let stderr = std::io::stderr();
        let mut handle = stderr.lock();
        let _ = handle.write_all(
            format!(
                "\r\x1b[K{} {} {:>4}/{:<4} {file}",
                style::cyan(on, &bar),
                style::bold(on, &format!("{:>3}%", (fraction * 100.0) as usize)),
                done,
                missing_total,
            )
            .as_bytes(),
        );
        let _ = handle.flush();
    };

    let started = std::time::Instant::now();
    let mut last_done = 0usize;
    let mut last_file = String::new();
    let mut failures: Vec<String> = Vec::new();
    draw(0, None);
    while wait_for_cache_to_settle(&library, &bases, started) {
        let left = caches_pending(&library);
        let done = missing_total.saturating_sub(left);
        let file = file_in_hand(&library);
        if done != last_done || file.as_deref() != Some(last_file.as_str()) {
            draw(done, file.as_deref());
            last_done = done;
            last_file = file.unwrap_or_default();
        }
        failures.extend(library.take_failures());
    }
    failures.extend(library.take_failures());
    let seconds = started.elapsed().as_secs();
    if progress {
        eprintln!();
    }
    outln!(
        "{} {} in {seconds}s - {} pack(s), {missing_total} file(s) total",
        style::green(on, "✓"),
        style::bold(on, &format!("cached {queued_total} file(s)")),
        pack_names.len(),
    );
    if !failures.is_empty() {
        for failure in &failures {
            notice(
                serde_json::json!({ "samples_cache_failure": { "message": failure } }),
                || format!("sample fetch failed: {failure}"),
            );
        }
        return Err(RuntimeError::Message(format!(
            "{} of {} file(s) failed to fetch; run `rustel samples cache` again to retry",
            failures.len(),
            missing_total
        )));
    }
    Ok(())
}

/// Wait for one poll interval while any of the asked-for packs still has
/// work in the line. `false` when nothing is left, the deadline has run,
/// or a signal arrived - the loop above then reports. The deadline bounds a
/// fetch whose connection hangs despite the loader's own budget, so a wait
/// can always end.
fn wait_for_cache_to_settle(
    library: &rustel_runtime::samples::SampleLibrary,
    bases: &[String],
    started: std::time::Instant,
) -> bool {
    const POLL: std::time::Duration = std::time::Duration::from_millis(100);
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(60 * 60);
    if started.elapsed() >= DEADLINE {
        return false;
    }
    // The library's own idle test answers for the whole queue, including
    // font files; the pending counts are what draws the bar.
    library.wait_until_idle(POLL);
    !interrupted_by().is_some()
        && bases
            .iter()
            .map(|base| library.pending_cache_under(base))
            .sum::<usize>()
            > 0
}

/// A byte count as a person reads it, for the cache rows.
fn bytes_label(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let mib = bytes as f64 / MIB;
    if bytes as f64 >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB)
    } else if mib >= 1.0 {
        if mib >= 10.0 {
            format!("{mib:.0} MiB")
        } else {
            format!("{mib:.1} MiB")
        }
    } else if bytes as f64 >= KIB {
        format!("{:.0} KiB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// `rustel samples clear`: empty every downloaded sample file and say how
/// much that was.
pub(super) fn run_samples_clear(json: bool, options: &ClearOptions) -> Result<(), RuntimeError> {
    let dir = sample_cache_dir();
    if options.dry_run {
        let scope =
            "digest-named downloaded files and the score-selected namespace; other files are kept";
        if json {
            outln!(
                "{}",
                serde_json::json!({ "sample_cache": {
                "status": "dry_run", "path": dir.display().to_string(), "scope": scope,
            } })
            );
        } else {
            outln!("Would clear {}: {scope}", dir.display());
        }
        return Ok(());
    }
    confirm_cache_clear(&dir, options)?;
    // Measure the removed bytes from the files that existed before the clear
    // and are gone after it. A difference of totals would be wrong: the clear
    // writes the score namespace's no-legacy marker, and it keeps files that
    // are not cache entries.
    let before = directory_sizes(&dir);
    rustel_runtime::samples::clear_sample_cache().map_err(RuntimeError::Message)?;
    let after = directory_sizes(&dir);
    let removed = before
        .iter()
        .filter(|(path, _)| !after.contains_key(*path))
        .map(|(_, size)| size)
        .sum();
    if json {
        outln!(
            "{}",
            serde_json::json!({
                "sample_cache": {
                    "status": "cleared",
                    "path": dir.display().to_string(),
                    "bytes": removed,
                }
            })
        );
    } else {
        let on = style::stdout_on();
        outln!(
            "{} {} ({})",
            style::green(on, "✓"),
            style::bold(on, "sample cache cleared"),
            bytes_label(removed),
        );
        outln!(
            "{}",
            style::dim(
                on,
                &format!(
                    "  {} - fetch it back with `rustel samples cache`",
                    dir.display()
                )
            )
        );
    }
    Ok(())
}

/// A destructive operation needs explicit consent even when stdin is piped.
pub(super) fn confirm_cache_clear(
    path: &std::path::Path,
    options: &ClearOptions,
) -> Result<(), RuntimeError> {
    if options.force {
        return Ok(());
    }
    if NO_INPUT_MODE.load(std::sync::atomic::Ordering::Relaxed)
        || !std::io::stdin().is_terminal()
        || !std::io::stderr().is_terminal()
    {
        return Err(RuntimeError::Message(
            "cache deletion requires --force without an interactive terminal; use --dry-run to preview".into()
        ));
    }
    let prompt = format!(
        "Delete downloaded cache data at {}? Type yes to confirm:",
        path.display()
    );
    if json_asked() {
        eprintln!(
            "{}",
            serde_json::json!({ "confirmation": { "message": prompt } })
        );
    } else {
        eprintln!("{prompt}");
    }
    std::io::stderr()
        .flush()
        .map_err(|error| RuntimeError::Message(error.to_string()))?;
    // The CLI installs signal handlers, so a blocking stdin read on this
    // thread would swallow Ctrl-C until the user pressed Enter as well.
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = String::new();
        let result = std::io::stdin().read_line(&mut answer).map(|_| answer);
        let _ = send.send(result);
    });
    let answer = loop {
        if interrupted_by().is_some() {
            return Err(RuntimeError::Message(
                "cache deletion interrupted; no files changed".into(),
            ));
        }
        match receive.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(result) => {
                break result.map_err(|error| RuntimeError::Message(error.to_string()))?;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(RuntimeError::Message(
                    "cache confirmation input closed".into(),
                ));
            }
        }
    };
    if interrupted_by().is_some() {
        return Err(RuntimeError::Message(
            "cache deletion interrupted; no files changed".into(),
        ));
    }
    if answer.trim() == "yes" {
        Ok(())
    } else {
        Err(RuntimeError::Message(
            "cache deletion cancelled; no files changed".into(),
        ))
    }
}

/// Every regular file under `dir` by path with its size - the snapshot the
/// removed-bytes measurement diffs. Same shape as the runtime's own usage
/// walk, keyed per file so what vanishes can be named.
pub(super) fn directory_sizes(dir: &std::path::Path) -> std::collections::HashMap<String, u64> {
    const MAX_ENTRIES: usize = 200_000;
    let mut map = std::collections::HashMap::new();
    let mut folders = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return map;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file()
                && let Ok(metadata) = entry.metadata()
                && let Some(path) = entry.path().to_str()
            {
                map.insert(path.to_owned(), metadata.len());
            }
            // A symlink is neither followed nor counted, as the cache's
            // own usage walk refuses to.
        }
    }
    map
}
