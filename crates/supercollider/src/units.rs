//! The language's unit conversions: `midicps`, `ampdb` and the rest.
//!
//! They run on `libm`, which gives the same bits on every platform. The
//! system's `powf` and `log2` round the last bit differently on Windows,
//! and an event's values are compared bit for bit across hosts.

pub fn midi_cps(midi: f64) -> f64 {
    440.0 * libm::pow(2.0, (midi - 69.0) / 12.0)
}

pub fn cps_midi(hz: f64) -> f64 {
    if hz.is_nan() {
        return f64::NAN;
    }
    69.0 + 12.0 * libm::log2(hz.max(1e-6) / 440.0)
}

pub fn midi_ratio(semitones: f64) -> f64 {
    libm::pow(2.0, semitones / 12.0)
}

pub fn ratio_midi(ratio: f64) -> f64 {
    if ratio.is_nan() {
        return f64::NAN;
    }
    12.0 * libm::log2(ratio.max(1e-6))
}

pub fn db_amp(db: f64) -> f64 {
    libm::pow(10.0, db / 20.0)
}

pub fn amp_db(amp: f64) -> f64 {
    if amp.is_nan() {
        return f64::NAN;
    }
    20.0 * libm::log10(amp.max(1e-6))
}

pub fn cps_oct(hz: f64) -> f64 {
    if hz.is_nan() {
        return f64::NAN;
    }
    4.75 + libm::log2(hz.max(1e-6) / 440.0)
}

pub fn oct_cps(octave: f64) -> f64 {
    440.0 * libm::pow(2.0, octave - 4.75)
}
