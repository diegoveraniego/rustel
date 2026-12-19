//! CLI arguments, command dispatch, source loading, and shutdown handling.
//!
//! `completions` builds shell completions; `replay` plays and exports recordings;
//! `devices` provides audio, MIDI, and gamepad checks and input monitors.
//! `sample_cache` manages cached samples, and `live` runs live and watched playback.
//! `replay_plan` selects recorded saves for playback and export; `style` handles
//! terminal colours.
#![allow(
    clippy::print_stderr,
    reason = "the CLI reports its warnings on stderr"
)]

#[cfg(feature = "device-audio")]
use std::io;
use std::io::Write as _;
use std::io::{IsTerminal as _, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use rustel_fraction::Fraction;
#[cfg(feature = "device-audio")]
use rustel_runtime::CapabilitySafetyFacts;
#[cfg(feature = "mqtt")]
use rustel_runtime::ScoreMqttAccess;
#[cfg(feature = "osc")]
use rustel_runtime::ScoreOscAccess;
use rustel_runtime::{
    AccelerationPreference, CapabilityReportContext, CapabilityReportV1, Language, RenderFormat,
    RuntimeError, ScoreSampleAccess, Session, SessionConfig, out, outln, product, sample_cache_dir,
    terminal_text,
};

// The live CPAL callback enters `rustel_audio::tripwire::audio_scope`, and
// `rustel bench` enables opt-in allocation and memory counting on the same
// allocator. `play_live` verifies the allocator before trusting a zero. Other
// binaries embedding the library choose their own allocator.
#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

/// The Cargo features this build of `rustel` enables, sorted; `build.rs`
/// reads them from Cargo.
const BUILD_FEATURES: &[&str] = include!(concat!(env!("OUT_DIR"), "/build_features.rs"));

/// Minimal ANSI styling for the human-readable CLI surface.
///
/// Colour turns on only when the target stream is a terminal, `NO_COLOR` is
/// unset or empty, and `TERM` names a terminal that renders escapes, so piped and
/// scripted output stays plain and the `--json` flag always emits raw JSON
/// that styling never touches.
mod style;

mod replay_plan;
use replay_plan::{ReplayOpening, ReplayPlan};

mod audition;
mod bench;
mod completions;
mod devices;
mod live;
#[cfg(feature = "studio")]
mod lsp;
mod midi_import;
mod replay;
mod sample_cache;
mod vst;

use audition::run_samples_audition;
use completions::{install_completions, run_completions, shell_from_environment};
#[cfg(all(test, feature = "device-audio"))]
use devices::doctor_device_report;
#[cfg(all(test, feature = "midi"))]
use devices::midi_summary_json;
use devices::{run_devices, run_doctor, run_gamepad_monitor, run_midi_list, run_midi_monitor};
#[cfg(all(test, feature = "device-audio"))]
use live::read_ui_controls;
#[cfg(all(test, feature = "device-audio", feature = "midi"))]
use live::sync_live_midi_inputs;
#[cfg(all(
    test,
    feature = "device-audio",
    feature = "midi",
    feature = "osc",
    feature = "serial"
))]
use live::take_tick_intents;
#[cfg(all(test, feature = "device-audio"))]
use live::{
    UiDiscreteApplyOutcome, apply_ui_discrete_control, apply_ui_slider_control,
    build_live_producer, install_sample_batch, live_engine_pressure_detail,
    live_engine_pressure_event, observe_ui_layout_if_audible,
    observe_ui_layout_if_audible_with_lanes,
};
#[cfg(feature = "device-audio")]
use live::{install_ready_samples, read_ui_controls_with_commands, runtime_device_error};
use live::{play, play_live, run_musician, watch_file};
#[cfg(feature = "device-audio")]
use replay::announce_active_score;
use replay::{render_active_score, run_replay};
use sample_cache::{
    confirm_cache_clear, directory_sizes, run_samples_cache, run_samples_clear, run_samples_list,
};

mod args;
mod io_helpers;
mod live_output;
mod signals;
mod ui_protocol;

#[allow(unused_imports)]
use args::*;
#[allow(unused_imports)]
use io_helpers::*;
#[allow(unused_imports)]
use live_output::*;
#[allow(unused_imports)]
use signals::*;
#[allow(unused_imports)]
use ui_protocol::*;

fn main() -> ExitCode {
    // This runs before any thread exists and for every command. Memory
    // that the sample loaders free then returns to the system immediately.
    rustel_runtime::free_memory::fix_release_thresholds();
    install_signal_handlers();
    // A contained score panic is reported as a `panic` error by the command
    // that caught it, so it does not also print over the output.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !rustel_runtime::panic_is_contained() {
            default_hook(info);
        }
    }));
    // The command line reports recoverable notices and progress on stderr;
    // the library collects them unless its host asks for this.
    rustel_voice::set_default_direct_diagnostic_logging(true);
    // All work runs on a thread with an explicit stack. Pattern queries
    // recurse once per graph node, and a legitimately deep native graph
    // (which the recursion bound admits) overflows the platform default
    // main-thread stack under debug-profile frame sizes. An explicit stack
    // gives every platform and build profile the same headroom.
    // On macOS the pads arrive, the plugins are created and released, and
    // the studio's video windows exist only on the main thread, which would
    // otherwise sit in the join of the worker. The service is registered before the worker starts, so no
    // plugin step can run before the main thread serves it.
    #[cfg(feature = "vst")]
    rustel_runtime::vst::install_main_service();
    let worker = std::thread::Builder::new()
        .name("rustel".into())
        .stack_size(rustel_runtime::QUERY_WORKER_STACK_BYTES)
        .spawn(run)
        .expect("spawn the rustel worker thread");
    #[cfg(any(
        feature = "gamepad",
        feature = "vst",
        all(feature = "studio", feature = "video")
    ))]
    pump_the_main_thread(|| !worker.is_finished());
    let outcome = worker
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    // The outputs of the run ended with the worker. The plugins end before
    // the process does, on the main thread on macOS, so the main thread
    // serves them while a thread of its own waits for their end.
    #[cfg(feature = "vst")]
    {
        let ending = std::thread::spawn(rustel_runtime::vst::shutdown);
        pump_the_main_thread(|| !ending.is_finished());
        ending
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    }
    // The run is over; a console handler standing in front of the process
    // exit on our behalf can stand down.
    #[cfg(windows)]
    SHUTDOWN_SETTLED.store(true, std::sync::atomic::Ordering::SeqCst);
    match outcome {
        Ok(()) => {
            // A run that completed AFTER a signal still exited because of it.
            match interrupted_by() {
                Some(signal) => ExitCode::from(128u8.saturating_add(signal as u8)),
                None => ExitCode::SUCCESS,
            }
        }
        // An interrupt is not a failure to report as one: same 128 + signal
        // exit as a run that was signalled mid-flight, so a caller sees one
        // outcome for "the user stopped it" however early it arrived.
        Err(RuntimeError::Interrupted(signal)) => {
            ExitCode::from(128u8.saturating_add(signal as u8))
        }
        // Stopped part way. Reported as the SAME outcome as an interrupt that
        // arrived before the work started: from the caller's side both are "the
        // user stopped it", and the signal number is what distinguishes them.
        Err(RuntimeError::Cancelled) => match interrupted_by() {
            Some(signal) => ExitCode::from(128u8.saturating_add(signal as u8)),
            None => ExitCode::from(exit::FAILURE),
        },
        Err(err) => {
            // A bounded evaluator may surface its own error immediately after
            // a signal arrived. The user's stop is still the controlling
            // outcome; do not relabel it as evaluation/resource failure merely
            // because that boundary won the final instruction race.
            if let Some(signal) = interrupted_by() {
                return ExitCode::from(128u8.saturating_add(signal as u8));
            }
            let kind = err.kind();
            // Errors go to stderr; stdout stays reserved for the command's own
            // output. Text for a person unless the command was asked for
            // JSON, in which case the one-line envelope a script can parse -
            // never a mix, whichever stream is a pipe.
            let message = err.to_string();
            if json_asked() {
                let envelope = serde_json::json!({
                    "error": {
                        "kind": kind,
                        "message": message,
                    }
                });
                eprintln!("{envelope}");
            } else {
                // The kind is the label; a message that repeats it says it once.
                let message = message
                    .strip_prefix(&format!("{kind}: "))
                    .unwrap_or(&message);
                let on = style::stderr_on();
                let message = style::safe_source(message);
                eprintln!("{}", style::red(on, &format!("✗ {kind}: {message}")));
            }
            ExitCode::from(exit_code_for(kind))
        }
    }
}

fn run() -> Result<(), RuntimeError> {
    // Apply display flags before clap renders help or a parse error.
    let args: Vec<_> = std::env::args_os().collect();
    NO_COLOR_MODE.store(
        args.iter()
            .skip(1)
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--no-color" || arg == "--plain"),
        std::sync::atomic::Ordering::Relaxed,
    );
    if args.len() == 1 {
        Cli::command()
            .print_help()
            .map_err(|error| RuntimeError::Message(error.to_string()))?;
        outln!();
        return Ok(());
    }
    let cli = Cli::try_parse_from(&args).unwrap_or_else(|mut error| {
        if let Some(tip) = play_tip(&error) {
            error.insert(
                clap::error::ContextKind::Suggested,
                clap::error::ContextValue::StyledStrs(vec![tip.into()]),
            );
        }
        error.exit()
    });
    QUIET_MODE.store(cli.quiet, std::sync::atomic::Ordering::Relaxed);
    NO_INPUT_MODE.store(cli.no_input, std::sync::atomic::Ordering::Relaxed);
    NO_COLOR_MODE.store(
        cli.no_color || cli.plain,
        std::sync::atomic::Ordering::Relaxed,
    );
    // The scan reads each bundle in a process of its own, so a plugin fault
    // at the read does not end this one. The audio of a plugin runs in this
    // process: a chain of plugins then costs its plugins and no more.
    #[cfg(feature = "vst")]
    if let Ok(program) = std::env::current_exe() {
        rustel_runtime::vst::set_worker(program, vec!["vst".into(), "--worker".into()]);
    }
    let json = cli.wants_json();
    JSON_MODE.store(json, std::sync::atomic::Ordering::Relaxed);
    rustel_runtime::set_progress_json(json);
    let verbosity = cli.verbose;
    let dispatch = cli.acceleration.dispatch();
    let check_updates = cli.checks_for_updates(
        std::io::stdin().is_terminal()
            && rustel_runtime::stdio::out().is_terminal()
            && std::io::stderr().is_terminal(),
        std::env::var_os("CI").is_some_and(|value| !value.is_empty()),
    );
    run_command(cli.command, verbosity, dispatch, check_updates)
}

// The test-only observer reads the constructed config before it is returned.
#[allow(clippy::let_and_return)]
fn session_config(dispatch: rustel_audio::DspDispatch) -> SessionConfig {
    let config = SessionConfig::default().with_dsp_dispatch(dispatch);
    #[cfg(test)]
    dsp_selection_tests::BUILT_DISPATCH.set(Some(config.dsp_dispatch));
    config
}

#[cfg(feature = "device-audio")]
fn live_output_options(
    session: &Session,
    buffer_frames: Option<u32>,
) -> rustel_audio::LiveOutputOptions {
    let options =
        rustel_audio::LiveOutputOptions::default().with_dispatch(session.config().dsp_dispatch);
    match buffer_frames {
        Some(frames) => {
            options.with_buffer_preference(rustel_audio::AudioBufferPreference::Frames(frames))
        }
        None => options,
    }
}

/// A file path that names the standard output of the process, as
/// `/dev/stdout` does, opens the null device after the move of that output.
/// The path of the kept copy takes its place, so a render still goes down a
/// pipe.
#[cfg(all(unix, feature = "vst", not(test)))]
fn with_output_kept(mut command: Command) -> Command {
    if let Command::Render {
        output: Some(path), ..
    }
    | Command::Replay {
        export: Some(path), ..
    } = &mut command
        && let Some(kept) = rustel_runtime::stdio::path_to_out(path)
    {
        *path = kept;
    }
    command
}

/// Keep the live callback on the accepted Session setting without reopening it.
#[cfg(feature = "device-audio")]
fn sync_live_polyphony(session: &Session, device: &rustel_audio::LiveScalarDevice) {
    device.set_max_polyphony(session.max_polyphony());
}

fn run_command(
    command: Command,
    verbosity: u8,
    dispatch: rustel_audio::DspDispatch,
    check_updates: bool,
) -> Result<(), RuntimeError> {
    if check_updates {
        match &command {
            #[cfg(feature = "studio")]
            Command::Lsp { .. } | Command::Studio { .. } => {}
            _ => rustel_runtime::updates::check_for_updates(|message| eprintln!("{message}")),
        }
    }
    // A plugin prints when it wants. A command that hosts plugins keeps its
    // output for itself, and the standard output of the process goes to the
    // null device: see `rustel_runtime::stdio`. A test calls this function
    // in the process of the test runner, which reports on that output.
    #[cfg(all(feature = "vst", not(test)))]
    let command = if matches!(
        command,
        Command::Play(_)
            | Command::Check { .. }
            | Command::Render { .. }
            | Command::Trace { .. }
            | Command::Replay { .. }
            | Command::Vst { worker: None, .. }
    ) {
        #[cfg(unix)]
        let command = with_output_kept(command);
        rustel_runtime::stdio::keep_clear();
        command
    } else {
        command
    };
    match command {
        Command::Play(musician) => run_musician(*musician, verbosity, dispatch),
        Command::Config { command } => {
            match command {
                ConfigCommand::Get {
                    key: ConfigKey::CheckUpdates,
                } => outln!("{}", rustel_runtime::settings::check_updates()?),
                ConfigCommand::Set {
                    key: ConfigKey::CheckUpdates,
                    value,
                } => rustel_runtime::settings::set_check_updates(value)?,
            }
            Ok(())
        }
        #[cfg(feature = "studio")]
        Command::Studio {
            file,
            cps,
            lang,
            link,
            room,
            theme,
            list_themes,
            probe_terminal,
            output,
            buffer_frames,
            input,
            sample_access,
            save_session,
            no_save_session,
            session_file,
            prebake,
            performance_events,
            #[cfg(feature = "remote-control")]
            remote_control,
            #[cfg(feature = "remote-control")]
            auth_token,
        } => {
            if prebake.is_some() {
                return Err(RuntimeError::Message(
                    "the studio keeps its own prebakes: open the settings sheet (^O) and \
                     press Enter on \"global prebake\" or \"local prebake\". The global one is \
                     a file beside studio.json, the local one lives in the set's \
                     rustel-set.json. --prebake belongs to `rustel play <score>`"
                        .into(),
                ));
            }
            if probe_terminal {
                let features = rustel_studio::terminal::probe_terminal();
                outln!(
                    "{}",
                    serde_json::json!({
                        "terminal": features.name,
                        "truecolor": features.truecolor,
                        "keyboard": features.keyboard,
                        "kitty_graphics": features.kitty_graphics,
                        "sixel": features.sixel,
                        "fine_glyphs": features.fine_glyphs,
                        "sync_output": features.sync_output,
                        "cell_pixels": features.cell_pixels,
                        "pixel_mouse": features.pixel_mouse,
                        "tier": features.default_tier().label(),
                    })
                );
                return Ok(());
            }
            if list_themes {
                outln!(
                    "{}",
                    serde_json::json!({
                        "themes": rustel_studio::theme::Theme::available_names(),
                        "directory": rustel_studio::theme::theme_directory()
                            .map(|path| path.display().to_string()),
                    })
                );
                return Ok(());
            }
            let cps = parse_cps(cps)?;
            let session =
                with_sample_access(session_config(dispatch).with_cps(cps), &sample_access)?;
            let cancellation = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let _interrupt_watcher = watch_for_studio_interrupt(cancellation.clone());
            let recording = (!no_save_session).then(|| rustel_studio::RecordingOptions {
                mode: save_session.unwrap_or(SessionModeArg::Normal).into(),
                file: session_file,
            });
            // Studio knows each plugin by name before the first use. The
            // scan runs in the background and costs the start no time.
            #[cfg(feature = "vst")]
            rustel_runtime::vst::scan_in_background();
            rustel_studio::run(rustel_studio::StudioOptions {
                path: file,
                lang,
                session,
                theme,
                output,
                output_buffer_frames: buffer_frames,
                input,
                link,
                room,
                cancellation: Some(cancellation),
                recording,
                build_features: BUILD_FEATURES,
                performance_events,
                check_updates,
                #[cfg(feature = "remote-control")]
                remote_control,
                #[cfg(feature = "remote-control")]
                auth_token,
                ..rustel_studio::StudioOptions::new(PathBuf::new())
            })
        }
        Command::ClearScoreCache { options } => {
            let path = rustel_runtime::score_sample_cache_dir();
            let status = if options.dry_run {
                "dry_run"
            } else {
                confirm_cache_clear(&path, &options)?;
                let empty = directory_sizes(&path).is_empty();
                rustel_runtime::clear_score_sample_cache().map_err(RuntimeError::Message)?;
                if empty { "empty" } else { "cleared" }
            };
            outln!(
                "{}",
                serde_json::json!({
                    "score_sample_cache": {
                        "status": status,
                        "scope": "score-selected responses; pinned and host-trusted files are kept",
                        "path": path.display().to_string(),
                    }
                })
            );
            Ok(())
        }
        Command::Samples { command } => match command {
            SamplesCommand::Cache { packs, list, json } => run_samples_cache(&packs, list, json),
            SamplesCommand::List {
                pack,
                category,
                cached,
                source,
                sample_access,
                json,
            } => run_samples_list(
                &pack,
                category.as_deref(),
                cached,
                &source,
                &sample_access,
                json,
            ),
            SamplesCommand::Audition {
                sound,
                stdio,
                source,
                note,
                gain,
                duration,
                output,
                buffer_frames,
                sample_access,
                json,
            } => run_samples_audition(
                sound,
                stdio,
                source,
                note,
                gain,
                duration,
                output,
                buffer_frames,
                sample_access,
                json,
                dispatch,
            ),
            SamplesCommand::Clear { json, options } => run_samples_clear(json, &options),
        },
        Command::WatchCode => run_watch_code(),
        Command::MidiMonitor {
            port,
            duration,
            json,
            learn,
            timing,
        } => run_midi_monitor(
            port.as_deref(),
            duration,
            json,
            quiet_asked(),
            learn,
            timing,
        ),
        Command::GamepadMonitor { duration } => run_gamepad_monitor(duration),
        Command::Devices { json } => run_devices(json),
        Command::Vst {
            name,
            filter,
            json,
            rescan,
            worker,
        } => vst::run_vst(name.as_deref(), filter.as_deref(), json, rescan, worker),
        Command::Doctor { json } => run_doctor(json, dispatch),
        #[cfg(feature = "studio")]
        Command::Doc { name, all, json } => run_doc(name.as_deref(), all, json),
        #[cfg(feature = "studio")]
        Command::Lsp { stdio: _ } => lsp::run_stdio(),
        Command::MidiList { json } => run_midi_list(json),
        Command::Completions { shell, install } => {
            let shell = match shell.or_else(shell_from_environment) {
                Some(shell) => shell,
                None => {
                    return Err(RuntimeError::Message(
                        "say which shell: completions bash | zsh | fish | elvish | powershell"
                            .into(),
                    ));
                }
            };
            if install {
                install_completions(shell)
            } else {
                run_completions(shell);
                Ok(())
            }
        }
        Command::ServeSamples {
            dir,
            port,
            host,
            allow_origins,
        } => {
            let dir = dir.unwrap_or_else(|| PathBuf::from("."));
            rustel_runtime::sample_server::serve_until_with_origins(
                &dir,
                &host,
                port,
                &allow_origins,
                &|| interrupted_by().is_some(),
            )
            .map_err(RuntimeError::Message)
        }
        Command::Replay {
            // Read through the JSON mode the whole run shares, the way
            // every other command's is.
            json: _,
            session,
            out,
            output,
            speed,
            from,
            export,
            format,
            duration,
            follow,
            score_events,
            sample_access,
        } => run_replay(
            &session,
            ReplayRun {
                out,
                output,
                speed,
                from,
                export,
                export_format: format,
                duration,
                follow,
                score_events,
                sample_access,
            },
            verbosity,
            dispatch,
        ),
        Command::Check {
            input,
            prebake,
            no_samples,
            outline,
            json,
        } => {
            let source = read_source(&input)?;
            let mut session = Session::with_config(with_offline_access(
                session_config(dispatch),
                &input.sample_access,
            )?)?;
            if !rustel_runtime::sounds::samples_imports(&source).is_empty() {
                session.set_direct_diagnostic_logging(false);
            }
            let library = if no_samples {
                None
            } else {
                if session.enable_default_samples().is_ok() {
                    session.wait_for_sample_loads(std::time::Duration::from_secs(5));
                }
                session.sample_library().cloned()
            };
            // The static lint does not run the score. It cannot see a name
            // that fails to resolve only at evaluation, or a score that
            // throws. The dry evaluation in `check_score` catches those.
            // A prebake that fails is a finding of the check, reported in
            // its list and its JSON, not an error before them.
            let (context, prebake_error) = match load_prebake(&mut session, prebake.as_deref()) {
                Ok(context) => (context, None),
                Err(error) => (rustel_runtime::lint::LintContext::default(), Some(error)),
            };
            let mut check = rustel_runtime::score_check::check_score_with(
                &source,
                input.language(),
                library.as_deref(),
                &mut session,
                &EVALUATION_CANCELLED,
                &context,
            );
            if let Some(error) = prebake_error {
                check.engine = None;
                check.eval_error = Some(rustel_runtime::score_check::EvalError {
                    message: format!("the prebake failed: {error}"),
                    line: None,
                });
            }
            let failures = sample_import_failures(&source, &mut session);
            // The lint may have placed the same finding already.
            for failure in failures.placed {
                if !check.diagnostics.contains(&failure) {
                    check.diagnostics.push(failure);
                }
            }
            if !failures.unplaced.is_empty() {
                check
                    .eval_error
                    .get_or_insert(rustel_runtime::score_check::EvalError {
                        message: failures.unplaced.join("; "),
                        line: None,
                    });
            }
            // The outline reads JavaScript: a score in another language has none.
            let score_outline = (outline && input.language() == Language::Strudel)
                .then(|| rustel_runtime::outline(&source));
            let diagnostics = &check.diagnostics;
            let problems = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.level != rustel_runtime::lint::Level::Note)
                .count();
            let has_issues = problems > 0 || check.eval_error.is_some();
            let level_name = |level: rustel_runtime::lint::Level| match level {
                rustel_runtime::lint::Level::Syntax => "syntax",
                rustel_runtime::lint::Level::Value => "value",
                rustel_runtime::lint::Level::Note => "note",
            };
            let line_of = |from: usize| {
                let end = source.floor_char_boundary(from.min(source.len()));
                source[..end].bytes().filter(|byte| *byte == b'\n').count() + 1
            };
            if json {
                for diagnostic in diagnostics {
                    outln!(
                        "{}",
                        serde_json::json!({
                            "check": {
                                "level": level_name(diagnostic.level),
                                "line": line_of(diagnostic.from),
                                "from": diagnostic.from,
                                "to": diagnostic.to,
                                "message": diagnostic.message,
                            }
                        })
                    );
                }
                if let Some(eval_error) = &check.eval_error {
                    outln!(
                        "{}",
                        serde_json::json!({
                            "check": {
                                "level": "error",
                                "line": eval_error.line,
                                "message": eval_error.message,
                            }
                        })
                    );
                }
                let mut summary = serde_json::Map::new();
                summary.insert(
                    "status".into(),
                    serde_json::Value::from(if has_issues { "error" } else { "ok" }),
                );
                summary.insert(
                    "engine".into(),
                    serde_json::Value::from(check.engine.map(rustel_runtime::ScoreEngine::name)),
                );
                summary.insert(
                    "script_line".into(),
                    serde_json::Value::from(
                        check
                            .engine
                            .and_then(rustel_runtime::ScoreEngine::script_line),
                    ),
                );
                if let Some(result) = score_outline {
                    match result {
                        Ok(nodes) => {
                            let items: Vec<_> = nodes
                                .iter()
                                .map(|node| {
                                    let engine = if rustel_runtime::outline_node_is_native(node) {
                                        "native"
                                    } else {
                                        "script"
                                    };
                                    serde_json::json!({
                                        "depth": node.depth,
                                        "line": node.line,
                                        "start": node.start,
                                        "label": node.label,
                                        "engine": engine,
                                    })
                                })
                                .collect();
                            summary.insert("outline".into(), serde_json::Value::Array(items));
                        }
                        Err(message) => {
                            summary.insert("outline".into(), serde_json::Value::Null);
                            summary
                                .insert("outline_error".into(), serde_json::Value::String(message));
                        }
                    }
                }
                outln!(
                    "{}",
                    serde_json::json!({ "check": serde_json::Value::Object(summary) })
                );
            } else {
                let on = style::stdout_on();
                let engine = format_check_engine(on, check.engine);
                if let Some(result) = &score_outline {
                    print_check_outline(on, result);
                }
                if !has_issues && diagnostics.is_empty() {
                    outln!("{}{engine}", style::green(on, "✓ no issues found"));
                } else {
                    for diagnostic in diagnostics {
                        let badge = match diagnostic.level {
                            rustel_runtime::lint::Level::Syntax => {
                                style::red(on, level_name(diagnostic.level))
                            }
                            rustel_runtime::lint::Level::Value => {
                                style::yellow(on, level_name(diagnostic.level))
                            }
                            rustel_runtime::lint::Level::Note => {
                                style::cyan(on, level_name(diagnostic.level))
                            }
                        };
                        outln!(
                            "{} {} {}",
                            badge,
                            style::dim(on, &format!("line {}", line_of(diagnostic.from))),
                            style::safe_source(&diagnostic.message)
                        );
                    }
                    if let Some(eval_error) = &check.eval_error {
                        let badge = style::red(on, "error");
                        let message = style::safe_source(&eval_error.message);
                        match eval_error.line {
                            Some(line) => outln!(
                                "{} {} {}",
                                badge,
                                style::dim(on, &format!("line {line}")),
                                message
                            ),
                            None => outln!("{} {}", badge, message),
                        }
                    }
                    if has_issues {
                        let total = problems + usize::from(check.eval_error.is_some());
                        outln!(
                            "{}{engine}",
                            style::red(on, &format!("{total} issue(s) found"))
                        );
                    } else {
                        outln!(
                            "{}{engine}",
                            style::cyan(
                                on,
                                &format!("{} note(s); no issues found", diagnostics.len())
                            )
                        );
                    }
                }
            }
            if has_issues {
                Err(RuntimeError::Message(
                    "check found issues; see findings on stdout".into(),
                ))
            } else {
                Ok(())
            }
        }
        Command::Query {
            input,
            prebake,
            begin,
            end,
            json,
        } => {
            let mut session = Session::with_config(with_offline_access(
                session_config(dispatch),
                &input.sample_access,
            )?)?;
            let _watcher = watch_for_interrupt(session.transport());
            // A query plays nothing, so the library starts only for a
            // getDuration call.
            session.enable_default_samples_on_demand();
            let source = read_source(&input)?;
            if !rustel_runtime::sounds::samples_imports(&source).is_empty() {
                session.set_direct_diagnostic_logging(false);
            }
            let context = load_prebake(&mut session, prebake.as_deref())?;
            // Check sound names only in `check`, which has the sample library.
            if let Some(reason) =
                rustel_runtime::lint::rejection_with(&source, input.language(), None, &context)
            {
                return Err(RuntimeError::Js(reason));
            }
            #[cfg(feature = "device-audio")]
            session.consume_audio_confirmations();
            session.evaluate_cancellable(&source, input.language(), &EVALUATION_CANCELLED)?;
            let failures = sample_import_failures(&source, &mut session);
            if let Some(reason) = rustel_runtime::lint::rejection_of(&source, &failures.placed)
                .or_else(|| (!failures.unplaced.is_empty()).then(|| failures.unplaced.join("; ")))
            {
                return Err(RuntimeError::Js(reason));
            }
            let begin = parse_fraction(&begin)?;
            let end = parse_fraction(&end)?;
            let report = session.played_query_report(begin, end)?;
            #[cfg(feature = "hydra")]
            if session
                .take_pending_hydra()
                .is_some_and(|candidate| !candidate.is_empty())
            {
                const MESSAGE: &str = "query lists pattern events only; it does not render or verify this score's Hydra visuals. Run `rustel studio` to inspect them";
                notice(
                    serde_json::json!({ "hydra": { "status": "not-rendered", "message": MESSAGE } }),
                    || format!("note: {MESSAGE}"),
                );
            }
            if json {
                outln!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(json_err)?
                );
            } else {
                print_query_report(&report);
            }
            // Print the report before returning a failure for a thrown query.
            if let Some(message) = report.query_threw {
                return Err(RuntimeError::Message(format!(
                    "the pattern threw while querying: {message}"
                )));
            }
            Ok(())
        }
        Command::Trace {
            input,
            duration,
            cps,
            device_audio,
            watch,
            json,
            score_events,
        } => {
            if watch {
                // Validate before `load_source`: `--watch -` must be rejected
                // immediately, not block forever reading stdin before the CLI
                // admits that stdin cannot be watched.
                let _ = watch_file(&input)?;
            }
            let cps = parse_cps(cps)?;
            let mut session = Session::with_config(with_sample_access(
                session_config(dispatch).with_cps(cps),
                &input.sample_access,
            )?)?;
            // A trace plays no sample, but a getDuration call reads one.
            session.enable_default_samples_for_durations();
            let live_output = LiveOutput::new(verbosity, false, json_asked());
            if watch {
                session.set_direct_diagnostic_logging(live_output.structured());
            }
            let _watcher = watch_for_interrupt(session.transport());
            if watch {
                // A leftover typo in the file must not kill `--watch`: start
                // the device, play silence, and install the next valid save.
                let (loaded, initial_error) =
                    load_watch_score(&mut session, &input, &EVALUATION_CANCELLED)?;
                return play_live(
                    &mut session,
                    &input,
                    true,
                    None,
                    &loaded,
                    initial_error,
                    None,
                    Vec::new(),
                    false,
                    score_events,
                    Vec::new(),
                    None,
                    None,
                    false,
                    None,
                    None,
                    None,
                    false,
                    false,
                    None,
                    live_output,
                );
            }
            // Keep exact seconds. Convert bars with the score's tempo.
            let length = duration
                .as_deref()
                .map(parse_render_length)
                .transpose()?
                .unwrap_or(RenderLength::Seconds(2.0));
            load_source(&mut session, &input, &EVALUATION_CANCELLED)?;
            let duration = match length {
                RenderLength::Seconds(seconds) => seconds,
                RenderLength::Cycles(cycles) => cycles / session.config().cps,
            };
            let duration = parse_positive_seconds("duration", duration)?;
            let mut report = play(&mut session, duration, device_audio)?;
            // An onset at the very end starts after the run, so the trace
            // leaves it out, as export does.
            let end = report.duration_secs;
            report.onsets.retain(|onset| onset.target_time < end);
            if json {
                outln!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(json_err)?
                );
            } else {
                let on = style::stdout_on();
                outln!(
                    "{} {:.3} s at {} cps through {}, {} onsets",
                    style::green(on, "played"),
                    report.duration_secs,
                    report.cps,
                    style::bold(on, &report.audio_backend),
                    report.onsets.len(),
                );
            }
            // The one aside follows the same switch as every other notice, so
            // a run a script is reading never grows a sentence.
            notice(serde_json::json!({ "note": &report.note }), || {
                format!("note: {}", report.note)
            });
            // Print the report before returning a failure for a thrown query.
            if let Some(message) = report.query_threw {
                return Err(RuntimeError::Message(format!(
                    "the pattern threw while querying: {message}"
                )));
            }
            Ok(())
        }
        Command::Render {
            input,
            prebake,
            duration,
            cycles,
            until_silence,
            silence_floor,
            silence_hold,
            cps,
            output,
            format,
            ppq,
            meter,
            stems,
            sample_rate,
            // Folded into the run's one JSON switch at parse time.
            json: _,
        } => {
            let cps = parse_cps(cps)?;
            let format = format.unwrap_or_else(|| {
                output
                    .as_deref()
                    .map_or(RenderCliFormat::ScalarWav, format_for_output)
            });
            if format != RenderCliFormat::Midi && (ppq.is_some() || meter.is_some()) {
                return Err(RuntimeError::Message(
                    "--ppq and --meter are only for MIDI output".into(),
                ));
            }
            if until_silence && format == RenderCliFormat::Midi {
                return Err(RuntimeError::Message(
                    "--until-silence needs audio output; a MIDI file ends at the requested length"
                        .into(),
                ));
            }
            if stems
                && !matches!(
                    format,
                    RenderCliFormat::ScalarWav | RenderCliFormat::ScalarF32
                )
            {
                return Err(RuntimeError::Message(
                    "--stems writes WAV stems beside a WAV export, so it needs a WAV format".into(),
                ));
            }
            let output = match output {
                Some(output) => output,
                None => default_render_output(input.file.as_deref(), format),
            };
            if format == RenderCliFormat::Midi {
                let extension = output
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(str::to_ascii_lowercase);
                if !matches!(extension.as_deref(), None | Some("mid" | "midi")) {
                    notice(
                        serde_json::json!({
                            "midi_output_extension": { "path": output.display().to_string() }
                        }),
                        || {
                            format!(
                                "warning: {} does not end in .mid; writing MIDI as asked",
                                output.display()
                            )
                        },
                    );
                }
            }
            let midi_options = if format == RenderCliFormat::Midi {
                let meter = match meter.as_deref() {
                    Some(text) => parse_meter(text)?,
                    None => rustel_smf::Meter::FOUR_FOUR,
                };
                Some(rustel_smf::SmfOptions {
                    ppq: ppq.unwrap_or(rustel_smf::DEFAULT_PPQ),
                    meter,
                })
            } else {
                None
            };
            let length = match (cycles, duration.as_deref()) {
                (Some(cycles), _) => {
                    RenderLength::Cycles(parse_positive_seconds("cycles", cycles)?)
                }
                (None, Some(text)) => parse_render_length(text)?,
                (None, None) => RenderLength::Cycles(DEFAULT_RENDER_CYCLES),
            };
            let mut session = Session::with_config(with_offline_access(
                session_config(dispatch)
                    .with_cps(cps)
                    .with_sample_rate(sample_rate),
                &input.sample_access,
            )?)?;
            let _watcher = watch_for_interrupt(session.transport());
            // Armed before the score runs, so a getDuration call starts the
            // library as a sound does. A MIDI file plays no sample.
            if midi_options.is_none() {
                session.enable_default_samples_on_demand();
            } else {
                session.enable_default_samples_for_durations();
            }
            if let Some(path) = &prebake {
                let source = read_bounded_file(path, "prebake")?;
                session.evaluate_prebake_cancellable(&source, &EVALUATION_CANCELLED)?;
            }
            // A score that defines no pattern is refused, as play refuses it,
            // rather than written as a silent file.
            let score = read_source(&input)?;
            #[cfg(feature = "device-audio")]
            session.consume_audio_confirmations();
            session.evaluate_playable_cancellable(
                &score,
                input.language(),
                &EVALUATION_CANCELLED,
            )?;
            if let Some(options) = midi_options {
                session.set_midi_export_options(options)?;
            }
            let score_cps = session.config().cps;
            let (mut duration, whole_cycles) = length.on_a_cycle(score_cps);
            // A tempo lane can change the tempo on the way, so a bounce that
            // ends on a cycle ends at that cycle. Its length here is only a
            // first guess, which the render checks against the cap once it
            // knows.
            if let Some(cycles) = whole_cycles {
                session.set_render_cycles(Some(cycles));
            }
            // A count of cycles is checked against the cap by the render. A
            // length in seconds past the cap is refused here.
            if let RenderLength::Cycles(_) = length {
                duration = duration.min(MAX_DURATION_SECS);
            }
            let duration = parse_positive_seconds("duration", duration)?;
            if until_silence {
                if !silence_floor.is_finite() || silence_floor > 0.0 {
                    return Err(RuntimeError::Message(format!(
                        "--silence-floor is dBFS and must be at or below 0, got {silence_floor}"
                    )));
                }
                let hold = parse_positive_seconds("silence-hold", silence_hold)?;
                let floor = 10f64.powf(silence_floor / 20.0) as f32;
                session.stop_export_when_silent(floor, std::time::Duration::from_secs_f64(hold));
                session.set_render_tail(RENDER_TAIL_CEILING_SECS);
            }
            session.set_stems_export(stems);
            let report = session.render(duration, &output, format.into())?;
            for message in &report.unknown_chords {
                notice(
                    serde_json::json!({ "unknown_chord": { "message": message } }),
                    || format!("warning: {message}"),
                );
            }
            for message in report.midi.iter().flat_map(|midi| &midi.warnings) {
                notice(
                    serde_json::json!({ "midi_warning": { "message": message } }),
                    || format!("warning: {message}"),
                );
            }
            if json_asked() {
                outln!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(json_err)?
                );
            } else {
                let on = style::stdout_on();
                if format == RenderCliFormat::Midi {
                    let midi = report.midi.as_ref();
                    let tracks = midi.map_or(0, |midi| midi.tracks);
                    let notes = midi.map_or(0, |midi| midi.notes);
                    let skipped = midi.map_or(0, |midi| midi.skipped_unsupported);
                    outln!(
                        "{} {} - {} bpm, {}, {} track{}, {} note{}{}",
                        style::green(on, "wrote"),
                        style::bold(on, &report.path),
                        midi.map_or_else(|| "?".to_owned(), |midi| format_tempo(midi.tempo_bpm)),
                        midi.map_or("-", |midi| midi.meter.as_str()),
                        tracks,
                        if tracks == 1 { "" } else { "s" },
                        notes,
                        if notes == 1 { "" } else { "s" },
                        if skipped > 0 {
                            format!(", {skipped} skipped")
                        } else {
                            String::new()
                        },
                    );
                } else {
                    let seconds = report.duration_secs;
                    // A bounce of cycles says the count asked: a tempo lane
                    // can make a cycle last more or less than the session
                    // tempo says. A silence stop can end it early.
                    let cycles = match length {
                        RenderLength::Cycles(cycles) if !until_silence => cycles,
                        _ => seconds * score_cps,
                    };
                    let format_text = match format {
                        RenderCliFormat::ScalarWav => "16-bit stereo WAV",
                        RenderCliFormat::ScalarF32 => "32-bit float stereo WAV",
                        RenderCliFormat::Mp3 => "320 kbps MP3",
                        RenderCliFormat::OnsetJson => "onset JSON",
                        RenderCliFormat::Wav => "silent WAV",
                        RenderCliFormat::Midi => "Type 1 MIDI file",
                    };
                    outln!(
                        "{} {} - {:.1} s, {} cycles{}, {} at {} Hz, {} onset{}",
                        style::green(on, "wrote"),
                        style::bold(on, &report.path),
                        seconds,
                        format_cycles(cycles),
                        if whole_cycles.is_some() {
                            ""
                        } else {
                            " (as asked)"
                        },
                        format_text,
                        report.sample_rate,
                        report.onset_count,
                        if report.onset_count == 1 { "" } else { "s" },
                    );
                    let audio = matches!(
                        format,
                        RenderCliFormat::ScalarWav
                            | RenderCliFormat::ScalarF32
                            | RenderCliFormat::Mp3
                    );
                    // The rule, not a claim about this take: the length on the
                    // line above says how it ended.
                    if until_silence && audio {
                        outln!(
                            "{}",
                            style::dim(
                                on,
                                &format!(
                                    "until silence: after the length asked for, the take ends once the music stays under {silence_floor} dBFS for {silence_hold} s, and that silence is cut; the tail runs {RENDER_TAIL_CEILING_SECS} s at most"
                                )
                            )
                        );
                    }
                }
            }
            // Written, but not the score: see `RenderReport::failure`.
            if let Some(message) = report.failure() {
                return Err(RuntimeError::Message(message));
            }
            Ok(())
        }
        Command::ImportMidi {
            input,
            output,
            force,
            json,
        } => midi_import::import_midi(input, output, force, json),
        Command::Bench {
            input,
            begin,
            end,
            iterations,
            json,
        } => bench::run_bench(dispatch, &input, &begin, &end, iterations, json),
        Command::Validate { input, json } => {
            let mut session = Session::with_config(with_offline_access(
                session_config(dispatch),
                &input.sample_access,
            )?)?;
            let _watcher = watch_for_interrupt(session.transport());
            session.enable_default_samples_on_demand();
            load_source(&mut session, &input, &EVALUATION_CANCELLED)?;
            let source_name = match &input.file {
                Some(path) => path.display().to_string(),
                None => "<eval>".into(),
            };
            if json {
                outln!(
                    "{}",
                    serde_json::json!({
                        "validate": { "status": "valid", "source": source_name }
                    })
                );
            } else {
                let on = style::stdout_on();
                outln!(
                    "{} {}",
                    style::green(on, "✓ valid"),
                    style::dim(on, &source_name)
                );
            }
            Ok(())
        }
    }
}

/// Format the score engine suffix for `rustel check` text output.
fn format_check_engine(on: bool, engine: Option<rustel_runtime::ScoreEngine>) -> String {
    match engine {
        None => String::new(),
        Some(rustel_runtime::ScoreEngine::Native) => format!(" {}", style::dim(on, "· native")),
        Some(rustel_runtime::ScoreEngine::Script { line: Some(line) }) => {
            format!(
                " {}",
                style::yellow(on, &format!("· script engine, line {line} needs it"))
            )
        }
        Some(rustel_runtime::ScoreEngine::Script { line: None }) => {
            format!(" {}", style::yellow(on, "· script engine"))
        }
    }
}

/// Print the parsed outline tree for `rustel check --outline`.
fn print_check_outline(on: bool, outline: &Result<Vec<rustel_runtime::OutlineNode>, String>) {
    match outline {
        Err(message) => {
            outln!(
                "{} {}",
                style::dim(on, "outline:"),
                style::safe_source(message)
            );
        }
        Ok(nodes) if nodes.is_empty() => {
            outln!("{}", style::dim(on, "outline: empty"));
        }
        Ok(nodes) => {
            let line_width = nodes
                .iter()
                .map(|node| node.line)
                .max()
                .unwrap_or(1)
                .to_string()
                .len();
            for node in nodes {
                let badge = if rustel_runtime::outline_node_is_native(node) {
                    style::green(on, "native")
                } else {
                    style::yellow(on, "script")
                };
                let line = style::dim(on, &format!("line {:>line_width$}", node.line));
                let indent = " ".repeat(usize::from(node.depth) * 2);
                let branch = if node.depth == 0 { "" } else { "· " };
                let label = style::safe_source(&node.label);
                outln!("{badge}  {line}  {indent}{branch}{label}");
            }
        }
    }
}

/// The tip for a score path in the place of a command, as in
/// `rustel song.strudel`.
///
/// clap names the closest command for a misspelled one. A word with a dot or
/// a path separator, or the name of a file on disk, is a score.
fn play_tip(error: &clap::Error) -> Option<String> {
    if error.kind() != clap::error::ErrorKind::InvalidSubcommand {
        return None;
    }
    let Some(clap::error::ContextValue::String(word)) =
        error.get(clap::error::ContextKind::InvalidSubcommand)
    else {
        return None;
    };
    (word.contains(['/', '\\', '.']) || std::path::Path::new(word).exists())
        .then(|| format!("to play a score, run `rustel play {word}`"))
}

/// Resolve a name in the reference catalogue with the same precedence as
/// `rustel doc` and the studio panel: score entries win, Hydra entries next,
/// graph-only names last.
#[cfg(feature = "studio")]
pub(crate) fn resolve_doc_entry<'a>(
    reference: &'a rustel_studio::reference::Reference,
    name: &str,
) -> Option<&'a rustel_studio::reference::Entry> {
    use rustel_studio::reference::ReferenceScope;
    // SuperCollider names keep their case, so `Saw` is the UGen, not `saw`.
    #[cfg(feature = "supercollider")]
    if let Some(entry) = reference
        .lookup_in(name, ReferenceScope::SuperCollider)
        .and_then(|index| reference.entry(index))
    {
        return Some(entry);
    }
    let resolved = reference.resolve(name);
    if let Some(entry) = resolved
        .filter(|&index| {
            reference.entry(index).is_some_and(|entry| {
                reference.lookup_in(&entry.name, ReferenceScope::Kabelsalat) != Some(index)
            })
        })
        .and_then(|index| reference.entry(index))
    {
        return Some(entry);
    }
    // Hydra spells its names in camel case. The command line takes any case.
    #[cfg(feature = "hydra")]
    if let Some(entry) = rustel_hydra::hydra_names()
        .find(|known| known.eq_ignore_ascii_case(name))
        .and_then(|known| reference.lookup_in(known, ReferenceScope::HydraAll))
        .and_then(|index| reference.entry(index))
    {
        return Some(entry);
    }
    resolved.and_then(|index| reference.entry(index))
}

#[cfg(feature = "studio")]
fn doc_entry_json(
    entry: &rustel_studio::reference::Entry,
    include_meta: bool,
) -> serde_json::Value {
    let params: Vec<serde_json::Value> = entry
        .params
        .iter()
        .map(|param| {
            serde_json::json!({
                "name": param.name,
                "type": param.r#type,
                "description": param.description,
                "choices": param.choices.iter().map(|choice| serde_json::json!({
                    "value": choice.value,
                    "description": choice.description,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut value = serde_json::json!({
        "name": entry.name,
        "signature": entry.signature(),
        "synonyms": entry.synonyms,
        "summary": entry.summary,
        "description": entry.description,
        "params": params,
        "examples": entry.examples,
        "tags": entry.tags,
        "origin": entry.origin,
    });
    if include_meta {
        value["callable"] = serde_json::json!(entry.inserts_as_call());
        value["no_autocomplete"] = serde_json::json!(entry.no_autocomplete);
        value["deprecated"] = serde_json::json!(entry.deprecated);
    }
    value
}

/// Print the reference entry for a name, or dump the full catalogue with
/// `--all`: the very body the studio's panel draws, or JSON for editor tooling.
#[cfg(feature = "studio")]
fn run_doc(name: Option<&str>, all: bool, json: bool) -> Result<(), RuntimeError> {
    use rustel_studio::reference::{Reference, entry_body};
    let reference = Reference::load_all();
    if all {
        if json {
            let entries: Vec<serde_json::Value> = reference
                .entries()
                .iter()
                .map(|entry| doc_entry_json(entry, true))
                .collect();
            let value = serde_json::json!({
                "version": 1,
                "revision": reference.revision(),
                "entries": entries,
            });
            outln!(
                "{}",
                serde_json::to_string_pretty(&value).map_err(json_err)?
            );
            return Ok(());
        }
        for entry in reference.entries() {
            if entry.summary.is_empty() {
                outln!("{}", entry.name);
            } else {
                outln!("{}\t{}", entry.name, entry.summary);
            }
        }
        return Ok(());
    }
    let name =
        name.ok_or_else(|| RuntimeError::Message("provide a reference name or pass --all".into()))?;
    let entry = resolve_doc_entry(&reference, name)
        .ok_or_else(|| RuntimeError::Message(format!("no reference entry for `{name}`")))?;
    if json {
        let value = doc_entry_json(entry, false);
        outln!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(json_err)?
        );
        return Ok(());
    }
    for line in entry_body(entry, 100) {
        outln!("{}", line.text);
    }
    Ok(())
}

/// The `replay` command's options, for [`run_replay`].
struct ReplayRun {
    out: Option<PathBuf>,
    output: Option<String>,
    speed: f64,
    from: f64,
    export: Option<PathBuf>,
    export_format: Option<ReplayExportFormat>,
    duration: Option<f64>,
    follow: bool,
    score_events: bool,
    sample_access: SampleAccessArgs,
}

/// Seconds a bounce runs past its last save when `--duration` is absent.
const REPLAY_EXPORT_TAIL_SECS: f64 = 4.0;

/// One shipped pack's row as `samples cache --list` prints it, and the JSON
/// object a script reads beside it.
struct PackRow {
    name: String,
    sounds: usize,
    files: usize,
    cached: usize,
    bytes: u64,
}

impl PackRow {
    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "pack": self.name,
            "sounds": self.sounds,
            "files": self.files,
            "cached": self.cached,
            "bytes": self.bytes,
        })
    }
}

/// Render `score_active` events from stdin.
/// A separate viewer can follow either a live set or a replay.
fn run_watch_code() -> Result<(), RuntimeError> {
    use std::io::BufRead as _;

    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(RuntimeError::Message(
            "watch-code expects piped score events; try `rustel play song.strudel --watch --score-events 2>&1 | rustel watch-code`".into()
        ));
    }
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(active) = event.get("score_active") else {
            continue;
        };
        let Some(source) = active.get("source").and_then(|s| s.as_str()) else {
            continue;
        };
        let Ok(decoded) = rustel_runtime::session_log::decode_base64(source) else {
            continue;
        };
        let Ok(text) = String::from_utf8(decoded) else {
            continue;
        };
        render_active_score(
            active.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize,
            active
                .get("of")
                .and_then(|o| o.as_u64())
                .map(|of| of as usize),
            active.get("t").and_then(|t| t.as_f64()).unwrap_or(0.0),
            &text,
        );
    }
    Ok(())
}

/// Return the existing persistent recording directory.
///
/// This is not a temporary directory: the system can clear /tmp on reboot,
/// and a recorded set must survive a reboot.
fn session_dir() -> PathBuf {
    rustel_runtime::session_log::default_session_dir()
}

#[cfg(test)]
mod dsp_selection_tests {
    use super::*;
    use clap::CommandFactory;

    // Observe configuration actually built by the command, not just its
    // arguments: the selected kernels intentionally produce identical PCM.
    std::thread_local! {
        pub(super) static BUILT_DISPATCH: std::cell::Cell<Option<rustel_audio::DspDispatch>> = const {
            std::cell::Cell::new(None)
        };
    }

    #[test]
    fn acceleration_parses_once_for_root_and_subcommand_routes() {
        for args in [
            vec![
                product::COMMAND_NAME,
                "--acceleration",
                "portable",
                "play",
                "song.strudel",
            ],
            vec![
                product::COMMAND_NAME,
                "play",
                "song.strudel",
                "--acceleration",
                "portable",
            ],
            vec![
                product::COMMAND_NAME,
                "doctor",
                "--acceleration",
                "portable",
            ],
            vec![
                product::COMMAND_NAME,
                "replay",
                "set.jsonl",
                "--acceleration",
                "portable",
            ],
        ] {
            let cli = Cli::try_parse_from(args).expect("portable command");
            let config = session_config(cli.acceleration.dispatch());
            assert!(config.dsp_dispatch.is_forced_portable());
        }
        let cli = Cli::try_parse_from([product::COMMAND_NAME, "doctor"]).expect("default");
        let config = session_config(cli.acceleration.dispatch());
        let defaults = SessionConfig::default();
        assert!(!config.dsp_dispatch.is_forced_portable());
        assert_eq!(
            (config.cps, config.sample_rate, config.channels),
            (defaults.cps, defaults.sample_rate, defaults.channels)
        );
        for unsupported in ["avx2", "neon", "unknown"] {
            assert!(
                Cli::try_parse_from([
                    product::COMMAND_NAME,
                    "doctor",
                    "--acceleration",
                    unsupported,
                ])
                .is_err()
            );
        }
        let help = Cli::command()
            .render_long_help()
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(help.contains("convolution, supersaw and wavetable"));
        assert!(help.contains("does not disable RustFFT or compiler-generated SIMD"));
    }

    #[test]
    fn command_and_replay_exports_retain_prepared_configuration() {
        use rustel_runtime::session_log::{SaveStatus, SessionMode, SessionRecorder};

        let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("export directory");
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../runtime/tests/e2e/scores/corpus/regressions/supersaw-plain.strudel");
        let tape = directory.path().join("set.jsonl");
        let mut recorder =
            SessionRecorder::create(tape.clone(), SessionMode::Normal, None).expect("test tape");
        recorder.record_save(
            0.0,
            SaveStatus::Installed,
            include_str!(
                "../../runtime/tests/e2e/scores/corpus/regressions/supersaw-plain.strudel"
            ),
            None,
        );
        drop(recorder);

        for route in ["render", "replay"] {
            let mut expected = None;
            for preference in ["auto", "portable"] {
                let output = directory.path().join(format!("{route}-{preference}.wav"));
                assert!(!output.exists(), "export destination must be fresh");
                let mut args = vec![product::COMMAND_NAME.to_owned()];
                match route {
                    "render" => args.extend([
                        "render".into(),
                        fixture.display().to_string(),
                        "--format".into(),
                        "scalar-wav".into(),
                        "--output".into(),
                        output.display().to_string(),
                    ]),
                    "replay" => args.extend([
                        "replay".into(),
                        tape.display().to_string(),
                        "--export".into(),
                        output.display().to_string(),
                        "--out".into(),
                        directory
                            .path()
                            .join(format!("replay-{preference}.strudel"))
                            .display()
                            .to_string(),
                    ]),
                    _ => unreachable!(),
                }
                args.extend([
                    "--duration".into(),
                    "0.125".into(),
                    "--acceleration".into(),
                    preference.into(),
                ]);
                let cli = Cli::try_parse_from(args).expect("export command");
                let dispatch = cli.acceleration.dispatch();
                BUILT_DISPATCH.set(None);
                run_command(cli.command, cli.verbose, dispatch, false).expect("selected export");
                let actual = BUILT_DISPATCH
                    .take()
                    .expect("command constructed its SessionConfig");
                assert_eq!(
                    rustel_runtime::capability_registry_for_dispatch(actual),
                    rustel_runtime::capability_registry_for_dispatch(dispatch)
                );
                let bytes = std::fs::read(output).expect("exported WAV");
                let decoded = rustel_audio::decode_wav(&bytes).expect("valid WAV");
                assert_eq!(decoded.pcm().len(), 12_000);
                assert!(decoded.pcm().iter().all(|sample| sample.is_finite()));
                assert!(decoded.pcm().iter().any(|sample| sample.abs() > 1e-6));
                if let Some(expected) = &expected {
                    assert_eq!(&bytes, expected);
                } else {
                    expected = Some(bytes);
                }
            }
        }
    }

    #[cfg(feature = "device-audio")]
    #[test]
    fn live_options_and_doctor_follow_the_actual_device_through_recycle() {
        for dispatch in [
            rustel_audio::DspDispatch::automatic(),
            rustel_audio::DspDispatch::portable(),
        ] {
            let session = Session::with_config(session_config(dispatch)).expect("session");
            let mut device = rustel_audio::LiveScalarDevice::start_output_with_options(
                Some(rustel_audio::SILENT_OUTPUT_NAME),
                session.generation(),
                live_output_options(&session, None),
            )
            .expect("silent output");
            for recycled in [false, true] {
                if recycled {
                    device.recycle_output().expect("recycle");
                }
                assert_eq!(
                    rustel_runtime::capability_registry_for_dispatch(device.dispatch()),
                    rustel_runtime::capability_registry_for_dispatch(dispatch)
                );
                let report = doctor_device_report(&device, false);
                assert_eq!(
                    report.runtime.acceleration_preference,
                    if dispatch.is_forced_portable() {
                        "portable"
                    } else {
                        "auto"
                    }
                );
                assert_eq!(report.audio.expect("opened stream").host.kind, "silent");
                assert!(report.audio_unavailable_reason.is_none());
            }
        }
    }
}

#[cfg(all(
    test,
    feature = "device-audio",
    feature = "midi",
    feature = "osc",
    feature = "mqtt",
    feature = "serial"
))]
mod tick_intent_tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    /// A successful tick forwards MIDI, OSC, MQTT and serial intents together.
    /// A failed tick clears all four so no stale intent reaches the next tick.
    #[test]
    fn a_failed_tick_takes_and_drops_every_external_family() {
        let mut session = Session::new().expect("session");
        session
            .evaluate(
                r#"note("c*4").serial(9600).osc(57121).mqtt(undefined, undefined, '/t').midi("test-port")"#,
            )
            .expect("the score evaluates");
        let mut producer = rustel_runtime::LiveFileProducer::unwatched(Duration::from_millis(2))
            .expect("producer");
        let clock = Cell::new(0.0f64);
        producer
            .step_unwatched_with_clock(&mut session, || clock.get(), 48_000, |_| true)
            .expect("the first window schedules");

        let failed = take_tick_intents(&mut session, true);
        assert!(failed.midi.is_empty(), "a failed tick sent MIDI");
        assert!(failed.osc.is_empty(), "a failed tick sent OSC");
        assert!(failed.mqtt.is_empty(), "a failed tick sent MQTT");
        assert!(failed.serial.is_empty(), "a failed tick sent serial");
        assert!(
            session.take_pending_midi().is_empty()
                && session.take_pending_osc().is_empty()
                && session.take_pending_mqtt().is_empty()
                && session.take_pending_serial().is_empty(),
            "a failed tick left intents staged for the next tick"
        );

        clock.set(4.0);
        producer
            .step_unwatched_with_clock(&mut session, || clock.get(), 48_000, |_| true)
            .expect("a later window schedules");
        let passed = take_tick_intents(&mut session, false);
        assert!(!passed.midi.is_empty(), "a successful tick dropped MIDI");
        assert!(!passed.osc.is_empty(), "a successful tick dropped OSC");
        assert!(!passed.mqtt.is_empty(), "a successful tick dropped MQTT");
        assert!(
            !passed.serial.is_empty(),
            "a successful tick dropped serial"
        );
    }
}

#[cfg(all(test, feature = "device-audio"))]
mod live_polyphony_tests {
    use super::*;

    #[test]
    fn live_polyphony_follows_accepted_evaluations_without_restarting_output() {
        let mut session = Session::with_config(SessionConfig::default().with_max_polyphony(192))
            .expect("session");
        let mut device = rustel_audio::LiveScalarDevice::start_output_with_options(
            Some(rustel_audio::SILENT_OUTPUT_NAME),
            session.generation(),
            live_output_options(&session, None),
        )
        .expect("silent output");
        sync_live_polyphony(&session, &device);
        assert_eq!(device.max_polyphony(), 192);
        let stream = device.stream_id();
        for voices in [4, 256, 24] {
            session
                .evaluate(&format!("setMaxPolyphony({voices}); s('sine')"))
                .expect("accepted score");
            sync_live_polyphony(&session, &device);
            assert_eq!(device.max_polyphony(), voices);
            assert_eq!(
                device.stream_id(),
                stream,
                "changing voices does not restart output"
            );
        }
        assert!(
            session
                .evaluate("setMaxPolyphony(1); throw new Error('rejected')")
                .is_err()
        );
        sync_live_polyphony(&session, &device);
        assert_eq!(
            device.max_polyphony(),
            24,
            "a rejected reload leaves the last good limit"
        );
        session
            .evaluate("s('sine')")
            .expect("accepted score without setter");
        sync_live_polyphony(&session, &device);
        assert_eq!(
            device.max_polyphony(),
            24,
            "a module setting survives an unrelated edit"
        );
        assert_eq!(device.stream_id(), stream);
        device.recycle_output().expect("recycle");
        sync_live_polyphony(&session, &device);
        assert_eq!(device.max_polyphony(), 24);
    }
}

#[cfg(all(test, feature = "device-audio"))]
mod tests {
    #[cfg(feature = "studio")]
    use super::*;
    use clap::CommandFactory;

    /// The human form prints what the stream opened as, once, at the default
    /// verbosity.
    #[test]
    fn the_stream_facts_have_a_human_line() {
        let event = serde_json::json!({
            "audio": "coreaudio · MacBook Pro Speakers · 48000 Hz · 128 frames · 2.7 ms"
        });
        assert_eq!(
            super::human_live_event(&event, 0).as_deref(),
            Some("Audio out coreaudio · MacBook Pro Speakers · 48000 Hz · 128 frames · 2.7 ms")
        );
    }

    /// A sound that is still decoding is waiting, not failing. It must not
    /// print as "Error:". A refused voice is a warning: the set plays on.
    #[test]
    fn a_loading_sound_reads_as_waiting_and_a_refused_one_reads_as_a_warning() {
        let line = |kind: &str, message: &str| {
            super::human_live_event(
                &serde_json::json!({
                    "live_error": { "kind": kind, "message": message, "recoverable": true }
                }),
                0,
            )
        };
        assert_eq!(
            line(
                rustel_runtime::SAMPLE_LOADING_DIAGNOSTIC,
                "sample \"hh:0\" is still loading"
            )
            .as_deref(),
            Some("waiting: sample \"hh:0\" is still loading")
        );
        assert_eq!(
            line(
                rustel_runtime::SAMPLE_AWAITED_DIAGNOSTIC,
                "sample \"hh:0\" is still loading"
            )
            .as_deref(),
            Some("waiting: sample \"hh:0\" is still loading")
        );
        assert_eq!(
            line(
                "voice-refused",
                "nosuch is not loaded - that layer stays silent, the rest plays"
            )
            .as_deref(),
            Some("warning: nosuch is not loaded - that layer stays silent, the rest plays")
        );
        assert_eq!(
            line("sample-failed", "bd.wav: 404").as_deref(),
            Some("warning: bd.wav: 404 - skipped, the set plays on")
        );
        assert_eq!(
            line("serial-baud", "serialbaud 9600 was ignored").as_deref(),
            Some("warning: serialbaud 9600 was ignored")
        );
        // A stall the live output recovered from is news, not a failure.
        assert_eq!(
            line(
                "live-recovered",
                "the producer fell behind the audio clock; resumed at the present (1.654s skipped)"
            )
            .as_deref(),
            Some(
                "warning: the producer fell behind the audio clock; resumed at the present (1.654s skipped)"
            )
        );
        // A note with no plugin still plays.
        assert_eq!(
            line(
                rustel_runtime::PLUGIN_DIAGNOSTIC,
                "vst skipped: no plugin has the name 'ott'"
            )
            .as_deref(),
            Some("warning: vst skipped: no plugin has the name 'ott'")
        );
        // A slow serial port is waiting and a dropped write is a warning; only
        // a port that could not be opened is an error.
        assert_eq!(
            line("serial-opening", "serial port \"COM5\" is still opening").as_deref(),
            Some("waiting: serial port \"COM5\" is still opening")
        );
        assert_eq!(
            line("serial-trouble", "serial writes arrived too late").as_deref(),
            Some("warning: serial writes arrived too late")
        );
        assert_eq!(
            line("serial", "could not open serial port \"COM5\"").as_deref(),
            Some("Error: could not open serial port \"COM5\"")
        );
        // The kinds are the bridge's own, so the two cannot drift apart.
        #[cfg(feature = "serial")]
        {
            use rustel_runtime::serial_bridge::SerialNewsKind;
            assert_eq!(SerialNewsKind::StillOpening.live_kind(), "serial-opening");
            assert_eq!(SerialNewsKind::Trouble.live_kind(), "serial-trouble");
            assert_eq!(SerialNewsKind::Failure.live_kind(), "serial");
        }
    }

    /// A Windows console control event maps to the signal number used for the
    /// `128 + signal` exit. Only the closing events make the handler wait.
    #[cfg(windows)]
    #[test]
    fn every_console_stop_maps_to_a_signal_and_only_the_closing_ones_wait() {
        use windows_sys::Win32::System::Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
            CTRL_SHUTDOWN_EVENT,
        };

        // The interrupts: the familiar 130, and the process carries on so a
        // second press can be the one that quits.
        for event in [CTRL_C_EVENT, CTRL_BREAK_EVENT] {
            assert_eq!(super::console_event_signal(event), Some(2), "{event}");
            assert!(!super::console_event_closes(event), "{event}");
        }
        // Closing the window is this platform's SIGHUP, and the three that
        // end the process are exactly the three that must wait.
        assert_eq!(super::console_event_signal(CTRL_CLOSE_EVENT), Some(1));
        for event in [CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT] {
            assert_eq!(super::console_event_signal(event), Some(15), "{event}");
        }
        for event in [CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT] {
            assert!(super::console_event_closes(event), "{event}");
        }
        // Anything else belongs to whoever registered after us.
        assert_eq!(super::console_event_signal(9), None);
        assert!(!super::console_event_closes(9));

        // The exit codes `main` builds from these are the ones a caller
        // already knows from Unix.
        for (event, code) in [
            (CTRL_C_EVENT, 130u8),
            (CTRL_CLOSE_EVENT, 129),
            (CTRL_SHUTDOWN_EVENT, 143),
        ] {
            let signal = super::console_event_signal(event).expect("a stop");
            assert_eq!(128u8.saturating_add(signal as u8), code, "{event}");
        }
    }

    /// The stop notice prints at the default verbosity and before the wait.
    /// Without it, the tail wait of up to eight seconds looks like a hang.
    #[test]
    fn the_stop_says_it_is_ringing_out_and_how_to_skip_it() {
        let event = serde_json::json!({
            "stopping": { "message": "letting the tail ring out - Ctrl-C again to quit now" }
        });
        assert_eq!(
            super::human_live_event(&event, 0).as_deref(),
            Some("Playback stopped, letting the tail ring out - Ctrl-C again to quit now")
        );
    }

    #[cfg(feature = "midi")]
    #[test]
    fn midi_input_maintenance_prunes_unschedulable_candidate_generations() {
        let bus = rustel_core::midi_in::InputBus::new();
        let mut inputs = rustel_runtime::midi_input::MidiInputs::new();
        assert!(sync_live_midi_inputs(&mut inputs, &bus, 0, 0).is_empty());

        // More than the bus's unresolved-generation ceiling. Each generation
        // models an accepted save whose producer step then fails; live-loop
        // maintenance must still acknowledge it and retire the prior one.
        for generation in 1u64..=128 {
            bus.commit_generation(generation, Vec::new())
                .expect("maintenance should prevent candidate buildup");
            assert!(
                sync_live_midi_inputs(&mut inputs, &bus, 0, generation).is_empty(),
                "an empty candidate should not report a device error"
            );
        }
        assert_eq!(inputs.connected(), 0);
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("rustel-bin-{name}-{}-{nonce}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create test directory");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn decoded_sample(value: f32) -> rustel_audio::DecodedSample {
        rustel_audio::DecodedSample::from_parts(48_000, 1, vec![value]).expect("decoded sample")
    }

    #[test]
    fn a_full_sample_install_ring_preserves_the_refused_item_and_its_tail() {
        let ids = [
            rustel_audio::SampleId(1),
            rustel_audio::SampleId(2),
            rustel_audio::SampleId(3),
        ];
        let ready = ids
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, decoded_sample(index as f32 + 1.0)))
            .collect();
        let mut retained = std::collections::HashMap::new();
        let mut accepted = Vec::new();

        let retry = install_sample_batch(ready, &mut retained, |id, decoded| {
            if accepted.len() == 1 {
                Err(decoded)
            } else {
                accepted.push(id);
                Ok(())
            }
        });

        assert_eq!(accepted, vec![ids[0]]);
        assert_eq!(retained.keys().copied().collect::<Vec<_>>(), vec![ids[0]]);
        assert_eq!(
            retry.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
            vec![ids[1], ids[2]],
            "the refused sample and every unvisited sample must remain retryable"
        );
    }

    #[test]
    fn an_out_of_range_sample_id_is_never_retained_for_recycle() {
        let id = rustel_audio::SampleId(rustel_audio::SAMPLE_BANK_CAPACITY as u32);
        let mut retained = std::collections::HashMap::new();
        let retry =
            install_sample_batch(
                vec![(id, decoded_sample(0.5))],
                &mut retained,
                |_, _| Ok(()),
            );
        assert!(retry.is_empty());
        assert!(retained.is_empty());
    }

    #[test]
    fn internal_ui_event_flag_is_accepted_but_hidden_from_help() {
        let parsed = Cli::try_parse_from([
            product::COMMAND_NAME,
            "play",
            "score.strudel",
            "--watch",
            "--ui-events",
        ])
        .expect("internal UI flag");
        assert!(parsed.play().ui_events);

        let help = Cli::command()
            .find_subcommand_mut("play")
            .expect("the play subcommand")
            .render_long_help()
            .to_string();
        assert!(help.contains("--watch"), "play help omitted its options");
        assert!(!help.contains("--ui-events"));

        assert!(
            Cli::try_parse_from([
                product::COMMAND_NAME,
                "play",
                "score.strudel",
                "--watch",
                "--follow",
                "--ui-events",
            ])
            .is_err(),
            "human stdout rendering could corrupt the UI event stream"
        );
    }

    #[cfg(feature = "studio")]
    #[test]
    fn the_studio_refuses_a_prebake_flag_and_says_where_its_own_live() {
        // Accepted by the parser on purpose: clap's own "unexpected
        // argument" would send someone hunting for a file, when the answer
        // is a sheet inside the studio.
        let parsed = Cli::try_parse_from([
            product::COMMAND_NAME,
            "studio",
            "song.strudel",
            "--prebake",
            "setup.js",
        ])
        .expect("the flag parses so the refusal can explain itself");
        let Command::Studio { prebake, .. } = parsed.command else {
            panic!("expected the studio command");
        };
        assert_eq!(prebake.as_deref(), Some(std::path::Path::new("setup.js")));

        let error = run_command(
            Cli::try_parse_from([
                product::COMMAND_NAME,
                "studio",
                "song.strudel",
                "--prebake",
                "setup.js",
            ])
            .expect("parse")
            .command,
            0,
            rustel_audio::DspDispatch::automatic(),
            false,
        )
        .expect_err("the studio has no --prebake");
        let message = error.to_string();
        assert!(message.contains("^O"), "{message}");
        assert!(message.contains("rustel-set.json"), "{message}");
        assert_eq!(error.kind(), "invalid-argument");

        let help = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--help"])
            .expect_err("help exits through clap")
            .to_string();
        assert!(!help.contains("--prebake"), "a refused flag was advertised");
    }

    #[cfg(feature = "studio")]
    #[test]
    fn internal_studio_performance_flag_is_accepted_but_hidden_from_help() {
        let parsed = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--performance-events"])
            .expect("internal Studio performance flag");
        assert!(matches!(
            parsed.command,
            Command::Studio {
                performance_events: true,
                ..
            }
        ));

        let help = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--help"])
            .expect_err("help exits through clap")
            .to_string();
        assert!(!help.contains("--performance-events"));
    }

    #[cfg(all(feature = "studio", not(feature = "remote-control")))]
    #[test]
    fn studio_has_no_remote_control_when_feature_is_omitted() {
        let help = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--help"])
            .expect_err("help exits through clap")
            .to_string();
        assert!(
            !help.contains("--remote-control"),
            "a build without the feature advertised remote control"
        );
        assert!(
            Cli::try_parse_from([product::COMMAND_NAME, "studio", "--remote-control"]).is_err(),
            "a build without the feature accepted --remote-control"
        );
        assert!(!help.contains("--auth-token"));
    }

    #[cfg(all(feature = "studio", feature = "remote-control"))]
    #[test]
    fn studio_remote_control_is_off_unless_asked() {
        let absent = Cli::try_parse_from([product::COMMAND_NAME, "studio"])
            .expect("studio")
            .command;
        assert!(matches!(
            absent,
            Command::Studio {
                remote_control: None,
                auth_token: None,
                ..
            }
        ));

        let parsed = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--remote-control"])
            .expect("default port")
            .command;
        assert!(matches!(
            parsed,
            Command::Studio {
                remote_control: Some(address),
                ..
            } if address == "127.0.0.1:9247".parse().expect("the address parses")
        ));

        let chosen = Cli::try_parse_from([
            product::COMMAND_NAME,
            "studio",
            "song.strudel",
            "--remote-control=9000",
        ])
        .expect("chosen port")
        .command;
        match chosen {
            Command::Studio {
                file,
                remote_control,
                ..
            } => {
                assert_eq!(file.as_deref(), Some(std::path::Path::new("song.strudel")));
                assert_eq!(
                    remote_control,
                    Some("127.0.0.1:9000".parse().expect("the address parses"))
                );
            }
            other => panic!("expected the studio command, got {other:?}"),
        }

        for address in [
            "[::1]:9000",
            "0.0.0.0:9247",
            "[::]:9247",
            "192.168.1.10:8888",
        ] {
            let parsed = Cli::try_parse_from([
                product::COMMAND_NAME,
                "studio",
                &format!("--remote-control={address}"),
            ])
            .expect("explicit address")
            .command;
            assert!(matches!(
                parsed,
                Command::Studio {
                    remote_control: Some(bind),
                    ..
                } if bind == address.parse().expect("the address parses")
            ));
        }

        for address in ["0", "studio.local:9000", ""] {
            assert!(
                Cli::try_parse_from([
                    product::COMMAND_NAME,
                    "studio",
                    &format!("--remote-control={address}"),
                ])
                .is_err(),
                "invalid address accepted: {address}"
            );
        }

        let token = "gig1";
        let with_token = Cli::try_parse_from([
            product::COMMAND_NAME,
            "studio",
            "--remote-control=192.168.1.10:8888",
            "--auth-token",
            token,
        ])
        .expect("explicit token")
        .command;
        assert!(matches!(
            with_token,
            Command::Studio {
                remote_control: Some(_),
                auth_token: Some(value),
                ..
            } if value == token
        ));
        for arguments in [
            vec!["--auth-token", token],
            vec!["--remote-control", "--auth-token", "abc"],
        ] {
            assert!(
                Cli::try_parse_from(
                    [product::COMMAND_NAME, "studio"]
                        .into_iter()
                        .chain(arguments),
                )
                .is_err()
            );
        }

        let help = Cli::try_parse_from([product::COMMAND_NAME, "studio", "--help"])
            .expect_err("help exits through clap")
            .to_string();
        assert!(help.contains("--remote-control"));
        assert!(help.contains("--auth-token"));
        assert!(help.contains("--join"));

        let with_room = Cli::try_parse_from([
            product::COMMAND_NAME,
            "studio",
            "--join",
            "https://flok.cc/s/my-jam",
        ])
        .expect("studio --join parses")
        .command;
        assert!(matches!(
            with_room,
            Command::Studio {
                room: Some(room),
                ..
            } if room == "https://flok.cc/s/my-jam"
        ));
    }

    #[test]
    fn ui_layout_delivery_retries_owned_snapshot_once_per_generation() {
        let mut delivery = UiLayoutDelivery::default();
        assert!(delivery.observe("note(\"c4\").scope()", 7).expect("layout"));
        assert!(!delivery.ready_for(7));
        assert!(delivery.audio_requested());

        let mut attempts = 0;
        assert!(!delivery.try_deliver(|layout| {
            attempts += 1;
            Err(layout)
        }));
        assert_eq!(attempts, 1);
        assert!(
            !delivery
                .observe("this source is not rebuilt", 7)
                .expect("same generation")
        );

        let mut delivered = None;
        assert!(delivery.try_deliver(|layout| {
            attempts += 1;
            delivered = Some(layout.ui_layout.generation);
            Ok(())
        }));
        assert_eq!(attempts, 2);
        assert_eq!(delivered, Some(7));
        assert!(delivery.ready_for(7));
        assert!(!delivery.try_deliver(|_| panic!("layout emitted twice")));

        assert!(
            delivery
                .observe("note(\"e4\")._pianoroll()", 8)
                .expect("next layout")
        );
        assert!(!delivery.ready_for(8));
        assert!(!delivery.audio_requested());
    }

    #[test]
    fn ui_visual_audio_captures_only_pattern_audio_slots() {
        let mut delivery = UiLayoutDelivery::default();
        delivery
            .observe(
                "$: note(\"c4\")._scope()\n$: note(\"e4\")._pianoroll()\n$: note(\"g4\")._spectrum()\n$: note(\"b4\").tscope()\nall(spectrum)",
                7,
            )
            .expect("layout");
        assert!(delivery.audio_requested());
        assert_eq!(delivery.visual_audio_mask, 0b1101);

        delivery.observe("all(scope)", 8).expect("master scope");
        assert!(delivery.audio_requested());
        assert_eq!(delivery.visual_audio_mask, 0);

        delivery
            .observe("note(\"c4\")._pianoroll()", 9)
            .expect("event visual");
        assert!(!delivery.audio_requested());
        assert_eq!(delivery.visual_audio_mask, 0);
    }

    #[test]
    fn ui_visual_audio_resets_reassigned_slots_after_audible_layout_delivery() {
        use live::{UiVisualAudioCapture, UiVisualAudioUpdate};

        let mut delivery = UiLayoutDelivery::default();
        let mut capture = UiVisualAudioCapture::default();
        let source = "note(\"c4\")._scope()";
        delivery.observe(source, 7).expect("layout");
        assert_eq!(capture.update(&delivery, 7), None);
        assert!(!delivery.try_deliver(Err));
        assert_eq!(capture.update(&delivery, 7), None);
        assert!(delivery.try_deliver(|_| Ok(())));
        assert_eq!(
            capture.update(&delivery, 7),
            Some(UiVisualAudioUpdate::Reset(1))
        );
        assert_eq!(capture.update(&delivery, 7), None);

        // Re-querying the same source preserves its slot membership and tails.
        delivery.observe(source, 8).expect("same source");
        assert_eq!(
            capture.update(&delivery, 8),
            Some(UiVisualAudioUpdate::Set(0))
        );
        assert!(delivery.try_deliver(|_| Ok(())));
        assert_eq!(
            capture.update(&delivery, 8),
            Some(UiVisualAudioUpdate::Set(1))
        );
        assert_eq!(capture.update(&delivery, 8), None);

        let replacement = "note(\"g5\")._spectrum()";
        assert!(
            !observe_ui_layout_if_audible(&mut delivery, replacement, 9, 8)
                .expect("the observation succeeds")
        );
        assert_eq!(capture.update(&delivery, 8), None);
        assert!(
            observe_ui_layout_if_audible(&mut delivery, replacement, 9, 9)
                .expect("the observation succeeds")
        );
        assert_eq!(
            capture.update(&delivery, 9),
            Some(UiVisualAudioUpdate::Set(0))
        );
        assert!(!delivery.try_deliver(Err));
        assert_eq!(capture.update(&delivery, 9), None);
        assert!(delivery.try_deliver(|_| Ok(())));
        assert_eq!(
            capture.update(&delivery, 9),
            Some(UiVisualAudioUpdate::Reset(1))
        );

        delivery
            .observe("note(\"a4\")", 10)
            .expect("removed visual");
        assert!(delivery.try_deliver(|_| Ok(())));
        assert_eq!(
            capture.update(&delivery, 10),
            Some(UiVisualAudioUpdate::Reset(0))
        );
        assert_eq!(capture.update(&delivery, 10), None);
    }

    #[test]
    fn ui_visual_audio_emits_distinct_lane_spectra_and_the_master_mix() {
        use rustel_audio::{AudioEvent, device::ManualLiveOutput};
        use rustel_runtime::{
            ui_analysis::UiAudioAnalyzer,
            ui_events::{UiAudioEnvelope, UiEventSink},
        };

        let mut output = ManualLiveOutput::new(48_000, 1).expect("silent output");
        output.device().set_analysis_enabled(true);
        output.device().set_visual_analysis_mask(0b11);
        for (onset_id, freq_hz, ui_visuals) in [(1, 220.0, 0b01), (2, 1760.0, 0b10)] {
            assert!(output.device().push(AudioEvent {
                onset_id,
                generation: 1,
                target_frame: 0,
                onset_lead: 0.0,
                freq_hz,
                gain: 0.25,
                duration_secs: 1.0,
                ui_visuals,
                controls: Default::default(),
                sample: None,
                synth: None,
                wavetable: None,
                cut: None,
            }));
        }
        let mut block = [0.0; 128 * 2];
        for _ in 0..64 {
            output.render(&mut block);
        }

        let captured = tempfile::NamedTempFile::new().expect("audio output");
        let sink = UiEventSink::with_writer(1, captured.reopen().expect("writer"))
            .expect("audio event sink");
        let mut sequence = 0;
        live::emit_ui_audio_frame(
            &sink,
            output.device(),
            1,
            0b11,
            &mut UiAudioAnalyzer::new(),
            &mut [0.0; rustel_audio::LIVE_ANALYSIS_WINDOW_SAMPLES],
            &mut sequence,
        );
        sink.finish().expect("writer finished");
        let envelope: UiAudioEnvelope =
            serde_json::from_reader(captured.reopen().expect("reader")).expect("audio JSON");
        envelope.validate().expect("valid audio frame");
        let frame = envelope.ui_audio;
        assert_eq!(frame.sequence, 1);
        assert_eq!(frame.generation, 1);
        assert_eq!(frame.sample_rate, 48_000);
        let visuals = frame.visuals.expect("per-visual audio");
        assert_eq!(
            visuals.iter().map(|visual| visual.slot).collect::<Vec<_>>(),
            [0, 1]
        );

        let peak = |spectrum: &[f32]| {
            spectrum
                .iter()
                .enumerate()
                .max_by(|left, right| left.1.total_cmp(right.1))
                .expect("spectral peak")
                .0
        };
        let low = peak(&visuals[0].spectrum);
        let high = peak(&visuals[1].spectrum);
        assert!((3..=5).contains(&low), "220 Hz peak: {low}");
        assert!((36..=38).contains(&high), "1760 Hz peak: {high}");
        assert!(visuals[0].spectrum[low] > visuals[0].spectrum[high] + 40.0);
        assert!(visuals[1].spectrum[high] > visuals[1].spectrum[low] + 40.0);
        assert!(frame.spectrum[low] > -30.0);
        assert!(frame.spectrum[high] > -30.0);
        for ((master, low), high) in frame
            .scope
            .iter()
            .zip(&visuals[0].scope)
            .zip(&visuals[1].scope)
        {
            assert!((master - low - high).abs() < 1e-5);
        }
    }

    fn slider_control(
        slider: &rustel_runtime::ui_events::UiSlider,
        layout: &UiLayoutDelivery,
        generation: u64,
        value: f64,
    ) -> UiSliderControl {
        UiSliderControl {
            version: UI_CONTROL_PROTOCOL_VERSION,
            kind: "slider".into(),
            generation,
            source_revision: layout.source_revision.clone().expect("layout revision"),
            id: slider.id.clone(),
            value,
        }
    }

    #[test]
    fn ui_control_reader_is_bounded_and_coalesces_latest_slider_value() {
        let revision = "a".repeat(64);
        let record = |id: &str, value: f64| {
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "slider",
                    "generation": 7,
                    "source_revision": revision,
                    "id": id,
                    "value": value,
                }
            })
            .to_string()
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(record("10:13", 0.1).as_bytes());
        bytes.push(b'\n');
        bytes.extend(std::iter::repeat_n(b'x', MAX_UI_CONTROL_LINE_BYTES + 1));
        bytes.push(b'\n');
        bytes.extend_from_slice(b"{not-json}\n");
        bytes.extend_from_slice(record("10:13", 0.9).as_bytes());
        bytes.push(b'\n');
        bytes.extend_from_slice(record("20:23", 0.4).as_bytes());
        bytes.push(b'\n');

        let pending = std::sync::Mutex::new(std::collections::BTreeMap::new());
        read_ui_controls(std::io::Cursor::new(bytes), &pending);
        let pending = pending.into_inner().expect("pending controls");
        assert_eq!(pending.len(), 2);
        assert_eq!(pending["10:13"].value, 0.9);
        assert_eq!(pending["20:23"].value, 0.4);

        let mut flood = Vec::new();
        for index in 0..MAX_PENDING_UI_SLIDERS + 8 {
            flood.extend_from_slice(record(&format!("{index}:{}", index + 1), 0.5).as_bytes());
            flood.push(b'\n');
        }
        let bounded = std::sync::Mutex::new(std::collections::BTreeMap::new());
        read_ui_controls(std::io::Cursor::new(flood), &bounded);
        assert_eq!(
            bounded.into_inner().expect("bounded controls").len(),
            MAX_PENDING_UI_SLIDERS
        );
    }

    #[test]
    fn ui_control_discrete_commands_parse_bound_and_apply_with_acks() {
        let score = "$: s(\"bd\").note(60)\n$: s(\"sawtooth\").note(67)";
        let mut session = Session::new().expect("session");
        session.set_lane_tracking_enabled(true);
        session.evaluate(score).expect("evaluate score");
        let generation = session.generation();
        let lanes = session.active_ui_lanes();
        assert_eq!(lanes.len(), 2);

        let mut layout = UiLayoutDelivery::default();
        assert!(
            observe_ui_layout_if_audible_with_lanes(
                &mut layout,
                score,
                rustel_runtime::Language::Strudel,
                lanes.clone(),
                generation,
                generation,
            )
            .expect("observe layout with lanes")
        );
        assert!(layout.try_deliver(|envelope| {
            assert_eq!(envelope.ui_layout.lanes, lanes);
            Ok(())
        }));
        let revision = layout.source_revision.clone().expect("source revision");

        let lines = [
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "lane_solo",
                    "lane": lanes[1].id,
                    "generation": generation,
                    "source_revision": revision,
                    "request": "req-solo"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "lane_mute",
                    "lane": lanes[0].id,
                    "muted": true,
                    "request": "req-mute"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "lane_transpose",
                    "lane": lanes[1].id,
                    "semitones": 12,
                    "request": "req-tr"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "lane_transpose",
                    "lane": lanes[1].id,
                    "semitones": 99,
                    "request": "req-bad-tr"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "tempo",
                    "bpm": 144.0,
                    "request": "req-tempo"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "transport",
                    "action": "stop",
                    "request": "req-stop"
                }
            }),
        ];
        let mut wire = Vec::new();
        for line in &lines {
            wire.extend_from_slice(line.to_string().as_bytes());
            wire.push(b'\n');
        }
        let pending = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_PENDING_UI_COMMANDS);
        read_ui_controls_with_commands(std::io::Cursor::new(wire), &pending, Some(&tx));
        drop(tx);
        let commands: Vec<UiDiscreteControl> = rx.try_iter().collect();
        assert_eq!(commands.len(), 6);

        let outcomes: Vec<UiDiscreteApplyOutcome> = commands
            .into_iter()
            .map(|cmd| apply_ui_discrete_control(&mut session, &layout, cmd, 0.5, 0.05, None))
            .collect();
        assert!(outcomes[0].needs_requery);
        assert_eq!(
            outcomes[0].ack.as_ref().map(|a| a.ui_control_ack.accepted),
            Some(true)
        );
        assert_eq!(session.lane_controls().solo(), Some(lanes[1].id));
        assert!(session.lane_controls().is_muted(lanes[0].id));
        assert_eq!(session.lane_controls().transpose_of(lanes[1].id), 12);
        // Out-of-range transpose rejected cleanly.
        assert!(!outcomes[3].needs_requery);
        assert_eq!(
            outcomes[3].ack.as_ref().map(|a| a.ui_control_ack.accepted),
            Some(false)
        );
        // BPM 144 -> 0.6 cps.
        assert!((session.cps() - 0.6).abs() < 1e-9);
        assert!(session.transport().is_stopped());

        // Idempotent lane_mute (unmuting an unmuted lane) and lane_transpose
        // (clearing transpose to 0 when already 0) must be accepted cleanly.
        let mut session = Session::new().expect("session");
        session.set_lane_tracking_enabled(true);
        session.evaluate(score).expect("score");
        let generation = session.generation();
        let mut layout = UiLayoutDelivery::default();
        assert!(
            observe_ui_layout_if_audible_with_lanes(
                &mut layout,
                score,
                rustel_runtime::Language::Strudel,
                session.active_ui_lanes(),
                generation,
                generation,
            )
            .expect("layout")
        );
        assert!(layout.try_deliver(|_| Ok(())));
        let unmute = UiDiscreteControl {
            kind: UiDiscreteControlKind::LaneMute {
                lane: 0,
                muted: false,
            },
            generation: Some(generation),
            source_revision: None,
            request: Some("unmute-noop".into()),
        };
        let unmute_outcome =
            apply_ui_discrete_control(&mut session, &layout, unmute, 0.5, 0.05, None);
        assert!(!unmute_outcome.needs_requery);
        assert_eq!(
            unmute_outcome
                .ack
                .as_ref()
                .map(|a| a.ui_control_ack.accepted),
            Some(true)
        );
        assert_eq!(
            unmute_outcome
                .ack
                .as_ref()
                .and_then(|a| a.ui_control_ack.message.as_deref()),
            None
        );

        let clear_transpose = UiDiscreteControl {
            kind: UiDiscreteControlKind::LaneTranspose {
                lane: 0,
                semitones: 0,
            },
            generation: Some(generation),
            source_revision: None,
            request: Some("transpose-noop".into()),
        };
        let clear_outcome =
            apply_ui_discrete_control(&mut session, &layout, clear_transpose, 0.5, 0.05, None);
        assert!(!clear_outcome.needs_requery);
        assert_eq!(
            clear_outcome
                .ack
                .as_ref()
                .map(|a| a.ui_control_ack.accepted),
            Some(true)
        );
        assert_eq!(
            clear_outcome
                .ack
                .as_ref()
                .and_then(|a| a.ui_control_ack.message.as_deref()),
            None
        );

        // Transport restart flags restart and `restart_active_at` anchors cycle 0
        // cleanly without wiping the active score or dropping beat 1.
        let restart = UiDiscreteControl {
            kind: UiDiscreteControlKind::Transport {
                action: UiTransportAction::Restart,
            },
            generation: Some(generation),
            source_revision: None,
            request: Some("restart".into()),
        };
        let restart_outcome =
            apply_ui_discrete_control(&mut session, &layout, restart, 1.0, 0.05, None);
        assert!(restart_outcome.needs_restart);
        let (before, after) = session
            .restart_active_at(1.0)
            .expect("restart_active_at")
            .expect("running session restarts");
        assert_eq!(after, before + 1);
        let anchor = session.time_at_cycle(Fraction::ZERO);
        assert!(anchor >= 1.0, "cycle 0 anchored at or after 1.0s: {anchor}");
        let onsets = session
            .schedule_at(anchor)
            .expect("schedule_at after restart");
        assert!(
            onsets.iter().any(|onset| onset.whole_begin == "0/1"),
            "beat 1 (cycle 0) must sound after restart: {onsets:?}"
        );
    }

    #[test]
    fn wants_json_includes_ui_events_vst_and_import_midi() {
        let play_ui = Cli::try_parse_from(["rustel", "play", "song.strudel", "--ui-events"])
            .expect("play --ui-events");
        assert!(play_ui.command.wants_json());
        let vst_json = Cli::try_parse_from(["rustel", "vst", "-j"]).expect("vst -j");
        assert!(vst_json.command.wants_json());
        let import_json =
            Cli::try_parse_from(["rustel", "import-midi", "in.mid", "-j"]).expect("import-midi -j");
        assert!(import_json.command.wants_json());
    }

    #[test]
    fn slider_control_applies_only_to_exact_active_layout_and_range() {
        let source = "slider(.25, 0, 1, .05)";
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("slider score");
        let generation = session.generation();
        let mut layout = UiLayoutDelivery::default();
        layout.observe(source, generation).expect("slider layout");

        // A control naming a layout that was built but never delivered cannot
        // come from a client that follows the protocol.
        let undelivered = slider_control(
            layout.sliders.values().next().expect("layout slider"),
            &layout,
            generation,
            0.75,
        );
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &undelivered, None),
            UiSliderApplyStatus::Stale
        );
        assert!(layout.try_deliver(|_| Ok(())));

        let applied = slider_control(&layout.sliders[&undelivered.id], &layout, generation, 0.75);
        assert!(applied.wire_valid());
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &applied, None),
            UiSliderApplyStatus::Applied
        );
        assert_eq!(layout.sliders[&undelivered.id].value, 0.75);
        let haps = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query updated slider");
        assert_eq!(haps[0].value.as_f64(), Some(0.75));

        let mut stale_generation = applied.clone();
        stale_generation.generation += 1;
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &stale_generation, None),
            UiSliderApplyStatus::Stale
        );
        let mut stale_revision = applied.clone();
        stale_revision.source_revision = "b".repeat(64);
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &stale_revision, None),
            UiSliderApplyStatus::Stale
        );
        let mut unknown = applied.clone();
        unknown.id = "999:1000".into();
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &unknown, None),
            UiSliderApplyStatus::Unknown
        );
        let mut out_of_range = applied;
        out_of_range.value = 1.01;
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &out_of_range, None),
            UiSliderApplyStatus::OutOfRange
        );
        assert_eq!(
            session
                .query(Fraction::ZERO, Fraction::ONE)
                .expect("query retained slider")[0]
                .value
                .as_f64(),
            Some(0.75)
        );
    }

    #[test]
    fn slider_requery_replaces_only_events_at_and_after_the_safe_takeover() {
        let source = "slider(.25, 0, 1, .05).fast(8)";
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("slider score");
        session.set_schedule_lead(0.1);
        session.set_continuity_margin(0.1);
        let generation_before = session.generation();
        let old = session
            .schedule_through(0.0, 0.5)
            .expect("prefill old slider value");
        assert!(old.iter().any(|onset| onset.target_time < 0.2));
        assert!(old.iter().all(|onset| {
            onset.generation == generation_before
                && onset.value == rustel_runtime::ValueJson::Number(0.25)
        }));

        let mut layout = UiLayoutDelivery::default();
        layout
            .observe(source, generation_before)
            .expect("slider layout");
        assert!(layout.try_deliver(|_| Ok(())), "layout delivered");
        let slider = layout.sliders.values().next().expect("slider").clone();
        let control = slider_control(&slider, &layout, generation_before, 0.75);
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &control, None),
            UiSliderApplyStatus::Applied
        );
        let (requery_before, generation_after) = session
            .requery_active_at(0.1)
            .expect("valid control requery")
            .expect("active graph");
        assert_eq!(requery_before, generation_before);
        assert_eq!(generation_after, generation_before + 1);
        assert_eq!(session.take_requery_takeover_time(), Some(0.2));

        assert!(
            observe_ui_layout_if_audible(&mut layout, source, generation_after, generation_after,)
                .expect("post-control layout")
        );
        layout.sync_slider_values(&session);
        assert_eq!(layout.sliders[&slider.id].value, 0.75);
        assert_eq!(
            layout
                .pending
                .as_ref()
                .expect("pending layout")
                .ui_layout
                .sliders[0]
                .value,
            0.75
        );

        let new = session
            .schedule_through(0.1, 0.6)
            .expect("prefill new slider value");
        assert!(!new.is_empty());
        assert!(new.iter().all(|onset| {
            onset.generation == generation_after
                && onset.target_time >= 0.2 - 1e-9
                && onset.value == rustel_runtime::ValueJson::Number(0.75)
        }));
    }

    #[test]
    fn unwatched_slider_control_cutover_publishes_the_device_generation() {
        use rustel_runtime::Language;
        use std::sync::atomic::{AtomicU64, Ordering};

        // The slider rides a SOUNDING pattern. A bare `slider(...)` lane
        // haps as plain numbers, and strudel.cc refuses non-object hap
        // values, so such a score is silent on strudel.cc too -- every
        // onset would be refused and the cutover would have no audio to
        // prefill. This test is about the control cutover publishing a
        // generation, not about that refusal.
        let source = "s(\"bd*8\").speed(slider(.25, 0, 1, .05))";
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("slider score");
        session.set_schedule_lead(0.1);
        session.set_continuity_margin(0.1);
        let audible_generation = session.generation();
        let mut producer =
            rustel_runtime::LiveFileProducer::from_loaded_sources_with_prebake_floor(
                "unused.strudel",
                Language::Strudel,
                source,
                None,
                std::time::Duration::ZERO,
                std::time::Duration::from_millis(2),
                std::time::Duration::from_millis(2),
            )
            .expect("producer");
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("initial generation does not cut over"),
                |_| true,
            )
            .expect("initial prefill");

        let mut layout = UiLayoutDelivery::default();
        layout
            .observe(source, audible_generation)
            .expect("slider layout");
        // Controls are only legitimate for a layout the client received.
        assert!(layout.try_deliver(|_| Ok(())), "layout delivered");
        let slider = layout.sliders.values().next().expect("slider").clone();
        let control = slider_control(&slider, &layout, audible_generation, 0.75);
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &control, None),
            UiSliderApplyStatus::Applied
        );
        let (before, after) = session
            .requery_active_at(0.0)
            .expect("control requery")
            .expect("active graph");
        producer.arm_control_requery(before, after);

        let published = AtomicU64::new(0);
        let takeover = AtomicU64::new(u64::MAX);
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |generation, frame, _cut| {
                    published.store(generation, Ordering::Release);
                    takeover.store(frame, Ordering::Release);
                },
                |_| true,
            )
            .expect("control cutover prefill");
        assert_eq!(published.load(Ordering::Acquire), after);
        assert_ne!(
            takeover.load(Ordering::Acquire),
            u64::MAX,
            "control cutover must publish a takeover frame with the generation"
        );
    }

    #[test]
    fn output_recycle_requeries_from_new_rate_lead_and_refills_before_cutover() {
        use rustel_runtime::Language;

        let source = "note('c4').fast(16)";
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("score");
        session.set_schedule_lead(0.1);
        session.set_continuity_margin(0.1);
        let audible_generation = session.generation();
        let mut producer =
            rustel_runtime::LiveFileProducer::from_loaded_sources_with_prebake_floor(
                "unused.strudel",
                Language::Strudel,
                source,
                None,
                std::time::Duration::ZERO,
                std::time::Duration::from_millis(2),
                std::time::Duration::from_millis(2),
            )
            .expect("producer");
        let mut old_frames = Vec::new();
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("initial generation does not cut over"),
                |event| {
                    old_frames.push(event.target_frame);
                    true
                },
            )
            .expect("old-rate prefill");
        assert!(
            !old_frames.is_empty(),
            "fixture produced no old-rate horizon"
        );
        assert_eq!(session.generation(), audible_generation);

        // The replacement stream runs at a different rate and has an empty
        // ring. Recovery skips only its newly consumed scheduling lead, then
        // queries the remainder of the normal live horizon in the new frame
        // domain before publishing the generation.
        let recovery_now = 0.25;
        let new_sample_rate = 44_100;
        let (before, after) = session
            .requery_after_output_recycle_at(recovery_now)
            .expect("recovery requery")
            .expect("active graph");
        assert_eq!(before, audible_generation);
        producer.arm_output_recovery_requery(before, after);

        let mut publication = None;
        let mut recovered_frames = Vec::new();
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || recovery_now,
                new_sample_rate,
                |generation, takeover_frame, _cut| publication = Some((generation, takeover_frame)),
                |event| {
                    recovered_frames.push((event.generation, event.target_frame));
                    true
                },
            )
            .expect("new-rate recovery prefill");

        let expected_takeover = ((recovery_now + 0.1) * f64::from(new_sample_rate)).round() as u64;
        assert_eq!(publication, Some((after, expected_takeover)));
        assert!(
            !recovered_frames.is_empty(),
            "recovery published without refilling the drained horizon"
        );
        assert!(
            recovered_frames
                .iter()
                .all(|(generation, frame)| { *generation == after && *frame >= expected_takeover })
        );
    }

    #[test]
    fn failed_slider_prefill_can_be_corrected_from_the_audible_layout() {
        use rustel_runtime::Language;

        let source = r#"note("c4").fast(slider(8, 1, 10000000, 1))"#;
        let mut session = Session::new().expect("session");
        session.evaluate(source).expect("slider score");
        session.set_schedule_lead(0.1);
        session.set_continuity_margin(0.1);
        let audible_generation = session.generation();
        let mut producer =
            rustel_runtime::LiveFileProducer::from_loaded_sources_with_prebake_floor(
                "unused.strudel",
                Language::Strudel,
                source,
                None,
                std::time::Duration::ZERO,
                std::time::Duration::from_millis(2),
                std::time::Duration::from_millis(2),
            )
            .expect("producer");
        producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("initial generation does not cut over"),
                |_| true,
            )
            .expect("initial prefill");

        let mut layout = UiLayoutDelivery::default();
        layout
            .observe(source, audible_generation)
            .expect("slider layout");
        assert!(layout.try_deliver(|_| Ok(())), "layout delivered");
        let slider = layout.sliders.values().next().expect("slider").clone();
        let bad = slider_control(&slider, &layout, audible_generation, 10_000_000.0);
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &bad, None),
            UiSliderApplyStatus::Applied
        );
        let (before_bad, bad_generation) = session
            .requery_active_at(0.0)
            .expect("bad control requery")
            .expect("active graph");
        producer.arm_control_requery(before_bad, bad_generation);
        let pending = PendingUiControlCutover {
            audible_generation,
            session_generation: bad_generation,
        };

        let error = producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |_, _, _| panic!("bad slider generation reached the device"),
                |_| true,
            )
            .expect_err("pathological slider value must refuse its prefill");
        assert!(
            matches!(error, RuntimeError::ResourceLimit(_)),
            "unexpected bad-slider error: {error:?}"
        );
        assert_eq!(session.active_source(), Some(source));

        let correction = slider_control(&slider, &layout, audible_generation, 8.0);
        let corrective_generation =
            pending.corrective_generation(session.generation(), audible_generation);
        assert_eq!(corrective_generation, Some(audible_generation));
        assert_eq!(
            apply_ui_slider_control(&session, &mut layout, &correction, corrective_generation,),
            UiSliderApplyStatus::Applied
        );
        let (before_good, good_generation) = session
            .requery_active_at(0.0)
            .expect("corrective requery")
            .expect("active graph");
        assert_eq!(before_good, bad_generation);
        producer.arm_control_requery(before_good, good_generation);

        let mut published = Vec::new();
        let recovered = producer
            .step_unwatched_with_clock_and_cutover(
                &mut session,
                || 0.0,
                48_000,
                |generation, _, _| published.push(generation),
                |_| true,
            )
            .expect("corrective value must supersede failed control prefill");
        assert_eq!(published, [good_generation]);
        assert_eq!(recovered.watch, rustel_runtime::WatchPoll::Unchanged);
        assert_eq!(session.active_source(), Some(source));
    }

    #[test]
    fn live_voice_exhaustion_is_a_resource_limit_not_a_device_failure() {
        let error = runtime_device_error(rustel_audio::DevicePlaybackError::ResourceLimit(
            "voice capacity".into(),
        ));
        assert_eq!(error.kind(), "resource-limit");
        assert_eq!(exit_code_for(error.kind()), exit::RESOURCE_LIMIT);
    }

    #[test]
    fn explicit_prebake_reaches_the_live_producer() {
        use rustel_runtime::{Language, ReloadStatus, WatchPoll, WatchTarget};

        let temp = TempDir::new("live-prebake-assembly");
        let score = temp.0.join("song.strudel");
        let prebake = temp.0.join("prebake.js");
        let initial_setup = "globalThis.liveHelper = () => note('c4').fast(8);";
        let initial_score = "liveHelper()";
        std::fs::write(&prebake, initial_setup).expect("write setup");
        std::fs::write(&score, initial_score).expect("write score");
        let input = SourceInput {
            file: Some(score.clone()),
            eval: None,
            sample_access: SampleAccessArgs::default(),
        };
        let mut session = Session::new().expect("session");
        let cancellation = std::sync::atomic::AtomicBool::new(false);
        let loaded = load_musician_sources(&mut session, &input, Some(&prebake), &cancellation)
            .expect("load product sources");
        let generation = session.generation();
        let mut producer = build_live_producer(
            &score,
            Language::Strudel,
            &loaded,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(20),
            std::time::Duration::from_millis(2),
        )
        .expect("assemble product producer");
        producer
            .step(
                &mut session,
                std::time::Duration::ZERO,
                0.0,
                48_000,
                |_, _, _| {},
                |_| true,
            )
            .expect("baseline step");

        std::fs::write(
            &prebake,
            "globalThis.liveHelper = () => note('e4').fast(8);",
        )
        .expect("edit setup");
        let pending = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(20),
                0.020,
                48_000,
                |_, _, _| panic!("pending setup changed generation"),
                |_| true,
            )
            .expect("observe setup");
        assert_eq!(pending.prebake_watch, WatchPoll::Pending);
        let installed = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(120),
                0.120,
                48_000,
                |_, _, _| panic!("setup-only edit changed generation"),
                |_| true,
            )
            .expect("install setup");
        let WatchPoll::Event(ref event) = installed.prebake_watch else {
            panic!("product setup was not watched: {installed:?}");
        };
        assert_eq!(event.target, WatchTarget::Prebake);
        assert_eq!(event.status, ReloadStatus::Installed);
        assert_eq!(session.generation(), generation);

        std::fs::write(&score, "liveHelper().fast(2)").expect("edit score");
        let pending = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(140),
                0.140,
                48_000,
                |_, _, _| panic!("pending score changed generation"),
                |_| true,
            )
            .expect("observe score");
        assert_eq!(pending.watch, WatchPoll::Pending);
        let mut published = Vec::new();
        let installed = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(240),
                0.240,
                48_000,
                |next, _, _| published.push(next),
                |_| true,
            )
            .expect("install score");
        let WatchPoll::Event(ref event) = installed.watch else {
            panic!("product score was not watched: {installed:?}");
        };
        assert_eq!(event.target, WatchTarget::Score(Language::Strudel));
        assert_eq!(event.status, ReloadStatus::Installed);
        assert_eq!(published, [generation + 1]);
        let current = session
            .query(Fraction::ZERO, Fraction::ONE)
            .expect("query product replacement");
        assert!(!current.is_empty(), "product replacement became silence");
        assert!(
            current.iter().all(|hap| hap.value.show().contains("e4")),
            "product dropped the explicit prebake: {current:?}"
        );
    }

    #[test]
    fn watched_ui_layout_recovers_from_an_invalid_startup_score() {
        use rustel_runtime::{Language, ReloadStatus, WatchPoll};

        let temp = TempDir::new("ui-invalid-startup");
        let score = temp.0.join("song.strudel");
        std::fs::write(&score, "note(").expect("write invalid startup score");
        let input = SourceInput {
            file: Some(score.clone()),
            eval: None,
            sample_access: SampleAccessArgs::default(),
        };
        let mut session = Session::new().expect("session");
        let cancellation = std::sync::atomic::AtomicBool::new(false);
        let (loaded, startup_error) =
            load_watch_musician_sources(&mut session, &input, None, &cancellation)
                .expect("watch startup remains recoverable");
        assert!(startup_error.is_some(), "invalid startup was not reported");
        assert!(
            session.active_source().is_none(),
            "invalid startup installed a source"
        );

        let mut producer = build_live_producer(
            &score,
            Language::Strudel,
            &loaded,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(20),
            std::time::Duration::from_millis(2),
        )
        .expect("assemble watched producer");
        let valid = r#"note("c4").scope()"#;
        std::fs::write(&score, valid).expect("repair startup score");
        let pending = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(20),
                0.020,
                48_000,
                |_, _, _| panic!("pending repair changed generation"),
                |_| true,
            )
            .expect("observe repaired score");
        assert_eq!(pending.watch, WatchPoll::Pending);

        let continued = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(21),
                0.021,
                48_000,
                |_, _, _| panic!("continuation sample changed generation"),
                |_| true,
            )
            .expect("measure no-pattern continuation");
        assert_eq!(continued.watch, WatchPoll::Unchanged);

        let installed = producer
            .step(
                &mut session,
                std::time::Duration::from_millis(140),
                0.140,
                48_000,
                |_, _, _| {},
                |_| true,
            )
            .expect("install repaired score");
        let WatchPoll::Event(event) = installed.watch else {
            panic!("repaired score did not produce a reload event: {installed:?}");
        };
        assert_eq!(event.status, ReloadStatus::Installed);
        assert_eq!(session.active_source(), Some(valid));

        let mut delivery = UiLayoutDelivery::default();
        assert!(
            delivery
                .observe(valid, session.generation())
                .expect("build recovered layout")
        );
        assert!(delivery.audio_requested());
        assert!(delivery.try_deliver(|layout| {
            assert_eq!(layout.ui_layout.generation, session.generation());
            assert_eq!(
                layout.ui_layout.source_revision,
                rustel_runtime::ui_events::source_revision(valid)
            );
            Ok(())
        }));
        assert!(delivery.ready_for(session.generation()));
    }

    /// A save with a plugin copy that is not ready says `waiting:`, and the
    /// score in play plays on. A save back to the text in play ends the wait
    /// and its plan. The save lands when its copy is ready, and `Updated`
    /// comes after the line. The load of the fixture takes 600 ms, as the
    /// load of a large plugin does.
    #[cfg(feature = "vst")]
    #[test]
    fn a_save_says_waiting_until_its_plugin_copy_is_ready() {
        use rustel_runtime::{Language, ReloadStatus, WatchPoll};

        let temp = TempDir::new("plugin-save");
        let plugins = temp.0.join("plugins");
        std::fs::create_dir_all(&plugins).expect("plugin folder");
        rustel_vst3_fixture::install(&plugins);
        rustel_runtime::vst::pin_standard_folders(vec![plugins]);
        let host = rustel_runtime::vst::host();
        host.set_preset_folder(temp.0.join("presets"));
        host.wait_idle();
        // SAFETY: the plugin thread has no work, and no other test of this
        // binary loads a plugin. So no other thread reads a variable now.
        unsafe { std::env::set_var(rustel_vst3_fixture::SLOW_ENV, "600") };
        let score = temp.0.join("song.strudel");
        let playing = "note('c3').s('sine').gain(0).fast(8)";
        std::fs::write(&score, playing).expect("write score");
        let input = SourceInput {
            file: Some(score.clone()),
            eval: None,
            sample_access: SampleAccessArgs::default(),
        };
        let mut session = Session::new().expect("session");
        session.set_direct_diagnostic_logging(false);
        // A note asks the plugin host through the sample library, as in a
        // play.
        let library = rustel_runtime::samples::SampleLibrary::empty();
        session.set_sample_library_for_test(std::sync::Arc::new(library));
        let cancellation = std::sync::atomic::AtomicBool::new(false);
        let loaded = load_musician_sources(&mut session, &input, None, &cancellation)
            .expect("load the score");
        let device = rustel_audio::LiveScalarDevice::start_output_with_options(
            Some(rustel_audio::SILENT_OUTPUT_NAME),
            session.generation(),
            live_output_options(&session, None),
        )
        .expect("silent output");
        session.attach_instruments(&device);
        let mut producer = build_live_producer(
            &score,
            Language::Strudel,
            &loaded,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(20),
            std::time::Duration::from_millis(2),
        )
        .expect("watched producer");

        // The lines of the run, as `rustel play --watch` prints them.
        let output = LiveOutput::new(0, false, false);
        let mut lines = Vec::new();
        let started = std::time::Instant::now();
        let save = "note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)";
        // The turn of the save back to the text in play.
        let mut back = None;
        for turn in 0_u64.. {
            if turn == 1 {
                std::fs::write(&score, save).expect("save the score");
            }
            let at = std::time::Duration::from_millis(20 * turn);
            let step = producer
                .step(
                    &mut session,
                    at,
                    at.as_secs_f64(),
                    48_000,
                    |_, _, _| {},
                    |_| true,
                )
                .expect("a step");
            let diagnostics = session.take_diagnostics().into_iter();
            let diagnostics = diagnostics
                .filter(|diagnostic| diagnostic.kind != rustel_runtime::VOICE_NOTICE_DIAGNOSTIC);
            for diagnostic in diagnostics {
                let event = serde_json::json!({
                    "live_error": {
                        "kind": diagnostic.kind,
                        "message": diagnostic.message,
                        "recoverable": diagnostic.recoverable,
                    }
                });
                lines.extend(output.render(LiveDetail::Essential, &event));
            }
            if let WatchPoll::Event(event) = step.watch {
                assert_eq!(event.status, ReloadStatus::Installed, "{lines:?}");
                let event = serde_json::json!({
                    "reload": { "path": "song.strudel", "status": "installed" }
                });
                lines.extend(output.render(LiveDetail::Essential, &event));
                break;
            }
            // The score in play plays on.
            assert_eq!(session.active_source(), Some(playing), "{lines:?}");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "the save did not land: {lines:?}"
            );
            // A save back to the text in play ends the wait of the save and
            // its plan, and the plugin host ends the copy only the plan made.
            // The save comes again after the load of the plugin.
            match back {
                None if session.plugins_waited_for(save).is_some() => {
                    std::fs::write(&score, playing).expect("save back");
                    back = Some(turn);
                }
                Some(back_turn) if turn == back_turn + 2 => {
                    assert!(session.plugins_waited_for(save).is_none(), "{lines:?}");
                    host.wait_idle();
                    let copies: usize = host.plugins().iter().map(|plugin| plugin.running).sum();
                    assert_eq!(copies, 0, "the copy only the plan made");
                    std::fs::write(&score, save).expect("save again");
                }
                _ => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        host.wait_idle();
        // SAFETY: as above.
        unsafe { std::env::remove_var(rustel_vst3_fixture::SLOW_ENV) };
        assert_eq!(
            lines,
            [
                "waiting: plugin \"rustel fixture\" is still loading",
                "Updated song.strudel",
            ]
        );
        drop(device);
        rustel_runtime::vst::pin_standard_folders(Vec::new());
    }

    /// A bounce's length as a person writes it: seconds, minutes, m:ss,
    /// hours, bars; nonsense is refused with the forms spelled out.
    #[test]
    fn render_lengths_read_seconds_minutes_and_bars() {
        assert_eq!(
            parse_render_length("60").expect("the length parses"),
            RenderLength::Seconds(60.0)
        );
        assert_eq!(
            parse_render_length("30s").expect("the length parses"),
            RenderLength::Seconds(30.0)
        );
        assert_eq!(
            parse_render_length("2m").expect("the length parses"),
            RenderLength::Seconds(120.0)
        );
        assert_eq!(
            parse_render_length("1:30").expect("the length parses"),
            RenderLength::Seconds(90.0)
        );
        assert_eq!(
            parse_render_length("1h").expect("the length parses"),
            RenderLength::Seconds(3600.0)
        );
        assert_eq!(
            parse_render_length("16b").expect("the length parses"),
            RenderLength::Cycles(16.0)
        );
        assert_eq!(
            parse_render_length(" 4 bars ").expect("the length parses"),
            RenderLength::Cycles(4.0)
        );
        assert_eq!(
            parse_render_length("0.5m").expect("the length parses"),
            RenderLength::Seconds(30.0)
        );
        for (text, seconds) in [
            ("1e-3", 0.001),
            ("1E+2", 100.0),
            ("+2", 2.0),
            ("1e-3s", 0.001),
            ("1e-3 minutes", 0.06),
            ("1e12", 1e12),
        ] {
            assert_eq!(
                parse_render_length(text).expect("the length parses"),
                RenderLength::Seconds(seconds),
                "{text}"
            );
        }
        assert_eq!(
            parse_render_length("1e-3b").expect("the length parses"),
            RenderLength::Cycles(0.001)
        );
        for bad in [
            "", "abc", "-3", "1:x", "5 weeks", "1e", "NaN", "inf", "1e309",
        ] {
            let error = parse_render_length(bad)
                .expect_err("the length parses")
                .to_string();
            assert!(error.contains("seconds (60, 30s)"), "{bad}: {error}");
        }
    }

    /// A length in seconds of one cycle or more ends on the nearest whole
    /// cycle, so a bounce does not stop mid-bar. A shorter length and a count
    /// of cycles stay as given.
    #[test]
    fn render_lengths_end_on_a_cycle() {
        let on = |length: RenderLength| length.on_a_cycle(0.5);
        assert_eq!(on(RenderLength::Seconds(60.0)), (60.0, Some(30.0)));
        assert_eq!(
            on(RenderLength::Seconds(60.9)),
            (60.0, Some(30.0)),
            "nearest"
        );
        assert_eq!(on(RenderLength::Seconds(63.0)), (64.0, Some(32.0)));
        assert_eq!(
            on(RenderLength::Seconds(0.2)),
            (0.2, None),
            "under a cycle is deliberate"
        );
        assert_eq!(on(RenderLength::Cycles(32.0)), (64.0, Some(32.0)));
        assert_eq!(
            RenderLength::Seconds(7.0).on_a_cycle(0.0),
            (7.0, None),
            "no tempo, as asked"
        );
        // 8 s at 27 cycles a minute is the same bounce as 4 cycles.
        assert_eq!(
            RenderLength::Seconds(8.0).on_a_cycle(0.45),
            RenderLength::Cycles(4.0).on_a_cycle(0.45)
        );
        assert_eq!(format_cycles(32.0), "32");
        assert_eq!(format_cycles(2.5), "2.50");
    }

    /// The output's extension says the format, and a missing output lands
    /// beside the score with the format's extension.
    #[test]
    fn render_output_names_carry_their_format() {
        use std::path::Path;
        assert!(matches!(
            format_for_output(Path::new("take.MP3")),
            RenderCliFormat::Mp3
        ));
        assert!(matches!(
            format_for_output(Path::new("dump.json")),
            RenderCliFormat::OnsetJson
        ));
        assert!(matches!(
            format_for_output(Path::new("take.wav")),
            RenderCliFormat::ScalarWav
        ));
        assert!(matches!(
            format_for_output(Path::new("take")),
            RenderCliFormat::ScalarWav
        ));
        assert_eq!(
            default_render_output(Some(Path::new("sets/song.strudel")), RenderCliFormat::Mp3),
            PathBuf::from("sets/song.mp3")
        );
        assert_eq!(
            default_render_output(Some(Path::new("song.strudel")), RenderCliFormat::ScalarWav),
            PathBuf::from("song.wav")
        );
        assert_eq!(
            default_render_output(None, RenderCliFormat::OnsetJson),
            PathBuf::from("render.json")
        );
    }

    /// `export FILE` needs nothing else; the length forms and the flags
    /// parse; `--json` and the JSON verbosity are what make an error a JSON
    /// envelope.
    #[test]
    fn export_parses_with_only_a_score_and_json_is_asked_for_explicitly() {
        let cli = Cli::try_parse_from([product::COMMAND_NAME, "export", "song.strudel"])
            .expect("a bare export");
        match cli.command {
            Command::Render {
                output,
                duration,
                cycles,
                until_silence,
                json,
                ..
            } => {
                assert!(output.is_none() && duration.is_none() && cycles.is_none());
                assert!(!until_silence && !json);
            }
            other => panic!("not an export: {other:?}"),
        }
        let cli = Cli::try_parse_from([
            product::COMMAND_NAME,
            "render",
            "song.strudel",
            "--duration",
            "1:30",
            "--until-silence",
            "--silence-floor",
            "-50",
            "-o",
            "take.mp3",
            "--json",
        ])
        .expect("the long form");
        match cli.command {
            Command::Render {
                output,
                duration,
                until_silence,
                silence_floor,
                json,
                format,
                ..
            } => {
                assert_eq!(output, Some(PathBuf::from("take.mp3")));
                assert_eq!(duration.as_deref(), Some("1:30"));
                assert!(until_silence && json && format.is_none());
                assert_eq!(silence_floor, -50.0);
            }
            other => panic!("not a render: {other:?}"),
        }
        assert!(
            Cli::try_parse_from([
                product::COMMAND_NAME,
                "export",
                "song.strudel",
                "--duration",
                "4",
                "--cycles",
                "4"
            ])
            .is_err(),
            "a length is one thing or the other"
        );
        let cli = Cli::try_parse_from([
            product::COMMAND_NAME,
            "render",
            "song.strudel",
            "--stems",
            "--format",
            "scalar-f32",
        ])
        .expect("a stems export");
        match cli.command {
            Command::Render { stems, format, .. } => {
                assert!(stems, "--stems parses on");
                assert!(
                    matches!(format, Some(RenderCliFormat::ScalarF32)),
                    "the float format parses: {format:?}"
                );
            }
            other => panic!("not a render: {other:?}"),
        }
        let wants = |line: &[&str]| {
            let mut args = vec![product::COMMAND_NAME];
            args.extend_from_slice(line);
            let cli = Cli::try_parse_from(args).expect("parses");
            cli.wants_json()
        };
        assert!(!wants(&["export", "song.strudel"]));
        assert!(wants(&["export", "song.strudel", "--json"]));
        assert!(
            wants(&["export", "song.strudel", "-vj"]),
            "a cluster is still asked"
        );
        assert!(wants(&["devices", "--json"]));
        assert!(wants(&["validate", "-j", "song.strudel"]));
        assert!(wants(&["play", "song.strudel", "-vvv"]));
        assert!(!wants(&["play", "song.strudel", "-vv"]));
        // `play` is the line a musician actually types. It had no --json of
        // its own while every other command grew one, so the only way to ask
        // was -vvv, which also turns on every live diagnostic.
        assert!(!wants(&["play", "song.strudel"]));
        assert!(
            wants(&["play", "song.strudel", "--json"]),
            "play asks like every other command"
        );
        assert!(wants(&["play", "song.strudel", "-j"]));
        assert!(
            Cli::try_parse_from([
                product::COMMAND_NAME,
                "play",
                "song.strudel",
                "--json",
                "--follow",
            ])
            .is_err(),
            "--follow draws prose to the stdout --json promises for JSON alone"
        );
        // Every command reads as prose until it is asked otherwise; none of
        // them is JSON by being itself.
        for command in [
            vec!["query", "-e", "pure(1)"],
            vec!["trace", "-e", "pure(1)"],
            vec!["bench", "-e", "pure(1)"],
            vec!["samples", "list"],
        ] {
            assert!(!wants(&command), "{command:?} asked for JSON unprompted");
            let mut asked = command.clone();
            asked.push("--json");
            assert!(wants(&asked), "{asked:?} asked and was not heard");
        }
        assert!(wants(&["samples", "audition", "--stdio"]));
        assert!(wants(&["samples", "audition", "bd", "--json"]));
        assert!(!wants(&["samples", "audition", "bd"]));
    }

    #[test]
    fn ui_control_audition_commands_parse_validate_and_ack() {
        let lines = [
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "audition",
                    "sound": "sine",
                    "notes": ["c4", 64, "g4"],
                    "gain": 0.75,
                    "duration": 0.2,
                    "request": "aud-ok"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "audition",
                    "sound": "sine",
                    "gain": 99.0,
                    "request": "aud-bad-gain"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "audition",
                    "sound": "sine",
                    "note": "c4",
                    "notes": ["e4"],
                    "request": "aud-both-notes"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "audition",
                    "sound": "definitely_missing_sound",
                    "request": "aud-missing"
                }
            }),
            serde_json::json!({
                "ui_control": {
                    "version": 1,
                    "kind": "audition_stop",
                    "request": "aud-stop"
                }
            }),
        ];
        let mut wire = Vec::new();
        for line in &lines {
            wire.extend_from_slice(line.to_string().as_bytes());
            wire.push(b'\n');
        }
        let pending = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_PENDING_UI_COMMANDS);
        read_ui_controls_with_commands(std::io::Cursor::new(wire), &pending, Some(&tx));
        drop(tx);
        let commands: Vec<UiDiscreteControl> = rx.try_iter().collect();
        assert_eq!(commands.len(), 5);

        #[cfg(feature = "device-audio")]
        {
            let library = rustel_runtime::samples::SampleLibrary::empty();
            let access = ScoreSampleAccess::denied();
            let device = rustel_audio::LiveScalarDevice::start_output(
                Some(rustel_audio::SILENT_OUTPUT_NAME),
                1,
            )
            .expect("silent device");
            let retained = std::collections::HashMap::new();
            let mut tracker = rustel_runtime::audition::AuditionTracker::new();

            let acks: Vec<_> = commands
                .into_iter()
                .map(|command| {
                    audition::apply_ui_audition_command(
                        &command.kind,
                        command.request,
                        Some(&library),
                        &access,
                        &device,
                        &retained,
                        0.5,
                        3,
                        &mut tracker,
                    )
                    .expect("ack")
                    .ui_control_ack
                })
                .collect();

            assert_eq!(acks[0].request, "aud-ok");
            assert!(acks[0].accepted);
            assert_eq!(acks[0].generation, 3);
            assert!(acks[0].message.is_none());

            for bad in &acks[1..4] {
                assert!(!bad.accepted, "{bad:?}");
                assert!(bad.message.as_deref().is_some_and(|msg| !msg.is_empty()));
            }

            assert_eq!(acks[4].request, "aud-stop");
            assert!(acks[4].accepted);
            assert!(acks[4].message.is_none());

            device.stop_and_wait(std::time::Duration::from_millis(200));
        }
    }

    #[test]
    fn samples_list_surfaces_incomplete_failed_and_timed_out_manifests() {
        use rustel_runtime::samples::{
            CacheState, ManifestState, SampleCatalogue, SampleCataloguePack, SampleCatalogueSound,
            SoundCategory, SoundOrigin,
        };

        let mut catalogue = SampleCatalogue {
            complete: false,
            warnings: vec![
                "piano: manifest failed to load: offline".to_owned(),
                "vcsl: manifest is still loading".to_owned(),
                "tidal-drum-machines-alias: alias manifest is still loading".to_owned(),
            ],
            packs: vec![
                SampleCataloguePack {
                    pack: "Dirt-Samples".to_owned(),
                    category: SoundCategory::Dirt,
                    source: "https://strudel.b-cdn.net/Dirt-Samples/".to_owned(),
                    shortcut: None,
                    import: None,
                    built_in: true,
                    sounds: 1,
                    files: 3,
                    cached_files: 0,
                    cached_bytes: 0,
                    cache_state: CacheState::Uncached,
                    manifest_state: ManifestState::Ready,
                    manifest_error: None,
                },
                SampleCataloguePack {
                    pack: "piano".to_owned(),
                    category: SoundCategory::Piano,
                    source: "https://strudel.b-cdn.net/piano.json".to_owned(),
                    shortcut: None,
                    import: None,
                    built_in: true,
                    sounds: 0,
                    files: 0,
                    cached_files: 0,
                    cached_bytes: 0,
                    cache_state: CacheState::Uncached,
                    manifest_state: ManifestState::Failed,
                    manifest_error: Some("offline".to_owned()),
                },
                SampleCataloguePack {
                    pack: "vcsl".to_owned(),
                    category: SoundCategory::Orchestra,
                    source: "https://strudel.b-cdn.net/vcsl.json".to_owned(),
                    shortcut: None,
                    import: None,
                    built_in: true,
                    sounds: 0,
                    files: 0,
                    cached_files: 0,
                    cached_bytes: 0,
                    cache_state: CacheState::Uncached,
                    manifest_state: ManifestState::Loading,
                    manifest_error: None,
                },
            ],
            sounds: vec![SampleCatalogueSound {
                pack: "Dirt-Samples".to_owned(),
                sound: "casio".to_owned(),
                variants: 3,
                files: 3,
                pitched: false,
                category: SoundCategory::Dirt,
                origin: SoundOrigin::Default,
                source: "https://strudel.b-cdn.net/Dirt-Samples/".to_owned(),
                shortcut: None,
                import: None,
                cached_files: 0,
                cached_bytes: 0,
                cache_state: CacheState::Uncached,
                variant_names: Vec::new(),
            }],
        };

        sample_cache::apply_manifest_wait_timeout(&mut catalogue, true);
        assert_eq!(
            catalogue.packs[2].manifest_error.as_deref(),
            Some("timed out waiting for manifest")
        );
        assert_eq!(
            catalogue.warnings,
            [
                "piano: manifest failed to load: offline",
                "vcsl: timed out waiting for manifest",
                "tidal-drum-machines-alias: timed out waiting for alias manifest",
            ]
        );

        let snapshot =
            sample_cache::samples_list_json_snapshot(&catalogue, std::path::Path::new("/cache"));
        assert_eq!(snapshot["complete"], false);
        assert_eq!(snapshot["warnings"].as_array().expect("warnings").len(), 3);
        assert_eq!(snapshot["packs"][0]["manifest_state"], "ready");
        assert!(snapshot["packs"][0]["manifest_error"].is_null());
        assert_eq!(snapshot["packs"][1]["manifest_state"], "failed");
        assert_eq!(snapshot["packs"][1]["manifest_error"], "offline");
        assert_eq!(snapshot["packs"][2]["manifest_state"], "loading");
        assert_eq!(
            snapshot["packs"][2]["manifest_error"],
            "timed out waiting for manifest"
        );

        let (lines, warnings) = sample_cache::format_samples_list_text(&catalogue, false);
        let text = lines.join("\n");
        assert!(
            text.contains("Dirt-Samples") && text.contains("casio"),
            "{text}"
        );
        assert!(text.contains("manifest failed"), "{text}");
        assert!(text.contains("manifest error: offline"), "{text}");
        assert!(text.contains("manifest loading"), "{text}");
        assert!(
            text.contains("manifest error: timed out waiting for manifest"),
            "{text}"
        );
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].starts_with("warning: piano:"));

        // Filtering with --cached drops 0-sound packs but keeps `complete: false` and warnings.
        let mut filtered = catalogue.clone();
        sample_cache::filter_samples_catalogue(&mut filtered, &[], None, true, false);
        assert!(!filtered.complete);
        assert_eq!(filtered.warnings.len(), 3);
        assert!(filtered.packs.is_empty());
        assert!(filtered.sounds.is_empty());
        let (filtered_lines, filtered_warnings) =
            sample_cache::format_samples_list_text(&filtered, false);
        assert_eq!(filtered_lines, ["No matching sounds."]);
        assert_eq!(filtered_warnings.len(), 3);

        // When only a failed pack was requested (no sounds), text mode still shows the failed pack.
        let failed_only = SampleCatalogue {
            complete: false,
            warnings: vec!["piano: manifest failed to load: offline".to_owned()],
            packs: vec![catalogue.packs[1].clone()],
            sounds: Vec::new(),
        };
        let (failed_lines, failed_warnings) =
            sample_cache::format_samples_list_text(&failed_only, false);
        let failed_text = failed_lines.join("\n");
        assert!(
            !failed_text.contains("No matching sounds."),
            "{failed_text}"
        );
        assert!(failed_text.contains("piano") && failed_text.contains("manifest failed"));
        assert!(failed_text.contains("manifest error: offline"));
        assert_eq!(
            failed_warnings,
            ["warning: piano: manifest failed to load: offline"]
        );
    }
}
