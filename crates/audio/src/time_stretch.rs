//! `timeStretch` - a sample rendered longer or shorter, with its pitch kept.
//!
//! Distinct from [`crate::stretch`], which is a phase vocoder that shifts a
//! running voice's pitch and leaves its duration alone. This module changes a
//! decoded sample's duration and leaves its pitch alone, and it runs on the
//! producer side, over a whole buffer: a stretched sample is a new immutable
//! body installed in a bank slot like any other, and the voice that plays it
//! reads it at rate 1.
//!
//! Working a whole buffer at once is what keeps the render deterministic. The
//! result is a pure function of the decoded PCM and the ratio, so the same
//! sound and ratio render identically on every run, and no vocoder state has
//! to keep step with a voice's 128-frame render quantum.
//!
//! The stretcher is Signalsmith Stretch, a phase vocoder with a spectral
//! envelope estimate. Its output agrees with other stretchers on loudness and
//! pitch but not on phase - two vocoders cannot agree on a waveform - so a
//! comparison between engines belongs on envelopes and dominant frequency,
//! never on the samples themselves.

use std::ops::Range;

use crate::sample::{DecodedSample, sample_pcm_ceiling};

/// The shortest duration a stretch may ask for: a sixteenth of the source.
pub const MIN_RATIO: f32 = 0.0625;

/// The longest duration a stretch may ask for: sixteen times the source.
pub const MAX_RATIO: f32 = 16.0;

/// Nominal duration of the default analysis window in seconds.
#[deprecated(
    note = "The output has a one-frame minimum. Use stretched_region_frames for its length."
)]
pub const MIN_OUTPUT_SECS: f64 = 0.12;

/// How many steps of a ratio the derived-sample table keys on.
///
/// A ratio carries whatever fraction the score computed, and each distinct one
/// costs a bank slot and a whole render. Rounding to a ten-thousandth keeps
/// `1.25` and `1.2500001` the same sound while staying finer than any audible
/// difference: a ten-thousandth of nine seconds is 0.9 ms.
const RATIO_STEPS: f64 = 10_000.0;

/// How many steps of a region boundary the derived-sample table keys on.
///
/// A boundary carries whatever fraction the score computed - a frame count
/// divided by a frame count, most often - and two spellings of the same region
/// must not cost two bank slots. A millionth of a four-minute file is 0.24 ms.
const REGION_STEPS: f64 = 1_000_000.0;

/// The part of a sample a stretch renders, as fractions of the source: from
/// `0` up to, but not including, `1`.
///
/// A score names the region of the audio file it plays, and the stretcher
/// renders exactly that region, so a body derived from `[a, b]` of one file is
/// the same sound as a body derived from a file cut to `[a, b]`.
pub type Region = (f64, f64);

/// The whole of a sample.
pub const WHOLE: Region = (0.0, 1.0);

/// The ratio `ratio` settles on, or why it cannot be stretched.
///
/// The rounding and the range check live here so that a caller keying a cache
/// on the result and the renderer applying it agree on one ratio.
pub fn settled_ratio(ratio: f64) -> Result<f32, String> {
    if !ratio.is_finite() || ratio <= 0.0 {
        return Err(format!("timeStretch: {ratio} is not a positive ratio"));
    }
    let settled = (ratio * RATIO_STEPS).round() / RATIO_STEPS;
    if settled > f64::from(MAX_RATIO) {
        return Err(format!("timeStretch: {ratio} exceeds {MAX_RATIO}"));
    }
    Ok((settled as f32).max(MIN_RATIO))
}

/// The region `region` settles on, or why it names no part of a sample.
///
/// The rounding and the range check live here so that a caller keying a cache
/// on the result and the renderer cutting the source agree on one region.
pub fn settled_region(region: Region) -> Result<Region, String> {
    let (begin, end) = region;
    if !begin.is_finite() || !end.is_finite() {
        return Err(format!(
            "timeStretch: the region {begin} to {end} is not a position in a sample"
        ));
    }
    if !(0.0..=1.0).contains(&begin) || !(0.0..=1.0).contains(&end) {
        return Err(format!(
            "timeStretch: the region {begin} to {end} lies outside the sample, whose positions run from 0 to 1"
        ));
    }
    let settled = |bound: f64| (bound * REGION_STEPS).round() / REGION_STEPS;
    let (begin, end) = (settled(begin), settled(end));
    if end <= begin {
        return Err(format!("timeStretch: the region {begin} to {end} is empty"));
    }
    Ok((begin, end))
}

/// `source` at `ratio` times its duration, with its pitch unchanged.
///
/// `ratio` must be one [`settled_ratio`] returned. A ratio of exactly 1 shares
/// the source's PCM rather than rendering an identical copy, so an unhelpful
/// `timeStretch(1)` costs nothing anywhere.
pub fn stretched(source: &DecodedSample, ratio: f32) -> Result<DecodedSample, String> {
    stretched_region(source, WHOLE, ratio)
}

struct StretchPlan {
    region: Range<usize>,
    frames: usize,
}

fn stretch_plan(source: &DecodedSample, region: Region, ratio: f32) -> Result<StretchPlan, String> {
    let (begin, end) = settled_region(region)?;
    let frames = source.frames() as f64;
    let region = (begin * frames).round() as usize..(end * frames).round() as usize;
    if region.is_empty() {
        return Err(format!(
            "timeStretch: the region {begin} to {end} of {} frames holds no frames",
            source.frames()
        ));
    }
    if !ratio.is_finite() || ratio <= 0.0 || ratio > MAX_RATIO {
        return Err(format!("timeStretch: {ratio} is not a supported ratio"));
    }
    let frames = (region.len() as f64 * f64::from(ratio.max(MIN_RATIO)))
        .round()
        .max(1.0);
    if frames > f64::from(u32::MAX) {
        return Err(format!(
            "timeStretch: {frames} frames is not a playable length"
        ));
    }
    Ok(StretchPlan {
        region,
        frames: frames as usize,
    })
}

/// Output frames for [`stretched_region`], before it allocates PCM.
///
/// # Errors
///
/// Returns an error for an invalid or empty region, an unsupported ratio, or
/// an output length above the frame limit.
pub fn stretched_region_frames(
    source: &DecodedSample,
    region: Region,
    ratio: f32,
) -> Result<usize, String> {
    Ok(stretch_plan(source, region, ratio)?.frames)
}

/// Render the selected region at the given duration ratio. Round to the
/// nearest frame. A one-frame output keeps the strongest frame of the region.
pub fn stretched_region(
    source: &DecodedSample,
    region: Region,
    ratio: f32,
) -> Result<DecodedSample, String> {
    let StretchPlan { region, frames } = stretch_plan(source, region, ratio)?;
    let keep_pcm = ratio == 1.0 || (region.len() == 1 && frames == 1);
    if keep_pcm && region.len() == source.frames() {
        return Ok(source.clone()); // Share the unchanged PCM.
    }
    let channels = usize::from(source.channels());
    let input = &source.pcm()[region.start * channels..region.end * channels];
    let samples = frames.saturating_mul(channels);
    if samples.saturating_mul(size_of::<f32>()) > sample_pcm_ceiling() {
        return Err("timeStretch: the output exceeds the sample size limit".to_owned());
    }
    if keep_pcm {
        // A cut needs its own body so it can outlive a larger source.
        return DecodedSample::from_parts(source.sample_rate(), source.channels(), input.to_vec());
    }
    let mut output = vec![0.0; samples];
    if region.len() == 1 || frames == 1 {
        // A single frame has no pitch to stretch. Keep the transient in both channels.
        let peak = |frame: &[f32]| frame.iter().map(|s| s.abs()).fold(0.0, f32::max);
        let transient = input
            .chunks_exact(channels)
            .max_by(|a, b| peak(a).total_cmp(&peak(b)))
            .unwrap_or(&input[..channels]);
        output[..channels].copy_from_slice(transient);
    } else {
        let mut stretcher = signalsmith_stretch::Stretch::preset_default(
            u32::from(source.channels()),
            source.sample_rate(),
        );
        let playback_rate = region.len() as f64 / frames as f64;
        if region.len() < stretcher.output_seek_length(playback_rate) {
            let block = region.len().min(frames);
            stretcher.configure(u32::from(source.channels()), block, (block / 4).max(1));
        }
        stretcher.set_transpose_factor(1.0, None);
        if !stretcher.exact(input, &mut output) {
            return Err("timeStretch: the stretcher could not fill the output".to_owned());
        }
    }
    DecodedSample::from_parts(source.sample_rate(), source.channels(), output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine at `hz`, mono, `secs` long.
    fn sine(hz: f32, secs: f32) -> DecodedSample {
        let sample_rate = 44_100;
        let frames = (sample_rate as f32 * secs).round() as usize;
        let pcm = (0..frames)
            .map(|frame| {
                (std::f32::consts::TAU * hz * frame as f32 / sample_rate as f32).sin() * 0.5
            })
            .collect();
        DecodedSample::from_parts(sample_rate, 1, pcm).expect("a sine is a sample")
    }

    /// The dominant frequency of `pcm`, counted as rising zero crossings over
    /// the middle half, where the vocoder has settled and the ends are intact.
    fn dominant_hz(pcm: &[f32], sample_rate: u32) -> f32 {
        let middle = &pcm[pcm.len() / 4..pcm.len() * 3 / 4];
        let rising = middle
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0);
        rising.count() as f32 * sample_rate as f32 / middle.len() as f32
    }

    #[test]
    fn a_stretch_changes_the_length_and_keeps_the_pitch() {
        let source = sine(80.0, 1.0);
        for ratio in [0.5_f32, 0.6575546, 1.5, 2.0] {
            let stretched = stretched(&source, ratio).expect("a sine stretches");
            assert_eq!(stretched.sample_rate(), source.sample_rate());
            assert_eq!(stretched.channels(), source.channels());
            let expected = (source.frames() as f64 * f64::from(ratio)).round();
            assert_eq!(stretched.frames() as f64, expected);
            let measured = dominant_hz(stretched.pcm(), source.sample_rate());
            assert!(
                (measured - 80.0).abs() < 1.0,
                "ratio {ratio} rendered {measured} Hz instead of 80 Hz"
            );
        }
    }

    #[test]
    fn the_same_source_and_ratio_render_the_same_samples() {
        let source = sine(220.0, 0.5);
        let once = stretched(&source, 0.75).expect("a sine stretches");
        let again = stretched(&source, 0.75).expect("a sine stretches");
        assert_eq!(once.frames(), again.frames());
        assert_eq!(once.pcm(), again.pcm());
    }

    #[test]
    fn a_ratio_of_one_shares_the_source_body() {
        let source = sine(220.0, 0.25);
        let same = stretched(&source, 1.0).expect("a ratio of one is legal");
        assert_eq!(same.frames(), source.frames());
        assert_eq!(same.identity(), source.identity());
        assert_eq!(same.pcm_owners_for_test(), source.pcm_owners_for_test());
    }

    #[test]
    fn halving_a_short_tone_keeps_its_pitch() {
        let source = sine(1_000.0, 0.08);
        let shortened = stretched(&source, 0.5).expect("an 80 ms tone can be shortened");
        assert_eq!(shortened.frames(), 1_764);
        let measured = dominant_hz(shortened.pcm(), shortened.sample_rate());
        assert!((measured - 1_000.0).abs() < 60.0, "rendered {measured} Hz");
        assert!(rms(shortened.pcm()) > 0.1);
        let odd_rate = DecodedSample::from_parts(8_001, 1, vec![0.5; 2_003]).unwrap();
        assert_eq!(stretched(&odd_rate, 0.2).unwrap().frames(), 401);
    }

    /// A four-second motif: eight half-second tones whose levels step from
    /// -30 dB to -3 dB, so a region taken from the wrong place sounds as a
    /// level difference rather than as a phase difference.
    fn motif() -> DecodedSample {
        let sample_rate = 44_100;
        let mut pcm = Vec::with_capacity(4 * sample_rate as usize);
        for (index, hz) in [220.0_f32, 247.0, 262.0, 294.0, 330.0, 349.0, 392.0, 440.0]
            .into_iter()
            .enumerate()
        {
            let level = 0.03 + 0.67 * index as f32 / 7.0;
            let from = (sample_rate as f32 * 0.5 * index as f32).round() as usize;
            let to = (sample_rate as f32 * 0.5 * (index + 1) as f32).round() as usize;
            pcm.extend((from..to).map(|frame| {
                level * (std::f32::consts::TAU * hz * frame as f32 / sample_rate as f32).sin()
            }));
        }
        DecodedSample::from_parts(sample_rate, 1, pcm).expect("a motif is a sample")
    }

    /// The peak of each 10 ms block, which is what two renders of one sound
    /// agree on even when their waveforms do not.
    fn envelope(decoded: &DecodedSample) -> Vec<f32> {
        let block = decoded.sample_rate() as usize / 100;
        decoded
            .pcm()
            .chunks(block)
            .map(|block| {
                block
                    .iter()
                    .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
            })
            .collect()
    }

    fn rms(pcm: &[f32]) -> f64 {
        (pcm.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / pcm.len() as f64).sqrt()
    }

    /// How closely two envelopes move together, 1 being the same shape.
    fn correlation(a: &[f32], b: &[f32]) -> f64 {
        let mean = |values: &[f32]| {
            values.iter().map(|v| f64::from(*v)).sum::<f64>() / values.len() as f64
        };
        let (mean_a, mean_b) = (mean(a), mean(b));
        let mut covariance = 0.0;
        let mut variance = [0.0; 2];
        for (a, b) in a.iter().zip(b) {
            let (a, b) = (f64::from(*a) - mean_a, f64::from(*b) - mean_b);
            covariance += a * b;
            variance[0] += a * a;
            variance[1] += b * b;
        }
        covariance / (variance[0] * variance[1]).sqrt()
    }

    #[test]
    fn a_region_renders_the_body_the_same_cut_of_the_file_would() {
        let source = motif();
        // A region that starts and ends inside two different tones, so a
        // boundary taken on the wrong frame changes the level of the edge.
        let region = (0.1875, 0.8125);
        let (from, to) = (33_075, 143_325);
        let cut = DecodedSample::from_parts(
            source.sample_rate(),
            source.channels(),
            source.pcm()[from..to].to_vec(),
        )
        .expect("the region is a sample");
        for ratio in [0.6575546_f32, 1.5] {
            let expected = stretched(&cut, ratio).expect("the cut stretches");
            let rendered = stretched_region(&source, region, ratio).expect("the region stretches");
            assert_eq!(
                rendered.frames(),
                expected.frames(),
                "ratio {ratio} rendered {} frames",
                rendered.frames()
            );
            // The same samples a cut file decodes to, through the same pure
            // render, so the two are the same body rather than a similar one.
            assert_eq!(rendered.pcm(), expected.pcm(), "ratio {ratio}");
            let (mine, theirs) = (envelope(&rendered), envelope(&expected));
            assert_eq!(mine.len(), theirs.len());
            let correlation = correlation(&mine, &theirs);
            assert!(correlation >= 0.99, "ratio {ratio}: {correlation}");
            let level = 20.0 * (rms(rendered.pcm()) / rms(expected.pcm())).log10();
            assert!(level.abs() <= 0.1, "ratio {ratio}: {level} dB");
        }
    }

    #[test]
    fn the_whole_sample_is_the_same_body_as_a_whole_region() {
        let source = motif();
        let whole = stretched(&source, 0.75).expect("a whole sample stretches");
        let region = stretched_region(&source, WHOLE, 0.75).expect("its whole region stretches");
        assert_eq!(region.frames(), whole.frames());
        assert_eq!(region.pcm(), whole.pcm());
    }

    #[test]
    fn the_same_region_and_ratio_render_the_same_samples() {
        let source = motif();
        let once = stretched_region(&source, (0.25, 0.5), 0.5).expect("a region stretches");
        let again = stretched_region(&source, (0.25, 0.5), 0.5).expect("a region stretches");
        assert_eq!(once.frames(), again.frames());
        assert_eq!(once.pcm(), again.pcm());
    }

    #[test]
    fn a_short_region_can_shrink_and_expand() {
        let source = motif();
        let region = (0.5, 0.5025);
        for (ratio, frames) in [(0.5, 221), (2.0, 882)] {
            let rendered = stretched_region(&source, region, ratio).unwrap();
            assert_eq!(rendered.frames(), frames);
            assert_eq!(
                stretched_region_frames(&source, region, ratio).unwrap(),
                frames
            );
            assert!(rms(rendered.pcm()) > 0.01);
        }
        let click = DecodedSample::from_parts(48_000, 2, vec![0.25, -0.75]).unwrap();
        assert_eq!(stretched(&click, 0.2).unwrap().identity(), click.identity());
        assert_eq!(
            stretched(&click, 2.0).unwrap().pcm(),
            &[0.25, -0.75, 0.0, 0.0]
        );
        let hit =
            DecodedSample::from_parts(48_000, 2, vec![0.0, 0.0, -0.25, 0.75, 0.5, 0.0]).unwrap();
        assert_eq!(stretched(&hit, MIN_RATIO).unwrap().pcm(), &[-0.25, 0.75]);
    }

    #[test]
    fn a_region_outside_the_sample_is_refused() {
        let source = motif();
        for refused in [
            (-0.1, 0.5),
            (0.5, 1.5),
            (0.5, 0.5),
            (0.6, 0.5),
            (f64::NAN, 0.5),
            (0.0, f64::INFINITY),
        ] {
            let rendered = stretched_region(&source, refused, 0.5);
            assert!(
                rendered
                    .as_ref()
                    .is_err_and(|error| error.contains("timeStretch")),
                "{refused:?}: {rendered:?}"
            );
            assert!(settled_region(refused).is_err(), "{refused:?} settled");
        }
    }

    #[test]
    fn a_region_settles_on_a_step() {
        assert_eq!(
            settled_region((0.25, 0.75)).expect("in range"),
            (0.25, 0.75)
        );
        let (begin, end) = settled_region((0.250_000_000_1, 0.75)).expect("in range");
        assert_eq!((begin, end), (0.25, 0.75));
        // A region whose bounds settle together is empty, not a tiny sound.
        assert!(settled_region((0.5, 0.500_000_000_1)).is_err());
    }

    #[test]
    fn a_ratio_settles_on_a_step_and_stays_in_range() {
        assert_eq!(settled_ratio(1.25).expect("in range"), 1.25);
        assert_eq!(settled_ratio(1.250_000_1).expect("in range"), 1.25);
        assert_eq!(settled_ratio(0.0625).expect("the shortest"), MIN_RATIO);
        assert_eq!(settled_ratio(16.0).expect("the longest"), MAX_RATIO);
        for small in [0.0624, f64::MIN_POSITIVE] {
            assert_eq!(settled_ratio(small).expect("positive ratio"), MIN_RATIO);
        }
        for refused in [0.0, -1.0, 16.001, f64::NAN, f64::INFINITY] {
            assert!(settled_ratio(refused).is_err(), "{refused} was accepted");
        }
    }
}
