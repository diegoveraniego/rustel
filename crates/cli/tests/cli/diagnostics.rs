use super::{run, rustel};

/// Two onsets in a 2 s cycle: the one at the very end belongs to the next
/// cycle and is not counted.
#[test]
fn human_trace_reports_the_scheduled_onset_count() {
    let output = run(&["trace", "-e", "s(\"sine*2\")", "--duration", "2"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).expect("utf-8 output");
    assert!(text.contains(", 2 onsets"), "{text}");
}

#[test]
fn score_cache_reports_empty_for_missing_and_empty_directories() {
    let base = tempfile::tempdir().expect("tempdir created");
    let cache = base.path().join("samples");
    for existing in [false, true] {
        if existing {
            std::fs::create_dir_all(cache.join("score")).expect("the directory is created");
        }
        let output = rustel()
            .args(["clear-score-cache", "--force"])
            .env("RUSTEL_CONFIG_DIR", base.path())
            .env(rustel_runtime::product::SAMPLE_CACHE_ENV, &cache)
            .output()
            .expect("the command runs");
        assert!(output.status.success(), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
        assert_eq!(report["score_sample_cache"]["status"], "empty");
        assert!(cache.join(".score-cache-no-legacy").is_file());
    }
}

#[cfg(feature = "midi")]
#[test]
fn midi_monitor_input_failures_name_midi_instead_of_audio() {
    let output = run(&["midi-monitor", "18446744073709551615", "--duration", "0.01"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stderr).expect("utf-8 output");
    assert!(text.contains("MIDI:"), "{text}");
    assert!(!text.contains("audio:"), "{text}");
}

#[cfg(feature = "studio")]
#[test]
fn doc_resolves_the_installed_tempo_alias() {
    let output = run(&["doc", "setcps", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let entry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    assert_eq!(entry["name"], "setCps");
    assert!(
        entry["description"]
            .as_str()
            .expect("the field is a string")
            .contains("cycles per second")
    );
}

#[cfg(feature = "studio")]
#[test]
fn doc_preserves_score_names_and_resolves_exact_graph_names() {
    for (name, graph) in [("sine", false), ("s", false), ("S", true), ("sFreq", true)] {
        let output = run(&["doc", name, "--json"]);
        assert!(output.status.success(), "{name}: {output:?}");
        let entry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
        assert_eq!(
            entry["tags"]
                .as_array()
                .expect("the field is an array")
                .iter()
                .any(|tag| tag == "kabelsalat"),
            graph,
            "{name}: {entry}"
        );
        if graph {
            assert_eq!(entry["name"], name);
        }
    }
}

#[cfg(all(feature = "studio", feature = "supercollider"))]
#[test]
fn doc_supercollider_names_show_their_supercollider_entry() {
    for name in ["Pbind", "SinOsc", "Saw"] {
        let output = run(&["doc", name, "--json"]);
        assert!(output.status.success(), "{output:?}");
        let entry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
        assert_eq!(entry["name"], name);
        assert!(
            entry["tags"]
                .as_array()
                .expect("the field is an array")
                .iter()
                .any(|tag| tag == "supercollider"),
            "{entry}"
        );
    }
}

#[cfg(all(feature = "studio", feature = "hydra"))]
#[test]
fn doc_hydra_names_show_their_hydra_entry() {
    for (name, documented) in [
        ("diff", "diff"),
        ("kaleid", "kaleid"),
        ("out", "out"),
        ("setbins", "setBins"),
    ] {
        let output = run(&["doc", name, "--json"]);
        assert!(output.status.success(), "{output:?}");
        let entry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
        assert_eq!(entry["name"], documented);
        assert!(
            entry["tags"]
                .as_array()
                .expect("the field is an array")
                .iter()
                .any(|tag| tag == "hydra"),
            "{entry}"
        );
    }
    let output = run(&["doc", "kaleid"]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).expect("utf-8 output");
    assert!(text.starts_with("kaleid(nSides)"), "{text}");

    let output = run(&["doc", "noise", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let entry: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    assert!(
        !entry["tags"]
            .as_array()
            .expect("the field is an array")
            .iter()
            .any(|tag| tag == "hydra"),
        "a shared name must retain its musical reference entry: {entry}"
    );
}

/// The studio moves a preferences file that does not read aside and says so.
/// The language server only reads it.
#[cfg(feature = "studio")]
#[test]
fn lsp_formatting_leaves_an_unreadable_preferences_file_in_place() {
    use std::io::Write as _;

    let config = tempfile::tempdir().expect("tempdir created");
    let prefs = config.path().join("studio.json");
    let broken = "{ \"theme\": \"x\", }\n";
    std::fs::write(&prefs, broken).expect("the preferences");
    let mut child = rustel()
        .arg("lsp")
        .env("RUSTEL_CONFIG_DIR", config.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn rustel");
    let mut stdin = child.stdin.take().expect("stdin");
    let uri = "file:///score.strudel";
    for message in [
        serde_json::json!({ "id": 1, "method": "initialize", "params": {} }),
        serde_json::json!({ "method": "textDocument/didOpen", "params": { "textDocument": {
            "uri": uri, "languageId": "strudel", "version": 1, "text": "s( \"bd\" )\n",
        } } }),
        serde_json::json!({ "id": 2, "method": "textDocument/formatting", "params": {
            "textDocument": { "uri": uri }, "options": {},
        } }),
        serde_json::json!({ "id": 3, "method": "shutdown" }),
        serde_json::json!({ "method": "exit" }),
    ] {
        let mut message = message;
        message["jsonrpc"] = "2.0".into();
        let body = message.to_string();
        write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("a message");
    }
    drop(stdin);
    let output = super::wait_within(child, &["lsp"], super::RUN_LIMIT);
    assert!(output.status.success(), "{output:?}");
    let replies = String::from_utf8(output.stdout).expect("utf-8 output");
    assert!(replies.contains(r#""newText":"s(\"bd\")\n""#), "{replies}");
    assert_eq!(std::fs::read_to_string(&prefs).expect("in place"), broken);
}
