//! The control-to-voice resolver shared by every host.
//!
//! One mapping from a hap's value map to a DSP onset event: the CLI/desktop
//! runtime's render and live paths both call THIS code, so "the same pattern
//! sounds the same offline and on a device" is a property of the build rather
//! than something a test has to keep rediscovering.
//!
//! Unsupported sounds and controls return explicit errors rather than
//! plausible-sounding approximations.

mod bus_names;
mod csound;

pub use bus_names::BusNames;
pub use csound::CsoundRequest;

mod effects;
mod modulators;
mod reference;
mod sources;

use effects::{
    compressor_controls, delay_controls, distort_controls, duck_controls, effect_controls,
    filter_controls, fx_stages, group_update, kabel_controls, limit_controls, phaser_controls,
    pitch_env_controls, plugin_controls, reverb_controls, transient_controls, tremolo_controls,
    vowel_controls,
};
pub use effects::{plugin_params, plugin_value_skipped};
use modulators::modulator_controls_with_samples;
#[cfg(test)]
use modulators::{filter_lfo_control, modulator_controls};
pub use reference::SOUND_REFERENCE;
pub use sources::{
    bank_prefixed, banked_name, ignored_loop_points, js_number_spelling, sample_default_midi,
    talkit_refusal,
};
use sources::{
    fm_controls, oscillator_waveform, partials_controls, pulse_width_lfo_controls, sample_controls,
    sample_envelope, speech_controls, synth_envelope, synth_source, wavetable_controls,
};
#[cfg(test)]
mod classification_tests {
    //! Native resolver policy tests; no scheduler, callback, or JavaScript execution.

    use super::{
        BundledOnly, SampleLookup, SampleResolution, VoiceError, resolve_voice_with_samples,
        resolve_voice_with_samples_detailed,
    };
    use serde_json::{Value, json};

    #[derive(Clone, Copy)]
    enum Lookup {
        Found,
        Loading,
        Failed,
        Unknown,
    }

    impl SampleLookup for Lookup {
        fn resolve(&self, _sound: &str, _index: f64, _midi: f64) -> SampleResolution {
            match self {
                Self::Found => SampleResolution::Found {
                    id: rustel_audio::SampleId(7),
                    transpose: 12.0,
                    duration_secs: 2.0,
                    loop_secs: None,
                    envelope_peak: 1.0,
                    soundfont: false,
                },
                Self::Loading => SampleResolution::Loading,
                Self::Failed => SampleResolution::Failed,
                Self::Unknown => SampleResolution::Unknown,
            }
        }
    }

    fn detailed(
        value: &Value,
        lookup: &dyn SampleLookup,
    ) -> Result<rustel_audio::OnsetEvent, VoiceError> {
        resolve_voice_with_samples_detailed(value, 9, 0.25, 0.125, 0.0625, 48_000, 0.5, lookup)
    }

    fn refusal(value: &Value, lookup: &dyn SampleLookup) -> VoiceError {
        let error = detailed(value, lookup).expect_err("fixture must refuse conversion");
        let legacy = resolve_voice_with_samples(value, 9, 0.25, 0.125, 48_000, 0.5, lookup)
            .expect_err("the String compatibility wrapper must also refuse");
        assert_eq!(
            error.to_string(),
            legacy,
            "classification changed the diagnostic"
        );
        error
    }

    #[test]
    fn supersaw_unison_ceiling_is_an_invalid_control() {
        let event = detailed(&json!({ "s": "supersaw", "unison": 32 }), &BundledOnly)
            .expect("32 voices remain supported");
        assert!(matches!(
            event.synth,
            Some(rustel_audio::SynthSource::Supersaw { voices, .. }) if voices == 32.0
        ));
        for voices in [33, 100, 1000] {
            assert_eq!(
                refusal(&json!({ "s": "supersaw", "unison": voices }), &BundledOnly),
                VoiceError::InvalidControl(format!(
                    "unison {voices} exceeds the native supersaw's 32-voice ceiling"
                ))
            );
        }
    }

    #[test]
    fn wavetable_unison_ceiling_is_checked_after_the_asset_resolves() {
        let value = json!({ "s": "wt_fixture", "unison": 32 });
        let event = detailed(&value, &Lookup::Found).expect("32 table voices remain supported");
        let wavetable = event.wavetable.expect("the found asset is a wavetable");
        assert_eq!(wavetable.table, rustel_audio::SampleId(7));
        assert_eq!(wavetable.voices, 32.0);
        assert!(event.sample.is_none());
        for voices in [33, 100] {
            assert_eq!(
                refusal(
                    &json!({ "s": "wt_fixture", "unison": voices }),
                    &Lookup::Found
                ),
                VoiceError::InvalidControl(format!(
                    "unison {voices} exceeds the native wavetable's 32-voice ceiling"
                ))
            );
        }
        let invalid_unison = json!({ "s": "wt_fixture", "unison": 100 });
        assert!(matches!(
            refusal(&invalid_unison, &Lookup::Loading),
            VoiceError::SampleLoading(_)
        ));
        assert!(matches!(
            refusal(&invalid_unison, &Lookup::Failed),
            VoiceError::SampleFailed(_)
        ));
        assert!(matches!(
            refusal(&invalid_unison, &Lookup::Unknown),
            VoiceError::UnknownSound(_)
        ));
    }

    /// An unknown banked sound includes the bank name in its error. This identifies
    /// which bank lacks the sound when a score selects more than one bank.
    #[test]
    fn an_unknown_banked_sound_is_named_with_its_bank() {
        assert_eq!(
            refusal(
                &json!({ "s": "ht", "n": 0, "bank": "BossDR110" }),
                &Lookup::Unknown
            ),
            VoiceError::UnknownSound(
                "BossDR110_ht is not loaded - that layer stays silent, the rest plays".into(),
            )
        );
        // An oscillator under a bank with no sample of that name still plays.
        detailed(
            &json!({ "s": "sine", "bank": "BossDR110" }),
            &Lookup::Unknown,
        )
        .expect("a banked oscillator name falls back to the oscillator");

        // A dedicated synth name under a bank follows the sample path both
        // ways: the bank's asset plays when it has one, and the normal
        // unknown-sound refusal names the bank when it does not.
        let event = detailed(
            &json!({ "s": "supersaw", "bank": "my_bank" }),
            &Lookup::Found,
        )
        .expect("the banked asset resolves");
        assert!(event.sample.is_some(), "the found asset is the sound");
        assert!(
            event.synth.is_none(),
            "the synth the plain name names does not take over"
        );
        assert_eq!(
            refusal(
                &json!({ "s": "supersaw", "bank": "my_bank" }),
                &Lookup::Unknown
            ),
            VoiceError::UnknownSound(
                "my_bank_supersaw is not loaded - that layer stays silent, the rest plays".into(),
            )
        );
    }

    #[test]
    fn input_bus_and_orbit_limits_keep_their_native_boundary() {
        let input_limit = rustel_audio::input::MAX_INPUT_CHANNELS as i64;
        let bus_limit = rustel_audio::MAX_BUSES as i64;
        for (sound, key, limit) in [
            ("in", "n", input_limit),
            ("bus", "n", bus_limit),
            ("sine", "bus", bus_limit),
            ("sine", "orbit", 16),
        ] {
            for accepted in [0, limit - 1] {
                let mut value = json!({ "s": sound });
                value[key] = json!(accepted);
                detailed(&value, &BundledOnly).expect("the endpoint remains in range");
            }
            for rejected in [-1, limit] {
                let mut value = json!({ "s": sound });
                value[key] = json!(rejected);
                let error = refusal(&value, &BundledOnly);
                assert!(
                    matches!(&error, VoiceError::InvalidControl(message) if message.contains(&format!("0 to {}", limit - 1))),
                    "wrong category for {value}: {error:?}"
                );
            }
        }
    }

    #[test]
    fn asset_categories_do_not_depend_on_words_inside_the_sound_name() {
        // These names deliberately contain the old runtime's loading substring.
        // Failed and unknown assets must not be mistaken for retryable loading.
        for name in ["fixture still loading", "wt_fixture still loading"] {
            let value = json!({ "s": name });
            let kind = if name.starts_with("wt_") {
                "wavetable"
            } else {
                "sample"
            };
            assert_eq!(
                refusal(&value, &Lookup::Loading),
                VoiceError::SampleLoading(format!("{kind} \"{name}:0\" is still loading"))
            );
            assert_eq!(
                refusal(&value, &Lookup::Failed),
                VoiceError::SampleFailed(format!("{kind} \"{name}:0\" failed to load"))
            );
            let unknown = if name.starts_with("wt_") {
                format!("unknown wavetable \"{name}\"")
            } else {
                format!("{name} is not loaded - that layer stays silent, the rest plays")
            };
            assert_eq!(
                refusal(&value, &Lookup::Unknown),
                VoiceError::UnknownSound(unknown)
            );
        }
        assert_eq!(
            refusal(
                &json!({ "s": "sine", "fmi": 1, "fmwave": "still loading" }),
                &BundledOnly
            ),
            VoiceError::InvalidControl("unsupported fmwave: still loading".into())
        );
    }

    /// A gain that is no number plays at 1, as strudel.cc's `nanFallback`
    /// does. One that JavaScript reads as a number is that number.
    #[test]
    fn a_gain_that_is_no_number_plays_at_one() {
        for (gain, expected) in [
            (json!("0.1..0.4"), 1.0),
            (json!([0.2, 0.4]), 1.0),
            (json!("not a number"), 1.0),
            (json!("0.25"), 0.25),
            (json!(0.5), 0.5),
            (json!(true), 1.0),
            (json!(null), 0.8),
        ] {
            assert_eq!(super::gain_control(Some(&gain)), expected, "{gain}");
        }
        assert_eq!(super::gain_control(None), 0.8);
    }

    #[test]
    fn malformed_values_slices_and_room_sizes_are_invalid_controls() {
        for value in [
            json!(60),
            json!({ "s": "sine", "room": 1, "roomsize": -1 }),
            json!({
                "s": "sine", "room": 1,
                "roomsize": rustel_audio::reverb::MAX_REVERB_SECONDS + 1.0
            }),
        ] {
            assert!(matches!(
                refusal(&value, &BundledOnly),
                VoiceError::InvalidControl(_)
            ));
        }
        assert!(matches!(
            refusal(
                &json!({ "s": "fixture", "begin": 0.75, "end": 0.25 }),
                &Lookup::Found
            ),
            VoiceError::InvalidControl(message) if message.contains("ends before it starts")
        ));
    }

    /// A limit is a ceiling at or below full scale: one above it is
    /// refused and says why, and 0 itself plays.
    #[test]
    fn a_limit_above_zero_dbfs_is_refused() {
        assert!(matches!(
            refusal(&json!({ "s": "sine", "limit": 3 }), &BundledOnly),
            VoiceError::InvalidControl(message) if message.contains("above the 0 dBFS ceiling")
        ));
        assert!(detailed(&json!({ "s": "sine", "limit": 0 }), &BundledOnly).is_ok());
        assert!(detailed(&json!({ "s": "sine", "limit": -6 }), &BundledOnly).is_ok());
    }

    #[test]
    fn successful_conversion_keeps_voice_math_and_string_wrapper_output() {
        let value = json!({
            "s": "supersaw", "unison": 32, "n": 0.25, "spread": 0.5,
            "freq": 220, "octave": 1, "gain": 0.5, "velocity": 0.75, "orbit": 15
        });
        let event = detailed(&value, &BundledOnly).expect("valid native voice");
        let legacy = resolve_voice_with_samples(&value, 9, 0.25, 0.125, 48_000, 0.5, &BundledOnly)
            .expect("valid compatibility-wrapper voice");
        assert_eq!(event, legacy);
        assert_eq!(event.onset_frame, 6_000);
        assert_eq!(event.onset_lead, 0.0);
        assert_eq!(event.freq_hz, 440.0);
        assert_eq!(event.gain, 0.5);
        assert_eq!(event.duration_secs, 0.25);
        assert_eq!(event.controls.velocity, 0.75);
        assert_eq!(event.controls.orbit, 15);
        assert_eq!(
            event.synth,
            Some(rustel_audio::SynthSource::Supersaw {
                voices: 32.0,
                freqspread: 0.25,
                panspread: 0.5,
            })
        );

        let sample = detailed(&json!({ "s": "fixture", "speed": 0.5 }), &Lookup::Found)
            .expect("valid transposed sample")
            .sample
            .expect("sample routing remains selected");
        assert_eq!(sample.sample, rustel_audio::SampleId(7));
        assert_eq!(
            sample.playback_rate, 1.0,
            "0.5 speed times octave-up transposition"
        );
    }
}
#[cfg(test)]
mod tests {
    /// An instrument note ends 1 ms before the next note starts, also with
    /// floating-point dust in its duration. A note-off on the frame of the
    /// next note-on made some plugins click.
    #[test]
    fn an_instrument_note_ends_before_the_next_note_starts() {
        struct Plugin;
        impl super::SampleLookup for Plugin {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> super::SampleResolution {
                super::SampleResolution::Unknown
            }
            fn insert(
                &self,
                _request: &super::PluginRequest<'_>,
            ) -> Result<Option<rustel_audio::InsertControls>, String> {
                let key = rustel_audio::InsertKey {
                    plugin: 1,
                    preset: 0,
                };
                Ok(Some(rustel_audio::InsertControls::new(key)))
            }
        }
        let value = serde_json::json!({ "note": 60, "vsti": { "name": "synth" } });
        let resolve = |duration: f64, time: f64| {
            super::resolve_voice_with_samples(&value, 1, duration, time, 48_000, 0.5, &Plugin)
                .expect("the note plays")
        };
        let first = 1.234_567_89;
        let note = resolve(0.500_000_000_000_000_1, first);
        let next = resolve(0.5, first + 0.5);
        let frames = |event: &rustel_audio::OnsetEvent| {
            let note = event.controls.instrument.and_then(|plugin| plugin.note());
            u64::from(note.expect("the plugin gets the note").frames)
        };
        let gap = next.onset_frame - note.onset_frame - frames(&note);
        assert!((47..=48).contains(&gap), "a gap of 1 ms, not {gap} frames");
        assert_eq!(
            frames(&resolve(0.000_5, first)),
            12,
            "a short note keeps half"
        );
    }

    /// A library still fetching a manifest answers Loading for every name
    /// it has not seen. That must not cost a native synth its onset: the
    /// first `sbd` after a switch was lost exactly this way.
    #[test]
    fn a_native_synth_never_waits_on_a_manifest() {
        struct StillLoading;
        impl super::SampleLookup for StillLoading {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> super::SampleResolution {
                super::SampleResolution::Loading
            }
        }
        let resolve = |value: serde_json::Value| {
            super::resolve_voice_with_samples(&value, 1, 0.25, 0.0, 48_000, 0.5, &StillLoading)
        };
        let synth = resolve(serde_json::json!({ "s": "sbd" })).expect("sbd is a synth");
        assert!(
            matches!(synth.synth, Some(rustel_audio::SynthSource::Sbd { .. })),
            "the oscillator path took it"
        );
        let transposed = resolve(serde_json::json!({ "s": "supersaw", "note": "" }))
            .expect("a falsy synth note takes the oscillator's default pitch");
        assert!(
            matches!(
                transposed.synth,
                Some(rustel_audio::SynthSource::Supersaw { .. })
            ),
            "the empty note did not turn supersaw into a sample"
        );
        assert!(
            (transposed.freq_hz - rustel_core::util::midi_to_freq(36.0) as f32).abs() < 0.001,
            "the falsy note uses the synth default: {} Hz",
            transposed.freq_hz
        );
        let sample = resolve(serde_json::json!({ "s": "bd" })).expect_err("bd is a sample");
        assert!(sample.contains("still loading"), "{sample}");
        let banked = resolve(serde_json::json!({ "s": "sbd", "bank": "tr909" }))
            .expect_err("a banked name is a sample");
        assert!(banked.contains("still loading"), "{banked}");
    }

    /// A `talkit` hap asks the host for speech and plays the sample it gets
    /// back, with the settings the score asked for, shortcut keys included.
    /// A host with no speech refuses the hap.
    #[test]
    fn a_talkit_hap_speaks_through_the_sample_path() {
        use rustel_talkit::params::{Effort, Params, Quality};
        use std::cell::RefCell;
        struct Speaks(RefCell<Vec<(String, Params)>>);
        impl super::SampleLookup for Speaks {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> super::SampleResolution {
                super::SampleResolution::Unknown
            }
            fn insert_speech(
                &self,
                request: &super::SpeechRequest<'_>,
            ) -> Result<super::SampleResolution, String> {
                self.0
                    .borrow_mut()
                    .push((request.text.to_owned(), request.params));
                Ok(super::SampleResolution::Found {
                    id: rustel_audio::SampleId(7),
                    transpose: 0.0,
                    duration_secs: 0.75,
                    loop_secs: None,
                    envelope_peak: 1.0,
                    soundfont: false,
                })
            }
        }
        let speaks = Speaks(RefCell::new(Vec::new()));
        let resolve = |value: serde_json::Value| {
            super::resolve_voice_with_samples(&value, 1, 0.25, 0.0, 48_000, 0.5, &speaks)
        };
        let asked = || speaks.0.borrow().last().cloned().expect("an ask");
        let spoken = resolve(serde_json::json!({
            "talkit": { "text": "hello there, nice to meet you", "p": 250, "v": "little-robot",
                        "q": "sung", "l": "es", "s": 160 },
            "s": "sine"
        }))
        .expect("speech resolves");
        let sample = spoken.sample.expect("the word is a sample");
        assert_eq!(sample.sample, rustel_audio::SampleId(7));
        assert_eq!(sample.playback_rate, 1.0);
        assert!(!sample.muted);
        assert!(spoken.synth.is_none(), "the words outrank a synth `s`");
        // The personality applies first though the object lists it after
        // the pitch, so the pitch overrides the preset's 90 Hz.
        assert_eq!(
            asked(),
            (
                "hello there, nice to meet you".to_owned(),
                Params {
                    pitch: 250.0,
                    speed: 160,
                    quality: Quality::Sung,
                    effort: Effort::Normal,
                    language: rustel_talkit::lang::Language::Spanish,
                    timbre: rustel_talkit::personality::Personality::LittleRobot.timbre(),
                }
            )
        );
        // `freq` or `note` name the pitch the voice starts on, to the cent,
        // and `octave` moves it. An explicit `pitch` setting outranks them,
        // and zero and "" are no pitch at all.
        let pitch_of = |controls: serde_json::Value| {
            let mut value = serde_json::json!({ "talkit": { "text": "hey" } });
            value
                .as_object_mut()
                .expect("object")
                .extend(controls.as_object().expect("controls").clone());
            resolve(value).expect("a pitched speech resolves");
            asked().1.pitch
        };
        for (controls, hz) in [
            (serde_json::json!({ "note": "c3" }), 130.8128),
            (serde_json::json!({ "note": 48.004 }), 130.8128),
            (serde_json::json!({ "note": "c3", "octave": 1 }), 261.6256),
            (serde_json::json!({ "freq": 220, "note": "c3" }), 220.0),
            (serde_json::json!({ "note": 0 }), 100.0),
            (serde_json::json!({ "note": "" }), 100.0),
        ] {
            let pitch = pitch_of(controls.clone());
            assert!((pitch - hz).abs() < 0.01, "{controls}: {pitch} Hz");
        }
        resolve(serde_json::json!({ "talkit": { "text": "hey", "pitch": 200 }, "note": "c3" }))
            .expect("an explicit pitch resolves");
        assert_eq!(asked().1.pitch, 200.0);
        let refused = resolve(serde_json::json!({ "talkit": { "text": "hey" }, "note": "c0" }))
            .expect_err("a note below C1 is refused");
        assert!(refused.contains("C1 to C7"), "{refused}");
        // The word plays to its end; a release hands the gate to the hap.
        assert!(matches!(sample.hold, rustel_audio::SampleHold::Slice));
        let gated = resolve(serde_json::json!({
            "talkit": { "text": "hey" }, "release": 0.2
        }))
        .expect("gated speech resolves");
        assert!(matches!(
            gated.sample.expect("a sample").hold,
            rustel_audio::SampleHold::Hap
        ));
        // `speed` is the playback rate, 0 the same per-hap no-op as a sample.
        let fast = resolve(serde_json::json!({ "talkit": { "text": "hey" }, "speed": 2 }))
            .expect("fast speech resolves");
        assert_eq!(fast.sample.expect("a sample").playback_rate, 2.0);
        let silent = resolve(serde_json::json!({ "talkit": { "text": "hey" }, "speed": 0 }))
            .expect("speed 0 mutes rather than refusing");
        assert!(silent.sample.expect("a sample").muted);
        // The refusals name the setting, not the host.
        let refused = resolve(serde_json::json!({ "talkit": "hey" }))
            .expect_err("a bare string names no speech object");
        assert!(refused.contains("talkit must be an object"), "{refused}");
        let refused = resolve(serde_json::json!({ "talkit": { "text": ["hey"] } }))
            .expect_err("non-text talkit is refused");
        assert!(refused.contains("talkit text must be text"), "{refused}");
        for (fields, says) in [
            (
                serde_json::json!({ "text": "hey", "timbre": "warm" }),
                "`timbre` is not a setting",
            ),
            (
                serde_json::json!({ "text": "hey", "pitch": "high" }),
                "pitch takes 50 to 500",
            ),
            (
                serde_json::json!({ "text": "hey", "v": "little" }),
                "little-robot",
            ),
        ] {
            let refused = resolve(serde_json::json!({ "talkit": fields }))
                .expect_err("a bad setting is refused");
            assert!(refused.contains(says), "{refused}");
        }
        // A host that cannot speak says so rather than playing a synth.
        let refused = super::resolve_voice_with_samples(
            &serde_json::json!({ "talkit": { "text": "hello" } }),
            1,
            0.25,
            0.0,
            48_000,
            0.5,
            &super::BundledOnly,
        )
        .expect_err("an unspeaking host refuses");
        assert!(refused.contains("talkit needs a sample bank"), "{refused}");
    }

    #[test]
    fn native_synth_names_match_the_generator_surface() {
        for name in [
            "white", "pink", "blue", "brown", "crackle", "bytebeat", "bus", "supersaw", "pulse",
            "sbd", "sine", "sin", "triangle", "tri", "square", "sqr", "sawtooth", "saw", "user",
            "TRIANGLE", "one",
        ] {
            assert!(super::is_native_synth_sound(name), "missed {name:?}");
        }
        for name in ["bd", "hh", "Supersaw", "custom"] {
            assert!(
                !super::is_native_synth_sound(name),
                "misclassified {name:?}"
            );
        }
    }

    // Accept scalar, pair and colon-packed diode amounts. An adjacent distort
    // control keeps its own algorithm.
    #[test]
    fn the_diode_control_names_the_diode_waveshaper() {
        let diode_algorithm = rustel_audio::DISTORTION_ALGORITHMS
            .iter()
            .position(|name| *name == "diode")
            .expect("the diode algorithm is in the table") as u8;
        let controls = |value: serde_json::Value| {
            super::resolve_voice(&value, 1, 0.25, 0.0, 48_000, 0.5)
                .expect("voice resolves")
                .controls
                .distort
                .expect("the diode control built a distortion stage")
        };
        let scalar = controls(serde_json::json!({ "s": "sine", "diode": 1.0 }));
        assert_eq!(scalar.algorithm, diode_algorithm, "diode names its shape");
        assert_eq!(scalar.amount, 1.0);
        assert_eq!(
            f64::from(scalar.postgain),
            1.0,
            "a scalar leaves volume alone"
        );

        let pair = controls(serde_json::json!({ "s": "sine", "diode": [2.5, 0.6] }));
        assert_eq!(pair.algorithm, diode_algorithm);
        assert_eq!(pair.amount, 2.5);
        assert_eq!(pair.postgain, 0.6, "the pair's volume rides");

        let packed = controls(serde_json::json!({ "s": "sine", "diode": "1" }));
        assert_eq!(packed.algorithm, diode_algorithm);
        assert_eq!(packed.amount, 1.0);

        let packed_pair = controls(serde_json::json!({ "s": "sine", "diode": "2.5:.6" }));
        assert_eq!(packed_pair.amount, 2.5);
        assert_eq!(packed_pair.postgain, 0.6);

        // An explicit `distort` keeps its own algorithm and amount.
        let distort = controls(serde_json::json!({
            "s": "sine", "diode": 1.0, "distort": 2.0, "distorttype": "fold"
        }));
        let fold_algorithm = rustel_audio::DISTORTION_ALGORITHMS
            .iter()
            .position(|name| *name == "fold")
            .expect("fold is in the table") as u8;
        assert_eq!(distort.algorithm, fold_algorithm);
        assert_eq!(distort.amount, 2.0);

        // A non-number that is not an amount pair is an error, not silence.
        let refused = super::resolve_voice(
            &serde_json::json!({ "s": "sine", "diode": "loud" }),
            1,
            0.25,
            0.0,
            48_000,
            0.5,
        )
        .expect_err("a word is not a distortion amount");
        assert!(refused.contains("diode"), "{refused}");
    }

    // A diode modulator uses the amount as its base and stays inert without diode.
    #[test]
    fn a_diode_modulator_rides_the_distortion_amount() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "diode", "rate": 2}}}}}}"#)
        };

        let (lfos, _, _) = mods(&lfo(r#""diode": 1.0, "#));
        let slot = lfos[0].expect("a diode modulator resolves when diode is set");
        assert_eq!(slot.target, rustel_audio::ModTarget::Distort);
        assert_eq!(f64::from(slot.param_base), 1.0, "the amount is the base");

        let (lfos, _, _) = mods(&lfo(""));
        assert!(
            lfos[0].is_none(),
            "the diode modulator must be inert with no diode node"
        );
    }

    /// A stretched voice's start time is pulled back by the phase vocoder's
    /// latency before scheduling anything: the reference's 0.04 s, plus the
    /// frames this vocoder emits later than one run a render quantum at a time.
    #[test]
    fn a_stretched_voice_is_pulled_back_by_the_vocoder_latency() {
        let frame = |value: serde_json::Value, at: f64| {
            super::resolve_voice(&value, 1, 0.5, at, 48_000, 0.5)
                .expect("voice resolves")
                .onset_frame
        };
        let plain = frame(serde_json::json!({ "note": "c3" }), 1.0);
        let stretched = frame(serde_json::json!({ "note": "c3", "stretch": 1.7 }), 1.0);
        assert_eq!(plain, 48_000, "unstretched onset should sit on its beat");
        assert_eq!(
            stretched,
            48_000 - 1_920 - 127,
            "a stretched onset must lead its beat by the vocoder latency"
        );

        // An onset that would land before the render clamps rather than
        // failing: WebAudio treats a past start time as "start now".
        let early = frame(serde_json::json!({ "note": "c3", "stretch": 1.7 }), 0.0);
        assert_eq!(early, 0, "a first-beat stretch must clamp, not underflow");
    }

    /// A soundfont with no note of its own plays c3, an octave above the
    /// sampler's default. The two defaults live in different places
    /// upstream, and using the sampler's for both put every noteless
    /// `gm_*` voice an octave low.
    #[test]
    fn a_noteless_soundfont_defaults_an_octave_above_a_noteless_sample() {
        let midi_for = super::sample_default_midi;
        assert_eq!(
            midi_for("gm_flute"),
            48.0,
            "a gm_* soundfont defaults to c3"
        );
        assert_eq!(
            midi_for("bd"),
            36.0,
            "an ordinary sample bank keeps midi 36"
        );
    }

    // Applying a control to a bare value stores it under `value`, not `note`.
    // That key must not override the source's default pitch.
    #[test]
    fn a_bare_value_key_is_not_a_note() {
        let hz = |value: serde_json::Value| {
            super::resolve_voice(&value, 1, 0.5, 0.0, 48_000, 0.5)
                .expect("voice resolves")
                .freq_hz
        };
        let default_hz = 440.0 * 2f32.powf((36.0 - 69.0) / 12.0);
        let with_value_key = hz(serde_json::json!({ "release": 0.401, "value": "C3" }));
        assert!(
            (with_value_key - default_hz).abs() < 0.01,
            "a `value` key must not set the pitch: got {with_value_key} Hz, \
         strudel.cc's default is {default_hz} Hz"
        );
        // A real `note` still wins, so this does not blunt the normal path.
        let with_note = hz(serde_json::json!({ "release": 0.401, "note": "c3" }));
        assert!(
            (with_note - default_hz).abs() > 1.0,
            "an explicit note should not collapse to the default"
        );
    }

    // JS `note || defaultNote` replaces a synth's falsy note. Samples retain it.
    #[test]
    fn a_falsy_note_takes_the_synth_default_but_not_the_samplers() {
        let hz = |value: serde_json::Value| {
            super::resolve_voice(&value, 1, 0.5, 0.0, 48_000, 0.5)
                .expect("voice resolves")
                .freq_hz
        };
        let c2 = 440.0 * 2f32.powf((36.0 - 69.0) / 12.0);
        let f1 = 440.0 * 2f32.powf((29.0 - 69.0) / 12.0);

        // `note(0)` is the reachable one: an empty or null note is refused by
        // the mini parser long before a hap exists, so only zero arrives here.
        let got = hz(serde_json::json!({ "s": "sine", "note": 0 }));
        assert!(
            (got - c2).abs() < 0.01,
            "a zero note gave {got} Hz instead of the default {c2}"
        );
        // The source's own default still applies underneath the fallback.
        let sbd = hz(serde_json::json!({ "s": "sbd", "note": 0 }));
        assert!((sbd - f1).abs() < 0.01, "sbd falsy note gave {sbd} Hz");

        // A real note is untouched, including a legitimately low one.
        let c4 = 440.0 * 2f32.powf((60.0 - 69.0) / 12.0);
        let pitched = hz(serde_json::json!({ "s": "sine", "note": 60 }));
        assert!(
            (pitched - c4).abs() < 0.01,
            "note(60) moved to {pitched} Hz"
        );
        let low = hz(serde_json::json!({ "s": "sine", "note": 1 }));
        let midi_one = 440.0 * 2f32.powf((1.0 - 69.0) / 12.0);
        assert!((low - midi_one).abs() < 0.01, "note(1) moved to {low} Hz");
    }

    #[test]
    fn diagnostic_logging_scope_is_nested_and_panic_safe() {
        super::DIRECT_DIAGNOSTIC_LOGGING.with(|logging| logging.set(Some(true)));
        super::with_diagnostic_policy(false, || {
            assert!(!super::direct_diagnostic_logging());
            super::with_diagnostic_policy(true, || {
                assert!(super::direct_diagnostic_logging());
            });
            assert!(!super::direct_diagnostic_logging());
        });
        assert!(super::direct_diagnostic_logging());

        let _ = std::panic::catch_unwind(|| {
            super::with_diagnostic_policy(false, || panic!("test unwind"));
        });
        assert!(super::direct_diagnostic_logging());
        super::COLLECTED_NOTICES.with(|collected| assert!(collected.borrow().is_none()));
    }

    /// A library host writes nothing to stderr unless it asks to: outside a
    /// scope, a thread follows the process-wide default, which starts off.
    #[test]
    fn a_thread_outside_a_scope_follows_the_quiet_default() {
        std::thread::spawn(|| {
            assert!(!super::default_direct_diagnostic_logging());
            assert!(!super::direct_diagnostic_logging());
            super::with_diagnostic_policy(true, || {
                assert!(super::direct_diagnostic_logging());
            });
            assert!(!super::direct_diagnostic_logging());
        })
        .join()
        .expect("diagnostic policy thread");
    }

    /// With direct logging off, a scope hands its host each distinct notice
    /// once, and a nested scope's notices stay its own. A plugin notice
    /// comes back with direct logging on too.
    #[test]
    fn a_quiet_scope_returns_its_notices_deduplicated() {
        let duck_to_nowhere = || {
            resolve_voice(
                &object(r#"{"s": "sine", "duckorbit": 99}"#).into(),
                0,
                0.5,
                0.0,
                48_000,
                0.5,
            )
            .expect("the voice plays without its duck target")
        };
        let ((), notices) = super::with_diagnostic_policy(false, || {
            duck_to_nowhere();
            let ((), inner) = super::with_diagnostic_policy(false, || {
                duck_to_nowhere();
            });
            assert_eq!(inner.len(), 1);
            duck_to_nowhere();
        });
        assert_eq!(
            notices,
            vec![super::VoiceNotice {
                message: "duck target orbit 99 does not exist".into(),
                record: serde_json::json!({
                    "duck_skipped": { "message": "duck target orbit 99 does not exist" }
                }),
            }]
        );

        let (_, printed) = super::with_diagnostic_policy(true, duck_to_nowhere);
        assert!(printed.is_empty());

        let request = super::PluginRequest {
            instrument: false,
            name: "delay",
            preset: None,
            params: &[],
        };
        let ((), kept) = super::with_diagnostic_policy(true, || {
            for _ in 0..2 {
                super::plugin_value_skipped(&request, "Delay has no parameter 'mix'");
            }
        });
        let kept: Vec<&str> = kept.iter().map(|notice| notice.message.as_str()).collect();
        assert_eq!(kept, ["vst value skipped: Delay has no parameter 'mix'"]);
    }

    /// A notice whose record has no `message` of its own still reads as a
    /// sentence.
    #[test]
    fn record_only_notices_carry_a_readable_message() {
        let partials = vec![1.0; 2048];
        let voices = [
            serde_json::json!({ "s": "sawtooth", "partials": partials }),
            serde_json::json!({ "s": "sine", "room": 0.5, "ir": "nowhere" }),
        ];
        let ((), notices) = super::with_diagnostic_policy(false, || {
            for voice in &voices {
                resolve_voice(voice, 0, 0.5, 0.0, 48_000, 0.5).expect("the voice still plays");
            }
        });
        let messages: Vec<&str> = notices
            .iter()
            .map(|notice| notice.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "2048 partials requested; the first 2047 play",
                "impulse response 'nowhere' is not a known sound; the generated reverb plays",
            ]
        );
    }

    /// `fmwave` names the modulator's shape per operator, unsuffixed for the
    /// first. An unknown name is a score error rather than a silent sine,
    /// which would leave a typo sounding plausible but wrong.
    #[test]
    fn fmwave_names_resolve_per_operator_and_reject_typos() {
        let resolved = resolve_voice(
            &serde_json::json!({
                "s": "sine", "note": "c3", "fmi": 4, "fmwave": "square",
                "fmi2": 2, "fmwave2": "brown", "fmi3": 3, "fmwave3": "blue"
            }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
        )
        .expect("fm with per-operator waveforms");
        let fm = resolved.controls.fm.expect("fm controls");
        assert_eq!(
            fm.operators[0].expect("operator 1").waveform,
            rustel_audio::FmWave::Square
        );
        assert_eq!(
            fm.operators[1].expect("operator 2").waveform,
            rustel_audio::FmWave::Noise(2)
        );
        assert_eq!(
            fm.operators[2].expect("operator 3").waveform,
            rustel_audio::FmWave::Noise(4)
        );
        // Unsuffixed defaults to sine when absent.
        let plain = resolve_voice(
            &serde_json::json!({ "s": "sine", "note": "c3", "fmi": 4 }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
        )
        .expect("fm without a named waveform");
        assert_eq!(
            plain.controls.fm.expect("fm").operators[0]
                .expect("operator 1")
                .waveform,
            rustel_audio::FmWave::Sine
        );

        let error = resolve_voice(
            &serde_json::json!({ "s": "sine", "note": "c3", "fmi": 4, "fmwave": "sqaure" }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
        )
        .expect_err("a misspelled waveform must be refused");
        assert!(
            error.contains("unsupported fmwave"),
            "unexpected refusal: {error}"
        );
    }

    #[test]
    fn a_bus_name_gives_its_send_receiver_and_modulator_one_slot() {
        #[derive(Default)]
        struct Named(BusNames);
        impl SampleLookup for Named {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> SampleResolution {
                SampleResolution::Unknown
            }
            fn bus_names(&self) -> Option<&BusNames> {
                Some(&self.0)
            }
        }
        let host = Named::default();
        let resolve = |value: serde_json::Value, host: &dyn SampleLookup| {
            resolve_voice_with_samples(&value, 0, 0.5, 0.0, 48_000, 0.5, host)
        };
        let top = (rustel_audio::MAX_BUSES - 1) as u8;
        let send = resolve(serde_json::json!({ "s": "sine", "bus": "move_0" }), &host);
        assert_eq!(send.expect("a named send").controls.bus, Some(top));
        let receiver = resolve(serde_json::json!({ "s": "bus", "n": "move_0" }), &host);
        assert_eq!(
            receiver.expect("a named receiver").synth,
            Some(rustel_audio::SynthSource::Bus { bus: top })
        );
        let modulated = resolve(
            serde_json::json!({ "s": "saw", "cutoff": 800, "bmod": { "a": { "b": "move_0" } } }),
            &host,
        );
        let bus_mod = modulated.expect("a named modulator").controls.bus_mods[0];
        assert_eq!(bus_mod.map(|bus_mod| bus_mod.bus), Some(top));
        // `"1"` is bus 1, and a number keeps its slot off the names.
        let numbered = resolve(serde_json::json!({ "s": "sine", "bus": "1" }), &host);
        assert_eq!(numbered.expect("a number in quotes").controls.bus, Some(1));
        // Text that is not a finite number is a name.
        for (index, text) in ["NaN", "inf", "infinity"].into_iter().enumerate() {
            let named = resolve(serde_json::json!({ "s": "sine", "bus": text }), &host);
            let slot = named.expect("a name").controls.bus;
            assert_eq!(slot, Some(top - 1 - index as u8), "{text}");
        }
        // A number in quotes reserves its slot, as the number does.
        let reserving = Named::default();
        let quoted = resolve(serde_json::json!({ "s": "sine", "bus": "15" }), &reserving);
        assert_eq!(quoted.expect("a number in quotes").controls.bus, Some(top));
        let named = resolve(
            serde_json::json!({ "s": "sine", "bus": "drums" }),
            &reserving,
        );
        assert_eq!(named.expect("a name").controls.bus, Some(top - 1));

        let refused = resolve(
            serde_json::json!({ "s": "sine", "bus": "move_0" }),
            &BundledOnly,
        );
        assert!(refused.expect_err("no names").contains("bus name `move_0`"));
    }

    /// A note below a loaded font's range names the range, rather than a
    /// load that never failed.
    #[test]
    fn a_note_outside_a_loaded_font_names_its_range() {
        struct Clarinet;
        impl SampleLookup for Clarinet {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> SampleResolution {
                SampleResolution::Failed
            }
            fn note_range(&self, _s: &str, _n: f64) -> Option<(f64, f64)> {
                Some((48.0, 96.0))
            }
        }
        let error = resolve_voice_with_samples(
            &serde_json::json!({ "s": "gm_clarinet", "note": 36 }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
            &Clarinet,
        )
        .expect_err("no zone at 36");
        assert!(
            error.contains("has no note at midi 36: it plays midi 48 to 96"),
            "{error}"
        );
        // A note inside the range that falls between its zones.
        let error = resolve_voice_with_samples(
            &serde_json::json!({ "s": "gm_clarinet", "note": 60 }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
            &Clarinet,
        )
        .expect_err("a gap at 60");
        assert!(
            error.contains("has no note at midi 60: it has gaps between midi 48 and 96"),
            "{error}"
        );
        // A check tells it apart from a font that failed to load.
        let error = resolve_voice_with_samples_detailed(
            &serde_json::json!({ "s": "gm_clarinet", "note": 36 }),
            0,
            0.5,
            0.0,
            0.0,
            48_000,
            0.5,
            &Clarinet,
        )
        .expect_err("no zone at 36");
        assert!(matches!(error, VoiceError::NoteOutsideFont(_)), "{error}");
    }

    /// A bank named by digits plays: mini-notation reads `s("808")` as a
    /// number, and the sound is looked up by its spelling, as on strudel.cc.
    #[test]
    fn a_bank_named_by_digits_plays() {
        struct Digits;
        impl SampleLookup for Digits {
            fn resolve(&self, s: &str, _n: f64, _midi: f64) -> SampleResolution {
                BundledOnly.resolve(if s == "808" { "bd" } else { s }, 0.0, 36.0)
            }
        }
        let event = resolve_voice_with_samples(
            &serde_json::json!({ "s": 808 }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
            &Digits,
        )
        .expect("808 plays");
        assert!(event.sample.is_some());
        assert_eq!(js_number_spelling(&serde_json::Number::from(808)), "808");
        assert_eq!(
            js_number_spelling(&serde_json::Number::from_f64(0.5).unwrap()),
            "0.5"
        );
        assert_eq!(
            js_number_spelling(&serde_json::Number::from_f64(-0.0).unwrap()),
            "0"
        );
    }

    #[test]
    fn one_and_blue_are_synths_unless_a_sample_has_the_name() {
        struct HasThem;
        impl SampleLookup for HasThem {
            fn resolve(&self, s: &str, _n: f64, _midi: f64) -> SampleResolution {
                let named = matches!(s, "one" | "blue");
                BundledOnly.resolve(if named { "bd" } else { s }, 0.0, 36.0)
            }
        }
        for name in ["one", "blue"] {
            let resolve = |host: &dyn SampleLookup, value: serde_json::Value| {
                resolve_voice_with_samples(&value, 0, 0.5, 0.0, 48_000, 0.5, host)
                    .expect("it plays")
            };
            // An empty note, as a fractional transpose leaves, is the
            // synth's default pitch.
            for value in [
                serde_json::json!({ "s": name }),
                serde_json::json!({ "s": name, "note": "" }),
                serde_json::json!({ "s": name, "n": "c3" }),
            ] {
                let synth = resolve(&BundledOnly, value);
                assert!(synth.synth.is_some(), "{name}");
                assert!(synth.sample.is_none(), "{name}");
            }
            let sample = resolve(&HasThem, serde_json::json!({ "s": name }));
            assert_eq!(sample.synth, None, "{name}");
            assert!(sample.sample.is_some(), "{name}");
        }

        // While the banks are still on their way, the note waits for them.
        struct Pending;
        impl SampleLookup for Pending {
            fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> SampleResolution {
                SampleResolution::Loading
            }
        }
        let waiting = resolve_voice_with_samples(
            &serde_json::json!({ "s": "blue", "note": "" }),
            0,
            0.5,
            0.0,
            48_000,
            0.5,
            &Pending,
        );
        assert!(
            waiting
                .as_ref()
                .is_err_and(|error| error.contains("still loading")),
            "{waiting:?}"
        );
    }

    use super::*;

    fn object(json: &str) -> serde_json::Map<String, serde_json::Value> {
        match serde_json::from_str(json).expect("test json") {
            serde_json::Value::Object(map) => map,
            other => panic!("expected object, got {other}"),
        }
    }

    /// What a [`Stretcher`] was asked for: the region, and the ratio.
    type StretchAsk = (rustel_audio::time_stretch::Region, f64);

    /// A host whose sample is one second long and whose stretch is the ratio
    /// of the region it was asked for.
    struct Stretcher {
        asked: std::cell::RefCell<Vec<StretchAsk>>,
    }

    impl SampleLookup for Stretcher {
        fn resolve(&self, _s: &str, _n: f64, _midi: f64) -> SampleResolution {
            SampleResolution::Found {
                id: rustel_audio::SampleId(7),
                transpose: 0.0,
                duration_secs: 1.0,
                loop_secs: None,
                envelope_peak: 1.0,
                soundfont: false,
            }
        }

        fn time_stretch(
            &self,
            _s: &str,
            _n: f64,
            _midi: f64,
            region: rustel_audio::time_stretch::Region,
            ratio: f64,
        ) -> SampleResolution {
            self.asked.borrow_mut().push((region, ratio));
            let source = region.1 - region.0;
            SampleResolution::Found {
                id: rustel_audio::SampleId(8),
                transpose: 0.0,
                duration_secs: source * ratio,
                loop_secs: None,
                envelope_peak: 1.0,
                soundfont: false,
            }
        }
    }

    #[test]
    fn time_stretch_plays_the_derived_sample_and_leaves_a_ratio_of_one_alone() {
        let host = Stretcher {
            asked: std::cell::RefCell::new(Vec::new()),
        };
        let stretched = sample_controls(&object(r#"{"s":"pad","timeStretch":2}"#), &host)
            .expect("a stretched sample")
            .expect("a sample");
        assert_eq!(stretched.sample, rustel_audio::SampleId(8));
        assert_eq!(
            stretched.playback_rate, 1.0,
            "the derived body plays at rate 1"
        );
        assert_eq!(*host.asked.borrow(), vec![((0.0, 1.0), 2.0)]);
        assert_eq!((stretched.begin, stretched.end), (0.0, 1.0));

        // A ratio of one is the sample itself: the host is never asked, so no
        // extra slot is seated.
        let unchanged = sample_controls(&object(r#"{"s":"pad","timeStretch":1}"#), &host)
            .expect("an unchanged sample")
            .expect("a sample");
        assert_eq!(unchanged.sample, rustel_audio::SampleId(7));
        assert_eq!(
            host.asked.borrow().len(),
            1,
            "nothing asked for a ratio of one"
        );
    }

    #[test]
    fn a_slice_plays_its_part_of_the_whole_body_and_a_region_plays_its_own() {
        let host = Stretcher {
            asked: std::cell::RefCell::new(Vec::new()),
        };
        // `slice(8, 5)` marks its note with `_slices`: the bounds are positions
        // in the whole sample, so every slice shares one body of the whole.
        let slice = sample_controls(
            &object(r#"{"s":"horn","timeStretch":0.5,"begin":0.625,"end":0.75,"_slices":8}"#),
            &host,
        )
        .expect("a stretched slice")
        .expect("a sample");
        assert_eq!((slice.begin, slice.end), (0.625, 0.75));

        // A pair the score wrote is the region the body holds, played whole.
        let region = sample_controls(
            &object(r#"{"s":"horn","timeStretch":0.5,"begin":0.25,"end":0.75}"#),
            &host,
        )
        .expect("a stretched region")
        .expect("a sample");
        assert_eq!((region.begin, region.end), (0.0, 1.0));
        assert_eq!(
            *host.asked.borrow(),
            vec![((0.0, 1.0), 0.5), ((0.25, 0.75), 0.5)]
        );
    }

    #[test]
    fn an_impossible_time_stretch_is_refused_with_its_ratio() {
        let host = Stretcher {
            asked: std::cell::RefCell::new(Vec::new()),
        };
        for ratio in [-0.01, 0.0, 40.0] {
            let refused = sample_controls(
                &object(&format!(r#"{{"s":"pad","timeStretch":{ratio}}}"#)),
                &host,
            );
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|error| error.to_string().contains("timeStretch")),
                "{ratio}"
            );
        }
        assert!(host.asked.borrow().is_empty());
    }

    // An invalid duck target reports a notice and is skipped; the voice still plays.
    #[test]
    fn unusable_duck_targets_are_skipped_and_never_refuse_the_voice() {
        // Fractional target: no such orbit - voice plays with no duck.
        let duck = duck_controls(&object(r#"{"duckorbit": 0.1}"#)).expect("no refusal");
        assert!(duck.is_none(), "duck(0.1) must degrade to no duck");
        // Out-of-range and non-numeric targets: same skip.
        assert!(
            duck_controls(&object(r#"{"duckorbit": 99}"#))
                .expect("no refusal")
                .is_none()
        );
        assert!(
            duck_controls(&object(r#"{"duckorbit": "x"}"#))
                .expect("no refusal")
                .is_none()
        );
        // A list keeps its valid targets while skipping the bad one.
        let duck = duck_controls(&object(r#"{"duckorbit": [0, 0.1, 2]}"#))
            .expect("no refusal")
            .expect("valid targets remain");
        let orbits: Vec<u8> = duck.targets.iter().flatten().map(|t| t.orbit).collect();
        assert_eq!(orbits, vec![0, 2]);
        // JS object keys are strings: "2" ducks orbit 2.
        let duck = duck_controls(&object(r#"{"duckorbit": "2"}"#))
            .expect("no refusal")
            .expect("string target");
        assert_eq!(duck.targets[0].map(|t| t.orbit), Some(2));
        // Per-index parameter lists use index-0 fallback: depth "1:0.5" over
        // orbits "2:3".
        let duck = duck_controls(&object(
            r#"{"duckorbit": [2, 3], "duckdepth": [1, 0.5], "duckattack": 0.2}"#,
        ))
        .expect("no refusal")
        .expect("multi-target duck");
        let targets: Vec<_> = duck.targets.iter().flatten().collect();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].orbit, 2);
        assert_eq!(targets[0].depth, 1.0);
        assert_eq!(targets[1].orbit, 3);
        assert_eq!(targets[1].depth, 0.5);
        assert_eq!(targets[1].attack_secs, 0.2);
    }

    // Distortion modulators resolve only when the corresponding control builds a node.
    #[test]
    fn the_distortion_worklet_params_are_modulatable_when_their_node_exists() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |control: &str, extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#)
        };

        for (control, base, extra) in [
            ("coarse", 4.0, r#""coarse": 4, "#),
            ("crush", 8.0, r#""crush": 8, "#),
            ("shape", 0.5, r#""shape": 0.5, "#),
            ("shapevol", 1.0, r#""shape": 0.5, "#),
        ] {
            let (lfos, _, _) = mods(&lfo(control, extra));
            let slot = lfos[0].unwrap_or_else(|| panic!("{control} modulator should resolve"));
            assert_eq!(
                f64::from(slot.param_base),
                base,
                "{control} modulator took the wrong param base"
            );
            // Same modulator, control absent: no node, so no slot.
            let (lfos, _, _) = mods(&lfo(control, ""));
            assert!(
                lfos[0].is_none(),
                "{control} modulator must be inert with no {control} node"
            );
        }
    }

    // A banked wavetable and its direct spelling must classify the same:
    // the gates test the bank-prefixed name, as selection does.
    #[test]
    fn a_banked_wavetable_gates_like_its_direct_spelling() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        // An oscillator name under a bank that lacks it falls back to the
        // oscillator, and its pitch still rides the frequency.
        let (banked, _, _) = mods(
            r#"{"s": "sine", "bank": "no_such_bank", "lfo": {"a": {"control": "note", "rate": 2}}}"#,
        );
        let slot = banked[0].expect("the fallback oscillator resolves the pitch target");
        assert_eq!(
            slot.param_base, 220.0,
            "a banked-but-missing oscillator rides its frequency, not detune"
        );

        for control in ["note", "s", "freq", "frequency", "wt", "detune", "warp"] {
            let lfo = format!(r#""lfo": {{"a": {{"control": "{control}", "rate": 2}}}}"#);
            let direct = format!(r#"{{"s": "wt_digital_basique", {lfo}}}"#);
            let banked = format!(r#"{{"s": "basique", "bank": "wt_digital", {lfo}}}"#);
            let (direct, _, _) = mods(&direct);
            let (banked, _, _) = mods(&banked);
            let direct = &direct[0];
            let banked = &banked[0];
            match (direct, banked) {
                (Some(direct), Some(banked)) => {
                    assert_eq!(
                        (direct.param_base, direct.min, direct.max),
                        (banked.param_base, banked.min, banked.max),
                        "{control} modulates both spellings the same way"
                    );
                }
                (None, None) => {}
                pair => panic!("{control}: the gate differs between spellings: {pair:?}"),
            }
        }
    }

    // Synth pitch modulation uses frequency; samples use detune in cents with base 0.
    #[test]
    fn a_pitch_modulator_rides_detune_on_a_sample_and_frequency_on_a_synth() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |sound: &str, control: &str| {
            format!(r#"{{"s": "{sound}", "lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#)
        };

        for control in ["note", "s", "freq", "frequency"] {
            let (lfos, _, _) = mods(&lfo("sawtooth", control));
            let slot = lfos[0].expect("an oscillator resolves the pitch target");
            assert_eq!(
                slot.param_base, 220.0,
                "{control} on an oscillator rides its frequency"
            );
            assert_eq!(slot.min, 20.0 - 220.0, "and takes the frequency clamp");

            let (lfos, _, _) = mods(&lfo("bd", control));
            let slot = lfos[0].expect("a sample resolves the pitch target too");
            // detune reads 0, and a relative depth counts a param at 0 as 1.
            // A relative depth of 2 is then two cents, not two notes.
            assert_eq!(
                slot.param_base, 0.0,
                "{control} on a sample rides detune, which reads 0"
            );
            // 1 is under the 30 the frequency clamp needs, so no clamp is
            // imposed and the range stays the LFO's own: dcoffset·depth up
            // to one depth above it.
            assert_eq!(slot.min, -0.5, "{control} on a sample takes no clamp");
            assert_eq!(slot.max, 0.5, "{control} on a sample takes no clamp");
        }
    }

    // The reference connects bus modulation before the waveshaper, bypassing the
    // frequency clamp that applies to an LFO.
    #[test]
    fn a_bus_modulator_takes_no_frequency_range_where_an_lfo_does() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };

        let (_, _, buses) =
            mods(r#"{"cutoff": 800, "bmod": {"a": {"control": "cutoff", "bus": 0, "depth": 2}}}"#);
        let bus = buses[0].expect("the bus modulator should resolve");
        assert_eq!(bus.min, f32::NEG_INFINITY, "a bus modulator is not clamped");
        assert_eq!(bus.max, f32::INFINITY, "a bus modulator is not clamped");

        // The same target, reached by an LFO, keeps the range the worklet is
        // given: 20 Hz to 24 kHz around the cutoff it adds to.
        let (lfos, _, _) =
            mods(r#"{"cutoff": 800, "lfo": {"a": {"control": "cutoff", "rate": 2}}}"#);
        let lfo = lfos[0].expect("the lfo should resolve");
        assert_eq!(lfo.min, 20.0 - 800.0);
        assert_eq!(lfo.max, 24_000.0 - 800.0);
    }

    /// The vowel node exposes five filter frequencies, but the shared
    /// signal's base and frequency range derive from the first one.
    #[test]
    fn the_vowel_formants_share_a_modulator_based_on_the_first_filter() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "vowel", "rate": 2}}}}}}"#)
        };

        let (lfos, _, _) = mods(&lfo(r#""vowel": "a", "#));
        let slot = lfos[0].expect("vowel should resolve");
        assert_eq!(slot.target, rustel_audio::ModTarget::VowelFreq);
        assert_eq!(slot.param_base, 660.0);
        assert_eq!(slot.min, 20.0 - 660.0);
        assert_eq!(slot.max, 24_000.0 - 660.0);

        let (lfos, _, _) = mods(&lfo(""));
        assert!(
            lfos[0].is_none(),
            "vowel must be inert when no formant bank was built"
        );
    }

    /// The pulse-width LFO exists only for a nonzero resolved sweep. Its
    /// paired defaults are already installed when a modulator reads either
    /// worklet param.
    #[test]
    fn the_pulse_width_lfo_params_are_modulatable_when_that_lfo_exists() {
        let mods = |control: &str, extra: &str| {
            let json =
                format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#);
            modulator_controls(&object(&json), 1.0, 0.1, 2.0, 0.5, 220.0)
                .expect("no refusal")
                .0[0]
        };

        let rate =
            mods("pwrate", r#""s": "pulse", "pwrate": 40, "#).expect("pwrate should resolve");
        assert_eq!(rate.target, rustel_audio::ModTarget::PulseWidthLfoRate);
        assert_eq!(rate.param_base, 40.0);
        assert_eq!(rate.min, 20.0 - 40.0);
        assert_eq!(rate.max, 24_000.0 - 40.0);

        let sweep =
            mods("pwsweep", r#""s": "pulse", "pwsweep": 0.4, "#).expect("pwsweep should resolve");
        assert_eq!(sweep.target, rustel_audio::ModTarget::PulseWidthLfoDepth);
        assert!((sweep.param_base - 0.4).abs() < 1e-6);
        // Supplying only pwrate creates the LFO with the default 0.3 sweep;
        // supplying only pwsweep creates it with rate 1.
        assert!(
            (mods("pwsweep", r#""s": "pulse", "pwrate": 2, "#)
                .expect("default sweep")
                .param_base
                - 0.3)
                .abs()
                < 1e-6
        );
        assert_eq!(
            mods("pwrate", r#""s": "pulse", "pwsweep": 0.4, "#)
                .expect("default rate")
                .param_base,
            1.0
        );

        for control in ["pwrate", "pwsweep"] {
            assert!(mods(control, r#""s": "pulse", "#).is_none());
            assert!(mods(control, r#""s": "pulse", "pwsweep": 0, "pwrate": 2, "#).is_none());
            assert!(mods(control, r#""s": "sine", "pwrate": 2, "#).is_none());
        }
    }

    /// A modulator on the tremolo's depth, skew or shape rides the value the
    /// node holds: the carrier gain's floor `max(1 − depth, 0)`, the skew after
    /// its shape-dependent default, and the shape's index. The modulator's
    /// relative depth counts a param at 0 as 1. With no tremolo in the chain
    /// there is nothing to modulate.
    #[test]
    fn tremolo_modulators_ride_the_param_values_not_the_controls() {
        use rustel_audio::ModTarget::{TremoloDepth, TremoloShape, TremoloSkew};
        let lfo = |extra: &str, control: &str| {
            let json = format!(
                r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2, "depth": 0.5}}}}}}"#
            );
            let (lfos, _, _) =
                modulator_controls(&object(&json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal");
            lfos[0]
        };

        let tremolo = r#""tremolo": 4, "#;
        for (extra, control, target, base) in [
            (tremolo, "tremolodepth", TremoloDepth, 0.0),
            (
                r#""tremolo": 4, "tremolodepth": 0.25, "#,
                "tremolodepth",
                TremoloDepth,
                0.75,
            ),
            (tremolo, "tremoloskew", TremoloSkew, 1.0),
            (
                r#""tremolo": 4, "tremoloshape": 1, "#,
                "tremoloskew",
                TremoloSkew,
                0.5,
            ),
            (
                r#""tremolo": 4, "tremoloskew": 0.3, "#,
                "tremoloskew",
                TremoloSkew,
                0.3,
            ),
            (
                r#""tremolo": 4, "tremoloshape": "saw", "#,
                "tremoloshape",
                TremoloShape,
                3.0,
            ),
            (
                r#""tremolo": 4, "tremoloshape": 7, "#,
                "tremoloshape",
                TremoloShape,
                2.0,
            ),
        ] {
            let slot = lfo(extra, control)
                .unwrap_or_else(|| panic!("{control} should resolve for {extra}"));
            assert_eq!(slot.target, target);
            assert!(
                (f64::from(slot.param_base) - base).abs() < 1e-6,
                "{control} for {extra} rode {} instead of {base}",
                slot.param_base
            );
            let current = if base == 0.0 { 1.0 } else { base };
            assert!(
                (f64::from(slot.depth) - 0.5 * current).abs() < 1e-6,
                "{control} for {extra}: a relative depth of 0.5 spans half the base"
            );
        }

        for control in ["tremolodepth", "tremoloskew", "tremoloshape"] {
            assert!(
                lfo("", control).is_none(),
                "{control} must be inert with no tremolo in the chain"
            );
        }
    }

    /// `delaytime` and `delaysync` both reach the orbit DelayNode's
    /// `delayTime`, whose value is seconds after sync conversion. With no
    /// active delay send that node is never built, so neither target
    /// resolves.
    #[test]
    fn the_orbit_delay_time_is_modulatable_under_both_control_names() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |control: &str, extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#)
        };

        for (control, extra, base) in [
            (
                "delaytime",
                r#""delay": 0.7, "delaytime": 0.2, "delayfeedback": 0.6, "#,
                0.2,
            ),
            // cps is 0.5, so delaysync 0.25 resolves to 0.5 seconds.
            (
                "delaysync",
                r#""delay": 0.7, "delaysync": 0.25, "delayfeedback": 0.6, "#,
                0.5,
            ),
        ] {
            let (lfos, _, _) = mods(&lfo(control, extra));
            let slot = lfos[0].unwrap_or_else(|| panic!("{control} should resolve"));
            assert_eq!(slot.target, rustel_audio::ModTarget::DelayTime);
            assert!((f64::from(slot.param_base) - base).abs() < 1e-6);

            let (lfos, _, _) = mods(&lfo(control, ""));
            assert!(
                lfos[0].is_none(),
                "{control} must be inert when no delay node was built"
            );
        }
    }

    /// `delayfeedback` reaches the feedback GainNode only when the orbit
    /// delay graph exists, and rides the clamped value assigned to its gain.
    #[test]
    fn the_orbit_delay_feedback_gain_is_modulatable_when_built() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "delayfeedback", "rate": 2}}}}}}"#)
        };

        let (lfos, _, _) = mods(&lfo(
            r#""delay": 0.7, "delaytime": 0.2, "delayfeedback": 1.5, "#,
        ));
        let slot = lfos[0].expect("delayfeedback should resolve");
        assert_eq!(slot.target, rustel_audio::ModTarget::DelayFeedback);
        assert!((slot.param_base - 0.98).abs() < 1e-6);

        let (lfos, _, _) = mods(&lfo(""));
        assert!(
            lfos[0].is_none(),
            "delayfeedback must be inert when no delay node was built"
        );
    }

    /// A modulator on a compressor param rides the value the node holds:
    /// ratio 10, knee 10, attack 0.005 and release 0.05 by default, an
    /// explicit setting clamped into its param's range, and no modulation at
    /// all when no `compressor` built the node.
    #[test]
    fn compressor_modulators_ride_the_values_the_node_holds() {
        use rustel_audio::ModTarget::{
            CompressorAttack, CompressorKnee, CompressorRatio, CompressorRelease,
            CompressorThreshold,
        };
        let lfo = |extra: &str, control: &str| {
            let json =
                format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#);
            let (lfos, _, _) =
                modulator_controls(&object(&json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal");
            lfos[0]
        };

        let compressor = r#""compressor": -20, "#;
        for (extra, control, target, base) in [
            (compressor, "compressorRatio", CompressorRatio, 10.0),
            (compressor, "compressorKnee", CompressorKnee, 10.0),
            (compressor, "compressorAttack", CompressorAttack, 0.005),
            (compressor, "compressorRelease", CompressorRelease, 0.05),
            (
                r#""compressor": -20, "compressorRelease": 0.2, "#,
                "compressorRelease",
                CompressorRelease,
                0.2,
            ),
            (
                r#""compressor": -20, "compressorRatio": 50, "#,
                "compressorRatio",
                CompressorRatio,
                20.0,
            ),
            (
                r#""compressor": -120, "#,
                "compressor",
                CompressorThreshold,
                -100.0,
            ),
        ] {
            let slot = lfo(extra, control)
                .unwrap_or_else(|| panic!("{control} should resolve for {extra}"));
            assert_eq!(slot.target, target);
            assert!(
                (f64::from(slot.param_base) - base).abs() < 1e-6,
                "{control} for {extra} rode {} instead of {base}",
                slot.param_base
            );
            assert!(
                (f64::from(slot.depth) - base).abs() < 1e-6,
                "{control} for {extra}: a relative depth of 1 spans the base"
            );
        }

        for control in ["compressorRatio", "compressorRelease"] {
            assert!(
                lfo("", control).is_none(),
                "{control} must be inert when no compressor node was built"
            );
        }
    }

    /// `fmi{k}` rides operator k's index and `fmh{k}` rides its frequency,
    /// `carrier × harmonicity`. Both resolve only when the operator exists.
    #[test]
    fn the_fm_operator_params_are_modulatable_where_their_operator_exists() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |control: &str, extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#)
        };
        let one = r#""fmi": 3, "fmh": 2, "#;
        let two = r#""fmi": 3, "fmi2": 5, "fmh2": 4, "#;

        for (control, base, extra) in [
            ("fmi", 3.0, one),
            // carrier 220 × fmh 2.
            ("fmh", 440.0, one),
            ("fmi2", 5.0, two),
            // carrier 220 × fmh2 4.
            ("fmh2", 880.0, two),
        ] {
            let (lfos, _, _) = mods(&lfo(control, extra));
            let slot = lfos[0].unwrap_or_else(|| panic!("{control} modulator should resolve"));
            assert_eq!(
                f64::from(slot.param_base),
                base,
                "{control} modulator took the wrong param base"
            );
        }

        // Operator 2 named nowhere: nothing to modulate, so both of its
        // params stay inert rather than landing on operator 1.
        for control in ["fmi2", "fmh2"] {
            let (lfos, _, _) = mods(&lfo(control, one));
            assert!(
                lfos[0].is_none(),
                "{control} must be inert when operator 2 was never built"
            );
        }
    }

    /// `lpdepth` and its relatives modulate the LFO that a filter builds for
    /// itself. They resolve only when the pattern sets a cutoff and at least
    /// one of rate/sync/depth/depthfrequency/shape/skew.
    ///
    /// `lprate`, `lpsync` and `lpshape` (and their hp/bp forms) stay refused,
    /// because the reference cannot modulate them.
    #[test]
    fn a_filters_own_lfo_params_are_modulatable_and_the_broken_ones_are_not() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let lfo = |control: &str, extra: &str| {
            format!(r#"{{{extra}"lfo": {{"a": {{"control": "{control}", "rate": 2}}}}}}"#)
        };
        // A cutoff plus one LFO control, so the filter builds its LFO.
        let lp = r#""cutoff": 800, "lprate": 2, "lpdepth": 0.5, "#;

        for (control, base) in [
            // depth resolves to `depth × cutoff` - 0.5 × 800.
            ("lpdepth", 400.0),
            ("lpdepthfrequency", 400.0),
            ("lpdc", -0.5),
            ("lpskew", 0.5),
        ] {
            let (lfos, _, _) = mods(&lfo(control, lp));
            let slot = lfos[0].unwrap_or_else(|| panic!("{control} should resolve"));
            assert_eq!(
                f64::from(slot.param_base),
                base,
                "{control} took the wrong param base"
            );
        }

        // A cutoff but no LFO control: the filter builds no LFO, so there is
        // no node for these to reach.
        for control in ["lpdepth", "lpdc", "lpskew"] {
            let (lfos, _, _) = mods(&lfo(control, r#""cutoff": 800, "#));
            assert!(
                lfos[0].is_none(),
                "{control} must be inert when the filter built no LFO"
            );
        }

        for control in [
            "lprate", "lpsync", "lpshape", "hprate", "hpsync", "hpshape", "bprate", "bpsync",
            "bpshape",
        ] {
            assert!(
                filter_lfo_control(control).is_none(),
                "{control} cannot be modulated strudel.cc and must stay refused"
            );
        }
    }

    #[test]
    fn filter_lfo_shape_names_select_the_documented_waveforms() {
        let shape = |gate: &str, control: &str, value: &str| {
            let json = format!(r#"{{"{gate}": 800, "{control}": "{value}"}}"#);
            let (lfos, _, _) = modulator_controls(&object(&json), 1.0, 0.1, 0.0, 0.5, 220.0)
                .expect("documented filter LFO shape");
            lfos[0].expect("the filter shape builds its LFO")
        };

        for (value, expected) in [
            ("tri", 0),
            ("triangle", 0),
            ("sine", 1),
            ("ramp", 2),
            ("saw", 3),
            ("square", 4),
        ] {
            assert_eq!(shape("cutoff", "lpshape", value).shape, expected, "{value}");
        }
        assert_eq!(shape("hcutoff", "hpshape", "saw").shape, 3);
        assert_eq!(shape("bandf", "bpshape", "square").shape, 4);

        let error = modulator_controls(
            &object(r#"{"cutoff": 800, "lpshape": "hexagon"}"#),
            1.0,
            0.1,
            0.0,
            0.5,
            220.0,
        )
        .expect_err("an unknown documented-choice value must not silently become triangle");
        assert!(error.contains("unsupported lpshape LFO shape \"hexagon\""));
    }

    /// A modulator can aim at another modulator: `lfo({...}, 'cut')` names
    /// one and `lfo({ c: 'lfo_cut', sc: 'rate' })` rides its rate. With no
    /// subControl the rate is the default.
    ///
    /// An lfo that aims at an `env_...` is dropped by design: every LFO is
    /// wired before any envelope node is registered. An env that aims at an
    /// lfo works.
    #[test]
    fn a_modulator_can_aim_at_another_modulator_except_where_strudel_cannot() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        // `cut` sweeps the cutoff; `a` rides one of `cut`'s own params.
        let aimed = |sub: &str| {
            let sc = if sub.is_empty() {
                String::new()
            } else {
                format!(r#""subControl": "{sub}", "#)
            };
            format!(
                r#"{{"cutoff": 800, "lfo": {{
                 "a": {{"control": "lfo_cut", {sc}"rate": 1.5}},
                 "cut": {{"control": "cutoff", "rate": 2, "depth": 0.5}}
               }}}}"#
            )
        };

        use rustel_audio::{ModTarget, ModulatorParam};
        // `cut` comes second in the map, so its id is 1 - and the modulator
        // aiming at it is resolved first, which is exactly why the resolver
        // walks the entries twice.
        for (sub, expected) in [
            ("", ModulatorParam::Rate),
            ("rate", ModulatorParam::Rate),
            ("sync", ModulatorParam::Rate),
            ("depth", ModulatorParam::Depth),
            ("depthabs", ModulatorParam::Depth),
            ("skew", ModulatorParam::Skew),
            ("curve", ModulatorParam::Curve),
            ("dcoffset", ModulatorParam::Dcoffset),
        ] {
            let (lfos, _, _) = mods(&aimed(sub));
            let aiming = lfos
                .iter()
                .flatten()
                .find(|lfo| matches!(lfo.target, ModTarget::LfoParam(..)))
                .unwrap_or_else(|| panic!("subControl '{sub}' should resolve"));
            assert_eq!(
                aiming.target,
                ModTarget::LfoParam(1, expected),
                "subControl '{sub}' picked the wrong param"
            );
        }

        // Naming a modulator that does not exist drops it.
        let (lfos, _, _) =
            mods(r#"{"cutoff": 800, "lfo": {"a": {"control": "lfo_nope", "rate": 1.5}}}"#);
        assert!(
            lfos[0].is_none(),
            "a modulator naming an id nothing declared must be dropped"
        );

        // An lfo cannot reach an env: no env node exists yet.
        let (lfos, _, _) = mods(
            r#"{"cutoff": 800,
            "lfo": {"a": {"control": "env_e", "subControl": "attack", "rate": 1.5}},
            "env": {"e": {"control": "cutoff", "depth": 0.5}}}"#,
        );
        assert!(
            lfos[0].is_none(),
            "an lfo aiming at an env must be dropped - strudel.cc wires every \
         lfo before any envelope node exists"
        );
    }

    /// A stage carries the complete effects chain, not only the filters and
    /// the distortion.
    #[test]
    fn a_stage_carries_the_whole_effects_chain() {
        let stages =
            |json: &str| fx_stages(&object(json), 0.0, 0.0, 0.5, &BundledOnly).expect("resolve");
        let stage = stages(
            r#"{"s": "sine", "FX": [{
            "vowel": "a", "tremolo": 4, "compressor": -20,
            "pan": 0.9, "phaserrate": 2, "stretch": 2, "transient": 0.5,
            "delay": 0.5, "room": 0.6
        }]}"#,
        )[0]
        .clone()
        .expect("the stage resolved");

        assert!(stage.vowel.is_some(), "vowel was dropped");
        assert_eq!(stage.tremolo.map(|t| t.frequency_hz), Some(4.0));
        assert_eq!(stage.compressor.map(|c| c.threshold_db), Some(-20.0));
        // StereoPanner axis: 2*0.9 - 1.
        assert_eq!(stage.pan_x, Some(0.8));
        assert_eq!(stage.phaser.map(|p| p.rate_hz), Some(2.0));
        assert_eq!(stage.stretch, Some(2.0));
        assert_eq!(stage.transient.map(|t| t.attack), Some(0.5));
        assert!(stage.delay.is_some(), "delay was dropped");
        assert_eq!(stage.room.map(|r| r.wet), Some(0.6));
    }

    /// `tremolosync` is in cycles, so the tremolo frequency of a stage
    /// depends on cps.
    #[test]
    fn a_stage_tremolo_sync_follows_the_tempo() {
        let at_cps = |cps: f64| {
            fx_stages(
                &object(r#"{"s": "sine", "FX": [{"tremolosync": 2}]}"#),
                0.0,
                0.0,
                cps,
                &BundledOnly,
            )
            .expect("resolve")[0]
                .as_ref()
                .expect("stage")
                .tremolo
                .expect("tremolo")
                .frequency_hz
        };
        assert_eq!(at_cps(0.5), 1.0);
        assert_eq!(at_cps(2.0), 4.0);
    }

    /// Each `.FX(...)` stage is a complete effects pass. The stages run
    /// before the hap's own params. A stage that names no gain uses 0.8,
    /// not 1.
    #[test]
    fn fx_stages_resolve_in_order_and_carry_the_default_gain() {
        let stages =
            |json: &str| fx_stages(&object(json), 0.0, 0.0, 0.5, &BundledOnly).expect("resolve");

        let none = stages(r#"{"s": "sine"}"#);
        assert!(none.iter().all(Option::is_none), "no FX means no stages");

        let two = stages(r#"{"s": "sine", "FX": [{"coarse": 4}, {"cutoff": 500, "gain": 0.5}]}"#);
        let first = two[0].as_ref().expect("first stage");
        assert_eq!(first.coarse, Some(4.0));
        assert!(
            (first.gain - 0.8).abs() < 1e-6,
            "an unnamed gain is 0.8, not 1: got {}",
            first.gain
        );
        let second = two[1].as_ref().expect("second stage");
        assert!((second.gain - 0.5).abs() < 1e-6);
        assert_eq!(
            second.filters.lowpass.map(|f| f.frequency_hz),
            Some(500.0),
            "the stage carries its own filter"
        );
        assert!(two[2].is_none(), "only two stages were named");

        // A stage that names no ftype takes the voice's; its own ftype wins.
        let models = stages(
            r#"{"s": "sine", "ftype": 1, "FX": [{"cutoff": 500}, {"hcutoff": 80, "ftype": "24db"}]}"#,
        );
        let model = |index: usize| models[index].as_ref().map(|stage| stage.filters.stages);
        assert_eq!(model(0), Some(rustel_audio::FilterStages::Ladder));
        assert_eq!(model(1), Some(rustel_audio::FilterStages::Two));

        // Past the capacity a stage is dropped with a log, never silently
        // folded into another one.
        let many = stages(
            r#"{"s": "sine", "FX": [{"coarse": 2}, {"coarse": 3}, {"coarse": 4}, {"coarse": 5}]}"#,
        );
        assert_eq!(many[0].as_ref().and_then(|s| s.coarse), Some(2.0));
        assert_eq!(many[2].as_ref().and_then(|s| s.coarse), Some(4.0));
        assert_eq!(many.len(), rustel_audio::MAX_FX_STAGES);
    }

    /// `fxi` names a `.FX()` stage. The last stage has the key 'main'. With
    /// no `.FX()` chain that stage is the hap's own params, so `fxi:'main'`
    /// resolves. An index past the built stages is skipped, not refused.
    #[test]
    fn an_fxi_selects_the_chain_a_modulator_aims_at() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };
        let with_fxi = |fxi: &str| {
            format!(
                r#"{{"crush": 8, "lfo": {{"a": {{"control": "crush", "rate": 2, "fxi": {fxi}}}}}}}"#
            )
        };
        // 'main' and an absent fxi are the same chain, and carry no stage.
        for main in [r#""main""#, "null"] {
            let lfo = mods(&with_fxi(main)).0[0].expect("main-chain modulator");
            assert_eq!(lfo.fxi, None, "fxi {main} must mean the main chain");
        }
        // The stages are numbered from zero and the LAST is keyed 'main',
        // so 0 is the first `.FX()` stage and not an alias for main.
        for (fxi, slot) in [("0", 0u8), ("1", 1), (r#""2""#, 2)] {
            let lfo = mods(&with_fxi(fxi)).0[0].expect("stage modulator");
            assert_eq!(lfo.fxi, Some(slot), "fxi {fxi} must select stage {slot}");
        }
        // Past the capacity there is no stage to aim at.
        assert!(
            mods(&with_fxi("99")).0[0].is_none(),
            "an fxi past the stage capacity must be skipped"
        );
    }

    /// The gain node of each chain holds `gain × velocity`.
    #[test]
    fn a_gain_modulator_rides_gain_times_velocity_of_its_chain() {
        let base = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0)
                .expect("no refusal")
                .0[0]
                .expect("a gain modulator")
                .param_base
        };
        let lfo = |fxi: &str| format!(r#""lfo": {{"a": {{"control": "gain", "fxi": {fxi}}}}}"#);
        let main = format!(r#"{{"gain": 0.6, "velocity": 0.5, {}}}"#, lfo("null"));
        assert_eq!(base(&main), 0.3);
        let stage = format!(r#"{{"FX": [{{"gain": 0.5}}], {}}}"#, lfo("0"));
        assert_eq!(base(&stage), 0.5);
    }

    /// Each filter carries its own LFO on its frequency, built from the
    /// lp/hp/bp controls rather than from `lfo()`. It exists when any of rate,
    /// sync, depth, depthfrequency, shape or skew is set, and only when the
    /// filter itself is in the chain.
    #[test]
    fn each_filter_builds_its_own_frequency_lfo() {
        let mods = |json: &str| {
            modulator_controls(&object(json), 1.0, 0.1, 0.0, 0.5, 220.0).expect("no refusal")
        };

        // depth is relative to the cutoff: 0.8 of 500 Hz.
        let (lfos, _, _) = mods(r#"{"cutoff": 500, "lprate": 4, "lpdepth": 0.8}"#);
        let lfo = lfos[0].expect("a filter LFO");
        assert_eq!(lfo.target, rustel_audio::ModTarget::LowpassFreq);
        assert!((lfo.frequency_hz - 4.0).abs() < 1e-6);
        assert!((lfo.depth - 400.0).abs() < 1e-3, "depth was {}", lfo.depth);
        // The LFO adds to the cutoff, so its range keeps the absolute
        // frequency inside 30..20000.
        assert!((lfo.min - (-470.0)).abs() < 1e-3);
        assert!((lfo.max - 19_500.0).abs() < 1e-3);

        // sync counts cycles: 2 per cycle at cps 0.5 is 1 Hz.
        let (lfos, _, _) = mods(r#"{"cutoff": 500, "lpsync": 2}"#);
        assert!((lfos[0].expect("sync builds one").frequency_hz - 1.0).abs() < 1e-6);

        // depthfrequency is absolute and overrides the relative depth.
        let (lfos, _, _) =
            mods(r#"{"cutoff": 500, "lprate": 3, "lpdepth": 0.8, "lpdepthfrequency": 900}"#);
        assert!((lfos[0].expect("one").depth - 900.0).abs() < 1e-3);

        // No LFO control means no LFO, even with a filter present.
        let (lfos, _, _) = mods(r#"{"cutoff": 500}"#);
        assert!(lfos[0].is_none(), "a bare cutoff must not sweep");

        // ...and no filter means no LFO, however many controls are set.
        let (lfos, _, _) = mods(r#"{"lprate": 4, "lpdepth": 0.8}"#);
        assert!(
            lfos[0].is_none(),
            "lprate without a cutoff has nothing to sweep"
        );

        // Three filters, three LFOs, each on its own target.
        let (lfos, _, _) = mods(
            r#"{"cutoff": 500, "lprate": 2, "hcutoff": 200, "hprate": 3, "bandf": 700, "bprate": 4}"#,
        );
        let targets: Vec<_> = lfos.iter().flatten().map(|l| l.target).collect();
        assert_eq!(
            targets,
            vec![
                rustel_audio::ModTarget::LowpassFreq,
                rustel_audio::ModTarget::HighpassFreq,
                rustel_audio::ModTarget::BandFreq,
            ]
        );

        // A pattern's own lfo() keeps its slot; the filter takes the next.
        let (lfos, _, _) = mods(
            r#"{"cutoff": 500, "lprate": 2, "gain": 0.8, "lfo": {"a": {"control": "gain", "rate": 2}}}"#,
        );
        assert_eq!(
            lfos[0].expect("the pattern's own").target,
            rustel_audio::ModTarget::Gain
        );
        assert_eq!(
            lfos[1].expect("the filter's").target,
            rustel_audio::ModTarget::LowpassFreq
        );
    }
}

/// The policy for threads outside a [`with_diagnostic_policy`] scope. Off,
/// so a library host's stderr stays quiet unless it opts in.
static DEFAULT_DIRECT_DIAGNOSTIC_LOGGING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The most distinct notices one [`with_diagnostic_policy`] scope returns.
const MAX_COLLECTED_NOTICES: usize = 16;

thread_local! {
    /// This thread's scoped override of the process-wide default.
    static DIRECT_DIAGNOSTIC_LOGGING: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    /// The innermost scope's collected notices; `None` outside every scope.
    static COLLECTED_NOTICES: std::cell::RefCell<Option<Vec<VoiceNotice>>> =
        const { std::cell::RefCell::new(None) };
}

/// A recoverable resolver notice: part of a voice was skipped or
/// substituted and the rest still plays.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct VoiceNotice {
    /// One sentence for people.
    pub message: String,
    /// The JSON record direct logging prints, for a host that parses it.
    pub record: serde_json::Value,
}

/// Restores the enclosing scope's policy and notices, also on unwind.
struct DiagnosticPolicyGuard {
    direct: Option<bool>,
    collected: Option<Vec<VoiceNotice>>,
}

impl Drop for DiagnosticPolicyGuard {
    fn drop(&mut self) {
        DIRECT_DIAGNOSTIC_LOGGING.with(|logging| logging.set(self.direct));
        COLLECTED_NOTICES.with(|collected| collected.replace(self.collected.take()));
    }
}

/// Run `resolve` under a host's policy for the resolver's recoverable
/// [`VoiceNotice`]s.
///
/// With `direct_logging` on, each notice's JSON record is written to stderr
/// as a line as it happens. Off, nothing is written: the scope returns its
/// notices with the result, each distinct notice once, in the order first
/// raised, at most sixteen. A nested scope keeps its own notices; discarding
/// them is the caller's choice.
///
/// A plugin notice is never written here. A note gives the notice again in
/// each window. The scope returns it with direct logging on too, and the
/// host says it one time.
pub fn with_diagnostic_policy<T>(
    direct_logging: bool,
    resolve: impl FnOnce() -> T,
) -> (T, Vec<VoiceNotice>) {
    let direct = DIRECT_DIAGNOSTIC_LOGGING.with(|logging| logging.replace(Some(direct_logging)));
    let collected = COLLECTED_NOTICES.with(|collected| collected.replace(Some(Vec::new())));
    let _guard = DiagnosticPolicyGuard { direct, collected };
    let result = resolve();
    let notices = COLLECTED_NOTICES
        .with(|collected| collected.borrow_mut().take())
        .unwrap_or_default();
    (result, notices)
}

/// Set whether recoverable notices are written straight to stderr on
/// threads outside a [`with_diagnostic_policy`] scope, and whether a new
/// Session starts with direct logging. Off by default; the `rustel` command
/// line turns it on at startup.
pub fn set_default_direct_diagnostic_logging(enabled: bool) {
    DEFAULT_DIRECT_DIAGNOSTIC_LOGGING.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// The process-wide default [`set_default_direct_diagnostic_logging`] set.
pub fn default_direct_diagnostic_logging() -> bool {
    DEFAULT_DIRECT_DIAGNOSTIC_LOGGING.load(std::sync::atomic::Ordering::Relaxed)
}

/// The sounds the native voice engine makes by itself, under the names a
/// score writes in `s("…")`: the oscillators, the noises and the dedicated
/// synths. What a sound browser lists beside the sample banks. `bus`, `in`,
/// `one` and the oscillator aliases (`sin`, `saw`, …) are accepted by
/// [`is_native_synth_sound`] but are not sounds anyone browses for.
pub const NATIVE_SYNTH_SOUNDS: &[&str] = &[
    "sine",
    "triangle",
    "square",
    "sawtooth",
    "supersaw",
    "pulse",
    "sbd",
    "white",
    "pink",
    "blue",
    "brown",
    "crackle",
    "bytebeat",
    "zzfx",
    "z_sine",
    "z_sawtooth",
    "z_triangle",
    "z_square",
    "z_tan",
    "z_noise",
];

/// Whether a native synth name gives way to a sample of the same name.
///
/// `one` is a common name for a sample file, and Dirt-Samples has a `blue`
/// folder. A host with a sample of that name plays the sample, and only a
/// host with none plays the constant signal or the blue noise. Every other
/// native synth name is never an unbanked sample.
pub fn native_synth_yields_to_sample(name: &str) -> bool {
    matches!(name, "one" | "blue")
}

/// Whether a sound name is a native synth and never a sample: every native
/// synth name but those that give way to a sample of their own name.
pub fn is_synth_only_sound(name: &str) -> bool {
    is_native_synth_sound(name) && !native_synth_yields_to_sample(name)
}

/// The sound names [`synth_source`] claims as a source of its own, distinct
/// from the basic oscillator names. Keep the two lists in step.
const DEDICATED_SYNTH_SOUNDS: &[&str] = &[
    "one",
    "white",
    "pink",
    "blue",
    "brown",
    "crackle",
    "zzfx",
    "z_sine",
    "z_sawtooth",
    "z_triangle",
    "z_square",
    "z_tan",
    "z_noise",
    "bytebeat",
    "in",
    "bus",
    "supersaw",
    "pulse",
    "sbd",
];

/// True when a sound name names a dedicated synth source, so an explicit
/// bank that lacks it refuses rather than falling back to an oscillator.
fn is_dedicated_synth_sound(name: &str) -> bool {
    DEDICATED_SYNTH_SOUNDS.contains(&name)
}

/// True when a sound name is generated entirely by the native voice engine.
///
/// These names need no preload when no sample bank claims them. Oscillator
/// names are case-insensitive; the dedicated synth sources keep the exact
/// lowercase names accepted by [`resolve_voice_with_samples`].
pub fn is_native_synth_sound(name: &str) -> bool {
    matches!(name, "bus" | "in" | "one")
        || NATIVE_SYNTH_SOUNDS.contains(&name)
        || [
            "sine", "sin", "triangle", "tri", "square", "sqr", "sawtooth", "saw", "user",
        ]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

/// Static classification of whether a hap value needs a host [`SampleLookup`]
/// (samples, wavetables, custom IRs, speech, VST/VSTi plugins, or named buses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLookupNeed {
    /// Definitely does not consult the host lookup.
    None,
    /// Definitely needs the host lookup (plugins, speech, or audio buses).
    Required,
    /// May consult the host lookup; resolve against a probe to decide.
    Probe,
}

/// Classify whether `value` needs a host [`SampleLookup`] during voice
/// resolution without allocating or running full voice parsing.
pub fn onset_host_lookup_need(value: &serde_json::Value) -> HostLookupNeed {
    let Some(object) = value.as_object() else {
        return HostLookupNeed::None;
    };
    if object.contains_key("vst")
        || object.contains_key("vsti")
        || object.contains_key("bus")
        || object.contains_key("bmod")
        || object.contains_key("talkit")
        || matches!(object.get("s"), Some(serde_json::Value::String(name)) if name == "bus")
    {
        return HostLookupNeed::Required;
    }
    if object.contains_key("ir")
        || object.contains_key("FX")
        || matches!(object.get("bank"), Some(v) if !v.is_null())
    {
        return HostLookupNeed::Probe;
    }
    match object.get("s") {
        None => HostLookupNeed::None,
        Some(serde_json::Value::String(name)) => {
            if !name.starts_with("wt_") && is_synth_only_sound(name) {
                HostLookupNeed::None
            } else {
                HostLookupNeed::Probe
            }
        }
        Some(_) => HostLookupNeed::Probe,
    }
}

/// True when the source node has no `frequency` param of its own, so a
/// modulator aimed at one lands on `detune` instead.
///
/// `getNodeParam` falls back to `detune ?? playbackRate` for this case. The
/// param is then in cents, not hertz, and its value is 0, which `connectLFO`
/// reads as 1. A relative depth is that many cents, not that fraction of the
/// note. The 20 Hz..24 kHz clamp does not apply, because 1 is under the 30
/// that the clamp needs.
///
/// Samples and soundfonts land here. The oscillators, the wavetable and the
/// other worklet synths all declare a real `frequency`.
fn source_pitch_rides_detune(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    match object.get("s").and_then(serde_json::Value::as_str) {
        // No sound named at all is the default oscillator.
        None => false,
        Some(name) => {
            // A banked table counts as the `wt_` name it resolves to, as
            // selection does. A native synth name keeps its oscillator
            // under a bank that lacks it, and an oscillator rides its
            // frequency: only a sample rides detune.
            let banked = bank_prefixed(object, name).ok().flatten();
            let wavetable = name.starts_with("wt_")
                || banked
                    .as_deref()
                    .is_some_and(|banked| banked.starts_with("wt_"));
            !wavetable && !is_native_synth_sound(name)
        }
    }
}

/// Whether recoverable notices may be written straight to stderr on this
/// thread.
///
/// The offline render path emits its own skip-and-log notices outside the
/// resolver, and they belong to the same host policy: a full-screen client
/// that disabled direct writes must not have its alternate screen corrupted
/// by a bounce either.
pub fn direct_diagnostic_logging() -> bool {
    DIRECT_DIAGNOSTIC_LOGGING
        .with(std::cell::Cell::get)
        .unwrap_or_else(default_direct_diagnostic_logging)
}

/// Print the notice's `record`, or keep the notice for the enclosing
/// [`with_diagnostic_policy`] scope. Outside every scope, with direct logging
/// off, it is dropped.
#[allow(
    clippy::print_stderr,
    reason = "notices print when direct logging is on"
)]
fn report_notice(message: impl Into<String>, record: serde_json::Value) {
    if direct_diagnostic_logging() {
        eprintln!("{record}");
        return;
    }
    keep_notice(message.into(), record);
}

/// Keep the notice for the enclosing [`with_diagnostic_policy`] scope, each
/// distinct notice once. Outside every scope, it is dropped.
fn keep_notice(message: String, record: serde_json::Value) {
    let notice = VoiceNotice { message, record };
    COLLECTED_NOTICES.with(|collected| {
        if let Some(notices) = collected.borrow_mut().as_mut()
            && notices.len() < MAX_COLLECTED_NOTICES
            && !notices.contains(&notice)
        {
            notices.push(notice);
        }
    });
}

/// Resolve one scheduled onset. `value` is the hap's value as plain JSON
/// (`Number` = MIDI note, `String` = note name, `Object` = control map);
/// `onset_id` only labels error messages.
/// How a sound name resolves against whatever sample library the host has.
///
/// Array banks index with the shared `n`-mod rule and transpose from the
/// hap's midi against C3=36; note-keyed banks pick the closest key and
/// transpose the difference. The LIBRARY owns that math because only it knows the bank
/// shape; the resolver owns everything after (`speed`, slice, gates).
pub enum SampleResolution {
    Found {
        id: rustel_audio::SampleId,
        /// Semitones to repitch; for soundfont zones,
        /// `(100·midi − baseDetune)/100`.
        transpose: f64,
        /// The selected file's natural duration at its own rate.
        duration_secs: f64,
        /// Soundfont zone loop region in seconds, when the zone loops.
        loop_secs: Option<(f64, f64)>,
        /// 1.0 for plain samples, 0.3 for soundfont zones.
        envelope_peak: f64,
        /// A General MIDI soundfont zone rather than a sampler file. A zone
        /// plays whole at `transpose`: the sampler's own `speed`,
        /// `begin`/`end`, `unit`, `cut` and `nudge` do not reach it.
        soundfont: bool,
    },
    /// A known name whose bytes are not loaded yet. Only this onset is
    /// skipped.
    Loading,
    /// A known name whose fetch or decode failed. It stays a sample and each
    /// onset is skipped. It is never reclassified as an oscillator, which
    /// would turn one 404 into a wrong-surface refusal per hap.
    Failed,
    /// Not a sample name this host knows.
    Unknown,
}

pub trait SampleLookup {
    fn resolve(&self, s: &str, n: f64, midi: f64) -> SampleResolution;

    /// The same sound rendered at `ratio` times the duration of `region`, with
    /// its pitch kept, as a sample of its own. `ratio` is a ratio
    /// [`rustel_audio::time_stretch::settled_ratio`] accepts, and `region` is
    /// the part of the sample the body holds - a region
    /// [`rustel_audio::time_stretch::settled_region`] accepts, `(0, 1)` for the
    /// whole of it.
    ///
    /// A host without a stretcher keeps this default, and the control is
    /// refused rather than silently ignored.
    fn time_stretch(
        &self,
        _s: &str,
        _n: f64,
        _midi: f64,
        _region: rustel_audio::time_stretch::Region,
        _ratio: f64,
    ) -> SampleResolution {
        SampleResolution::Unknown
    }

    /// The bus names of this host. Without them a named bus is refused.
    fn bus_names(&self) -> Option<&BusNames> {
        None
    }

    /// The plugin controls for a `.vst()` or `.vsti()` request, as the numbers
    /// the audio engine carries.
    ///
    /// `Ok(None)` plays the note with no plugin and no notice: the plugin
    /// loads now. `Err` plays the note with no plugin and gives the user
    /// the reason. A host that drops one value of the request keeps the
    /// plugin and gives the reason with [`plugin_value_skipped`]. A host
    /// with no plugins keeps this default.
    fn insert(
        &self,
        _request: &PluginRequest<'_>,
    ) -> Result<Option<rustel_audio::InsertControls>, String> {
        Err("this host has no plugins".into())
    }

    /// Resolves a parameter or mapped MIDI controller name on a loaded plugin
    /// to `(param_id, default_normalized)`. Returns `None` when the host has no
    /// plugins, the plugin is not loaded yet, or the parameter does not exist.
    fn insert_param(&self, _name: &str, _instrument: bool, _param: &str) -> Option<(u32, f64)> {
        None
    }

    /// The sample for a `talkit(...)` speech request, rendered by the host.
    ///
    /// `Err` names text that can never sound and refuses the hap like any
    /// other invalid control. `Ok(Failed)` is an asset failure, such as a full
    /// sample bank, that refuses only this onset. `Ok(Unknown)` is a host with
    /// no speech: the hap is refused with a note that this host cannot speak.
    fn insert_speech(&self, _request: &SpeechRequest<'_>) -> Result<SampleResolution, String> {
        Ok(SampleResolution::Unknown)
    }

    /// Prepares a Csound score event outside the audio callback.
    fn csound(&self, _request: &CsoundRequest<'_>) -> Result<rustel_audio::InsertControls, String> {
        Err("this host has no Csound support".into())
    }

    /// Prepares a native SuperCollider insert event outside the audio callback.
    fn supercollider(
        &self,
        _request: &ScVoiceRequest<'_>,
    ) -> Result<rustel_audio::InsertControls, String> {
        Err("this host has no SuperCollider support".into())
    }

    /// Whether `name` matches an active SuperCollider `SynthDef` registered in the score
    /// at `target_time` (seconds).
    fn has_supercollider_synth(&self, _name: &str, _target_time: f64) -> bool {
        false
    }

    /// Which standard Strudel controls (`pan`, `lpf`/`cutoff`, `hpf`) are already consumed
    /// by the targeted SuperCollider `SynthDef` at `target_time` (seconds) so the Rustel
    /// voice avoids applying them twice.
    fn supercollider_consumed_controls(
        &self,
        _value: &serde_json::Map<String, serde_json::Value>,
        _target_time: f64,
    ) -> ScConsumedControls {
        ScConsumedControls::default()
    }

    /// The lowest and highest MIDI notes a loaded soundfont plays, for
    /// `s` and `n`. `None` for any other sound, or a font not loaded yet.
    fn note_range(&self, _s: &str, _n: f64) -> Option<(f64, f64)> {
        None
    }
}

/// Bit-flags reporting which Strudel controls a SuperCollider `SynthDef` already handles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScConsumedControls {
    pub pan: bool,
    pub lpf: bool,
    pub hpf: bool,
    pub bpf: bool,
    pub distort: bool,
}

/// Complete controls and timing of one native SuperCollider voice event.
/// Prefix for insert chain IDs isolating each SuperCollider preset onto its own chain.
pub const SC_CHAIN_ID_PREFIX: u64 = 0x5C00_0000_0000_0000;

/// Compute the insert chain ID for a SuperCollider preset.
pub const fn sc_chain_id(preset: u32) -> u64 {
    SC_CHAIN_ID_PREFIX | (preset as u64)
}

pub struct ScVoiceRequest<'a> {
    pub value: &'a serde_json::Map<String, serde_json::Value>,
    pub frequency: f64,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub target_time: f64,
}

/// What a note asks of a plugin, in the names the score wrote.
pub struct PluginRequest<'a> {
    /// True for `.vsti()`: the plugin makes the sound from the note. False
    /// for `.vst()`: the plugin changes the sound of the note.
    pub instrument: bool,
    pub name: &'a str,
    pub preset: Option<&'a str>,
    /// Parameter values by name, each from 0 to 1.
    pub params: &'a [(&'a str, f64)],
}

/// What a `talkit("text", { ... })` hap asks of the host: the words, and the
/// settings its options, `freq`, `note` and `octave` resolve to.
pub struct SpeechRequest<'a> {
    /// The words to speak, spaces and punctuation included.
    pub text: &'a str,
    pub params: rustel_talkit::params::Params,
}

/// Why one onset could not be converted, independently of its diagnostic text.
///
/// Hosts may reject invalid replacement controls while preserving their existing
/// asset-loading and unknown-name policies. This classifies the first failure in
/// the ordinary resolver order; it does not validate controls hidden behind an
/// unresolved asset or inspect future pattern values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceError {
    /// Malformed or unsupported controls, including native resource ceilings.
    InvalidControl(String),
    /// The selected sample or wavetable has not finished loading.
    SampleLoading(String),
    /// The selected sample or wavetable failed to fetch or decode.
    SampleFailed(String),
    /// A soundfont that loaded has no zone for the note: it plays silence,
    /// as on strudel.cc.
    NoteOutsideFont(String),
    /// No currently loaded sample bank, wavetable or synth resolves this name.
    UnknownSound(String),
}

impl VoiceError {
    fn into_message(self) -> String {
        match self {
            Self::InvalidControl(message)
            | Self::SampleLoading(message)
            | Self::SampleFailed(message)
            | Self::NoteOutsideFont(message)
            | Self::UnknownSound(message) => message,
        }
    }
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidControl(message)
            | Self::SampleLoading(message)
            | Self::SampleFailed(message)
            | Self::NoteOutsideFont(message)
            | Self::UnknownSound(message) => message,
        };
        f.write_str(message)
    }
}

impl std::error::Error for VoiceError {}

impl From<String> for VoiceError {
    fn from(message: String) -> Self {
        Self::InvalidControl(message)
    }
}

/// The lookup for a host with no sample library. It resolves the bundled
/// `bd` and no other name.
pub struct BundledOnly;

impl SampleLookup for BundledOnly {
    fn resolve(&self, s: &str, _n: f64, midi: f64) -> SampleResolution {
        if s == "bd" {
            SampleResolution::Found {
                id: rustel_audio::BUNDLED_BD_SAMPLE_ID,
                transpose: midi - 36.0,
                duration_secs: f64::from(rustel_audio::BundledSample::Bd.duration_secs()),
                loop_secs: None,
                envelope_peak: 1.0,
                soundfont: false,
            }
        } else {
            SampleResolution::Unknown
        }
    }
}

pub fn resolve_voice(
    value: &serde_json::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    sample_rate: u32,
    cps: f64,
) -> Result<rustel_audio::OnsetEvent, String> {
    resolve_voice_with_samples(
        value,
        onset_id,
        duration_secs,
        target_time,
        sample_rate,
        cps,
        &BundledOnly,
    )
}

#[allow(clippy::too_many_arguments)]
/// Say what a lane that cannot be played actually contains.
///
/// A lane whose value is a bare function is the usual cause, and `not a note:
/// "js fn #11 (cb 41)"` tells a musician nothing about their own score. It
/// means a control was named without being called - `.speed` where `.speed(2)`
/// was meant, or a bare `beat` - so `stack` reified a function into a pattern.
/// A mistake in the score rather than an engine divergence; the job is to
/// keep playing and name it.
fn explain_unplayable(value: &str, error: String) -> String {
    if rustel_core::value::is_rendered_function(value) {
        return "a lane is a function, not a sound: a control was named but \
                never called, like `.speed` where `.speed(2)` was meant"
            .to_owned();
    }
    error
}

/// The phase vocoder's latency as the reference reports it, subtracted from
/// a stretched voice's start time.
const STRETCH_LATENCY_SECS: f64 = 0.04;

pub fn resolve_voice_with_samples(
    value: &serde_json::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn SampleLookup,
) -> Result<rustel_audio::OnsetEvent, String> {
    resolve_voice_at(
        value,
        onset_id,
        duration_secs,
        target_time,
        target_time,
        sample_rate,
        cps,
        samples,
        0,
        0.0,
    )
    .map_err(VoiceError::into_message)
}

/// Resolve a hap's value, as the scheduler and pattern queries produce it.
///
/// The mapping, failure order and result are those of
/// [`resolve_voice_with_samples_detailed`] given the value's
/// `JSON.stringify` form, with `target_time` as the musical time. A value
/// with no JSON form, such as `undefined`, is refused like any other value
/// that is not an object.
pub fn resolve_hap_value(
    value: &rustel_core::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn SampleLookup,
) -> Result<rustel_audio::OnsetEvent, VoiceError> {
    let Some(json) = value.json_stringify() else {
        return Err(not_an_object(&value.show()));
    };
    let json = serde_json::from_str(&json)
        .map_err(|error| format!("the hap value's JSON form does not parse: {error}"))?;
    resolve_voice_at(
        &json,
        onset_id,
        duration_secs,
        target_time,
        target_time,
        sample_rate,
        cps,
        samples,
        0,
        0.0,
    )
}

/// The refusal of a hap value that is not a control map, naming the value
/// as `shown`.
fn not_an_object(shown: &str) -> VoiceError {
    format!(
        "expected hap.value to be an object, but got \"{shown}\". \
         Hint: append .note() or .s() to the end"
    )
    .into()
}

/// Resolve an onset with the same mapping and failure order as
/// [`resolve_voice_with_samples`], retaining the failure category for the host.
///
/// `target_time` is the clock time of the onset, in seconds. `cycle` is the
/// begin of the onset's whole, in cycles. The musical time of the onset is
/// `cycle / cps`. The tremolo, the LFO of each filter and each `lfo()`
/// modulator with no `retrig` take their start phase from the musical time.
/// The start of the clock does not move their phase. Each other time comes
/// from `target_time`.
///
/// An entry point with no `cycle` uses `target_time` as the musical time.
/// The two times are equal when the clock reads 0 on cycle 0.
#[allow(clippy::too_many_arguments)]
pub fn resolve_voice_with_samples_detailed(
    value: &serde_json::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    cycle: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn SampleLookup,
) -> Result<rustel_audio::OnsetEvent, VoiceError> {
    resolve_voice_with_origin(
        value,
        onset_id,
        duration_secs,
        target_time,
        cycle,
        sample_rate,
        cps,
        samples,
        0,
        0.0,
    )
}

/// [`resolve_voice_with_samples_detailed`] for a render whose file starts
/// `origin` frames into the clock of its backend. The onset frame of the
/// event is the frame of `target_time` plus `origin`, so a `target_time`
/// below 0 converts while that frame is not below 0. Each time of the event
/// stays in the time of the file. `floor` is the earliest time, in seconds,
/// the `.stretch()` compensation moves an onset to: 0 for the first
/// conversion of a note. With `origin` 0 and `floor` 0 this is
/// [`resolve_voice_with_samples_detailed`].
#[allow(clippy::too_many_arguments)]
pub fn resolve_voice_with_origin(
    value: &serde_json::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    cycle: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn SampleLookup,
    origin: u64,
    floor: f64,
) -> Result<rustel_audio::OnsetEvent, VoiceError> {
    resolve_voice_at(
        value,
        onset_id,
        duration_secs,
        target_time,
        cycle / cps,
        sample_rate,
        cps,
        samples,
        origin,
        floor,
    )
}

/// [`resolve_voice_with_origin`] with the musical time, in seconds, in place
/// of the cycle.
#[allow(clippy::too_many_arguments)]
fn resolve_voice_at(
    value: &serde_json::Value,
    onset_id: u64,
    duration_secs: f64,
    target_time: f64,
    musical_time: f64,
    sample_rate: u32,
    cps: f64,
    samples: &dyn SampleLookup,
    origin: u64,
    floor: f64,
) -> Result<rustel_audio::OnsetEvent, VoiceError> {
    // A hap value that is not an object is refused by design. A bare signal
    // head reaches this: `run(3).scale("c:major")` and `irand(7).scale(...)`
    // produce string-valued haps, where `n(...)` and `note(...)` wrap theirs
    // in an object.
    //
    // strudel.cc is silent for these values, so a score that sounds here
    // would go quiet there. The refusal is not a crash: the error becomes a
    // `voice_refused` and the set plays on. The hint names the fix.
    if !value.is_object() {
        // A string interpolates bare rather than quoted in the message.
        return Err(not_an_object(&match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        }));
    }
    // Mini-notation reads `s("808")` as the number 808. strudel.cc looks the
    // sound up by it as an object key, where a number is its own spelling,
    // so a bank named by digits plays: name it the same way here.
    let spelled;
    let value = match value.get("s") {
        Some(serde_json::Value::Number(number)) => {
            let mut renamed = value.clone();
            renamed["s"] = serde_json::Value::String(js_number_spelling(number));
            spelled = renamed;
            &spelled
        }
        _ => value,
    };
    let mut plays_plugin = false;
    let mut plays_csound = false;
    let mut plays_sc = false;
    let (frequency, gain, controls, sample, wavetable, synth) = 'sound: {
        match value {
            serde_json::Value::Number(midi) => (
                midi_to_hz(
                    midi.as_f64()
                        .ok_or_else(|| format!("onset {onset_id} has a non-f64 MIDI note"))?,
                )?,
                1.0,
                rustel_audio::OscillatorControls::default(),
                None,
                None,
                None,
            ),
            serde_json::Value::String(note) => (
                note_to_hz(note).map_err(|error| explain_unplayable(note, error))?,
                1.0,
                rustel_audio::OscillatorControls::default(),
                None,
                None,
                None,
            ),
            serde_json::Value::Object(object) => {
                let slotted = with_bus_slots(object, samples)?;
                let object = slotted.as_ref().unwrap_or(object);
                let group = optional_f64(object.get("group"), "group")?
                    .map(|group| checked_f32(group, "group"))
                    .transpose()?;
                if object.get("dough").and_then(serde_json::Value::as_str) == Some("update_group") {
                    break 'sound (
                        0.0,
                        0.0,
                        rustel_audio::OscillatorControls {
                            group,
                            group_update: Some(group_update(object)?),
                            ..Default::default()
                        },
                        None,
                        None,
                        None,
                    );
                }
                plays_csound = object.contains_key("csound") || object.contains_key("csoundm");
                let sc_fallback_from_s = !plays_csound
                    && !object.contains_key("osc")
                    && !object.contains_key("oscport")
                    && !object.contains_key("superdirt")
                    && !object.contains_key("vsti")
                    && !object.contains_key("bank")
                    && object
                        .get("s")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|name| {
                            if !samples.has_supercollider_synth(name, target_time) {
                                return false;
                            }
                            let is_builtin_osc = matches!(
                                name.to_ascii_lowercase().as_str(),
                                "sine"
                                    | "sin"
                                    | "triangle"
                                    | "tri"
                                    | "square"
                                    | "sqr"
                                    | "sawtooth"
                                    | "saw"
                                    | "user"
                            );
                            if is_builtin_osc {
                                return false;
                            }
                            if synth_source(object, duration_secs, target_time)
                                .ok()
                                .flatten()
                                .is_some()
                            {
                                return false;
                            }
                            matches!(samples.resolve(name, 0.0, 60.0), SampleResolution::Unknown)
                        });
                plays_sc = !plays_csound
                    && !object.contains_key("osc")
                    && !object.contains_key("oscport")
                    && !object.contains_key("superdirt")
                    && !object.contains_key("vsti")
                    && (object.contains_key("sc_synth")
                        || object.contains_key("scsynth")
                        || sc_fallback_from_s);
                let sc_consumed = if plays_sc {
                    samples.supercollider_consumed_controls(object, target_time)
                } else {
                    ScConsumedControls::default()
                };
                let (gain, velocity) = if plays_csound || plays_sc {
                    (1.0, 1.0)
                } else {
                    (
                        gain_control(object.get("gain")),
                        optional_f64(object.get("velocity"), "velocity")?.unwrap_or(1.0),
                    )
                };
                let postgain = optional_f64(object.get("postgain"), "postgain")?.unwrap_or(1.0);
                let pan = if plays_sc && sc_consumed.pan {
                    None
                } else {
                    optional_f64(object.get("pan"), "pan")?
                        .map(|pan| checked_f32(pan.clamp(0.0, 1.0), "pan"))
                        .transpose()?
                };
                // An external or native insert instrument needs no default oscillator source.
                plays_plugin = plays_csound || plays_sc || object.contains_key("vsti");
                // A `talkit` hap speaks its own sound the same way: the host
                // renders the text and the sampler plays the result.
                let speech = if plays_plugin {
                    None
                } else {
                    speech_controls(object, samples)?
                };
                let speaks = speech.is_some();
                let wavetable = if plays_plugin || speaks {
                    None
                } else {
                    wavetable_controls(object, samples, cps)?
                };
                let sample = if speech.is_some() {
                    // The spoken word is the source: a `talkit` hap never
                    // resolves an `s` it happens to carry as well.
                    speech
                } else if plays_plugin || wavetable.is_some() {
                    None
                } else {
                    sample_controls(object, samples)?
                };
                let distort = if plays_sc && sc_consumed.distort {
                    None
                } else {
                    distort_controls(object)?
                };
                let limit = limit_controls(object)?;
                let delay = delay_controls(object, cps)?;
                let duck = duck_controls(object)?;
                let reverb = reverb_controls(object, samples)?;
                let dry = optional_f64(object.get("dry"), "dry")?
                    .map(|d| checked_f32(d, "dry"))
                    .transpose()?;
                let stretch = optional_f64(object.get("stretch"), "stretch")?
                    .map(|s| checked_f32(s, "stretch"))
                    .transpose()?;
                let fm = fm_controls(object)?;
                // Oscillator defaults are [0.001, 0.05, 0.6, 0.01].
                // Bus receivers keep full sustain: [0.001, 0.05, 1, 0.01].
                // Samples and wavetables use [0.001, 0.001, 1, 0.01].
                let envelope = if sample.is_some() || wavetable.is_some() {
                    sample_envelope(object)?
                } else {
                    synth_envelope(object)?
                };
                // Resolved BEFORE the modulators: an `fmh` modulator rides an
                // operator frequency, which is a multiple of this.
                let frequency = if plays_csound {
                    csound::frequency(object)?
                } else if plays_sc {
                    match optional_f64(object.get("freq"), "freq")? {
                        Some(f) if f > 0.0 => checked_frequency(f)?,
                        _ => match object.get("note") {
                            Some(serde_json::Value::Number(number)) => {
                                midi_to_hz(number.as_f64().ok_or_else(|| {
                                    format!("onset {onset_id} has a non-f64 MIDI note")
                                })?)?
                            }
                            Some(serde_json::Value::String(note)) if !note.is_empty() => {
                                note_to_hz(note)?
                            }
                            _ => 440.0,
                        },
                    }
                } else if sample.is_some() {
                    0.0
                } else {
                    match optional_f64(object.get("freq"), "freq")? {
                        // `freq` is gated by truthiness: an explicit 0 falls
                        // through to the note path.
                        Some(freq) if freq != 0.0 => checked_frequency(freq)?,
                        _ => {
                            // `n` selects a sound variant; this path takes pitch
                            // from `note`. The default is MIDI 29 (F1) for `sbd`
                            // and MIDI 36 (C2) for other synths.
                            let is_sbd =
                                object.get("s").and_then(serde_json::Value::as_str) == Some("sbd");
                            let default_note =
                                serde_json::Value::from(if is_sbd { 29.0 } else { 36.0 });
                            // Preserve `note || defaultNote` truthiness: a zero,
                            // empty or false note selects the synth's default.
                            // The sampler handles numeric MIDI 0 literally.
                            let falsy = |value: &serde_json::Value| match value {
                                serde_json::Value::Number(number) => {
                                    number.as_f64().is_none_or(|note| note == 0.0)
                                }
                                serde_json::Value::String(text) => text.is_empty(),
                                serde_json::Value::Null => true,
                                serde_json::Value::Bool(flag) => !flag,
                                _ => false,
                            };
                            // A bare `value` key does not supply a note pitch.
                            let note = object
                                .get("note")
                                .filter(|value| !falsy(value))
                                .unwrap_or(&default_note);
                            match note {
                                serde_json::Value::Number(number) => {
                                    midi_to_hz(number.as_f64().ok_or_else(|| {
                                        format!("onset {onset_id} has a non-f64 MIDI note")
                                    })?)?
                                }
                                serde_json::Value::String(note) => note_to_hz(note)?,
                                // voicing() and note() give `{note: ...}`
                                // already, so note() around them holds an
                                // object.
                                serde_json::Value::Object(inner) if inner.contains_key("note") => {
                                    return Err(
                                        "note() holds another note, so drop the outer note()"
                                            .to_owned()
                                            .into(),
                                    );
                                }
                                _ => {
                                    return Err("the note control is not a number or a note name"
                                        .to_owned()
                                        .into());
                                }
                            }
                        }
                    }
                };
                // `freq *= 2^octave` - applied after either route, so an
                // explicit `freq` is transposed too, and a sample keeps the 0.0
                // that marks it as pitched by playback rate.
                let frequency = match optional_f64(object.get("octave"), "octave")? {
                    Some(octave)
                        if frequency != 0.0
                            && !plays_csound
                            && !(plays_sc && object.contains_key("sc_synth")) =>
                    {
                        checked_frequency(frequency * 2f64.powf(octave))?
                    }
                    _ => frequency,
                };
                // One cycle is one bar of 4 quarter notes.
                let clocked = |plugin: rustel_audio::InsertControls| {
                    plugin.with_clock(musical_time * cps * 4.0, (cps * 240.0) as f32)
                };
                // Resolve plugins before modulators so `samples.insert_param` sees
                // plugins already loaded by this host and modulators can target
                // VST3 parameters and MIDI CCs on the note's chain.
                let effects = effect_controls(object, samples).map(|effect| effect.map(clocked));
                let instrument = if plays_csound || plays_sc {
                    None
                } else {
                    object
                        .get("vsti")
                        .and_then(|plugin| plugin_controls(plugin, "vsti", Some(object), samples))
                        .map(clocked)
                };
                let (lfos, envs, bus_mods) = modulator_controls_with_samples(
                    object,
                    duration_secs,
                    envelope.release_secs,
                    musical_time,
                    cps,
                    frequency,
                    samples,
                )?;
                // A spoken word is the whole sound: an `s` naming a synth on the
                // same hap does not take its place.
                let synth = if plays_plugin || speaks {
                    None
                } else {
                    // A resolved sample is the sound, not a starting point for
                    // the synth its unbanked name names: `s("supersaw").bank("my_bank")`
                    // plays the bank's supersaw when the bank has one. A sample
                    // named `one` already followed this rule.
                    synth_source(object, duration_secs, target_time)?.filter(|_| sample.is_none())
                };
                let orbit = optional_f64(object.get("orbit"), "orbit")?.unwrap_or(1.0);
                if !(0.0..16.0).contains(&orbit) {
                    return Err(format!("orbit {orbit} is outside the orbits 0 to 15").into());
                }
                let modulator_release = optional_f64(object.get("release"), "release")?
                    .unwrap_or(0.01)
                    .max(optional_f64(object.get("FXrelease"), "FXrelease")?.unwrap_or(0.0));
                let kabel_end = target_time + duration_secs + modulator_release;
                let kabel =
                    kabel_controls(object, target_time, target_time + duration_secs, kabel_end)?;
                let mut stages = fx_stages(object, target_time, musical_time, cps, samples)?;
                for stage in stages.iter_mut().flatten() {
                    if let Some(kabel) = &mut stage.kabel {
                        kabel.gate_end_secs = target_time + duration_secs;
                        kabel.end_secs = kabel_end;
                    }
                }
                let controls = rustel_audio::OscillatorControls {
                    kabel,
                    preview_epoch: 0,
                    choke_only: false,
                    piano: false,
                    live_controls: [0; 4],
                    group,
                    group_update: None,
                    // `if (noise) { getNoiseMix(...) }` - absent or zero skips the
                    // mix entirely rather than crossfading at zero.
                    noise: checked_f32(
                        optional_f64(object.get("noise"), "noise")?.unwrap_or(0.0),
                        "noise",
                    )?,
                    bus_mods,
                    // Buses are a fixed 0..MAX_BUSES. Refuse an out-of-range bus.
                    // A clamp would fold bus 20 onto bus 15 and silently mix two
                    // separate sends.
                    bus: match optional_f64(object.get("bus"), "bus")? {
                        Some(bus) if !(0.0..rustel_audio::MAX_BUSES as f64).contains(&bus) => {
                            return Err(format!(
                                "bus {bus} is outside the buses 0 to {}",
                                rustel_audio::MAX_BUSES - 1
                            )
                            .into());
                        }
                        other => other.map(|bus| bus as u8),
                    },
                    channels: channel_route(object)?,
                    busgain: checked_f32(
                        optional_f64(object.get("busgain"), "busgain")?.unwrap_or(1.0),
                        "busgain",
                    )?,
                    waveform: if plays_plugin
                        || sample.is_some()
                        || wavetable.is_some()
                        || synth.is_some()
                    {
                        rustel_audio::Waveform::Sine
                    } else {
                        oscillator_waveform(object)?
                    },
                    // ZzFX bakes the envelope controls into its generated buffer.
                    // A neutral outer envelope avoids shaping the note twice.
                    envelope: if matches!(synth, Some(rustel_audio::SynthSource::ZzFx { .. })) {
                        rustel_audio::Envelope {
                            attack_secs: 0.0,
                            decay_secs: 0.0,
                            sustain: 1.0,
                            release_secs: 0.0,
                        }
                    } else {
                        envelope
                    },
                    // Modulator lifetime uses raw `release` (default 0.01 s),
                    // extended by `FXrelease`, rather than the resolved amplitude
                    // envelope's source-specific release.
                    modulator_release_secs: checked_f32(modulator_release, "modulator release")?,
                    // Gate times retain AudioParam's f32 precision while the
                    // render clock stays f64. Rounding affects which quantum
                    // opens or closes the gate.
                    worklet_begin_secs: checked_f32(target_time, "worklet begin")?,
                    lfo_end_secs: checked_f32(
                        target_time + duration_secs + modulator_release,
                        "lfo end",
                    )?,
                    filter_lfo_end_secs: checked_f32(
                        target_time + duration_secs,
                        "filter lfo end",
                    )?,
                    velocity: checked_f32(velocity, "velocity")?,
                    postgain: checked_f32(postgain, "postgain")?,
                    pan,
                    filters: {
                        let mut filters = filter_controls(object, None)?;
                        if plays_sc {
                            if sc_consumed.lpf {
                                filters.lowpass = None;
                                filters.lowpass_envelope = None;
                            }
                            if sc_consumed.hpf {
                                filters.highpass = None;
                                filters.highpass_envelope = None;
                            }
                            if sc_consumed.bpf {
                                filters.bandpass = None;
                                filters.bandpass_envelope = None;
                            }
                        }
                        filters
                    },
                    distort,
                    limit,
                    delay,
                    duck,
                    reverb,
                    dry,
                    stretch,
                    fm,
                    orbit: orbit as u8,
                    insert_chain: None,
                    effects,
                    instrument,
                    lead: 0,
                    lfos,
                    envs,
                    phaser: phaser_controls(object, target_time)?,
                    // The shaper is built whenever `transient` is
                    // present, letting `transsustain` default to 0.
                    fx_stages: stages,
                    transient: transient_controls(object)?,
                    tremolo: tremolo_controls(object, musical_time, cps)?,
                    vowel: vowel_controls(object)?,
                    vibrato: match optional_f64(object.get("vib"), "vib")? {
                        Some(vib) if vib > 0.0 => Some(rustel_audio::VibratoControls {
                            freq_hz: checked_f32(vib, "vib")?,
                            // vibmod is in semitones.
                            cents: checked_f32(
                                optional_f64(object.get("vibmod"), "vibmod")?.unwrap_or(0.5)
                                    * 100.0,
                                "vibmod",
                            )?,
                        }),
                        _ => None,
                    },
                    pitch_env: pitch_env_controls(object)?,
                    djf: optional_f64(object.get("djf"), "djf")?
                        .map(|v| checked_f32(v, "djf"))
                        .transpose()?,
                    partials: if sample.is_some() || wavetable.is_some() || synth.is_some() {
                        None
                    } else {
                        partials_controls(object)?
                    },
                    compressor: compressor_controls(object)?,
                    coarse: optional_f64(object.get("coarse"), "coarse")?
                        .map(|c| checked_f32(c, "coarse"))
                        .transpose()?,
                    crush: optional_f64(object.get("crush"), "crush")?
                        .map(|c| checked_f32(c, "crush"))
                        .transpose()?,
                    shape: match optional_f64(object.get("shape"), "shape")? {
                        None => None,
                        Some(shape) => Some(rustel_audio::ShapeControls {
                            shape: checked_f32(shape, "shape")?,
                            postgain: checked_f32(
                                optional_f64(object.get("shapevol"), "shapevol")?.unwrap_or(1.0),
                                "shapevol",
                            )?,
                        }),
                    },
                };
                (frequency, gain, controls, sample, wavetable, synth)
            }
            _ => {
                return Err(format!(
                "onset {onset_id} is not an explicit note/frequency control; scalar audio supports note(...), n(...), or freq(...) only"
            ).into());
            }
        }
    };

    // An instrument plugin makes the sound of the note. The plugin gets the
    // pitch, velocity and length. The engine applies gain to its output.
    let (gain, controls) = if plays_csound || plays_sc {
        (1.0, controls)
    } else if plays_plugin {
        let mut controls = controls;
        controls.instrument = controls.instrument.map(|instrument| {
            instrument.with_note(rustel_audio::InsertNote {
                pitch: (69.0 + 12.0 * (frequency / 440.0).log2()) as f32,
                velocity: controls.velocity.clamp(0.0, 1.0),
                frames: ((duration_secs - INSTRUMENT_NOTE_GAP_SECS.min(duration_secs / 2.0))
                    * f64::from(sample_rate))
                .ceil()
                .clamp(1.0, f64::from(u32::MAX)) as u32,
            })
        });
        (
            if controls.instrument.is_some() {
                gain
            } else {
                0.0
            },
            controls,
        )
    } else {
        (gain, controls)
    };

    // `clip` (public alias `legato`) belongs to Hap duration semantics; the
    // scheduler carries that effective duration here. Looking for a synthetic
    // `legato` value in the event object is a false green: the registered
    // alias writes `clip`.
    if !gain.is_finite()
        || gain.abs() > f64::from(f32::MAX)
        || !duration_secs.is_finite()
        || duration_secs < 0.0
        || duration_secs > f64::from(f32::MAX)
    {
        return Err(format!(
            "onset {onset_id} has an invalid gain/duration ({gain}/{duration_secs})"
        )
        .into());
    }
    if !plays_csound && !plays_sc && sample.is_none() && frequency >= f64::from(sample_rate) / 2.0 {
        return Err(format!(
            "onset {onset_id} frequency {frequency}Hz reaches or exceeds the {sample_rate}Hz Nyquist limit"
        ).into());
    }
    // Compensate the main stretch stage's latency before converting the
    // onset to frames: the reference's 40 ms, plus the frames this vocoder
    // trails a render-quantum one by, so the shifted voice lands where the
    // reference's does. Separate `.FX()` stretch stages keep their delay.
    // A compensated onset before the render begins starts at `floor`.
    let source_time = target_time;
    // A group update acts after the stage, so it keeps its time.
    let target_time = if controls.group_update.is_none()
        && value.get("stretch").is_some_and(|value| !value.is_null())
    {
        let lag_secs =
            f64::from(rustel_audio::stretch::QUANTUM_LAG_FRAMES) / f64::from(sample_rate);
        (target_time - STRETCH_LATENCY_SECS - lag_secs).max(floor)
    } else {
        target_time
    };
    let exact_frame = target_time * f64::from(sample_rate);
    // Snap near-integer frame positions before ceil() so floating-point
    // noise cannot delay an on-grid onset by a frame. Other onsets use the
    // first frame at or after their time and retain the fractional lead.
    let nearest = exact_frame.round();
    let exact_frame = if (exact_frame - nearest).abs() < 1e-6 {
        nearest
    } else {
        exact_frame
    };
    let onset_frame = exact_frame.ceil();
    // The origin adds whole frames after the lead, so the lead keeps its bits.
    let framed = onset_frame + origin as f64;
    // A shift such as `strum` can move a voice before the output starts.
    // strudel.cc does not schedule a sound in the past either.
    if framed.is_finite() && framed < 0.0 {
        return Err(format!(
            "a voice {:.3} s before the start does not sound",
            -target_time
        )
        .into());
    }
    if !framed.is_finite() || framed > u64::MAX as f64 {
        return Err(
            format!("onset {onset_id} has an unrepresentable target time {target_time}").into(),
        );
    }
    let mut controls = controls;
    if plays_csound {
        controls.instrument = Some(
            samples
                .csound(&CsoundRequest {
                    value: value.as_object().expect("checked control map"),
                    frequency,
                    duration_secs,
                    target_time: source_time,
                })?
                .with_clock(musical_time * cps * 4.0, (cps * 240.0) as f32),
        );
    } else if plays_sc {
        let insert = samples
            .supercollider(&ScVoiceRequest {
                value: value.as_object().expect("checked control map"),
                frequency,
                duration_secs,
                sample_rate,
                target_time: source_time,
            })?
            .with_clock(musical_time * cps * 4.0, (cps * 240.0) as f32);
        // Isolate each SuperCollider preset onto its own insert chain so multiple
        // simultaneous SynthDefs in one .scd score run concurrently without eviction.
        if controls.insert_chain.is_none() {
            controls.insert_chain = Some(sc_chain_id(insert.key.preset));
        }
        controls.instrument = Some(insert);
    }
    let event = rustel_audio::OnsetEvent::new(
        framed as u64,
        frequency as f32,
        gain as f32,
        duration_secs as f32,
    )
    .with_onset_lead((onset_frame - exact_frame) as f32)
    .with_controls(controls);
    let mut event = if let Some(sample) = sample {
        event.with_sample(sample)
    } else {
        event
    };
    event.wavetable = wavetable;
    event.synth = synth;
    Ok(event)
}

/// An instrument plugin gets the end of a note this much early, as the MIDI
/// output does. The end then comes before the start of the next note, also
/// after rounding. A note-off and a note-on on the same frame make some
/// plugins click. A short note keeps half its length.
const INSTRUMENT_NOTE_GAP_SECS: f64 = 0.001;

/// Give each bus name in `object` its slot: the `bus` control, the `n` of a
/// `bus` source, and the bus of each `bmod` entry. A bus number keeps its own
/// slot. Returns `None` when `object` holds no name.
fn with_bus_slots(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, String> {
    let names = samples.bus_names();
    // A number in range, or a string that reads as one, reserves its slot.
    // Any other value stays for the range checks that follow. Other text,
    // such as `"NaN"`, is a name.
    let slot_of = |id: &serde_json::Value| -> Result<Option<serde_json::Value>, String> {
        let (number, text) = match id {
            serde_json::Value::Number(number) => (number.as_f64(), None),
            serde_json::Value::String(text) => (
                text.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite()),
                Some(text),
            ),
            _ => return Ok(None),
        };
        if let Some(number) = number {
            if let Some(names) = names
                && (0.0..rustel_audio::MAX_BUSES as f64).contains(&number)
            {
                names.number(number as u8);
            }
            // `"1"` and `1` name the same bus.
            return Ok(text.map(|_| serde_json::json!(number)));
        }
        let Some(text) = text else {
            return Ok(None);
        };
        let names =
            names.ok_or_else(|| format!("bus name `{text}` needs a host with bus names"))?;
        let slot = names.name(text).ok_or_else(|| {
            format!(
                "bus name `{text}` has no free bus: numbers use all {}",
                rustel_audio::MAX_BUSES
            )
        })?;
        Ok(Some(serde_json::json!(slot)))
    };
    let mut slotted = None;
    let mut set = |key: &str, slot: serde_json::Value| {
        slotted
            .get_or_insert_with(|| object.clone())
            .insert(key.to_owned(), slot);
    };
    if let Some(slot) = object.get("bus").map(&slot_of).transpose()?.flatten() {
        set("bus", slot);
    }
    let receives = object.get("s").and_then(serde_json::Value::as_str) == Some("bus")
        && !object.contains_key("bank");
    if receives && let Some(slot) = object.get("n").map(&slot_of).transpose()?.flatten() {
        set("n", slot);
    }
    if let Some(serde_json::Value::Object(mods)) = object.get("bmod") {
        let mut mods_slotted = None;
        for (id, entry) in mods {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let key = if entry.contains_key("bus") {
                "bus"
            } else {
                "b"
            };
            if let Some(slot) = entry.get(key).map(&slot_of).transpose()?.flatten() {
                let mut entry = entry.clone();
                entry.insert(key.to_owned(), slot);
                mods_slotted
                    .get_or_insert_with(|| mods.clone())
                    .insert(id.clone(), serde_json::Value::Object(entry));
            }
        }
        if let Some(mods) = mods_slotted {
            set("bmod", serde_json::Value::Object(mods));
        }
    }
    Ok(slotted)
}

/// The f64 twin of [`checked_f32`], for the envelope bounds whose exact
/// cancellation the pitch envelope depends on.
fn checked_f64(value: f64, name: &str) -> Result<f64, String> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(format!("{name} is not finite"))
    }
}

/// `channels` selects the output destination for each source channel.
///
/// Output numbers start at 1. A source channel without an entry is dropped;
/// an unused output stays silent. Duplicate destinations sum, and order
/// matters: `"2:1"` swaps a stereo pair.
///
/// The stored form is `destination + 1`, leaving 0 to mean "not routed".
/// Destinations wrap on the output channel count when the voice is mixed.
/// This layer does not know that count, but rejects channel numbers outside
/// 1 to 255, the range the stored form holds.
fn channel_route(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<[u8; 2]>, String> {
    let Some(value) = object.get("channels").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let mut destinations = [0u8; 2];
    let mut push = |index: usize, channel: f64| -> Result<(), String> {
        if !channel.is_finite() || !(1.0..=f64::from(u8::MAX)).contains(&channel) {
            return Err(format!(
                "channels must name outputs from 1 to {}, got {channel}",
                u8::MAX
            ));
        }
        // Only the source channels that actually exist can be routed; a
        // longer list simply has nothing left to wire.
        if index < destinations.len() {
            destinations[index] = channel as u8;
        }
        Ok(())
    };
    match value {
        serde_json::Value::Number(_) => {
            push(
                0,
                optional_f64(Some(value), "channels")?.unwrap_or_default(),
            )?;
        }
        serde_json::Value::Array(list) => {
            for (index, entry) in list.iter().enumerate() {
                push(
                    index,
                    optional_f64(Some(entry), "channels")?.unwrap_or_default(),
                )?;
            }
        }
        _ => return Err("channels must be a number or a list of numbers".into()),
    }
    Ok(Some(destinations))
}

fn checked_f32(value: f64, name: &str) -> Result<f32, String> {
    if value.is_finite() && value.abs() <= f64::from(f32::MAX) {
        Ok(value as f32)
    } else {
        Err(format!("{name} is outside the finite f32 range"))
    }
}

fn optional_f64(value: Option<&serde_json::Value>, name: &str) -> Result<Option<f64>, String> {
    match value {
        None => Ok(None),
        // JS destructuring defaults only fire on `undefined`, but every
        // numeric use downstream coerces null to 0-or-default via `??` or
        // arithmetic; treating an explicit null as absent matches the
        // audible result (e.g. bare `.delay()`).
        Some(serde_json::Value::Null) => Ok(None),
        // JS numeric coercion: `2 * true - 1` pans right. `pan(brand)`
        // patterns booleans through controls.
        Some(serde_json::Value::Bool(b)) => Ok(Some(if *b { 1.0 } else { 0.0 })),
        Some(value) => value
            .as_f64()
            .filter(|value| value.is_finite())
            .ok_or_else(|| format!("{name} must be a finite number"))
            .map(Some),
    }
}

/// The `gain` of a voice, 0.8 when it has none. As on strudel.cc, a gain
/// JavaScript cannot read as a number, such as `"0.1..0.4"` or the pair
/// `"0.2:0.4"` makes, plays at 1 and says so (`nanFallback(gain, 1)`).
fn gain_control(value: Option<&serde_json::Value>) -> f64 {
    let number = match value {
        None | Some(serde_json::Value::Null) => return 0.8,
        Some(serde_json::Value::Bool(flag)) => Some(f64::from(u8::from(*flag))),
        Some(serde_json::Value::Number(number)) => number.as_f64(),
        Some(serde_json::Value::String(text)) => match text.trim() {
            "" => Some(0.0),
            text => text.parse::<f64>().ok().filter(|number| number.is_finite()),
        },
        Some(_) => None,
    };
    number.unwrap_or_else(|| {
        let shown = value.map_or_else(String::new, |value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        let message = format!("gain \"{shown}\" is not a number, falling back to 1");
        report_notice(
            message.clone(),
            serde_json::json!({ "gain_fallback": { "message": message } }),
        );
        1.0
    })
}

fn checked_frequency(frequency: f64) -> Result<f64, String> {
    if frequency.is_finite() && frequency > 0.0 {
        Ok(frequency)
    } else {
        Err(format!(
            "frequency must be finite and greater than zero, got {frequency}"
        ))
    }
}

/// Pinned MIDI→Hz, exported so hosts can pin the exact f64 grammar.
pub fn midi_to_hz(midi: f64) -> Result<f64, String> {
    if !midi.is_finite() {
        return Err(format!("MIDI note must be finite, got {midi}"));
    }
    checked_frequency(rustel_core::util::midi_to_freq(midi))
}

/// Use core's pinned note translation rather than creating a second
/// audio-only note grammar. An omitted octave defaults to 3.
pub fn note_to_hz(note: &str) -> Result<f64, String> {
    midi_to_hz(rustel_core::util::note_to_midi(note, 3)?)
}

#[cfg(test)]
mod unplayable_tests {
    use super::*;

    /// The shapes `stack` produces from a control that was named but not
    /// called. Rendered by `FunctionRef`'s Debug impl, which is why the two
    /// live together.
    #[test]
    fn a_lane_that_is_a_function_says_so_instead_of_not_a_note() {
        for rendered in ["js fn #11 (cb 41)", "fn #7", "fn speed#3"] {
            let message = explain_unplayable(rendered, "not a note".to_owned());
            assert!(
                message.contains("never called"),
                "{rendered} should be explained as an uncalled control, got: {message}"
            );
        }
    }

    /// A genuinely wrong note name must keep its own error: the hint would be
    /// misleading, and the note text is what the artist needs to see.
    #[test]
    fn a_misspelled_note_keeps_the_parser_error() {
        let message = explain_unplayable("h4", "not a note: \"h4\"".to_owned());
        assert_eq!(message, "not a note: \"h4\"");
        // A sound whose name merely starts with "fn" is not a function.
        let message = explain_unplayable("fnky", "not a note: \"fnky\"".to_owned());
        assert_eq!(message, "not a note: \"fnky\"");
    }
}

#[cfg(test)]
mod channel_control_tests {
    fn route(value: serde_json::Value) -> Result<Option<[u8; 2]>, String> {
        let object = serde_json::json!({ "s": "bd", "channels": value });
        super::channel_route(object.as_object().expect("object"))
    }

    /// The stored form is `destination + 1`, so 0 reads as "this source
    /// channel goes nowhere".
    #[test]
    fn channels_parses_a_number_or_a_list_and_refuses_an_output_below_one() {
        assert_eq!(
            super::channel_route(serde_json::json!({ "s": "bd" }).as_object().unwrap()),
            Ok(None),
            "no control means plain stereo"
        );

        // A bare number routes the FIRST source channel and drops the second.
        assert_eq!(route(serde_json::json!(2)), Ok(Some([2, 0])));
        assert_eq!(route(serde_json::json!(1)), Ok(Some([1, 0])));

        // A list wires them in order, so "2:1" swaps the pair.
        assert_eq!(route(serde_json::json!([1, 2])), Ok(Some([1, 2])));
        assert_eq!(route(serde_json::json!([2, 1])), Ok(Some([2, 1])));
        assert_eq!(route(serde_json::json!([1, 1])), Ok(Some([1, 1])));

        // A list longer than the source has channels leaves the rest
        // unwired.
        assert_eq!(route(serde_json::json!([1, 2, 3])), Ok(Some([1, 2])));

        // Below 1 would map to -1, which WebAudio throws on.
        assert!(
            route(serde_json::json!(0)).is_err(),
            "channels(0) must be refused"
        );
        assert!(route(serde_json::json!(-1)).is_err());
        assert!(route(serde_json::json!([1, 0])).is_err());
        // Above 255 the stored form would land on output 255.
        assert_eq!(route(serde_json::json!(255)), Ok(Some([255, 0])));
        assert!(route(serde_json::json!(256)).is_err());

        // Wrapping happens where the voice is mixed, not here: the parser
        // keeps whatever output was named.
        assert_eq!(route(serde_json::json!(3)), Ok(Some([3, 0])));
    }
}
