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
}
