//! SuperCollider `Scale` and `Tuning` definitions and degree-to-pitch conversion.

/// Look up standard SuperCollider `Scale` semitone intervals by name.
pub fn scale_intervals(name: &str) -> &'static [f64] {
    match name.to_ascii_lowercase().as_str() {
        "major" | "ionian" => &[0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0],
        "minor" | "aeolian" | "naturalminor" | "melodicminordesc" => {
            &[0.0, 2.0, 3.0, 5.0, 7.0, 8.0, 10.0]
        }
        "dorian" => &[0.0, 2.0, 3.0, 5.0, 7.0, 9.0, 10.0],
        "phrygian" => &[0.0, 1.0, 3.0, 5.0, 7.0, 8.0, 10.0],
        "lydian" => &[0.0, 2.0, 4.0, 6.0, 7.0, 9.0, 11.0],
        "mixolydian" => &[0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 10.0],
        "locrian" => &[0.0, 1.0, 3.0, 5.0, 6.0, 8.0, 10.0],
        "harmonicminor" => &[0.0, 2.0, 3.0, 5.0, 7.0, 8.0, 11.0],
        "melodicminor" => &[0.0, 2.0, 3.0, 5.0, 7.0, 9.0, 11.0],
        "hungarianminor" => &[0.0, 2.0, 3.0, 6.0, 7.0, 8.0, 11.0],
        "romanianminor" => &[0.0, 2.0, 3.0, 6.0, 7.0, 9.0, 10.0],
        "spanish" | "phrygiandominant" => &[0.0, 1.0, 4.0, 5.0, 7.0, 8.0, 10.0],
        "lydiandominant" => &[0.0, 2.0, 4.0, 6.0, 7.0, 9.0, 10.0],
        "lydianminor" => &[0.0, 2.0, 4.0, 6.0, 7.0, 8.0, 10.0],
        "superlocrian" | "altered" => &[0.0, 1.0, 3.0, 4.0, 6.0, 8.0, 10.0],
        "neapolitanminor" => &[0.0, 1.0, 3.0, 5.0, 7.0, 8.0, 11.0],
        "neapolitanmajor" => &[0.0, 1.0, 3.0, 5.0, 7.0, 9.0, 11.0],
        "locrianmajor" => &[0.0, 2.0, 4.0, 5.0, 6.0, 8.0, 10.0],
        "bartok" | "hindu" => &[0.0, 2.0, 4.0, 5.0, 7.0, 8.0, 10.0],
        "todi" => &[0.0, 1.0, 3.0, 6.0, 7.0, 8.0, 11.0],
        "purvi" => &[0.0, 1.0, 4.0, 6.0, 7.0, 8.0, 11.0],
        "marva" => &[0.0, 1.0, 4.0, 6.0, 7.0, 9.0, 11.0],
        "bhairav" => &[0.0, 1.0, 4.0, 5.0, 7.0, 8.0, 11.0],
        "ahirbhairav" => &[0.0, 1.0, 4.0, 5.0, 7.0, 9.0, 10.0],
        "enigmatic" => &[0.0, 1.0, 4.0, 6.0, 8.0, 10.0, 11.0],
        "leadingwhole" => &[0.0, 2.0, 4.0, 6.0, 8.0, 10.0, 11.0],
        "minorpentatonic" | "yu" => &[0.0, 3.0, 5.0, 7.0, 10.0],
        "majorpentatonic" | "pentatonic" | "gong" => &[0.0, 2.0, 4.0, 7.0, 9.0],
        "jiao" => &[0.0, 3.0, 5.0, 8.0, 10.0],
        "blues" => &[0.0, 3.0, 5.0, 6.0, 7.0, 10.0],
        "whole" | "wholetone" => &[0.0, 2.0, 4.0, 6.0, 8.0, 10.0],
        "diminished" => &[0.0, 1.0, 3.0, 4.0, 6.0, 7.0, 9.0, 10.0],
        "diminished2" => &[0.0, 2.0, 3.0, 5.0, 6.0, 8.0, 9.0, 11.0],
        "augmented" => &[0.0, 3.0, 4.0, 7.0, 8.0, 11.0],
        "augmented2" => &[0.0, 1.0, 4.0, 5.0, 8.0, 9.0],
        "hexmajor7" => &[0.0, 2.0, 4.0, 7.0, 9.0, 11.0],
        "hexdorian" => &[0.0, 2.0, 3.0, 5.0, 7.0, 10.0],
        "hexphrygian" => &[0.0, 1.0, 3.0, 5.0, 8.0, 10.0],
        "hexsus" => &[0.0, 2.0, 5.0, 7.0, 9.0, 10.0],
        "hexmajor6" => &[0.0, 2.0, 4.0, 5.0, 7.0, 9.0],
        "hexaeolian" => &[0.0, 3.0, 5.0, 7.0, 8.0, 10.0],
        "chromatic" => &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0],
        "hirajoshi" => &[0.0, 2.0, 3.0, 7.0, 8.0],
        "kumoi" => &[0.0, 2.0, 3.0, 7.0, 9.0],
        "iwato" => &[0.0, 1.0, 5.0, 6.0, 10.0],
        "ritusen" | "zhi" => &[0.0, 2.0, 5.0, 7.0, 9.0],
        "pelog" => &[0.0, 1.0, 3.0, 7.0, 8.0],
        "egyptian" | "shang" => &[0.0, 2.0, 5.0, 7.0, 10.0],
        "chinese" => &[0.0, 4.0, 6.0, 7.0, 11.0],
        "indian" => &[0.0, 4.0, 5.0, 7.0, 10.0],
        "prometheus" => &[0.0, 2.0, 4.0, 6.0, 11.0],
        "scriabin" => &[0.0, 1.0, 4.0, 7.0, 9.0],
        "partch_o1" => &[0.0, 8.0, 14.0, 20.0, 25.0, 34.0],
        "partch_u1" => &[0.0, 9.0, 18.0, 23.0, 29.0, 35.0],
        _ => &[0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0],
    }
}

/// Representation of a SuperCollider `Scale` object (`Scale.minor`, `Scale.dorian`, etc.).
#[derive(Clone, Debug, PartialEq)]
pub struct ScScale {
    pub name: String,
    pub degrees: Vec<f64>,
    pub pitches_per_octave: f64,
    pub tuning: ScTuning,
}

impl ScScale {
    pub fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        let intervals = scale_intervals(&lower);
        let is_partch = matches!(lower.as_str(), "partch_o1" | "partch_u1");
        let ppo = if is_partch { 43.0 } else { 12.0 };
        let tuning = if is_partch {
            ScTuning::from_name("partch")
        } else {
            ScTuning::et12()
        };
        Self {
            name: name.to_owned(),
            degrees: intervals.to_vec(),
            pitches_per_octave: ppo,
            tuning,
        }
    }

    pub fn new(degrees: Vec<f64>, pitches_per_octave: f64, tuning: Option<ScTuning>) -> Self {
        let ppo = if pitches_per_octave.is_finite() && pitches_per_octave >= 1.0 {
            pitches_per_octave.clamp(1.0, 120.0)
        } else {
            12.0
        };
        let resolved_tuning = tuning.unwrap_or_else(|| ScTuning::et(ppo.round() as usize));
        let clean_degrees = if degrees.is_empty() {
            vec![0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0]
        } else {
            degrees
        };
        Self {
            name: "custom".to_owned(),
            degrees: clean_degrees,
            pitches_per_octave: ppo,
            tuning: resolved_tuning,
        }
    }

    /// Convert a scale degree to semitone offset using the scale's tuning.
    pub fn degree_to_semitone(&self, degree: f64) -> f64 {
        if self.degrees.is_empty() || !degree.is_finite() {
            return 0.0;
        }
        let len = self.degrees.len() as i64;
        // SuperCollider scale-degree accidental convention (`2b` = 1.9 -> degree 2 - 1 semitone,
        // `4s` = 4.1 -> degree 4 + 1 semitone): `accidental = (degree - degree.round()) * 10`.
        // Clamp inside the exact f64-to-i64 integer range to prevent saturating cast skew.
        let clamped = degree.clamp(-1e15, 1e15);
        let rounded = clamped.round() as i64;
        let accidental = (clamped - rounded as f64) * 10.0;
        let octave = rounded.div_euclid(len);
        let idx = rounded.rem_euclid(len) as usize;
        let base_step = self.degrees[idx];
        if !base_step.is_finite() {
            return 0.0;
        }
        let step = base_step + accidental;
        octave as f64 * self.tuning.octave_semitones() + self.tuning.step_to_semitone(step)
    }

    /// Convert a scale degree to frequency ratio relative to tonic.
    pub fn degree_to_ratio(&self, degree: f64) -> f64 {
        let semi = self.degree_to_semitone(degree);
        libm::pow(2.0, semi / 12.0)
    }
}

/// SuperCollider `Tuning` table (`Tuning.et12`, `Tuning.just`, `Tuning.pythagorean`, etc.).
#[derive(Clone, Debug, PartialEq)]
pub struct ScTuning {
    pub name: String,
    pub semitones: Vec<f64>,
    pub octave_ratio: f64,
}

impl ScTuning {
    pub fn et12() -> Self {
        Self::et(12)
    }

    pub fn et(n: usize) -> Self {
        let steps = n.clamp(1, 120);
        Self {
            name: format!("et{steps}"),
            semitones: (0..steps).map(|i| i as f64 * 12.0 / steps as f64).collect(),
            octave_ratio: 2.0,
        }
    }

    pub fn new(semitones: Vec<f64>, octave_ratio: f64, name: String) -> Self {
        let clean = if semitones.is_empty() {
            (0..12).map(|i| i as f64).collect()
        } else {
            semitones
        };
        let oct = if octave_ratio.is_finite() && octave_ratio > 1.01 {
            octave_ratio
        } else {
            2.0
        };
        Self {
            name,
            semitones: clean,
            octave_ratio: oct,
        }
    }

    pub fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("et")
            && let Ok(n) = rest.parse::<usize>()
            && (2..=120).contains(&n)
        {
            return Self::et(n);
        }
        match lower.as_str() {
            "just" => Self {
                name: "just".to_owned(),
                semitones: vec![
                    0.0, 1.1173, 2.0391, 3.1564, 3.8631, 4.9804, 5.9022, 7.0196, 8.1369, 8.8436,
                    9.9609, 10.8827,
                ],
                octave_ratio: 2.0,
            },
            "pythagorean" => Self {
                name: "pythagorean".to_owned(),
                semitones: vec![
                    0.0, 0.9022, 2.0391, 2.9413, 4.0782, 4.9804, 6.1173, 7.0196, 7.9218, 9.0587,
                    9.9609, 11.0978,
                ],
                octave_ratio: 2.0,
            },
            "mean4" | "meantone" => Self {
                name: "mean4".to_owned(),
                semitones: vec![
                    0.0, 0.7605, 1.9316, 3.1026, 3.8631, 5.0342, 5.7947, 6.9658, 7.7263, 8.8974,
                    10.0684, 10.8289,
                ],
                octave_ratio: 2.0,
            },
            "mean5" => Self {
                name: "mean5".to_owned(),
                semitones: vec![
                    0.0, 0.804, 1.944, 3.084, 3.888, 5.028, 5.832, 6.972, 7.776, 8.916, 10.056,
                    10.86,
                ],
                octave_ratio: 2.0,
            },
            "mean6" => Self {
                name: "mean6".to_owned(),
                semitones: vec![
                    0.0, 0.86, 1.96, 3.06, 3.92, 5.02, 5.88, 6.98, 7.84, 8.94, 10.04, 10.9,
                ],
                octave_ratio: 2.0,
            },
            "kirnberger" => Self {
                name: "kirnberger".to_owned(),
                semitones: vec![
                    0.0, 0.9022, 1.9316, 2.9413, 3.8631, 4.9804, 5.9022, 6.9658, 7.9218, 8.8974,
                    9.9609, 10.8827,
                ],
                octave_ratio: 2.0,
            },
            "werckmeister" => Self {
                name: "werckmeister".to_owned(),
                semitones: vec![
                    0.0, 0.9022, 1.9218, 2.9413, 3.9022, 4.9804, 5.8827, 6.9609, 7.9218, 8.8827,
                    9.9609, 10.9218,
                ],
                octave_ratio: 2.0,
            },
            "vallotti" => Self {
                name: "vallotti".to_owned(),
                semitones: vec![
                    0.0, 0.9414, 1.9609, 2.9804, 3.9218, 5.0195, 5.9218, 6.9805, 7.9609, 8.9414,
                    10.0, 10.9023,
                ],
                octave_ratio: 2.0,
            },
            "young" => Self {
                name: "young".to_owned(),
                semitones: vec![
                    0.0, 0.9, 1.96, 2.94, 3.92, 4.98, 5.88, 6.98, 7.92, 8.94, 9.96, 10.9,
                ],
                octave_ratio: 2.0,
            },
            "sept1" => Self {
                name: "sept1".to_owned(),
                semitones: vec![
                    0.0, 1.1173, 2.0391, 3.1564, 3.8631, 4.9804, 5.8251, 7.0196, 8.1369, 8.8436,
                    10.176, 10.8827,
                ],
                octave_ratio: 2.0,
            },
            "sept2" => Self {
                name: "sept2".to_owned(),
                semitones: vec![
                    0.0, 1.1173, 2.0391, 3.1564, 3.8631, 4.9804, 5.8251, 7.0196, 8.1369, 8.8436,
                    9.6883, 10.8827,
                ],
                octave_ratio: 2.0,
            },
            "partch" => Self {
                name: "partch".to_owned(),
                semitones: vec![
                    0.0, 0.2151, 0.5327, 0.8447, 1.1173, 1.5064, 1.65, 1.824, 2.0391, 2.3117,
                    2.6687, 2.9413, 3.1564, 3.4741, 3.8631, 4.1751, 4.3508, 4.7078, 4.9804, 5.1955,
                    5.5132, 5.8251, 6.1749, 6.4868, 6.8045, 7.0196, 7.2922, 7.6492, 7.8249, 8.1369,
                    8.5259, 8.8436, 9.0587, 9.3313, 9.6883, 9.9609, 10.176, 10.35, 10.4936,
                    10.8827, 11.1553, 11.4673, 11.7849,
                ],
                octave_ratio: 2.0,
            },
            "sruti" => Self {
                name: "sruti".to_owned(),
                semitones: vec![
                    0.0, 0.9022, 1.1173, 1.824, 2.0391, 2.9413, 3.1564, 3.8631, 4.0782, 4.9804,
                    5.1955, 5.9022, 6.1173, 7.0196, 7.9218, 8.1369, 8.8436, 9.0587, 9.9609, 10.176,
                    10.8827, 11.0978,
                ],
                octave_ratio: 2.0,
            },
            "harmonic" => Self {
                name: "harmonic".to_owned(),
                semitones: (1..=24).map(|h| 12.0 * libm::log2(h as f64)).collect(),
                // Match the 24-harmonic span so step 23..24 interpolates monotonically toward 25:1.
                octave_ratio: 25.0,
            },
            "wcalpha" | "carlosalpha" => Self {
                name: "wcAlpha".to_owned(),
                semitones: (0..15).map(|i| i as f64 * 0.78).collect(),
                octave_ratio: 1.965_641,
            },
            "wcbeta" | "carlosbeta" => Self {
                name: "wcBeta".to_owned(),
                semitones: (0..19).map(|i| i as f64 * 0.638).collect(),
                octave_ratio: 2.014_144,
            },
            "wcgamma" | "carlosgamma" => Self {
                name: "wcGamma".to_owned(),
                semitones: (0..34).map(|i| i as f64 * 0.351).collect(),
                octave_ratio: 1.992_39,
            },
            _ => Self::et12(),
        }
    }

    pub fn octave_semitones(&self) -> f64 {
        if self.octave_ratio.is_finite() {
            12.0 * libm::log2(self.octave_ratio.max(1.01))
        } else {
            12.0
        }
    }

    pub fn step_to_semitone(&self, step: f64) -> f64 {
        if !step.is_finite() {
            return 0.0;
        }
        if self.semitones.is_empty() {
            return step;
        }
        let len = self.semitones.len();
        let len_i64 = len as i64;
        let clamped = step.clamp(-1e15, 1e15);
        let floor_s = clamped.floor() as i64;
        let octave = floor_s.div_euclid(len_i64);
        let idx = floor_s.rem_euclid(len_i64) as usize;
        let frac = clamped - floor_s as f64;
        let a = self.semitones[idx];
        let b = if idx + 1 < len {
            self.semitones[idx + 1]
        } else {
            self.octave_semitones()
        };
        if !a.is_finite() || !b.is_finite() {
            return 0.0;
        }
        octave as f64 * self.octave_semitones() + a + frac * (b - a)
    }
}
