use super::*;

/// Preloaded audio or wavetable buffer (`Buffer.read` / `Buffer.alloc` / `LocalBuf`).
#[derive(Clone, Debug)]
pub struct ScBuffer {
    pub sample_rate: f64,
    pub channels: usize,
    /// Interleaved f32 samples (length = `frames * channels`).
    pub samples: Arc<[f32]>,
}

#[inline]
fn sanitize_sr(sample_rate: f64) -> f64 {
    if sample_rate.is_finite() {
        sample_rate.max(1.0)
    } else {
        48_000.0
    }
}

impl ScBuffer {
    pub fn empty(sample_rate: f64) -> Self {
        Self {
            sample_rate: sanitize_sr(sample_rate),
            channels: 1,
            samples: Arc::from([]),
        }
    }

    pub fn from_mono(sample_rate: f64, samples: Vec<f32>) -> Self {
        Self {
            sample_rate: sanitize_sr(sample_rate),
            channels: 1,
            samples: Arc::from(samples),
        }
    }

    pub fn from_interleaved(sample_rate: f64, channels: usize, samples: Vec<f32>) -> Self {
        Self {
            sample_rate: sanitize_sr(sample_rate),
            channels: channels.max(1),
            samples: Arc::from(samples),
        }
    }

    /// Copy sample storage into a uniquely owned `Arc<[f32]>` for writable buffers.
    pub(super) fn deep_clone(&self) -> Self {
        Self {
            sample_rate: sanitize_sr(self.sample_rate),
            channels: self.channels.max(1),
            samples: Arc::from(self.samples.to_vec()),
        }
    }

    /// Restore a uniquely owned buffer from its initial snapshot without allocating.
    pub(super) fn restore_from(&mut self, orig: &[f32]) {
        if let Some(slice) = Arc::get_mut(&mut self.samples)
            && slice.len() == orig.len()
        {
            slice.copy_from_slice(orig);
        }
    }

    #[inline]
    pub fn frames(&self) -> usize {
        self.samples.len().checked_div(self.channels).unwrap_or(0)
    }

    #[inline]
    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / sanitize_sr(self.sample_rate)
    }

    /// Linearly interpolated read at fractional frame `pos` for `channel`.
    #[inline]
    pub fn read_linear(&self, pos: f64, channel: usize, looped: bool) -> f64 {
        let frames = self.frames();
        if frames == 0 || !pos.is_finite() {
            return 0.0;
        }
        let ch = channel.min(self.channels - 1);
        let f = if looped {
            let wrapped = pos.rem_euclid(frames as f64);
            if wrapped.is_finite() && wrapped < frames as f64 {
                wrapped
            } else {
                0.0
            }
        } else if pos < 0.0 || pos >= frames as f64 {
            return 0.0;
        } else {
            pos
        };
        let i0 = (f.floor() as usize).min(frames - 1);
        let i1 = if looped {
            (i0 + 1) % frames
        } else {
            (i0 + 1).min(frames - 1)
        };
        let frac = f - i0 as f64;
        let s0 = f64::from(self.samples[i0 * self.channels + ch]);
        let s1 = f64::from(self.samples[i1 * self.channels + ch]);
        let out = s0 + (s1 - s0) * frac;
        if out.is_finite() { out } else { 0.0 }
    }

    /// Mix-write a sample into `frame` for `channel` (`prev * pre_level + sample * rec_level`).
    /// Strictly zero-allocation on the audio thread when `samples` is uniquely owned.
    #[inline]
    pub fn write_sample(
        &mut self,
        frame: usize,
        channel: usize,
        rec_level: f64,
        pre_level: f64,
        sample: f64,
    ) {
        let frames = self.frames();
        if frames == 0 {
            return;
        }
        let ch = channel.min(self.channels - 1);
        let idx = (frame % frames) * self.channels + ch;
        if let Some(slice) = Arc::get_mut(&mut self.samples)
            && let Some(slot) = slice.get_mut(idx)
        {
            let prev = f64::from(*slot);
            *slot = sanitize(prev * pre_level + sample * rec_level) as f32;
        }
    }
}
