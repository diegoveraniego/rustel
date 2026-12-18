use super::*;

/// Shared audio and control bus matrix ticked per sample across active nodes.
#[derive(Clone, Debug)]
pub struct BusMatrix {
    pub audio: [[f64; 2]; MAX_AUDIO_BUSES],
    pub prev_audio: [[f64; 2]; MAX_AUDIO_BUSES],
    pub control: [f64; MAX_CONTROL_BUSES],
    control_epoch: u64,
    control_touched: [u64; MAX_CONTROL_BUSES],
}

impl Default for BusMatrix {
    fn default() -> Self {
        Self {
            audio: [[0.0; 2]; MAX_AUDIO_BUSES],
            prev_audio: [[0.0; 2]; MAX_AUDIO_BUSES],
            control: [0.0; MAX_CONTROL_BUSES],
            control_epoch: 1,
            control_touched: [0; MAX_CONTROL_BUSES],
        }
    }
}

impl BusMatrix {
    #[inline]
    pub fn begin_sample(&mut self) {
        self.prev_audio = self.audio;
        self.audio = [[0.0; 2]; MAX_AUDIO_BUSES];
    }

    #[inline]
    pub(super) fn begin_control_block(&mut self) {
        self.control_epoch = self.control_epoch.wrapping_add(1);
        if self.control_epoch == 0 {
            self.control_touched = [0; MAX_CONTROL_BUSES];
            self.control_epoch = 1;
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.audio = [[0.0; 2]; MAX_AUDIO_BUSES];
        self.prev_audio = [[0.0; 2]; MAX_AUDIO_BUSES];
        self.control = [0.0; MAX_CONTROL_BUSES];
        self.control_epoch = 1;
        self.control_touched = [0; MAX_CONTROL_BUSES];
    }

    #[inline]
    pub fn read_audio(&self, bus: usize, channel: usize) -> f64 {
        let b = bus % MAX_AUDIO_BUSES;
        let c = channel & 1;
        self.audio[b][c]
    }

    #[inline]
    pub fn read_audio_feedback(&self, bus: usize, channel: usize) -> f64 {
        let b = bus % MAX_AUDIO_BUSES;
        let c = channel & 1;
        self.prev_audio[b][c]
    }

    #[inline]
    pub fn write_audio(
        &mut self,
        bus: usize,
        channel: usize,
        sample: f64,
        mode: BusOutMode,
        xfade: f64,
    ) {
        let b = bus % MAX_AUDIO_BUSES;
        let c = channel & 1;
        let s = sanitize(sample);
        match mode {
            BusOutMode::Add => self.audio[b][c] += s,
            BusOutMode::Replace => self.audio[b][c] = s,
            BusOutMode::XFade => {
                let x = finite_or(xfade, 0.5).clamp(0.0, 1.0);
                self.audio[b][c] = sanitize(self.audio[b][c] * (1.0 - x) + s * x);
            }
        }
    }

    #[inline]
    pub fn read_control(&self, bus: usize) -> f64 {
        self.control[bus % MAX_CONTROL_BUSES]
    }

    #[inline]
    pub fn write_control(&mut self, bus: usize, value: f64, mode: BusOutMode, xfade: f64) {
        let b = bus % MAX_CONTROL_BUSES;
        let v = sanitize_value(value);
        match mode {
            BusOutMode::Add => {
                if self.control_touched[b] != self.control_epoch {
                    self.control[b] = v;
                    self.control_touched[b] = self.control_epoch;
                } else {
                    self.control[b] = sanitize_value(self.control[b] + v);
                }
            }
            BusOutMode::Replace => {
                self.control[b] = v;
                self.control_touched[b] = self.control_epoch;
            }
            BusOutMode::XFade => {
                let x = finite_or(xfade, 0.5).clamp(0.0, 1.0);
                self.control[b] = sanitize_value(self.control[b] * (1.0 - x) + v * x);
                self.control_touched[b] = self.control_epoch;
            }
        }
    }
}
