//! Score/source loading, bounded reads, fraction/length parsing, and query/diagnostic printing.

use super::*;

pub(crate) fn load_musician_sources(
    session: &mut Session,
    input: &SourceInput,
    prebake: Option<&std::path::Path>,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<LoadedLiveSources, RuntimeError> {
    let prebake = if let Some(path) = prebake {
        let source = read_bounded_file(path, "prebake")?;
        #[cfg(feature = "device-audio")]
        session.consume_audio_confirmations();
        session.evaluate_prebake_cancellable(&source, cancellation)?;
        Some((path.to_path_buf(), source))
    } else {
        None
    };
    let score = read_source(input)?;
    #[cfg(feature = "device-audio")]
    session.consume_audio_confirmations();
    session.evaluate_playable_cancellable(&score, input.language(), cancellation)?;
    Ok(LoadedLiveSources { score, prebake })
}

pub(crate) fn load_watch_score(
    session: &mut Session,
    input: &SourceInput,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<(LoadedLiveSources, Option<RuntimeError>), RuntimeError> {
    let score = read_source(input)?;
    let error = evaluate_source(session, &score, input.language(), cancellation).err();
    Ok((
        LoadedLiveSources {
            score,
            prebake: None,
        },
        error,
    ))
}

pub(crate) fn load_watch_musician_sources(
    session: &mut Session,
    input: &SourceInput,
    prebake: Option<&std::path::Path>,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<(LoadedLiveSources, Option<RuntimeError>), RuntimeError> {
    // Under `--watch`, no fault in the starting files ends the process. An
    // oversized or unreadable file, or a prebake that throws, is handled like
    // a save that does not parse: the artist is about to edit the file. The
    // clock keeps running, the set plays silence, and the next save installs.
    let mut startup_error = None;
    let prebake = match prebake {
        Some(path) => match read_bounded_file(path, "prebake") {
            Ok(source) => {
                #[cfg(feature = "device-audio")]
                session.consume_audio_confirmations();
                if let Err(error) = session.evaluate_prebake_cancellable(&source, cancellation) {
                    startup_error = Some(error);
                }
                Some((path.to_path_buf(), source))
            }
            Err(error) => {
                startup_error = Some(error);
                // Remember the path so a later save to it is still watched.
                Some((path.to_path_buf(), String::new()))
            }
        },
        None => None,
    };
    let score = match read_source(input) {
        Ok(score) => score,
        Err(error) => {
            startup_error = startup_error.or(Some(error));
            // No text stands in for the unreadable file, so the first save
            // that differs from it installs.
            String::new()
        }
    };
    let error = match evaluate_source(session, &score, input.language(), cancellation).err() {
        // The evaluation error is the more specific one when both happened.
        Some(error) => Some(error),
        None => startup_error,
    };
    Ok((LoadedLiveSources { score, prebake }, error))
}

pub(crate) fn read_source(input: &SourceInput) -> Result<String, RuntimeError> {
    match (&input.file, &input.eval) {
        // `-` reads the source from stdin. The blocking read also lets a signal
        // received before evaluation remain observable when the pipe closes.
        (Some(path), None) if path.as_os_str() == "-" => {
            read_bounded(std::io::stdin().lock(), "stdin source")
        }
        (Some(path), None) => read_bounded_file(path, "source"),
        (None, Some(expr)) => Ok(expr.clone()),
        (Some(_), Some(_)) => Err(RuntimeError::Message(
            "provide either a file or -e/--eval, not both".into(),
        )),
        (None, None) => Err(RuntimeError::Message(
            "provide a source file or -e/--eval expression".into(),
        )),
    }
}

pub(crate) fn evaluate_source(
    session: &mut Session,
    source: &str,
    language: Language,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<(), RuntimeError> {
    #[cfg(feature = "device-audio")]
    session.consume_audio_confirmations();
    session.evaluate_cancellable(source, language, cancellation)
}

pub(crate) fn load_source(
    session: &mut Session,
    input: &SourceInput,
    cancellation: &std::sync::atomic::AtomicBool,
) -> Result<String, RuntimeError> {
    let source = read_source(input)?;
    evaluate_source(session, &source, input.language(), cancellation)?;
    Ok(source)
}

/// Setup and score files are untrusted allocation inputs. The live watcher
/// already enforces the same four-MiB ceiling; initial loading must not leave a
/// larger hole merely because it happens before the watcher starts.
pub(crate) const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn read_bounded_file(
    path: &std::path::Path,
    what: &str,
) -> Result<String, RuntimeError> {
    // The error names the file: "No such file or directory" alone sends a
    // person hunting for which of the arguments was the path.
    let file = std::fs::File::open(path).map_err(|error| {
        RuntimeError::Io(std::io::Error::new(
            error.kind(),
            format!("cannot open the {what} {}: {error}", path.display()),
        ))
    })?;
    if file.metadata()?.len() > MAX_SOURCE_BYTES {
        return Err(RuntimeError::ResourceLimit(format!(
            "{what} {} exceeds the {MAX_SOURCE_BYTES} byte limit",
            path.display()
        )));
    }
    read_bounded(file, &format!("{what} {}", path.display()))
}

pub(crate) fn read_bounded(reader: impl std::io::Read, what: &str) -> Result<String, RuntimeError> {
    let mut bytes = Vec::new();
    reader.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(RuntimeError::ResourceLimit(format!(
            "{what} exceeds the {MAX_SOURCE_BYTES} byte limit"
        )));
    }
    String::from_utf8(bytes).map_err(|error| {
        RuntimeError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    })
}

/// The longest `play`/`render` window this build will schedule.
///
/// `play` accumulates one entry per onset for the whole window before it
/// returns, so the duration is an unbounded allocation input in exactly the way
/// a query span is - and `Fraction::from_f64`/`span_cycles` already carry the
/// same class of guard for that reason.
///
/// A finite value can still be unsafe: `--duration 1e300` would step a ~0.05s
/// virtual clock roughly 10^301 times while appending onsets. The explicit cap
/// keeps both runtime and allocation bounded.
///
/// Twenty-four hours is longer than any practical offline render. Indefinite
/// `--watch` playback is a different code path.
pub(crate) const MAX_DURATION_SECS: f64 = 24.0 * 60.0 * 60.0;

/// A wall-clock duration or a cycles-per-second rate, from the command line.
///
/// Every one of these drives a loop bound or a divisor, so a non-finite or
/// negative value is not a cosmetic complaint: `--duration inf` would keep
/// `play` spinning forever against its virtual clock.
/// The length of a bounce as the command line says it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RenderLength {
    Seconds(f64),
    Cycles(f64),
}

/// The bounce length when none is given: eight cycles, which is sixteen
/// seconds at the default tempo.
pub(crate) const DEFAULT_RENDER_CYCLES: f64 = 8.0;
/// How far past its length a bounce may run for its tail before giving up
/// on silence: a looping score never goes quiet.
pub(crate) const RENDER_TAIL_CEILING_SECS: f64 = 60.0;

impl RenderLength {
    /// The length in seconds, ended on a whole cycle: a count of cycles as
    /// it is, a time of a cycle or more rounded to the nearest cycle
    /// boundary, so a bounce never stops mid-bar. Less than a cycle is
    /// deliberate - a hit, a test - and stays as asked. The second value is
    /// the count of cycles the bounce ends on, when it ends on one.
    pub(crate) fn on_a_cycle(self, cps: f64) -> (f64, Option<f64>) {
        match self {
            Self::Cycles(cycles) => (cycles / cps, Some(cycles)),
            Self::Seconds(seconds) => {
                if !(cps.is_finite() && cps > 0.0) {
                    return (seconds, None);
                }
                let cycle = 1.0 / cps;
                if seconds < cycle {
                    return (seconds, None);
                }
                let cycles = (seconds / cycle).round();
                (cycles / cps, Some(cycles))
            }
        }
    }
}

/// `60`, `30s`, `2m`, `1:30`, `1h`, or `16b` for bars (cycles): how long a
/// bounce should be, as a person writes it.
pub(crate) fn parse_render_length(text: &str) -> Result<RenderLength, RuntimeError> {
    let text = text.trim();
    let bad = || {
        RuntimeError::Message(format!(
            "--duration {text:?}: write seconds (60, 30s), minutes (2m, 1:30), hours (1h) or bars (16b)"
        ))
    };
    if let Some((minutes, seconds)) = text.split_once(':') {
        let minutes: f64 = minutes.trim().parse().map_err(|_| bad())?;
        let seconds: f64 = seconds.trim().parse().map_err(|_| bad())?;
        if !(minutes.is_finite() && seconds.is_finite()) || minutes < 0.0 || seconds < 0.0 {
            return Err(bad());
        }
        return Ok(RenderLength::Seconds(minutes * 60.0 + seconds));
    }
    let split = text
        .trim_end_matches(|character: char| character.is_ascii_alphabetic())
        .len();
    let (number, unit) = text.split_at(split);
    let number: f64 = number.trim().parse().map_err(|_| bad())?;
    if !number.is_finite() || number < 0.0 {
        return Err(bad());
    }
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => Ok(RenderLength::Seconds(number)),
        "m" | "min" | "mins" | "minute" | "minutes" => Ok(RenderLength::Seconds(number * 60.0)),
        "h" | "hr" | "hour" | "hours" => Ok(RenderLength::Seconds(number * 3600.0)),
        "b" | "bar" | "bars" | "c" | "cycle" | "cycles" => Ok(RenderLength::Cycles(number)),
        _ => Err(bad()),
    }
}

/// Parse a MIDI meter in N/D form.
pub(crate) fn parse_meter(text: &str) -> Result<rustel_smf::Meter, RuntimeError> {
    let Some((numerator, denominator)) = text.split_once('/') else {
        return Err(RuntimeError::Message(format!(
            "--meter must be N/D, got {text:?}"
        )));
    };
    let numerator = numerator.trim().parse::<u8>().map_err(|_| {
        RuntimeError::Message(format!(
            "--meter numerator must be 1 to 64, got {:?}",
            numerator.trim()
        ))
    })?;
    let denominator = denominator.trim().parse::<u8>().map_err(|_| {
        RuntimeError::Message(format!(
            "--meter denominator must be a power of two from 1 to 64, got {:?}",
            denominator.trim()
        ))
    })?;
    rustel_smf::Meter::new(numerator, denominator)
        .map_err(|error| RuntimeError::Message(error.to_string()))
}

/// The format an output name asks for: `.mp3` is mp3, `.json` the onset
/// dump, `.mid`/`.midi` MIDI, anything else the normal bounce.
pub(crate) fn format_for_output(output: &std::path::Path) -> RenderCliFormat {
    match output
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp3") => RenderCliFormat::Mp3,
        Some("json") => RenderCliFormat::OnsetJson,
        Some("mid" | "midi") => RenderCliFormat::Midi,
        _ => RenderCliFormat::ScalarWav,
    }
}

/// Where a bounce goes when nobody said: beside the score, its name with
/// the format's extension; `render.wav` in the working directory for an
/// inline expression.
pub(crate) fn default_render_output(
    score: Option<&std::path::Path>,
    format: RenderCliFormat,
) -> PathBuf {
    let extension = match format {
        RenderCliFormat::Mp3 => "mp3",
        RenderCliFormat::OnsetJson => "json",
        RenderCliFormat::Midi => "mid",
        _ => "wav",
    };
    match score {
        Some(score) => score.with_extension(extension),
        None => PathBuf::from(format!("render.{extension}")),
    }
}

/// A count of cycles as a line of text says it: whole when it is.
pub(crate) fn format_cycles(cycles: f64) -> String {
    if (cycles - cycles.round()).abs() < 0.005 {
        format!("{}", cycles.round() as i64)
    } else {
        format!("{cycles:.2}")
    }
}

pub(crate) fn format_tempo(bpm: f64) -> String {
    let text = format!("{bpm:.1}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(crate) fn parse_positive_seconds(what: &str, value: f64) -> Result<f64, RuntimeError> {
    if !value.is_finite() {
        return Err(RuntimeError::Message(format!(
            "{what} must be a finite number, got {value}"
        )));
    }
    if value < 0.0 {
        return Err(RuntimeError::Message(format!(
            "{what} must not be negative, got {value}"
        )));
    }
    if value > MAX_DURATION_SECS {
        // A LIMIT, not a malformed argument: the caller may sensibly retry with
        // a shorter window, so it carries the typed variant and its own exit
        // code rather than being lumped in with a typo.
        return Err(RuntimeError::ResourceLimit(format!(
            "{what} must be at most {MAX_DURATION_SECS} seconds ({:.0} hours), got {value}",
            MAX_DURATION_SECS / 3600.0
        )));
    }
    Ok(value)
}

/// `cps` additionally cannot be zero: it divides.
pub(crate) fn parse_cps(value: f64) -> Result<f64, RuntimeError> {
    let value = parse_positive_seconds("cps", value)?;
    if value == 0.0 {
        return Err(RuntimeError::Message(
            "cps must be greater than zero: a cycle rate of zero never advances".into(),
        ));
    }
    Ok(value)
}

/// Bound typed `--begin`/`--end` times to 2^63 cycles, leaving room for pattern
/// scaling instead of accepting cycle counts across the full i128 range.
pub(crate) const MAX_CYCLE_TIME: i128 = 1 << 63;

pub(crate) fn cycle_time_in_range(text: &str, value: Fraction) -> Result<Fraction, RuntimeError> {
    if value > Fraction::int(MAX_CYCLE_TIME) || value < Fraction::int(-MAX_CYCLE_TIME) {
        return Err(RuntimeError::Message(format!(
            "cycle time {text:?} is out of range: a cycle time must lie within 2^63 cycles of zero"
        )));
    }
    Ok(value)
}

pub(crate) fn parse_fraction(text: &str) -> Result<Fraction, RuntimeError> {
    let text = text.trim();
    if let Some((n, d)) = text.split_once('/') {
        let n: i128 = n
            .trim()
            .parse()
            .map_err(|e| RuntimeError::Message(format!("bad numerator in {text:?}: {e}")))?;
        let d: i128 = d
            .trim()
            .parse()
            .map_err(|e| RuntimeError::Message(format!("bad denominator in {text:?}: {e}")))?;
        // Give zero denominators a specific argument error before construction.
        if d == 0 {
            return Err(RuntimeError::Message(format!(
                "zero denominator in {text:?}: a cycle time cannot be divided by zero"
            )));
        }
        // Sign normalization can require an unrepresentable positive 2^127.
        // Checked construction reports an argument error instead of panicking.
        let value = Fraction::checked_new(n, d).ok_or_else(|| {
            RuntimeError::Message(format!(
                "cycle time {text:?} is out of range: it has no exact 128-bit fraction"
            ))
        })?;
        return cycle_time_in_range(text, value);
    }
    let v: f64 = text
        .parse()
        .map_err(|e| RuntimeError::Message(format!("bad cycle time {text:?}: {e}")))?;
    // A non-finite or out-of-range value would saturate the `as i128` cast and
    // then be used as a cycle count, potentially requesting an enormous span.
    if !v.is_finite() {
        return Err(RuntimeError::Message(format!(
            "cycle time {text:?} is not a finite number"
        )));
    }
    // Inside the bound, the micro-rational below fits i128 with room to
    // spare, so the scaled cast cannot saturate.
    if v.abs() > MAX_CYCLE_TIME as f64 {
        return Err(RuntimeError::Message(format!(
            "cycle time {text:?} is out of range: a cycle time must lie within 2^63 cycles of zero"
        )));
    }
    let scaled = v * 1_000_000.0;
    // Match the QuickJS binding's micro-rational encoding for decimal inputs.
    Ok(Fraction::new(scaled.round() as i128, 1_000_000))
}

/// One event per line: when it sounds, and what it says.
///
/// The JSON is what a machine reads and stays exactly as it was; this is the
/// same report for the person who ran the command, who wants to see whether
/// the notes land where they meant them to and does not want to count braces
/// to find out.
pub(crate) fn print_query_report(report: &rustel_runtime::QueryReport) {
    let on = style::stdout_on();
    outln!("{}", style::dim(on, &style::safe_source(&report.source)));
    // The spans are rationals of wildly different widths - `0/1` beside
    // `11/16` - so the arrow only lines up if the column is measured first.
    let width = report
        .haps
        .iter()
        .map(|hap| span_text(hap).chars().count())
        .max()
        .unwrap_or(0);
    for hap in &report.haps {
        // Anything that does not begin where its whole begins: a hap the
        // query window or a combinator cut, and a continuous signal, which has
        // no whole to begin at. Neither is a new note, so neither takes an
        // onset's column.
        let onset = if hap.has_onset { " " } else { "·" };
        // The span is padded before it is painted: an escape has no width on
        // screen but plenty in a format string, and `{:width$}` counts bytes.
        let span = format!("{:width$}", span_text(hap));
        outln!(
            "{onset} {span}  {value}",
            onset = style::dim(on, onset),
            span = style::cyan(on, &span),
            value = value_text(on, &hap.value),
        );
    }
    let count = report.haps.len();
    let plural = if count == 1 { "event" } else { "events" };
    outln!(
        "{}",
        style::dim(
            on,
            &format!("{count} {plural} in {} → {}", report.begin, report.end)
        )
    );
}

/// Sample import failures for one-shot `check` and `query` commands.
pub(crate) struct SampleImportFailures {
    /// Failures with a source location.
    pub(crate) placed: Vec<rustel_runtime::lint::Diagnostic>,
    /// Failures without a source location.
    pub(crate) unplaced: Vec<String>,
}

/// Wait up to five seconds for sample maps, then collect import failures.
pub(crate) fn sample_import_failures(source: &str, session: &mut Session) -> SampleImportFailures {
    use rustel_runtime::samples::SourceState;
    let imports = rustel_runtime::sounds::samples_imports(source);
    let is_local = |import: &rustel_runtime::sounds::SamplesImport| {
        import
            .spec
            .as_deref()
            .is_some_and(|spec| spec.starts_with("local:"))
    };
    let loading = |library: &rustel_runtime::samples::SampleLibrary,
                   import: &rustel_runtime::sounds::SamplesImport| {
        import.spec.as_deref().is_some_and(|spec| {
            matches!(
                library.samples_source_state(spec),
                Some(SourceState::Loading)
            )
        })
    };
    // An inline map registers in the background, so it is waited for too.
    let inline = |import: &&rustel_runtime::sounds::SamplesImport| import.keys.is_some();
    if session.sample_library().is_some_and(|library| {
        imports
            .iter()
            .any(|import| loading(library, import) || inline(&import))
    }) {
        session.wait_for_sample_loads(std::time::Duration::from_secs(5));
    }
    let mut failures = SampleImportFailures {
        placed: Vec::new(),
        unplaced: Vec::new(),
    };
    for diagnostic in session.take_diagnostics() {
        if diagnostic.kind != "samples-failed" {
            notice(
                serde_json::json!({"diagnostic": {"kind": diagnostic.kind, "message": diagnostic.message}}),
                || diagnostic.message,
            );
            continue;
        }
        // Assign local refusals to the first local import. Assign other
        // refusals only when there is one remote import.
        let local = diagnostic
            .message
            .contains("requires a host-selected local sample root");
        let mut candidates = imports.iter().filter(|import| is_local(import) == local);
        let concerned = match (candidates.next(), candidates.next()) {
            (Some(first), _) if local => Some(first),
            (Some(only), None) => Some(only),
            _ => None,
        };
        let message = if local {
            format!(
                "{} (pass --allow-local-samples DIR to grant access)",
                diagnostic.message
            )
        } else {
            diagnostic.message
        };
        match concerned {
            Some(import) => failures.placed.push(rustel_runtime::lint::Diagnostic {
                level: rustel_runtime::lint::Level::Value,
                message,
                from: import.from,
                to: import.to,
            }),
            None => failures.unplaced.push(message),
        }
    }
    // An inline map has no text to look its state up by: its refusals
    // come back as loader failures that name the map.
    let mut inline_imports = imports.iter().filter(inline);
    let inline_import = match (inline_imports.next(), inline_imports.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    };
    for failure in session.take_sample_failures() {
        if !failure.maps.iter().any(|map| map.starts_with('{')) {
            continue;
        }
        match inline_import {
            Some(import) => failures.placed.push(rustel_runtime::lint::Diagnostic {
                level: rustel_runtime::lint::Level::Value,
                message: failure.message,
                from: import.from,
                to: import.to,
            }),
            None => failures.unplaced.push(failure.message),
        }
    }
    let Some(library) = session.sample_library() else {
        return failures;
    };
    let unread = rustel_runtime::lint::failed_samples_imports(&imports, library).chain(
        imports
            .iter()
            .filter(|import| is_local(import) && loading(library, import))
            .map(|import| rustel_runtime::lint::Diagnostic {
                level: rustel_runtime::lint::Level::Value,
                message: "samples: local sample import is still loading after 5 seconds".to_owned(),
                from: import.from,
                to: import.to,
            }),
    );
    for finding in unread {
        if !failures
            .placed
            .iter()
            .any(|placed| placed.from == finding.from && placed.to == finding.to)
        {
            failures.placed.push(finding);
        }
    }
    failures
}

/// The span a reader cares about: where the note begins and ends, which is its
/// `whole` where it has one and the queried fragment where it does not.
pub(crate) fn span_text(hap: &rustel_runtime::HapJson) -> String {
    let span = hap.whole.as_ref().unwrap_or(&hap.part);
    format!("{} → {}", span.begin, span.end)
}

/// `s:bd note:c gain:0.8` - the controls in the order the JSON lists them, so
/// the two views of one hap read the same way round.
///
/// The names are dimmed and the values are not, because a line is read for its
/// values: `bd`, `c`, `0.8` are what changed between one event and the next.
pub(crate) fn value_text(on: bool, value: &rustel_runtime::ValueJson) -> String {
    match value {
        rustel_runtime::ValueJson::Null => style::dim(on, "~"),
        rustel_runtime::ValueJson::Bool(flag) => flag.to_string(),
        rustel_runtime::ValueJson::Number(number) => number.to_string(),
        rustel_runtime::ValueJson::String(text) => terminal_text::visible(text),
        rustel_runtime::ValueJson::Raw(serde_json::Value::Object(fields)) => fields
            .iter()
            .map(|(name, field)| {
                let name = style::dim(on, &format!("{}:", terminal_text::visible(name)));
                match field {
                    serde_json::Value::String(text) => {
                        format!("{name}{}", terminal_text::visible(text))
                    }
                    other => format!("{name}{}", terminal_text::visible(&other.to_string())),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        rustel_runtime::ValueJson::Raw(other) => terminal_text::visible(&other.to_string()),
    }
}

pub(crate) static NO_COLOR_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static NO_INPUT_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static QUIET_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn color_disabled() -> bool {
    NO_COLOR_MODE.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

pub(crate) fn quiet_asked() -> bool {
    QUIET_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether this run asked for JSON - the command's own `--json`, a command
/// whose only output is JSON, or the verbosity that means the JSON event
/// stream - decided once from the parsed line. Every notice, progress line
/// and the error envelope follow it, so a run is text or JSON and never both.
pub(crate) static JSON_MODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn json_asked() -> bool {
    JSON_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

impl Cli {
    pub(crate) fn checks_for_updates(&self, terminal: bool, ci: bool) -> bool {
        if !terminal
            || ci
            || self.no_update_check
            || self.no_input
            || self.quiet
            || self.verbose >= LiveOutput::JSON_VERBOSITY
            || self.wants_json()
        {
            return false;
        }
        match &self.command {
            Command::Play(musician) => {
                !musician.ui_events && !musician.announce_score && !musician.follow
            }
            // `samples` draws a progress bar or a prompt, and `serve-samples`
            // writes only JSON. A late notice breaks each of them.
            Command::Config { .. }
            | Command::Completions { .. }
            | Command::WatchCode
            | Command::Samples { .. }
            | Command::ServeSamples { .. } => false,
            Command::Replay {
                follow,
                score_events,
                ..
            } => !follow && !score_events,
            Command::Trace { score_events, .. } => !score_events,
            #[cfg(feature = "studio")]
            Command::Lsp { .. } => false,
            #[cfg(feature = "studio")]
            Command::Studio {
                list_themes,
                probe_terminal,
                performance_events,
                ..
            } => !list_themes && !probe_terminal && !performance_events,
            _ => true,
        }
    }

    /// Whether this run speaks JSON: the chosen command's own `--json`, and
    /// the live playback/replay verbosity that means the JSON event stream.
    pub(crate) fn wants_json(&self) -> bool {
        self.command.wants_json()
            || (self.verbose >= LiveOutput::JSON_VERBOSITY
                && matches!(self.command, Command::Play(_) | Command::Replay { .. }))
    }

    /// The flags of a parsed `play` line.
    #[cfg(test)]
    pub(crate) fn play(&self) -> &MusicianArgs {
        match &self.command {
            Command::Play(musician) => musician,
            other => panic!("not a play command: {other:?}"),
        }
    }
}

impl Command {
    /// The command's own `--json` where it has one, and true outright where
    /// the command has no other form.
    pub(crate) fn wants_json(&self) -> bool {
        match self {
            Self::Play(musician) => musician.json || musician.ui_events,
            Self::MidiMonitor { json, .. }
            | Self::Devices { json, .. }
            | Self::Doctor { json, .. }
            | Self::MidiList { json, .. }
            | Self::Vst { json, .. }
            | Self::ImportMidi { json, .. }
            | Self::Check { json, .. }
            | Self::Query { json, .. }
            | Self::Trace { json, .. }
            | Self::Bench { json, .. }
            | Self::Validate { json, .. }
            | Self::Render { json, .. }
            | Self::Replay { json, .. } => *json,
            Self::ClearScoreCache { .. } => true,
            Self::Samples { command } => command.wants_json(),
            #[cfg(feature = "studio")]
            Self::Doc { json, .. } => *json,
            _ => false,
        }
    }
}

/// A notice on stderr: the JSON object when the run asked for JSON, the
/// sentence otherwise - one or the other.
pub(crate) fn notice(json: serde_json::Value, text: impl FnOnce() -> String) {
    if quiet_asked() {
        return;
    }
    if json_asked() {
        eprintln!("{json}");
    } else {
        eprintln!("{}", style::yellow(style::stderr_on(), &text()));
    }
}

pub(crate) fn json_err(err: serde_json::Error) -> RuntimeError {
    RuntimeError::Message(err.to_string())
}

#[cfg(test)]
mod parse_fraction_tests {
    use super::{Fraction, parse_fraction};

    /// A denominator of i128::MIN (magnitude 2^127) has no exact signed-i128
    /// normal form. A mistyped argument must be diagnosed and must not panic.
    #[test]
    fn unrepresentable_ratios_are_refused_not_panicked() {
        for text in [
            // denominator 2^127 with an odd numerator: gcd cannot shrink it
            "1/-170141183460469231731687303715884105728",
            // numerator 2^127 that must come out POSITIVE: no signed i128 holds it
            "-170141183460469231731687303715884105728/-3",
        ] {
            let err = parse_fraction(text)
                .err()
                .unwrap_or_else(|| panic!("{text:?} must be refused, not constructed"));
            assert!(
                format!("{err:?}").contains("out of range"),
                "the refusal did not name the range: {err:?}"
            );
        }
    }

    /// A value that fits i128 but not the engine's headroom is refused too:
    /// `i128::MIN/1` parsed, then panicked the query at `"c d"`'s `fast(2)`.
    #[test]
    fn cycle_times_past_two_to_the_63_are_refused() {
        for text in [
            "-170141183460469231731687303715884105728/1",
            "170141183460469231731687303715884105726/1",
            "9223372036854775809/1",
            "-9.3e18",
            "1e19",
            "-1e19",
        ] {
            let err = parse_fraction(text)
                .err()
                .unwrap_or_else(|| panic!("{text:?} must be refused, not accepted"));
            assert!(
                format!("{err:?}").contains("out of range"),
                "the refusal did not name the range: {err:?}"
            );
        }
        // The bound itself is a cycle time like any other.
        assert_eq!(
            parse_fraction("9223372036854775808/1").expect("the fraction parses"),
            Fraction::int(1 << 63)
        );
        assert_eq!(
            parse_fraction("-9223372036854775808/1").expect("the fraction parses"),
            Fraction::int(-(1 << 63))
        );
    }

    /// The legal shapes around the edge keep their exact values and messages.
    #[test]
    fn representable_rationals_parse_unchanged() {
        assert_eq!(
            parse_fraction("1/-6").expect("the fraction parses"),
            Fraction::new(1, -6)
        );
        assert_eq!(
            parse_fraction("1/3").expect("the fraction parses"),
            Fraction::new(1, 3)
        );
        assert_eq!(
            parse_fraction("0.25").expect("the fraction parses"),
            Fraction::new(1, 4)
        );
        assert_eq!(
            parse_fraction("1e12").expect("the fraction parses"),
            Fraction::int(1_000_000_000_000)
        );
        assert_eq!(
            parse_fraction("0/-170141183460469231731687303715884105728")
                .expect("the fraction parses"),
            Fraction::ZERO
        );
        // The zero-denominator refusal keeps its own message.
        let zero = parse_fraction("1/0").expect_err("the fraction parses");
        assert!(
            format!("{zero:?}").contains("zero denominator"),
            "the zero-denominator message moved: {zero:?}"
        );
    }
}
