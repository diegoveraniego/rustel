//! Sound-source, envelope, wavetable, speech, and sample control resolvers.

use super::*;

/// Resolve the dedicated synth sources with their pinned trigger defaults.
pub(super) fn synth_source(
    object: &serde_json::Map<String, serde_json::Value>,
    duration_secs: f64,
    target_time: f64,
) -> Result<Option<rustel_audio::SynthSource>, String> {
    let Some(name) = object.get("s").and_then(|s| s.as_str()) else {
        return Ok(None);
    };
    match name {
        "one" => Ok(Some(rustel_audio::SynthSource::One)),
        // `density` matters only to crackle.
        "white" | "pink" | "brown" | "crackle" | "blue" => {
            let kind = match name {
                "white" => 0u8,
                "pink" => 1,
                "brown" => 2,
                "blue" => 4,
                _ => 3,
            };
            Ok(Some(rustel_audio::SynthSource::Noise {
                kind,
                density: checked_f32(
                    optional_f64(object.get("density"), "density")?.unwrap_or(0.02),
                    "density",
                )?,
            }))
        }
        // Seven names, one assembly. The full parameter story lives with
        // the generator in `rustel_audio::zzfx`.
        "zzfx" | "z_sine" | "z_sawtooth" | "z_triangle" | "z_square" | "z_tan" | "z_noise" => {
            let mut params = rustel_audio::zzfx::ZzfxParams::default();
            if let Some(serde_json::Value::Array(list)) = object.get("zzfx") {
                // A raw `zzfx([...])` array overrides EVERYTHING: shorter
                // arrays keep the generator's own defaults for the rest,
                // longer ones are ignored past twenty.
                for (index, entry) in list.iter().enumerate().take(20) {
                    let value = entry
                        .as_f64()
                        .ok_or_else(|| format!("zzfx array entry {index} must be a number"))?;
                    params.set_raw(index, value);
                }
            } else {
                let get = |key: &str| -> Result<Option<f64>, String> {
                    optional_f64(object.get(key), key)
                };
                let attack = get("attack")?.unwrap_or(0.0);
                let decay = get("decay")?.unwrap_or(0.0);
                params.volume = 0.25;
                // `zrand` defaults to 0 here - deterministic - even though
                // the generator's own default is 0.05.
                params.randomness = get("zrand")?.unwrap_or(0.0);
                // `freq ?? midiToFreq(note ?? 36)`: zzfx resolves its own
                // pitch, and its default is MIDI 36 (C2). `!freq` also sends
                // an explicit 0 through the note path.
                match get("freq")?.filter(|freq| *freq != 0.0) {
                    Some(freq) => params.frequency = freq,
                    None => {
                        let midi = match object.get("note") {
                            Some(serde_json::Value::String(note)) => {
                                Some(rustel_core::util::note_to_midi(note, 3)?)
                            }
                            Some(serde_json::Value::Number(midi)) => midi.as_f64(),
                            None => Some(36.0),
                            // Anything else leaves freq unset and the
                            // generator falls back to its 220.
                            Some(_) => None,
                        };
                        if let Some(midi) = midi {
                            params.frequency = rustel_core::util::midi_to_freq(midi);
                        }
                    }
                }
                params.attack = attack;
                params.decay = decay;
                // `sustain` names the sustain VOLUME (default 0.8); the
                // sustain TIME is whatever the hap leaves after attack+decay.
                params.sustain = (duration_secs - attack - decay).max(0.0);
                params.sustain_volume = get("sustain")?.unwrap_or(0.8);
                params.release = get("release")?.unwrap_or(0.1);
                params.slide = get("slide")?.unwrap_or(0.0);
                params.delta_slide = get("deltaSlide")?.unwrap_or(0.0);
                params.pitch_jump = get("pitchJump")?.unwrap_or(0.0);
                params.pitch_jump_time = get("pitchJumpTime")?.unwrap_or(0.0);
                // `lfo` doubles as the modulator map elsewhere; only a NUMBER
                // is zzfx's repeat time.
                params.repeat_time = object
                    .get("lfo")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                // The docs say `.noise()`, but the control is `znoise` - the
                // `noise` key is the oscillator pink-mix control and zzfx
                // never sees it.
                params.noise = get("znoise")?.unwrap_or(0.0);
                params.modulation = get("zmod")?.unwrap_or(0.0);
                params.bit_crush = get("zcrush")?.unwrap_or(0.0);
                params.delay = get("zdelay")?.unwrap_or(0.0);
                params.tremolo = get("tremolo")?.unwrap_or(0.0);
                // `['sine','triangle','sawtooth','tan','noise'].indexOf(s) || 0`
                // keeps a miss: the miss is -1, and `-1 || 0` is -1. `z_square`
                // and bare `zzfx` run shape -1, which lands on the triangle
                // branch. Square is that triangle through curve 0.
                let stripped = name.strip_prefix("z_").unwrap_or(name);
                params.shape = match stripped {
                    "sine" => 0.0,
                    "triangle" => 1.0,
                    "sawtooth" => 2.0,
                    "tan" => 3.0,
                    "noise" => 4.0,
                    _ => -1.0,
                };
                params.shape_curve = if stripped == "square" {
                    0.0
                } else {
                    get("curve")?.unwrap_or(1.0)
                };
            }
            Ok(Some(rustel_audio::SynthSource::ZzFx { params }))
        }
        "bytebeat" => {
            // `defaultBeats[n % defaultBeats.length]`: `n` picks the built-in
            // expression when the score supplies none of its own. A custom
            // `byteBeatExpression` arrives as literal text (the transpiler
            // exempts `bbexpr` from mini-notation) and is compiled here, on
            // the producer side, into the fixed program the callback walks.
            // An expression the compiler cannot take is refused with the
            // reason. It never falls through to a built-in.
            let n = optional_f64(object.get("n"), "n")?.unwrap_or(0.0);
            let count = f64::from(rustel_audio::BYTEBEAT_EXPRESSIONS);
            let program = match object.get("byteBeatExpression") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(text)) => {
                    Some(rustel_audio::bytebeat::compile(text)?)
                }
                Some(other) => {
                    // `'0'` and friends numerify under miniAllStrings, and the
                    // worklet's `new Function` body stringifies them back.
                    Some(rustel_audio::bytebeat::compile(&other.to_string())?)
                }
            };
            // Presence is semantic: the worklet resets its counter only when
            // this value is non-null, then floors it into `initialOffset`.
            let start_offset =
                optional_f64(object.get("byteBeatStartTime"), "byteBeatStartTime")?.map(f64::floor);
            Ok(Some(rustel_audio::SynthSource::ByteBeat {
                expression: n.rem_euclid(count) as u8,
                program,
                start_offset,
            }))
        }
        "in" => {
            // The audio input: `n` picks the channel of the selected device,
            // mono, one channel per voice. No length - the event is the
            // window, as for a synth.
            let channel = optional_f64(object.get("n"), "n")?.unwrap_or(0.0);
            if !(0.0..rustel_audio::input::MAX_INPUT_CHANNELS as f64).contains(&channel) {
                return Err(format!(
                    "in:{channel} is outside the input channels 0 to {}",
                    rustel_audio::input::MAX_INPUT_CHANNELS - 1
                ));
            }
            Ok(Some(rustel_audio::SynthSource::Input {
                channel: channel as u8,
            }))
        }
        "bus" => {
            // The bus number rides `n` (`n ?? 0`), not the name.
            let bus = optional_f64(object.get("n"), "n")?.unwrap_or(0.0);
            if !(0.0..rustel_audio::MAX_BUSES as f64).contains(&bus) {
                return Err(format!(
                    "bus {bus} is outside the buses 0 to {}",
                    rustel_audio::MAX_BUSES - 1
                ));
            }
            Ok(Some(rustel_audio::SynthSource::Bus { bus: bus as u8 }))
        }
        "supersaw" => {
            let unison = optional_f64(object.get("unison"), "unison")?.unwrap_or(5.0);
            let voices = unison.clamp(1.0, 100.0);
            if voices.ceil() > 32.0 {
                return Err(format!(
                    "unison {unison} exceeds the native supersaw's 32-voice ceiling"
                ));
            }
            // `detune = detune ?? n ?? 0.18`.
            let detune = match optional_f64(object.get("detune"), "detune")? {
                Some(detune) => detune,
                None => optional_f64(object.get("n"), "n")?.unwrap_or(0.18),
            };
            let spread = optional_f64(object.get("spread"), "spread")?.unwrap_or(0.6);
            Ok(Some(rustel_audio::SynthSource::Supersaw {
                voices: voices as f32,
                freqspread: checked_f32(detune, "detune")?,
                panspread: if voices > 1.0 {
                    checked_f32(spread.clamp(0.0, 1.0), "spread")?
                } else {
                    0.0
                },
            }))
        }
        "pulse" => {
            let pulsewidth = optional_f64(object.get("pw"), "pw")?.unwrap_or(0.5);
            Ok(Some(rustel_audio::SynthSource::Pulse {
                pulsewidth: checked_f32(pulsewidth, "pw")?,
                width_lfo: pulse_width_lfo_controls(object, target_time)?,
            }))
        }
        "sbd" => {
            let decay = optional_f64(object.get("decay"), "decay")?.unwrap_or(0.5);
            let pdecay = optional_f64(object.get("pdecay"), "pdecay")?.unwrap_or(0.5);
            let penv = optional_f64(object.get("penv"), "penv")?.unwrap_or(36.0);
            // `end = holdEnd + 0.01` shortened by clip×duration.
            let mut stop = decay + 0.01;
            if let Some(clip) = optional_f64(object.get("clip"), "clip")? {
                stop = stop.min(clip * duration_secs);
            }
            Ok(Some(rustel_audio::SynthSource::Sbd {
                decay_secs: checked_f32(decay, "decay")?,
                pdecay_secs: checked_f32(pdecay.max(0.001), "pdecay")?,
                penv_semitones: checked_f32(penv, "penv")?,
                stop_secs: checked_f32(stop.max(0.011), "clip")?,
            }))
        }
        _ => Ok(None),
    }
}

/// Pulse LFO defaults: naming only `pwrate` supplies sweep 0.3; naming only
/// `pwsweep` supplies rate 1. A zero sweep builds no LFO node.
pub(super) fn pulse_width_lfo_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    target_time: f64,
) -> Result<Option<rustel_audio::PulseWidthLfoControls>, String> {
    let rate = optional_f64(object.get("pwrate"), "pwrate")?;
    let sweep = optional_f64(object.get("pwsweep"), "pwsweep")?;
    let (rate, sweep) = match (rate, sweep) {
        (None, None) => return Ok(None),
        (Some(rate), None) => (rate, 0.3),
        (None, Some(sweep)) => (1.0, sweep),
        (Some(rate), Some(sweep)) => (rate, sweep),
    };
    if sweep == 0.0 {
        return Ok(None);
    }
    Ok(Some(rustel_audio::PulseWidthLfoControls {
        frequency_hz: checked_f32(rate, "pwrate")?,
        depth: checked_f32(sweep, "pwsweep")?,
        time_secs: checked_f32(target_time, "pulse-width LFO time")?,
    }))
}

/// The SIMPLE fm chain (`fmi`/`fm` + `fmh` + optional fm ADSR). The
/// 8-operator matrix refuses loudly.
/// The ADSR an FM operator applies to its own depth, from whichever of the
/// four values the pattern set. Defaults follow the per-kind envelope defaults for
/// the FM path.
fn fm_envelope(values: [Option<f64>; 4]) -> Result<rustel_audio::Envelope, String> {
    let (attack, decay, sustain, release) = adsr_values(values, (0.001, 0.001, 1.0, 0.01));
    Ok(rustel_audio::Envelope {
        attack_secs: checked_f32(attack, "fm attack")?,
        decay_secs: checked_f32(decay, "fm decay")?,
        sustain: checked_f32(sustain, "fm sustain")?,
        release_secs: checked_f32(release, "fm release")?,
    })
}

const FM_WAVE_KEYS: [&str; 9] = [
    "fmwave", "fmwave2", "fmwave3", "fmwave4", "fmwave5", "fmwave6", "fmwave7", "fmwave8",
    "fmwave9",
];
const FM_ATTACK_KEYS: [&str; 9] = [
    "fmattack",
    "fmattack2",
    "fmattack3",
    "fmattack4",
    "fmattack5",
    "fmattack6",
    "fmattack7",
    "fmattack8",
    "fmattack9",
];
const FM_DECAY_KEYS: [&str; 9] = [
    "fmdecay", "fmdecay2", "fmdecay3", "fmdecay4", "fmdecay5", "fmdecay6", "fmdecay7", "fmdecay8",
    "fmdecay9",
];
const FM_SUSTAIN_KEYS: [&str; 9] = [
    "fmsustain",
    "fmsustain2",
    "fmsustain3",
    "fmsustain4",
    "fmsustain5",
    "fmsustain6",
    "fmsustain7",
    "fmsustain8",
    "fmsustain9",
];
const FM_RELEASE_KEYS: [&str; 9] = [
    "fmrelease",
    "fmrelease2",
    "fmrelease3",
    "fmrelease4",
    "fmrelease5",
    "fmrelease6",
    "fmrelease7",
    "fmrelease8",
    "fmrelease9",
];
pub(super) const FM_HARMONICITY_KEYS: [&str; 9] = [
    "fmh", "fmh2", "fmh3", "fmh4", "fmh5", "fmh6", "fmh7", "fmh8", "fmh9",
];
const FM_ENV_KEYS: [&str; 9] = [
    "fmenv", "fmenv2", "fmenv3", "fmenv4", "fmenv5", "fmenv6", "fmenv7", "fmenv8", "fmenv9",
];
pub(super) const FM_INDEX_KEYS: [&str; 9] = [
    "fmi", "fmi2", "fmi3", "fmi4", "fmi5", "fmi6", "fmi7", "fmi8", "fmi9",
];

pub(super) struct FilterLfoKeys {
    pub(super) rate: &'static str,
    pub(super) sync: &'static str,
    pub(super) depth: &'static str,
    pub(super) depth_frequency: &'static str,
    pub(super) shape: &'static str,
    pub(super) skew: &'static str,
    pub(super) dc: &'static str,
}

pub(super) const fn filter_lfo_keys(kind: rustel_audio::FilterLfoKind) -> FilterLfoKeys {
    match kind {
        rustel_audio::FilterLfoKind::Lowpass => FilterLfoKeys {
            rate: "lprate",
            sync: "lpsync",
            depth: "lpdepth",
            depth_frequency: "lpdepthfrequency",
            shape: "lpshape",
            skew: "lpskew",
            dc: "lpdc",
        },
        rustel_audio::FilterLfoKind::Highpass => FilterLfoKeys {
            rate: "hprate",
            sync: "hpsync",
            depth: "hpdepth",
            depth_frequency: "hpdepthfrequency",
            shape: "hpshape",
            skew: "hpskew",
            dc: "hpdc",
        },
        rustel_audio::FilterLfoKind::Bandpass => FilterLfoKeys {
            rate: "bprate",
            sync: "bpsync",
            depth: "bpdepth",
            depth_frequency: "bpdepthfrequency",
            shape: "bpshape",
            skew: "bpskew",
            dc: "bpdc",
        },
    }
}

pub(super) fn fm_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::FmControls>, String> {
    const { assert!(rustel_audio::MAX_FM_OPERATORS <= 9) };
    // Non-FM notes are the common case; skip the 8×9 matrix probe when no
    // `fmi*` key is present.
    if !object.keys().any(|key| key.starts_with("fmi")) {
        return Ok(None);
    }
    // `applyFM` walks the whole i x j matrix. The diagonal `i == j + 1` is
    // spelled `fmi{i}` - the plain chain, operator i into the one below - and
    // everything else is `fmi{i}{j}`, an arbitrary connection. Operator 1 is
    // unsuffixed throughout, and target 0 is the carrier's own frequency.

    // `fmwave{n}` names the modulator's own shape: any oscillator type or
    // noise name, defaulting to sine. An unknown name is a score error
    // rather than a silently wrong sine.
    let fm_waveform = |slot: usize| -> Result<rustel_audio::FmWave, String> {
        let key = FM_WAVE_KEYS[slot];
        let Some(value) = object.get(key).filter(|value| !value.is_null()) else {
            return Ok(rustel_audio::FmWave::Sine);
        };
        let Some(name) = value.as_str() else {
            return Err(format!("{key} must be a waveform name"));
        };
        Ok(match name {
            "sine" => rustel_audio::FmWave::Sine,
            "triangle" | "tri" => rustel_audio::FmWave::Triangle,
            "square" => rustel_audio::FmWave::Square,
            "sawtooth" | "saw" => rustel_audio::FmWave::Sawtooth,
            "white" => rustel_audio::FmWave::Noise(0),
            "pink" => rustel_audio::FmWave::Noise(1),
            "brown" => rustel_audio::FmWave::Noise(2),
            "crackle" => rustel_audio::FmWave::Noise(3),
            "blue" => rustel_audio::FmWave::Noise(4),
            other => return Err(format!("unsupported {key}: {other}")),
        })
    };

    let mut routes = [None; rustel_audio::MAX_FM_ROUTES];
    let mut used = [false; rustel_audio::MAX_FM_OPERATORS];
    let mut count = 0usize;
    for i in 1..=(rustel_audio::MAX_FM_OPERATORS as u8) {
        for j in 0..=(rustel_audio::MAX_FM_OPERATORS as u8) {
            let diagonal = i == j + 1;
            // The fixed operator range makes every route key at most five
            // ASCII bytes; absent routes need no temporary String allocation.
            let mut key = *b"fmi00";
            key[3] = b'0' + i;
            key[4] = b'0' + j;
            let len = if diagonal {
                if i == 1 { 3 } else { 4 }
            } else {
                5
            };
            let control = std::str::from_utf8(&key[..len]).expect("FM route keys are ASCII");
            let Some(amount) = optional_f64(object.get(control), control)? else {
                continue;
            };
            // `if (!amt) continue` - a zero connection is never made.
            if amount == 0.0 {
                continue;
            }
            if count == routes.len() {
                return Err(format!(
                    "FM matrix declares more than {} connections",
                    routes.len()
                ));
            }
            routes[count] = Some(rustel_audio::FmRoute {
                source: i,
                target: j,
                amount: checked_f32(amount, control)?,
                // Only the diagonal has an `fmi{n}` name a modulator can
                // address, so only it carries a modulation slot.
                mod_slot: diagonal.then_some(i - 1),
            });
            count += 1;
            // An operator is built the first time a route names it, at
            // either end. Target 0 is the carrier, which is not an operator.
            used[usize::from(i) - 1] = true;
            if j > 0 {
                used[usize::from(j) - 1] = true;
            }
        }
    }
    if count == 0 {
        return Ok(None);
    }

    let mut operators = [None; rustel_audio::MAX_FM_OPERATORS];
    for (slot, operator) in operators.iter_mut().enumerate() {
        if !used[slot] {
            continue;
        }
        let values = [
            optional_f64(object.get(FM_ATTACK_KEYS[slot]), "fmattack")?,
            optional_f64(object.get(FM_DECAY_KEYS[slot]), "fmdecay")?,
            optional_f64(object.get(FM_SUSTAIN_KEYS[slot]), "fmsustain")?,
            optional_f64(object.get(FM_RELEASE_KEYS[slot]), "fmrelease")?,
        ];
        *operator = Some(rustel_audio::FmOperator {
            harmonicity: checked_f32(
                optional_f64(object.get(FM_HARMONICITY_KEYS[slot]), "fmh")?.unwrap_or(1.0),
                "fmh",
            )?,
            waveform: fm_waveform(slot)?,
            env: if values.iter().any(Option::is_some) {
                Some(fm_envelope(values)?)
            } else {
                None
            },
            env_exponential: object
                .get(FM_ENV_KEYS[slot])
                .and_then(serde_json::Value::as_str)
                .is_none_or(|kind| kind != "lin" && kind != "linear"),
        });
    }

    Ok(Some(rustel_audio::FmControls { operators, routes }))
}

/// The spelling the voice looks a sound up by in a bank: `{bank}_{s}`.
pub fn banked_name(bank: &str, name: &str) -> String {
    format!("{bank}_{name}")
}

/// The whole bank rule: `s` becomes `{bank}_{s}`.
///
/// Returns `None` when there is no bank to apply, so the caller keeps the name
/// it already had. Alias banks (tr909 -> RolandTR909) resolve inside the
/// library lookup, after registration lowercased the keys.
pub fn bank_prefixed(
    object: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<Option<String>, String> {
    if name.is_empty() {
        return Ok(None);
    }
    match object.get("bank") {
        Some(serde_json::Value::String(bank)) => Ok(Some(banked_name(bank, name))),
        Some(serde_json::Value::Null) | None => Ok(None),
        Some(other) => match other.as_f64() {
            // `.bank('9000')` numerifies under miniAllStrings; the prefix
            // rule stringifies it right back.
            Some(bank) => Ok(Some(banked_name(&bank.to_string(), name))),
            _ => Err("bank must be a scalar bank name".to_owned()),
        },
    }
}

/// The name a wavetable gate tests: the raw `s` with the bank prefix
/// applied, so `s("basique").bank("wt_digital")` counts as the `wt_` name it
/// resolves to. Mirrors [`wavetable_controls`]'s own prefixing.
pub(super) fn banked_source_name(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let name = object.get("s").and_then(serde_json::Value::as_str)?;
    Some(
        bank_prefixed(object, name)
            .ok()
            .flatten()
            .unwrap_or_else(|| name.to_owned()),
    )
}

/// A number as JavaScript prints it, the way it names an object key: a
/// whole number has no fraction, `808` not `808.0`.
pub fn js_number_spelling(number: &serde_json::Number) -> String {
    match number.as_f64() {
        // The shortest spelling that reads back, without a `.0` and with
        // -0 as 0, as JavaScript prints a number in its usual range.
        Some(value) => (value + 0.0).to_string(),
        None => number.to_string(),
    }
}

/// `wt_`-named sounds route to the wavetable oscillator.
pub(super) fn wavetable_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
    cps: f64,
) -> Result<Option<rustel_audio::WavetableControls>, VoiceError> {
    let Some(sound) = object.get("s") else {
        return Ok(None);
    };
    let name = sound
        .as_str()
        .ok_or_else(|| "s must be a scalar sound name".to_owned())?;
    // The bank prefix goes on first: `s` becomes `{bank}_{s}` before any
    // dispatch on the name. `s("basique").bank("wt_digital")` is then
    // `wt_digital_basique` when this function tests for a wavetable. A test
    // on the raw `s` would send that spelling down the sample path and play
    // the table's raw PCM as a one-shot. The documented example for `warp`
    // uses the bank form.
    let banked;
    let name = match bank_prefixed(object, name)? {
        Some(prefixed) => {
            banked = prefixed;
            banked.as_str()
        }
        None => name,
    };
    if !name.starts_with("wt_") {
        return Ok(None);
    }
    let n = optional_f64(object.get("n"), "n")?.unwrap_or(0.0);
    // Table selection uses the same bank index math; pitch comes from the
    // frequency path, so the midi argument only matters for note-keyed
    // banks, which wavetable collections do not use.
    let id = match samples.resolve(name, n, 36.0) {
        SampleResolution::Found { id, .. } => id,
        SampleResolution::Loading => {
            return Err(VoiceError::SampleLoading(format!(
                "wavetable \"{name}:{n}\" is still loading"
            )));
        }
        SampleResolution::Failed => {
            return Err(VoiceError::SampleFailed(format!(
                "wavetable \"{name}:{n}\" failed to load"
            )));
        }
        SampleResolution::Unknown => {
            return Err(VoiceError::UnknownSound(format!(
                "unknown wavetable \"{name}\""
            )));
        }
    };
    let unison = optional_f64(object.get("unison"), "unison")?.unwrap_or(1.0);
    let voices = unison.max(1.0);
    if voices.ceil() > 32.0 {
        return Err(
            format!("unison {voices} exceeds the native wavetable's 32-voice ceiling").into(),
        );
    }
    struct WtAxisKeys {
        attack: &'static str,
        decay: &'static str,
        sustain: &'static str,
        release: &'static str,
        env: &'static str,
        rate: &'static str,
        sync: &'static str,
        shape: &'static str,
        skew: &'static str,
        depth: &'static str,
        shape_kind: &'static str,
    }
    struct WtAxisResolved {
        env_amount: f64,
        attack: f64,
        decay: f64,
        sustain: f64,
        release: f64,
        lfo_depth: f64,
        lfo_rate: f64,
        lfo_skew: Option<f64>,
        lfo_shape: u8,
    }
    let resolve_axis = |k: WtAxisKeys| -> Result<WtAxisResolved, VoiceError> {
        let values = [
            optional_f64(object.get(k.attack), k.attack)?,
            optional_f64(object.get(k.decay), k.decay)?,
            optional_f64(object.get(k.sustain), k.sustain)?,
            optional_f64(object.get(k.release), k.release)?,
        ];
        let env_amount = match optional_f64(object.get(k.env), k.env)? {
            Some(amount) => amount,
            None if values.iter().any(Option::is_some) => 0.5,
            None => 0.0,
        };
        let (attack, decay, sustain, release) = adsr_values(values, (0.0, 0.5, 0.0, 0.1));
        let rate = optional_f64(object.get(k.rate), k.rate)?;
        let sync = optional_f64(object.get(k.sync), k.sync)?;
        let shape = object.get(k.shape).filter(|value| !value.is_null());
        let skew = optional_f64(object.get(k.skew), k.skew)?;
        let has_lfo_input = rate.is_some() || sync.is_some() || shape.is_some() || skew.is_some();
        let lfo_depth = match optional_f64(object.get(k.depth), k.depth)? {
            Some(depth) => depth,
            None if has_lfo_input => 0.5,
            None => 0.0,
        };
        let lfo_rate = match sync {
            Some(sync) => cps * sync,
            None => rate.unwrap_or(1.0),
        };
        let lfo_shape = match shape {
            None => 0u8,
            Some(serde_json::Value::Number(shape)) => {
                (shape.as_f64().unwrap_or(0.0).rem_euclid(5.0)) as u8
            }
            Some(serde_json::Value::String(shape)) => match shape.as_str() {
                "tri" | "triangle" => 0,
                "sine" => 1,
                "ramp" => 2,
                "saw" => 3,
                "square" => 4,
                other => {
                    return Err(format!("unsupported {} \"{other}\"", k.shape_kind).into());
                }
            },
            Some(_) => {
                return Err(VoiceError::InvalidControl(format!(
                    "{} must be a name or number",
                    k.shape
                )));
            }
        };
        Ok(WtAxisResolved {
            env_amount,
            attack,
            decay,
            sustain,
            release,
            lfo_depth,
            lfo_rate,
            lfo_skew: skew,
            lfo_shape,
        })
    };
    // Position and warp share the same envelope-and-LFO defaults (`0.5` amount/depth
    // when any sub-control is present; linear ADSR defaults `[0, 0.5, 0, 0.1]`).
    let pos = resolve_axis(WtAxisKeys {
        attack: "wtattack",
        decay: "wtdecay",
        sustain: "wtsustain",
        release: "wtrelease",
        env: "wtenv",
        rate: "wtrate",
        sync: "wtsync",
        shape: "wtshape",
        skew: "wtskew",
        depth: "wtdepth",
        shape_kind: "wavetable LFO shape",
    })?;
    let phaserand = match optional_f64(object.get("wtphaserand"), "wtphaserand")? {
        Some(value) => {
            if value != 0.0 {
                1.0
            } else {
                0.0
            }
        }
        None if voices > 1.0 => 1.0,
        None => 0.0,
    };
    let warp = resolve_axis(WtAxisKeys {
        attack: "warpattack",
        decay: "warpdecay",
        sustain: "warpsustain",
        release: "warprelease",
        env: "warpenv",
        rate: "warprate",
        sync: "warpsync",
        shape: "warpshape",
        skew: "warpskew",
        depth: "warpdepth",
        shape_kind: "wavetable warp LFO shape",
    })?;
    // `warpmode` takes a name or an index; anything unrecognised is NONE,
    // matching `Warpmode[name.toUpperCase()] ?? Warpmode.NONE`.
    let warp_mode = match object.get("warpmode").filter(|value| !value.is_null()) {
        None => rustel_audio::WarpMode::None,
        Some(serde_json::Value::String(name)) => rustel_audio::WarpMode::from_name(name),
        Some(serde_json::Value::Number(index)) => {
            rustel_audio::WarpMode::from_index(index.as_f64().unwrap_or(0.0) as i32)
        }
        Some(_) => {
            return Err(VoiceError::InvalidControl(
                "warpmode must be a name or number".into(),
            ));
        }
    } as u8;
    Ok(Some(rustel_audio::WavetableControls {
        table: id,
        frame_len: 2048,
        voices: voices as f32,
        lfo_shape: pos.lfo_shape,
        phaserand,
        freqspread: checked_f32(
            optional_f64(object.get("detune"), "detune")?.unwrap_or(0.18),
            "detune",
        )?,
        panspread: checked_f32(
            optional_f64(object.get("spread"), "spread")?.unwrap_or(0.7),
            "spread",
        )?,
        position: checked_f32(optional_f64(object.get("wt"), "wt")?.unwrap_or(0.0), "wt")?,
        pos_env_amount: checked_f32(pos.env_amount, "wtenv")?,
        pos_attack: checked_f32(pos.attack, "wtattack")?,
        pos_decay: checked_f32(pos.decay, "wtdecay")?,
        pos_sustain: checked_f32(pos.sustain, "wtsustain")?,
        pos_release: checked_f32(pos.release, "wtrelease")?,
        lfo_depth: checked_f32(pos.lfo_depth, "wtdepth")?,
        lfo_rate: checked_f32(pos.lfo_rate, "wtrate")?,
        lfo_skew: checked_f32(pos.lfo_skew.unwrap_or(0.5), "wtskew")?,
        warp: checked_f32(
            optional_f64(object.get("warp"), "warp")?.unwrap_or(0.0),
            "warp",
        )?,
        warp_mode,
        warp_env_amount: checked_f32(warp.env_amount, "warpenv")?,
        warp_attack: checked_f32(warp.attack, "warpattack")?,
        warp_decay: checked_f32(warp.decay, "warpdecay")?,
        warp_sustain: checked_f32(warp.sustain, "warpsustain")?,
        warp_release: checked_f32(warp.release, "warprelease")?,
        warp_lfo_depth: checked_f32(warp.lfo_depth, "warpdepth")?,
        warp_lfo_rate: checked_f32(warp.lfo_rate, "warprate")?,
        warp_lfo_skew: checked_f32(warp.lfo_skew.unwrap_or(0.5), "warpskew")?,
        warp_lfo_dc: checked_f32(
            optional_f64(object.get("warpdc"), "warpdc")?.unwrap_or(0.0),
            "warpdc",
        )?,
        warp_lfo_shape: warp.lfo_shape,
        lfo_dc: checked_f32(
            optional_f64(object.get("wtdc"), "wtdc")?.unwrap_or(0.0),
            "wtdc",
        )?,
    }))
}

/// ADSR resolution with explicit defaults: all-absent returns the defaults;
/// otherwise sustain falls back to 1 when decay is absent and to the 0.001
/// floor when decay was given, floors included throughout.
pub(super) fn adsr_values(
    values: [Option<f64>; 4],
    defaults: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let [a, d, s, r] = values;
    if a.is_none() && d.is_none() && s.is_none() && r.is_none() {
        return defaults;
    }
    let sustain = match s {
        Some(s) => s,
        None if (a.is_some() && d.is_none()) || (a.is_none() && d.is_none()) => 1.0,
        None => 0.001,
    };
    (
        a.unwrap_or(0.0).max(0.001),
        d.unwrap_or(0.0).max(0.001),
        sustain.min(1.0),
        r.unwrap_or(0.0).max(0.01),
    )
}

/// Why a `begin`/`end` pair cannot be played, said in the score's terms.
///
/// The pair is a position in the sound: 0 at its start, 1 at its end. A
/// score rarely writes one directly. `slice(n, ...)` turns a slice number
/// into it, so the numbers that arrive here are often ones nobody typed:
/// `slice(8, "100")` asks for piece 100 of eight, which is 12.5 to 12.625
/// of the way through. A message that states only the failed inequality
/// does not explain the 100 or the 8 that the user wrote.
fn slice_refusal(begin: f64, end: f64) -> String {
    let tidy = |value: f64| {
        let text = format!("{value:.4}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let ends_first = end <= begin;
    let (begin, end) = (tidy(begin), tidy(end));
    if ends_first {
        return format!("this plays the sound from {begin} to {end}, which ends before it starts");
    }
    format!(
        "this plays the sound from {begin} to {end}, and a position in a sound runs from 0 to 1 \
         - with slice(n, …) the pieces are numbered 0 to n-1"
    )
}

/// The longest text one `talkit` hap speaks, in characters.
const MAX_SPEECH_CHARS: usize = 300;

/// The words a render refuses a `talkit` hap with for its text or settings,
/// judged as the voice judges them, without speaking. `None` for a hap with
/// no `talkit`, one a plugin or Csound plays instead, or one the voice takes.
/// `rustel check` reports these.
pub fn talkit_refusal(value: &serde_json::Value) -> Option<String> {
    let object = value.as_object()?;
    let fields = object.get("talkit")?;
    if ["csound", "csoundm", "vsti", "sc_synth", "scsynth"]
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return None;
    }
    speech_request(object, fields)
        .err()
        .map(VoiceError::into_message)
}

/// The text and settings of a `talkit` hap, or the refusal of them.
pub(super) fn speech_request<'a>(
    object: &serde_json::Map<String, serde_json::Value>,
    fields: &'a serde_json::Value,
) -> Result<SpeechRequest<'a>, VoiceError> {
    // The talkit call writes one object: `talkit("hi", { quality: "sung" })`
    // carries `{ talkit: { text: "hi", quality: "sung" } }`.
    let Some(fields) = fields.as_object() else {
        return Err(VoiceError::InvalidControl(
            "talkit must be an object with a text field".into(),
        ));
    };
    let text = fields
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| VoiceError::InvalidControl("talkit text must be text".into()))?;
    let length = text.chars().count();
    if length > MAX_SPEECH_CHARS {
        return Err(VoiceError::InvalidControl(format!(
            "talkit text is {length} characters; maximum is {MAX_SPEECH_CHARS}"
        )));
    }
    Ok(SpeechRequest {
        text,
        params: speech_params(object, fields)?,
    })
}

/// The `talkit` hap: the host renders the text to a sample and the sampler
/// plays it. The spoken word is the source, so `speed` is its playback rate
/// and `cut`, `release` and `clip` keep their sample meanings. `freq`, `note`
/// and `octave` set the pitch the voice speaks at, so they never transpose
/// the playback.
pub(super) fn speech_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
) -> Result<Option<rustel_audio::SampleControls>, VoiceError> {
    let Some(fields) = object.get("talkit") else {
        return Ok(None);
    };
    let request = speech_request(object, fields)?;
    let (id, natural_duration_secs, envelope_peak) = match samples.insert_speech(&request)? {
        SampleResolution::Found {
            id,
            duration_secs,
            envelope_peak,
            ..
        } => (id, duration_secs, envelope_peak),
        SampleResolution::Loading => {
            return Err(VoiceError::SampleLoading(
                "talkit speech is still rendering".into(),
            ));
        }
        SampleResolution::Failed => {
            return Err(VoiceError::SampleFailed(
                "talkit speech failed to render".into(),
            ));
        }
        SampleResolution::Unknown => {
            return Err(VoiceError::UnknownSound(
                "talkit needs a sample bank, and this host has none".into(),
            ));
        }
    };
    let speed = optional_f64(object.get("speed"), "speed")?.unwrap_or(1.0);
    // The same per-hap no-op as a silent sample event.
    if speed == 0.0 {
        return Ok(Some(rustel_audio::SampleControls {
            sample: id,
            playback_rate: 1.0,
            begin: 0.0,
            end: 1.0,
            hold: rustel_audio::SampleHold::Slice,
            muted: true,
            loop_secs: None,
            envelope_peak: 1.0,
            reversed: false,
            nudge_secs: 0.0,
            cut: None,
        }));
    }
    let rate = speed.abs();
    if !rate.is_finite() || rate <= 0.0 {
        return Err(format!("talkit playback rate {rate} is not finite and positive").into());
    }
    let slice_duration = natural_duration_secs / rate;
    if !slice_duration.is_finite() || slice_duration > 24.0 * 60.0 * 60.0 {
        return Err(
            format!("talkit speech lasts {slice_duration} seconds; maximum is 86400").into(),
        );
    }
    let playback_rate = checked_f32(rate, "talkit playback rate")?;
    if playback_rate == 0.0 {
        return Err(VoiceError::InvalidControl(
            "talkit speed is too small for native f32 playback".into(),
        ));
    }
    Ok(Some(rustel_audio::SampleControls {
        sample: id,
        playback_rate,
        // The word plays whole: slicing a spoken word at `begin`/`end` has no
        // useful meaning, so the slice stays the entire buffer.
        begin: 0.0,
        end: 1.0,
        // Like a sample: the word plays to its end unless the hap gates it
        // (`release`, `clip`).
        hold: if object.get("clip").is_some_and(|value| !value.is_null())
            || object.get("release").is_some_and(|value| !value.is_null())
        {
            rustel_audio::SampleHold::Hap
        } else {
            rustel_audio::SampleHold::Slice
        },
        muted: false,
        loop_secs: None,
        envelope_peak: checked_f32(envelope_peak, "talkit envelope peak")?,
        reversed: speed < 0.0,
        nudge_secs: 0.0,
        cut: optional_f64(object.get("cut"), "cut")?
            .map(|cut| checked_f32(cut, "cut"))
            .transpose()?,
    }))
}

/// The settings a `talkit` hap speaks with. The keys and values are the ones
/// the talkit command line takes, read by the same parser. A personality
/// applies its whole preset first, so the single settings override it in
/// whatever order the object lists them. `freq` or `note` set the pitch when
/// no `pitch` setting does.
fn speech_params(
    object: &serde_json::Map<String, serde_json::Value>,
    fields: &serde_json::Map<String, serde_json::Value>,
) -> Result<rustel_talkit::params::Params, VoiceError> {
    use rustel_talkit::params::{ParamError, Params, Setting};
    let refused = |error: ParamError| VoiceError::InvalidControl(format!("talkit: {error}"));
    let mut settings = Vec::with_capacity(fields.len());
    for (key, value) in fields {
        if key == "text" || value.is_null() {
            continue;
        }
        let setting =
            Setting::parse(key).ok_or_else(|| refused(ParamError::UnknownKey(key.clone())))?;
        settings.push((setting, value));
    }
    settings.sort_by_key(|(setting, _)| *setting != Setting::Personality);
    let mut params = Params::default();
    for &(setting, value) in &settings {
        let written = match value {
            serde_json::Value::String(text) => std::borrow::Cow::Borrowed(text.as_str()),
            // A whole number reads as one, wherever the JSON form put it.
            serde_json::Value::Number(number) => match number.as_f64() {
                Some(whole) if whole.fract() == 0.0 && whole.abs() < 1e15 => {
                    std::borrow::Cow::Owned((whole as i64).to_string())
                }
                _ => std::borrow::Cow::Owned(number.to_string()),
            },
            other => std::borrow::Cow::Owned(other.to_string()),
        };
        params.set(setting, &written).map_err(refused)?;
    }
    if !settings
        .iter()
        .any(|(setting, _)| *setting == Setting::Pitch)
        && let Some(hz) = speech_note_pitch(object)?
    {
        params.pitch = hz;
    }
    Ok(params)
}

/// The pitch a hap's `freq`, or else its `note`, asks the voice to start on,
/// moved by `octave`, the way the synth path reads them: a zero `freq`, a
/// zero note and an empty note are no pitch at all. The pitch rounds to the
/// nearest cent, so float noise in a computed note does not render the same
/// words twice.
fn speech_note_pitch(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<f32>, VoiceError> {
    let midi = match optional_f64(object.get("freq"), "freq")? {
        Some(hz) if hz != 0.0 => {
            if !(hz.is_finite() && hz > 0.0) {
                return Err(VoiceError::InvalidControl(format!(
                    "talkit: freq {hz} is not a positive frequency"
                )));
            }
            69.0 + 12.0 * (hz / 440.0).log2()
        }
        _ => match object.get("note") {
            None | Some(serde_json::Value::Null) => return Ok(None),
            Some(serde_json::Value::Number(midi)) => match midi.as_f64() {
                Some(0.0) => return Ok(None),
                Some(midi) => midi,
                None => return Err(non_scalar_speech_note()),
            },
            Some(serde_json::Value::String(text)) if text.is_empty() => return Ok(None),
            Some(serde_json::Value::String(text)) => rustel_core::util::note_to_midi(text, 3)?,
            Some(_) => return Err(non_scalar_speech_note()),
        },
    };
    let octave = optional_f64(object.get("octave"), "octave")?.unwrap_or(0.0);
    let midi = ((midi + 12.0 * octave) * 100.0).round() / 100.0;
    let hz = midi_to_hz(midi)? as f32;
    let range = rustel_talkit::params::NOTE_PITCH;
    // The range is written in whole hertz, and C7 is 2093.0045 Hz, a hair
    // above its top. A note within a cent of either end is that end, so the
    // documented C1 to C7 all speak.
    let cent = 2f32.powf(1.0 / 1200.0);
    let hz = if hz > *range.end() && hz <= range.end() * cent {
        *range.end()
    } else if hz < *range.start() && hz >= range.start() / cent {
        *range.start()
    } else {
        hz
    };
    if !range.contains(&hz) {
        return Err(VoiceError::InvalidControl(format!(
            "talkit: a voice speaks from C1 to C7 ({} to {} Hz), and this note asks for {hz:.1} Hz",
            range.start(),
            range.end()
        )));
    }
    Ok(Some(hz))
}

fn non_scalar_speech_note() -> VoiceError {
    VoiceError::InvalidControl("talkit: note must be a note name or a MIDI number".into())
}

pub(super) fn sample_controls(
    object: &serde_json::Map<String, serde_json::Value>,
    samples: &dyn SampleLookup,
) -> Result<Option<rustel_audio::SampleControls>, VoiceError> {
    let Some(sound) = object.get("s") else {
        return Ok(None);
    };
    let name = sound
        .as_str()
        .ok_or_else(|| "s must be a scalar sound name".to_owned())?;
    // The entire bank rule: `s` becomes `{bank}_{s}`. Alias banks
    // (tr909 → RolandTR909) resolve inside the library lookup, after
    // registration lowercased the keys.
    let banked;
    let plain = name;
    let name = match object.get("bank") {
        Some(serde_json::Value::String(bank)) if !name.is_empty() => {
            banked = banked_name(bank, name);
            banked.as_str()
        }
        Some(serde_json::Value::Null) | None => name,
        Some(other) => match other.as_f64() {
            // `.bank('9000')` numerifies under miniAllStrings; the prefix
            // rule stringifies it right back.
            Some(bank) if !name.is_empty() => {
                banked = banked_name(&bank.to_string(), name);
                banked.as_str()
            }
            _ => {
                return Err(VoiceError::InvalidControl(
                    "bank must be a scalar bank name".into(),
                ));
            }
        },
    };
    // Built-in synth names are oscillator sources, never unbanked samples.
    // Decide that before parsing sample pitch: upstream's synth path treats a
    // falsy note (including the empty string produced by a fractional
    // transpose of a named note) as its default pitch. Parsing it here as a
    // sample note rejected the whole replacement before the oscillator path
    // could apply that fallback. An explicit bank still takes the sample
    // route, so `s("supersaw").bank("my_bank")` keeps its bank semantics.
    let banked_name = !std::ptr::eq(name, plain);
    if !banked_name && is_synth_only_sound(name) {
        return Ok(None);
    }
    // Sample pitch: freq wins, then note, then a default that depends on the
    // kind of sound. An ordinary sample bank falls back to midi 36; a gm_*
    // soundfont falls back to c3, which is midi 48 - the soundfont loader
    // carries its own default and it is an octave up from the sampler's.
    let default_midi = sample_default_midi(name);
    let pitch = || -> Result<f64, String> {
        Ok(match object.get("freq") {
            Some(serde_json::Value::Number(freq)) => {
                let freq = freq
                    .as_f64()
                    .ok_or_else(|| "freq must be a finite number".to_owned())?;
                69.0 + 12.0 * (checked_frequency(freq)? / 440.0).log2()
            }
            _ => match object.get("note") {
                Some(serde_json::Value::String(note)) => {
                    rustel_core::util::note_to_midi(note, 3)
                        .map_err(|error| explain_unplayable(note, error))?
                }
                Some(serde_json::Value::Number(note)) => note
                    .as_f64()
                    .filter(|note| note.is_finite())
                    .ok_or_else(|| "note must be a finite MIDI number".to_owned())?,
                _ => default_midi,
            },
        })
    };
    let picked = pitch().and_then(|midi| Ok((optional_f64(object.get("n"), "n")?, midi)));
    let (n, midi) = match picked {
        Ok((n, midi)) => (n.unwrap_or(0.0), midi),
        // `one` and `blue` give way to a sample of their name only. With
        // none, the synth plays, and takes a note or `n` a sample refuses
        // as its default.
        Err(error) if !banked_name && native_synth_yields_to_sample(name) => {
            return match samples.resolve(name, 0.0, default_midi) {
                SampleResolution::Unknown => Ok(None),
                SampleResolution::Loading => Err(VoiceError::SampleLoading(format!(
                    "sample \"{name}\" is still loading"
                ))),
                _ => Err(error.into()),
            };
        }
        Err(error) => return Err(error.into()),
    };
    let (id, transpose, natural_duration_secs, loop_secs, envelope_peak, soundfont) =
        match samples.resolve(name, n, midi) {
            SampleResolution::Found {
                id,
                transpose,
                duration_secs,
                loop_secs,
                envelope_peak,
                soundfont,
            } => (
                id,
                transpose,
                duration_secs,
                loop_secs,
                envelope_peak,
                soundfont,
            ),
            SampleResolution::Loading => {
                // Never fatal: the runtime's per-voice skip-and-log drops
                // this one onset, like a late-fetch skip.
                return Err(VoiceError::SampleLoading(format!(
                    "sample \"{name}:{n}\" is still loading"
                )));
            }
            SampleResolution::Failed => {
                // A loaded font has notes only in its own range: a note
                // outside it is not a failed load.
                if let Some((low, high)) = samples.note_range(name, n) {
                    let range = if (low..=high).contains(&midi) {
                        format!("it has gaps between midi {low} and {high}")
                    } else {
                        format!("it plays midi {low} to {high}")
                    };
                    return Err(VoiceError::NoteOutsideFont(format!(
                        "sample \"{name}:{n}\" has no note at midi {midi}: {range}"
                    )));
                }
                return Err(VoiceError::SampleFailed(format!(
                    "sample \"{name}:{n}\" failed to load"
                )));
            }
            // Not a sample: the oscillator path decides whether the name
            // means anything (and refuses loudly when it does not).
            SampleResolution::Unknown => {
                // An explicitly banked name a dedicated synth would claim
                // has no oscillator fallback: the score asked the bank for
                // that sound, and the bank does not have it. A basic
                // oscillator name keeps its oscillator, as
                // `s('sine').bank(...)` always had.
                if banked_name && is_dedicated_synth_sound(plain) {
                    return Err(VoiceError::UnknownSound(format!(
                        "{name} is not loaded - that layer stays silent, the rest plays"
                    )));
                }
                return Ok(None);
            }
        };
    // A soundfont zone plays at its note's pitch, from its start: `speed`,
    // `begin`/`end`, `unit`, `cut` and `nudge` do not reach it.
    let sampler_control = |key: &str| object.get(key).filter(|_| !soundfont);
    let speed = optional_f64(sampler_control("speed"), "speed")?.unwrap_or(1.0);
    // The reference returns before loading or inspecting any other sample
    // controls when speed is exactly zero. Preserve that per-hap no-op rather
    // than turning one silent event into an error for its entire scheduler
    // tick.
    if speed == 0.0 {
        return Ok(Some(rustel_audio::SampleControls {
            sample: id,
            playback_rate: 1.0,
            begin: 0.0,
            end: 1.0,
            hold: rustel_audio::SampleHold::Slice,
            muted: true,
            loop_secs: None,
            envelope_peak: 1.0,
            reversed: false,
            nudge_secs: 0.0,
            cut: None,
        }));
    }
    // A hap-level `transpose` control is not read: transpose derives from
    // note/midi, so the key is ignored here too.
    let begin = optional_f64(sampler_control("begin"), "begin")?.unwrap_or(0.0);
    let end = optional_f64(sampler_control("end"), "end")?.unwrap_or(1.0);
    if !(0.0..=1.0).contains(&begin) || !(0.0..=1.0).contains(&end) || end <= begin {
        return Err(slice_refusal(begin, end).into());
    }
    // A stretch renders one body and plays a part of it. `slice` and `splice`
    // mark their notes with `_slices`, and `loop` / `unit("c")` interpret
    // fractions and duration against the whole sample, so those keep one body
    // of the whole sample to stay continuous with `timeStretch(1)`. Any other
    // pair names the region the body holds, and the body plays whole.
    let unit_cycles =
        matches!(sampler_control("unit"), Some(serde_json::Value::String(u)) if u == "c");
    let (id, natural_duration_secs, (begin, end)) =
        match optional_f64(object.get("timeStretch"), "timeStretch")? {
            None => (id, natural_duration_secs, (begin, end)),
            Some(_) if soundfont => {
                return Err(VoiceError::InvalidControl(
                "timeStretch: a gm_* zone plays one recorded note per key and cannot be stretched"
                    .into(),
            ));
            }
            // A ratio of one is the sample itself: no render, no extra slot.
            Some(ratio) if rustel_audio::time_stretch::settled_ratio(ratio)? == 1.0 => {
                (id, natural_duration_secs, (begin, end))
            }
            Some(ratio) => {
                let uses_whole_frame = object.contains_key("_slices")
                    || unit_cycles
                    || optional_f64(object.get("loop"), "loop")?.is_some_and(|l| l != 0.0);
                let (region, part) = if uses_whole_frame {
                    (rustel_audio::time_stretch::WHOLE, (begin, end))
                } else {
                    ((begin, end), (0.0, 1.0))
                };
                match samples.time_stretch(name, n, midi, region, ratio) {
                    SampleResolution::Found {
                        id, duration_secs, ..
                    } => (id, duration_secs, part),
                    SampleResolution::Loading => {
                        // Never fatal, like a sample that has not finished loading.
                        return Err(VoiceError::SampleLoading(format!(
                            "sample \"{name}:{n}\" is still stretching"
                        )));
                    }
                    SampleResolution::Failed => {
                        return Err(VoiceError::SampleFailed(format!(
                            "sample \"{name}:{n}\" could not be stretched to {ratio}x"
                        )));
                    }
                    SampleResolution::Unknown => {
                        return Err(VoiceError::InvalidControl(format!(
                            "timeStretch: this host cannot stretch sample \"{name}\""
                        )));
                    }
                }
            }
        };
    // `playbackRate = |speed| * 2^(transpose/12)`; the library already
    // derived `transpose` from this hap's midi and the bank's shape.
    // `unit: 'c'` scales the rate by the buffer duration; other units are
    // ignored.
    let mut rate = speed.abs() * 2.0f64.powf(transpose / 12.0);
    if unit_cycles {
        rate *= natural_duration_secs;
    }
    if !rate.is_finite() || rate <= 0.0 {
        return Err(format!("sample playback rate {rate} is not finite and positive").into());
    }
    let slice_duration = natural_duration_secs * (end - begin) / rate;
    if !slice_duration.is_finite() || slice_duration > 24.0 * 60.0 * 60.0 {
        return Err(
            format!("sample slice lasts {slice_duration} seconds; maximum is 86400").into(),
        );
    }
    let playback_rate = checked_f32(rate, "sample playback rate")?;
    if playback_rate == 0.0 {
        return Err(VoiceError::InvalidControl(
            "sample speed is too small for native f32 playback".into(),
        ));
    }
    Ok(Some(rustel_audio::SampleControls {
        sample: id,
        playback_rate,
        begin: checked_f32(begin, "begin")?,
        end: checked_f32(end, "end")?,
        // A looping source is gated by the HAP: the buffer source loops and
        // the gain envelope ends the note. A PRESENT `loop` control (even 0,
        // which does not loop) also switches the duration to the hap
        // (`clip == null && loop == null`).
        hold: if loop_secs.is_some()
            || object.get("loop").is_some_and(|value| !value.is_null())
            || object.get("clip").is_some_and(|value| !value.is_null())
            || object.get("release").is_some_and(|value| !value.is_null())
        {
            rustel_audio::SampleHold::Hap
        } else {
            rustel_audio::SampleHold::Slice
        },
        muted: false,
        loop_secs: match loop_secs {
            Some((start, end)) => Some((
                checked_f32(start, "soundfont loop start")?,
                checked_f32(end, "soundfont loop end")?,
            )),
            // `loop` truthy: loopStart/loopEnd = loopBegin/loopEnd × the
            // buffer's natural duration.
            None if optional_f64(object.get("loop"), "loop")?.is_some_and(|l| l != 0.0) => {
                let (loop_begin, loop_end) = loop_fractions(
                    optional_f64(object.get("loopBegin"), "loopBegin")?.unwrap_or(0.0),
                    optional_f64(object.get("loopEnd"), "loopEnd")?.unwrap_or(1.0),
                );
                Some((
                    checked_f32(loop_begin * natural_duration_secs, "loopBegin")?,
                    checked_f32(loop_end * natural_duration_secs, "loopEnd")?,
                ))
            }
            None => None,
        },
        envelope_peak: checked_f32(envelope_peak, "soundfont envelope peak")?,
        reversed: speed < 0.0,
        cut: optional_f64(sampler_control("cut"), "cut")?
            .map(|cut| checked_f32(cut, "cut"))
            .transpose()?,
        // Negative nudge would need the source to start before the hap
        // frame; clamp to 0 (the envelope timing is unchanged either way).
        nudge_secs: checked_f32(
            optional_f64(sampler_control("nudge"), "nudge")?
                .unwrap_or(0.0)
                .max(0.0),
            "nudge",
        )?,
    }))
}

pub(super) fn oscillator_waveform(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<rustel_audio::Waveform, VoiceError> {
    let Some(value) = object.get("s") else {
        return Ok(rustel_audio::Waveform::Triangle);
    };
    let name = value
        .as_str()
        .ok_or_else(|| "s must be a scalar oscillator name".to_owned())?
        .to_ascii_lowercase();
    match name.as_str() {
        "sine" | "sin" => Ok(rustel_audio::Waveform::Sine),
        "triangle" | "tri" => Ok(rustel_audio::Waveform::Triangle),
        "square" | "sqr" => Ok(rustel_audio::Waveform::Square),
        "sawtooth" | "saw" => Ok(rustel_audio::Waveform::Sawtooth),
        // 'user' without partials logs and falls back to triangle; with
        // partials the additive path overrides the waveform.
        "user" => Ok(rustel_audio::Waveform::Triangle),
        // Every source has been tried by now: a sample bank, a synth, an
        // oscillator. The message names the sound that was looked for and
        // says what happens to the music, not what the oscillator table
        // holds. Under `.bank` the name is `{bank}_{s}`, which shows the
        // bank that has no such sound.
        _ => {
            let sound = value
                .as_str()
                .and_then(|plain| bank_prefixed(object, plain).ok().flatten())
                .unwrap_or(name);
            Err(VoiceError::UnknownSound(format!(
                "{sound} is not loaded - that layer stays silent, the rest plays"
            )))
        }
    }
}

pub(super) fn synth_envelope(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<rustel_audio::Envelope, String> {
    let attack = optional_f64(object.get("attack"), "attack")?;
    let decay = optional_f64(object.get("decay"), "decay")?;
    let sustain = optional_f64(object.get("sustain"), "sustain")?;
    let release = optional_f64(object.get("release"), "release")?;
    let (attack, decay, sustain, release) =
        if attack.is_none() && decay.is_none() && sustain.is_none() && release.is_none() {
            let sustain = if object.get("s").and_then(serde_json::Value::as_str) == Some("bus") {
                1.0
            } else {
                0.6
            };
            (0.001, 0.05, sustain, 0.01)
        } else {
            let resolved_sustain = sustain.unwrap_or(
                if (attack.is_some() && decay.is_none()) || (attack.is_none() && decay.is_none()) {
                    1.0
                } else {
                    0.001
                },
            );
            (
                attack.unwrap_or(0.0).max(0.001),
                decay.unwrap_or(0.0).max(0.001),
                resolved_sustain.min(1.0),
                release.unwrap_or(0.0).max(0.01),
            )
        };
    Ok(rustel_audio::Envelope {
        attack_secs: checked_f32(attack, "attack")?,
        decay_secs: checked_f32(decay, "decay")?,
        sustain: checked_f32(sustain, "sustain")?,
        release_secs: checked_f32(release, "release")?,
    })
}

pub(super) fn sample_envelope(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<rustel_audio::Envelope, String> {
    let attack = optional_f64(object.get("attack"), "attack")?;
    let decay = optional_f64(object.get("decay"), "decay")?;
    let sustain = optional_f64(object.get("sustain"), "sustain")?;
    let release = optional_f64(object.get("release"), "release")?;
    let (attack, decay, sustain, release) =
        if attack.is_none() && decay.is_none() && sustain.is_none() && release.is_none() {
            (0.001, 0.001, 1.0, 0.01)
        } else {
            let resolved_sustain = sustain.unwrap_or(
                if (attack.is_some() && decay.is_none()) || (attack.is_none() && decay.is_none()) {
                    1.0
                } else {
                    0.001
                },
            );
            (
                attack.unwrap_or(0.0).max(0.001),
                decay.unwrap_or(0.0).max(0.001),
                resolved_sustain.min(1.0),
                release.unwrap_or(0.0).max(0.01),
            )
        };
    Ok(rustel_audio::Envelope {
        attack_secs: checked_f32(attack, "attack")?,
        decay_secs: checked_f32(decay, "decay")?,
        sustain: checked_f32(sustain, "sustain")?,
        release_secs: checked_f32(release, "release")?,
    })
}

/// The loop points a sample voice of `value` does not play, as written:
/// with `loop` on, a `loopBegin` below 0, or not before `loopEnd` capped at
/// 1, loops the whole sample. See [`loop_fractions`]. A synth, a wavetable,
/// a `gm_*` zone, which may keep a loop of its own, and a note sent out of
/// rustel have no sample loop to judge.
pub fn ignored_loop_points(value: &serde_json::Value) -> Option<(f64, f64)> {
    let number = |key| value.get(key).and_then(serde_json::Value::as_f64);
    if !number("loop").is_some_and(|on| on != 0.0) {
        return None;
    }
    let sound = value.get("s").and_then(serde_json::Value::as_str)?;
    let sound = sound.split_once(':').map_or(sound, |(name, _)| name);
    let sent = ["midiport", "oscport", "serialport"]
        .iter()
        .any(|key| value.get(*key).is_some_and(|port| !port.is_null()));
    if sent || is_synth_only_sound(sound) || sound.starts_with("gm_") || sound.starts_with("wt_") {
        return None;
    }
    let begin = number("loopBegin").unwrap_or(0.0);
    let end = number("loopEnd").unwrap_or(1.0);
    (loop_fractions(begin, end) != (begin, end.min(1.0))).then_some((begin, end))
}

/// The loop points a sample source plays, as fractions of its buffer.
/// The end is capped at the buffer. A pair that is then negative, empty or
/// out of order loops the whole buffer, as Web Audio's loop rule does; this
/// includes `loopEnd(0)`.
pub(super) fn loop_fractions(begin: f64, end: f64) -> (f64, f64) {
    let end = end.min(1.0);
    if begin >= 0.0 && begin < end {
        (begin, end)
    } else {
        (0.0, 1.0)
    }
}

/// `partials`: an array of magnitudes, or a count of all-1 magnitudes
/// (`n` doubles as that count on synth sounds), scaled by the base
/// waveform's Fourier terms and rotated by optional `phases`.
/// The wave normalizes like createPeriodicWave's default.
pub(super) fn partials_controls(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<rustel_audio::PartialsControls>, String> {
    let kind = match object.get("s").and_then(serde_json::Value::as_str) {
        Some(name) => name.to_ascii_lowercase(),
        None => return Ok(None),
    };
    // Sine and a stock waveform without partials skip the custom wave;
    // 'user' without partials falls back to triangle.
    if !matches!(
        kind.as_str(),
        "sawtooth" | "saw" | "square" | "sqr" | "triangle" | "tri" | "user"
    ) {
        return Ok(None);
    }
    let raw = object
        .get("partials")
        .filter(|v| !v.is_null())
        .or_else(|| object.get("n").filter(|v| !v.is_null()));
    let Some(raw) = raw else {
        return Ok(None);
    };
    let (requested, mags): (usize, Vec<f64>) = match raw {
        serde_json::Value::Array(items) => (
            items.len(),
            items
                .iter()
                .take(rustel_audio::played_partials(items.len()))
                .map(|v| v.as_f64().unwrap_or(0.0))
                .collect(),
        ),
        other => match other.as_f64() {
            Some(count) if count >= 1.0 => {
                let requested = count as usize;
                (
                    requested,
                    vec![1.0; rustel_audio::played_partials(requested)],
                )
            }
            _ => return Ok(None),
        },
    };
    if mags.is_empty() {
        return Ok(None);
    }
    if mags.len() < requested {
        report_notice(
            format!(
                "{} partials requested; the first {} play",
                requested,
                mags.len()
            ),
            serde_json::json!({
                "partials_truncated": {
                    "requested": requested,
                    "kept": mags.len()
                }
            }),
        );
    }
    let phases: Vec<f64> = match object.get("phases") {
        Some(serde_json::Value::Array(items)) => {
            items.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect()
        }
        _ => Vec::new(),
    };
    let mut real = Vec::with_capacity(mags.len());
    let mut imag = Vec::with_capacity(mags.len());
    for (k, mag) in mags.iter().enumerate() {
        let n = (k + 1) as f64;
        let (r, i) = match kind.as_str() {
            "sawtooth" | "saw" => (0.0, -1.0 / n),
            "square" | "sqr" => (0.0, if (k + 1) % 2 == 0 { 0.0 } else { 1.0 / n }),
            "triangle" | "tri" => (if (k + 1) % 2 == 0 { 0.0 } else { 1.0 / (n * n) }, 0.0),
            _ => (0.0, 1.0), // 'user'
        };
        let mut r = r * mag;
        let mut i = i * mag;
        let phase = phases.get(k).copied().unwrap_or(0.0);
        if phase != 0.0 {
            let c = (std::f64::consts::TAU * phase).cos();
            let s = (std::f64::consts::TAU * phase).sin();
            let (r0, i0) = (r, i);
            r = c * r0 - s * i0;
            i = s * r0 + c * i0;
        }
        real.push(r as f32);
        imag.push(i as f32);
    }
    // A list whose every magnitude is zero still builds a periodic wave in
    // the browser: an all-zero table, so the note is silent rather than a
    // stock waveform. `randL` hands one over at cycle zero.
    Ok(Some(rustel_audio::register_partials(
        requested, &real, &imag,
    )))
}

/// The pitch a sample voice takes when the score names no note, by the
/// name it looks the sound up with.
///
/// An ordinary sample bank uses midi 36; a `gm_*` soundfont uses c3, midi 48,
/// because the soundfont loader carries its own default an octave above the
/// sampler's.
pub fn sample_default_midi(name: &str) -> f64 {
    if name.starts_with("gm_") { 48.0 } else { 36.0 }
}

#[cfg(test)]
mod zzfx_resolve_tests {
    fn resolved(object: serde_json::Value) -> rustel_audio::OnsetEvent {
        crate::resolve_voice(&object, 1, 0.5, 0.0, 48_000, 0.5).expect("resolves")
    }

    /// ZzFX bakes its envelope into the generated samples, which play with
    /// no outer ADSR. The hap's ADSR keys are zzfx parameters only.
    #[test]
    fn a_zzfx_voice_gets_a_flat_outer_envelope_whatever_its_adsr_keys_say() {
        let event = resolved(serde_json::json!({
            "s": "z_sawtooth", "note": "c3",
            "attack": 0.05, "decay": 0.1, "sustain": 0.5, "release": 0.3,
        }));
        let envelope = event.controls.envelope;
        assert_eq!(envelope.attack_secs, 0.0);
        assert_eq!(envelope.decay_secs, 0.0);
        assert_eq!(envelope.sustain, 1.0);
        assert_eq!(envelope.release_secs, 0.0);
        let Some(rustel_audio::SynthSource::ZzFx { params }) = event.synth else {
            panic!("expected a zzfx source, got {:?}", event.synth);
        };
        // ...while the keys land where they belong: in the zzfx params.
        assert_eq!(params.attack, 0.05);
        assert_eq!(params.decay, 0.1);
        assert_eq!(params.sustain_volume, 0.5);
        assert_eq!(params.release, 0.3);
        // sustain TIME is what the hap leaves after attack+decay.
        assert!((params.sustain - (0.5 - 0.05 - 0.1)).abs() < 1e-12);
    }

    /// zzfx resolves its own pitch: `freq ?? midiToFreq(note ?? 36)`, so the
    /// default is MIDI 36 (C2). `z_square` uses shape -1 through curve 0,
    /// which makes it square.
    #[test]
    fn zzfx_pitch_and_shape_follow_the_strudel_quirks() {
        let Some(rustel_audio::SynthSource::ZzFx { params }) =
            resolved(serde_json::json!({ "s": "z_sine" })).synth
        else {
            panic!("no source")
        };
        assert!(
            (params.frequency - 65.406_391_325_149_66).abs() < 1e-9,
            "no note means midi 36 (C2), got {} Hz",
            params.frequency
        );

        let Some(rustel_audio::SynthSource::ZzFx { params }) =
            resolved(serde_json::json!({ "s": "z_square", "note": "c3", "curve": 3.0 })).synth
        else {
            panic!("no source")
        };
        assert_eq!(
            params.shape, -1.0,
            "indexOf misses and -1 || 0 keeps the -1"
        );
        assert_eq!(
            params.shape_curve, 0.0,
            "square forces curve 0 over the control"
        );
    }
}

#[cfg(test)]
mod envelope_resolve_tests {
    use super::*;
    use serde_json::json;

    fn adsr(envelope: rustel_audio::Envelope) -> [f32; 4] {
        [
            envelope.attack_secs,
            envelope.decay_secs,
            envelope.sustain,
            envelope.release_secs,
        ]
    }

    fn resolved_adsr(value: &serde_json::Value) -> [f32; 4] {
        let event = resolve_voice(value, 1, 0.5, 0.0, 48_000, 0.5).expect("resolves");
        adsr(event.controls.envelope)
    }

    #[test]
    fn explicit_bus_adsr_keeps_the_shared_control_rules() {
        for (mut controls, expected) in [
            (
                json!({ "attack": 0.02, "decay": 0.3, "sustain": 0.4, "release": 0.5 }),
                [0.02, 0.3, 0.4, 0.5],
            ),
            (json!({ "attack": 0.2 }), [0.2, 0.001, 1.0, 0.01]),
            (json!({ "decay": 0.2 }), [0.001, 0.2, 0.001, 0.01]),
            (json!({ "sustain": 0.7 }), [0.001, 0.001, 0.7, 0.01]),
            (json!({ "release": 0.2 }), [0.001, 0.001, 1.0, 0.2]),
            (
                json!({ "attack": 0, "decay": 0, "sustain": 0, "release": 0 }),
                [0.001, 0.001, 0.0, 0.01],
            ),
        ] {
            controls["s"] = json!("bus");
            assert_eq!(resolved_adsr(&controls), expected, "controls: {controls}");
        }
    }

    #[test]
    fn a_banked_sample_named_bus_keeps_sample_envelope_defaults() {
        struct BankedBus;

        impl SampleLookup for BankedBus {
            fn resolve(&self, sound: &str, _index: f64, _midi: f64) -> SampleResolution {
                assert_eq!(sound, "fixture_bus");
                SampleResolution::Found {
                    id: rustel_audio::SampleId(7),
                    transpose: 0.0,
                    duration_secs: 2.0,
                    loop_secs: None,
                    envelope_peak: 1.0,
                    soundfont: false,
                }
            }
        }

        let event = resolve_voice_with_samples(
            &json!({ "s": "bus", "bank": "fixture" }),
            1,
            0.5,
            0.0,
            48_000,
            0.5,
            &BankedBus,
        )
        .expect("banked sample resolves");
        assert!(event.sample.is_some());
        assert_eq!(adsr(event.controls.envelope), [0.001, 0.001, 1.0, 0.01]);
    }

    #[test]
    fn time_stretch_keeps_whole_frame_for_loop_and_cycle_unit() {
        struct WholeStretcher {
            asked: std::cell::RefCell<Vec<((f64, f64), f64)>>,
        }

        impl SampleLookup for WholeStretcher {
            fn resolve(&self, _sound: &str, _index: f64, _midi: f64) -> SampleResolution {
                SampleResolution::Found {
                    id: rustel_audio::SampleId(1),
                    transpose: 0.0,
                    duration_secs: 4.0,
                    loop_secs: None,
                    envelope_peak: 1.0,
                    soundfont: false,
                }
            }

            fn time_stretch(
                &self,
                _sound: &str,
                _index: f64,
                _midi: f64,
                region: rustel_audio::time_stretch::Region,
                ratio: f64,
            ) -> SampleResolution {
                self.asked.borrow_mut().push((region, ratio));
                SampleResolution::Found {
                    id: rustel_audio::SampleId(2),
                    transpose: 0.0,
                    duration_secs: 4.0 * (region.1 - region.0) * ratio,
                    loop_secs: None,
                    envelope_peak: 1.0,
                    soundfont: false,
                }
            }
        }

        let host = WholeStretcher {
            asked: std::cell::RefCell::new(Vec::new()),
        };
        let looped = sample_controls(
            json!({
                "s": "pad",
                "begin": 0.25,
                "end": 0.75,
                "loop": 1,
                "loopBegin": 0.25,
                "loopEnd": 0.75,
                "timeStretch": 2.0
            })
            .as_object()
            .unwrap(),
            &host,
        )
        .expect("looped")
        .expect("sample");
        assert_eq!((looped.begin, looped.end), (0.25, 0.75));
        assert_eq!(looped.loop_secs, Some((2.0, 6.0)));

        let cycle = sample_controls(
            json!({
                "s": "pad",
                "begin": 0.25,
                "end": 0.75,
                "unit": "c",
                "timeStretch": 2.0
            })
            .as_object()
            .unwrap(),
            &host,
        )
        .expect("cycle")
        .expect("sample");
        assert_eq!((cycle.begin, cycle.end), (0.25, 0.75));
        assert_eq!(cycle.playback_rate, 8.0);
        assert_eq!(
            *host.asked.borrow(),
            vec![((0.0, 1.0), 2.0), ((0.0, 1.0), 2.0)]
        );
    }
}
