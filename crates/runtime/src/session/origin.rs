//! Whose text an install runs, and what that lets it reach on this machine.

use std::collections::VecDeque;

use super::DEFAULT_CPS;

/// Whose text an install runs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScoreOrigin {
    /// The performer's own text. Every permission they gave applies, and a
    /// score that names no tempo plays at the tempo already running.
    #[default]
    Own,
    /// Text from a shared session, which anyone in the session can write.
    /// It makes sound on this machine and nothing else: no orchestra,
    /// SuperCollider code, plugin, script import, device or network output,
    /// visuals window or theme. Its tempo stays on this machine, and a
    /// score that names none plays at [`DEFAULT_CPS`], so it plays alike on
    /// every machine in the session.
    Shared,
}

impl ScoreOrigin {
    /// The tempo of a score that names none, or `None` for the tempo already
    /// running.
    pub(super) fn unset_cps(self) -> Option<f64> {
        match self {
            Self::Own => None,
            Self::Shared => Some(DEFAULT_CPS),
        }
    }

    /// Whether this text may reach past the sound of this machine: an
    /// orchestra, a plugin, a device or the network.
    pub(super) fn reaches_host(self) -> bool {
        self == Self::Own
    }
}

/// How many installs [`Origins`] remembers. Each install replaces the score
/// before it, so a generation older than all of them plays no more.
const REMEMBERED_INSTALLS: usize = 8;

/// The origin of each recent install, by the first generation it made. A
/// requery of the score in play makes a new generation of the same install,
/// so a generation belongs to the newest install at or before it.
#[derive(Clone, Debug, Default)]
pub(super) struct Origins(VecDeque<(u64, ScoreOrigin)>);

impl Origins {
    pub(super) fn record(&mut self, generation: u64, origin: ScoreOrigin) {
        if self.0.len() == REMEMBERED_INSTALLS {
            self.0.pop_front();
        }
        self.0.push_back((generation, origin));
    }

    /// The origin of `generation`. A generation older than every install
    /// remembered counts as shared: it plays no more, so the rule that
    /// keeps it off the host costs nothing.
    pub(super) fn of(&self, generation: u64) -> ScoreOrigin {
        self.0
            .iter()
            .rev()
            .find(|(first, _)| *first <= generation)
            .map_or(ScoreOrigin::Shared, |(_, origin)| *origin)
    }
}

impl super::Session {
    /// The permissions of the score evaluated for the current generation.
    pub fn score_origin(&self) -> ScoreOrigin {
        self.origins.of(self.generation())
    }

    /// Whether the score in play may reach past the sound of this machine.
    #[cfg(feature = "vst")]
    pub(super) fn score_in_play_reaches_host(&self) -> bool {
        self.score_origin().reaches_host()
    }

    /// Whether the score that made `onset` may reach past the sound of this
    /// machine.
    pub(super) fn onset_reaches_host(&self, onset: &crate::hap_json::OnsetEventJson) -> bool {
        self.origins.of(onset.generation).reaches_host()
    }

    /// Whether `onset` is a note of a shared session's score that asks for a
    /// plugin or an orchestra, which such a score may not reach.
    pub(super) fn reaches_too_far(&self, onset: &crate::hap_json::OnsetEventJson) -> bool {
        !self.onset_reaches_host(onset) && crate::render::plays_outside_the_voice(onset)
    }

    /// Whether `self.js` currently holds a disposable shared-session runtime.
    pub(super) fn is_shared_js_active(&self) -> bool {
        self.parked_own_js.is_some()
    }

    /// The performer's own JavaScript runtime, even while a shared score plays.
    pub(super) fn own_js(&self) -> &super::JsRuntime {
        self.parked_own_js.as_ref().unwrap_or(&self.js)
    }

    /// The sample access policy effective for `origin`.
    pub fn score_sample_access_for(&self, origin: ScoreOrigin) -> crate::ScoreSampleAccess {
        if origin.reaches_host() {
            self.config.score_sample_access.clone()
        } else {
            self.config.score_sample_access.for_shared()
        }
    }

    /// Build a fresh, deferred JavaScript runtime for a shared-session score:
    /// no prebakes, no host imports, no host MIDI input bus, no WebSocket bus,
    /// no `loadSoundfont` loader, and narrowed `getDuration` sample access.
    fn build_shared_js_runtime(&self) -> super::JsRuntime {
        let own = self.own_js();
        let js = super::JsRuntime::deferred(self.config.pointer.clone());
        if self.config.held_keys.is_some() {
            js.set_held_keys(self.config.held_keys.clone());
        }
        js.set_native_tier(own.native_tier());
        js.set_lane_tagging(own.lane_tagging());
        let _ = js.set_memory_limit(own.memory_limit());
        js.set_shared_score(true);
        Self::install_sample_duration_lookup(
            &js,
            self.samples.clone(),
            self.config.score_sample_access.for_shared(),
        );
        js
    }

    /// Run `f` against the performer's own runtime (used for prebakes/setup
    /// while a shared-session score is active), restoring the active runtime on
    /// return.
    pub(super) fn with_own_runtime<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(own) = self.parked_own_js.take() else {
            return f(self);
        };
        let shared = std::mem::replace(&mut self.js, own);
        let shared_settings = (self.core_settings_owned, self.core_settings_initialized);
        self.core_settings_owned = self.own_core_settings_owned;
        self.core_settings_initialized = self.own_core_settings_initialized;
        let result = f(self);
        self.own_core_settings_owned = self.core_settings_owned;
        self.own_core_settings_initialized = self.core_settings_initialized;
        self.core_settings_owned = shared_settings.0;
        self.core_settings_initialized = shared_settings.1;
        let own = std::mem::replace(&mut self.js, shared);
        self.parked_own_js = Some(own);
        result
    }

    /// Evaluate and install a score inside the runtime appropriate for
    /// `self.next_origin`: a shared score runs in a fresh disposable
    /// `JsRuntime` so it cannot read host prebakes or poison intrinsics for
    /// subsequent own evaluations. On an uncommitted or failed attempt, the
    /// outgoing active runtime is restored and `next_origin` resets to `Own`.
    pub(super) fn with_score_runtime<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> (Result<T, super::RuntimeError>, bool),
    ) -> Result<T, super::RuntimeError> {
        let origin = self.next_origin;
        let was_shared = self.parked_own_js.is_some();
        let saved_settings = (self.core_settings_owned, self.core_settings_initialized);
        let shared_sliders = if was_shared && !origin.reaches_host() {
            self.js.slider_values().ok()
        } else {
            None
        };
        let previous_js = match (was_shared, origin.reaches_host()) {
            (false, true) => None,
            (false, false) => {
                let shared = self.build_shared_js_runtime();
                self.core_settings_owned = true;
                self.core_settings_initialized = true;
                let own = std::mem::replace(&mut self.js, shared);
                self.parked_own_js = Some(own);
                None
            }
            (true, false) => {
                let shared = self.build_shared_js_runtime();
                self.core_settings_owned = true;
                self.core_settings_initialized = true;
                Some(std::mem::replace(&mut self.js, shared))
            }
            (true, true) => {
                let own = self.parked_own_js.take().expect("parked own runtime");
                self.core_settings_owned = self.own_core_settings_owned;
                self.core_settings_initialized = self.own_core_settings_initialized;
                Some(std::mem::replace(&mut self.js, own))
            }
        };
        let (result, committed) = f(self);
        if committed {
            if !was_shared && !origin.reaches_host() {
                self.own_core_settings_owned = saved_settings.0;
                self.own_core_settings_initialized = saved_settings.1;
            }
            if !origin.reaches_host()
                && let Some(sliders) = shared_sliders
            {
                for (id, value) in sliders {
                    if value.is_finite() {
                        let _ = self.js.set_slider_value(&id, value);
                    }
                }
            }
            drop(previous_js);
        } else {
            self.next_origin = ScoreOrigin::Own;
            self.core_settings_owned = saved_settings.0;
            self.core_settings_initialized = saved_settings.1;
            match (was_shared, origin.reaches_host()) {
                (false, true) => {}
                (false, false) => {
                    if let Some(own) = self.parked_own_js.take() {
                        self.js = own;
                    }
                }
                (true, false) => {
                    if let Some(prev) = previous_js {
                        self.js = prev;
                    }
                }
                (true, true) => {
                    if let Some(prev) = previous_js {
                        let own = std::mem::replace(&mut self.js, prev);
                        self.parked_own_js = Some(own);
                    }
                }
            }
        }
        result
    }
}
