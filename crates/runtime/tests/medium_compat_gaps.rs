//! Observable end-to-end behavior tests for the medium compatibility gaps:
//! held keys, schedule hooks, ES module imports, custom `.sf2` soundfonts,
//! Hydra resolution/hooks, and MQTT/robot publishing.

use std::time::Duration;

use rustel_core::host_value::HeldKeys;
use rustel_fraction::Fraction;
use rustel_runtime::{ScoreImportAccess, ScoreSampleAccess, Session, SessionConfig};

#[test]
fn held_keys_drive_key_down_and_when_key_dynamically() {
    let held = HeldKeys::default();
    let config = SessionConfig::default().with_held_keys(held.clone());
    let mut session = Session::with_config(config).expect("session");

    session
        .evaluate(r#"note(48).whenKey("Control:j", p => p.add(note(12)))"#)
        .expect("evaluate whenKey");

    let before = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query unpressed");
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0]
            .value
            .as_object()
            .unwrap()
            .get("note")
            .unwrap()
            .as_f64(),
        Some(48.0)
    );

    held.press("Control");
    held.press("j");
    let pressed = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query pressed");
    assert_eq!(pressed.len(), 1);
    assert_eq!(
        pressed[0]
            .value
            .as_object()
            .unwrap()
            .get("note")
            .unwrap()
            .as_f64(),
        Some(60.0)
    );

    held.release("j");
    let after = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query released");
    assert_eq!(
        after[0]
            .value
            .as_object()
            .unwrap()
            .get("note")
            .unwrap()
            .as_f64(),
        Some(48.0)
    );

    session
        .evaluate(r#"keyDown("Control:k")"#)
        .expect("evaluate keyDown");
    let kd_off = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("keyDown off");
    assert_eq!(kd_off[0].value, rustel_core::Value::Bool(false));

    held.press("k");
    let kd_on = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("keyDown on");
    assert_eq!(kd_on[0].value, rustel_core::Value::Bool(true));
}

#[test]
fn schedule_hooks_run_safely_and_dominant_suppresses_local_audio() {
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);

    session
        .evaluate(
            r#"
              s("bd*2").onSchedule((hap, time, cps) => {
                console.log('sched:' + hap.value.s + ':' + cps);
              })
            "#,
        )
        .expect("evaluate onSchedule");
    let audible_pcm = session.render_pcm(1.0).expect("render non-dominant");
    let audible_peak = audible_pcm
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    assert!(
        audible_peak > 0.05,
        "default onSchedule must keep local audio"
    );
    let diags = session.take_diagnostics();
    assert!(
        diags.iter().any(|d| d.message.contains("sched:bd:0.5")),
        "expected onSchedule log in diagnostics: {diags:?}"
    );

    session
        .evaluate(
            r#"
              s("bd*2").onSchedule((hap) => {
                console.log('dom:' + hap.value.s);
              }, true)
            "#,
        )
        .expect("evaluate dominant onSchedule");
    let silent_pcm = session.render_pcm(1.0).expect("render dominant");
    let silent_peak = silent_pcm
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    assert_eq!(
        silent_peak, 0.0,
        "dominant onSchedule must suppress local audio"
    );
    let dom_diags = session.take_diagnostics();
    assert!(
        dom_diags.iter().any(|d| d.message.contains("dom:bd")),
        "expected dominant callback log: {dom_diags:?}"
    );

    // Throwing hook must not break playback or audio rendering.
    session
        .evaluate(r#"s("bd*2").onSchedule(() => { throw new Error("boom"); })"#)
        .expect("evaluate throwing hook");
    let safe_pcm = session.render_pcm(1.0).expect("render despite throw");
    let safe_peak = safe_pcm
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    assert!(safe_peak > 0.05, "throwing hook must fail open");
}

#[test]
fn dynamic_import_returns_es_module_exports_and_confines_local_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("scale_helper.mjs"),
        r#"
          export const lead = "c4 e4 g4";
          export default function bump(pat) { return pat.fast(2); }
        "#,
    )
    .expect("write esm helper");

    let mut import_access = ScoreImportAccess::denied();
    import_access
        .permit_local_root(dir.path())
        .expect("permit local root");
    let config = SessionConfig::default().with_score_import_access(import_access);
    let mut session = Session::with_config(config).expect("session");

    session
        .evaluate(
            r#"
              const mod = await import('./scale_helper.mjs');
              mod.default(note(mini(mod.lead)))
            "#,
        )
        .expect("evaluate local esm import");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query imported pattern");
    assert_eq!(haps.len(), 6, "fast(2) on 3 notes yields 6 haps per cycle");

    // Path traversal out of local_root must be refused.
    assert!(
        session
            .evaluate(r#"await import('../outside.mjs'); note("c3")"#)
            .is_err(),
        "path traversal must be refused"
    );

    // Relative import without a local_root grant must be refused.
    let mut denied_session = Session::new().expect("denied session");
    assert!(
        denied_session
            .evaluate(r#"await import('./scale_helper.mjs'); note("c3")"#)
            .is_err(),
        "local import without grant must be refused"
    );
}

#[test]
fn dynamic_import_returns_declaration_exports() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("decl.mjs"),
        "export const lead = \"c4 e4 g4\";\nexport function bump(pat) { return pat.fast(2); }\n",
    )
    .expect("write esm helper");
    let mut imports = ScoreImportAccess::denied();
    imports
        .permit_local_root(dir.path())
        .expect("permit local root");
    let config = SessionConfig::default().with_score_import_access(imports);
    let mut session = Session::with_config(config).expect("session");
    session
        .evaluate(
            r#"
              const { lead, bump } = await import('./decl.mjs');
              bump(note(mini(lead)))
            "#,
        )
        .expect("evaluate declaration exports");
    let haps = session
        .query(Fraction::ZERO, Fraction::ONE)
        .expect("query imported pattern");
    assert_eq!(haps.len(), 6);
}

#[cfg(feature = "test-support")]
#[test]
fn load_soundfont_renders_custom_sf2_and_enforces_access_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sf2_path = dir.path().join("mini.sf2");
    let bytes = rustel_runtime::samples::build_test_sf2(&[
        ("Sine Piano", 261.63, 60),
        ("Bright Bell", 523.25, 72),
    ]);
    std::fs::write(&sf2_path, bytes).expect("write sf2");

    let mut access = ScoreSampleAccess::denied();
    access.permit_local_root(dir.path()).expect("permit root");
    let config = SessionConfig::default().with_score_sample_access(access);
    let mut session = Session::with_config(config).expect("session");

    let score = r#"
          const sf = await loadSoundfont('mini.sf2');
          if (!sf || !Array.isArray(sf.presets) || sf.presets.length !== 2) {
            throw new Error('unexpected sf2 preset list');
          }
          note("c4 e4 g4").soundfont(sf, 1)
        "#;
    session.evaluate(score).expect("evaluate sf2 score");
    let pcm = session.render_pcm(1.0).expect("render sf2 pcm");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible .sf2 playback, got peak {peak}"
    );

    // Denied access must refuse loadSoundfont.
    let denied_config =
        SessionConfig::default().with_score_sample_access(ScoreSampleAccess::denied());
    let mut denied_session = Session::with_config(denied_config).expect("denied session");
    assert!(
        denied_session.evaluate(score).is_err(),
        "loadSoundfont without source access must fail"
    );
}

#[cfg(feature = "test-support")]
#[test]
fn load_soundfont_called_by_an_imported_script_plays() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bytes = rustel_runtime::samples::build_test_sf2(&[("Sine Piano", 261.63, 60)]);
    std::fs::write(dir.path().join("mini.sf2"), bytes).expect("write sf2");
    std::fs::write(
        dir.path().join("sf_helper.mjs"),
        "globalThis.loadMini = () => loadSoundfont('mini.sf2');",
    )
    .expect("write helper");

    let mut samples = ScoreSampleAccess::denied();
    samples
        .permit_local_root(dir.path())
        .expect("permit samples");
    let mut imports = ScoreImportAccess::denied();
    imports
        .permit_local_root(dir.path())
        .expect("permit imports");
    let config = SessionConfig::default()
        .with_score_sample_access(samples)
        .with_score_import_access(imports);
    let mut session = Session::with_config(config).expect("session");
    session
        .evaluate(
            r#"
              await import('./sf_helper.mjs');
              const sf = await loadMini();
              note("c4 e4").soundfont(sf)
            "#,
        )
        .expect("evaluate imported loadSoundfont");
    let pcm = session.render_pcm(1.0).expect("render");
    let peak = pcm.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.05,
        "expected audible .sf2 playback, got peak {peak}"
    );
}

#[cfg(feature = "hydra")]
#[test]
fn hydra_set_resolution_and_update_hooks_run_natively() {
    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    session
        .evaluate(
            r#"
              await initHydra();
              setResolution(640, 360);
              let ticks = 0;
              update = () => { ticks += 1; console.log('hydra_tick:' + ticks); };
              afterUpdate(() => { console.log('hydra_after:' + ticks); });
              osc(10).out();
              $: s("bd")
            "#,
        )
        .expect("evaluate hydra hooks");

    let update = session.take_pending_hydra().expect("pending hydra update");
    assert_eq!(update.explicit_resolution(), Some((640, 360)));

    session.tick_hydra_hooks();
    let diags = session.take_diagnostics();
    assert!(
        diags.iter().any(|d| d.message == "hydra_tick:1"),
        "expected update hook to run: {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d.message == "hydra_after:1"),
        "expected afterUpdate hook to run: {diags:?}"
    );
}

#[cfg(all(feature = "mqtt", feature = "test-support"))]
#[test]
fn mqtt_and_robot_publish_to_local_broker_and_enforce_host_grants() {
    let broker = rustel_mqtt::MqttTestBroker::start().expect("broker");
    let output = rustel_mqtt::MqttOutput::spawn().expect("mqtt output");

    let mut session = Session::new().expect("session");
    session.set_direct_diagnostic_logging(false);
    let score = format!(
        r#"
          stack(
            s("bd").mqtt("alice", "pw", "/beats", "{tcp}", "rustel-test-tcp", 0, true),
            motor(1).move("forward").robot("bot7", "{ws}")
          )
        "#,
        tcp = broker.mqtt_url(),
        ws = broker.ws_url(),
    );
    session.evaluate(&score).expect("evaluate mqtt score");
    let _ = session
        .schedule_audio_through(0.0, 0.5, 48_000)
        .expect("schedule");
    let intents = session.take_pending_mqtt();
    assert!(
        intents.len() >= 2,
        "expected TCP and WS MQTT intents, got {}",
        intents.len()
    );

    for (_lead, intent) in intents {
        assert!(output.try_send(rustel_mqtt::MqttOutbound {
            endpoint: intent.endpoint,
            client_id: intent.client_id,
            username: intent.username,
            password: intent.password,
            topic: intent.topic,
            payload: intent.payload,
            due: None,
        }));
    }
    assert!(output.flush(Duration::from_secs(3)));

    let received = broker.wait_for_messages(2, Duration::from_secs(3));
    assert!(received.len() >= 2, "broker received: {received:?}");

    let beat = received
        .iter()
        .find(|m| m.topic == "/beats")
        .expect("/beats message");
    assert!(!beat.via_websocket);
    assert_eq!(beat.username.as_deref(), Some("alice"));
    assert_eq!(beat.password.as_deref(), Some("pw"));
    let beat_json: serde_json::Value =
        serde_json::from_slice(&beat.payload).expect("valid json payload");
    assert_eq!(beat_json["s"], "bd");
    assert!(beat_json["duration"].is_number());
    assert_eq!(beat_json["cps"], 0.5);

    let robot = received
        .iter()
        .find(|m| m.topic == "/move/bot7")
        .expect("/move/bot7 message");
    assert!(robot.via_websocket);
    let robot_json: serde_json::Value =
        serde_json::from_slice(&robot.payload).expect("valid robot json");
    assert_eq!(robot_json["motor"], 1.0);
    assert_eq!(robot_json["move"], "forward");

    // Non-loopback MQTT destination is refused until explicitly granted.
    let mut restricted = Session::new().expect("restricted session");
    restricted.set_direct_diagnostic_logging(false);
    restricted
        .evaluate(r#"motor(1).move("stop").robot("bot9", "ws://192.168.8.248:9001/mqtt")"#)
        .expect("evaluate ungranted robot");
    let _ = restricted
        .schedule_audio_through(0.0, 0.5, 48_000)
        .expect("schedule ungranted");
    assert!(restricted.take_pending_mqtt().is_empty());
    let diags = restricted.take_diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("--allow-mqtt-host")),
        "expected refusal naming --allow-mqtt-host: {diags:?}"
    );

    let mut mqtt_access = rustel_runtime::ScoreMqttAccess::loopback_only();
    mqtt_access
        .permit_host("192.168.8.248")
        .expect("permit robot ip");
    let granted_config = SessionConfig::default().with_score_mqtt_access(mqtt_access);
    let mut granted = Session::with_config(granted_config).expect("granted session");
    granted
        .evaluate(r#"motor(1).move("stop").robot("bot9", "ws://192.168.8.248:9001/mqtt")"#)
        .expect("evaluate granted robot");
    let _ = granted
        .schedule_audio_through(0.0, 0.5, 48_000)
        .expect("schedule granted");
    assert!(!granted.take_pending_mqtt().is_empty());
}
