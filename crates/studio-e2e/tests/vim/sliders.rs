use super::*;

const TWO: &str =
    "$: s(\"bd\").gain(slider(0.5,0,1,0.1))\n$: s(\"hh\").gain(slider(0.5,0,1,0.1))\n// end";

fn vim_with_sliders() -> Hermetic {
    let mut studio = hermetic();
    enable_vim(&mut studio);
    studio.set_score(TWO);
    studio.chord("ctrl+s");
    studio.settle();
    studio.set_caret(TWO.len() - 1);
    studio
}

/// In Normal, an armed slider takes the plain keys: h/l step it, j/k walk
/// to its neighbours, and no edit or motion runs under it until Esc.
#[test]
fn an_armed_slider_takes_the_normal_keys() {
    let mut studio = vim_with_sliders();
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.type_text("xwddl");
    assert_eq!(
        studio.source(),
        TWO.replacen("hh\").gain(slider(0.5", "hh\").gain(slider(0.6", 1),
        "only l acted, on the nearest slider"
    );

    studio.type_text("kh");
    assert!(
        studio.source().starts_with("$: s(\"bd\").gain(slider(0.4,"),
        "{}",
        studio.source()
    );

    studio.press(KeyCode::Esc, KeyModifiers::NONE);
    let before = studio.source();
    studio.type_text("x");
    assert_ne!(studio.source(), before, "after Esc, x edits again");
}

/// In Insert the letters are text, so the arm key does not take a slider.
#[test]
fn insert_mode_does_not_arm_a_slider() {
    let mut studio = vim_with_sliders();
    studio.type_text("A");
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.type_text("l");
    assert!(studio.source().ends_with("// endl"), "{}", studio.source());
    assert!(studio.source().starts_with(TWO.split('\n').next().unwrap()));
}

/// A vimrc line can arm a slider with `<Action:arm-slider>`.
#[test]
fn a_vimrc_mapping_arms_a_slider() {
    let mut studio = vim_with_sliders();
    let vimrc = studio.config_home().join("vimrc");
    mappings::write_vimrc_reload(
        &mut studio,
        &vimrc,
        "nnoremap <Space>s <Action:arm-slider>\n",
    );
    studio.set_caret(TWO.len() - 1);
    studio.type_text(" sl");
    assert_eq!(
        studio.source(),
        TWO.replacen("hh\").gain(slider(0.5", "hh\").gain(slider(0.6", 1)
    );
}

/// Opening a new scene in Normal mode stops an armed slider from holding keys.
#[test]
fn new_scene_in_normal_mode_releases_keys() {
    let mut studio = vim_with_sliders();
    studio.press(KeyCode::Enter, KeyModifiers::ALT);
    studio.chord("ctrl+n");
    studio.type_text("ihello");
    assert_eq!(studio.source(), "hello");
}
