//! Live numbers: the plain numbers of the playing score that the knobs
//! column moves the way a slider moves, with no new evaluation.
//!
//! A number becomes live the first time a rail moves it while the set
//! plays. The score the set plays is installed again as it is, with that
//! number as a live cell (see `TranspileOptions::live_numbers`), so edits
//! made since and not evaluated stay out of the sound. From then on a move
//! writes the number into the score and sets the cell, as a slider drag
//! does. The numbers stay live through the updates that follow, while the
//! score still holds them.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use rustel_runtime::ui_events::{LiveNumber as EngineLiveNumber, MAX_UI_LAYOUT_SLIDERS};
use rustel_transpiler::{live_number_id, live_number_range};

use super::*;

/// Whether a call reads its argument at `at` as a pattern, so a live cell
/// can stand in for a number there: an audio control's value, such as the
/// `4000` of `lpf(4000)`, or an argument of a function the engine
/// patternifies, such as `seg(4)` or `pg(0.8)`. A function that takes its
/// numbers as they are, and a function defined in the score, keep the
/// number as written.
pub(super) fn takes_a_live_number(callee: &str, control: bool, at: usize) -> bool {
    /// Each patternified function's name and how many arguments it
    /// patternifies: all but the pattern it is applied to.
    static PATTERNIFIED: LazyLock<HashMap<String, usize>> = LazyLock::new(|| {
        #[cfg(feature = "extensions")]
        let registry = rustel_ext::default_registry();
        #[cfg(not(feature = "extensions"))]
        let registry = rustel_core::register::default_registry();
        registry
            .names()
            .into_iter()
            .filter_map(|name| {
                let registration = registry.get(name)?;
                registration
                    .patternify
                    .then(|| (name.to_owned(), registration.arity.saturating_sub(1)))
            })
            .collect()
    });
    // A waveshaper of an `FX` stage, such as `soft(4.5)`, reads its
    // first number as a pattern. The engine reads no second one.
    let waveshaper = rustel_audio::DISTORTION_ALGORITHMS.contains(&callee) && at == 0;
    (control && at == 0) || waveshaper || PATTERNIFIED.get(callee).is_some_and(|count| at < *count)
}

/// Whether the score defines `name` itself, so its calls are the score's
/// own and take their numbers as they are written: a `register` of that
/// name, a `function` of it, or the name bound any other way - `const`,
/// `let`, `var`, a destructuring `{ name }`. A name the score only calls,
/// as `name(` or `.name(`, uses as an object key, or writes in a string or
/// a comment, is not its own.
pub(super) fn defined_in(source: &str, name: &str) -> bool {
    let code = rustel_runtime::lint::code_only(source);
    registered(source, &code, name) || bound(&code, name)
}

/// `register('name', …)`, with any quote. `code` is `source` with its
/// strings and comments blanked, so a `register(` there is a real call.
fn registered(source: &str, code: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    source.match_indices(name).any(|(at, _)| {
        let (before, after) = (&source[..at], &source[at + name.len()..]);
        let Some(quote) = before
            .chars()
            .next_back()
            .filter(|c| matches!(c, '\'' | '"' | '`'))
        else {
            return false;
        };
        let Some(call) = code[..at - 1].trim_end().strip_suffix("register(") else {
            return false;
        };
        after.starts_with(quote) && !call.ends_with(word)
    })
}

/// The name bound in `code`, the score with its strings and comments
/// blanked.
fn bound(code: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    code.match_indices(name).any(|(at, _)| {
        let (before, after) = (&code[..at], &code[at + name.len()..]);
        if before.ends_with(word) || after.starts_with(word) {
            return false;
        }
        let declared = before.trim_end();
        if declared.ends_with("function") && declared.len() < before.len() {
            return true;
        }
        // Neither a call, nor a method, nor a key.
        let next = after.trim_start().chars().next();
        !declared.ends_with('.') && !matches!(next, Some('(' | ':'))
    })
}

/// What text in the current score ties a numeric literal to the playing
/// score: a contiguous span from the call's name through the literal for a
/// positional argument, or the call head plus the entry itself for a named
/// property of a plugin's `{ ... }` options object so an unevaluated edit to
/// one sibling property leaves the others live.
#[derive(Clone, Debug)]
pub(super) enum LiveHeld {
    Span(Range<usize>),
    ObjectEntry {
        call_head: Range<usize>,
        entry: Range<usize>,
    },
}

/// What [`App::move_live_number`] did with a rail move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveMove {
    /// The number could not move live; nothing was written.
    NotMoved,
    /// The number was written and moves live in the playing score.
    Live,
    /// The number was written as an ordinary edit because the reinstall
    /// landed with no cell for it.
    WroteAsEdit,
}

/// A scene's live numbers, pinned to the text revision they were placed in
/// and mapped forward from it at the point of use, as [`LiveSliderSet`] is.
pub(super) struct LiveNumberSet {
    revision: Revision,
    numbers: Vec<LiveNumber>,
}

#[derive(Clone)]
struct LiveNumber {
    /// The cell's id in the currently playing score (or the pending
    /// live-number reinstall of it).
    id: String,
    /// The number's literal at the set's revision.
    range: Range<usize>,
    /// The value a rail last moved it to since the score was evaluated.
    /// The running score plays it, whatever was typed over it since.
    moved: Option<f64>,
    /// The text that move wrote. Other text there was typed.
    written: Option<String>,
    /// Cell ids prepared for queued score updates (`(source_revision, id)`)
    /// that have not landed yet, so a failed or cancelled update leaves `id`
    /// intact while a landed update adopts its new id cleanly.
    pending_ids: Vec<(String, String)>,
}

impl App {
    /// The revision `scene`'s live numbers are currently pinned to, for
    /// keeping that boundary reachable in the editor's edit trail.
    pub(super) fn live_numbers_revision(&self, scene: SceneId) -> Option<Revision> {
        self.live_numbers.get(&scene).map(|set| set.revision)
    }

    /// The scene's live numbers in its current text. A number whose
    /// literal an edit replaced or deleted is gone.
    fn live_numbers_now(&self, scene: SceneId) -> Vec<LiveNumber> {
        let (Some(set), Some(entry)) = (self.live_numbers.get(&scene), self.scenes.get(scene))
        else {
            return Vec::new();
        };
        set.numbers
            .iter()
            .filter_map(|number| {
                let range = entry
                    .editor
                    .map_range_since(set.revision, number.range.clone())?;
                Some(LiveNumber {
                    id: number.id.clone(),
                    range,
                    moved: number.moved,
                    written: number.written.clone(),
                    pending_ids: number.pending_ids.clone(),
                })
            })
            .collect()
    }

    /// Pin the scene's live numbers to its current text.
    fn place_live_numbers(&mut self, scene: SceneId, numbers: Vec<LiveNumber>) {
        let Some(revision) = self.scenes.get(scene).map(|entry| entry.editor.revision()) else {
            return;
        };
        self.live_numbers
            .insert(scene, LiveNumberSet { revision, numbers });
        self.sync_scene_pins(scene);
    }

    /// Prepare the live numbers to send atomically with an evaluation of
    /// `scene`'s text at `revision` (hashed as `revision_hash`). Only for
    /// the scene's current text, and only once the scene has had a live
    /// number. Each number keeps its currently playing `id` and `moved`
    /// state until the new layout actually lands, recording its future id
    /// under `revision_hash` so a failed or cancelled update leaves the
    /// playing score's live numbers untouched.
    pub(super) fn prepare_live_numbers_for_eval(
        &mut self,
        scene: SceneId,
        revision: Revision,
        revision_hash: &str,
    ) -> Option<Arc<[EngineLiveNumber]>> {
        let current = self
            .scenes
            .get(scene)
            .is_some_and(|entry| entry.editor.revision() == revision);
        if !current || !self.live_numbers.contains_key(&scene) {
            return None;
        }
        let mut numbers = self.live_numbers_now(scene);
        let mut sent = Vec::with_capacity(numbers.len());
        for number in &mut numbers {
            let next_id = live_number_id(number.range.clone());
            number.pending_ids.retain(|(hash, _)| hash != revision_hash);
            number.pending_ids.push((revision_hash.to_owned(), next_id));
            sent.push(EngineLiveNumber {
                literal: number.range.clone(),
                value: None,
            });
        }
        self.place_live_numbers(scene, numbers);
        Some(Arc::from(sent))
    }

    /// Reconcile `scene`'s live numbers once a layout for `hash` (evaluated
    /// at `evaluated_revision`) lands. Matched numbers adopt their landed
    /// cell id and clear `moved` when untouched since `evaluated_revision`
    /// (preserving moves made during a quantised countdown or reinstall).
    pub(super) fn accept_live_numbers_layout(
        &mut self,
        scene: SceneId,
        hash: &str,
        evaluated_revision: Option<Revision>,
    ) {
        if !self.live_numbers.contains_key(&scene) {
            return;
        }
        let Some(layout) = self.visual.layout() else {
            return;
        };
        let landed_live: Vec<(String, Range<usize>)> = layout
            .sliders
            .iter()
            .filter(|slider| live_number_range(&slider.id).is_some())
            .map(|slider| (slider.id.clone(), slider.from..slider.to))
            .collect();
        let still_pending = self.reinstall_on_its_way();
        let active_hashes: Vec<String> = self
            .inflight
            .values()
            .chain(self.pending_evaluation.as_ref())
            .map(|pending| source_revision(&pending.source))
            .collect();
        let numbers = self.live_numbers_now(scene);
        let Some(editor) = self.scenes.get(scene).map(|entry| &entry.editor) else {
            return;
        };
        let mut updated = Vec::with_capacity(numbers.len());
        for mut number in numbers {
            let matched = landed_live
                .iter()
                .find(|(id, _)| *id == number.id)
                .or_else(|| {
                    landed_live.iter().find(|(id, _)| {
                        number.pending_ids.iter().any(|(pending_hash, pending_id)| {
                            pending_hash == hash && pending_id == id
                        })
                    })
                })
                .or_else(|| {
                    let rev = evaluated_revision?;
                    landed_live.iter().find(|(_, range)| {
                        editor.map_range_since(rev, range.clone()).as_ref() == Some(&number.range)
                    })
                });
            number.pending_ids.retain(|(pending_hash, _)| {
                pending_hash != hash && active_hashes.contains(pending_hash)
            });
            if let Some((slider_id, slider_range)) = matched {
                number.id = slider_id.clone();
                let untouched_since_eval = evaluated_revision.is_some_and(|rev| {
                    editor.map_range_since(rev, slider_range.clone()).as_ref()
                        == Some(&number.range)
                });
                if untouched_since_eval {
                    number.moved = None;
                    number.written = None;
                }
                updated.push(number);
            } else if still_pending {
                updated.push(number);
            }
        }
        self.place_live_numbers(scene, updated);
    }

    /// Move a number of the current score to `value`, written as `text`, as
    /// a live number: its cell is set, and a number of the playing score
    /// that is not live yet becomes live. `held` anchors the number in the
    /// playing score. Returns [`LiveMove::NotMoved`] when the number cannot
    /// be moved live (stopped, another score plays, or a score update is on
    /// its way) so the caller writes it as an edit.
    pub(super) fn move_live_number(
        &mut self,
        held: LiveHeld,
        literal: Range<usize>,
        value: f64,
        text: &str,
    ) -> LiveMove {
        let scene = self.scenes.current().id;
        if !self.plays_live(scene) {
            return LiveMove::NotMoved;
        }
        self.follow_slider_spans();
        let live = self
            .live_numbers_now(scene)
            .iter()
            .any(|number| number.range == literal);
        if !live && !self.make_live(scene, held, literal.clone(), value) {
            return LiveMove::NotMoved;
        }
        self.write_live_number(scene, literal, value, text)
    }

    /// Whether a rail can move a number of the scene live: the set plays
    /// the scene itself, not a tape or a prebake of it.
    pub(super) fn plays_live(&self, scene: SceneId) -> bool {
        self.audible_scene == Some(scene)
            && self.is_playing()
            && !self.is_stopping()
            && self.current_replay().is_none()
            && self.current_prebake().is_none()
    }

    /// Whether a rail moves the scene's number at `literal` live: it is
    /// live already, or no newer score update is on its way, the layout has
    /// room for its cell, and the playing score holds it at `held`.
    /// `source` is the scene's current text.
    pub(super) fn number_moves_live(
        &self,
        scene: SceneId,
        source: &str,
        held: LiveHeld,
        literal: Range<usize>,
    ) -> bool {
        self.live_numbers_now(scene)
            .iter()
            .any(|number| number.range == literal)
            || (!self.score_update_on_its_way()
                && self.has_live_slider_room(scene)
                && self.playing_literal(scene, source, held, literal).is_some())
    }

    /// Whether the layout still has room for another live-number cell
    /// alongside the score's inline sliders and existing live numbers.
    fn has_live_slider_room(&self, scene: SceneId) -> bool {
        let inline = self
            .sliders
            .iter()
            .filter(|span| live_number_range(&span.id).is_none())
            .count();
        self.sliders.len() < MAX_UI_LAYOUT_SLIDERS
            && inline + self.live_numbers_now(scene).len() < MAX_UI_LAYOUT_SLIDERS
    }

    /// The number at `literal`, a range of `source`, the scene's current
    /// text, as the playing score holds it. `held` anchors the call and
    /// parameter so a number typed or retyped since, or a call or key
    /// renamed since, is not in the playing score.
    fn playing_literal(
        &self,
        scene: SceneId,
        source: &str,
        held: LiveHeld,
        literal: Range<usize>,
    ) -> Option<Range<usize>> {
        let installed = self.evaluated_source.as_deref()?;
        let at = self.visual_revision?;
        let editor = &self.scenes.get(scene)?.editor;
        let held = match held {
            LiveHeld::ObjectEntry { call_head, entry } => {
                let head_text = source.get(call_head.clone())?;
                let entry_text = source.get(entry.clone())?;
                let offset = literal.start.checked_sub(entry.start)?;
                let installed_head = installed
                    .match_indices(head_text)
                    .map(|(start, _)| start..start + head_text.len())
                    .find(|range| {
                        editor.map_range_since(at, range.clone()).as_ref() == Some(&call_head)
                    })?;
                let installed_entry = installed
                    .match_indices(entry_text)
                    .map(|(start, _)| start..start + entry_text.len())
                    .find(|range| {
                        editor.map_range_since(at, range.clone()).as_ref() == Some(&entry)
                    })?;
                let brace = installed_head.end.checked_sub(1)?;
                let installed_code = rustel_runtime::lint::code_only(installed);
                let installed_members = super::args::members(&installed_code, brace, true)?;
                if !installed_members.iter().any(|member| {
                    member.start <= installed_entry.start && installed_entry.end <= member.end
                }) {
                    return None;
                }
                return Some(
                    installed_entry.start + offset..installed_entry.start + offset + literal.len(),
                );
            }
            LiveHeld::Span(held) => held,
        };
        if let Some(text) = source.get(held.clone())
            && let Some(offset) = literal.start.checked_sub(held.start)
            && let Some(range) = installed
                .match_indices(text)
                .map(|(start, _)| start..start + text.len())
                .find(|range| editor.map_range_since(at, range.clone()).as_ref() == Some(&held))
        {
            return Some(range.start + offset..range.start + offset + literal.len());
        }
        // When an earlier parameter in the same call was moved live, `held`
        // differs from `installed` at that earlier literal. Verify `literal`
        // and every untouched segment around those moved live numbers still
        // map verbatim from `installed`.
        let lit_text = source.get(literal.clone())?;
        let installed_lit = installed
            .match_indices(lit_text)
            .map(|(start, _)| start..start + lit_text.len())
            .find(|range| editor.map_range_since(at, range.clone()).as_ref() == Some(&literal))?;
        let mut prior: Vec<(Range<usize>, Range<usize>)> = self
            .live_numbers_now(scene)
            .into_iter()
            .filter(|number| number.range.start >= held.start && number.range.end <= literal.start)
            .filter_map(|number| {
                let cell = live_number_range(&number.id)?;
                let now = source.get(number.range.clone())?;
                let expected = number
                    .written
                    .as_deref()
                    .or_else(|| installed.get(cell.clone()))?;
                (now == expected).then_some((cell, number.range))
            })
            .collect();
        if prior.is_empty() {
            return None;
        }
        prior.sort_by_key(|(_, range)| range.start);
        let first_gap = held.start..prior[0].1.start;
        let first_cell_start = prior[0].0.start;
        let installed_held_start = first_cell_start.checked_sub(first_gap.len())?;
        if installed.get(installed_held_start..first_cell_start) != source.get(first_gap.clone())
            || editor
                .map_range_since(at, installed_held_start..first_cell_start)
                .as_ref()
                != Some(&first_gap)
        {
            return None;
        }
        let mut prev_cell_end = prior[0].0.end;
        let mut prev_cur_end = prior[0].1.end;
        for (cell, cur) in prior.into_iter().skip(1) {
            if cur.start < prev_cur_end || cell.start < prev_cell_end {
                return None;
            }
            let cur_gap = prev_cur_end..cur.start;
            let inst_gap = prev_cell_end..cell.start;
            if installed.get(inst_gap.clone()) != source.get(cur_gap.clone())
                || editor.map_range_since(at, inst_gap).as_ref() != Some(&cur_gap)
            {
                return None;
            }
            prev_cell_end = cell.end;
            prev_cur_end = cur.end;
        }
        if prev_cell_end > installed_lit.start || prev_cur_end > literal.start {
            return None;
        }
        let tail_cur = prev_cur_end..literal.end;
        let tail_inst = prev_cell_end..installed_lit.end;
        if installed.get(tail_inst.clone()) != source.get(tail_cur.clone())
            || editor.map_range_since(at, tail_inst).as_ref() != Some(&tail_cur)
        {
            return None;
        }
        Some(installed_lit)
    }

    /// The number at `literal`, a range of `source`, the current text,
    /// in the playing score, with the revision that score was evaluated
    /// at: its live cell, or the number as the score holds it.
    pub(super) fn playing_number(
        &self,
        source: &str,
        held: LiveHeld,
        literal: Range<usize>,
    ) -> Option<(Revision, Range<usize>)> {
        let scene = self.scenes.current().id;
        if !self.plays_live(scene) || self.score_update_on_its_way() {
            return None;
        }
        let playing = match self
            .live_numbers_now(scene)
            .into_iter()
            .find(|number| number.range == literal)
        {
            Some(number) => live_number_range(&number.id)?,
            None => self.playing_literal(scene, source, held, literal)?,
        };
        Some((self.visual_revision?, playing))
    }

    /// A number a rail took off and put back: while the score that played
    /// at its off still plays, the number at `literal` in the current text
    /// is that score's number at `playing`, and it goes live at `value`.
    pub(super) fn relive_number(
        &mut self,
        (at, playing): (Revision, Range<usize>),
        literal: Range<usize>,
        value: f64,
    ) -> bool {
        let scene = self.scenes.current().id;
        self.plays_live(scene)
            && self.visual_revision == Some(at)
            && self.make_live_at(scene, literal, playing, Some(value))
    }

    /// Whether `source`, the current scene's text, is the playing score
    /// but for the numbers rails moved live: each live number's literal
    /// there, put in place of its cell's literal in the playing score,
    /// gives `source` back, and holds what its rail last wrote - or, with
    /// no move, what the playing score holds. A digit typed into a live
    /// number is an edit that waits.
    pub(super) fn plays_but_live_moves(&self, source: &str) -> bool {
        let scene = self.scenes.current().id;
        let Some(installed) = self.evaluated_source.as_deref() else {
            return false;
        };
        if installed == source {
            return true;
        }
        let numbers = self.live_numbers_now(scene);
        let mut moves: Vec<(Range<usize>, Range<usize>)> = numbers
            .into_iter()
            .map_while(|number| {
                let cell = live_number_range(&number.id)?;
                let now = source.get(number.range.clone())?;
                let expected = number
                    .written
                    .as_deref()
                    .or_else(|| installed.get(cell.clone()))?;
                (now == expected).then_some((cell, number.range))
            })
            .collect();
        if moves.len()
            != self
                .live_numbers
                .get(&scene)
                .map_or(0, |set| set.numbers.len())
        {
            return false;
        }
        moves.sort_by_key(|(cell, _)| cell.start);
        let rebuilt = (|| {
            let mut rebuilt = String::with_capacity(source.len());
            let mut at = 0;
            for (cell, now) in moves {
                rebuilt.push_str(installed.get(at..cell.start)?);
                rebuilt.push_str(source.get(now)?);
                at = cell.end;
            }
            rebuilt.push_str(installed.get(at..)?);
            Some(rebuilt)
        })();
        rebuilt.as_deref() == Some(source)
    }

    /// A rail put a number the playing score lacks into the text, and
    /// the text before it was `clean`: the playing score but for live
    /// moves. The update holds the rail's edit alone, so the current text
    /// goes in with the number at `literal` live. False when other edits
    /// wait, or another update is on its way.
    pub(super) fn update_with_new_number(&mut self, clean: bool, literal: Range<usize>) -> bool {
        let scene = self.scenes.current().id;
        if !clean
            || !self.engine_connected
            || !self.plays_live(scene)
            || self.reinstall_on_its_way()
            || self.launch_arming.is_armed()
            || !self.has_live_slider_room(scene)
        {
            return false;
        }
        let Some((revision, source)) = self
            .scenes
            .get(scene)
            .map(|entry| (entry.editor.revision(), entry.editor.source()))
        else {
            return false;
        };
        let mut numbers = self.live_numbers_now(scene);
        numbers.retain(|number| number.range != literal);
        numbers.push(LiveNumber {
            id: live_number_id(literal.clone()),
            range: literal,
            moved: None,
            written: None,
            pending_ids: Vec::new(),
        });
        self.place_live_numbers(scene, numbers);
        self.next_evaluation = LaunchRequest {
            in_place: true,
            ..LaunchRequest::default()
        };
        // This update carries the edit the typing pause would.
        self.auto_evaluate_due = false;
        self.queue_installed_score(scene, revision, Arc::from(source), self.evaluated_origin);
        true
    }

    /// Install the playing score again with the number at `literal` - a
    /// range of the current text - as a live cell, beside the numbers that
    /// are live already. False when that cannot be done without changing
    /// what plays.
    fn make_live(
        &mut self,
        scene: SceneId,
        held: LiveHeld,
        literal: Range<usize>,
        value: f64,
    ) -> bool {
        let Some(source) = self.scenes.get(scene).map(|entry| entry.editor.source()) else {
            return false;
        };
        let Some(new) = self.playing_literal(scene, &source, held, literal.clone()) else {
            return false;
        };
        self.make_live_at(scene, literal, new, Some(value))
    }

    /// [`Self::make_live`] for the playing score's number at `new`, which
    /// starts at `moved` when a rail already moved it.
    fn make_live_at(
        &mut self,
        scene: SceneId,
        literal: Range<usize>,
        new: Range<usize>,
        moved: Option<f64>,
    ) -> bool {
        // A key a rail just put back moved the cells after it.
        self.follow_slider_spans();
        // An update on its way installs a newer text: this one must not
        // replace it, and the move is written as an edit for it to carry.
        // Another in-place live-number reinstall of the same playing score
        // is safe to extend: the newer reinstall carries every live number
        // from both.
        if self.score_update_on_its_way() {
            return false;
        }
        let (Some(installed), Some(at)) = (self.evaluated_source.clone(), self.visual_revision)
        else {
            return false;
        };
        // The numbers that are live already, by the cells the playing score
        // holds for them, each with the value its rail left it at. While an
        // earlier live-number reinstall of `installed` is still on its way,
        // numbers queued for it keep their pending cell ids too.
        let live_reinstall_pending = self.live_reinstall_on_its_way();
        let mut live: Vec<LiveNumber> = self
            .live_numbers_now(scene)
            .into_iter()
            .filter_map(|number| {
                if let Some(span) = self
                    .sliders
                    .iter()
                    .find(|span| span.from < number.range.end && number.range.start < span.to)
                {
                    live_number_range(&span.id)?;
                    return Some(LiveNumber {
                        id: span.id.clone(),
                        ..number
                    });
                }
                if live_reinstall_pending && live_number_range(&number.id).is_some() {
                    return Some(number);
                }
                None
            })
            .collect();
        let mut sent: Vec<EngineLiveNumber> = live
            .iter()
            .filter_map(|number| {
                Some(EngineLiveNumber {
                    literal: live_number_range(&number.id)?,
                    value: number.moved,
                })
            })
            .collect();
        // A number that was live already has a cell of its own: the new
        // one replaces it.
        let id = live_number_id(new.clone());
        live.retain(|number| number.id != id);
        sent.retain(|number| number.literal != new);
        let inline_sliders = self
            .sliders
            .iter()
            .filter(|span| live_number_range(&span.id).is_none())
            .count();
        if inline_sliders + sent.len() >= MAX_UI_LAYOUT_SLIDERS {
            return false;
        }
        sent.push(EngineLiveNumber {
            literal: new.clone(),
            value: moved,
        });
        // A value the rail already wrote is the text there now.
        let written = moved
            .and_then(|_| self.scenes.get(scene))
            .and_then(|entry| {
                entry
                    .editor
                    .source()
                    .get(literal.clone())
                    .map(str::to_owned)
            });
        live.push(LiveNumber {
            id,
            range: literal,
            moved,
            written,
            pending_ids: Vec::new(),
        });
        self.place_live_numbers(scene, live);
        self.next_evaluation = LaunchRequest {
            in_place: true,
            live_reinstall: true,
            live_numbers: Some(Arc::from(sent)),
            ..LaunchRequest::default()
        };
        // Nobody changed the score, so the tape has nothing to keep.
        self.queue_installed_score(scene, at, installed, self.evaluated_origin);
        true
    }

    /// Write a live number's new value into the score, keep every live
    /// number placed in the text the write leaves, and hand the value to
    /// the running score.
    fn write_live_number(
        &mut self,
        scene: SceneId,
        literal: Range<usize>,
        value: f64,
        text: &str,
    ) -> LiveMove {
        let numbers = self.live_numbers_now(scene);
        // The running score already plays the value, so this write owes no
        // auto update. One the typing owed before it is still owed.
        let update_owed = self.auto_evaluate_due;
        let Some(before) = self.control_edit(vec![(literal.clone(), text.to_owned())]) else {
            return LiveMove::NotMoved;
        };
        self.auto_evaluate_due = update_owed;
        // The write replaces the literal whole, so its own number is placed
        // by hand and the rest follow the write.
        let Some(editor) = self.scenes.get(scene).map(|entry| &entry.editor) else {
            return LiveMove::NotMoved;
        };
        let written = literal.start..literal.start + text.len();
        let numbers: Vec<LiveNumber> = numbers
            .into_iter()
            .filter_map(|number| {
                if number.range == literal {
                    return Some(LiveNumber {
                        range: written.clone(),
                        moved: Some(value),
                        written: Some(text.to_owned()),
                        ..number
                    });
                }
                Some(LiveNumber {
                    range: editor.map_range_since(before, number.range.clone())?,
                    ..number
                })
            })
            .collect();
        // Before the reinstall that made it live lands, the running score
        // has no cell for it: the value goes when the layout comes, by
        // `sync_live_numbers`.
        if self.hand_written_value(scene, before, literal, text.len(), value, false)
            || self.reinstall_on_its_way()
        {
            self.place_live_numbers(scene, numbers);
            return LiveMove::Live;
        }
        // The reinstall landed with no cell for it: the number stays as
        // written there. The move is an edit, as any other rail's.
        let numbers = numbers
            .into_iter()
            .filter(|number| number.range != written)
            .collect();
        self.place_live_numbers(scene, numbers);
        self.auto_evaluate_due = false;
        self.auto_evaluate();
        LiveMove::WroteAsEdit
    }

    /// An install of this app is on its way, or installed with its layout
    /// still to land.
    fn reinstall_on_its_way(&self) -> bool {
        self.pending_evaluation.is_some() || !self.inflight.is_empty() || self.layout_due.is_some()
    }

    /// A real score update (not an in-place live-number reinstall of the
    /// currently playing score) is queued, armed, in flight, or awaiting its
    /// layout.
    fn score_update_on_its_way(&self) -> bool {
        self.launch_arming.is_armed()
            || self
                .pending_evaluation
                .as_ref()
                .is_some_and(|pending| !pending.live_reinstall)
            || self
                .inflight
                .values()
                .any(|pending| !pending.live_reinstall)
            || (self.layout_due.is_some() && !self.layout_due_is_live_reinstall)
    }

    /// An in-place live-number reinstall of the currently playing score is
    /// queued, in flight, or awaiting its layout.
    fn live_reinstall_on_its_way(&self) -> bool {
        self.pending_evaluation
            .as_ref()
            .is_some_and(|pending| pending.live_reinstall)
            || self.inflight.values().any(|pending| pending.live_reinstall)
            || (self.layout_due.is_some() && self.layout_due_is_live_reinstall)
    }

    /// Where the audible spans lost a live number to a write - its literal
    /// replaced after the text it was evaluated in - the number's own place
    /// stands in, found by its id.
    pub(super) fn live_number_spans(&self) -> Vec<SliderSpan> {
        let Some(scene) = self.audible_scene else {
            return Vec::new();
        };
        self.live_numbers_now(scene)
            .into_iter()
            .map(|number| SliderSpan {
                id: number.id,
                from: number.range.start,
                to: number.range.end,
                min: f64::MIN,
                max: f64::MAX,
                step: f64::MIN_POSITIVE,
                value: 0.0,
            })
            .collect()
    }

    /// Once a layout lands, every live number the running score holds
    /// plays the value a rail last moved it to: a move made before its
    /// cell existed, or before a reinstall reset it, is handed over now.
    /// A number typed over and not evaluated stays out of the sound.
    pub(super) fn sync_live_numbers(&mut self) {
        let Some(scene) = self.audible_scene else {
            return;
        };
        let mut owed = Vec::new();
        let mut has_moved = false;
        for number in self.live_numbers_now(scene) {
            let Some(moved) = number.moved else {
                continue;
            };
            let Some(span) = self.sliders.iter().find(|span| span.id == number.id) else {
                continue;
            };
            has_moved = true;
            let needs_send = moved != span.value;
            if needs_send {
                // Both `owed` and `moved_slider_values` own the control id.
                self.moved_slider_values.insert(number.id.clone(), moved);
                owed.push((number.id, moved));
            } else {
                self.moved_slider_values.insert(number.id, moved);
            }
        }
        for (id, value) in owed {
            if let Some(span) = self.sliders.iter_mut().find(|span| span.id == id) {
                span.value = value;
            }
            self.owe_slider(id, value, false);
        }
        if has_moved {
            // A move made before its cell existed goes on the tape once the
            // cell plays it, including when the reinstall seeded the cell with
            // that value directly. `record_sounding_sliders` skips duplicates.
            self.slider_tape_due = Some(Instant::now() + TAPE_GESTURE_SETTLE);
        }
        self.flush_pending_sliders();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::support::*;
    use crate::editor::{ByteOffset, MemoryClipboard, Selection};
    use ratatui::layout::Rect;

    /// The score the set plays, installed, with an edit typed since that
    /// nobody evaluated: `seg(4)` became `seg(16)`. The caret is on the
    /// cutoff and the knobs column is open on it.
    fn playing_with_an_unevaluated_edit(
        directory: &std::path::Path,
        source: &'static str,
        number: &str,
    ) -> App {
        let (mut app, scene, _) = build_app(directory, source, None);
        app.evaluation_revisions.remember(
            source_revision(source),
            app.editor().revision(),
            source.into(),
            scene,
            None,
        );
        let layout = rustel_runtime::ui_events::visual_layout(source, 1).expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));
        app.snapshot = Some(sounding(true, false));
        let seg = source.find("seg(4").expect("the seg") + 4;
        app.editor_mut()
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(seg),
                    to: ByteOffset(seg + 1),
                    text: "16".into(),
                },
                HistoryMoment(1),
                &mut MemoryClipboard::default(),
            )
            .expect("the unevaluated edit");
        let caret = app.editor().source().find(number).expect("the number");
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(caret)))
            .expect("the caret on the number");
        app.open_knobs_panel(true);
        app
    }

    /// Live numbers that start at their literals.
    fn as_written(ranges: &[Range<usize>]) -> Vec<EngineLiveNumber> {
        ranges
            .iter()
            .map(|literal| EngineLiveNumber {
                literal: literal.clone(),
                value: None,
            })
            .collect()
    }

    const CUTOFF: &str = "$: s(\"sine\").seg(4).lpf(4000)\n";

    /// The texts sent to the engine since the test began, newest last.
    fn sent(app: &App) -> Vec<Arc<str>> {
        let mut sent: Vec<_> = app.inflight.values().collect();
        sent.sort_by_key(|pending| pending.request_id);
        sent.into_iter()
            .chain(app.pending_evaluation.as_ref())
            .map(|pending| Arc::clone(&pending.source))
            .collect()
    }

    /// The reported case: a rail moved after an edit nobody evaluated. The
    /// first move installs the playing score again with the cutoff live,
    /// and the edit stays out of it. Every move after that sets the cell,
    /// with no evaluation at all.
    #[test]
    fn a_rail_moves_the_playing_score_and_leaves_an_unevaluated_edit_alone() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = CUTOFF;
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        app.ui_settings.auto_evaluate = true;
        let rail = Rect::new(0, 0, 24, 1);

        app.drag_knob(0, rail, 4);
        let buffer = app.editor().source();
        assert!(buffer.contains("seg(16)"), "the edit stays in the score");
        assert!(
            !buffer.contains("4000"),
            "the rail wrote the cutoff: {buffer}"
        );
        assert_eq!(
            sent(&app)
                .iter()
                .map(|text| text.as_ref())
                .collect::<Vec<_>>(),
            [installed],
            "the playing score is installed again, without the edit"
        );

        // The engine answers with the score's layout, the cutoff a cell of
        // it, and the value the rail wrote is handed to that cell.
        let cutoff = installed.find("4000").expect("the cutoff");
        let cell = cutoff..cutoff + "4000".len();
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));
        let written = |app: &App| -> f64 {
            let source = app.editor().source();
            let start = source.find("lpf(").expect("the call") + 4;
            let end = start + source[start..].find(')').expect("the paren");
            source[start..end].parse().expect("a number")
        };
        let id = live_number_id(cell);
        let span = |app: &App| {
            app.sliders
                .iter()
                .find(|span| span.id == id)
                .map(|span| span.value)
        };
        assert_eq!(
            span(&app),
            Some(written(&app)),
            "the cell plays the written value"
        );

        app.drag_knob(0, rail, 20);
        assert_eq!(
            sent(&app).len(),
            1,
            "a move of a live number evaluates nothing"
        );
        assert!(
            !app.auto_evaluate_due,
            "nor does the typing pause after it, with auto evaluate on"
        );
        assert_eq!(span(&app), Some(written(&app)), "the cell follows the rail");
        assert!(app.editor().source().contains("seg(16)"));
    }

    /// A live number typed over and not evaluated stays out of the sound
    /// when another rail makes its number live: the reinstall hands each
    /// cell the value its rail last moved it to, not the typed text.
    #[test]
    fn a_number_typed_over_stays_out_when_another_goes_live() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).lpf(4000).gain(0.5)\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        let rail = Rect::new(0, 0, 24, 1);
        app.drag_knob(0, rail, 4);
        let at = |needle: &str| {
            let start = installed.find(needle).expect("the number");
            start..start + needle.len()
        };
        let (cutoff, gain) = (at("4000"), at("0.5"));
        let layout = |generation, cells: &[Range<usize>]| {
            rustel_runtime::ui_events::visual_layout_with_live_numbers(
                installed,
                Language::Strudel,
                generation,
                &as_written(cells),
            )
            .expect("layout")
        };
        // The reinstall was answered: the engine took it.
        app.worker.wait_until_taken();
        app.handle_control(StudioControlEvent::local_layout(layout(
            2,
            std::slice::from_ref(&cutoff),
        )));
        let id = live_number_id(cutoff.clone());
        let cell = |app: &App| {
            app.sliders
                .iter()
                .find(|span| span.id == id)
                .map(|span| span.value)
        };
        let moved = cell(&app).expect("the cutoff is live");

        // A key deletes a digit inside the written cutoff.
        let source = app.editor().source();
        let start = source.find("lpf(").expect("the call") + 4;
        app.editor_mut()
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(start + 1),
                    to: ByteOffset(start + 2),
                    text: String::new(),
                },
                HistoryMoment(2),
                &mut MemoryClipboard::default(),
            )
            .expect("the typed edit");
        let caret = app.editor().source().find("0.5").expect("the gain");
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(caret)))
            .expect("the caret on the gain");
        app.open_knobs_panel(true);
        app.drag_knob(0, rail, 20);
        assert!(
            !app.editor().source().contains("0.5"),
            "the gain rail wrote"
        );
        app.handle_control(StudioControlEvent::local_layout(layout(3, &[cutoff, gain])));
        assert_eq!(cell(&app), Some(moved), "the cutoff plays its rail's value");
    }

    /// A plugin option taken off at the far-left stop and put back is the
    /// playing score's number still: it moves live again, with no update.
    #[test]
    fn an_option_turned_off_and_on_moves_live_again() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).vsti(\"Diva\", { output: 0.25, cutoff: 0.5 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.25");
        app.ui_settings.auto_evaluate = false;
        let rail = Rect::new(0, 0, 24, 1);
        app.refresh_knobs(Rect::default());
        let at = app
            .knobs_rows
            .as_ref()
            .and_then(|rows| rows.knobs.iter().position(|knob| knob.label == "output"))
            .expect("the output rail");
        let output = installed.find("0.25").expect("the output");
        let cell = output..output + "0.25".len();
        let land = |app: &mut App, generation| {
            // The reinstall was answered: the engine took it.
            app.worker.wait_until_taken();
            app.inflight.clear();
            app.pending_evaluation = None;
            let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
                installed,
                Language::Strudel,
                generation,
                &as_written(std::slice::from_ref(&cell)),
            )
            .expect("layout");
            app.handle_control(StudioControlEvent::local_layout(layout));
        };

        app.drag_knob(at, rail, 20);
        assert_eq!(sent(&app).len(), 1, "the first move makes it live");
        land(&mut app, 2);

        app.drag_knob(at, rail, 0);
        assert!(!app.editor().source().contains("output"), "the off stop");
        app.drag_knob(at, rail, 12);
        assert!(app.editor().source().contains("output"), "back on");
        assert_eq!(
            sent(&app)
                .iter()
                .map(|text| text.as_ref())
                .collect::<Vec<_>>(),
            [installed],
            "the playing score goes again, the number live"
        );
        land(&mut app, 3);
        let before = sent(&app).len();
        app.drag_knob(at, rail, 16);
        assert_eq!(sent(&app).len(), before, "a move evaluates nothing");
        let id = live_number_id(cell);
        let written: f64 = {
            let source = app.editor().source();
            let start = source.find("output: ").expect("the entry") + "output: ".len();
            let end = start + source[start..].find([',', ' ']).expect("the end");
            source[start..end].parse().expect("a number")
        };
        assert_eq!(
            app.sliders
                .iter()
                .find(|span| span.id == id)
                .map(|span| span.value),
            Some(written),
            "the cell follows the rail"
        );
        app.refresh_knobs(Rect::default());
        assert!(!app.knobs_rows.as_ref().expect("the rails").knobs[at].waits);
    }

    /// A key a rail takes off and puts back leaves the live keys after it
    /// live: their cells follow the text the key put back.
    #[test]
    fn a_key_turned_off_and_on_keeps_the_next_key_live() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).vsti(\"Diva\", { output: 0.123456, cutoff: 0.5 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.5");
        app.ui_settings.auto_evaluate = false;
        let rail = Rect::new(0, 0, 24, 1);
        app.refresh_knobs(Rect::default());
        let position = |app: &App, label: &str| {
            app.knobs_rows
                .as_ref()
                .and_then(|rows| rows.knobs.iter().position(|knob| knob.label == label))
                .expect("the rail")
        };
        let (output, cutoff) = (position(&app, "output"), position(&app, "cutoff"));
        let cell = |key: &str| {
            let at = installed.find(key).expect("the key") + key.len();
            at..at + installed[at..].find([',', ' ']).expect("the end")
        };
        let land = |app: &mut App, generation, cells: &[Range<usize>]| {
            // The reinstall was answered: the engine took it.
            app.worker.wait_until_taken();
            app.inflight.clear();
            app.pending_evaluation = None;
            let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
                installed,
                Language::Strudel,
                generation,
                &as_written(cells),
            )
            .expect("layout");
            app.handle_control(StudioControlEvent::local_layout(layout));
        };

        app.drag_knob(cutoff, rail, 20);
        assert_eq!(sent(&app).len(), 1, "the first move makes cutoff live");
        land(&mut app, 2, &[cell("cutoff: ")]);
        app.drag_knob(output, rail, 0);
        assert!(!app.editor().source().contains("output"), "the off stop");
        app.drag_knob(output, rail, 12);
        assert!(app.editor().source().contains("output"), "back on");
        assert_eq!(sent(&app).len(), 1, "the playing score goes again");
        land(&mut app, 3, &[cell("output: "), cell("cutoff: ")]);
        assert!(
            !app.editor().source().contains("0.123456"),
            "the key comes back shorter, and the cells after it move"
        );

        let before = sent(&app).len();
        app.drag_knob(cutoff, rail, 4);
        assert_eq!(sent(&app).len(), before, "cutoff still moves live");
        app.refresh_knobs(Rect::default());
        assert!(!app.knobs_rows.as_ref().expect("the rails").knobs[cutoff].waits);
    }

    /// A function the engine patternifies takes a live number as a control
    /// does: `fast(2)` moves live, and `pg(0.8)` with the extensions, and
    /// so does the distortion of an `FX(soft(4.5))` stage, and an entry of
    /// a plugin's options. A function that takes its number as it is, or
    /// an entry it reads as written, keeps the write in the score.
    #[test]
    fn a_patternified_function_moves_live_and_a_plain_one_does_not() {
        for (source, number, live) in [
            #[cfg(feature = "extensions")]
            ("$: s(\"sine\").seg(4).pg(0.8)\n", "0.8", true),
            ("$: s(\"sine\").seg(4).fast(2)\n", "2", true),
            ("$: s(\"sine\").seg(4).ply(3)\n", "3", true),
            ("$: s(\"sine\").seg(4).FX(soft(4.5))\n", "4.5", true),
            ("$: s(\"sine\").seg(4).midi(\"out\", 3)\n", "3", false),
            (
                "$: s(\"sine\").seg(4).vsti(\"Diva\", { output: 0.111 })\n",
                "0.111",
                true,
            ),
            ("$: s(\"sine\").seg(4).set({ q: 0.2 })\n", "0.2", false),
        ] {
            let directory = tempfile::tempdir().expect("tempdir");
            let mut app = playing_with_an_unevaluated_edit(directory.path(), source, number);
            app.refresh_knobs(Rect::default());
            let at = app
                .knobs_rows
                .as_ref()
                .and_then(|rows| rows.knobs.iter().position(|knob| knob.state.is_some()));
            let Some(at) = at else {
                assert!(!live, "{source} has a rail");
                continue;
            };
            app.drag_knob(at, Rect::new(0, 0, 24, 1), 20);
            assert_ne!(app.editor().source(), source, "{source}: the rail wrote");
            assert_eq!(!sent(&app).is_empty(), live, "{source}");
        }
    }

    #[test]
    fn which_calls_take_a_live_number() {
        assert!(takes_a_live_number("lpf", true, 0));
        assert!(!takes_a_live_number("lpf", true, 1));
        assert!(takes_a_live_number("fast", false, 0));
        #[cfg(feature = "extensions")]
        assert!(takes_a_live_number("pg", false, 0), "an extension function");
        assert!(takes_a_live_number("euclid", false, 1));
        assert!(takes_a_live_number("fold", false, 0), "a waveshaper");
        assert!(
            !takes_a_live_number("fold", false, 1),
            "the engine reads no volume"
        );
        assert!(
            !takes_a_live_number("euclid", false, 2),
            "the pattern itself"
        );
        assert!(!takes_a_live_number("midi", false, 0));
        assert!(!takes_a_live_number("myOwnFunction", false, 0));
    }

    /// While the set plays, a rail whose number the playing score does
    /// not hold - typed since, not evaluated - waits for the update and
    /// says so. The cutoff the score plays moves live and does not wait.
    #[test]
    fn a_rail_the_playing_score_lacks_waits_for_the_update() {
        let directory = tempfile::tempdir().expect("tempdir");
        let waits = |number: &str| {
            let mut app = playing_with_an_unevaluated_edit(directory.path(), CUTOFF, number);
            app.ui_settings.auto_evaluate = false;
            app.refresh_knobs(Rect::default());
            app.knobs_rows.as_ref().expect("the rails").knobs[0].waits
        };
        assert!(waits("16"), "the seg typed since waits");
        assert!(!waits("4000"), "the playing cutoff moves live");
    }

    /// A rail moves live only what the playing score holds: a call renamed
    /// since, or an update whose layout has not landed, keeps the move in
    /// the score, and nothing is installed again.
    #[test]
    fn a_renamed_call_or_a_layout_still_due_keeps_the_write_in_the_score() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut app = playing_with_an_unevaluated_edit(directory.path(), CUTOFF, "4000");
        let call = app.editor().source().find("lpf").expect("the call");
        app.editor_mut()
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(call),
                    to: ByteOffset(call + 1),
                    text: "h".into(),
                },
                HistoryMoment(2),
                &mut MemoryClipboard::default(),
            )
            .expect("the rename");
        app.open_knobs_panel(true);
        app.drag_knob(0, Rect::new(0, 0, 24, 1), 4);
        assert!(!app.editor().source().contains("4000"), "the rail wrote");
        assert!(sent(&app).is_empty(), "hpf is not the playing lpf");

        let mut app = playing_with_an_unevaluated_edit(directory.path(), CUTOFF, "4000");
        app.layout_due = Some(u64::MAX);
        app.drag_knob(0, Rect::new(0, 0, 24, 1), 4);
        assert!(!app.editor().source().contains("4000"), "the rail wrote");
        assert!(sent(&app).is_empty(), "the newer score is not replaced");
    }

    /// A reinstall that lands with no cell for the number leaves it as
    /// written: the next move is an edit, which auto evaluate carries.
    #[test]
    fn a_number_the_reinstall_left_as_written_moves_as_an_edit() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = CUTOFF;
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        app.ui_settings.auto_evaluate = true;
        let rail = Rect::new(0, 0, 24, 1);
        app.drag_knob(0, rail, 4);
        // The reinstall was sent and answered, and its layout has no cell.
        app.pending_evaluation = None;
        app.inflight.clear();
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &[],
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));
        app.drag_knob(0, rail, 20);
        assert!(app.live_numbers_now(app.scenes.current().id).is_empty());
        let sent = sent(&app);
        assert_eq!(sent.len(), 1, "the edit is evaluated");
        assert!(sent[0].contains("seg(16)"), "as any edit is");
    }

    #[test]
    fn a_name_the_score_defines_is_its_own() {
        assert!(defined_in("const seg = (n, p) => p; seg(4, x)", "seg"));
        assert!(defined_in("function fast(n) {}", "fast"));
        assert!(defined_in("register('pg', (x, pat) => pat)", "pg"));
        assert!(defined_in("const { fast } = lib; fast(2, x)", "fast"));
        assert!(!defined_in("$: s(\"bd\").seg(4)", "seg"));
        assert!(!defined_in("const segment = 4; s(\"bd\").seg(4)", "seg"));
        assert!(!defined_in(
            "$: s(\"bd\").set({ lpf: 800 }).lpf(400)",
            "lpf"
        ));
        assert!(!defined_in("$: s(\"fast bd\").fast(2)", "fast"));
        assert!(!defined_in("$: s(\"go fast now\").fast(2)", "fast"));
        assert!(!defined_in("$: s(\"x\").lpf(800) // lpf sweep", "lpf"));
        assert!(!defined_in(
            "// register('fast', f)\n$: s(\"bd\").fast(2)",
            "fast"
        ));
        assert!(!defined_in(
            "myregister('fast', f); $: s(\"bd\").fast(2)",
            "fast"
        ));
    }

    /// A stopped set has no score to move: the rail writes the score, and
    /// nothing is installed.
    #[test]
    fn a_stopped_set_keeps_the_write_in_the_score() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut app = playing_with_an_unevaluated_edit(directory.path(), CUTOFF, "4000");
        app.snapshot = Some(sounding(false, false));
        app.drag_knob(0, Rect::new(0, 0, 24, 1), 4);
        assert!(!app.editor().source().contains("4000"));
        assert!(sent(&app).is_empty());
        assert!(app.live_numbers.is_empty());
    }

    /// Moving one parameter live in a multi-parameter call (such as a VST
    /// options object) keeps every later parameter in that call live.
    #[test]
    fn moving_a_plugin_option_keeps_later_options_live() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).vsti(\"Diva\", { output: 0.25, cutoff: 0.5 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.25");
        app.ui_settings.auto_evaluate = false;
        let rail = Rect::new(0, 0, 24, 1);
        app.refresh_knobs(Rect::default());
        let rows = app.knobs_rows.as_ref().expect("knobs");
        let output_row = rows
            .knobs
            .iter()
            .position(|knob| knob.label == "output")
            .expect("output knob");
        let cutoff_row = rows
            .knobs
            .iter()
            .position(|knob| knob.label == "cutoff")
            .expect("cutoff knob");

        // Move the first option live and let its layout land.
        app.drag_knob(output_row, rail, 20);
        let at = |needle: &str| {
            let start = installed.find(needle).expect("literal");
            start..start + needle.len()
        };
        let (output_cell, cutoff_cell) = (at("0.25"), at("0.5"));
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&output_cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        // The second option must stay live (not marked waiting) and move live.
        app.refresh_knobs(Rect::default());
        assert!(
            !app.knobs_rows.as_ref().expect("knobs").knobs[cutoff_row].waits,
            "later option in the same call must remain live"
        );
        app.drag_knob(cutoff_row, rail, 4);
        assert_eq!(
            sent(&app)
                .iter()
                .map(|source| source.as_ref())
                .collect::<Vec<_>>(),
            [installed],
            "dragging the second option reinstalls the playing score with a live cell"
        );
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            3,
            &as_written(&[output_cell, cutoff_cell.clone()]),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));
        let cutoff_id = live_number_id(cutoff_cell);
        assert!(
            app.sliders.iter().any(|span| span.id == cutoff_id),
            "cutoff became a live cell"
        );
    }

    /// Undoing a moved live number back to the evaluated text is not redundant:
    /// the engine still plays the moved cell value until re-evaluated.
    #[test]
    fn undoing_a_moved_live_number_is_not_redundant_on_evaluate() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (mut app, scene, _) =
            build_app(directory.path(), "$: s(\"sawtooth\").lpf(4000)\n", None);
        let installed = app.editor().source();
        app.evaluation_revisions.remember(
            source_revision(&installed),
            app.editor().revision(),
            Arc::from(installed.as_str()),
            scene,
            None,
        );
        let layout = rustel_runtime::ui_events::visual_layout(&installed, 1).expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));
        app.snapshot = Some(sounding(true, false));
        let caret = app.editor().source().find("4000").expect("cutoff");
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(caret)))
            .expect("caret");
        app.open_knobs_panel(true);

        let rail = Rect::new(0, 0, 24, 1);
        app.drag_knob(0, rail, 4);
        let start = installed.find("4000").expect("4000");
        let cell = start..start + 4;
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            &installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        // Undo returns the buffer to `lpf(4000)` while the engine plays the moved value.
        app.editor_mut()
            .dispatch(
                Command::Undo,
                HistoryMoment(2),
                &mut MemoryClipboard::default(),
            )
            .expect("undo");
        let reverted = app.editor().source();
        assert_eq!(reverted, installed);
        assert!(
            !app.install_would_be_redundant(scene, &reverted),
            "re-evaluating after undoing a moved live number must not be skipped"
        );
    }

    /// Rebuilding slider spans after an earlier literal changed length must
    /// follow existing spans first so later live numbers keep their true byte
    /// offsets instead of keeping stale pre-edit ranges.
    #[test]
    fn rebuilding_spans_follows_length_changing_edits_before_layout() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).vst(\"ott\", { gainl: 0.372, depth: 0.61 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.61");
        app.ui_settings.auto_evaluate = false;
        let rail = Rect::new(0, 0, 24, 1);
        app.refresh_knobs(Rect::default());
        let row_of = |app: &App, label: &str| {
            app.knobs_rows
                .as_ref()
                .and_then(|rows| rows.knobs.iter().position(|knob| knob.label == label))
                .expect("the rail")
        };
        let gainl_row = row_of(&app, "gainl");
        let depth_row = row_of(&app, "depth");
        let cell = |needle: &str| {
            let start = installed.find(needle).expect("literal");
            start..start + needle.len()
        };
        let (gainl_cell, depth_cell) = (cell("0.372"), cell("0.61"));

        // Make `depth` live and land its layout.
        app.drag_knob(depth_row, rail, 16);
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&depth_cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        // Now move `gainl` to a different byte length (`0.372` -> `1`, 4 bytes
        // shorter), shifting `depth` left before `gainl` has a slider span.
        app.drag_knob(gainl_row, rail, 23);
        let after_gainl = app.editor().source();
        assert!(
            after_gainl.contains("gainl: 1,"),
            "gainl shrank to a 1-byte literal: {after_gainl}"
        );
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            3,
            &as_written(&[gainl_cell, depth_cell.clone()]),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        // `depth`'s slider span must point at the shifted literal in the current
        // text, not the stale pre-edit byte offset.
        let depth_id = live_number_id(depth_cell);
        let depth_span = app
            .sliders
            .iter()
            .find(|span| span.id == depth_id)
            .expect("depth span");
        let depth_text = &after_gainl[depth_span.from..depth_span.to];
        assert!(
            depth_text.parse::<f64>().is_ok(),
            "depth span must cover its shifted numeric literal, got {depth_text:?} in {after_gainl}"
        );
        let before_sent = sent(&app).len();
        app.drag_knob(depth_row, rail, 8);
        assert_eq!(
            sent(&app).len(),
            before_sent,
            "depth still moves live with no reinstall"
        );
        app.refresh_knobs(Rect::default());
        assert!(!app.knobs_rows.as_ref().expect("rows").knobs[depth_row].waits);
    }

    /// Dragging a second knob while the first knob's live-number reinstall is
    /// still in flight keeps both knobs live instead of demoting the second to
    /// a waiting edit.
    #[test]
    fn rapidly_dragging_a_second_knob_before_the_first_reinstall_lands_keeps_both_live() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = "$: s(\"sine\").seg(4).vst(\"ott\", { gainl: 0.372, depth: 0.61 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.61");
        app.ui_settings.auto_evaluate = false;
        let rail = Rect::new(0, 0, 24, 1);
        app.refresh_knobs(Rect::default());
        let row_of = |app: &App, label: &str| {
            app.knobs_rows
                .as_ref()
                .and_then(|rows| rows.knobs.iter().position(|knob| knob.label == label))
                .expect("the rail")
        };
        let gainl_row = row_of(&app, "gainl");
        let depth_row = row_of(&app, "depth");
        let cell = |needle: &str| {
            let start = installed.find(needle).expect("literal");
            start..start + needle.len()
        };
        let (gainl_cell, depth_cell) = (cell("0.372"), cell("0.61"));

        // Drag `depth` first; its reinstall is in flight (not landed yet).
        app.drag_knob(depth_row, rail, 16);
        assert!(app.live_reinstall_on_its_way());
        app.refresh_knobs(Rect::default());
        assert!(
            !app.knobs_rows.as_ref().expect("rows").knobs[gainl_row].waits,
            "sibling knob stays live while a live reinstall is in flight"
        );

        // Immediately drag `gainl` before `depth`'s layout lands.
        app.drag_knob(gainl_row, rail, 10);
        let scene = app.scenes.current().id;
        assert_eq!(
            app.live_numbers_now(scene).len(),
            2,
            "both knobs stay registered as live"
        );

        // Even if the first reinstall's layout (with only `depth`) lands while
        // the second reinstall is still inflight, dragging `gainl` does not drop it.
        let layout_first = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&depth_cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout_first));
        app.drag_knob(gainl_row, rail, 14);
        assert_eq!(
            app.live_numbers_now(scene).len(),
            2,
            "gainl is kept while its own reinstall is still pending"
        );

        // Once the second reinstall lands with both cells, both are live spans.
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout_both = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            3,
            &as_written(&[gainl_cell.clone(), depth_cell.clone()]),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout_both));
        let gainl_id = live_number_id(gainl_cell);
        let depth_id = live_number_id(depth_cell);
        assert!(app.sliders.iter().any(|s| s.id == gainl_id));
        assert!(app.sliders.iter().any(|s| s.id == depth_id));
        app.refresh_knobs(Rect::default());
        let knobs = &app.knobs_rows.as_ref().expect("rows").knobs;
        assert!(!knobs[gainl_row].waits);
        assert!(!knobs[depth_row].waits);
    }

    /// An unevaluated edit to one sibling entry in a plugin options object
    /// leaves untouched later entries live, while renaming the plugin marks
    /// every entry waiting.
    #[test]
    fn an_unevaluated_sibling_edit_in_a_plugin_object_keeps_other_options_live() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed =
            "$: s(\"sine\").seg(4).vst(\"ott\", { gainl: 0.372, threshh: 0.496, depth: 0.348 })\n";
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "0.348");
        app.ui_settings.auto_evaluate = false;
        // Manually edit `gainl` without evaluating.
        let gainl_at = app.editor().source().find("0.372").expect("gainl");
        app.editor_mut()
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(gainl_at),
                    to: ByteOffset(gainl_at + "0.372".len()),
                    text: "0.9".into(),
                },
                HistoryMoment(2),
                &mut MemoryClipboard::default(),
            )
            .expect("sibling edit");
        let caret = app.editor().source().find("0.348").expect("depth");
        app.editor_mut()
            .set_selection(Selection::caret(ByteOffset(caret)))
            .expect("caret");
        app.open_knobs_panel(true);
        app.refresh_knobs(Rect::default());
        let rows = app.knobs_rows.as_ref().expect("rows");
        let waits_of = |label: &str| {
            rows.knobs
                .iter()
                .find(|knob| knob.label == label)
                .expect("knob")
                .waits
        };
        assert!(waits_of("gainl"), "the manually edited entry waits");
        assert!(!waits_of("threshh"), "untouched sibling stays live");
        assert!(!waits_of("depth"), "untouched later sibling stays live");

        // Dragging `depth` moves it live via `installed`, keeping `gainl: 0.9` unevaluated.
        let depth_row = rows
            .knobs
            .iter()
            .position(|knob| knob.label == "depth")
            .expect("depth");
        app.drag_knob(depth_row, Rect::new(0, 0, 24, 1), 18);
        assert_eq!(
            sent(&app)
                .iter()
                .map(|source| source.as_ref())
                .collect::<Vec<_>>(),
            [installed]
        );
        assert!(app.editor().source().contains("gainl: 0.9"));

        // Renaming the plugin invalidates untouched entries in that call.
        let ott = app.editor().source().find("ott").expect("plugin name");
        app.editor_mut()
            .dispatch(
                Command::ReplaceRange {
                    from: ByteOffset(ott),
                    to: ByteOffset(ott + 3),
                    text: "diva".into(),
                },
                HistoryMoment(3),
                &mut MemoryClipboard::default(),
            )
            .expect("rename plugin");
        app.refresh_knobs(Rect::default());
        let rows = app.knobs_rows.as_ref().expect("rows");
        assert!(
            rows.knobs
                .iter()
                .find(|knob| knob.label == "threshh")
                .expect("threshh")
                .waits,
            "renaming the plugin makes its entries wait"
        );
    }

    /// A queued score update that fails leaves existing live numbers intact,
    /// while one that lands adopts the new cell id and preserves any drag made
    /// while it was armed.
    #[test]
    fn queued_update_failure_preserves_live_numbers_and_landing_keeps_countdown_drags() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = CUTOFF;
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        app.ui_settings.auto_evaluate = false;
        let scene = app.scenes.current().id;
        let rail = Rect::new(0, 0, 24, 1);

        // Make cutoff live in `installed`.
        app.drag_knob(0, rail, 4);
        let cutoff = installed.find("4000").expect("cutoff");
        let cell_v1 = cutoff..cutoff + 4;
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout_v1 = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&cell_v1)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout_v1));
        let id_v1 = live_number_id(cell_v1);
        assert_eq!(app.live_numbers_now(scene)[0].id, id_v1);

        // Queue a quantised update for the newer score (`seg(16)`, shifted cutoff).
        let source_v2: Arc<str> = Arc::from(app.editor().source());
        let rev_v2 = app.editor().revision();
        app.next_evaluation = LaunchRequest {
            launch: Launch::Quantised { unit_cycles: 0.5 },
            ..LaunchRequest::default()
        };
        app.queue_evaluation_for(scene, rev_v2, Arc::clone(&source_v2), true);
        let req_id = app
            .inflight
            .keys()
            .copied()
            .next()
            .or_else(|| app.pending_evaluation.as_ref().map(|p| p.request_id))
            .expect("queued");

        // Cancel that update: `cutoff` must still carry `id_v1`.
        app.handle_evaluation(EvaluationOutcome {
            request_id: req_id,
            editor_revision: rev_v2.0,
            result: Err(crate::EngineFailure {
                kind: "cancelled".into(),
                message: "launch was superseded".into(),
                recoverable: true,
                playback_stopped: false,
            }),
        });
        assert_eq!(
            app.live_numbers_now(scene)[0].id,
            id_v1,
            "cancelled update leaves playing live-number id intact"
        );

        // Queue again, drag cutoff during the countdown, then land `v2`.
        app.next_evaluation = LaunchRequest {
            launch: Launch::Quantised { unit_cycles: 0.5 },
            ..LaunchRequest::default()
        };
        app.queue_evaluation_for(scene, rev_v2, Arc::clone(&source_v2), true);
        app.drag_knob(0, rail, 20);
        let countdown_written: f64 = {
            let src = app.editor().source();
            let start = src.find("lpf(").expect("lpf") + 4;
            let end = start + src[start..].find(')').expect("paren");
            src[start..end].parse().expect("number")
        };

        let v2_start = source_v2.find("lpf(").expect("lpf") + 4;
        let v2_end = v2_start + source_v2[v2_start..].find(')').expect("paren");
        let cell_v2 = v2_start..v2_end;
        app.inflight.clear();
        app.pending_evaluation = None;
        app.launch_arming.disarm();
        let layout_v2 = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            &source_v2,
            Language::Strudel,
            3,
            &as_written(std::slice::from_ref(&cell_v2)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout_v2));

        let id_v2 = live_number_id(cell_v2);
        assert_eq!(
            app.live_numbers_now(scene)[0].id,
            id_v2,
            "landed update adopts the new cell id"
        );
        let span_v2 = app
            .sliders
            .iter()
            .find(|span| span.id == id_v2)
            .expect("new span");
        assert_eq!(
            span_v2.value, countdown_written,
            "drag performed during the quantised countdown is handed to the new generation"
        );
    }

    /// Live numbers and audible slider spans keep their revisions pinned in the
    /// edit trail, so more than 256 unrelated edits do not fold them away.
    #[test]
    fn live_numbers_survive_more_than_256_unrelated_edits() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = CUTOFF;
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        let scene = app.scenes.current().id;
        let rail = Rect::new(0, 0, 24, 1);

        app.drag_knob(0, rail, 4);
        let cutoff = installed.find("4000").expect("cutoff");
        let cell = cutoff..cutoff + 4;
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &as_written(std::slice::from_ref(&cell)),
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        // Make 300 edits before `lpf(...)` without touching `live_numbers`.
        for step in 0..300_u64 {
            app.editor_mut()
                .dispatch(
                    Command::ReplaceRange {
                        from: ByteOffset(0),
                        to: ByteOffset(0),
                        text: " ".into(),
                    },
                    HistoryMoment(10 + step),
                    &mut MemoryClipboard::default(),
                )
                .expect("unrelated edit");
        }
        assert_eq!(
            app.live_numbers_now(scene).len(),
            1,
            "live number survives >256 edits"
        );
        app.follow_slider_spans();
        assert_eq!(app.sliders.len(), 1, "slider span survives >256 edits");
    }

    /// When a live-number reinstall seeds the new cell with the rail's moved
    /// value directly, `span.value == moved` on landing; `sync_live_numbers`
    /// still arms `slider_tape_due` so the settled move reaches the tape.
    #[test]
    fn first_live_knob_move_arms_tape_when_reinstall_seeds_moved_value() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installed = CUTOFF;
        let mut app = playing_with_an_unevaluated_edit(directory.path(), installed, "4000");
        let scene = app.scenes.current().id;
        let rail = Rect::new(0, 0, 24, 1);

        app.drag_knob(0, rail, 4);
        let moved = app.live_numbers_now(scene)[0]
            .moved
            .expect("the rail recorded the move");
        assert!(app.slider_tape_due.is_none());

        let cutoff = installed.find("4000").expect("cutoff");
        let cell = cutoff..cutoff + 4;
        app.worker.wait_until_taken();
        app.inflight.clear();
        app.pending_evaluation = None;
        let layout = rustel_runtime::ui_events::visual_layout_with_live_numbers(
            installed,
            Language::Strudel,
            2,
            &[EngineLiveNumber {
                literal: cell,
                value: Some(moved),
            }],
        )
        .expect("layout");
        app.handle_control(StudioControlEvent::local_layout(layout));

        assert!(
            app.slider_tape_due.is_some(),
            "first live knob move arms the tape even when the layout starts at the moved value"
        );
    }
}
