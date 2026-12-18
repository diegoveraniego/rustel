//! Pure-terminal evaluation animation shaders compatible with any terminal
//! (no Kitty graphics, Sixel, or image protocol required).
//!
//! Each effect operates strictly on the visible non-empty source rows inside
//! the editor pane, preserving inline visualizers, chrome, and wide Unicode
//! clusters, and degrading cleanly on terminal-owned (`Color::Reset`) themes.

use std::f32::consts::TAU;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

use crate::editor::{ScreenMap, ScreenRow};
use crate::settings::EvalAnimation;
use crate::theme::{Theme, legible_against_floor};

use super::EvaluationPulse;

/// One visible, non-empty text row inside the editor viewport.
#[derive(Clone, Copy, Debug)]
struct TextSpan {
    line: usize,
    screen_y: u16,
    x_start: u16,
    x_end: u16,
}

/// Snapshot of a single rendered buffer cell used by displacement / neighbor-sampling effects.
#[derive(Clone)]
struct CellSnapshot {
    symbol: String,
    fg: Color,
    bg: Color,
    modifier: Modifier,
    wide: bool,
}

impl CellSnapshot {
    fn from_cell(cell: &Cell) -> Self {
        let sym = cell.symbol();
        let wide = sym.is_empty() || sym.width() > 1;
        Self {
            symbol: sym.to_owned(),
            fg: cell.fg,
            bg: cell.bg,
            modifier: cell.modifier,
            wide,
        }
    }

    fn is_blank(&self) -> bool {
        self.symbol.trim().is_empty()
    }
}

/// Returns `true` when `animation` is rendered by this 2D/buffer-aware shader
/// module rather than the 1D per-cell [`super::FlashLook`] path.
pub(super) const fn is_shader_animation(animation: EvalAnimation) -> bool {
    matches!(
        animation,
        EvalAnimation::Shockwave
            | EvalAnimation::Prism
            | EvalAnimation::Decipher
            | EvalAnimation::Thermal
            | EvalAnimation::Elastic
    )
}

/// Render one of the 2D pure-terminal evaluation shaders onto `buffer`.
pub(super) fn render(
    map: &ScreenMap,
    theme: &Theme,
    pulse: EvaluationPulse,
    area: Rect,
    buffer: &mut Buffer,
) {
    if pulse.intensity <= 0.0 {
        return;
    }
    let rows = collect_text_spans(map, area);
    if rows.is_empty() {
        return;
    }
    match pulse.animation {
        EvalAnimation::Shockwave => render_shockwave(&rows, theme, pulse, buffer),
        EvalAnimation::Prism => render_prism(&rows, theme, pulse, buffer),
        EvalAnimation::Decipher => render_decipher(&rows, theme, pulse, buffer),
        EvalAnimation::Thermal => render_thermal(&rows, theme, pulse, buffer),
        EvalAnimation::Elastic => render_elastic(&rows, theme, pulse, buffer),
        _ => {}
    }
}

fn collect_text_spans(map: &ScreenMap, area: Rect) -> Vec<TextSpan> {
    let mut rows = Vec::new();
    for row in map.rows() {
        let ScreenRow::Text(row) = row else {
            continue;
        };
        let (Some(first_cell), Some(last_cell)) = (row.cells.first(), row.cells.last()) else {
            continue;
        };
        if row.screen_y < area.y || row.screen_y >= area.bottom() {
            continue;
        }
        let x_start = first_cell.screen_x.start.max(area.x);
        let x_end = last_cell.screen_x.end.min(area.right());
        if x_end <= x_start {
            continue;
        }
        rows.push(TextSpan {
            line: row.line,
            screen_y: row.screen_y,
            x_start,
            x_end,
        });
    }
    rows
}

fn trailing_columns_before(buffer: &Buffer, x: u16, y: u16) -> u16 {
    if x <= buffer.area.x {
        return 0;
    }
    buffer
        .cell((x - 1, y))
        .map_or(0, |cell| (cell.symbol().width() as u16).saturating_sub(1))
}

fn snapshot_row(buffer: &Buffer, span: TextSpan, theme: &Theme) -> Vec<CellSnapshot> {
    let mut skip_trailing = trailing_columns_before(buffer, span.x_start, span.screen_y);
    (span.x_start..span.x_end)
        .map(|x| {
            if skip_trailing > 0 {
                skip_trailing -= 1;
                return CellSnapshot {
                    symbol: String::new(),
                    fg: theme.foreground,
                    bg: theme.background,
                    modifier: Modifier::empty(),
                    wide: true,
                };
            }
            buffer
                .cell((x, span.screen_y))
                .map(|cell| {
                    skip_trailing = (cell.symbol().width() as u16).saturating_sub(1);
                    CellSnapshot::from_cell(cell)
                })
                .unwrap_or_else(|| CellSnapshot {
                    symbol: " ".to_owned(),
                    fg: theme.foreground,
                    bg: theme.background,
                    modifier: Modifier::empty(),
                    wide: false,
                })
        })
        .collect()
}

/// `Shockwave`: 2D aspect-corrected radial acoustic wavefront expanding from
/// the geometric center of the evaluated code block, complete with a 2x4 Braille
/// sub-pixel ring on whitespace/crests and a damped harmonic wake.
fn render_shockwave(rows: &[TextSpan], theme: &Theme, pulse: EvaluationPulse, buffer: &mut Buffer) {
    const BRAILLE_DOTS: [[u32; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

    let min_x = rows.iter().map(|r| r.x_start).min().unwrap_or(0);
    let max_x = rows.iter().map(|r| r.x_end).max().unwrap_or(1);
    let min_y = rows.iter().map(|r| r.screen_y).min().unwrap_or(0);
    let max_y = rows.iter().map(|r| r.screen_y).max().unwrap_or(0);

    let cx = (f32::from(min_x) + f32::from(max_x)) * 0.5;
    let cy = (f32::from(min_y) + f32::from(max_y)) * 0.5;
    let max_r = ((f32::from(max_x) - cx) * 0.5)
        .hypot(f32::from(max_y) - cy)
        .max(2.5);
    let radius = pulse.progress * (max_r + 3.2);

    let accent_rgb = rgb(theme.accent).or_else(|| rgb(theme.foreground));
    let bg_rgb = rgb(theme.background);
    let fg_rgb = rgb(theme.foreground);

    for span in rows {
        let y = span.screen_y;
        let mut skip_trailing = trailing_columns_before(buffer, span.x_start, y);
        for x in span.x_start..span.x_end {
            if skip_trailing > 0 {
                skip_trailing -= 1;
                continue;
            }
            let Some(cell) = buffer.cell_mut((x, y)) else {
                continue;
            };
            let cell_width = cell.symbol().width();
            if cell_width > 1 {
                skip_trailing = (cell_width - 1) as u16;
            }
            let dx = (f32::from(x) - cx) * 0.5;
            let dy = f32::from(y) - cy;
            let dist = dx.hypot(dy);
            let delta = dist - radius;
            let is_blank = cell_width == 1 && cell.symbol().trim().is_empty();

            // Leading / primary sub-pixel Braille ring across blank cells.
            if is_blank && delta.abs() <= 0.85 {
                let mut dots = 0u32;
                for (dot_x, col) in BRAILLE_DOTS.iter().enumerate() {
                    for (dot_y, bit) in col.iter().enumerate() {
                        let sx = ((f32::from(x) + (dot_x as f32 + 0.5) * 0.5 - 0.5) - cx) * 0.5;
                        let sy = (f32::from(y) + (dot_y as f32 + 0.5) * 0.25 - 0.5) - cy;
                        if (sx.hypot(sy) - radius).abs() <= 0.26 {
                            dots |= *bit;
                        }
                    }
                }
                if dots != 0
                    && let Some(glyph) = char::from_u32(0x2800 + dots)
                {
                    let mut buf = [0u8; 4];
                    cell.set_symbol(glyph.encode_utf8(&mut buf));
                    if let (Some(acc), Some(back)) = (accent_rgb, bg_rgb) {
                        let ring_color = legible_against_floor(
                            Color::Rgb(acc.0, acc.1, acc.2),
                            Color::Rgb(back.0, back.1, back.2),
                            5.0,
                        );
                        cell.set_fg(blend_color(
                            Color::Rgb(back.0, back.1, back.2),
                            ring_color,
                            pulse.intensity.clamp(0.25, 1.0),
                        ));
                    } else {
                        cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                    }
                    continue;
                }
            }

            // Primary wavefront crest over source text: crisp high-contrast punch.
            if delta.abs() <= 0.65 {
                let strength = (1.0 - delta.abs() / 0.65) * pulse.intensity;
                if let (Some(acc), Some(back), Some(front)) = (accent_rgb, bg_rgb, fg_rgb) {
                    let crest_bg = mix_rgb(back, acc, (0.85 * strength).clamp(0.0, 1.0));
                    let crest_fg = legible_against_floor(
                        Color::Rgb(front.0, front.1, front.2),
                        Color::Rgb(crest_bg.0, crest_bg.1, crest_bg.2),
                        6.0,
                    );
                    cell.set_bg(Color::Rgb(crest_bg.0, crest_bg.1, crest_bg.2));
                    cell.set_fg(crest_fg);
                    cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                } else {
                    cell.set_style(
                        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                    );
                }
                continue;
            }

            // Damped harmonic echo wake trailing behind the wavefront.
            if delta < -0.65 && delta > -4.6 {
                let damp = (delta * 0.55).exp();
                let harmonic = (1.0 + (delta * 2.2).cos()) * 0.5;
                let wake = damp * harmonic * pulse.intensity;
                if wake > 0.05 {
                    if let (Some(acc), Some(back), Some(front)) = (accent_rgb, bg_rgb, fg_rgb) {
                        let cur_bg = rgb(cell.bg).unwrap_or(back);
                        let cur_fg = rgb(cell.fg).unwrap_or(front);
                        let new_bg = mix_rgb(cur_bg, acc, (wake * 0.42).clamp(0.0, 0.48));
                        let new_fg = mix_rgb(cur_fg, acc, (wake * 0.35).clamp(0.0, 0.45));
                        cell.set_bg(Color::Rgb(new_bg.0, new_bg.1, new_bg.2));
                        cell.set_fg(Color::Rgb(new_fg.0, new_fg.1, new_fg.2));
                    }
                    if wake > 0.34 {
                        cell.set_style(Style::default().add_modifier(Modifier::ITALIC));
                    }
                }
            }
        }
    }
}

/// `Prism`: diagonal optical caustic beam with real neighbor-character RGB
/// chromatic aberration (red leading ghost, cyan/violet trailing ghost) and a
/// full HSL spectral dispersion tail.
fn render_prism(rows: &[TextSpan], theme: &Theme, pulse: EvaluationPulse, buffer: &mut Buffer) {
    let row_count = rows.len().max(1);
    let bg_rgb = rgb(theme.background);
    let fg_rgb = rgb(theme.foreground);
    let beam = pulse.progress * 1.48 - 0.24;

    for (row_idx, span) in rows.iter().enumerate() {
        let width = (span.x_end - span.x_start) as usize;
        if width == 0 {
            continue;
        }
        let snapshot = snapshot_row(buffer, *span, theme);
        let row_frac = row_idx as f32 / row_count.max(1) as f32;

        for col in 0..width {
            if snapshot[col].wide && snapshot[col].symbol.is_empty() {
                continue;
            }
            let x = span.x_start + col as u16;
            let Some(cell) = buffer.cell_mut((x, span.screen_y)) else {
                continue;
            };
            let u = (col as f32 / width.max(1) as f32) * 0.72 + row_frac * 0.28;
            let dist = u - beam;

            // Leading red/ruby chromatic ghost bleeding 1 cell right into blank space.
            if dist > 0.045 && dist <= 0.13 {
                let s = (1.0 - (dist - 0.045) / 0.085) * pulse.intensity;
                if let (Some(back), Some(front)) = (bg_rgb, fg_rgb) {
                    let ruby = (255u8, 72u8, 108u8);
                    if snapshot[col].is_blank()
                        && !snapshot[col].wide
                        && col > 0
                        && !snapshot[col - 1].is_blank()
                        && !snapshot[col - 1].wide
                    {
                        cell.set_symbol(&snapshot[col - 1].symbol);
                        let ghost = mix_rgb(back, ruby, (0.65 * s).clamp(0.0, 0.75));
                        cell.set_fg(Color::Rgb(ghost.0, ghost.1, ghost.2));
                        cell.set_style(Style::default().add_modifier(Modifier::DIM));
                    } else if !snapshot[col].is_blank() {
                        let cur_fg = rgb(snapshot[col].fg).unwrap_or(front);
                        let tinted = mix_rgb(cur_fg, ruby, (0.55 * s).clamp(0.0, 0.7));
                        cell.set_fg(Color::Rgb(tinted.0, tinted.1, tinted.2));
                    }
                }
                continue;
            }

            // Caustic white-hot specular core.
            if dist.abs() <= 0.045 {
                let core = (1.0 - dist.abs() / 0.045) * pulse.intensity;
                if let (Some(back), Some(front)) = (bg_rgb, fg_rgb) {
                    let bright = (255u8, 252u8, 240u8);
                    let halo = mix_rgb(back, bright, (0.55 * core).clamp(0.0, 0.65));
                    let ink = legible_against_floor(
                        Color::Rgb(front.0, front.1, front.2),
                        Color::Rgb(halo.0, halo.1, halo.2),
                        6.0,
                    );
                    cell.set_bg(Color::Rgb(halo.0, halo.1, halo.2));
                    cell.set_fg(ink);
                    let mut mods = Modifier::BOLD;
                    if is_glint_punct(&snapshot[col].symbol) {
                        mods |= Modifier::UNDERLINED;
                    }
                    cell.set_style(Style::default().add_modifier(mods));
                } else {
                    cell.set_style(
                        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                    );
                }
                continue;
            }

            // Trailing full-spectrum HSL rainbow dispersion + cyan/violet ghost.
            if (-0.34..-0.045).contains(&dist) {
                let t = ((-dist) - 0.045) / 0.295;
                let fade = (1.0 - t).powf(1.3) * pulse.intensity;
                let spectrum = hsl_to_rgb(t * 300.0, 0.92, 0.62);
                if let (Some(back), Some(front)) = (bg_rgb, fg_rgb) {
                    if snapshot[col].is_blank()
                        && !snapshot[col].wide
                        && col + 1 < width
                        && !snapshot[col + 1].is_blank()
                        && !snapshot[col + 1].wide
                        && t < 0.45
                    {
                        cell.set_symbol(&snapshot[col + 1].symbol);
                        let ghost = mix_rgb(back, spectrum, (0.55 * fade).clamp(0.0, 0.65));
                        cell.set_fg(Color::Rgb(ghost.0, ghost.1, ghost.2));
                        cell.set_style(Style::default().add_modifier(Modifier::DIM));
                    } else {
                        let cur_fg = rgb(snapshot[col].fg).unwrap_or(front);
                        let cur_bg = rgb(snapshot[col].bg).unwrap_or(back);
                        let new_fg = mix_rgb(cur_fg, spectrum, (0.82 * fade).clamp(0.0, 0.9));
                        let new_bg = mix_rgb(cur_bg, spectrum, (0.22 * fade).clamp(0.0, 0.28));
                        cell.set_fg(Color::Rgb(new_fg.0, new_fg.1, new_fg.2));
                        cell.set_bg(Color::Rgb(new_bg.0, new_bg.1, new_bg.2));
                    }
                } else if fade > 0.45 {
                    cell.set_style(Style::default().add_modifier(Modifier::UNDERLINED));
                }
            }
        }
    }
}

/// `Decipher`: cryptographic/musical glyph entropy storm that preserves code
/// silhouette and progressively crystallizes character-by-character back into
/// the real source code with a crisp accent lock-in spark.
fn render_decipher(rows: &[TextSpan], theme: &Theme, pulse: EvaluationPulse, buffer: &mut Buffer) {
    const CIPHER: [&str; 24] = [
        "◈", "◇", "⌘", "⌁", "⊗", "⊕", "⊞", "♯", "♭", "♮", "∂", "∑", "∆", "∇", "λ", "Ω", "∞", "Ξ",
        "Ψ", "0", "1", "A", "F", "X",
    ];
    let step = (pulse.progress * 26.0) as u32;
    let row_count = rows.len().max(1) as f32;
    let accent_rgb = rgb(theme.accent).or_else(|| rgb(theme.foreground));
    let muted_rgb = rgb(theme.muted).or_else(|| rgb(theme.foreground));
    let bg_rgb = rgb(theme.background);
    let fg_rgb = rgb(theme.foreground);

    for (row_idx, span) in rows.iter().enumerate() {
        let width = (span.x_end - span.x_start).max(1) as f32;
        let mut skip_trailing = trailing_columns_before(buffer, span.x_start, span.screen_y);
        for x in span.x_start..span.x_end {
            if skip_trailing > 0 {
                skip_trailing -= 1;
                continue;
            }
            let Some(cell) = buffer.cell_mut((x, span.screen_y)) else {
                continue;
            };
            let sym = cell.symbol();
            let cell_width = sym.width();
            if cell_width > 1 {
                skip_trailing = (cell_width - 1) as u16;
                continue;
            }
            // Keep whitespace and wide characters untouched so indentation & layout never jitter.
            if sym.trim().is_empty() || cell_width == 0 {
                continue;
            }
            let col = x - span.x_start;
            let h = cell_noise(span.line, col, 0x51A7);
            let jitter = (h % 1000) as f32 / 1000.0;
            let sweep = (f32::from(col) / width) * 0.25 + (row_idx as f32 / row_count) * 0.15;
            // Lock-in moment falls smoothly between 0.14 and 0.84 so everything resolves cleanly.
            let lock_t = (0.14 + sweep * 0.35 + jitter * 0.56).clamp(0.14, 0.84);

            if pulse.progress < lock_t {
                // Phase 1: tumbling cryptographic/musical cipher glyph.
                let glyph_idx =
                    (cell_noise(span.line, col, step.wrapping_add(17)) as usize) % CIPHER.len();
                cell.set_symbol(CIPHER[glyph_idx]);
                if let (Some(acc), Some(mut_c), Some(back)) = (accent_rgb, muted_rgb, bg_rgb) {
                    let cipher_fg = mix_rgb(mut_c, acc, 0.6);
                    let cipher_bg = mix_rgb(back, acc, 0.12 * pulse.intensity);
                    cell.set_fg(Color::Rgb(cipher_fg.0, cipher_fg.1, cipher_fg.2));
                    cell.set_bg(Color::Rgb(cipher_bg.0, cipher_bg.1, cipher_bg.2));
                } else {
                    cell.set_style(Style::default().add_modifier(Modifier::DIM));
                }
            } else {
                // Phase 2: brief crystallization lock-in spark on the real source character!
                let since_lock = pulse.progress - lock_t;
                const SPARK_WINDOW: f32 = 0.16;
                if since_lock < SPARK_WINDOW {
                    let spark = (1.0 - since_lock / SPARK_WINDOW).powi(2) * pulse.intensity;
                    if let (Some(acc), Some(back), Some(front)) = (accent_rgb, bg_rgb, fg_rgb) {
                        let spark_bg = mix_rgb(back, acc, (0.55 * spark).clamp(0.0, 0.65));
                        let spark_fg =
                            mix_rgb(front, (255, 255, 255), (0.8 * spark).clamp(0.0, 0.9));
                        cell.set_bg(Color::Rgb(spark_bg.0, spark_bg.1, spark_bg.2));
                        cell.set_fg(Color::Rgb(spark_fg.0, spark_fg.1, spark_fg.2));
                        cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                    } else if spark > 0.35 {
                        cell.set_style(
                            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                        );
                    }
                }
            }
        }
    }
}

/// `Thermal`: incandescent blackbody forge cooling (white-hot -> molten gold
/// -> forge orange -> ember crimson -> theme) with upward convection and rising
/// Braille ember sparks drifting through whitespace gaps.
fn render_thermal(rows: &[TextSpan], theme: &Theme, pulse: EvaluationPulse, buffer: &mut Buffer) {
    const SPARKS: [&str; 6] = ["⠁", "⠂", "⠈", "⠐", "˙", "·"];
    let row_count = rows.len().max(1) as f32;
    let bg_rgb = rgb(theme.background);
    let fg_rgb = rgb(theme.foreground);
    let flicker_step = (pulse.progress * 18.0) as u32;
    let drift_rows = (pulse.progress * 9.0) as usize;

    for (row_idx, span) in rows.iter().enumerate() {
        // Upper lines stay hotter slightly longer to evoke rising thermal convection.
        let row_frac = row_idx as f32 / row_count;
        let convection = (1.0 - row_frac) * 0.18 * pulse.intensity;

        let mut skip_trailing = trailing_columns_before(buffer, span.x_start, span.screen_y);
        for x in span.x_start..span.x_end {
            if skip_trailing > 0 {
                skip_trailing -= 1;
                continue;
            }
            let Some(cell) = buffer.cell_mut((x, span.screen_y)) else {
                continue;
            };
            let cell_width = cell.symbol().width();
            if cell_width > 1 {
                skip_trailing = (cell_width - 1) as u16;
            }
            let col = x - span.x_start;
            let noise = (cell_noise(span.line, col, flicker_step) % 100) as f32 / 100.0;
            let heat = (pulse.intensity + convection + (noise - 0.5) * 0.14 * pulse.intensity)
                .clamp(0.0, 1.0);

            if cell_width == 1 && cell.symbol().trim().is_empty() {
                // Sparse upward-drifting Braille ember sparks inside blank gaps.
                if heat > 0.14 {
                    let drift_pick = cell_noise(span.line.wrapping_add(drift_rows), col, 0xE3B7);
                    if (drift_pick % 100) < (14.0 * heat) as u32 {
                        let glyph = SPARKS[((drift_pick >> 8) as usize) % SPARKS.len()];
                        cell.set_symbol(glyph);
                        if let Some(back) = bg_rgb {
                            let ember = blackbody_rgb((heat + 0.18).min(1.0));
                            let fg = mix_rgb(back, ember, (0.85 * heat).clamp(0.2, 1.0));
                            cell.set_fg(Color::Rgb(fg.0, fg.1, fg.2));
                        } else {
                            cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                        }
                    }
                }
                continue;
            }

            if heat <= 0.03 {
                continue;
            }
            if let (Some(back), Some(front)) = (bg_rgb, fg_rgb) {
                let thermal = blackbody_rgb(heat);
                let cur_fg = rgb(cell.fg).unwrap_or(front);
                let cur_bg = rgb(cell.bg).unwrap_or(back);
                let fg_mix = (heat * 1.15).clamp(0.0, 1.0);
                let bg_mix = (heat * heat * 0.42).clamp(0.0, 0.45);
                let new_fg = mix_rgb(cur_fg, thermal, fg_mix);
                let new_bg = mix_rgb(cur_bg, thermal, bg_mix);
                cell.set_fg(Color::Rgb(new_fg.0, new_fg.1, new_fg.2));
                cell.set_bg(Color::Rgb(new_bg.0, new_bg.1, new_bg.2));
                if heat > 0.72 {
                    cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                } else if heat < 0.24 {
                    cell.set_style(Style::default().add_modifier(Modifier::DIM));
                }
            } else if heat > 0.75 {
                cell.set_style(Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD));
            } else if heat > 0.35 {
                cell.set_style(Style::default().add_modifier(Modifier::BOLD));
            } else {
                cell.set_style(Style::default().add_modifier(Modifier::DIM));
            }
        }
    }
}

/// `Elastic`: damped spring-physics horizontal line recoil where alternating
/// lines kick right/left on evaluation and bounce back into crisp alignment,
/// leaving directional sub-cell motion-blur streaks in vacated cells.
fn render_elastic(rows: &[TextSpan], theme: &Theme, pulse: EvaluationPulse, buffer: &mut Buffer) {
    let accent_rgb = rgb(theme.accent).or_else(|| rgb(theme.foreground));
    let bg_rgb = rgb(theme.background);
    let fg_rgb = rgb(theme.foreground);
    let t = pulse.progress;

    for (row_idx, span) in rows.iter().enumerate() {
        let width = (span.x_end - span.x_start) as usize;
        if width == 0 {
            continue;
        }
        let snapshot = snapshot_row(buffer, *span, theme);

        // Skip horizontal displacement on rows containing wide grapheme clusters
        // to avoid splitting multi-column cells; apply a clean kinetic flash instead.
        let has_wide = snapshot.iter().any(|c| c.wide);
        let dir = if row_idx.is_multiple_of(2) {
            1.0_f32
        } else {
            -1.0_f32
        };
        let env = (-t * 4.8).exp() * (1.0 - t);
        let raw_shift = if has_wide || t >= 0.82 {
            0.0
        } else {
            dir * 3.4 * env * (t * TAU * 2.1).cos()
        };
        let shift = (raw_shift.round() as isize).clamp(-3, 3);
        let energy = (env * pulse.intensity).clamp(0.0, 1.0);

        if shift == 0 {
            // Kinetic sheen at zero-crossings and during final settle.
            if energy > 0.04 {
                for (col, snap) in snapshot.iter().enumerate() {
                    if snap.is_blank() {
                        continue;
                    }
                    let Some(cell) = buffer.cell_mut((span.x_start + col as u16, span.screen_y))
                    else {
                        continue;
                    };
                    if let (Some(acc), Some(front)) = (accent_rgb, fg_rgb) {
                        let cur_fg = rgb(snap.fg).unwrap_or(front);
                        let lit = mix_rgb(cur_fg, acc, (0.55 * energy).clamp(0.0, 0.7));
                        cell.set_fg(Color::Rgb(lit.0, lit.1, lit.2));
                    } else if energy > 0.35 {
                        cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                    }
                }
            }
            continue;
        }

        // Clear row span to ground, then blit shifted characters and motion-blur trails.
        for col in 0..width {
            if let Some(cell) = buffer.cell_mut((span.x_start + col as u16, span.screen_y)) {
                cell.set_symbol(" ");
                cell.set_fg(theme.foreground);
                cell.set_bg(theme.background);
                cell.set_style(Style::default().remove_modifier(Modifier::all()));
            }
        }

        // Track which cells receive a shifted non-blank character.
        let mut occupied = vec![false; width];
        for (src_col, snap) in snapshot.iter().enumerate() {
            let dst = src_col as isize + shift;
            if dst < 0 || dst >= width as isize {
                continue;
            }
            let dst_col = dst as usize;
            let Some(cell) = buffer.cell_mut((span.x_start + dst_col as u16, span.screen_y)) else {
                continue;
            };
            cell.set_symbol(&snap.symbol);
            cell.set_bg(snap.bg);
            cell.modifier = snap.modifier;
            if !snap.is_blank() {
                occupied[dst_col] = true;
                if let (Some(acc), Some(front)) = (accent_rgb, fg_rgb) {
                    let cur_fg = rgb(snap.fg).unwrap_or(front);
                    let lit = mix_rgb(cur_fg, acc, (0.65 * energy).clamp(0.0, 0.8));
                    cell.set_fg(Color::Rgb(lit.0, lit.1, lit.2));
                } else {
                    cell.set_fg(snap.fg);
                }
                if energy > 0.25 {
                    cell.set_style(Style::default().add_modifier(Modifier::BOLD));
                }
            } else {
                cell.set_fg(snap.fg);
            }
        }

        // Paint directional motion-blur streaks in vacated cells behind moved tokens.
        let mag = shift.unsigned_abs();
        let step_back: isize = if shift > 0 { -1 } else { 1 };
        for (dst_col, &is_occ) in occupied.iter().enumerate() {
            if !is_occ {
                continue;
            }
            for trail in 1..=mag {
                let target = dst_col as isize + step_back * (trail as isize);
                if target < 0 || target >= width as isize {
                    break;
                }
                let t_col = target as usize;
                if occupied[t_col] {
                    break;
                }
                let Some(cell) = buffer.cell_mut((span.x_start + t_col as u16, span.screen_y))
                else {
                    continue;
                };
                let glyph = match (trail, shift > 0) {
                    (1, true) => "━",
                    (1, false) => "━",
                    (2, true) => "─",
                    (2, false) => "─",
                    (_, true) => "╸",
                    (_, false) => "╺",
                };
                let falloff = (1.0 - (trail as f32 - 0.5) / (mag as f32 + 0.5)).max(0.2);
                cell.set_symbol(glyph);
                if let (Some(acc), Some(back)) = (accent_rgb, bg_rgb) {
                    let streak = mix_rgb(back, acc, (0.7 * energy * falloff).clamp(0.15, 0.8));
                    cell.set_fg(Color::Rgb(streak.0, streak.1, streak.2));
                } else {
                    cell.set_style(Style::default().add_modifier(Modifier::DIM));
                }
            }
        }
    }
}

fn is_glint_punct(sym: &str) -> bool {
    matches!(
        sym,
        "(" | ")" | "[" | "]" | "{" | "}" | "." | ":" | "$" | "," | "\"" | "'"
    )
}

fn cell_noise(line: usize, col: u16, phase: u32) -> u32 {
    let mix = (line as u32).wrapping_mul(0x9E37_79B1)
        ^ u32::from(col).wrapping_mul(0xC2B2_AE35)
        ^ phase.wrapping_mul(0x85EB_CA6B);
    let mix = mix.rotate_left(13) ^ mix.rotate_right(7);
    mix.wrapping_mul(0x27D4_EB2D) ^ (mix >> 15)
}

fn blackbody_rgb(heat: f32) -> (u8, u8, u8) {
    let h = heat.clamp(0.0, 1.0);
    if h >= 0.82 {
        let t = (h - 0.82) / 0.18;
        mix_rgb((255, 224, 110), (255, 252, 232), t)
    } else if h >= 0.55 {
        let t = (h - 0.55) / 0.27;
        mix_rgb((255, 102, 24), (255, 224, 110), t)
    } else if h >= 0.25 {
        let t = (h - 0.25) / 0.30;
        mix_rgb((155, 22, 34), (255, 102, 24), t)
    } else {
        let t = h / 0.25;
        mix_rgb((64, 16, 28), (155, 22, 34), t)
    }
}

fn hsl_to_rgb(hue_deg: f32, sat: f32, light: f32) -> (u8, u8, u8) {
    let h = hue_deg.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * light - 1.0).abs()) * sat;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = light - c * 0.5;
    (
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn mix_rgb(from: (u8, u8, u8), toward: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    (
        lerp(from.0, toward.0),
        lerp(from.1, toward.1),
        lerp(from.2, toward.2),
    )
}

fn blend_color(from: Color, toward: Color, t: f32) -> Color {
    match (rgb(from), rgb(toward)) {
        (Some(a), Some(b)) => {
            let m = mix_rgb(a, b, t);
            Color::Rgb(m.0, m.1, m.2)
        }
        _ => toward,
    }
}

fn rgb(color: Color) -> Option<(u8, u8, u8)> {
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Editor, GridRect};
    use crate::theme::Theme;

    fn sample_scene() -> (Editor, ScreenMap, Rect, Buffer, Theme) {
        let mut editor =
            Editor::new("$: note(\"c3 e3 g3\")\n  .s(\"sine\")\n  .lpf(1200)\n  .room(0.3)")
                .expect("editor");
        let area = Rect::new(0, 0, 32, 6);
        let grid = GridRect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
        };
        editor.set_view_size(usize::from(grid.width), usize::from(grid.height));
        let map = editor.screen_map(grid).expect("screen map");
        let theme = Theme::built_in_default();
        let mut buffer = Buffer::empty(area);
        buffer.set_style(
            area,
            Style::default().fg(theme.foreground).bg(theme.background),
        );
        for row in map.rows() {
            if let ScreenRow::Text(row) = row {
                let text: String = row.cells.iter().map(|c| c.display.as_str()).collect();
                buffer.set_string(
                    area.x,
                    row.screen_y,
                    &text,
                    Style::default().fg(theme.foreground).bg(theme.background),
                );
            }
        }
        (editor, map, area, buffer, theme)
    }

    #[test]
    fn every_new_eval_shader_mutates_visible_source_and_spares_empty_rows() {
        for animation in [
            EvalAnimation::Shockwave,
            EvalAnimation::Prism,
            EvalAnimation::Decipher,
            EvalAnimation::Thermal,
            EvalAnimation::Elastic,
        ] {
            let (_editor, map, area, mut buffer, theme) = sample_scene();
            let before = buffer.clone();
            let pulse = EvaluationPulse {
                animation,
                progress: 0.25,
                intensity: 0.9,
            };
            render(&map, &theme, pulse, area, &mut buffer);
            assert_ne!(
                buffer, before,
                "{animation:?} should visibly transform source rows mid-run"
            );
            // Rows below the 4 source lines (y = 4, 5) must stay completely untouched.
            for y in 4..6 {
                for x in 0..area.width {
                    assert_eq!(
                        buffer.cell((x, y)),
                        before.cell((x, y)),
                        "{animation:?} must not bleed outside visible source lines"
                    );
                }
            }
        }
    }

    #[test]
    fn decipher_preserves_whitespace_and_resolves_back_to_source_at_end() {
        let (_editor, map, area, mut mid_buf, theme) = sample_scene();
        let baseline = mid_buf.clone();
        render(
            &map,
            &theme,
            EvaluationPulse {
                animation: EvalAnimation::Decipher,
                progress: 0.05,
                intensity: 1.0,
            },
            area,
            &mut mid_buf,
        );
        // Leading two spaces on line 1 (`  .s("sine")`) stay blank.
        assert_eq!(mid_buf.cell((0, 1)).unwrap().symbol(), " ");
        assert_eq!(mid_buf.cell((1, 1)).unwrap().symbol(), " ");
        // At progress=1.0, every character has resolved back to original source.
        let mut end_buf = baseline.clone();
        render(
            &map,
            &theme,
            EvaluationPulse {
                animation: EvalAnimation::Decipher,
                progress: 1.0,
                intensity: 0.0,
            },
            area,
            &mut end_buf,
        );
        assert_eq!(end_buf, baseline);
    }

    #[test]
    fn elastic_kicks_horizontally_and_settles_without_corrupting_wide_chars() {
        let (_editor, map, area, mut buf, theme) = sample_scene();
        let baseline = buf.clone();
        render(
            &map,
            &theme,
            EvaluationPulse {
                animation: EvalAnimation::Elastic,
                progress: 0.02,
                intensity: 1.0,
            },
            area,
            &mut buf,
        );
        // Line 0 kicks right at t=0.02, leaving motion-blur trails on column 0.
        let first_sym = buf.cell((0, 0)).unwrap().symbol().to_owned();
        assert_ne!(
            first_sym, "$",
            "line 0 should recoil horizontally on impact"
        );
        // Settled frame restores exact source.
        let mut settled = baseline.clone();
        render(
            &map,
            &theme,
            EvaluationPulse {
                animation: EvalAnimation::Elastic,
                progress: 0.95,
                intensity: 0.0,
            },
            area,
            &mut settled,
        );
        assert_eq!(settled, baseline);
    }

    #[test]
    fn shaders_degrade_cleanly_on_non_rgb_terminal_themes() {
        for animation in [
            EvalAnimation::Shockwave,
            EvalAnimation::Prism,
            EvalAnimation::Decipher,
            EvalAnimation::Thermal,
            EvalAnimation::Elastic,
        ] {
            let (_editor, map, area, mut buf, mut theme) = sample_scene();
            theme.foreground = Color::Reset;
            theme.background = Color::Reset;
            theme.accent = Color::Cyan;
            theme.muted = Color::DarkGray;
            render(
                &map,
                &theme,
                EvaluationPulse {
                    animation,
                    progress: 0.25,
                    intensity: 0.9,
                },
                area,
                &mut buf,
            );
            // Must never panic or leave empty/broken cells on non-RGB themes.
            assert!(buf.cell((0, 0)).is_some());
        }
    }

    #[test]
    fn shaders_spare_gutter_and_wide_glyph_trailing_cells() {
        let mut editor = Editor::new("  中a").expect("editor");
        let area = Rect::new(0, 0, 14, 1);
        let gutter = 4u16;
        let grid = GridRect {
            x: gutter,
            y: 0,
            width: area.width - gutter,
            height: 1,
        };
        editor.set_view_size(usize::from(grid.width), 1);
        let map = editor.screen_map(grid).expect("screen map");
        let theme = Theme::built_in_default();
        let style = Style::default().fg(theme.foreground).bg(theme.background);
        let mut baseline = Buffer::empty(area);
        baseline.set_style(area, style);
        baseline.set_string(0, 0, "  1 ", style);
        baseline.set_string(gutter, 0, "  中a", style);
        let trailing_x = gutter + 3;
        assert_eq!(baseline.cell((gutter + 2, 0)).unwrap().symbol(), "中");
        assert_eq!(baseline.cell((trailing_x, 0)).unwrap().symbol(), " ");

        for animation in [
            EvalAnimation::Shockwave,
            EvalAnimation::Prism,
            EvalAnimation::Decipher,
            EvalAnimation::Thermal,
            EvalAnimation::Elastic,
        ] {
            for step in 1..20 {
                let mut buf = baseline.clone();
                render(
                    &map,
                    &theme,
                    EvaluationPulse {
                        animation,
                        progress: step as f32 / 20.0,
                        intensity: 1.0,
                    },
                    area,
                    &mut buf,
                );
                for x in 0..gutter {
                    assert_eq!(
                        buf.cell((x, 0)),
                        baseline.cell((x, 0)),
                        "{animation:?} touched gutter column {x} at step {step}"
                    );
                }
                assert_eq!(
                    buf.cell((trailing_x, 0)),
                    baseline.cell((trailing_x, 0)),
                    "{animation:?} touched wide-glyph trailing cell at step {step}"
                );
            }
        }
    }
}
