use super::*;

#[derive(Clone, Copy)]
pub(super) enum BiquadMode {
    Lowpass,
    Highpass,
    Bandpass,
    Notch,
    PeakEq,
    LowShelf,
    HighShelf,
    AllPass,
}

#[inline]
pub(super) fn biquad_update_coeffs(
    st: &mut NodeState,
    freq: f64,
    q: f64,
    gain_db: f64,
    sr: f64,
    mode: BiquadMode,
) {
    let freq = finite_or(freq, 1_000.0);
    let q = finite_or(q, FRAC_1_SQRT_2);
    let gain_db = finite_or(gain_db, 0.0).clamp(-60.0, 60.0);
    let sr = finite_or(sr, 48_000.0).max(1.0);
    if freq == st.bq_freq && q == st.bq_q && gain_db == st.bq_db && sr == st.bq_sr {
        return;
    }
    let w0 = TAU * (freq / sr).clamp(0.0001, 0.49);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * q.max(0.05));

    let (b0, b1, b2, a0, a1, a2) = match mode {
        BiquadMode::Lowpass => (
            (1.0 - cos_w0) * 0.5,
            1.0 - cos_w0,
            (1.0 - cos_w0) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        BiquadMode::Highpass => (
            (1.0 + cos_w0) * 0.5,
            -(1.0 + cos_w0),
            (1.0 + cos_w0) * 0.5,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        BiquadMode::Bandpass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha),
        BiquadMode::Notch => (
            1.0,
            -2.0 * cos_w0,
            1.0,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        BiquadMode::PeakEq => {
            let a = 10.0_f64.powf(gain_db / 40.0);
            (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            )
        }
        BiquadMode::LowShelf => {
            let a = 10.0_f64.powf(gain_db / 40.0);
            let beta = (2.0 * a.sqrt())
                * (sin_w0 * 0.5)
                * ((a + 1.0 / a) * (1.0 / q.max(0.1) - 1.0) + 2.0)
                    .max(1e-4)
                    .sqrt();
            (
                a * ((a + 1.0) - (a - 1.0) * cos_w0 + beta),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                a * ((a + 1.0) - (a - 1.0) * cos_w0 - beta),
                (a + 1.0) + (a - 1.0) * cos_w0 + beta,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                (a + 1.0) + (a - 1.0) * cos_w0 - beta,
            )
        }
        BiquadMode::HighShelf => {
            let a = 10.0_f64.powf(gain_db / 40.0);
            let beta = (2.0 * a.sqrt())
                * (sin_w0 * 0.5)
                * ((a + 1.0 / a) * (1.0 / q.max(0.1) - 1.0) + 2.0)
                    .max(1e-4)
                    .sqrt();
            (
                a * ((a + 1.0) + (a - 1.0) * cos_w0 + beta),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                a * ((a + 1.0) + (a - 1.0) * cos_w0 - beta),
                (a + 1.0) - (a - 1.0) * cos_w0 + beta,
                2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                (a + 1.0) - (a - 1.0) * cos_w0 - beta,
            )
        }
        BiquadMode::AllPass => (
            1.0 - alpha,
            -2.0 * cos_w0,
            1.0 + alpha,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
    };

    let inv_a0 = 1.0 / a0;
    st.bq_freq = freq;
    st.bq_q = q;
    st.bq_db = gain_db;
    st.bq_sr = sr;
    st.bq_b0 = b0 * inv_a0;
    st.bq_b1 = b1 * inv_a0;
    st.bq_b2 = b2 * inv_a0;
    st.bq_a1 = a1 * inv_a0;
    st.bq_a2 = a2 * inv_a0;
}

#[inline]
pub(super) fn biquad_tick(
    st: &mut NodeState,
    x: f64,
    freq: f64,
    q: f64,
    gain_db: f64,
    sr: f64,
    mode: BiquadMode,
) -> f64 {
    let x = finite_or(x, 0.0);
    biquad_update_coeffs(st, freq, q, gain_db, sr, mode);
    let y =
        st.bq_b0 * x + st.bq_b1 * st.x1 + st.bq_b2 * st.x2 - st.bq_a1 * st.z1 - st.bq_a2 * st.z2;
    st.x2 = st.x1;
    st.x1 = x;
    st.z2 = st.z1;
    st.z1 = sanitize(y);
    st.z1
}
