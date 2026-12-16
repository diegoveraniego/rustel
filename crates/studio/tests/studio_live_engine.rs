//! The studio engine on the headless `silent` output: the real producer,
//! the real device ring, wall-clock paced. The audio callback tripwire
//! allocator must be the process allocator, which only a binary can
//! install - hence an integration test rather than a unit test.

use rustel_transpiler::Language;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use rustel_runtime::samples::SoundReadiness;
use rustel_studio::engine::{
    Launch, StudioConfig, StudioDiagnosticLevel, StudioEngine, StudioSnapshot, StudioTick,
    StudioUpdate, StudioUpdateSendResult,
};
use rustel_studio::{RecordingReply, StudioControlEvent, StudioWorker};

#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

fn accepted_update(update: StudioUpdate) -> StudioUpdateSendResult {
    let _ = update;
    Ok(())
}

/// The tripwire is armed per process, so one engine at a time: each test
/// holds this for its whole run.
static ONE_ENGINE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn one_engine() -> std::sync::MutexGuard<'static, ()> {
    ONE_ENGINE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn reply(worker: &StudioWorker, request_id: u64, stopped: &mut bool) -> RecordingReply {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match worker.try_recv_control() {
            Ok(StudioControlEvent::Recording(outcome)) => {
                assert_eq!(outcome.request_id, Some(request_id));
                return outcome.result.expect("recording command succeeded");
            }
            Ok(StudioControlEvent::Stopped(stop)) => {
                assert!(stop.acknowledged);
                *stopped = true;
            }
            Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
            Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "recording reply timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Native audition PCM reaches the joined take between silent margins. This
/// covers ordinary recording, not exact UI-interval alignment or loss placement.
#[test]
fn recording_a_native_audition_preserves_nonzero_interior_pcm() {
    let _engine = one_engine();
    // On assertion failure the worker drops before the directory, stopping
    // audio and joining the writer before temporary-file cleanup. Disk cleanup
    // still has the existing blocking contract and needs the outer test timeout.
    let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let path = directory.path().join("audition.wav");
    assert!(!path.exists());
    let mut worker = StudioWorker::spawn(
        StudioConfig {
            output: Some("silent".into()),
            poll_interval: Duration::from_millis(2),
            ..Default::default()
        },
        #[cfg(feature = "hydra")]
        rustel_runtime::hydra::HydraBridge::new(),
    )
    .expect("worker");
    let mut stopped = false;
    let capture_id = worker.try_record(Some(path.clone())).expect("start queued");
    assert!(matches!(
        reply(&worker, capture_id, &mut stopped),
        RecordingReply::Started { capture_id: received, .. } if received == capture_id
    ));
    assert!(!stopped);
    // Startup has already run its intentional allocator canary. Global
    // counters are never reset; ONE_ENGINE excludes other live test owners.
    let callback_before = rustel_audio::tripwire::Violations::capture();

    let wait_progress = |minimum_seconds: f64, minimum_device_time: f64, require_signal: bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut heard = false;
        loop {
            let peak = worker.master().take_levels().peak;
            assert!(peak.is_finite());
            heard |= peak > 0.01;
            match worker.try_recv_control() {
                Ok(StudioControlEvent::Snapshot(snapshot)) => {
                    assert!(snapshot.playing && !snapshot.stopping);
                    assert!(snapshot.device_time.is_finite());
                    let recording = snapshot.recording.expect("the same take is still open");
                    assert_eq!(recording.path, path);
                    assert_eq!(recording.error, None);
                    assert_eq!(recording.dropped_seconds, 0.0);
                    assert!(recording.seconds.is_finite());
                    if recording.seconds >= minimum_seconds
                        && snapshot.device_time >= minimum_device_time
                        && (!require_signal || heard)
                    {
                        return (recording.seconds, snapshot.device_time);
                    }
                }
                Ok(StudioControlEvent::Recording(outcome)) => {
                    panic!("unexpected recording reply: {outcome:?}");
                }
                Ok(StudioControlEvent::Stopped(_)) => panic!("audio stopped during the take"),
                Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
                Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
                _ => {}
            }
            assert!(
                Instant::now() < deadline,
                "recording phase made no progress"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let leading = wait_progress(0.1, 0.1, false);
    assert_eq!(worker.master().take_levels().peak, 0.0);
    assert!(worker.try_audition("sine", 0.25), "audition queued");
    // The meter latch prevents a queued-but-unheard audition from advancing
    // this phase. The final decoded samples, not these clocks, prove the PCM.
    let sounding = wait_progress(leading.0 + 0.3, leading.1 + 0.3, true);
    assert!(worker.try_stop_audition(), "audition stop queued");
    // StopAudition schedules the existing choke at the device's lead time;
    // leave room for it and the fade while recording continues on silence.
    let _trailing = wait_progress(sounding.0 + 0.5, sounding.1 + 0.5, false);

    let stop_id = worker.try_record(None).expect("take close queued");
    assert!(stop_id > capture_id);
    worker.request_stop();
    let RecordingReply::Finished {
        capture_id: received,
        status,
    } = reply(&worker, stop_id, &mut stopped)
    else {
        panic!("explicit close must return the joined take");
    };
    assert_eq!(received, capture_id);
    assert_eq!(status.path, path);
    assert_eq!(status.error, None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !stopped {
        match worker.try_recv_control() {
            Ok(StudioControlEvent::Stopped(stop)) => {
                assert!(stop.acknowledged);
                stopped = true;
            }
            Ok(StudioControlEvent::Recording(outcome)) => panic!("duplicate reply: {outcome:?}"),
            Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
            Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "audio Stop was not acknowledged");
        std::thread::sleep(Duration::from_millis(2));
    }
    worker.shutdown();
    let callback_delta = rustel_audio::tripwire::Violations::capture().since(callback_before);
    assert!(
        callback_delta.clean(),
        "callback allocation/free: {callback_delta:?}"
    );

    let signal = status
        .final_signal
        .expect("writer joined with its raw summary");
    assert_eq!(signal.sample_count, status.frames.checked_mul(2).unwrap());
    assert_eq!(signal.nonfinite_count, 0);
    assert!(signal.finite_peak.is_finite() && signal.finite_peak > 0.01);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, status.bytes);
    assert_eq!(status.bytes, 44 + status.frames.checked_mul(6).unwrap());
    assert!(bytes.len() >= 44);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as u64 + 8,
        status.bytes
    );
    assert_eq!(
        u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as u64,
        status.frames * 6
    );
    assert_eq!(u16::from_le_bytes(bytes[20..22].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 24);
    let decoded = rustel_audio::decode_wav(&bytes).expect("joined PCM24 WAV");
    assert_eq!(decoded.sample_rate(), status.sample_rate);
    assert_eq!(decoded.channels(), 2);
    assert_eq!(decoded.frames() as u64, status.frames);
    const MARGIN: usize = 1024;
    assert!(decoded.frames() >= MARGIN * 3);
    let mut audible_frames = [0usize; 2];
    let mut decoded_peak = 0.0f32;
    for frame in 0..decoded.frames() {
        let (left, right) = decoded.stereo_at(frame as f64).expect("complete frame");
        for (channel, sample) in [left, right].into_iter().enumerate() {
            assert!(sample.is_finite());
            decoded_peak = decoded_peak.max(sample.abs());
            if frame < MARGIN || frame >= decoded.frames() - MARGIN {
                assert_eq!(sample, 0.0, "non-silent margin at frame {frame}");
            } else if sample.abs() > 1e-4 {
                audible_frames[channel] += 1;
            }
        }
    }
    assert!(audible_frames.into_iter().all(|count| count >= MARGIN));
    assert!(decoded_peak > 0.01);
    // The raw summary precedes PCM24 quantization; its peak is not bit-exact
    // with the decoded peak. Neither summary nor snapshots certify no loss.
}

/// A playing score, then an unknown sound forced past the check, on the
/// headless output. The set keeps sounding: the last audible score comes
/// back, and the producer never latches into a terminal error.
#[test]
fn a_forced_unknown_sound_never_stops_the_set() {
    let _engine = one_engine();
    let config = StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    };
    let mut engine = StudioEngine::new(config).expect("engine");
    engine
        .evaluate_and_start("setCps(2); note('c4').fast(8)", Language::Strudel)
        .expect("a playing score");
    let mut accepted_before = 0usize;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(700) {
        if let Ok(StudioTick::Running { accepted_audio, .. }) = engine.tick(accepted_update) {
            accepted_before += accepted_audio;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(accepted_before > 0, "the first score never sounded");

    // The check is the studio's; the engine sees the score the reader
    // forced through. Its JavaScript is fine; every sound is unknown.
    engine
        .evaluate("setCps(2); s(\"sdb\").seg(8)", Language::Strudel)
        .expect("an unknown sound is not a JavaScript error");
    let mut accepted_after = 0usize;
    let mut errors = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(2_500) {
        match engine.tick(|update| {
            if let StudioUpdate::Diagnostic(diagnostic) = &update
                && diagnostic.level == StudioDiagnosticLevel::Error
            {
                errors.push(diagnostic.message.clone());
            }
            Ok(())
        }) {
            Ok(StudioTick::Running { accepted_audio, .. }) => accepted_after += accepted_audio,
            Ok(other) => panic!("the set stopped: {other:?}"),
            Err(error) => panic!("the tick failed: {error}"),
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(
        !errors
            .iter()
            .any(|message| message.contains("change it and update again")),
        "the producer latched: {errors:?}"
    );
    assert!(
        accepted_after > 0,
        "the set went silent after the refused score: {errors:?}"
    );
    assert!(engine.is_playing(), "still playing");
    let _ = engine.stop(Duration::from_millis(200));
}

/// The reserved audition slot carries the preview alone. With a score
/// playing and nothing previewed, the master analysis has signal, and the
/// audition slot is armed and silent.
#[test]
fn the_audition_slot_carries_none_of_the_score() {
    let _engine = one_engine();
    use rustel_studio::engine::AUDITION_UI_VISUAL_SLOT;
    let config = StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    };
    let mut engine = StudioEngine::new(config).expect("engine");
    engine
        .evaluate_and_start("setCps(2); note('c4').fast(8).gain(1)", Language::Strudel)
        .expect("a playing score");
    let mut master_peak = 0.0f32;
    let mut audition_peak = 0.0f32;
    let mut audition_frames = 0usize;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1_500) {
        engine
            .tick(|update| {
                if let StudioUpdate::Audio { analysis, .. } = &update {
                    master_peak = analysis
                        .master
                        .scope
                        .iter()
                        .fold(master_peak, |peak, sample| peak.max(sample.abs()));
                    for (slot, frame) in &analysis.visuals {
                        if *slot == AUDITION_UI_VISUAL_SLOT {
                            audition_frames += 1;
                            audition_peak = frame
                                .scope
                                .iter()
                                .fold(audition_peak, |peak, sample| peak.max(sample.abs()));
                        }
                    }
                }
                Ok(())
            })
            .expect("tick");
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(
        master_peak > 0.01,
        "the score is audible on the master: {master_peak}"
    );
    assert!(
        audition_frames > 0,
        "the audition slot is armed and reported"
    );
    assert_eq!(
        audition_peak, 0.0,
        "nothing of the score reaches the audition slot"
    );

    // Stopping a preview that is not sounding is harmless, and the set
    // plays on.
    engine.stop_audition();
    let mut accepted = 0usize;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(400) {
        if let Ok(StudioTick::Running { accepted_audio, .. }) = engine.tick(accepted_update) {
            accepted += accepted_audio;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(accepted > 0, "still playing after a stop-preview");
    let _ = engine.stop(Duration::from_millis(200));
}

/// Beyond the audio's half-second horizon, the engine reads the score ahead
/// every interval. It ships the onsets to the painters as a preview batch,
/// flagged and with its own onset id space, under the sounding generation,
/// so the roll's future half is not blank.
#[test]
fn the_painters_are_told_what_is_coming_beyond_the_audio_horizon() {
    let _engine = one_engine();
    use rustel_runtime::PREVIEW_ONSET_ID_FLAG;
    let config = StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    };
    let mut engine = StudioEngine::new(config).expect("engine");
    engine
        .evaluate_and_start("$: note(\"c4*8\")._pianoroll()", Language::Strudel)
        .expect("a playing score");
    // (preview_from_cycle, device_time, generation, traces)
    let mut previews = Vec::new();
    let mut audible = None;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1_500) {
        match engine.tick(|update| {
            if let StudioUpdate::Traces(request) = &update
                && let Some(from) = request.preview_from_cycle
            {
                previews.push((
                    from,
                    request.device_time,
                    request.generation,
                    request.traces.clone(),
                ));
            }
            Ok(())
        }) {
            Ok(StudioTick::Running {
                audible_generation, ..
            }) => audible = Some(audible_generation),
            Ok(other) => panic!("the set stopped: {other:?}"),
            Err(error) => panic!("the tick failed: {error}"),
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let audible = audible.expect("the set ran");
    assert!(!previews.is_empty(), "no preview batch in 1.5 s");
    let mut lead = 0.0f64;
    let mut traced = 0usize;
    for (from, device_time, generation, traces) in &previews {
        assert_eq!(
            *generation, audible,
            "a preview is under the sounding generation"
        );
        for trace in traces {
            traced += 1;
            assert!(
                trace.whole_begin.to_f64() >= *from,
                "an onset at {} sits before the audio's end {from}",
                trace.whole_begin.to_f64()
            );
            assert_ne!(
                trace.onset_id & PREVIEW_ONSET_ID_FLAG,
                0,
                "preview ids are flagged"
            );
            assert_eq!(trace.generation, audible);
            lead = lead.max(trace.target_time - device_time);
        }
    }
    assert!(traced > 0, "the previews carried no onsets");
    eprintln!(
        "preview lead {lead:.2} s over {traced} onsets in {} batches",
        previews.len()
    );
    assert!(
        lead > 1.5,
        "the furthest preview leads the clock by {lead:.2} s, not past the 0.5 s horizon"
    );

    // A new score: the next previews are its, never the old one's.
    let old = audible;
    engine
        .evaluate("$: note(\"e4*8\")._pianoroll()", Language::Strudel)
        .expect("the new score");
    let mut later = Vec::new();
    let mut audible = old;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1_200) {
        match engine.tick(|update| {
            if let StudioUpdate::Traces(request) = &update
                && request.preview_from_cycle.is_some()
            {
                later.push(request.generation);
            }
            Ok(())
        }) {
            Ok(StudioTick::Running {
                audible_generation, ..
            }) => audible = audible_generation,
            Ok(other) => panic!("the set stopped: {other:?}"),
            Err(error) => panic!("the tick failed: {error}"),
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(audible > old, "the new score became audible");
    assert_eq!(
        later.last(),
        Some(&audible),
        "the last preview is the new score's"
    );
    let first_new = later.iter().position(|generation| *generation == audible);
    assert!(
        first_new.is_some_and(|at| later[at..].iter().all(|generation| *generation == audible)),
        "once the new score previews, the old one never does again: {later:?}"
    );
    let _ = engine.stop(Duration::from_millis(200));
}

#[test]
fn a_burst_of_slider_moves_makes_a_couple_of_flips_not_thirty() {
    let _engine = one_engine();
    let config = StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    };
    let mut engine = StudioEngine::new(config).expect("engine");
    engine
        .evaluate_and_start(
            "setCps(2); note(\"c4*8\").gain(slider(0.5, 0, 1, 0.01))",
            Language::Strudel,
        )
        .expect("a playing score");
    let mut slider_id = None;
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1_000) && slider_id.is_none() {
        engine
            .tick(|update| {
                if let StudioUpdate::Layout(envelope, _) = &update
                    && let Some(slider) = envelope.ui_layout.sliders.first()
                {
                    slider_id = Some(slider.id.clone());
                }
                Ok(())
            })
            .expect("tick");
        std::thread::sleep(Duration::from_millis(3));
    }
    let id = slider_id.expect("the layout names its slider");
    let generation_before = engine.generation();
    // Thirty moves in well under the interval, as a key repeat delivers.
    // Coalescing is time-based, so back-to-back calls are the strict form
    // of the burst: pacing them with a sleep would let a loaded machine
    // cross the requery interval and fail without any code change.
    for step in 0..30 {
        engine
            .set_slider(&id, 0.5 + f64::from(step) * 0.01)
            .expect("slider");
    }
    let during = engine.generation() - generation_before;
    assert!(during <= 2, "flips during the burst: {during}");
    // The interval passes: the last value gets its flip, and no more.
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(400) {
        engine.tick(accepted_update).expect("tick");
        std::thread::sleep(Duration::from_millis(3));
    }
    let total = engine.generation() - generation_before;
    assert!((1..=3).contains(&total), "flips in all: {total}");
    let _ = engine.stop(Duration::from_millis(200));
}

#[test]
fn a_direct_slider_after_pitch_transforms_updates_sustained_audio_before_the_next_onset() {
    let _engine = one_engine();
    let score =
        "note('c3').s('sine').gain(slider(0, 0, 1, .01)).scale('C:major').transpose(12).slow(16)";
    let mut inspection = rustel_runtime::Session::new().expect("inspection session");
    inspection.evaluate(score).expect("inspect score");
    let events = inspection
        .schedule_audio_through(0.0, 0.1, 48_000)
        .expect("inspect audio events");
    assert!(!events.is_empty());
    assert_ne!(
        events[0].controls.live_controls[0], 0,
        "runtime voice conversion must retain the gain binding"
    );
    let mut engine = StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    })
    .expect("engine");
    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("sustained score");
    let master = engine.master_bus();
    let mut slider_id = None;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) && slider_id.is_none() {
        engine
            .tick(|update| {
                if let StudioUpdate::Layout(layout, _) = update {
                    slider_id = layout
                        .ui_layout
                        .sliders
                        .first()
                        .map(|slider| slider.id.clone());
                }
                Ok(())
            })
            .expect("initial tick");
        std::thread::sleep(Duration::from_millis(3));
    }
    let id = slider_id.expect("slider id");
    // Studio arms a future launch boundary. Wait until the silent note is
    // actually active before asking a sustained-voice update to affect it.
    let started = Instant::now();
    while engine
        .snapshot()
        .pressure
        .as_ref()
        .is_none_or(|pressure| pressure.device.realtime_pressure.active_voices == 0)
    {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the initial note did not launch"
        );
        engine.tick(accepted_update).expect("launch tick");
        std::thread::sleep(Duration::from_millis(3));
    }
    let observe = |engine: &mut StudioEngine, duration| {
        let mut peak = 0.0_f32;
        let started = Instant::now();
        while started.elapsed() < duration {
            engine.tick(accepted_update).expect("tick");
            peak = peak.max(master.take_levels().peak);
            std::thread::sleep(Duration::from_millis(3));
        }
        peak
    };
    assert_eq!(observe(&mut engine, Duration::from_millis(150)), 0.0);
    engine
        .set_slider_smoothed(&id, 0.75)
        .expect("smoothed move");
    let audible_peak = observe(&mut engine, Duration::from_millis(250));
    assert!(
        audible_peak > 0.05,
        "the already-sounding note must become audible: peak {audible_peak}"
    );
    let pressure = engine.snapshot().pressure.expect("device pressure");
    assert_eq!(
        pressure.device.realtime_pressure.peak_active_voices, 1,
        "moving gain must not retrigger the long note"
    );
    engine.set_slider(&id, 0.0).expect("exact move");
    observe(&mut engine, Duration::from_millis(100));
    assert!(observe(&mut engine, Duration::from_millis(80)) < 0.000001);
    engine.stop(Duration::from_millis(200)).expect("stop");
}

/// The fixture plugin in a new folder, as the only plugin folder of the
/// process: no test here reads the plugins of the machine. A new folder is
/// a new bundle for the host, so each call gives a plugin not yet loaded.
#[cfg(feature = "vst")]
fn fixture_plugins() -> tempfile::TempDir {
    let folder = tempfile::tempdir().expect("tempdir created");
    rustel_vst3_fixture::install(folder.path());
    rustel_runtime::vst::pin_standard_folders(vec![folder.path().to_path_buf()]);
    folder
}

/// A live note goes through its plugin. The plugin is the fixture gain, and
/// the notes never stop: a silent set at gain 0 is the plugin at work. The
/// first notes play dry while the plugin loads on its own thread. The
/// output runs the plugin on 2 plugin workers. A slider that is the value
/// of a plugin key moves the parameter value at once, also in a note that
/// sounds, with and without plugin workers. A slider in an expression moves
/// it at the next note. A copy with no number in its output for 1 s plays
/// silence with one line, and the next evaluation gives the stage a new
/// copy. A start in the wait mode holds for the new copy.
#[cfg(feature = "vst")]
#[test]
fn a_live_note_plays_through_its_plugin() {
    use rustel_studio::settings::LoadMode;
    let _engine = one_engine();
    let plugins = fixture_plugins();
    rustel_audio::set_plugin_pool_for_test(Some(2));
    let mut engine = silent_engine();
    let score = |gain: u8| {
        format!("note('c3').s('sine').vst('rustel fixture', {{ gain: {gain} }}).fast(8)")
    };
    engine
        .evaluate_and_start(&score(1), Language::Strudel)
        .expect("score with a plugin");
    let master = engine.master_bus();
    let until = |engine: &mut StudioEngine, what: &str, reached: fn(f32) -> bool| {
        let started = Instant::now();
        loop {
            let mut peak = 0.0_f32;
            tick_for(engine, Duration::from_millis(300), &mut || {
                peak = peak.max(master.take_levels().peak);
            });
            if reached(peak) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        }
    };
    until(&mut engine, "the set did not sound", |peak| peak > 0.05);
    engine
        .evaluate(&score(0), Language::Strudel)
        .expect("gain 0");
    until(&mut engine, "the notes did not reach the plugin", |peak| {
        peak == 0.0
    });
    // The copy runs on any thread, so the output started its workers.
    let report = engine.device_report().expect("the output");
    assert_eq!(report.plugin_workers, 2);
    engine
        .evaluate(&score(1), Language::Strudel)
        .expect("gain 1");
    until(
        &mut engine,
        "the plugin did not take the new gain",
        |peak| peak > 0.05,
    );

    // A latency change in play restarts the copy, and the set plays on. The
    // fixture delays its output by its delay value, and gives that delay as
    // its latency: a delay of 0.25 is 1024 frames. The score names no
    // preset, so the one key of the fixture has the latency of the last read
    // of its copy. No restart builds a copy.
    let host = rustel_runtime::vst::host();
    let fixture = || {
        let mut rows = host.plugins().into_iter();
        let row = rows.find(|plugin| plugin.bundle.starts_with(plugins.path()));
        row.expect("the fixture")
    };
    let running = fixture().running;
    let delayed = |delay: &str, notes: &str| {
        format!("note('c3').s('sine').vst('rustel fixture', {{ gain: 1, delay: {delay} }}).{notes}")
    };
    let latency_reads = |engine: &mut StudioEngine, latency: u32| {
        // The levels before the read are not the sound after it.
        tick_with(engine, Duration::from_secs(20), &mut |_| {}, &mut |_| {
            master.take_levels();
            fixture().latency == Some(latency)
        });
        assert_eq!(fixture().latency, Some(latency), "no restart read it");
    };
    engine
        .evaluate(&delayed("0.25", "fast(8)"), Language::Strudel)
        .expect("a delay of 0.25");
    latency_reads(&mut engine, 1024);
    until(&mut engine, "the dense set did not sound again", |peak| {
        peak > 0.05
    });
    assert_eq!(fixture().running, running, "a restart built a copy");
    // The sends of the notes wait in send lines, which the memory report
    // counts: 4 lines of 2048 samples for each of 16 orbits, and 4 level
    // lines.
    let send_lines = engine
        .snapshot()
        .audio_memory
        .map(|memory| memory.send_lines);
    assert_eq!(send_lines, Some((16 * 4 + 4) * 2048 * 4));
    // The long notes below take 2 cycles each. The next service of the copy
    // comes 1 s after its last read, and an edit lands late in a pair of
    // cycles, so its first note comes soon and asks for its service at once.
    let edit_late = |engine: &mut StudioEngine, score: &str| {
        tick_for(engine, Duration::from_secs(1), &mut || {});
        while !(1.4..1.7).contains(&engine.snapshot().cycle.rem_euclid(2.0)) {
            tick_for(engine, Duration::from_millis(3), &mut || {});
        }
        engine
            .evaluate(score, Language::Strudel)
            .expect("an edit late in a note");
    };
    // The note sounds for its whole length, so the output finds no quiet
    // moment to take the copy back. It takes the copy by force 2 s after its
    // first ask. The copy is in its slot again within 0.5 s of its read,
    // before the next note.
    let asked = engine.device_report().expect("the output").plugin_restarts;
    edit_late(&mut engine, &delayed("0.5", "slow(2)"));
    tick_with(
        &mut engine,
        Duration::from_secs(20),
        &mut |_| {},
        &mut |engine| engine.device_report().expect("the output").plugin_restarts > asked,
    );
    let first_ask = Instant::now();
    let next_note = (engine.snapshot().cycle / 2.0).round() * 2.0 + 2.0;
    latency_reads(&mut engine, 2048);
    let late = first_ask.elapsed();
    assert!(late >= Duration::from_millis(1900), "a release at {late:?}");
    // A mark with no copy ends 500 ms after the release, and the note then
    // plays dry. So the sound alone does not prove the copy: the output also
    // holds no restart pair, as a copy that is out again ends its pair.
    let read = Instant::now();
    let mut peak = 0.0_f32;
    let shipped =
        |engine: &StudioEngine| !engine.device_report().expect("the output").restarts_waiting;
    tick_with(
        &mut engine,
        Duration::from_millis(500),
        &mut |_| {},
        &mut |engine| {
            peak = peak.max(master.take_levels().peak);
            peak > 0.05 && shipped(engine)
        },
    );
    let back = read.elapsed();
    assert!(
        shipped(&engine),
        "the copy is not in its slot again: {back:?}"
    );
    assert!(peak > 0.05, "the long note did not sound again: {back:?}");
    assert!(
        engine.snapshot().cycle < next_note,
        "the next note came first"
    );
    // A note asks for a restart, and a Stop parks the output before the next
    // turn, so the output holds no restart pair. The last turn comes 0.1
    // cycle before the note, with the note in the output. The turns of the
    // parked output give the copy back, and its park restarts it. The copy
    // is in its slot with its new latency before the next start, and the
    // start plays through it.
    edit_late(&mut engine, &delayed("0.75", "slow(2)"));
    while engine.snapshot().cycle.rem_euclid(2.0) < 1.9 {
        tick_for(&mut engine, Duration::from_millis(3), &mut || {});
    }
    let last_turn = Instant::now();
    while !rustel_runtime::vst::restarts_pending() {
        assert!(
            last_turn.elapsed() < Duration::from_secs(2),
            "no restart asked"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    engine.stop(Duration::from_millis(200)).expect("stop");
    assert!(!engine.is_playing());
    let report = engine.device_report().expect("the parked output");
    assert!(!report.restarts_waiting, "a turn took the restart");
    let stopped = Instant::now();
    while stopped.elapsed() < Duration::from_millis(500) {
        engine.idle_turn(accepted_update);
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(
        fixture().latency,
        Some(3072),
        "the stopped copy did not restart"
    );
    assert!(!rustel_runtime::vst::restarts_pending());
    let report = engine.device_report().expect("the parked output");
    assert!(!report.restarts_waiting, "the copy is not in its slot");
    engine
        .evaluate_and_start(&delayed("0.75", "slow(2)"), Language::Strudel)
        .expect("a start");
    until(&mut engine, "the start did not sound", |peak| peak > 0.05);
    let after = engine.device_report().expect("the output");
    assert_eq!(
        after.plugin_restarts, report.plugin_restarts,
        "a restart in play"
    );
    assert_eq!(fixture().running, running, "a restart built a copy");
    // A note asks for a restart, and a Stop plays out its tail. The long
    // note sounds on in the tail, so the output takes the copy by force in
    // the tail, before it parks.
    edit_late(&mut engine, &delayed("1", "slow(2)"));
    tick_with(
        &mut engine,
        Duration::from_secs(20),
        &mut |_| {},
        &mut |engine| {
            engine.device_report().expect("the output").plugin_restarts > after.plugin_restarts
        },
    );
    engine.request_stop();
    let tail = |engine: &mut StudioEngine| match engine.tick(accepted_update) {
        Ok(tick) => matches!(tick, StudioTick::Stopping),
        Err(error) => panic!("the tick failed: {error}"),
    };
    while fixture().latency != Some(4096) {
        assert!(tail(&mut engine), "the tail ended before the restart");
        std::thread::sleep(Duration::from_millis(3));
    }
    while tail(&mut engine) {
        std::thread::sleep(Duration::from_millis(3));
    }
    engine
        .evaluate_and_start(&delayed("1", "fast(8)"), Language::Strudel)
        .expect("a start");
    until(&mut engine, "the start did not sound", |peak| peak > 0.05);
    // The notes of the gain alone bring the delay back to 0, and the copy
    // restarts once more. So the parts after this one start from a copy
    // with no latency and no restart in flight.
    engine
        .evaluate(&score(1), Language::Strudel)
        .expect("gain 1");
    let settled = |engine: &StudioEngine| {
        let waiting = engine
            .device_report()
            .is_some_and(|report| report.restarts_waiting);
        fixture().latency == Some(0) && !rustel_runtime::vst::restarts_pending() && !waiting
    };
    tick_with(
        &mut engine,
        Duration::from_secs(20),
        &mut |_| {},
        &mut |engine| settled(engine),
    );
    assert!(settled(&engine), "the copy did not restart at latency 0");
    until(&mut engine, "the set did not sound", |peak| peak > 0.05);

    // The plugin is loaded, so the check of a score names a key that is no
    // parameter of the plugin. Studio refuses such an update.
    let wrong = "note('c3').s('sine').vst('rustel fixture', { gian: 1, gain: 0 }).fast(8)";
    let marks = rustel_runtime::lint::lint(wrong, Language::Strudel, None);
    let messages: Vec<&str> = marks.iter().map(|mark| mark.message.as_str()).collect();
    assert_eq!(
        messages,
        ["Rustel Fixture has no parameter \"gian\" - did you mean \"gain\"?"]
    );
    assert!(rustel_runtime::lint::rejection(wrong, Language::Strudel, None).is_some());

    // A preset name no file of the plugin has is a value error the same
    // way: Studio refuses the update and marks the name in the score. The
    // name reads as the engine reads it, upper case aside.
    let presets = tempfile::tempdir().unwrap();
    let of_fixture = presets.path().join(rustel_vst3_fixture::NAME);
    std::fs::create_dir_all(&of_fixture).unwrap();
    std::fs::write(
        of_fixture.join("Dark Bass.vstpreset"),
        rustel_vst3_fixture::preset(0.5, 0.0),
    )
    .unwrap();
    host.set_preset_folder(presets.path().to_path_buf());
    // The first ask arms the read of the folders on the plugin thread; the
    // next one sees its end.
    host.presets(rustel_vst3_fixture::NAME);
    host.wait_idle();
    assert_eq!(
        host.presets(rustel_vst3_fixture::NAME),
        Some(vec!["Dark Bass".to_owned()])
    );
    let wrong_preset = "note('c3').s('sine').vst('rustel fixture', { preset: 'Dark Bss' }).fast(8)";
    let marks = rustel_runtime::lint::lint(wrong_preset, Language::Strudel, None);
    let messages: Vec<&str> = marks.iter().map(|mark| mark.message.as_str()).collect();
    assert_eq!(
        messages,
        ["Rustel Fixture has no preset \"Dark Bss\" - did you mean \"Dark Bass\"?"]
    );
    assert_eq!(
        &wrong_preset[marks[0].from..marks[0].to],
        "Dark Bss",
        "the mark sits on the name, between its quotes"
    );
    assert!(rustel_runtime::lint::rejection(wrong_preset, Language::Strudel, None).is_some());
    let right_preset =
        "note('c3').s('sine').vst('rustel fixture', { preset: 'dark bass' }).fast(8)";
    assert!(rustel_runtime::lint::lint(right_preset, Language::Strudel, None).is_empty());
    assert!(rustel_runtime::lint::rejection(right_preset, Language::Strudel, None).is_none());

    // The engine refuses no edit for a plugin problem, and gives each
    // problem as one warning. `reached` ends the wait.
    let warnings = |engine: &mut StudioEngine, what: &str, reached: fn(f32) -> bool| {
        let mut warnings = Vec::new();
        let started = Instant::now();
        loop {
            let mut peak = 0.0_f32;
            let mut note = |update: &StudioUpdate| {
                if let StudioUpdate::Diagnostic(diagnostic) = update
                    && diagnostic.kind == rustel_runtime::PLUGIN_DIAGNOSTIC
                {
                    assert_eq!(diagnostic.level, StudioDiagnosticLevel::Warning);
                    // A machine can stop a plugin worker inside its job - a
                    // cold start of the runner most of all - and the line
                    // says so: it is a word about the machine, and the
                    // audio waited. The lines this test judges are the
                    // ones the plugin itself refused.
                    if diagnostic.message != "a plugin worker ran late, and the audio waited for it"
                    {
                        warnings.push(diagnostic.message.clone());
                    }
                }
            };
            tick_with(engine, Duration::from_millis(300), &mut note, &mut |_| {
                peak = peak.max(master.take_levels().peak);
                false
            });
            if reached(peak) {
                return warnings;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        }
    };
    // The note drops the value of the wrong key alone. The plugin stays, so
    // the set is silent at gain 0.
    engine
        .evaluate(wrong, Language::Strudel)
        .expect("a wrong key");
    assert_eq!(
        warnings(&mut engine, "the note lost its plugin", |peak| peak == 0.0),
        ["vst value skipped: Rustel Fixture has no parameter with the name 'gian'"]
    );
    // A muted lane plays no note, and the evaluation gives the line of its
    // wrong preset.
    let muted = "$: note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)\n\
                 _$: note('c3').s('sine').vst('rustel fixture', { preset: 'no such preset' })";
    engine
        .evaluate(muted, Language::Strudel)
        .expect("a wrong preset");
    assert_eq!(
        warnings(&mut engine, "the muted lane sounds", |peak| peak == 0.0),
        ["vst skipped: Rustel Fixture has no preset with the name 'no such preset'"]
    );
    // A refused edit gives no line for its plugin call. Its frequency is
    // above the limit of the output, so the score before plays on.
    let refused = "note('c3').s('sine').freq(90000).vst('rustel fixture', { gane: 1 }).fast(8)";
    engine
        .evaluate(refused, Language::Strudel)
        .expect_err("a frequency above the limit");
    let said = warnings(&mut engine, "the refused edit sounds", |peak| peak == 0.0);
    assert!(said.iter().all(|line| !line.contains("gane")), "{said:?}");
    // A wrong plugin name: the notes play with no plugin.
    let missing = "note('c3').s('sine').vst('no such plugin').fast(8)";
    engine
        .evaluate(missing, Language::Strudel)
        .expect("a wrong plugin name");
    let mut said = warnings(&mut engine, "the edit did not land", |peak| peak > 0.05);
    said.extend(warnings(&mut engine, "the set went silent", |peak| {
        peak > 0.05
    }));
    assert_eq!(
        said,
        ["vst skipped: no plugin has the name 'no such plugin'"]
    );

    // A copy with no number in its output for 1 s plays silence, with one
    // line, after the lines of its samples. The next evaluation gives the
    // stage a new copy, which takes over at the next note, and the faulted
    // copy ends. A new copy that faults gives its lines again.
    let broken = "note('c3').s('sine').vst('rustel fixture', { gain: 1, fault: 1 }).fast(8)";
    let fault_lines = [
        "vst Rustel Fixture: a sample of the output was not a number and played as silence",
        "vst Rustel Fixture: the plugin refused a block",
        "vst Rustel Fixture: no number in the output for 1 s, so the stage plays silence until \
         a new copy takes over",
    ];
    // The lines of a fault, after 1.5 s of silence or more.
    let faulted = |engine: &mut StudioEngine| {
        let mut said = warnings(engine, "the fault did not silence the set", |peak| {
            peak == 0.0
        });
        let silent = Instant::now();
        while silent.elapsed() < Duration::from_millis(1500)
            || !said.iter().any(|line| line == fault_lines[2])
        {
            said.extend(warnings(engine, "the faulted stage sounds", |peak| {
                peak == 0.0
            }));
            assert!(
                silent.elapsed() < Duration::from_secs(20),
                "no line of the fault: {said:?}"
            );
        }
        said
    };
    // The faulted copy ends after the new copy took over.
    let one_copy = |engine: &mut StudioEngine| {
        tick_with(engine, Duration::from_secs(20), &mut |_| {}, &mut |_| {
            master.take_levels();
            fixture().running == 1
        });
        assert_eq!(fixture().running, 1, "the faulted copy did not end");
    };
    engine.evaluate(broken, Language::Strudel).expect("a fault");
    assert_eq!(faulted(&mut engine), fault_lines);
    engine
        .evaluate(&score(1), Language::Strudel)
        .expect("no fault");
    until(&mut engine, "the new copy did not take over", |peak| {
        peak > 0.05
    });
    one_copy(&mut engine);
    engine
        .evaluate(broken, Language::Strudel)
        .expect("a fault again");
    assert_eq!(faulted(&mut engine), fault_lines);
    // A start in the wait mode, on the output a Stop keeps open, holds
    // while the new copy builds.
    engine.stop(Duration::from_millis(200)).expect("stop");
    master.set_load_mode(LoadMode::Wait);
    engine
        .evaluate_and_start(&score(1), Language::Strudel)
        .expect("a start");
    let cue = engine.snapshot().loading;
    assert!(
        cue.is_some_and(|cue| cue.waiting && cue.plugins == 1),
        "the start waits for the new copy"
    );
    until(&mut engine, "the start did not sound", |peak| peak > 0.05);
    one_copy(&mut engine);
    // A start in the async mode gives the faulted copy a new copy too.
    engine
        .evaluate(broken, Language::Strudel)
        .expect("a fault before a start");
    assert_eq!(faulted(&mut engine), fault_lines);
    engine.stop(Duration::from_millis(200)).expect("stop");
    master.set_load_mode(LoadMode::Async);
    engine
        .evaluate_and_start(&score(1), Language::Strudel)
        .expect("an async start");
    until(&mut engine, "the async start did not sound", |peak| {
        peak > 0.05
    });
    one_copy(&mut engine);
    engine.stop(Duration::from_millis(200)).expect("stop");

    // A render with direct logging off gives the dropped value the plugin
    // kind too. A session asks the plugin host through its sample library.
    let mut offline = rustel_runtime::Session::new().expect("render session");
    offline.set_direct_diagnostic_logging(false);
    let library = rustel_runtime::samples::SampleLibrary::empty();
    offline.set_sample_library_for_test(std::sync::Arc::new(library));
    offline.evaluate(wrong).expect("a wrong key");
    offline.render_pcm(0.5).expect("render");
    let diagnostics = offline.take_diagnostics().into_iter();
    let kinds: Vec<String> = diagnostics
        .filter(|diagnostic| diagnostic.message.contains("'gian'"))
        .map(|diagnostic| diagnostic.kind)
        .collect();
    assert_eq!(kinds, [rustel_runtime::PLUGIN_DIAGNOSTIC]);

    // A move of a slider on the gain of the plugin to 0 silences the note
    // that sounds within 300 ms, long before the next note: each note lasts
    // a cycle, 2 s. A slider in an expression keeps the note at its level
    // until the next note. A start in the wait mode plays its first note
    // through the plugin.
    drop(engine);
    for workers in [0, 2] {
        rustel_audio::set_plugin_pool_for_test(Some(workers));
        let mut engine = silent_engine();
        let master = engine.master_bus();
        master.set_load_mode(LoadMode::Wait);
        let peak_for = |engine: &mut StudioEngine, how_long: Duration| {
            let mut peak = 0.0_f32;
            tick_for(engine, how_long, &mut || {
                peak = peak.max(master.take_levels().peak);
            });
            peak
        };
        for (gain, at_once) in [("slider(1)", true), ("slider(1).mul(1)", false)] {
            let score = format!("note('c3').s('sine').vst('rustel fixture', {{ gain: {gain} }})");
            engine
                .evaluate_and_start(&score, Language::Strudel)
                .expect("a long note");
            // The layout names the slider, and the note sounds.
            let (mut slider, mut peak) = (None, 0.0_f32);
            let started = Instant::now();
            while slider.is_none() || peak <= 0.05 {
                let late = started.elapsed();
                assert!(
                    late < Duration::from_secs(20),
                    "the note did not sound: {gain}"
                );
                peak = 0.0;
                let mut layout = |update: &StudioUpdate| {
                    if let StudioUpdate::Layout(envelope, _) = update
                        && let Some(first) = envelope.ui_layout.sliders.first()
                    {
                        slider = Some(first.id.clone());
                    }
                };
                tick_with(
                    &mut engine,
                    Duration::from_millis(50),
                    &mut layout,
                    &mut |_| {
                        peak = peak.max(master.take_levels().peak);
                        false
                    },
                );
            }
            let report = engine.device_report().expect("the output");
            assert_eq!(report.plugin_workers, workers as u64);
            let slider = slider.expect("the slider");
            engine.set_slider(&slider, 0.0).expect("a move");
            let moved = Instant::now();
            if at_once {
                while peak_for(&mut engine, Duration::from_millis(50)) > 0.0 {
                    let late = moved.elapsed();
                    assert!(
                        late < Duration::from_millis(300),
                        "the note sounds {late:?} after the move: {workers} workers"
                    );
                }
                let peak = peak_for(&mut engine, Duration::from_millis(300));
                assert_eq!(peak, 0.0, "the note sounds again: {workers} workers");
            } else {
                // The note keeps its level until 0.1 cycle before the next
                // note.
                let next = engine.snapshot().cycle.floor() + 1.0;
                while engine.snapshot().cycle < next - 0.1 {
                    let peak = peak_for(&mut engine, Duration::from_millis(300));
                    assert!(peak > 0.05, "the note took the move: {workers} workers");
                }
                // The next note takes the value.
                while peak_for(&mut engine, Duration::from_millis(300)) > 0.0 {
                    let late = moved.elapsed();
                    assert!(
                        late < Duration::from_secs(5),
                        "the next note did not take the move: {workers} workers"
                    );
                }
            }
            engine.stop(Duration::from_millis(200)).expect("stop");
        }
    }

    // The Delay preset of the fixture delays its output by 480 frames, and
    // gives that latency. A start of its score puts cycle zero 480 frames
    // later, so its first notes have room for their lead, in the wait mode
    // and in the async mode. A Stop ends the lead: a start of a score with
    // no plugin puts cycle zero on the clock, the schedule lead and the
    // pre-roll, and a slider requery takes over at the clock and the margin.
    // The silent output moves its clock a block at a time, and its margin
    // is a whole number of chunks of 128 frames. So cycle zero after each
    // start sits on the grid of the blocks, with the schedule lead, the
    // pre-roll and the lead, and a takeover with no lead sits on the grid
    // of the chunks.
    std::fs::write(
        of_fixture.join("Delay.vstpreset"),
        rustel_vst3_fixture::preset_with_delay(1.0, 0.0, 0.1171875),
    )
    .unwrap();
    host.set_preset_folder(presets.path().to_path_buf());
    host.presets(rustel_vst3_fixture::NAME);
    host.wait_idle();
    let mut engine = silent_engine();
    let master = engine.master_bus();
    master.set_load_mode(LoadMode::Wait);
    let plain = "note('c3').s('sine').gain(slider(0.5, 0, 1)).fast(8)";
    let delayed = "note('c3').s('sine').vst('rustel fixture', { preset: 'Delay' }).fast(8)";
    // A start of `score`, and its turns until a note sounds. Gives the
    // first slider of its layout.
    let start = |engine: &mut StudioEngine, score: &str| {
        engine
            .evaluate_and_start(score, Language::Strudel)
            .expect("a start");
        master.take_levels();
        let (mut slider, mut peak, started) = (None, 0.0_f32, Instant::now());
        while peak <= 0.05 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "silent: {score}"
            );
            let mut layout = |update: &StudioUpdate| {
                if let StudioUpdate::Layout(envelope, _) = update
                    && let Some(first) = envelope.ui_layout.sliders.first()
                {
                    slider = Some(first.id.clone());
                }
            };
            tick_with(engine, Duration::from_millis(50), &mut layout, &mut |_| {
                peak = peak.max(master.take_levels().peak);
                false
            });
        }
        slider
    };
    start(&mut engine, plain);
    let output = engine.device_info().expect("the output");
    let rate = f64::from(output.audio.output().sample_rate_hz());
    let block = i64::from(output.audio.output().requested_buffer_frames());
    assert_ne!(480 % block, 0, "the lead is off the grid of the blocks");
    // The frame of cycle zero on the grid of the blocks.
    let phase = |engine: &mut StudioEngine| {
        let snapshot = engine.snapshot();
        let zero = snapshot.device_time - snapshot.cycle / snapshot.cps;
        ((zero * rate).round() as i64).rem_euclid(block)
    };
    let no_lead = phase(&mut engine);
    let lead = (no_lead + 480).rem_euclid(block);
    engine.stop(Duration::from_millis(200)).expect("stop");
    start(&mut engine, delayed);
    assert_eq!(phase(&mut engine), lead, "the Delay in the wait mode");
    engine.stop(Duration::from_millis(200)).expect("stop");
    let slider = start(&mut engine, plain).expect("the slider");
    assert_eq!(phase(&mut engine), no_lead, "a Stop ends the lead");
    engine.set_slider(&slider, 0.4).expect("a move");
    let takeover = engine
        .requery_takeover_cycle_for_test()
        .expect("the requery names its takeover");
    let snapshot = engine.snapshot();
    let at = snapshot.device_time + (takeover - snapshot.cycle) / snapshot.cps;
    let chunk = ((at * rate).round() as i64).rem_euclid(128);
    assert_eq!(chunk, 0, "the requery takes over with no lead");
    engine.stop(Duration::from_millis(200)).expect("stop");
    master.set_load_mode(LoadMode::Async);
    start(&mut engine, delayed);
    assert_eq!(phase(&mut engine), lead, "the Delay in the async mode");
    engine.stop(Duration::from_millis(200)).expect("stop");
    rustel_audio::set_plugin_pool_for_test(None);
}

/// In the wait mode a start holds its downbeat, and an edit keeps the last
/// score, until the plugin of the score is ready. The plugin is the fixture
/// at gain 0 and the last score is silent, so each note with no plugin is
/// heard. The load of the plugin takes 600 ms, as the load of a large plugin
/// does. The session reads the notes of an edit, so a chain from a helper
/// function waits too. A launch loads its plugin during its countdown in
/// each mode, also with the plugin name in a variable. In the wait mode it
/// takes the first line after the load. In the async mode the first notes
/// of a start and an edit play dry, and a launch plays on its line. A launch
/// whose text takes longer to read than its countdown takes a later line.
/// A Stop, a new output while stopped and a start again on one engine play
/// no note before the plugin, and build no copy. Each output runs the plugin
/// on 2 plugin workers. The drop of an engine ends each copy of its chains.
#[cfg(feature = "vst")]
#[test]
fn a_wait_start_and_a_wait_edit_play_no_note_before_their_plugin() {
    use rustel_studio::settings::LoadMode;
    /// How the score goes in play.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Play {
        Start,
        Edit,
        /// A launch on the next line of this many cycles.
        Launch(f64),
    }
    let _engine = one_engine();
    rustel_audio::set_plugin_pool_for_test(Some(2));
    // The plugin thread reads a variable of the process when it loads or
    // builds the fixture.
    let no_plugin_work = || {
        if let Some(host) = rustel_runtime::vst::started() {
            host.wait_idle();
        }
    };
    // The fixture loads in a few ms. A slow load shows the 2 modes.
    no_plugin_work();
    // SAFETY: one engine test runs at a time, and the plugin thread has no
    // work. So no other thread of this process reads a variable now.
    unsafe { std::env::set_var(rustel_vst3_fixture::SLOW_ENV, "600") };
    let score = "note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)";
    // The chain of this score comes from a helper function.
    let helper =
        "const fx = p => p.vst('rustel fixture', { gain: 0 }); fx(note('c3').s('sine')).fast(8)";
    // The plugin name of this score is in a variable.
    let variable =
        "const name = 'rustel fixture'; note('c3').s('sine').vst(name, { gain: 0 }).fast(8)";
    // The peak of the window, the cycle of the first onset, the countdown of
    // a launch after its arm, and if the engine held the score and then
    // played it.
    let heard = |mode: LoadMode, play: Play, score: &str| {
        let _plugins = fixture_plugins();
        let mut engine = silent_engine();
        let master = engine.master_bus();
        master.set_load_mode(mode);
        if play != Play::Start {
            engine
                .evaluate_and_start("silence", Language::Strudel)
                .expect("a start");
            tick_for(&mut engine, Duration::from_millis(300), &mut || {});
        }
        let mut countdown = None;
        let held = match play {
            Play::Start => {
                engine
                    .evaluate_and_start(score, Language::Strudel)
                    .expect("a start");
                let cue = engine.snapshot().loading;
                cue.is_some_and(|cue| cue.waiting && cue.plugins == 1)
            }
            Play::Edit => {
                engine
                    .evaluate(score, Language::Strudel)
                    .expect("an edit")
                    .held
            }
            // The countdown builds the copy.
            Play::Launch(unit) => {
                let armed = engine
                    .arm_launch(score, Language::Strudel, unit, false)
                    .expect("a launch");
                let snapshot = engine.snapshot();
                countdown = snapshot.launch;
                armed.is_some() && snapshot.loading.is_some_and(|cue| cue.plugins == 1)
            }
        };
        let (mut peak, mut first_onset) = (0.0_f32, None);
        let onset_at = std::cell::Cell::new(None);
        // The load of the plugin takes 600 ms, and the held start, edit or
        // launch lands after it: a slow machine needs more
        // than a fixed window for that, so the window ends at its
        // deadline, or 400 ms past the first onset. A note with no plugin
        // lands in that time or never.
        tick_with(
            &mut engine,
            Duration::from_secs(8),
            &mut |update| {
                let seen = first_onset.is_some();
                note_first_onset(&mut first_onset, update);
                if !seen && first_onset.is_some() {
                    onset_at.set(Some(Instant::now()));
                }
            },
            &mut |_| {
                peak = peak.max(master.take_levels().peak);
                onset_at
                    .get()
                    .is_some_and(|at| at.elapsed() >= Duration::from_millis(400))
            },
        );
        let landed =
            !held || play == Play::Start || matches!(engine.take_launch_outcome(), Some(Ok(_)));
        engine.stop(Duration::from_millis(200)).expect("stop");
        // The drop of the engine ends the chains of its session, and so each
        // copy of the bundle of the case.
        drop(engine);
        no_plugin_work();
        let plugins = rustel_runtime::vst::host().plugins();
        let copies: usize = plugins.iter().map(|plugin| plugin.running).sum();
        assert_eq!(copies, 0, "{mode:?}, {play:?}: a copy runs on");
        (peak, first_onset, countdown, held && landed)
    };
    let (peak, first_onset, _, held) = heard(LoadMode::Wait, Play::Start, score);
    assert!(held, "the start waits, and the header counts 1 plugin");
    assert_eq!(peak, 0.0, "a note of the start played with no plugin");
    assert_eq!(first_onset, Some(0.0), "the start began on cycle 0");
    // On one engine: a start, a Stop that parks the output with the copy,
    // and a new output while stopped, which closes the parked output and
    // sends the copy home. The next start waits for the copy, and builds
    // none. Each copy writes a line to a mark file at its end, so an end at
    // the close shows.
    {
        let marks = tempfile::tempdir().expect("mark folder");
        let ends = marks.path().join("ends");
        let lines = || {
            let marked = std::fs::read_to_string(&ends).unwrap_or_default();
            marked.lines().count()
        };
        // SAFETY: as above.
        unsafe { std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends) };
        let _plugins = fixture_plugins();
        let mut engine = silent_engine();
        let master = engine.master_bus();
        master.set_load_mode(LoadMode::Wait);
        let copies = || -> usize {
            let plugins = rustel_runtime::vst::host().plugins();
            plugins.iter().map(|plugin| plugin.running).sum()
        };
        engine
            .evaluate_and_start(score, Language::Strudel)
            .expect("a start");
        let started = Instant::now();
        while !rustel_runtime::vst::engine_holds_unkept(&[]) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the plugin did not take the lane"
            );
            tick_for(&mut engine, Duration::from_millis(50), &mut || {});
        }
        // The load of the plugin made a copy of each class and ended it,
        // each with its line.
        no_plugin_work();
        let (running, ended) = (copies(), lines());
        // A stop parks the output only when its callback confirms the stop
        // in time, so a slow machine needs the full stop time.
        let _ = engine.stop(engine.stop_timeout());
        engine.set_output_device("silent").expect("a new output");
        engine
            .evaluate_and_start(score, Language::Strudel)
            .expect("a start");
        let mut peak = 0.0_f32;
        master.take_levels();
        tick_for(&mut engine, Duration::from_millis(1_200), &mut || {
            peak = peak.max(master.take_levels().peak);
        });
        assert_eq!(peak, 0.0, "a note after a new output played with no plugin");
        assert_eq!(
            (copies(), lines()),
            (running, ended),
            "a new output built a copy"
        );
        engine.stop(Duration::from_millis(200)).expect("stop");
        drop(engine);
        no_plugin_work();
        assert_eq!(copies(), 0, "a copy runs on");
        // SAFETY: as above.
        unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };
    }
    for edit in [score, helper] {
        let (peak, _, _, held) = heard(LoadMode::Wait, Play::Edit, edit);
        assert!(held, "the edit waits for the load, then lands: {edit}");
        assert_eq!(
            peak, 0.0,
            "a note of the edit played with no plugin: {edit}"
        );
    }
    // The next beat comes before the load ends.
    for launch in [score, variable] {
        let (peak, _, _, held) = heard(LoadMode::Wait, Play::Launch(0.25), launch);
        assert!(held, "the launch lands after the load: {launch}");
        assert_eq!(
            peak, 0.0,
            "a note of the launch played with no plugin: {launch}"
        );
    }
    for play in [Play::Start, Play::Edit] {
        let (peak, _, _, held) = heard(LoadMode::Async, play, score);
        assert!(!held && peak > 0.05, "async, {play:?}: peak {peak}");
    }
    // The next cycle comes after the load. The async mode holds nothing, and
    // the launch plays on its line with its plugin.
    let (peak, first_onset, countdown, held) = heard(LoadMode::Async, Play::Launch(1.0), score);
    assert!(!held && peak == 0.0, "async launch: peak {peak}");
    assert_eq!(
        first_onset,
        countdown.map(|launch| launch.boundary_cycle),
        "the async launch keeps its line"
    );
    // The first evaluation of this text takes a second, as a text that fills
    // a table at its first run does. The arm reads the text past the fire
    // time of the next beat, so the launch aims at a later line, and lands on
    // a line with its plugin.
    let slow = format!(
        "if (!globalThis.filled) {{
  const until = Date.now() + 1000; while (Date.now() < until) {{}}
  globalThis.filled = true
}}
{score}"
    );
    let (peak, first_onset, countdown, _) = heard(LoadMode::Wait, Play::Launch(0.25), &slow);
    let countdown = countdown.expect("the countdown of the slow launch");
    assert!(countdown.seconds_left > 0.0, "{countdown:?}");
    let first_onset = first_onset.expect("the slow launch lands");
    assert!(
        first_onset >= countdown.boundary_cycle && first_onset % 0.25 == 0.0,
        "the slow launch lands on {first_onset}, not on a line after {countdown:?}"
    );
    assert_eq!(peak, 0.0, "a note of the slow launch played with no plugin");
    no_plugin_work();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::SLOW_ENV) };
    rustel_audio::set_plugin_pool_for_test(None);
}

/// While the score plays, the plugin of a lane an edit removed unloads once
/// the chain of the lane has ended, with no Stop.
#[cfg(feature = "vst")]
#[test]
fn a_removed_lane_unloads_its_plugin_while_the_score_plays() {
    use rustel_runtime::vst;
    use rustel_studio::engine::LiveMaterial;
    let _engine = one_engine();
    let _plugins = fixture_plugins();
    let mut engine = silent_engine_with(StudioConfig {
        unused_sample_idle: Duration::from_millis(1),
        ..StudioConfig::default()
    });
    let loaded = || {
        let plugins = vst::host().plugins();
        plugins
            .iter()
            .any(|plugin| plugin.status == vst::Status::Ready)
    };
    let with_plugin = "$: note('c3').s('sine').vst('rustel fixture')\n$: note('e3').s('sine')";
    let without = "$: note('e3').s('sine')";
    engine.set_live_material(&LiveMaterial {
        pinned: vec![with_plugin.into()],
        ..LiveMaterial::default()
    });
    engine
        .evaluate_and_start(with_plugin, Language::Strudel)
        .expect("a start");
    let started = Instant::now();
    while !vst::engine_holds_unkept(&[]) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take the lane"
        );
        tick_for(&mut engine, Duration::from_millis(50), &mut || {});
    }
    engine
        .evaluate(without, Language::Strudel)
        .expect("the edit");
    engine.set_live_material(&LiveMaterial {
        pinned: vec![without.into()],
        ..LiveMaterial::default()
    });
    let edited = Instant::now();
    while loaded() {
        assert!(
            edited.elapsed() < Duration::from_secs(20),
            "the plugin stayed loaded while the score played"
        );
        tick_for(&mut engine, Duration::from_millis(100), &mut || {});
        vst::host().wait_idle();
    }
    assert!(engine.device_report().is_some(), "the score still plays");
    let _ = engine.stop(engine.stop_timeout());
}

/// The idle sweep unloads a plugin no tab names and no chain of the score
/// has. A stop parks the output with the copy of the plugin, so the sweep
/// closes that output first. A tab with the plugin name keeps the plugin
/// loaded across the sweep, and the parked output keeps its copy. A name in
/// a variable of a tab keeps the plugin too. A string that is only a part
/// of the plugin name keeps nothing. Piano mode keeps the parked output,
/// its stream and its copy, through a Stop too. The chain of the score in
/// play keeps its plugin through a Stop, so the sweep after Piano mode
/// keeps the output. After a score with no plugin call in Piano mode, the
/// sweep after Piano mode closes the output and unloads the plugin. A muted
/// lane whose plugin comes from a helper of a setup text keeps its parked
/// copy through a sweep while the score plays. A lane a setup text builds
/// and a plugin name the score computes keep the plugin through a Stop.
/// The close of the tab of the stopped score in play ends its copy at once
/// and closes the parked output, with the sweep off too. The score of a
/// tab closed while it plays plays on, and its copy ends at the Stop. A
/// scene closed while stopped ends the copy of its own lane, after Piano
/// mode when it is open. A lane it shares with another open scene keeps its
/// copy for that scene. A scene closed in its 5 s at rest while the set
/// plays gives its copy back in play, and the Stop keeps the parked output.
/// When Piano mode opens in the tail of a Stop, the keyboard takes the
/// output, and the copy of a score whose tab closed while it played ends
/// there, with the sweep off too. A start in Piano mode adopts a parked
/// output that holds the copy of a scene closed in Piano mode. The output
/// gives the copy back as it plays, and the Stop after Piano mode parks the
/// output.
#[cfg(feature = "vst")]
#[test]
fn the_idle_sweep_unloads_a_plugin_no_tab_names() {
    use rustel_runtime::vst;
    use rustel_studio::engine::LiveMaterial;
    use rustel_studio::settings::LoadMode;
    let _engine = one_engine();
    let _plugins = fixture_plugins();
    let mut engine = silent_engine_with(StudioConfig {
        unused_sample_idle: Duration::from_millis(1),
        ..StudioConfig::default()
    });
    let loaded = || {
        let plugins = vst::host().plugins();
        plugins
            .iter()
            .any(|plugin| plugin.status == vst::Status::Ready)
    };
    // Plays `score` from its tab until the output holds a copy of the
    // fixture, stops, and runs the idle sweep of the stopped studio. Says
    // if the sweep left the fixture loaded, and if the output stayed
    // parked.
    let play_and_sweep = |engine: &mut StudioEngine, score: &str| {
        engine.set_live_material(&LiveMaterial {
            pinned: vec![score.into()],
            ..LiveMaterial::default()
        });
        engine
            .evaluate_and_start(score, Language::Strudel)
            .expect("a start");
        // With no name to keep, true while an output holds a copy.
        let started = Instant::now();
        while !vst::engine_holds_unkept(&[]) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the plugin did not take the lane"
            );
            tick_for(engine, Duration::from_millis(50), &mut || {});
        }
        // A stop parks the output only when its callback confirms the stop
        // in time, so a slow machine needs the full stop time.
        let _ = engine.stop(engine.stop_timeout());
        std::thread::sleep(Duration::from_millis(5));
        engine.idle_turn(accepted_update);
        // The plugin thread ends its load and the unload of the sweep.
        vst::host().wait_idle();
        (loaded(), engine.device_report().is_some())
    };
    let with_plugin = "note('c3').s('sine').vst('rustel fixture')";
    let no_plugin = "note('c3').s('sine')";
    assert_eq!(
        play_and_sweep(&mut engine, with_plugin),
        (true, true),
        "a tab names the plugin"
    );
    // The lane loses its plugin name, so its chain is in its grace.
    assert_eq!(
        play_and_sweep(&mut engine, no_plugin),
        (false, false),
        "no tab does"
    );
    // The notes of the variable use the chain of the lane again.
    let in_variable = "const fx = 'rustel fixture'\nnote('c3').s('sine').vst(fx)";
    assert_eq!(
        play_and_sweep(&mut engine, in_variable),
        (true, true),
        "a tab names the plugin in a variable"
    );
    // A string that is only a part of the plugin name keeps nothing: `e` is
    // a part of `Rustel Fixture`. The lane names the plugin before the
    // edit, so the edit puts its chain in its grace.
    assert_eq!(
        play_and_sweep(&mut engine, with_plugin),
        (true, true),
        "a tab names the plugin again"
    );
    assert_eq!(
        play_and_sweep(&mut engine, "note('e').s('sine')"),
        (false, false),
        "a part of the name"
    );

    // No tab names the plugin of the score, and Piano mode holds the
    // parked output through the sweep.
    engine.set_live_material(&LiveMaterial {
        pinned: vec![no_plugin.into()],
        ..LiveMaterial::default()
    });
    engine
        .evaluate_and_start(with_plugin, Language::Strudel)
        .expect("a start");
    // A built copy is not in the output yet: wait until the output holds it.
    let started = Instant::now();
    while !vst::engine_holds_unkept(&[]) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take the lane"
        );
        tick_for(&mut engine, Duration::from_millis(50), &mut || {});
    }
    let _ = engine.stop(engine.stop_timeout());
    assert!(
        engine.device_report().is_some(),
        "the stop parks the output"
    );
    engine.prepare_piano().expect("the keyboard output");
    let stream = engine.device_report().expect("the parked output").stream_id;
    // The pressure report lags the resume for a moment, so the sweep gets
    // many turns. Says the stream of the output after the sweep.
    let sweep = |engine: &mut StudioEngine| {
        let quiet = Instant::now();
        while quiet.elapsed() < Duration::from_millis(200) {
            engine.idle_turn(accepted_update);
            std::thread::sleep(Duration::from_millis(2));
        }
        vst::host().wait_idle();
        engine.device_report().map(|report| report.stream_id)
    };
    assert_eq!(
        sweep(&mut engine),
        Some(stream),
        "Piano mode keeps its stream"
    );
    assert!(loaded(), "the copy keeps its plugin");
    // A Stop in Piano mode stops the keys and the score, and Piano mode
    // stays open. The stop asks for a sweep. A score with no plugin call
    // puts the chain in its grace, so Piano mode alone keeps the output.
    // Then the score names the plugin again.
    for score in [no_plugin, with_plugin] {
        engine
            .evaluate_and_start(score, Language::Strudel)
            .expect("a start in Piano mode");
        tick_for(&mut engine, Duration::from_millis(200), &mut || {});
        engine.request_stop();
        let _ = engine.stop(engine.stop_timeout());
        assert_eq!(
            sweep(&mut engine),
            Some(stream),
            "a Stop in Piano mode keeps the stream: {score}"
        );
        assert!(
            loaded(),
            "the copy keeps its plugin after the Stop: {score}"
        );
    }
    // The chain of the score in play keeps its plugin.
    engine.close_piano_mode();
    assert_eq!(
        sweep(&mut engine),
        Some(stream),
        "the sweep after Piano mode keeps the output"
    );
    assert!(loaded(), "the sweep after Piano mode keeps the plugin");
    // Piano mode opens again on the parked output. A score with no plugin
    // call puts the chain in its grace. The sweep of its Stop runs in Piano
    // mode and keeps the output, so only the sweep after Piano mode closes
    // it.
    engine.prepare_piano().expect("the keyboard output");
    engine
        .evaluate_and_start(no_plugin, Language::Strudel)
        .expect("a start in Piano mode");
    tick_for(&mut engine, Duration::from_millis(200), &mut || {});
    engine.request_stop();
    let _ = engine.stop(engine.stop_timeout());
    assert_eq!(
        sweep(&mut engine),
        Some(stream),
        "a Stop in Piano mode keeps the stream: {no_plugin}"
    );
    engine.close_piano_mode();
    assert_eq!(
        sweep(&mut engine),
        None,
        "the sweep after Piano mode closes the output"
    );
    assert!(!loaded(), "the sweep after Piano mode unloads the plugin");

    // A setup text builds the pattern of a lane, and has a helper with a
    // plugin call. No tab has its text.
    let setup = "globalThis.fixture = note('c3').s('sine').vst('rustel fixture')\n\
                 globalThis.fx = pattern => pattern.vst('rustel fixture')";
    let shutdown = std::sync::atomic::AtomicBool::new(false);
    engine
        .evaluate_prebake_guarded(setup, &shutdown)
        .expect("a setup");
    // A muted lane takes its plugin from the helper, and the host keeps its
    // copy. A tab closes while the score plays, and the sweep keeps that
    // copy. A look in the turn of the sweep builds a new copy after an end,
    // so each copy writes a line to a mark file when it ends.
    let muted = "$: note('c3').s('sine').gain(0)\n_$: fx(note('e3').s('sine'))";
    let material = |tabs_closed| LiveMaterial {
        pinned: vec![muted.into()],
        tabs_closed,
        ..LiveMaterial::default()
    };
    let marks = tempfile::tempdir().unwrap();
    let ends = marks.path().join("ends");
    vst::host().wait_idle();
    // SAFETY: one engine test runs at a time, the studio is stopped, and the
    // plugin thread has no work. So no other thread of this process reads a
    // variable now.
    unsafe { std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends) };
    engine.set_live_material(&material(0));
    engine
        .evaluate_and_start(muted, Language::Strudel)
        .expect("a start");
    let copies = || -> usize {
        let plugins = vst::host().plugins();
        plugins.iter().map(|plugin| plugin.running).sum()
    };
    let started = Instant::now();
    while copies() != 1 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the muted lane got no copy"
        );
        tick_for(&mut engine, Duration::from_millis(50), &mut || {});
    }
    // The copy read the variable at its build. The load of the plugin made
    // a copy of each class and ended it, each with its line.
    vst::host().wait_idle();
    // SAFETY: the plugin thread has no work, the producer runs on this
    // thread, and the output and its plugin workers read no variable. So no
    // other thread of this process reads a variable now.
    unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };
    let lines = || std::fs::read_to_string(&ends).unwrap_or_default();
    let ended = lines();
    engine.set_live_material(&material(1));
    engine.tick(accepted_update).expect("a turn");
    vst::host().wait_idle();
    assert_eq!(lines(), ended, "the sweep ended the copy of the muted lane");
    assert_eq!(copies(), 1, "the copy of the muted lane");
    assert!(loaded(), "the muted lane keeps its plugin");
    let _ = engine.stop(engine.stop_timeout());
    assert_eq!(
        play_and_sweep(&mut engine, "fixture"),
        (true, true),
        "a lane a setup text builds"
    );
    // No string of the text is the whole plugin name.
    let computed = "const name = 'rustel ' + 'fixture'\n$: note('c3').s('sine').vst(name)";
    assert_eq!(
        play_and_sweep(&mut engine, computed),
        (true, true),
        "a plugin name the score computes"
    );

    // The tab of the stopped score in play, in document 0, closes with the
    // sweep off. Its copy ends at once, and the parked output closes.
    let closed = |documents: &[u64]| LiveMaterial {
        closed_documents: documents.to_vec(),
        ..LiveMaterial::default()
    };
    engine.set_sample_memory_policy(0, Duration::ZERO);
    engine.set_live_material(&closed(&[0]));
    vst::host().wait_idle();
    assert_eq!(copies(), 0, "the copy of the closed score");
    assert!(engine.device_report().is_none(), "the parked output");
    assert!(loaded(), "the sweep ran");
    engine.set_sample_memory_policy(0, Duration::from_millis(1));
    assert_eq!(sweep(&mut engine), None);
    assert!(!loaded(), "the sweep kept the plugin");
    // Each copy built from here writes a line to the mark file at its end.
    let end_marks = || lines().lines().count();
    // Plays `text` in `document` until the output holds `count` copies, then
    // waits for the plugin thread. In the async mode a note with no copy
    // plays dry at once, and the fixture at gain 0 makes a note through it
    // silent. So a silent window says that each lane plays through its copy.
    let master = engine.master_bus();
    master.set_load_mode(LoadMode::Async);
    let play_until = |engine: &mut StudioEngine, document: u64, text: &str, count: usize| {
        engine.mark_next_install_document(document);
        engine
            .evaluate_and_start(text, Language::Strudel)
            .expect("a score");
        let started = Instant::now();
        loop {
            let mut peak = 0.0_f32;
            tick_for(engine, Duration::from_millis(300), &mut || {
                peak = peak.max(master.take_levels().peak);
            });
            if peak == 0.0 && copies() == count {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the copies of {text}"
            );
        }
        vst::host().wait_idle();
    };
    vst::host().wait_idle();
    // SAFETY: as above.
    unsafe { std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends) };
    // The tab of the score in play closes while the score plays. The score
    // plays on, and the Stop ends its copy and closes the parked output.
    let lane = "$: note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)";
    engine.set_live_material(&LiveMaterial {
        pinned: vec![lane.into()],
        ..closed(&[0])
    });
    play_until(&mut engine, 6, lane, 1);
    let ended = end_marks();
    engine.set_live_material(&closed(&[0, 6]));
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        tick_for(&mut engine, Duration::from_millis(50), &mut || {});
        assert!(vst::engine_holds_unkept(&[]), "the closed score stopped");
    }
    assert_eq!((copies(), end_marks()), (1, ended), "the closed score");
    let _ = engine.stop(engine.stop_timeout());
    vst::host().wait_idle();
    assert_eq!((copies(), end_marks()), (0, ended + 1), "the Stop");
    assert!(engine.device_report().is_none(), "the parked output");
    assert_eq!(sweep(&mut engine), None);
    assert!(!loaded(), "the sweep kept the plugin");
    // Scene 8 has the lane of scene 7 and a second lane. The close of 8
    // while stopped ends the copy of its second lane. Piano mode keeps the
    // parked output with that copy, and the first idle turn after Piano
    // mode closes it. The shared lane keeps its copy for 7, whose tab names
    // the plugin. The close of 7 ends that copy.
    let shared = |documents: &[u64]| LiveMaterial {
        pinned: vec![lane.into()],
        ..closed(documents)
    };
    engine.set_live_material(&shared(&[0, 6]));
    play_until(&mut engine, 7, lane, 1);
    let both = format!("{lane}\n{}", lane.replace("c3", "e3"));
    play_until(&mut engine, 8, &both, 2);
    let ended = end_marks();
    let _ = engine.stop(engine.stop_timeout());
    engine.prepare_piano().expect("the keyboard output");
    engine.set_live_material(&shared(&[0, 6, 8]));
    vst::host().wait_idle();
    assert_eq!((copies(), end_marks()), (2, ended), "Piano mode");
    assert!(engine.device_report().is_some(), "Piano mode");
    engine.close_piano_mode();
    assert_eq!(sweep(&mut engine), None, "the parked output");
    assert_eq!((copies(), end_marks()), (1, ended + 1), "the close of 8");
    assert!(loaded(), "the sweep unloaded the plugin of 7");
    engine.set_live_material(&closed(&[0, 6, 8, 7]));
    vst::host().wait_idle();
    assert_eq!(copies(), 0, "the close of 7");
    // Scene 9 rests while scene 10 plays, and its tab closes in its 5 s of
    // play. The playing output gives its copy back, and the Stop keeps the
    // parked output.
    play_until(&mut engine, 9, lane, 1);
    let ended = end_marks();
    engine.mark_next_install_document(10);
    engine
        .evaluate("$: note('c5').s('sine').gain(0)", Language::Strudel)
        .expect("scene 10");
    engine.set_live_material(&shared(&[0, 6, 8, 7, 9]));
    let started = Instant::now();
    while copies() != 0 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the output kept the copy of 9"
        );
        tick_for(&mut engine, Duration::from_millis(50), &mut || {});
    }
    vst::host().wait_idle();
    assert_eq!(end_marks(), ended + 1, "the close of 9");
    let _ = engine.stop(engine.stop_timeout());
    assert!(engine.device_report().is_some(), "the parked output");
    // Scene 11 plays, and its tab closes while it plays, with the sweep
    // off. Piano mode opens while the tail of a Stop rings, so the keyboard
    // takes the output at the end of the tail. The chain of the closed
    // score ends there. The idle turns after Piano mode close the parked
    // output, and its copy ends with no second Stop.
    engine.set_sample_memory_policy(0, Duration::ZERO);
    play_until(&mut engine, 11, lane, 1);
    let ended = end_marks();
    engine.set_live_material(&closed(&[0, 6, 8, 7, 9, 11]));
    engine.request_stop();
    engine.prepare_piano().expect("the keyboard output");
    let started = Instant::now();
    loop {
        match engine.tick(accepted_update).expect("a turn") {
            StudioTick::Stopping => {}
            StudioTick::Idle => break,
            other => panic!("the keyboard did not take the output: {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the tail did not end"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(engine.device_report().is_some(), "the keyboard output");
    engine.close_piano_mode();
    let started = Instant::now();
    while engine.device_report().is_some() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the parked output stayed"
        );
        engine.idle_turn(accepted_update);
        std::thread::sleep(Duration::from_millis(2));
    }
    vst::host().wait_idle();
    assert_eq!(
        (copies(), end_marks()),
        (0, ended + 1),
        "the Stop in Piano mode"
    );
    // Scene 12 stops, and its tab closes in Piano mode, so the parked output
    // keeps its copy. A start in Piano mode adopts that output, and the
    // output gives the copy back as it plays. So the Stop after Piano mode
    // parks the output.
    play_until(&mut engine, 12, lane, 1);
    let ended = end_marks();
    let _ = engine.stop(engine.stop_timeout());
    engine.prepare_piano().expect("the keyboard output");
    engine.set_live_material(&closed(&[0, 6, 8, 7, 9, 11, 12]));
    vst::host().wait_idle();
    assert_eq!(
        (copies(), end_marks()),
        (1, ended),
        "the close in Piano mode"
    );
    let stream = engine.device_report().expect("the parked output").stream_id;
    play_until(&mut engine, 13, "$: note('c5').s('sine').gain(0)", 0);
    assert_eq!(end_marks(), ended + 1, "the start in Piano mode");
    engine.close_piano_mode();
    let _ = engine.stop(engine.stop_timeout());
    vst::host().wait_idle();
    assert_eq!(
        engine.device_report().map(|report| report.stream_id),
        Some(stream),
        "the Stop after the start"
    );
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };
}

/// An edit that leaves a plugin call as it is keeps the copy of the call: a
/// lane above, a mute of that lane, new notes on the plugin lane, a new
/// label, a mute of the plugin lane, and the score with no label. No note
/// plays with no plugin, and the edits build no new copy. A lane muted from
/// the start gets its copy during the mute, and a lane with its first note
/// 6 cycles ahead gets its copy before that note. The plugin is the fixture
/// at gain 0, so a note with no plugin makes sound. A lane that leaves the
/// score gives its copy back. In the wait mode an undo in 5 s of play takes
/// the copy before and builds nothing: the undo of a preset, of a run of
/// presets, through a new output, and of 2 effects back in another call
/// order. A new buffer size keeps each copy: the lanes play on with no dry
/// note, and 4 lanes of the fixture tone sound again in 0.5 s, in each mode.
/// Each open scene keeps its copies. A scene change and a return build
/// nothing and end nothing, in 5 s of play or after. So do a snippet
/// previewed under a scene, a lane 2 scenes share, a Stop with the sweep,
/// a start, a launch, and a take of 8 s while stopped with a start after it.
/// The close of both scenes while stopped ends their copies. When a text of
/// another scene takes the place of a start that waits for its copy, the
/// scene of the start keeps that copy through 8 s of play. The output runs
/// the plugin on 2 plugin workers.
#[cfg(feature = "vst")]
#[test]
fn a_plugin_lane_keeps_its_copy_through_edits_above_and_gives_it_back_at_its_end() {
    use rustel_runtime::vst;
    use rustel_studio::engine::LiveMaterial;
    use rustel_studio::settings::LoadMode;
    let _engine = one_engine();
    let _plugins = fixture_plugins();
    rustel_audio::set_plugin_pool_for_test(Some(2));
    let mut engine = silent_engine();
    let master = engine.master_bus();
    // No wait hides a new copy here: a note of a chain with no copy plays
    // dry at once.
    master.set_load_mode(LoadMode::Async);
    let lane = "$: note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)";
    engine
        .evaluate_and_start(lane, Language::Strudel)
        .expect("a start");
    let copies = || -> usize {
        let plugins = vst::host().plugins();
        plugins.iter().map(|plugin| plugin.running).sum()
    };
    let peak_of = |engine: &mut StudioEngine, window: u64| {
        let mut peak = 0.0_f32;
        tick_for(engine, Duration::from_millis(window), &mut || {
            peak = peak.max(master.take_levels().peak);
        });
        peak
    };
    // The first notes play dry while the plugin loads.
    let started = Instant::now();
    while peak_of(&mut engine, 300) > 0.0 || copies() != 1 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take the lane"
        );
    }
    let above = format!("$: note('c5').s('sine').gain(0)\n{lane}");
    let muted = format!("_$: note('c5').s('sine').gain(0)\n{lane}");
    // An edit of the plugin lane and a new lane above in one evaluation.
    let both = above.replace("fast(8)", "fast(4)");
    // A label, a mute mark on it, and the score with no label.
    let named = lane.replace("$:", "lead:");
    let off = lane.replace("$:", "_lead:");
    let bare = lane.replace("$: ", "");
    let labeled = format!("score: {bare}");
    let edits: [&str; 9] = [
        &above, &muted, lane, &both, &named, &off, &named, &bare, &labeled,
    ];
    for edit in edits {
        engine.evaluate(edit, Language::Strudel).expect("an edit");
        assert_eq!(peak_of(&mut engine, 800), 0.0, "a dry note after: {edit}");
        assert_eq!(copies(), 1, "{edit}");
    }
    // A lane muted from the start gets its copy during the mute. The end of
    // the mute builds nothing.
    let hidden =
        format!("{labeled}\n_$: note('e3').s('sine').vst('rustel fixture', {{ gain: 0 }}).fast(8)");
    engine
        .evaluate(&hidden, Language::Strudel)
        .expect("a muted lane");
    let started = Instant::now();
    while copies() != 2 {
        assert_eq!(peak_of(&mut engine, 300), 0.0, "a dry muted note");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the muted lane got no copy"
        );
    }
    let open = hidden.replace("_$:", "$:");
    engine
        .evaluate(&open, Language::Strudel)
        .expect("the end of the mute");
    assert_eq!(peak_of(&mut engine, 800), 0.0, "a dry note after the mute");
    assert_eq!(copies(), 2, "the end of the mute built a copy");
    // A new buffer size closes the output while the lanes play. Each copy
    // comes home, and the first window of the new output waits for it.
    engine
        .set_output_buffer_frames(Some(256))
        .expect("a new buffer size");
    for _ in 0..3 {
        assert_eq!(
            peak_of(&mut engine, 300),
            0.0,
            "a dry note after a new buffer size"
        );
    }
    assert_eq!(copies(), 2, "a new buffer size built a copy");
    // A lane with its first note 6 cycles ahead gets its copy 4 cycles or
    // more before that note, and the note plays through the plugin. The
    // output asks for a copy about a second before its note at most. The
    // tempo is 2 cycles a second here.
    let first = engine.snapshot().cycle.floor() as u64 + 6;
    let third = "$: note('g3').s('sine').vst('rustel fixture', { gain: 0 })";
    let later = format!("setCps(2)\n{open}\n{third}.mask(\"<0!{first} 1!64>\")");
    engine
        .evaluate(&later, Language::Strudel)
        .expect("a later lane");
    while copies() != 3 {
        assert_eq!(peak_of(&mut engine, 50), 0.0, "a dry note");
        let cycle = engine.snapshot().cycle;
        assert!(cycle < (first - 4) as f64, "no copy ahead at {cycle}");
    }
    let started = Instant::now();
    while engine.snapshot().cycle < (first + 1) as f64 {
        assert_eq!(peak_of(&mut engine, 300), 0.0, "a dry later note");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the later lane did not play"
        );
    }
    assert_eq!(copies(), 3, "the copy of the later lane");
    // The plugin lanes leave the score: their copies end after the tail.
    let leave = |engine: &mut StudioEngine| {
        engine
            .evaluate("$: note('c5').s('sine').gain(0)", Language::Strudel)
            .expect("a score with no plugin");
        let started = Instant::now();
        while copies() > 0 {
            peak_of(engine, 300);
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the copy of the removed lane stays"
            );
        }
    };
    leave(&mut engine);

    // An undo in 5 s of play takes the copy before, in the wait mode. Each
    // preset of this preset folder sets the gain to 0, so a note with no
    // plugin is heard. Each build takes 400 ms more here, so an edit with a
    // new copy holds for its build. Each copy built from here writes a line
    // to a mark file at its end.
    let presets = tempfile::tempdir().expect("preset folder");
    let of_fixture = presets.path().join(rustel_vst3_fixture::NAME);
    std::fs::create_dir_all(&of_fixture).expect("preset folder");
    for name in ["A", "B", "C", "D"] {
        let file = of_fixture.join(format!("{name}.vstpreset"));
        std::fs::write(file, rustel_vst3_fixture::preset(0.0, 0.0)).expect("preset file");
    }
    let host = vst::host();
    host.set_preset_folder(presets.path().to_path_buf());
    // The first ask arms the read of the folders, and the wait sees its end.
    host.presets(rustel_vst3_fixture::NAME);
    host.wait_idle();
    let marks = tempfile::tempdir().expect("mark folder");
    let ends = marks.path().join("ends");
    // SAFETY: one engine test runs at a time, the score has no plugin, and
    // the plugin thread has no work. So no other thread of this process
    // reads a variable now.
    unsafe {
        std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends);
        std::env::set_var(rustel_vst3_fixture::SLOW_CLASS_ENV, "400");
    }
    let lines = || {
        let marked = std::fs::read_to_string(&ends).unwrap_or_default();
        marked.lines().count()
    };
    master.set_load_mode(LoadMode::Wait);
    // A swap of 2 copies fades one into the other. The rounding of their 2
    // levels lets a trace of the input through, far below a note with no
    // plugin.
    const TRACE: f32 = 1e-4;
    let dry = |engine: &mut StudioEngine, window: u64| peak_of(engine, window) >= TRACE;
    // Plays until `done` says so, with no note that plays with no plugin.
    let play_until = |engine: &mut StudioEngine, what: &str, done: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !done() {
            assert!(!dry(engine, 100), "a dry note: {what}");
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        }
    };
    // Plays an edit until it lands. True when it held for a copy.
    let land = |engine: &mut StudioEngine, edit: &str| {
        let held = engine
            .evaluate(edit, Language::Strudel)
            .expect("an edit")
            .held;
        let landed =
            |engine: &mut StudioEngine| matches!(engine.take_launch_outcome(), Some(Ok(_)));
        let started = Instant::now();
        while held && !landed(engine) {
            assert!(!dry(engine, 50), "a dry note before: {edit}");
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the edit did not land: {edit}"
            );
        }
        held
    };
    let lane = |preset: &str| {
        format!("$: note('c3').s('sine').vst('rustel fixture', {{ preset: '{preset}' }}).fast(8)")
    };
    assert!(
        land(&mut engine, &lane("A")),
        "the first copy holds the edit"
    );
    play_until(&mut engine, "the copy of A", &|| copies() == 1);
    assert!(!dry(&mut engine, 300), "a dry note of A");
    // A note of the new preset plays, so the copy before goes home.
    assert!(
        land(&mut engine, &lane("B")),
        "the new preset holds the edit"
    );
    assert!(!dry(&mut engine, 800), "a dry note of B");
    let ended = lines();
    assert!(!land(&mut engine, &lane("A")), "the undo lands at once");
    assert!(!dry(&mut engine, 800), "a dry note of the undo");
    assert_eq!((copies(), lines()), (2, ended), "the undo");
    // Back and forth 3 times builds nothing.
    for preset in ["B", "A", "B", "A", "B", "A"] {
        assert!(!land(&mut engine, &lane(preset)), "{preset} lands at once");
        assert!(!dry(&mut engine, 300), "a dry note of {preset}");
    }
    assert_eq!((copies(), lines()), (2, ended), "back and forth");
    // The lane plays A, and after 5 s of play the copy of B ends. In a run
    // of preset changes in 5 s of play, a slot keeps the copy in use, the
    // copy before and the copy of the preset the run started from. So the
    // pick of A after B and C builds nothing.
    play_until(&mut engine, "the end of B", &|| lines() == ended + 1);
    assert_eq!(copies(), 1, "the copy of A");
    let ended = lines();
    for preset in ["B", "C"] {
        assert!(land(&mut engine, &lane(preset)), "{preset} holds the edit");
        assert!(!dry(&mut engine, 300), "a dry note of {preset}");
    }
    assert!(!land(&mut engine, &lane("A")), "A lands at once");
    assert!(!dry(&mut engine, 300), "a dry note of A");
    play_until(&mut engine, "the end of B", &|| lines() == ended + 1);
    assert_eq!(copies(), 2, "A and C");
    assert!(land(&mut engine, &lane("D")), "D holds the edit");
    assert!(!dry(&mut engine, 300), "a dry note of D");
    play_until(&mut engine, "the end of C", &|| lines() == ended + 2);
    assert_eq!(copies(), 2, "D and A");
    // A preset edit, a Stop, a new output, a Start and the undo, in 5 s of
    // play. The close of the output sends the copy home. 2 builds of 400 ms
    // in the line of the plugin thread hold the copy on its way home, so
    // the Start waits for it. The undo builds nothing.
    assert!(!land(&mut engine, &lane("A")), "A lands at once");
    assert!(!dry(&mut engine, 300), "a dry note of A");
    // A stop parks the output only when its callback confirms the stop in
    // time, so a slow machine needs the full stop time.
    let _ = engine.stop(engine.stop_timeout());
    assert!(
        engine.device_report().is_some(),
        "the stop parks the output"
    );
    let builds = [1, 2];
    for chain in builds {
        let slot = rustel_audio::InsertSlot::effect(chain, 0);
        host.prepare(rustel_vst3_fixture::NAME, Some("B"), false, 48_000, slot);
    }
    engine.set_output_device("silent").expect("a new output");
    engine
        .evaluate_and_start(&lane("A"), Language::Strudel)
        .expect("a start");
    assert!(!dry(&mut engine, 1_200), "a dry note of the start");
    // The copies of those builds end with their chains.
    let ended = lines();
    host.keep(
        u64::MAX,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        builds.to_vec(),
    );
    play_until(&mut engine, "the end of the builds", &|| {
        lines() == ended + 2
    });
    assert_eq!(copies(), 2, "D and A");
    let ended = lines();
    assert!(!land(&mut engine, &lane("D")), "the undo lands at once");
    assert!(!dry(&mut engine, 300), "a dry note of the undo");
    assert_eq!(
        (copies(), lines()),
        (2, ended),
        "the undo after a new output"
    );
    // A lane with 3 calls of the fixture loses 2 of them. An undo in 5 s of
    // play brings them back in another call order: each call takes the
    // stage of its dropped key, so its copy plays again, and nothing
    // builds. The same undo after 5 s of play builds both.
    leave(&mut engine);
    let three = |first: &str, second: &str| {
        format!(
            "$: note('c3').s('sine').vst('rustel fixture', {{ preset: '{first}' }})\
             .vst('rustel fixture', {{ preset: '{second}' }})\
             .vst('rustel fixture', {{ gain: 0 }}).fast(8)"
        )
    };
    let one = "$: note('c3').s('sine').vst('rustel fixture', { gain: 0 }).fast(8)";
    assert!(land(&mut engine, &three("A", "B")), "3 calls hold the edit");
    play_until(&mut engine, "the copies of 3 calls", &|| copies() == 3);
    let ended = lines();
    assert!(!land(&mut engine, one), "one call lands at once");
    assert!(!dry(&mut engine, 300), "a dry note of one call");
    assert!(
        !land(&mut engine, &three("B", "A")),
        "the undo lands at once"
    );
    assert!(!dry(&mut engine, 300), "a dry note of the undo");
    assert_eq!((copies(), lines()), (3, ended), "the undo of 2 calls");
    assert!(!land(&mut engine, one), "one call lands at once");
    play_until(&mut engine, "the end of A and B", &|| lines() == ended + 2);
    assert_eq!(copies(), 1, "the copy of one call");
    assert!(
        land(&mut engine, &three("B", "A")),
        "a late undo holds the edit"
    );
    play_until(&mut engine, "the copies of the late undo", &|| {
        copies() == 3
    });
    leave(&mut engine);
    vst::host().wait_idle();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::SLOW_CLASS_ENV) };
    master.set_load_mode(LoadMode::Async);

    // 4 lanes of the fixture tone sound, each copy with a note at the close
    // of the output for a new buffer size. Each copy ends its note, turns off
    // and on, and comes home, so the tone sounds again in 0.5 s, in each
    // mode. No copy ends or builds again.
    let tones: Vec<String> = ["c3", "e3", "g3", "b3"]
        .iter()
        .map(|key| format!("$: note('{key}').vsti('rustel fixture tone').fast(8)"))
        .collect();
    let tones = tones.join("\n");
    for mode in [LoadMode::Wait, LoadMode::Async] {
        master.set_load_mode(mode);
        engine
            .evaluate(&tones, Language::Strudel)
            .expect("4 tone lanes");
        let started = Instant::now();
        while copies() != 4 || peak_of(&mut engine, 300) < 0.05 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the tone lanes did not sound: {mode:?}"
            );
        }
        vst::host().wait_idle();
        let ended = lines();
        engine
            .set_output_buffer_frames(Some(256))
            .expect("a new buffer size");
        let reopened = Instant::now();
        while peak_of(&mut engine, 50) < 0.05 {
            let late = reopened.elapsed();
            assert!(
                late < Duration::from_millis(500),
                "the tone sounds {late:?} after a new buffer size: {mode:?}"
            );
        }
        assert_eq!(
            (copies(), lines()),
            (4, ended),
            "a new buffer size built a copy: {mode:?}"
        );
        leave(&mut engine);
    }
    vst::host().wait_idle();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };
    master.set_load_mode(LoadMode::Async);
    engine.stop(Duration::from_millis(200)).expect("stop");

    // Each open scene keeps its copies. A is the lane of the start in scene
    // 1, and B a lane with no plugin in scene 2. P is A with a lane of no
    // plugin after it, as a snippet previewed under scene 1. C plays the
    // lane of A on another note in scene 2, with a second lane of the
    // fixture. Each copy built from here writes a line to the mark file at
    // its end.
    let a = one;
    let b = "$: note('c5').s('sine').gain(0)";
    let p = format!("{a}\n{b}");
    let c = format!(
        "{}\n$: note('g3').s('sine').vst('rustel fixture', {{ gain: 0 }}).fast(8)",
        a.replace("c3", "e3")
    );
    vst::host().wait_idle();
    // SAFETY: as above.
    unsafe { std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends) };
    engine.mark_next_install_document(1);
    engine
        .evaluate_and_start(a, Language::Strudel)
        .expect("a start");
    let started = Instant::now();
    while peak_of(&mut engine, 300) > 0.0 || copies() != 1 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take A"
        );
    }
    let ended = lines();
    // In the async mode a note with no copy plays dry at once. A scene change
    // and a return in 5 s of play, after 8 s of play, and with a snippet
    // previewed under the scene play no dry note, and build and end nothing.
    let play = |engine: &mut StudioEngine, document: u64, text: &str, window: u64| {
        engine.mark_next_install_document(document);
        engine.evaluate(text, Language::Strudel).expect("a scene");
        assert_eq!(peak_of(engine, window), 0.0, "a dry note: {text}");
        assert_eq!(copies(), 1, "{text}");
    };
    play(&mut engine, 2, b, 800);
    play(&mut engine, 1, a, 800);
    play(&mut engine, 2, b, 8_000);
    play(&mut engine, 1, a, 800);
    engine.mark_next_install_preview(true);
    play(&mut engine, 1, &p, 800);
    play(&mut engine, 1, a, 800);
    assert_eq!(lines(), ended, "a scene change ended a copy");
    // In the wait mode C builds the copy of its second lane alone: its first
    // lane takes the chain of A, as a lane 2 scenes share.
    master.set_load_mode(LoadMode::Wait);
    engine.mark_next_install_document(2);
    land(&mut engine, &c);
    play_until(&mut engine, "the copy of the second lane", &|| {
        copies() == 2
    });
    for (document, text) in [(1, a), (2, c.as_str())] {
        engine.mark_next_install_document(document);
        assert!(!land(&mut engine, text), "{text} lands at once");
        assert_eq!(peak_of(&mut engine, 800), 0.0, "a dry note: {text}");
    }
    assert_eq!((copies(), lines()), (2, ended), "the shared lane");
    // A Stop and the sweep keep the copies of both scenes.
    let _ = engine.stop(engine.stop_timeout());
    engine.set_sample_memory_policy(0, Duration::from_millis(1));
    let quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(200) {
        engine.idle_turn(accepted_update);
        std::thread::sleep(Duration::from_millis(2));
    }
    vst::host().wait_idle();
    let plugins = vst::host().plugins();
    let loaded = plugins
        .iter()
        .any(|plugin| plugin.status == vst::Status::Ready);
    assert!(loaded, "the sweep unloaded the plugin of the scenes");
    assert_eq!((copies(), lines()), (2, ended), "the sweep");
    // A start of scene 1 and a launch of scene 2 build nothing.
    engine.mark_next_install_document(1);
    engine
        .evaluate_and_start(a, Language::Strudel)
        .expect("a start");
    assert_eq!(peak_of(&mut engine, 1_200), 0.0, "a dry note of the start");
    assert_eq!(copies(), 2, "the start of scene 1");
    engine.mark_next_install_document(2);
    engine
        .arm_launch(&c, Language::Strudel, 1.0, false)
        .expect("a launch");
    let started = Instant::now();
    while !matches!(engine.take_launch_outcome(), Some(Ok(_))) {
        assert_eq!(
            peak_of(&mut engine, 50),
            0.0,
            "a dry note before the launch"
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the launch did not land"
        );
    }
    assert_eq!(peak_of(&mut engine, 2_500), 0.0, "a dry note of the launch");
    assert_eq!((copies(), lines()), (2, ended), "the launch of scene 2");
    // A take while stopped plays a silence of no scene. The copies of both
    // scenes wait through 8 s of its play. The mark keeps scene 2, so a
    // start with no new mark plays C with its copies.
    let _ = engine.stop(engine.stop_timeout());
    let take = tempfile::tempdir().expect("a take folder");
    engine
        .start_recording(take.path().join("take.wav"))
        .expect("a take");
    peak_of(&mut engine, 8_000);
    let _ = engine.stop_recording();
    let _ = engine.stop(engine.stop_timeout());
    vst::host().wait_idle();
    assert_eq!((copies(), lines()), (2, ended), "the take");
    engine
        .evaluate_and_start(&c, Language::Strudel)
        .expect("a start");
    assert_eq!(
        peak_of(&mut engine, 1_200),
        0.0,
        "a dry note after the take"
    );
    assert_eq!((copies(), lines()), (2, ended), "the start after the take");
    // The close of both scenes while stopped ends each copy at once.
    let _ = engine.stop(engine.stop_timeout());
    engine.set_live_material(&LiveMaterial {
        closed_documents: vec![1, 2],
        ..LiveMaterial::default()
    });
    vst::host().wait_idle();
    assert_eq!(
        (copies(), lines()),
        (0, ended + 2),
        "the close of both scenes"
    );
    // A start of scene 3 waits for the copy of A, and a text of scene 4
    // takes its place before it plays. Scene 3 rests with that copy: after
    // 8 s of play of scene 4, its return builds nothing and ends nothing.
    engine.mark_next_install_document(3);
    engine
        .evaluate_and_start(a, Language::Strudel)
        .expect("a start");
    let cue = engine.snapshot().loading;
    assert!(
        cue.is_some_and(|cue| cue.waiting && cue.plugins == 1),
        "the start waits for the copy of A"
    );
    engine.mark_next_install_document(4);
    engine.evaluate(b, Language::Strudel).expect("scene 4");
    vst::host().wait_idle();
    let ended = lines();
    peak_of(&mut engine, 8_000);
    vst::host().wait_idle();
    assert_eq!((copies(), lines()), (1, ended), "scene 3 at rest");
    engine.mark_next_install_document(3);
    assert!(!land(&mut engine, a), "the return of scene 3 lands at once");
    assert_eq!(peak_of(&mut engine, 800), 0.0, "a dry note of scene 3");
    assert_eq!((copies(), lines()), (1, ended), "the return of scene 3");
    // The close of scenes 3 and 4 while stopped ends that copy.
    let _ = engine.stop(engine.stop_timeout());
    engine.set_live_material(&LiveMaterial {
        closed_documents: vec![1, 2, 3, 4],
        ..LiveMaterial::default()
    });
    vst::host().wait_idle();
    assert_eq!((copies(), lines()), (0, ended + 1), "the close of scene 3");
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };
    rustel_audio::set_plugin_pool_for_test(None);
}

/// What the audition slot heard over a window, and the most voices the
/// device held at once while it played: the two things the headless
/// harness can see of a preview.
fn observe_preview(engine: &mut StudioEngine, window: Duration) -> (f32, u64, u64) {
    use rustel_studio::engine::AUDITION_UI_VISUAL_SLOT;
    let mut peak = 0.0f32;
    let mut peak_voices = 0u64;
    let mut voices_now = 0u64;
    let started = Instant::now();
    while started.elapsed() < window {
        engine
            .tick(|update| {
                if let StudioUpdate::Audio { analysis, .. } = &update {
                    for (slot, frame) in &analysis.visuals {
                        if *slot == AUDITION_UI_VISUAL_SLOT {
                            peak = frame
                                .scope
                                .iter()
                                .fold(peak, |peak, sample| peak.max(sample.abs()));
                        }
                    }
                }
                Ok(())
            })
            .expect("tick");
        if let Some(pressure) = engine.snapshot().pressure {
            peak_voices = peak_voices.max(pressure.device.realtime_pressure.peak_active_voices);
            voices_now = voices_now.max(pressure.device.realtime_pressure.active_voices);
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    (peak, peak_voices, voices_now)
}

/// [`observe_preview`] for a window whose sound must be heard. A machine
/// loaded by the rest of the suite can start a preview late, and then a
/// healthy engine looks silent inside one fixed window. This keeps observing
/// until the slot carries the sound, and gives up only once the deadline has
/// no room for another window.
fn observe_audible(engine: &mut StudioEngine, window: Duration) -> (f32, u64, u64) {
    let deadline = Instant::now() + Duration::from_millis(2_000);
    loop {
        let seen = observe_preview(engine, window);
        if seen.0 > 0.01 || Instant::now() + window > deadline {
            return seen;
        }
    }
}

/// A chord preview: the notes sound together, on the preview's own slot,
/// and one stop silences all of them. The harness cannot see three
/// separate voices in a summed scope, so the count the device reports is
/// what says "three at once".
#[test]
fn a_chord_preview_sounds_its_notes_together_and_stops_together() {
    let _engine = one_engine();
    let config = StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..StudioConfig::default()
    };
    let mut engine = StudioEngine::new(config).expect("engine");
    engine
        .evaluate_and_start("silence", Language::Strudel)
        .expect("something to preview through");

    // Nothing previewed: the slot is silent and no voice is held.
    let (quiet, _, resting) = observe_preview(&mut engine, Duration::from_millis(400));
    assert_eq!(quiet, 0.0, "the slot carries only the preview");
    assert_eq!(resting, 0, "a silent score holds no voices");

    // A triad on a synth, which needs no download.
    engine
        .audition_notes(&[60.0, 64.0, 67.0], "triangle", 1.0)
        .expect("the chord previews");
    // Past the choke window: a voice that was cut is gone by now, so what
    // is still held is what is actually sounding. If a chord's notes share
    // a choke group, they cut each other and one note remains.
    let _onset = observe_preview(&mut engine, Duration::from_millis(200));
    let (chord_peak, chord_voices, still_held) =
        observe_audible(&mut engine, Duration::from_millis(500));
    assert!(chord_peak > 0.01, "the chord was heard: {chord_peak}");
    assert!(
        chord_voices >= 3,
        "three notes sounded at once, not one after another: {chord_voices}"
    );
    assert!(
        still_held >= 3,
        "and they are all still ringing rather than cutting each other: {still_held}"
    );

    // A second chord cuts the first rather than piling on it: once the
    // choke has passed, only the new chord's notes are held.
    engine
        .audition_notes(&[62.0, 65.0, 69.0], "triangle", 1.0)
        .expect("the next chord previews");
    let _settle = observe_preview(&mut engine, Duration::from_millis(250));
    let (_, _, held) = observe_preview(&mut engine, Duration::from_millis(300));
    assert!(
        (3..=4).contains(&held),
        "the new chord replaced the old rather than adding to it: {held}"
    );

    // One stop silences the whole chord.
    engine.stop_audition();
    let _fade = observe_preview(&mut engine, Duration::from_millis(300));
    let (after, _, left) = observe_preview(&mut engine, Duration::from_millis(400));
    assert!(after < 0.01, "the chord was silenced: {after}");
    assert_eq!(left, 0, "no voice of it is still held");

    // A run is the same notes one after another, each ringing over the
    // one before it: a scale on a piano is a hand rolling through it, so
    // several voices are held at once even though the notes started apart.
    engine
        .audition_run(&[60.0, 62.0, 64.0, 65.0, 67.0], "triangle", 1.0, 0.15)
        .expect("the run previews");
    let (run_peak, run_voices, _) = observe_audible(&mut engine, Duration::from_millis(900));
    assert!(run_peak > 0.01, "the run was heard: {run_peak}");
    assert!(
        run_voices >= 3,
        "its notes ring over each other rather than cutting each other: {run_voices}"
    );
    // Stopping it stops the notes that have not sounded yet, which is why
    // the engine hands them over one at a time.
    engine
        .audition_run(
            &[72.0, 74.0, 76.0, 77.0, 79.0, 81.0, 83.0, 84.0],
            "triangle",
            1.0,
            0.15,
        )
        .expect("a longer run");
    let _started = observe_preview(&mut engine, Duration::from_millis(200));
    engine.stop_audition();
    let _fade = observe_preview(&mut engine, Duration::from_millis(500));
    let (after_stop, _, left) = observe_preview(&mut engine, Duration::from_millis(600));
    assert!(
        after_stop < 0.01,
        "the rest of the run never sounded: {after_stop}"
    );
    assert_eq!(left, 0, "and nothing is left holding");

    // A sample preview still works exactly as it did.
    engine
        .audition("triangle", 1.0)
        .expect("a one-sound preview");
    let (one_peak, _, _) = observe_audible(&mut engine, Duration::from_millis(500));
    assert!(one_peak > 0.01, "the single sound was heard: {one_peak}");
    let _ = engine.stop(Duration::from_millis(200));
}

/// A studio on the headless output, as the external-output tests play it.
fn silent_engine() -> StudioEngine {
    silent_engine_with(StudioConfig::default())
}

/// [`silent_engine`], its other settings taken from `config`.
fn silent_engine_with(config: StudioConfig) -> StudioEngine {
    StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..config
    })
    .expect("engine")
}

/// Tick a playing engine for `how_long`, or until `done` says so after a
/// tick, handing each update to `emit`.
fn tick_with(
    engine: &mut StudioEngine,
    how_long: Duration,
    emit: &mut dyn FnMut(&StudioUpdate),
    done: &mut dyn FnMut(&StudioEngine) -> bool,
) {
    let started = Instant::now();
    while started.elapsed() < how_long {
        match engine.tick(|update| {
            emit(&update);
            Ok(())
        }) {
            Ok(StudioTick::Running { .. }) => {}
            Ok(other) => panic!("the set stopped: {other:?}"),
            Err(error) => panic!("the tick failed: {error}"),
        }
        if done(engine) {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Tick a playing engine for `how_long`, calling `each` after every tick.
fn tick_for(engine: &mut StudioEngine, how_long: Duration, each: &mut dyn FnMut()) {
    tick_with(engine, how_long, &mut |_| {}, &mut |_| {
        each();
        false
    });
}

/// A set folder holding, for each `(bank, takes)` of `banks`, a bank of
/// that many short silent takes.
fn set_of_banks(banks: &[(&str, usize)]) -> tempfile::TempDir {
    let set = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("tempdir created");
    for &(bank, takes) in banks {
        let folder = set.path().join(bank);
        std::fs::create_dir(&folder).expect("the directory is created");
        for take in 0..takes {
            rustel_runtime::write_silent_wav(folder.join(format!("{take}.wav")), 48_000, 1, 0.01)
                .expect("a take on disk");
        }
    }
    set
}

/// A stopped studio over the set folder `set` with each `(name, n)` of
/// `sounds` decoded and waiting to be installed, and the unused-sample
/// idle, a millisecond, past: the next sweep drops what nothing keeps.
fn studio_over_decoded(set: &std::path::Path, sounds: &[(&str, usize)]) -> StudioEngine {
    let engine = silent_engine_with(StudioConfig {
        unused_sample_idle: Duration::from_millis(1),
        ..StudioConfig::default()
    });
    let library = engine.sample_library().expect("a sample library");
    library.adopt_set_folder(set).expect("the set's banks");
    let deadline = Instant::now() + Duration::from_secs(5);
    for &(name, n) in sounds {
        library.prefetch(&format!("{name}:{n}"));
        while library.readiness(name, n as f64) != SoundReadiness::Ready {
            assert!(Instant::now() < deadline, "{name}:{n} never decoded");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    std::thread::sleep(Duration::from_millis(5));
    engine
}

/// Lower `first` to the cycle the earliest score onset in `update` starts
/// on.
fn note_first_onset(first: &mut Option<f64>, update: &StudioUpdate) {
    if let StudioUpdate::Traces(request) = update
        && request.preview_from_cycle.is_none()
    {
        for trace in &request.traces {
            let begin = trace.whole_begin.to_f64();
            *first = Some(first.map_or(begin, |seen| seen.min(begin)));
        }
    }
}

/// How a start from stopped went.
struct FromStopped {
    /// The cycle the first onset heard starts on.
    first_onset: Option<f64>,
    /// What was said to be still loading.
    still_loading: Vec<String>,
    /// The decoded sound the score keeps after its first turn, in bytes.
    kept_after_first_turn: usize,
}

impl FromStopped {
    /// Assert the first onset sounded on cycle 0 with nothing still
    /// loading; `when` names the start.
    fn assert_on_time(&self, when: &str) {
        assert_eq!(self.first_onset, Some(0.0), "{when}: the first onset");
        assert!(
            self.still_loading.is_empty(),
            "{when}: {:?}",
            self.still_loading
        );
    }
}

/// Start `score` on a stopped studio, play a little over a cycle and stop.
fn play_a_cycle_from_stopped(engine: &mut StudioEngine, score: &str) -> FromStopped {
    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("a start");
    let mut first_onset = None;
    let mut still_loading = Vec::new();
    let mut note = |update: &StudioUpdate| {
        note_first_onset(&mut first_onset, update);
        if let StudioUpdate::Diagnostic(diagnostic) = update
            && diagnostic.kind == rustel_runtime::SAMPLE_LOADING_DIAGNOSTIC
        {
            still_loading.push(diagnostic.message.clone());
        }
    };
    engine
        .tick(|update| {
            note(&update);
            Ok(())
        })
        .expect("the first turn");
    let kept_after_first_turn = engine.snapshot().sample_memory.live_bytes;
    tick_with(engine, Duration::from_millis(1_200), &mut note, &mut |_| {
        false
    });
    let _ = engine.stop(Duration::from_millis(200));
    FromStopped {
        first_onset,
        still_loading,
        kept_after_first_turn,
    }
}

/// A start from stopped keeps the score's decoded drum through the sweep
/// its first turn runs, whether the text names it or the score builds its
/// name in JavaScript, so the drum sounds on cycle 0 rather than a cycle
/// late.
#[test]
fn a_decoded_drum_survives_the_first_turns_sweep_and_sounds_on_cycle_zero() {
    let _engine = one_engine();
    for score in [
        "setcps(1); s(\"mlkr-grsl:3\")",
        "setcps(1); const kit = ['mlkr', 'grsl'].join('-'); s(kit).n(3)",
    ] {
        let set = set_of_banks(&[("mlkr-grsl", 4)]);
        let mut engine = studio_over_decoded(set.path(), &[("mlkr-grsl", 3)]);
        let played = play_a_cycle_from_stopped(&mut engine, score);
        assert!(
            played.kept_after_first_turn > 0,
            "{score}: the first turn swept the drum"
        );
        played.assert_on_time(score);
    }
}

/// A kit reached through a helper: no text names a drum, so only what
/// the score has played can keep them.
const KIT_THROUGH_A_HELPER: &str = "setcps(1)
const d = _s => s(_s).bank(\"RolandTR909\")
$: d(\"bd*4\")
$: d(\"[- sd]*2\")
$: d(\"[- <hh hh hh <hh hh hh oh>>]*4\")";

/// The banks [`KIT_THROUGH_A_HELPER`] strikes; all but the last sound in
/// its first cycle.
const KIT: [&str; 4] = [
    "RolandTR909_bd",
    "RolandTR909_sd",
    "RolandTR909_hh",
    "RolandTR909_oh",
];

/// The decoded sound the studio holds, in bytes.
fn decoded_bytes(engine: &mut StudioEngine) -> usize {
    let memory = engine.snapshot().sample_memory;
    memory.live_bytes + memory.preview_bytes
}

/// Run the stopped studio's idle sweep, the idle elapsed. Answers the
/// decoded sound kept before it, and all it leaves.
fn sweep_while_stopped(engine: &mut StudioEngine) -> (usize, usize) {
    let kept = engine.snapshot().sample_memory.live_bytes;
    std::thread::sleep(Duration::from_millis(5));
    engine.idle_turn(accepted_update);
    (kept, decoded_bytes(engine))
}

/// Stop, then play the same score again: what it played stays through the
/// stopped studio's idle sweep, a preview heard in between included, so
/// its first kick lands on cycle 0 with nothing still loading, though no
/// text names a drum. A different score starting lets the kit go.
#[test]
fn a_score_played_again_after_stop_keeps_what_it_played() {
    let _engine = one_engine();
    let set = set_of_banks(&KIT.map(|bank| (bank, 1)));
    let mut engine = studio_over_decoded(set.path(), &KIT.map(|bank| (bank, 0))[..3]);
    play_a_cycle_from_stopped(&mut engine, KIT_THROUGH_A_HELPER).assert_on_time("the first play");
    // Off the disk, the kit sounds only from what the studio kept.
    for bank in KIT {
        std::fs::remove_file(set.path().join(bank).join("0.wav")).unwrap();
    }

    let (kept, swept) = sweep_while_stopped(&mut engine);
    play_a_cycle_from_stopped(&mut engine, KIT_THROUGH_A_HELPER).assert_on_time("after Stop");
    assert!(kept > 0, "the kit played is kept after Stop");
    assert_eq!(swept, kept, "the sweep after Stop");

    // A preview heard while stopped plays over silence, which is no score.
    engine.audition("RolandTR909_hh", 0.5).expect("a preview");
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.is_playing() {
        assert!(
            Instant::now() < deadline,
            "the preview's output never closed"
        );
        let _ = engine.tick(accepted_update);
        std::thread::sleep(Duration::from_millis(3));
    }
    let (after_preview, swept) = sweep_while_stopped(&mut engine);
    play_a_cycle_from_stopped(&mut engine, KIT_THROUGH_A_HELPER).assert_on_time("after a preview");
    assert_eq!(
        (after_preview, swept),
        (kept, kept),
        "the sweep after a preview"
    );

    engine
        .evaluate_and_start("setcps(1); s(\"sine\")", Language::Strudel)
        .expect("a different score");
    engine.tick(accepted_update).expect("its first turn");
    assert_eq!(decoded_bytes(&mut engine), 0, "a different score playing");
    let _ = engine.stop(Duration::from_millis(200));
}

/// A cps-1 score striking `notes`, eight a cycle, through `output`.
fn eight_a_cycle(notes: &str, output: &str) -> String {
    format!("setCps(1); note(\"{notes}\").s(\"sawtooth\").{output}")
}

/// Play `score` for 2.5 s, save a score that cannot parse, then play on for
/// 2.6 s and stop, ticking through `tick`. Returns when the save was refused.
fn refuse_a_save_mid_set(
    engine: &mut StudioEngine,
    score: &str,
    tick: &mut dyn FnMut(&mut StudioEngine, Duration),
) -> Instant {
    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("a playing score");
    tick(engine, Duration::from_millis(2_500));
    let refused_at = Instant::now();
    let error = engine
        .evaluate("note(", Language::Strudel)
        .expect_err("the broken score is refused");
    assert_eq!(error.kind(), "evaluation");
    tick(engine, Duration::from_millis(2_600));
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    refused_at
}

/// The longest silence, in seconds, between two onsets a port receives
/// while a reload shield covers a save. A takeover retires a step the
/// sender thread has not started, which leaves 250 ms, and a late wake of
/// the thread adds more. A shield with no MIDI out leaves 580 ms.
const SHIELDED_SILENCE: f64 = 0.45;

/// Onsets a port received, in seconds past a refused save, cover the
/// shield's window whole: at cps 1 and eight notes a cycle, at least 9 of
/// the 13 due between 0.3 s and 1.9 s arrive, no two 450 ms apart.
fn assert_the_shielded_window_sounds(what: &str, past_refusal: &[f64]) {
    let mut window: Vec<f64> = past_refusal
        .iter()
        .copied()
        .filter(|at| (0.3..=1.9).contains(at))
        .collect();
    window.sort_by(f64::total_cmp);
    assert!(
        window.len() >= 9,
        "the audible generation's {what} went missing: {} in the window, at {window:.3?}",
        window.len()
    );
    for pair in window.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            gap < SHIELDED_SILENCE,
            "the {what} went silent for {gap:.3}s while the audio played on: {window:.3?}"
        );
    }
}

/// Play `score` for 2 s, arm a rewind of `launched` on the next cycle line,
/// then play through the line for 4 s and stop, ticking through `tick`.
/// Returns when the line was due, in Unix seconds.
fn launch_a_rewind_mid_set(
    engine: &mut StudioEngine,
    score: &str,
    launched: &str,
    tick: &mut dyn FnMut(&mut StudioEngine, Duration),
) -> f64 {
    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("a playing score");
    tick(engine, Duration::from_millis(2_000));
    let armed_at = unix_now();
    let info = engine
        .arm_launch(launched, Language::Strudel, 1.0, true)
        .expect("the launch arms")
        .expect("a countdown");
    assert!(
        info.seconds_left > 0.0 && info.seconds_left < 1.5,
        "the line falls within a cycle: {info:?}"
    );
    tick(engine, Duration::from_millis(4_000));
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    armed_at + info.seconds_left
}

/// The outgoing score's notes, on every port.
const LOW: &str = "48 50 52 53 55 57 59 60";
/// The replacing score's notes, on every port.
const HIGH: &str = "72 74 76 77 79 81 83 84";

/// Half the step between two onsets of a score striking eight a cycle at
/// cps 1, in seconds.
const HALF_STEP: f64 = 0.0625;

/// How far past a launch's line, in seconds, the steady drains alone reach.
#[cfg(feature = "serial")]
const PAST_THE_LINE: f64 = 0.45;

/// Whether `note` is one of `notes`, a score's note numbers.
fn one_of(notes: &str, note: f64) -> bool {
    notes
        .split_whitespace()
        .any(|number| number.parse::<f64>() == Ok(note))
}

/// Whether `note` is one of [`LOW`]'s.
fn outgoing(note: f64) -> bool {
    one_of(LOW, note)
}

/// Whether `note` is one of [`HIGH`]'s.
fn replacing(note: f64) -> bool {
    one_of(HIGH, note)
}

/// When each onset whose note `keep` accepts came, of (when, note) pairs.
fn onsets_where(captured: &[(f64, f64)], keep: fn(f64) -> bool) -> Vec<f64> {
    captured
        .iter()
        .filter(|(_, note)| keep(*note))
        .map(|(at, _)| *at)
        .collect()
}

/// Both scores reached the port, and no outgoing onset came more than
/// `slack` seconds after the replacing score's first.
fn assert_nothing_outgoing_past(what: &str, outgoing: &[f64], replacing: &[f64], slack: f64) {
    assert!(
        !outgoing.is_empty(),
        "the outgoing score's {what} reached the port"
    );
    let first = replacing
        .iter()
        .copied()
        .reduce(f64::min)
        .unwrap_or_else(|| panic!("the replacing score's {what} reached the port"));
    let late: Vec<f64> = outgoing
        .iter()
        .map(|at| at - first)
        .filter(|past| *past > slack)
        .collect();
    assert!(
        late.is_empty(),
        "{} of the outgoing score's {what} came after the replacing score's first, by \
         {late:.3?}s",
        late.len()
    );
}

/// No two onsets, in seconds, are closer than [`HALF_STEP`]:
/// none went out late beside others that fell due with it, and none twice.
#[cfg(all(feature = "osc", feature = "serial"))]
fn assert_on_the_grid(what: &str, onsets: &[f64]) {
    let mut sorted = onsets.to_vec();
    sorted.sort_by(f64::total_cmp);
    let crowded: Vec<f64> = sorted
        .windows(2)
        .filter(|pair| pair[1] - pair[0] < HALF_STEP)
        .map(|pair| pair[1] - sorted[0])
        .collect();
    assert!(
        crowded.is_empty(),
        "{} {what} fell off the score's grid, at seconds past the first: {crowded:.3?}",
        crowded.len()
    );
}

/// A save that takes a second to evaluate, ahead of the score it installs.
#[cfg(all(feature = "osc", feature = "serial"))]
const A_SLOW_SECOND: &str = "const until = Date.now() + 1000; while (Date.now() < until) {}\n";

/// Seconds since the Unix epoch: the clock OSC timetags are written in, and
/// the one every pin reads its ports on.
fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs_f64()
}

/// `at` in Unix seconds.
fn unix_at(at: Instant) -> f64 {
    let now = Instant::now();
    if at <= now {
        unix_now() - (now - at).as_secs_f64()
    } else {
        unix_now() + (at - now).as_secs_f64()
    }
}

/// Every bundle waiting on the loopback socket, with when it was read in
/// Unix seconds.
#[cfg(feature = "osc")]
fn receive_osc(listener: &std::net::UdpSocket) -> Vec<(f64, rustel_osc::DecodedBundle)> {
    let mut buffer = [0u8; 4096];
    let mut received = Vec::new();
    while let Ok((len, _)) = listener.recv_from(&mut buffer) {
        let bundle = rustel_osc::decode_bundle(&buffer[..len])
            .expect("what the studio sends reads back as a bundle");
        received.push((unix_now(), bundle));
    }
    received
}

/// A nonblocking loopback socket standing in for SuperDirt, and its port.
#[cfg(feature = "osc")]
fn loopback_osc() -> (std::net::UdpSocket, u16) {
    let listener = std::net::UdpSocket::bind("127.0.0.1:0").expect("a loopback port");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("the bound address").port();
    (listener, port)
}

/// A `.osc()` score on the headless output drives SuperDirt over the wire.
/// The listener stands in for SuperDirt: each bundle must reach the port
/// before its timetag is due, carry the dirt fields, and land half a cycle
/// after the one before. What SuperDirt makes of them is checked by ear
/// against a running one, not here.
#[cfg(feature = "osc")]
#[test]
fn a_dirt_score_reaches_the_port_ahead_of_its_timetags() {
    use rustel_osc::OscValue;

    let _engine = one_engine();
    let (listener, port) = loopback_osc();
    let mut engine = silent_engine();
    engine
        .evaluate_and_start(
            &format!("note(\"c3 e3\").s(\"sawtooth\").osc({port})"),
            Language::Strudel,
        )
        .expect("a playing score");

    let mut bundles = Vec::new();
    let started = Instant::now();
    while bundles.len() < 4 && started.elapsed() < Duration::from_secs(8) {
        engine.tick(accepted_update).expect("the tick");
        bundles.extend(receive_osc(&listener));
        std::thread::sleep(Duration::from_millis(3));
    }
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    assert!(bundles.len() >= 4, "only {} bundles arrived", bundles.len());

    for (received_at, bundle) in &bundles {
        let pairs = bundle.dirt_pairs();
        let field = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(bundle.messages.len(), 1, "{pairs:?}");
        assert_eq!(bundle.messages[0].address, "/dirt/play");
        assert_eq!(
            field("s"),
            Some(OscValue::Str("sawtooth".into())),
            "{pairs:?}"
        );
        assert!(
            matches!(field("midinote"), Some(OscValue::Float(note)) if note == 48.0 || note == 52.0),
            "{pairs:?}"
        );
        assert_eq!(field("cps"), Some(OscValue::Float(0.5)), "{pairs:?}");
        assert!(
            matches!(field("delta"), Some(OscValue::Float(delta)) if (delta - 1.0).abs() < 1e-3),
            "{pairs:?}"
        );
        assert!(field("cycle").is_some(), "{pairs:?}");
        assert!(
            bundle.unix_seconds() + 0.05 >= *received_at,
            "a bundle arrived after it was due: due {} received {received_at}",
            bundle.unix_seconds()
        );
    }
    // Two notes a cycle at 0.5 cps: a second from one onset to the next.
    let due: Vec<f64> = bundles
        .iter()
        .map(|(_, bundle)| bundle.unix_seconds())
        .collect();
    for pair in due.windows(2) {
        let gap = pair[1] - pair[0];
        assert!((gap - 1.0).abs() < 0.05, "onsets {gap:.3}s apart: {due:?}");
    }
}

/// Route `.midi()` to a capture port, and return it.
fn capture_midi(engine: &mut StudioEngine) -> rustel_midi::CapturePort {
    let capture = rustel_midi::CapturePort::new();
    let port = capture.clone();
    engine.set_midi_port_opener(std::sync::Arc::new(move |name: &str| {
        Ok(rustel_midi::MidiSender::with_port(
            Box::new(port.clone()),
            name.to_string(),
        ))
    }));
    capture
}

/// Every note-on a capture port received: when, in Unix seconds, and its
/// pitch.
fn note_ons(capture: &rustel_midi::CapturePort) -> Vec<(f64, f64)> {
    note_ons_in(capture.messages())
}

fn note_ons_in(messages: Vec<(Instant, Vec<u8>)>) -> Vec<(f64, f64)> {
    messages
        .into_iter()
        .filter(|(_, bytes)| bytes.len() == 3 && bytes[0] & 0xf0 == 0x90 && bytes[2] > 0)
        .map(|(at, bytes)| (unix_at(at), f64::from(bytes[1])))
        .collect()
}

/// A `.midi()` score on the headless output reaches its port: the notes
/// go on and off in order, with the pitches the score wrote, through the
/// same planner and sender the CLI's live loop uses. The port is a
/// capture standing in for hardware, so the test proves the route, not
/// a device.
#[test]
fn a_midi_score_reaches_its_port_with_notes_on_and_off() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let capture = capture_midi(&mut engine);
    engine
        .evaluate_and_start(
            "setCps(1); note(\"c3 e3\").s(\"sawtooth\").midi('capture')",
            Language::Strudel,
        )
        .expect("a playing score");
    tick_for(&mut engine, Duration::from_millis(2_500), &mut || {});
    let timeout = engine.stop_timeout();
    engine.stop(timeout);

    let messages = capture.messages();
    let ons: Vec<f64> = note_ons(&capture)
        .into_iter()
        .map(|(_, pitch)| pitch)
        .collect();
    assert!(ons.len() >= 3, "notes on: {ons:?}");
    assert!(
        ons.iter().all(|note| *note == 48.0 || *note == 52.0),
        "the score's pitches: {ons:?}"
    );
    let offs = messages
        .iter()
        .filter(|(_, bytes)| bytes.len() == 3 && bytes[0] & 0xf0 == 0x80)
        .count();
    assert!(
        offs >= 3,
        "every note goes off: {offs} offs for {} ons",
        ons.len()
    );
    let first_on = messages
        .iter()
        .position(|(_, bytes)| bytes[0] & 0xf0 == 0x90)
        .expect("an on");
    let first_off = messages
        .iter()
        .position(|(_, bytes)| bytes[0] & 0xf0 == 0x80)
        .expect("an off");
    assert!(first_on < first_off, "on before off");
}

/// A refused save leaves the old score sounding through the reload shield's
/// window, and its MIDI keeps reaching the port there.
#[test]
fn a_failed_reload_shield_still_sends_the_audible_generations_midi() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let capture = capture_midi(&mut engine);
    let refused = unix_at(refuse_a_save_mid_set(
        &mut engine,
        &eight_a_cycle(LOW, "midi('capture')"),
        &mut |engine, how_long| tick_for(engine, how_long, &mut || {}),
    ));
    let past: Vec<f64> = note_ons(&capture)
        .iter()
        .map(|(at, _)| at - refused)
        .collect();
    assert_the_shielded_window_sounds("note-ons", &past);
}

/// A fired rewind cuts the outgoing score at its line, and the MIDI its
/// shield submitted past the line goes with it.
#[test]
fn a_launch_shield_never_sends_midi_past_its_takeover_line() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let capture = capture_midi(&mut engine);
    launch_a_rewind_mid_set(
        &mut engine,
        &eight_a_cycle(LOW, "midi('capture')"),
        &eight_a_cycle(HIGH, "midi('capture')"),
        &mut |engine, how_long| tick_for(engine, how_long, &mut || {}),
    );
    // The launched score takes over on the line, a grid step after the
    // outgoing score's last note.
    let ons = note_ons(&capture);
    assert_nothing_outgoing_past(
        "note-ons",
        &onsets_where(&ons, outgoing),
        &onsets_where(&ons, replacing),
        HALF_STEP,
    );
}

/// Drain the loopback socket, recording each bundle as (received, due,
/// midinote) in Unix seconds.
#[cfg(feature = "osc")]
fn drain_osc(listener: &std::net::UdpSocket, out: &mut Vec<(f64, f64, f64)>) {
    use rustel_osc::OscValue;
    out.extend(receive_osc(listener).into_iter().map(|(received, bundle)| {
        let note = bundle
            .dirt_pairs()
            .iter()
            .find(|(key, _)| key == "midinote")
            .map(|(_, value)| match value {
                OscValue::Float(note) => f64::from(*note),
                OscValue::Int(note) => f64::from(*note),
                OscValue::Str(text) => panic!("a numeric midinote, got {text:?}"),
            })
            .expect("a note bundle");
        (received, bundle.unix_seconds(), note)
    }));
}

/// A successful edit's takeover drops the outgoing score's audio, and no
/// bundle of the outgoing score goes out after the edit: the steady drains
/// had sent what fell within their cover, and the takeover cut the rest.
#[cfg(feature = "osc")]
#[test]
fn a_successful_edit_puts_no_old_generation_osc_past_its_takeover() {
    let _engine = one_engine();
    let (listener, port) = loopback_osc();
    let mut engine = silent_engine();
    let mut bundles: Vec<(f64, f64, f64)> = Vec::new();
    engine
        .evaluate_and_start(
            &eight_a_cycle(LOW, &format!("osc({port})")),
            Language::Strudel,
        )
        .expect("a playing score");
    tick_for(&mut engine, Duration::from_millis(2_500), &mut || {
        drain_osc(&listener, &mut bundles)
    });
    drain_osc(&listener, &mut bundles);
    let edited_at = unix_now();
    engine
        .evaluate(
            &eight_a_cycle(HIGH, &format!("osc({port})")),
            Language::Strudel,
        )
        .expect("the edit installs");
    tick_for(&mut engine, Duration::from_millis(2_000), &mut || {
        drain_osc(&listener, &mut bundles)
    });
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    drain_osc(&listener, &mut bundles);

    assert!(
        bundles.iter().any(|(_, _, note)| replacing(*note)),
        "the replacement reached the wire"
    );
    let ghosts: Vec<(f64, f64)> = bundles
        .iter()
        .filter(|(received, _, note)| outgoing(*note) && *received > edited_at)
        .map(|(received, due, _)| (received - edited_at, due - edited_at))
        .collect();
    assert!(
        ghosts.is_empty(),
        "{} outgoing bundles went out after the edit, (received, due) in seconds past \
         it: {ghosts:.3?}",
        ghosts.len()
    );
}

/// The OSC side of a refused save: the old score's bundles keep their
/// timetags through the reload shield's window.
#[cfg(feature = "osc")]
#[test]
fn a_failed_reload_shield_still_sends_the_audible_generations_osc() {
    let _engine = one_engine();
    let (listener, port) = loopback_osc();
    let mut engine = silent_engine();
    let mut bundles: Vec<(f64, f64, f64)> = Vec::new();
    let refused = unix_at(refuse_a_save_mid_set(
        &mut engine,
        &eight_a_cycle(LOW, &format!("osc({port})")),
        &mut |engine, how_long| {
            tick_for(engine, how_long, &mut || drain_osc(&listener, &mut bundles));
        },
    ));
    drain_osc(&listener, &mut bundles);
    let past: Vec<f64> = bundles.iter().map(|(_, due, _)| due - refused).collect();
    assert_the_shielded_window_sounds("bundles", &past);
}

/// A `.serial()` score naming a port that is not there is reported once
/// and the set plays on; the route reaches the sender, which is the part
/// that can be proved without an adapter.
#[cfg(feature = "serial")]
#[test]
fn a_serial_port_that_is_not_there_is_reported_and_the_set_plays_on() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    engine
        .evaluate_and_start(
            "setCps(1); note(\"60 64\").s(\"sawtooth\").serial(115200, true, false, '/dev/rustel-no-such-port')",
            Language::Strudel,
        )
        .expect("a playing score");
    let mut reports = Vec::new();
    // The audio itself, not the accepted onsets: a serial onset held while
    // its port opens counts as accepted too, and would pass for sound.
    let mut peak = 0.0f32;
    tick_serial_for(
        &mut engine,
        Duration::from_millis(1_500),
        &mut |engine| {
            peak = peak.max(engine.master_bus().take_levels().peak);
            false
        },
        &mut reports,
    );
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    assert_eq!(reports.len(), 1, "reported once: {reports:?}");
    assert!(
        reports[0].contains("rustel-no-such-port"),
        "names the port: {}",
        reports[0]
    );
    assert!(peak > 0.01, "the audio kept playing: peak {peak}");
}

/// Tick a playing engine for `how_long`, or until `done` says so after a
/// tick, keeping its serial diagnostics.
#[cfg(feature = "serial")]
fn tick_serial_for(
    engine: &mut StudioEngine,
    how_long: Duration,
    done: &mut dyn FnMut(&StudioEngine) -> bool,
    reports: &mut Vec<String>,
) {
    tick_with(
        engine,
        how_long,
        &mut |update| {
            if let StudioUpdate::Diagnostic(diagnostic) = update
                && diagnostic.kind == "serial"
            {
                reports.push(diagnostic.message.clone());
            }
        },
        done,
    );
}

/// An opener standing in for a slow driver: it counts its calls, and the
/// first one holds until the test releases it with its outcome. Later
/// calls open the capture at once.
#[cfg(feature = "serial")]
fn slow_first_opener(
    capture: &rustel_serial::CapturePort,
) -> (
    std::sync::Arc<rustel_runtime::serial_bridge::SerialOpenFn>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::mpsc::Sender<Result<(), String>>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let opened = capture.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let (release_tx, release_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let opener: Arc<rustel_runtime::serial_bridge::SerialOpenFn> =
        Arc::new(move |port: &str, _baud| {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                release_rx
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|_| "the test never released the open".to_string())??;
            }
            Ok(rustel_serial::SerialSender::with_port(
                Box::new(opened.clone()),
                port.to_string(),
            ))
        });
    (opener, calls, release_tx)
}

/// Stop and play again while a port is still opening, as a musician does
/// when a Bluetooth adapter takes its seconds: the new set adopts the open
/// already in the driver's hands, and only the new set's writes go through
/// it. Asking for the port a second time fails on an exclusive COM port
/// while the first open is pending, and strands one more thread per
/// restart on a wedged adapter.
#[cfg(feature = "serial")]
#[test]
fn a_restart_during_a_slow_serial_open_adopts_it_rather_than_opening_again() {
    use std::sync::atomic::Ordering;

    let _engine = one_engine();
    let capture = rustel_serial::CapturePort::new();
    let (opener, calls, release) = slow_first_opener(&capture);
    let mut engine = silent_engine();
    engine.set_serial_port_opener(opener);
    let mut reports = Vec::new();
    // The two sets write different notes, so the port shows whose writes
    // reached it.
    let first = "setCps(2); note(\"60 64\").s(\"sawtooth\").serial(115200, false, false, 'rustel-slow-port')";
    let second = "setCps(2); note(\"72 76\").s(\"sawtooth\").serial(115200, false, false, 'rustel-slow-port')";

    engine
        .evaluate_and_start(first, Language::Strudel)
        .expect("a playing score");
    tick_serial_for(
        &mut engine,
        Duration::from_secs(5),
        &mut |_| calls.load(Ordering::SeqCst) > 0,
        &mut reports,
    );
    // Long enough for the first set to hold writes of its own.
    tick_serial_for(
        &mut engine,
        Duration::from_millis(300),
        &mut |_| false,
        &mut reports,
    );
    let timeout = engine.stop_timeout();
    engine.stop(timeout);

    engine
        .evaluate_and_start(second, Language::Strudel)
        .expect("the restart");
    // Long enough for the restarted set to strike the port several times.
    tick_serial_for(
        &mut engine,
        Duration::from_millis(600),
        &mut |_| false,
        &mut reports,
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the restart asked the driver for the port a second time"
    );

    release.send(Ok(())).expect("the open gave up waiting");
    tick_serial_for(
        &mut engine,
        Duration::from_secs(5),
        &mut |_| !capture.writes().is_empty(),
        &mut reports,
    );
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    let writes = capture.writes();
    assert!(
        !writes.is_empty(),
        "the restarted set never wrote through the adopted open: {reports:?}"
    );
    let has = |bytes: &[u8], needle: &[u8]| bytes.windows(needle.len()).any(|at| at == needle);
    assert!(
        writes.iter().all(|(_, bytes)| has(bytes, b"note:7")),
        "a write held by the stopped set reached the port: {writes:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// A stop and a restart while a port is opening, and the open then
/// fails. The failure belongs to the stopped set. The new set opens the
/// port once more and plays through it.
#[cfg(feature = "serial")]
#[test]
fn a_restart_during_a_failing_serial_open_tries_the_port_again() {
    use std::sync::atomic::Ordering;

    let _engine = one_engine();
    let capture = rustel_serial::CapturePort::new();
    let (opener, calls, release) = slow_first_opener(&capture);
    let mut engine = silent_engine();
    engine.set_serial_port_opener(opener);
    let mut reports = Vec::new();
    let score =
        "setCps(2); note(\"60 64\").s(\"sawtooth\").serial(115200, false, false, 'rustel-bt-port')";

    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("a playing score");
    tick_serial_for(
        &mut engine,
        Duration::from_secs(5),
        &mut |_| calls.load(Ordering::SeqCst) > 0,
        &mut reports,
    );
    let timeout = engine.stop_timeout();
    engine.stop(timeout);

    engine
        .evaluate_and_start(score, Language::Strudel)
        .expect("the restart");
    tick_serial_for(
        &mut engine,
        Duration::from_millis(300),
        &mut |_| false,
        &mut reports,
    );
    release
        .send(Err(
            "could not open serial port \"rustel-bt-port\": semaphore timeout".into(),
        ))
        .expect("the open gave up waiting");
    tick_serial_for(
        &mut engine,
        Duration::from_secs(5),
        &mut |_| !capture.writes().is_empty(),
        &mut reports,
    );
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    assert!(
        !capture.writes().is_empty(),
        "the restarted set kept the stopped set's failure: {reports:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(
        reports
            .iter()
            .all(|report| !report.contains("semaphore timeout")),
        "the stopped set's failure was told to the new one: {reports:?}"
    );
}

/// Where the serial pins' scores write: a port the capture opener serves.
#[cfg(feature = "serial")]
const SERIAL_CAPTURE: &str = "serial(115200, true, false, 'capture')";

/// Route `.serial()` to a capture port, and return it.
#[cfg(feature = "serial")]
fn capture_serial(engine: &mut StudioEngine) -> rustel_serial::CapturePort {
    let capture = rustel_serial::CapturePort::new();
    let port = capture.clone();
    engine.set_serial_port_opener(std::sync::Arc::new(move |name: &str, _baud: u32| {
        Ok(rustel_serial::SerialSender::with_port(
            Box::new(port.clone()),
            name.to_string(),
        ))
    }));
    capture
}

/// Every write a capture port received: when, in Unix seconds, and the note
/// it carries. Without an `action` a write is strudel.cc's framing, the
/// `key:value` fields with no separator, so `note("60")` reads
/// `note:60s:sawtooth`.
#[cfg(feature = "serial")]
fn serial_notes(capture: &rustel_serial::CapturePort) -> Vec<(f64, f64)> {
    serial_notes_in(capture.writes())
}

#[cfg(feature = "serial")]
fn serial_notes_in(writes: Vec<(Instant, Vec<u8>)>) -> Vec<(f64, f64)> {
    writes
        .into_iter()
        .map(|(at, bytes)| {
            let text = String::from_utf8_lossy(&bytes);
            let digits: String = text
                .split_once("note:")
                .map(|(_, value)| value)
                .unwrap_or_default()
                .chars()
                .take_while(|character| character.is_ascii_digit() || *character == '.')
                .collect();
            let note = digits
                .parse()
                .unwrap_or_else(|_| panic!("a note in the write: {text:?}"));
            (unix_at(at), note)
        })
        .collect()
}

/// The serial side of a refused save: the old score's writes keep reaching
/// the port through the reload shield's window.
#[cfg(feature = "serial")]
#[test]
fn a_failed_reload_shield_still_writes_the_audible_generations_serial() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let capture = capture_serial(&mut engine);
    let mut reports = Vec::new();
    let refused = unix_at(refuse_a_save_mid_set(
        &mut engine,
        &eight_a_cycle(LOW, SERIAL_CAPTURE),
        &mut |engine, how_long| tick_serial_for(engine, how_long, &mut |_| false, &mut reports),
    ));
    let past: Vec<f64> = serial_notes(&capture)
        .iter()
        .map(|(at, _)| at - refused)
        .collect();
    assert_the_shielded_window_sounds(&format!("serial writes (reports: {reports:?})"), &past);
}

/// A fired rewind cuts the outgoing score at its line, and the serial
/// writes its shield held past the line go with it.
#[cfg(feature = "serial")]
#[test]
fn a_launch_shield_never_writes_serial_past_its_takeover_line() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let schedule = CapturedSchedule::default();
    let port = ScheduledCapture {
        capture: rustel_serial::CapturePort::new(),
        schedule: schedule.clone(),
    };
    engine.set_serial_port_opener(std::sync::Arc::new(move |name: &str, _baud: u32| {
        Ok(rustel_serial::SerialSender::with_port(
            Box::new(port.clone()),
            name.to_string(),
        ))
    }));
    let mut reports = Vec::new();
    launch_a_rewind_mid_set(
        &mut engine,
        &eight_a_cycle(LOW, SERIAL_CAPTURE),
        &eight_a_cycle(HIGH, SERIAL_CAPTURE),
        &mut |engine, how_long| tick_serial_for(engine, how_long, &mut |_| false, &mut reports),
    );
    // Queue deadlines keep the takeover separate from thread scheduling.
    // Both scores have the same serial latency, which cancels in this check.
    // A takeover cannot recall writes that steady drains already queued.
    let writes = serial_notes_in(schedule.messages());
    assert_nothing_outgoing_past(
        &format!(
            "serial writes due (reports: {reports:?}, maximum receipt delay: {:?})",
            schedule.max_receipt_delay()
        ),
        &onsets_where(&writes, outgoing),
        &onsets_where(&writes, replacing),
        PAST_THE_LINE,
    );
}

/// A score striking `notes` on MIDI, OSC and serial, eight a cycle, after
/// `prelude`.
#[cfg(all(feature = "osc", feature = "serial"))]
fn on_every_output(prelude: &str, notes: &str, osc_port: u16) -> String {
    format!(
        "{prelude}setCps(1); stack(note(\"{notes}\").s(\"sawtooth\").midi('capture'), \
         note(\"{notes}\").s(\"sawtooth\").osc({osc_port}), \
         note(\"{notes}\").s(\"sawtooth\").{SERIAL_CAPTURE})"
    )
}

#[cfg(feature = "serial")]
struct CapturedDeadline {
    due: Instant,
    received: Instant,
    bytes: Vec<u8>,
}

#[cfg(feature = "serial")]
#[derive(Clone, Default)]
struct CapturedSchedule(std::sync::Arc<std::sync::Mutex<Vec<CapturedDeadline>>>);

#[cfg(feature = "serial")]
impl CapturedSchedule {
    fn record(&self, due: Instant, bytes: &[u8]) {
        let received = Instant::now();
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(CapturedDeadline {
                due,
                received,
                bytes: bytes.to_vec(),
            });
    }

    fn messages(&self) -> Vec<(Instant, Vec<u8>)> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .map(|message| (message.due, message.bytes.clone()))
            .collect()
    }

    fn max_receipt_delay(&self) -> Duration {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .map(|message| message.received.saturating_duration_since(message.due))
            .max()
            .unwrap_or_default()
    }
}

#[cfg(feature = "serial")]
#[derive(Clone)]
struct ScheduledCapture<C> {
    capture: C,
    schedule: CapturedSchedule,
}

#[cfg(all(feature = "osc", feature = "serial"))]
impl rustel_midi::MidiPort for ScheduledCapture<rustel_midi::CapturePort> {
    fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        rustel_midi::MidiPort::send(&mut self.capture, bytes)
    }

    fn send_scheduled(&mut self, due: Instant, bytes: &[u8]) -> Result<(), String> {
        self.send(bytes)?;
        self.schedule.record(due, bytes);
        Ok(())
    }
}

#[cfg(feature = "serial")]
impl rustel_serial::SerialPort for ScheduledCapture<rustel_serial::CapturePort> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        rustel_serial::SerialPort::write(&mut self.capture, bytes)
    }

    fn write_scheduled(&mut self, due: Instant, bytes: &[u8]) -> Result<(), String> {
        self.write(bytes)?;
        self.schedule.record(due, bytes);
        Ok(())
    }
}

/// Every external port a pin reads, and what reached each.
#[cfg(all(feature = "osc", feature = "serial"))]
struct Ports {
    osc: std::net::UdpSocket,
    osc_port: u16,
    bundles: Vec<(f64, f64, f64)>,
    midi: rustel_midi::CapturePort,
    midi_schedule: CapturedSchedule,
    serial_schedule: CapturedSchedule,
    /// When each tick handed control back.
    ticks: Vec<Instant>,
}

#[cfg(all(feature = "osc", feature = "serial"))]
impl Ports {
    fn open(engine: &mut StudioEngine) -> Self {
        let (osc, osc_port) = loopback_osc();
        let midi = rustel_midi::CapturePort::new();
        let serial = rustel_serial::CapturePort::new();
        let midi_schedule = CapturedSchedule::default();
        let serial_schedule = CapturedSchedule::default();
        let midi_port = ScheduledCapture {
            capture: midi.clone(),
            schedule: midi_schedule.clone(),
        };
        engine.set_midi_port_opener(std::sync::Arc::new(move |name: &str| {
            Ok(rustel_midi::MidiSender::with_port(
                Box::new(midi_port.clone()),
                name.to_string(),
            ))
        }));
        let serial_port = ScheduledCapture {
            capture: serial.clone(),
            schedule: serial_schedule.clone(),
        };
        engine.set_serial_port_opener(std::sync::Arc::new(move |name: &str, _baud: u32| {
            Ok(rustel_serial::SerialSender::with_port(
                Box::new(serial_port.clone()),
                name.to_string(),
            ))
        }));
        Self {
            osc,
            osc_port,
            bundles: Vec::new(),
            midi,
            midi_schedule,
            serial_schedule,
            ticks: Vec::new(),
        }
    }

    fn score(&self, prelude: &str, notes: &str) -> String {
        on_every_output(prelude, notes, self.osc_port)
    }

    /// Tick for `how_long`, reading the OSC port after every tick.
    fn tick(&mut self, engine: &mut StudioEngine, how_long: Duration) {
        tick_for(engine, how_long, &mut || {
            self.ticks.push(Instant::now());
            drain_osc(&self.osc, &mut self.bundles);
        });
    }

    /// Read the OSC port once the set has stopped, after the serial writes
    /// still queued have had their latency.
    fn settle(&mut self) {
        std::thread::sleep(rustel_serial::SERIAL_LATENCY * 2);
        drain_osc(&self.osc, &mut self.bundles);
    }

    /// When the engine got control back from its longest tick, in Unix
    /// seconds.
    fn resumed_after_the_longest_tick(&self) -> f64 {
        self.ticks
            .windows(2)
            .max_by_key(|pair| pair[1] - pair[0])
            .map(|pair| unix_at(pair[1]))
            .expect("the engine ticked")
    }

    /// Queue deadlines and OSC timetags describe the score's schedule.
    /// Port receipt times also include delay from the thread scheduler.
    fn onsets(&self) -> [(&'static str, Vec<(f64, f64)>); 3] {
        let latency = rustel_serial::SERIAL_LATENCY.as_secs_f64();
        let midi = note_ons_in(self.midi_schedule.messages());
        let serial = serial_notes_in(self.serial_schedule.messages());
        [
            ("note-ons", midi),
            (
                "bundles",
                self.bundles
                    .iter()
                    .map(|(_, due, note)| (*due, *note))
                    .collect(),
            ),
            (
                "serial writes",
                serial
                    .into_iter()
                    .map(|(at, note)| (at - latency, note))
                    .collect(),
            ),
        ]
    }

    fn receipt_delays(&self) -> String {
        format!(
            "maximum receipt delay: MIDI {:?}, serial {:?}",
            self.midi_schedule.max_receipt_delay(),
            self.serial_schedule.max_receipt_delay()
        )
    }

    /// On every port, both scores keep the grid.
    fn assert_every_score_keeps_the_grid(&self) {
        for (what, onsets) in self.onsets() {
            for (score, keep) in [
                ("outgoing", outgoing as fn(f64) -> bool),
                ("replacing", replacing),
            ] {
                assert_on_the_grid(
                    &format!("{score} {what} due ({})", self.receipt_delays()),
                    &onsets_where(&onsets, keep),
                );
            }
        }
    }

    /// On every port, no onset of the outgoing score comes after the
    /// replacing score's first by more than the grid's half step.
    fn assert_nothing_outgoing_after_the_replacement(&self) {
        for (what, onsets) in self.onsets() {
            assert_nothing_outgoing_past(
                &format!("{what} due ({})", self.receipt_delays()),
                &onsets_where(&onsets, outgoing),
                &onsets_where(&onsets, replacing),
                HALF_STEP,
            );
        }
    }
}

/// A save that takes a second installs a replacement: the old score's MIDI
/// keeps time through the evaluation up to the takeover, its held OSC and
/// serial go out on time or not at all, and no outgoing onset comes after
/// the replacement's first.
#[cfg(all(feature = "osc", feature = "serial"))]
#[test]
fn a_slow_successful_edit_hands_over_every_output_on_time() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let mut ports = Ports::open(&mut engine);
    engine
        .evaluate_and_start(&ports.score("", LOW), Language::Strudel)
        .expect("a playing score");
    ports.tick(&mut engine, Duration::from_millis(2_500));
    let edited = unix_now();
    engine
        .evaluate(&ports.score(A_SLOW_SECOND, HIGH), Language::Strudel)
        .expect("the slow edit installs");
    ports.tick(&mut engine, Duration::from_millis(2_500));
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    ports.settle();

    // Eight notes a cycle: one onset every 125 ms, from the outgoing score
    // until the takeover and from the replacement after it.
    let ons = note_ons(&ports.midi);
    let first_new = onsets_where(&ons, replacing)
        .into_iter()
        .reduce(f64::min)
        .expect("the replacement reached the MIDI port");
    let mut heard: Vec<f64> = ons
        .iter()
        .map(|(at, _)| at - edited)
        .filter(|past| (0.3..=first_new - edited).contains(past))
        .collect();
    heard.sort_by(f64::total_cmp);
    for pair in heard.windows(2) {
        assert!(
            pair[1] - pair[0] < SHIELDED_SILENCE,
            "the MIDI port went silent for {:.3}s while the evaluation ran: {heard:.3?} ({})",
            pair[1] - pair[0],
            ports.receipt_delays()
        );
    }
    ports.assert_every_score_keeps_the_grid();
    ports.assert_nothing_outgoing_after_the_replacement();
}

/// A save that installs at once takes over while the outgoing score has OSC
/// bundles and serial writes out that nothing can recall: on every port each
/// onset goes out once, and none is missing where the scores change.
#[cfg(all(feature = "osc", feature = "serial"))]
#[test]
fn a_fast_edit_sends_each_onset_once_on_every_output() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let mut ports = Ports::open(&mut engine);
    engine
        .evaluate_and_start(&ports.score("", LOW), Language::Strudel)
        .expect("a playing score");
    ports.tick(&mut engine, Duration::from_millis(2_500));
    let edited = unix_now();
    engine
        .evaluate(&ports.score("", HIGH), Language::Strudel)
        .expect("the edit installs");
    ports.tick(&mut engine, Duration::from_millis(2_500));
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    ports.settle();

    ports.assert_every_score_keeps_the_grid();
    ports.assert_nothing_outgoing_after_the_replacement();
    for (what, onsets) in ports.onsets() {
        // Both scores strike the same grid: an onset sent by both is two
        // onsets on one step.
        let mut due: Vec<f64> = onsets.iter().map(|(at, _)| *at).collect();
        assert_on_the_grid(&format!("{what} of the two scores due"), &due);
        // One onset every 125 ms through the second after the edit.
        due.retain(|at| (0.0..=1.0).contains(&(at - edited)));
        due.sort_by(f64::total_cmp);
        for pair in due.windows(2) {
            assert!(
                pair[1] - pair[0] < 3.0 * HALF_STEP,
                "{what} missed a step {:.3}s past the edit ({})",
                pair[0] - edited,
                ports.receipt_delays()
            );
        }
        assert!(
            due.len() >= 7,
            "{what} due in the second past the edit: {due:.3?}"
        );
    }
}

/// A rewind whose save outlasts its line: the pre-armed cut retires the
/// outgoing score there. No port receives an onset due between the line's
/// steady bleed and the engine's return from the evaluation.
#[cfg(all(feature = "osc", feature = "serial"))]
fn assert_a_slow_rewind_leaves_its_line_silent(refused: bool) {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let mut ports = Ports::open(&mut engine);
    let launched = if refused {
        format!("{A_SLOW_SECOND}throw new Error('refused')")
    } else {
        ports.score(A_SLOW_SECOND, HIGH)
    };
    let score = ports.score("", LOW);
    let line = launch_a_rewind_mid_set(&mut engine, &score, &launched, &mut |engine, how_long| {
        ports.tick(engine, how_long)
    });
    ports.settle();
    assert_eq!(
        engine
            .take_launch_outcome()
            .expect("the rewind fired")
            .is_err(),
        refused,
        "the rewind's save was refused: {refused}"
    );

    let resumed = ports.resumed_after_the_longest_tick() - line;
    for (what, onsets) in ports.onsets() {
        let heard: Vec<f64> = onsets_where(&onsets, outgoing)
            .into_iter()
            .map(|at| at - line)
            .filter(|past| *past > PAST_THE_LINE && *past < resumed)
            .collect();
        assert!(
            heard.is_empty(),
            "the outgoing score's {what} were due {heard:.3?}s past the line it was cut at, \
             before the engine returned {resumed:.3}s past it ({})",
            ports.receipt_delays()
        );
    }
    ports.assert_every_score_keeps_the_grid();
}

#[cfg(all(feature = "osc", feature = "serial"))]
#[test]
fn a_slow_failed_rewind_past_its_line_sends_nothing_the_shield_held() {
    assert_a_slow_rewind_leaves_its_line_silent(true);
}

#[cfg(all(feature = "osc", feature = "serial"))]
#[test]
fn a_slow_successful_rewind_past_its_line_sends_nothing_the_shield_held() {
    assert_a_slow_rewind_leaves_its_line_silent(false);
}

/// A Stop while a save is still evaluating hushes the set: no MIDI of the
/// outgoing score starts after the hush, and nothing the reload shield held
/// reaches a port in the next set.
#[cfg(all(feature = "osc", feature = "serial"))]
#[test]
fn a_stop_during_a_slow_evaluation_sends_nothing_the_shield_held() {
    let _engine = one_engine();
    let mut engine = silent_engine();
    let mut ports = Ports::open(&mut engine);
    engine
        .evaluate_and_start(&ports.score("", LOW), Language::Strudel)
        .expect("a playing score");
    ports.tick(&mut engine, Duration::from_millis(2_500));

    // A save that runs until the performer stops it, a second in: by then
    // the shield holds onsets both before and after the stop.
    let stop = engine.stop_handle();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        stop.request_stop();
    });
    let error = engine
        .evaluate("while (true) {}", Language::Strudel)
        .expect_err("the stop cancels the save");
    let stopped = unix_now();
    stopper.join().expect("the stop was asked for");
    assert_eq!(error.kind(), "cancelled");
    let settling = Instant::now();
    while settling.elapsed() < Duration::from_millis(1_500) {
        let tick = engine.tick(accepted_update).expect("a stopping tick");
        if !matches!(tick, StudioTick::Stopping) {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    ports.settle();

    // The next set, long enough for its clock to pass every onset the last
    // one held.
    let restarted = unix_now();
    engine
        .evaluate_and_start(&ports.score("", HIGH), Language::Strudel)
        .expect("the next set plays");
    ports.tick(&mut engine, Duration::from_millis(4_500));
    let timeout = engine.stop_timeout();
    engine.stop(timeout);
    ports.settle();

    let late_ons: Vec<f64> = onsets_where(&note_ons(&ports.midi), outgoing)
        .into_iter()
        .map(|at| at - stopped)
        .filter(|past| *past > HALF_STEP)
        .collect();
    assert!(
        late_ons.is_empty(),
        "outgoing note-ons started {late_ons:.3?}s after the stop"
    );
    for (what, onsets) in ports.onsets() {
        let carried: Vec<f64> = onsets_where(&onsets, outgoing)
            .into_iter()
            .map(|at| at - restarted)
            .filter(|past| *past >= 0.0)
            .collect();
        assert!(
            carried.is_empty(),
            "the next set carried the stopped one's {what}, due {carried:.3?}s after it began"
        );
    }
}

/// A refused score still consumes its rewind. A refused score installs
/// nothing, so a flag left standing would rewind the next save and play
/// it from its beginning.
#[test]
fn a_refused_rewind_does_not_rewind_the_next_save() {
    let _engine = one_engine();
    let mut engine = StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        ..StudioConfig::default()
    })
    .expect("engine");
    engine
        .evaluate_guarded("setcps(1); $: pure('a')", Language::Strudel, || false)
        .expect("a score to replace");

    // The worker plants the flag just before calling in, exactly as a
    // rewinding evaluate asks.
    engine.plant_from_zero_for_test();
    let error = engine
        .evaluate_guarded("note(", Language::Strudel, || false)
        .expect_err("the refused score");
    assert_eq!(error.kind(), "evaluation");

    // The next save joins the cycle that the count is in. Cycle zero would
    // mean that an unrelated typo rewound it.
    engine
        .evaluate_guarded("setcps(1); $: pure('b')", Language::Strudel, || false)
        .expect("the next save");
    let joined = engine
        .requery_takeover_cycle_for_test()
        .expect("a continuous replacement names its takeover");
    assert!(
        joined.abs() > 1e-9,
        "the next save joined the cycle at {joined}, not its beginning"
    );
}

#[test]
fn rejected_piano_tripwire_output_is_retired_before_the_next_launch() {
    let _engine = one_engine();
    let mut engine = StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..Default::default()
    })
    .expect("studio");
    engine.prepare_piano().expect("piano output");
    let rejected_stream = engine.device_report().unwrap().stream_id;

    rustel_audio::tripwire::audio_scope(|| {
        let allocation = vec![1_u8; 8];
        std::hint::black_box(allocation);
    });
    let error = engine
        .evaluate_and_start("silence", Language::Strudel)
        .expect_err("the contaminated output must be refused");
    assert!(format!("{error:?}").contains("prior violation"));
    assert!(
        engine.device_report().is_none(),
        "a rejected piano stream must not be reused"
    );
    assert!(!engine.is_playing());

    engine
        .evaluate_and_start("silence", Language::Strudel)
        .expect("a fresh output can launch the next score");
    let fresh = engine.device_report().expect("fresh output");
    assert_ne!(fresh.stream_id, rejected_stream);
    assert_eq!(fresh.callback_allocations, 0);
    assert_eq!(fresh.callback_frees, 0);
    engine.stop(Duration::from_millis(500));
}

#[test]
fn piano_direct_output_survives_invalid_score_and_is_adopted_by_valid_score() {
    let _engine = one_engine();
    let mut engine = StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..Default::default()
    })
    .unwrap();
    engine.set_piano_settings(rustel_studio::PianoSound::Triangle, 130);
    let before = engine.snapshot();
    engine.piano_note_on(0, 60, 100).unwrap();
    engine.piano_note_on(4, 64, 100).unwrap();
    let stream = engine.device_report().unwrap().stream_id;
    let deadline = Instant::now() + Duration::from_secs(2);
    while engine
        .device_report()
        .unwrap()
        .realtime_pressure
        .active_voices
        < 2
    {
        assert!(Instant::now() < deadline, "direct piano did not sound");
        engine.idle_turn(accepted_update);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!engine.is_playing());
    assert_eq!(engine.snapshot().cycle, before.cycle);
    assert_eq!(engine.generation(), before.session_generation);
    assert!(
        engine
            .evaluate_and_start("note(", Language::Strudel)
            .is_err()
    );
    assert_eq!(engine.device_report().unwrap().stream_id, stream);
    assert!(!engine.is_playing());
    assert_eq!(engine.snapshot().cycle, before.cycle);
    assert!(
        engine
            .device_report()
            .unwrap()
            .realtime_pressure
            .active_voices
            >= 2
    );
    engine
        .evaluate_and_start("silence", Language::Strudel)
        .expect("valid score starts");
    assert!(engine.is_playing());
    assert_eq!(
        engine.device_report().unwrap().stream_id,
        stream,
        "score adopts the same callback instead of opening another output"
    );
    engine.tick(accepted_update).unwrap();
    assert!(
        engine
            .device_report()
            .unwrap()
            .realtime_pressure
            .active_voices
            >= 2,
        "starting a score must preserve independently held keys"
    );
    engine.stop_piano();
    assert!(engine.is_playing(), "helper exit does not stop the score");
    engine.stop(Duration::from_millis(500));
}

/// A stop parks the output with its stream open, and the next start adopts
/// the same stream. Closing a stream and opening one again make their own
/// click on some hosts, even from silence.
#[test]
fn a_stop_parks_the_output_and_the_next_start_adopts_the_same_stream() {
    let _engine = one_engine();
    let mut engine = StudioEngine::new(StudioConfig {
        output: Some("silent".into()),
        poll_interval: Duration::from_millis(2),
        ..Default::default()
    })
    .unwrap();
    engine
        .evaluate_and_start("note(36).s('sine').slow(16)", Language::Strudel)
        .expect("the first score starts");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        engine.tick(accepted_update).unwrap();
        if engine.master_bus().take_levels().peak > 0.01
            && engine
                .device_report()
                .unwrap()
                .realtime_pressure
                .active_voices
                > 0
        {
            break;
        }
        assert!(Instant::now() < deadline, "the first score did not sound");
        std::thread::sleep(Duration::from_millis(2));
    }
    let stream = engine.device_report().unwrap().stream_id;
    let stop = engine
        .stop(Duration::from_millis(500))
        .expect("the stop is acknowledged");
    assert!(stop.acknowledged);
    assert!(!engine.is_playing());
    let deadline = Instant::now() + Duration::from_secs(2);
    let parked = loop {
        let report = engine.device_report().expect("the output stays parked");
        if report.realtime_pressure.active_voices == 0 {
            break report;
        }
        assert!(
            Instant::now() < deadline,
            "the parked output still has voices"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(parked.stream_id, stream);
    assert!(
        engine
            .evaluate_and_start("note(", Language::Strudel)
            .is_err()
    );
    assert!(!engine.is_playing());
    let parked = engine.device_report().unwrap();
    assert_eq!(parked.stream_id, stream);
    assert!(
        parked.stop_acknowledged,
        "a failed start leaves the output stopped"
    );
    engine
        .evaluate_and_start("note(48).s('sine').slow(16)", Language::Strudel)
        .expect("the next score starts");
    assert!(engine.is_playing());
    let adopted = engine.device_report().unwrap();
    assert_eq!(
        adopted.stream_id, stream,
        "the next start adopts the parked stream instead of opening one"
    );
    assert!(
        !adopted.stop_acknowledged,
        "the adopted stream is cleared to sound again"
    );
    engine.master_bus().take_levels();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        engine.tick(accepted_update).unwrap();
        if engine.master_bus().take_levels().peak > 0.01 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the adopted stream did not sound"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        engine
            .stop(Duration::from_millis(500))
            .unwrap()
            .acknowledged
    );
}

fn piano_worker_snapshot(
    worker: &StudioWorker,
    ready: impl Fn(&StudioSnapshot) -> bool,
) -> Box<StudioSnapshot> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match worker.try_recv_control() {
            Ok(StudioControlEvent::Snapshot(snapshot)) if ready(&snapshot) => return snapshot,
            Ok(StudioControlEvent::Evaluation(outcome)) => {
                outcome.result.expect("score starts");
            }
            Ok(StudioControlEvent::Stopped(_)) => panic!("output closed before the final stop"),
            Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
            Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "piano playback snapshot timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn piano_over_playback_tail_stops(immediate: bool) {
    let _engine = one_engine();
    let mut worker = StudioWorker::spawn(
        StudioConfig {
            output: Some("silent".into()),
            poll_interval: Duration::from_millis(2),
            ..Default::default()
        },
        #[cfg(feature = "hydra")]
        rustel_runtime::hydra::HydraBridge::new(),
    )
    .expect("worker");
    assert!(worker.try_configure_piano(rustel_studio::PianoSound::Triangle, 130, false));
    worker
        .try_evaluate(
            1,
            1,
            "note(36).s('sine').slow(1)".into(),
            Language::Strudel,
            Launch::Now,
            false,
        )
        .expect("score queued");
    let sounding = piano_worker_snapshot(&worker, |snapshot| {
        snapshot
            .pressure
            .as_ref()
            .is_some_and(|pressure| pressure.device.realtime_pressure.active_voices == 1)
    });
    let stream = sounding
        .pressure
        .as_ref()
        .expect("the wait confirmed the pressure")
        .device
        .stream_id;

    // The real producer has already scheduled a long score. Piano must sound
    // on its callback without waiting for that score's next onset.
    assert!(worker.try_piano_note_on(0, 60, 100));
    let chord = piano_worker_snapshot(&worker, |snapshot| {
        snapshot
            .pressure
            .as_ref()
            .is_some_and(|pressure| pressure.device.realtime_pressure.active_voices == 2)
    });
    assert_eq!(
        chord
            .pressure
            .as_ref()
            .expect("the wait confirmed the pressure")
            .device
            .stream_id,
        stream
    );
    assert!(chord.playing);

    worker.request_stop();
    let draining = piano_worker_snapshot(&worker, |snapshot| snapshot.stopping);
    assert!(worker.try_piano_note_on(4, 64, 100));
    let detached = piano_worker_snapshot(&worker, |snapshot| !snapshot.playing);
    assert_eq!(detached.cycle, draining.cycle);
    let still_detached = piano_worker_snapshot(&worker, |snapshot| !snapshot.playing);
    assert_eq!(still_detached.cycle, draining.cycle);

    // Both a fresh Ctrl-. and a second, immediate Ctrl-. must acknowledge
    // the actual device, even though the score no longer owns that device.
    if immediate {
        worker.force_stop();
    } else {
        worker.request_stop();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match worker.try_recv_control() {
            Ok(StudioControlEvent::Stopped(stop)) => {
                assert!(stop.acknowledged);
                assert!(
                    stop.report.stop_acknowledged,
                    "must stop the actual callback"
                );
                assert_eq!(stop.report.stream_id, stream);
                break;
            }
            Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
            Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "piano Stop was not acknowledged");
        std::thread::sleep(Duration::from_millis(2));
    }
    let stopped = piano_worker_snapshot(&worker, |snapshot| !snapshot.playing);
    assert!(!stopped.stopping);
    assert_eq!(stopped.cycle, draining.cycle);
    worker
        .try_evaluate(
            2,
            2,
            "note(36).s('sine').slow(64)".into(),
            Language::Strudel,
            Launch::Now,
            false,
        )
        .expect("restart queued");
    let restarted = piano_worker_snapshot(&worker, |snapshot| {
        snapshot
            .pressure
            .as_ref()
            .is_some_and(|pressure| pressure.device.realtime_pressure.active_voices == 1)
    });
    assert!(restarted.playing);
    assert_eq!(
        restarted
            .pressure
            .expect("the wait confirmed the pressure")
            .device
            .stream_id,
        stream,
        "the restart adopts the parked stream instead of opening one"
    );
    worker.shutdown();
}

#[test]
fn piano_over_playback_tail_acknowledges_stop() {
    piano_over_playback_tail_stops(false);
}

#[test]
fn piano_over_playback_tail_acknowledges_immediate_stop() {
    piano_over_playback_tail_stops(true);
}

/// A Stop parks the output with the copy of a plugin lane, and a new output
/// right before the next start closes it, as the refresh of the Linux
/// default output does at each start. The copy goes home, and the start
/// takes it with no build and no dry note, in each mode. A park slower than
/// SEAM_WAIT holds an async start that long at most: the notes before the
/// copy is home play dry, and each note after plays through the copy. The
/// first window of a new buffer size waits by the load mode of now, also
/// with no edit since the mode changed. An edit or the arm of a launch ends
/// the wait of a start at once. A copy with an echo plays its echo out
/// while the output is stopped, so no old echo sounds under the first note
/// of the next start, on the parked output and on a new output.
#[cfg(feature = "vst")]
#[test]
fn a_new_default_output_after_a_stop_keeps_the_plugin_copies() {
    use rustel_runtime::vst;
    use rustel_studio::settings::LoadMode;
    let _engine = one_engine();
    let copies = || -> usize {
        let plugins = vst::host().plugins();
        plugins.iter().map(|plugin| plugin.running).sum()
    };
    // The peak of the output over `window` ms of play.
    let peak_of = |engine: &mut StudioEngine, window: u64| {
        let master = engine.master_bus();
        master.take_levels();
        let mut peak = 0.0_f32;
        tick_for(engine, Duration::from_millis(window), &mut || {
            peak = peak.max(master.take_levels().peak);
        });
        peak
    };
    // Plays until an engine holds the copy of the lane.
    let take_copy = |engine: &mut StudioEngine| {
        let started = Instant::now();
        while !vst::engine_holds_unkept(&[]) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the plugin did not take the lane"
            );
            tick_for(engine, Duration::from_millis(20), &mut || {});
        }
    };
    let lane = |gain: &str| {
        format!("$: note('c3').s('sine').vst('rustel fixture', {{ gain: {gain} }}).fast(16)")
    };
    // The plugin thread reads a variable of the process when it builds the
    // fixture.
    let no_plugin_work = || vst::host().wait_idle();
    // Each copy of the loop writes a line to a mark file at its end, so an
    // end at the close shows.
    let marks = tempfile::tempdir().expect("mark folder");
    let ends = marks.path().join("ends");
    let lines = || {
        let marked = std::fs::read_to_string(&ends).unwrap_or_default();
        marked.lines().count()
    };
    no_plugin_work();
    // SAFETY: one engine test runs at a time, and the plugin thread has no
    // work. So no other thread of this process reads a variable now.
    unsafe { std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends) };
    for mode in [LoadMode::Wait, LoadMode::Async] {
        let _plugins = fixture_plugins();
        let mut engine = silent_engine();
        engine.master_bus().set_load_mode(mode);
        engine
            .evaluate_and_start(&lane("0"), Language::Strudel)
            .expect("a start");
        take_copy(&mut engine);
        // The load of the plugin made a copy of each class and ended it,
        // each with its line.
        no_plugin_work();
        let (running, ended) = (copies(), lines());
        // A stop parks the output only when its callback confirms the stop
        // in time, so a slow machine needs the full stop time.
        let _ = engine.stop(engine.stop_timeout());
        engine.set_output_device("silent").expect("a new output");
        engine
            .evaluate_and_start(&lane("0"), Language::Strudel)
            .expect("a start");
        assert_eq!(peak_of(&mut engine, 1_200), 0.0, "a dry note: {mode:?}");
        assert_eq!(
            (copies(), lines()),
            (running, ended),
            "a new output built a copy: {mode:?}"
        );
        engine.stop(Duration::from_millis(200)).expect("stop");
        drop(engine);
        no_plugin_work();
    }
    no_plugin_work();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV) };

    // A park slower than SEAM_WAIT, in the async mode. Each setActive call
    // of the copy sleeps 400 ms, and the output closes right after the Stop,
    // before the copy is quiet for its quiet time. So the park turns the
    // copy off and on, 800 ms. The host reads no preset file in that time.
    // The start waits SEAM_WAIT at most: its first notes play dry, and each
    // note after the copy is home plays at 0.5. The start has no pre-roll
    // here, so the time to its first note is the time of its wait.
    let _plugins = fixture_plugins();
    let presets = tempfile::tempdir().expect("preset folder");
    let host = vst::host();
    host.set_preset_folder(presets.path().to_path_buf());
    // The first ask arms the read of the folders, and the wait sees its end.
    host.presets(rustel_vst3_fixture::NAME);
    no_plugin_work();
    // SAFETY: as above.
    unsafe { std::env::set_var(rustel_vst3_fixture::SLOW_ACTIVATE_ENV, "400") };
    let mut engine = silent_engine_with(StudioConfig {
        start_preroll: Duration::ZERO,
        ..StudioConfig::default()
    });
    engine.master_bus().set_load_mode(LoadMode::Async);
    engine
        .evaluate_and_start(&lane("0.5"), Language::Strudel)
        .expect("a start");
    let (mut dry, started) = (0.0_f32, Instant::now());
    while !vst::engine_holds_unkept(&[]) {
        dry = dry.max(peak_of(&mut engine, 20));
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take the lane"
        );
    }
    assert!(dry > 0.05, "no dry note while the copy turns on");
    peak_of(&mut engine, 300);
    let through = peak_of(&mut engine, 600);
    assert!(
        (through / dry - 0.5).abs() < 0.1,
        "the gain of the copy: {through} of {dry}"
    );
    let _ = engine.stop(engine.stop_timeout());
    engine.set_output_device("silent").expect("a new output");
    engine
        .evaluate_and_start(&lane("0.5"), Language::Strudel)
        .expect("a start");
    let started = Instant::now();
    let (heard, mut first) = loop {
        let peak = peak_of(&mut engine, 10);
        if peak > 0.05 {
            break (started.elapsed(), peak);
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the start did not sound"
        );
    };
    first = first.max(peak_of(&mut engine, 80));
    // The wait of the start began in the call of the start.
    let held = rustel_runtime::SEAM_WAIT - Duration::from_millis(30);
    assert!(heard >= held, "the first note {heard:?} after the start");
    assert!(first > 0.75 * dry, "the first note: {first} of {dry}");
    take_copy(&mut engine);
    peak_of(&mut engine, 300);
    let through = peak_of(&mut engine, 600);
    assert!(
        (through / dry - 0.5).abs() < 0.1,
        "a note after the copy came home: {through} of {dry}"
    );
    assert_eq!(copies(), 1, "a new output built a copy");
    // A new buffer size closes the output while the lane plays. No edit set
    // the load mode, and the first window of the new output still waits by
    // it: SEAM_WAIT at most, so the notes before the copy is home play dry.
    engine
        .set_output_buffer_frames(Some(256))
        .expect("a new buffer size");
    let (mut early, started) = (0.0_f32, Instant::now());
    while !vst::engine_holds_unkept(&[]) {
        early = early.max(peak_of(&mut engine, 20));
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the copy did not come home"
        );
    }
    assert!(
        early > 0.75 * dry,
        "a note before the copy: {early} of {dry}"
    );
    // An edit or the arm of a launch in the wait of a start ends the wait:
    // the start goes on at once, and cycle zero stays where it is.
    let edit = lane("0.5").replace("c3", "d3");
    // The time of cycle zero on the clock of the output.
    let cycle_zero = |engine: &mut StudioEngine| {
        let snapshot = engine.snapshot();
        snapshot.device_time - snapshot.cycle / snapshot.cps
    };
    for launch in [false, true] {
        take_copy(&mut engine);
        peak_of(&mut engine, 300);
        let _ = engine.stop(engine.stop_timeout());
        engine.set_output_device("silent").expect("a new output");
        engine
            .evaluate_and_start(&lane("0.5"), Language::Strudel)
            .expect("a start");
        let anchor = cycle_zero(&mut engine);
        if launch {
            engine
                .arm_launch(&edit, Language::Strudel, 1.0, false)
                .expect("a launch");
        } else {
            engine.evaluate(&edit, Language::Strudel).expect("an edit");
        }
        // A turn of a held start runs no step.
        let turn = engine.tick(accepted_update).expect("a turn");
        assert!(
            matches!(turn, StudioTick::Running { step: Some(_), .. }),
            "the start still waits: launch {launch}"
        );
        assert!(
            (cycle_zero(&mut engine) - anchor).abs() < 1e-3,
            "cycle zero moved: launch {launch}"
        );
    }
    engine.stop(Duration::from_millis(200)).expect("stop");
    drop(engine);
    no_plugin_work();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::SLOW_ACTIVATE_ENV) };

    // A copy with an echo of 500 ms plays its first note at gain 1, and a
    // Stop comes before the echo. The stopped output plays the echo out with
    // no sound. The same lane at gain 0 starts 1.5 s later: no old echo
    // sounds under its first note, on the parked output and on a new output.
    let _plugins = fixture_plugins();
    // SAFETY: as above.
    unsafe { std::env::set_var(rustel_vst3_fixture::ECHO_ENV, "500") };
    let mut engine = silent_engine();
    engine.master_bus().set_load_mode(LoadMode::Wait);
    engine
        .evaluate_and_start(&lane("1"), Language::Strudel)
        .expect("a start");
    take_copy(&mut engine);
    let _ = engine.stop(engine.stop_timeout());
    // The copy read the variable at its build.
    no_plugin_work();
    // SAFETY: as above.
    unsafe { std::env::remove_var(rustel_vst3_fixture::ECHO_ENV) };
    for new_output in [false, true] {
        engine
            .evaluate_and_start(&lane("1"), Language::Strudel)
            .expect("a start");
        let started = Instant::now();
        while peak_of(&mut engine, 10) < 0.05 {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the note did not sound"
            );
        }
        let _ = engine.stop(engine.stop_timeout());
        std::thread::sleep(Duration::from_millis(1_500));
        if new_output {
            engine.set_output_device("silent").expect("a new output");
        }
        engine
            .evaluate_and_start(&lane("0"), Language::Strudel)
            .expect("a start");
        // The first turn takes the levels the parked output kept from the
        // note before the Stop. Cycle zero comes later.
        peak_of(&mut engine, 1);
        assert_eq!(
            peak_of(&mut engine, 1_200),
            0.0,
            "an old echo: new output {new_output}"
        );
        engine.stop(Duration::from_millis(200)).expect("stop");
    }
    assert_eq!(copies(), 1, "the copy with the echo");
    drop(engine);
    no_plugin_work();
}

/// 2 scenes with one text share their lanes, so they wait for one copy. In
/// the wait mode scene 2 plays a text with a new plugin lane, and the worker
/// holds the press while the copy builds. Scene 3 plays the same text
/// before the copy is ready. Its press takes the place of the press of
/// scene 2, with the copy that press waits for: the copy builds one time,
/// no copy ends, and the notes of scene 3 play through the copy.
#[cfg(feature = "vst")]
#[test]
fn two_scenes_with_one_text_wait_for_one_copy() {
    use rustel_runtime::vst;
    use rustel_studio::settings::LoadMode;
    let _engine = one_engine();
    let _plugins = fixture_plugins();
    // The plugin loads before the marks, so its load writes no line.
    let loaded = vst::host().resolve(rustel_vst3_fixture::NAME, true);
    assert!(matches!(loaded, vst::Resolved::Ready(..)), "the fixture");
    vst::host().wait_idle();
    let copies = || -> usize {
        let plugins = vst::host().plugins();
        plugins.iter().map(|plugin| plugin.running).sum()
    };
    // Each copy from here writes a line to a mark file at its end. Each
    // build takes 1 s, so the press of scene 3 comes before the copy is
    // ready.
    let marks = tempfile::tempdir().expect("mark folder");
    let ends = marks.path().join("ends");
    let lines = || {
        let marked = std::fs::read_to_string(&ends).unwrap_or_default();
        marked.lines().count()
    };
    // SAFETY: one engine test runs at a time, and the plugin thread has no
    // work. So no other thread of this process reads a variable now.
    unsafe {
        std::env::set_var(rustel_vst3_fixture::PROCESS_MARK_ENV, &ends);
        std::env::set_var(rustel_vst3_fixture::SLOW_ACTIVATE_ENV, "1000");
    }
    let mut worker = StudioWorker::spawn(
        StudioConfig {
            output: Some("silent".into()),
            poll_interval: Duration::from_millis(2),
            ..Default::default()
        },
        #[cfg(feature = "hydra")]
        rustel_runtime::hydra::HydraBridge::new(),
    )
    .expect("worker");
    let master = std::sync::Arc::clone(worker.master());
    master.set_load_mode(LoadMode::Wait);
    // Scene `scene` plays `text` now, as the request `scene`.
    let press = |worker: &StudioWorker, scene: u64, text: &str| {
        let text = std::sync::Arc::from(text);
        let sent = worker.try_evaluate_document(
            scene,
            scene,
            text,
            Language::Strudel,
            Launch::Now,
            false,
            scene,
        );
        sent.expect("a press");
    };
    // Reads the events of the worker until the answer of the press of
    // `scene`. Gives the answer, the count of the presses the worker held
    // meanwhile, and the highest level of the output in that time.
    let answer = |worker: &StudioWorker, scene: u64| {
        let started = Instant::now();
        let (mut held, mut peak) = (0, 0.0_f32);
        loop {
            peak = peak.max(master.take_levels().peak);
            match worker.try_recv_control() {
                Ok(StudioControlEvent::Evaluation(outcome)) if outcome.request_id == scene => {
                    return (outcome.result, held, peak);
                }
                Ok(StudioControlEvent::Diagnostic(note))
                    if note.message.starts_with("update waits for its plugins") =>
                {
                    held += 1;
                }
                Ok(StudioControlEvent::EngineFailure(error)) => panic!("{error:?}"),
                Ok(_) => {}
                Err(TryRecvError::Disconnected) => panic!("worker disconnected"),
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(2)),
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "no answer for scene {scene}"
            );
        }
    };
    let quiet = "$: note('c5').s('sine').gain(0)";
    let text =
        format!("{quiet}\n$: note('c3').s('sine').vst('rustel fixture', {{ gain: 0 }}).fast(8)");
    press(&worker, 1, quiet);
    let (start, _, _) = answer(&worker, 1);
    start.expect("scene 1 plays");
    // The worker takes the presses in their order, so the press of scene 3
    // comes right after the hold of scene 2.
    press(&worker, 2, &text);
    press(&worker, 3, &text);
    let (superseded, first, early) = answer(&worker, 2);
    let failure = superseded.expect_err("the press of scene 3 takes its place");
    assert_eq!(failure.kind, "cancelled");
    let (landed, second, late) = answer(&worker, 3);
    assert!(!landed.expect("scene 3 plays").held);
    assert_eq!(
        first + second,
        2,
        "the copy was ready at the press of scene 3"
    );
    assert_eq!(early.max(late), 0.0, "a dry note before the copy");
    // The notes of scene 3 play through the copy: an engine takes it, and
    // no note plays dry. The meter keeps the highest level until the next
    // take. So the first take below holds each level since the landing.
    let started = Instant::now();
    while !vst::engine_holds_unkept(&[]) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the plugin did not take the lane"
        );
        std::thread::sleep(Duration::from_millis(20));
        while worker.try_recv_control().is_ok() {}
    }
    let started = Instant::now();
    let mut peak = 0.0_f32;
    while started.elapsed() < Duration::from_millis(800) {
        std::thread::sleep(Duration::from_millis(20));
        peak = peak.max(master.take_levels().peak);
        while worker.try_recv_control().is_ok() {}
    }
    assert_eq!(peak, 0.0, "a dry note of scene 3");
    vst::host().wait_idle();
    assert_eq!((copies(), lines()), (1, 0), "one copy for both scenes");
    worker.shutdown();
    vst::host().wait_idle();
    assert_eq!(copies(), 0, "a copy runs on");
    // SAFETY: as above.
    unsafe {
        std::env::remove_var(rustel_vst3_fixture::PROCESS_MARK_ENV);
        std::env::remove_var(rustel_vst3_fixture::SLOW_ACTIVATE_ENV);
    }
}
