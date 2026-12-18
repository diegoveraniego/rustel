//! Derived samples: one region of a decoded body stretched to a new duration.
//!
//! A stretched sample is a sample like any other. The loader renders the body
//! once, seats it in a bank slot of its own, and the voice that plays it reads
//! it at rate 1. Nothing runs on the audio thread, and the render stays
//! deterministic because the body is a pure function of the source's PCM, the
//! region, and the ratio.
//!
//! The body holds the region, not the whole file. A score points at one audio
//! file and names the part of it a voice plays, and `timeStretch` renders that
//! part: a body derived from `[a, b]` of one file is then the same sound - the
//! same samples - as a body derived from a file cut to `[a, b]`, which is what
//! a port of a project with regions in one file plays.
//!
//! The derivation happens in the load job, not after it. The loader is the
//! only place that holds decoded PCM - from `ready.push` the body goes to the
//! device and the library keeps none - so a stretch asked for any later has
//! nothing to stretch. A job that carries a stretch therefore decodes its url
//! (from the host cache, like any other job) and renders before publishing.
//! For the same reason the table here is keyed by url, region, and ratio
//! rather than by a source slot: there is no source slot to name at the moment
//! the body exists.
//!
//! The region is part of the key because it is part of the body: two regions
//! of one file at one ratio are two sounds. Triggers asking for the same url,
//! region, and ratio share one slot, until the host hands the derived id back
//! through [`SampleLibrary::forget_decoded`].

use super::*;
use rustel_audio::time_stretch::Region;

/// How many distinct derived bodies one library holds. Each costs a bank slot
/// and a full render, so a score computing a ratio from a pattern cannot fill
/// the bank with variants nothing asked for twice.
pub(super) const MAX_TIME_STRETCH_VARIANTS: usize = 64;

/// What one job renders: the part of the sample, and how long it lasts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stretch {
    /// The part of the decoded sample the body holds, as fractions of it. A
    /// settled region, never the whole sample's `(0, 1)` - an unstretched
    /// sound is its own body.
    pub(super) region: Region,
    pub(super) ratio: f32,
}

impl Stretch {
    /// `region` and `ratio` as the table keys them, or why they are no
    /// stretch: both settle here, so that the key and the render agree.
    fn settled(region: Region, ratio: f64) -> Result<Self, String> {
        let ratio = rustel_audio::time_stretch::settled_ratio(ratio)?;
        let region = rustel_audio::time_stretch::settled_region(region)?;
        Ok(Self { region, ratio })
    }
}

impl std::fmt::Display for Stretch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (begin, end) = self.region;
        if self.region == rustel_audio::time_stretch::WHOLE {
            write!(formatter, "{}x", self.ratio)
        } else {
            write!(formatter, "{begin}..{end} at {}x", self.ratio)
        }
    }
}

/// A stretched body of one url: which part of it, and how long it lasts.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct StretchedUrl {
    url: Arc<str>,
    /// The region's bits, settled through
    /// [`rustel_audio::time_stretch::settled_region`].
    region_bits: [u64; 2],
    /// The ratio's bits, settled through
    /// [`rustel_audio::time_stretch::settled_ratio`], so equal sounds land on
    /// one key.
    ratio_bits: u32,
}

impl StretchedUrl {
    pub(super) fn of(url: &Arc<str>, stretch: Stretch) -> Self {
        let (begin, end) = stretch.region;
        Self {
            url: Arc::clone(url),
            region_bits: [begin.to_bits(), end.to_bits()],
            ratio_bits: stretch.ratio.to_bits(),
        }
    }
}

/// Start a load of the body `stretch` names unless that body is already on its
/// way, in, or freshly failed. `stretch` is settled, and its ratio is never 1:
/// an unchanged sound is its own body.
pub(super) fn ensure_stretched_shared(
    shared: &Shared,
    url: &Arc<str>,
    stretch: Stretch,
    decode_rate: DecodeRate,
    priority: LoadPriority,
) -> SampleResolution {
    let key = StretchedUrl::of(url, stretch);
    let found = |id: SampleId, duration_secs: f64| SampleResolution::Found {
        id,
        transpose: 0.0,
        duration_secs,
        loop_secs: None,
        envelope_peak: 1.0,
        soundfont: false,
    };
    let mut table = shared.stretched.lock().expect("stretched table");
    match table.get(&key) {
        Some(UrlState::Ready { id, duration_secs }) => return found(*id, *duration_secs),

        Some(UrlState::Loading) => {
            if priority == LoadPriority::Now {
                shared.jobs.promote(url);
            }
            return SampleResolution::Loading;
        }
        Some(UrlState::Failed { at }) => {
            if priority == LoadPriority::Bet || at.elapsed() < FAILED_RETRY_AFTER {
                return SampleResolution::Failed;
            }
        }
        None if table.len() >= MAX_TIME_STRETCH_VARIANTS => {
            table.retain(|_, state| {
                !matches!(state, UrlState::Failed { at } if at.elapsed() >= FAILED_RETRY_AFTER)
            });
            if table.len() >= MAX_TIME_STRETCH_VARIANTS {
                return SampleResolution::Failed;
            }
        }
        None => {}
    }
    let ids = match reserve_sample_ids(shared, 1) {
        Ok(ids) => ids,
        Err(error) => {
            table.insert(key, UrlState::Failed { at: Instant::now() });
            drop(table);
            let mut failures = shared.failures.lock().expect("sample failures");
            if failures.len() < MAX_QUEUED_SAMPLE_FAILURES {
                failures.push(format!("{url} {stretch}: {error}").into());
            }
            return SampleResolution::Failed;
        }
    };
    table.insert(key, UrlState::Loading);
    drop(table);
    shared.jobs.push(
        LoadJob {
            url: Arc::clone(url),
            kind: LoadKind::Install {
                id: ids[0],
                decode_rate,
                stretch: Some(stretch),
            },
        },
        priority,
    );
    SampleResolution::Loading
}

impl SampleLibrary {
    /// The stretch of `region` of `url` at `ratio`, as the derived body's
    /// resolution. `region` is `WHOLE` for the whole sample.
    pub(super) fn stretched_resolution(
        &self,
        url: &Arc<str>,
        transpose: f64,
        region: Region,
        ratio: f64,
        priority: LoadPriority,
    ) -> SampleResolution {
        let Ok(stretch) = Stretch::settled(region, ratio) else {
            return SampleResolution::Failed;
        };
        match ensure_stretched_shared(&self.shared, url, stretch, DecodeRate::Context, priority) {
            SampleResolution::Found {
                id, duration_secs, ..
            } => SampleResolution::Found {
                id,
                transpose,
                duration_secs,
                loop_secs: None,
                envelope_peak: 1.0,
                soundfont: false,
            },
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library holding one bank of a single url, with no loader thread, so
    /// what an ask queues stays readable.
    fn library_of(name: &str, url: &str) -> (SampleLibrary, Arc<str>) {
        let library = SampleLibrary::empty_without_loading();
        library
            .custom
            .write()
            .expect("custom banks")
            .insert(name.to_owned(), Bank::Array(vec![Arc::from(url)]));
        (library, Arc::from(url))
    }

    fn queued_stretch(library: &SampleLibrary) -> Option<Stretch> {
        let state = library.shared.jobs.state.lock().expect("sample load queue");
        state.now.iter().find_map(|job| match job.kind {
            LoadKind::Install {
                stretch: Some(stretch),
                ..
            } => Some(stretch),
            _ => None,
        })
    }

    /// The whole of a sample, as a region.
    const WHOLE: Region = rustel_audio::time_stretch::WHOLE;

    /// The key one whole-sample stretch of `url` takes.
    fn whole(url: &Arc<str>, ratio: f32) -> StretchedUrl {
        StretchedUrl::of(
            url,
            Stretch {
                region: WHOLE,
                ratio,
            },
        )
    }

    #[test]
    fn an_ask_queues_a_load_of_the_stretched_body() {
        let (library, url) = library_of("pad", "test://pad.wav");
        let resolution = library.stretched_resolution(&url, 0.0, WHOLE, 2.0, LoadPriority::Now);
        assert!(matches!(resolution, SampleResolution::Loading));
        assert_eq!(
            queued_stretch(&library),
            Some(Stretch {
                region: WHOLE,
                ratio: 2.0
            })
        );
    }

    #[test]
    fn an_ask_names_the_region_the_body_holds() {
        let (library, url) = library_of("horn", "test://horn.wav");
        let asked = library.stretched_resolution(&url, 0.0, (0.25, 0.75), 0.5, LoadPriority::Now);
        assert!(matches!(asked, SampleResolution::Loading));
        let stretch = queued_stretch(&library).expect("a queued stretch");
        assert_eq!(stretch.region, (0.25, 0.75));
        assert_eq!(stretch.ratio, 0.5);
    }

    #[test]
    fn one_url_region_and_ratio_seat_one_body() {
        let (library, url) = library_of("pad", "test://pad.wav");
        let _ = library.stretched_resolution(&url, 0.0, (0.1, 0.4), 2.0, LoadPriority::Now);
        let id = reserve_sample_ids(&library.shared, 1).expect("a slot")[0];
        let key = StretchedUrl::of(
            &url,
            Stretch {
                region: (0.1, 0.4),
                ratio: 2.0,
            },
        );
        library
            .shared
            .stretched
            .lock()
            .expect("stretched table")
            .insert(
                key,
                UrlState::Ready {
                    id,
                    duration_secs: 3.0,
                },
            );

        let found = library.stretched_resolution(&url, 0.0, (0.1, 0.4), 2.0, LoadPriority::Now);
        assert!(
            matches!(found, SampleResolution::Found { id: found_id, duration_secs, .. }
                if found_id == id && duration_secs == 3.0),
            "the seated body is found again with its own length"
        );
        // Another ratio is another body, and a fresh load.
        let other = library.stretched_resolution(&url, 0.0, (0.1, 0.4), 0.5, LoadPriority::Now);
        assert!(matches!(other, SampleResolution::Loading));
        // So is another region of the same file at the same ratio.
        let elsewhere = library.stretched_resolution(&url, 0.0, (0.6, 0.9), 2.0, LoadPriority::Now);
        assert!(matches!(elsewhere, SampleResolution::Loading));
        // The plain body's own table is untouched.
        assert!(
            !library
                .shared
                .by_url
                .read()
                .expect("url table")
                .contains_key(&url)
        );
    }

    #[test]
    fn a_full_bank_refuses_rather_than_panicking() {
        let (library, url) = library_of("pad", "test://pad.wav");
        library
            .shared
            .next_id
            .store(SAMPLE_BANK_CAPACITY as u32, Ordering::Relaxed);
        let refused = library.stretched_resolution(&url, 0.0, WHOLE, 2.0, LoadPriority::Now);
        assert!(matches!(refused, SampleResolution::Failed));
        assert_eq!(
            queued_stretch(&library),
            None,
            "a refused ask queues nothing"
        );
        assert!(
            library
                .shared
                .failures
                .lock()
                .expect("sample failures")
                .iter()
                .any(|failure| failure.message.contains("capacity"))
        );
    }

    #[test]
    fn a_region_that_names_no_part_of_the_sample_is_refused() {
        let (library, url) = library_of("pad", "test://pad.wav");
        for refused in [(0.5, 0.5), (0.6, 0.5), (-0.1, 0.5), (0.5, 2.0)] {
            let asked = library.stretched_resolution(&url, 0.0, refused, 2.0, LoadPriority::Now);
            assert!(matches!(asked, SampleResolution::Failed), "{refused:?}");
        }
        assert_eq!(
            queued_stretch(&library),
            None,
            "a refused ask queues nothing"
        );
    }

    #[test]
    fn a_variant_limit_stops_runaway_ratios() {
        let (library, url) = library_of("pad", "test://pad.wav");
        for step in 0..MAX_TIME_STRETCH_VARIANTS {
            let ratio = 1.0 + (step as f32 + 1.0) / 100.0;
            library
                .shared
                .stretched
                .lock()
                .expect("stretched table")
                .insert(whole(&url, ratio), UrlState::Failed { at: Instant::now() });
        }
        let refused = library.stretched_resolution(&url, 0.0, WHOLE, 2.0, LoadPriority::Now);
        assert!(matches!(refused, SampleResolution::Failed));
    }
}
