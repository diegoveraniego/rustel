//! The keyboard on the score's live sliders: arming, walking and stepping.

// Updating the score plays it, and the engine's `silent` output refuses to
// open unless this process's allocator is the audio-callback tripwire.
#[global_allocator]
static AUDIO_CALLBACK_ALLOCATOR: rustel_audio::tripwire::TripwireAlloc =
    rustel_audio::tripwire::TripwireAlloc;

use crossterm::event::{KeyCode, KeyModifiers};
use rustel_studio::editor::KeyboardCapabilities;
use rustel_studio_e2e::{Hermetic, hermetic, hermetic_with};

const TWO: &str =
    "$: s(\"bd\").gain(slider(0.5,0,1,0.1))\n$: s(\"hh\").gain(slider(0.5,0,1,0.1))\n// end";

fn with_score(score: &str) -> Hermetic {
    let mut studio = hermetic();
    studio.set_score(score);
    studio.chord("ctrl+s");
    studio.settle();
    studio
}

/// Away from every slider, the arm key takes the nearest one, and ↑/↓
/// walk to the others.
#[test]
fn the_arm_key_takes_the_nearest_slider_and_the_arrows_walk() {
    let mut studio = with_score(TWO);
    studio.set_caret(TWO.len());
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(
        studio.source(),
        TWO.replacen("hh\").gain(slider(0.5", "hh\").gain(slider(0.6", 1)
    );

    studio.press(KeyCode::Up, KeyModifiers::NONE);
    studio.press(KeyCode::Left, KeyModifiers::NONE);
    assert!(
        studio.source().starts_with("$: s(\"bd\").gain(slider(0.4,"),
        "{}",
        studio.source()
    );

    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    let before = studio.source();
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(studio.source(), before, "Esc let the slider go");
}

/// A score with no sliders has nothing to arm.
#[test]
fn the_arm_key_does_nothing_without_sliders() {
    let mut studio = with_score("$: s(\"bd\")");
    studio.set_caret(0);
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(studio.source(), "$: s(\"bd\")");
    assert!(!studio.status().contains("slider"), "{}", studio.status());
}

/// A held arrow moves a slider further the longer it is held.
#[test]
fn a_held_arrow_accelerates_the_slider() {
    let score = "$: s(\"bd\").gain(slider(0,0,100,1))";
    let mut studio = with_score(score);
    studio.set_caret(0);
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.press(KeyCode::Right, KeyModifiers::NONE);
    for _ in 0..19 {
        studio.repeat(KeyCode::Right, KeyModifiers::NONE);
    }
    let value: f64 = studio.source()["$: s(\"bd\").gain(slider(".len()..]
        .split(',')
        .next()
        .and_then(|value| value.parse().ok())
        .expect("the slider's value");
    assert!(value > 20.0, "twenty steps of one went {value}");
}

/// Arming a slider off screen brings it into view.
#[test]
fn arming_scrolls_to_a_slider_off_screen() {
    let score = format!(
        "$: s(\"bd\").gain(slider(0.25,0,1,0.05))\n{}",
        "// filler\n".repeat(200)
    );
    let mut studio = with_score(&score);
    studio.set_caret(score.len());
    studio.settle();
    assert!(
        !studio.screen().contains("(0.25,0,1,0.05)"),
        "the slider starts off screen"
    );
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.settle();
    assert!(
        studio.screen().contains("(0.25,0,1,0.05)"),
        "{}",
        studio.screen()
    );
}

/// Commenting out an armed slider disarms it so Enter inserts a newline.
#[test]
fn commenting_while_armed_disarms_the_slider() {
    let score = "$: s(\"sawtooth\").lpf(slider(1100,180,5400,20))";
    let mut studio = with_score(score);
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.chord("ctrl+/");
    let commented = studio.source();
    assert!(commented.starts_with("// "), "{commented}");

    studio.press(KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        studio.source().contains('\n'),
        "Enter inserted a newline instead of staying swallowed: {}",
        studio.source()
    );
}

/// New and duplicate scenes drop the previous scene's armed slider.
#[test]
fn new_and_duplicate_scene_disarm_the_slider() {
    for duplicate in [false, true] {
        let mut studio = hermetic_with(KeyboardCapabilities::enhanced());
        studio.set_score(TWO);
        studio.chord("ctrl+s");
        studio.settle();
        studio.press(KeyCode::Enter, KeyModifiers::ALT);
        if duplicate {
            studio.press(KeyCode::F(3), KeyModifiers::NONE);
        } else {
            studio.chord("ctrl+n");
        }
        let opened = studio.source();
        studio.press(KeyCode::Right, KeyModifiers::NONE);
        studio.press(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(studio.source().len(), opened.len() + 1);
        assert!(
            !studio.status().contains("Esc lets go"),
            "{}",
            studio.status()
        );

        studio.press(KeyCode::Char('['), KeyModifiers::CONTROL);
        assert_eq!(
            studio.source(),
            TWO,
            "hidden scene stayed untouched (duplicate: {duplicate})"
        );
    }
}
