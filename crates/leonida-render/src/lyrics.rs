//! Right-side scrolling radio music lyrics layout engine and rendering helpers.
//!
//! Uses dynamic measured-height cumulative layout anchored at `active_index` so multi-line
//! wrapped bilingual stanzas mathematically never overlap. Hardware 120/144/240 Hz cubic
//! ease-out scrolling is driven by `DCompRenderer`'s independent lyrics visual subtree.

use crate::hdr::DisplayColorInfo;
use crate::text::{has_cjk, outline_color, solid_brush, TextAlign, TextEngine};
use anyhow::Result;
use leonida_core::config::{ChannelDisplayMode, MusicLyricsConfig};
use leonida_core::placement::LyricsAlign;
use leonida_core::snapshot::{LyricsLine, LyricsPanelState};
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1RenderTarget, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextLayout, DWRITE_FONT_WEIGHT, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
};

/// Visual & motion constants tuned for crisp 120/144/240 Hz DComp lyrics scrolling.
pub const LYRICS_INTRA_GAP_1080P: f32 = 4.0;
pub const LYRICS_ACTIVE_GAP_1080P: f32 = 22.0;
pub const LYRICS_INACTIVE_GAP_1080P: f32 = 14.0;
pub const LYRICS_SCROLL_DURATION_SEC: f64 = 0.36;
pub const LYRICS_FAST_SCROLL_DURATION_SEC: f64 = 0.26;
pub const LYRICS_OPACITY_DURATION_SEC: f64 = 0.28;

fn has_text(line: &LyricsLine) -> bool {
    !line.source.trim().is_empty() || !line.translated.trim().is_empty()
}

pub(crate) fn header_visible(panel: &LyricsPanelState, cfg: &MusicLyricsConfig) -> bool {
    cfg.show_header_card
        && (!panel.track_title.trim().is_empty() || !panel.artist.trim().is_empty())
}

pub(crate) fn panel_visible(
    panel: &LyricsPanelState,
    cfg: &MusicLyricsConfig,
    opacity: f32,
) -> bool {
    panel.visible
        && cfg.display != ChannelDisplayMode::Off
        && panel.alpha * opacity.clamp(0.0, 1.0) > 0.01
        && (header_visible(panel, cfg) || panel.lines.iter().any(has_text))
}

pub(crate) struct LyricsWindow<'a> {
    pub lines: &'a [LyricsLine],
    pub anchor: Option<usize>,
    pub active: Option<usize>,
}

impl<'a> LyricsWindow<'a> {
    pub fn new(panel: &'a LyricsPanelState, limit: usize) -> Self {
        let lines = &panel.lines;
        let active = panel
            .active_index
            .and_then(|index| lines.iter().position(|line| line.index == index));
        let center = active.unwrap_or_else(|| {
            lines
                .partition_point(|line| line.start_sec <= panel.position_sec)
                .min(lines.len().saturating_sub(1))
        });
        let count = limit.max(1).min(lines.len());
        let start = center.saturating_sub(count / 2).min(lines.len() - count);
        let selected = &lines[start..start + count];
        if !selected.iter().any(has_text) {
            return Self {
                lines: &[],
                anchor: None,
                active: None,
            };
        }
        Self {
            lines: selected,
            anchor: lines.get(center).map(|line| line.index),
            active: active.map(|pos| lines[pos].index),
        }
    }

    pub fn place(
        &self,
        items: &[LyricMeasureInput],
        height: f32,
        scale: f32,
    ) -> Vec<PlacedLyricLine> {
        let Some(anchor) = self.anchor else {
            return Vec::new();
        };
        place_lines(
            items,
            anchor,
            self.active,
            height,
            LYRICS_ACTIVE_GAP_1080P * scale,
            LYRICS_INACTIVE_GAP_1080P * scale,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LyricMeasureInput {
    pub index: usize,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedLyricLine {
    pub index: usize,
    pub top: f32,
    pub height: f32,
    pub is_active: bool,
    pub target_opacity: f32,
    pub target_scale: f32,
}

impl PlacedLyricLine {
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.top + self.height
    }
}

/// Pure cumulative layout solver anchored at `active_index` inside `[0, viewport_h]`.
/// Mathematically guarantees zero overlap for arbitrary 1..3-line wrapped bilingual stanzas.
pub fn solve_lyrics_layout(
    items: &[LyricMeasureInput],
    active_index: usize,
    viewport_h: f32,
    active_gap: f32,
    inactive_gap: f32,
) -> Vec<PlacedLyricLine> {
    place_lines(
        items,
        active_index,
        Some(active_index),
        viewport_h,
        active_gap,
        inactive_gap,
    )
}

#[inline]
pub(crate) fn lyrics_text_align(align: LyricsAlign) -> TextAlign {
    match align {
        LyricsAlign::Left => TextAlign::Left,
        LyricsAlign::Center => TextAlign::Center,
        LyricsAlign::Right => TextAlign::Right,
    }
}

fn place_lines(
    items: &[LyricMeasureInput],
    anchor: usize,
    active_index: Option<usize>,
    viewport_h: f32,
    active_gap: f32,
    inactive_gap: f32,
) -> Vec<PlacedLyricLine> {
    if items.is_empty() || viewport_h <= 1.0 {
        return Vec::new();
    }

    // Blank lines have no measured height. Anchor to their nearest visible neighbour.
    let anchor_pos = items
        .iter()
        .enumerate()
        .min_by_key(|(_, it)| it.index.abs_diff(anchor))
        .map(|(i, _)| i)
        .unwrap_or(0);

    let anchor_h = items[anchor_pos].height.max(1.0);
    let singing = Some(items[anchor_pos].index) == active_index;

    let mut rel = vec![0.0f32; items.len()];

    for i in (anchor_pos + 1)..items.len() {
        let gap = if singing && i - 1 == anchor_pos {
            active_gap
        } else {
            inactive_gap
        };
        rel[i] = rel[i - 1] + items[i - 1].height.max(1.0) + gap;
    }

    for i in (0..anchor_pos).rev() {
        let gap = if singing && i + 1 == anchor_pos {
            active_gap
        } else {
            inactive_gap
        };
        rel[i] = rel[i + 1] - gap - items[i].height.max(1.0);
    }

    let min_rel = rel[0];
    let max_rel = rel[items.len() - 1] + items[items.len() - 1].height.max(1.0);
    let block_h = max_rel - min_rel;
    let ideal = (viewport_h * 0.46) - anchor_h * 0.5;
    let anchor_top = if items.len() <= 2 && block_h <= viewport_h {
        (viewport_h - block_h) * 0.5 - min_rel
    } else {
        ideal
    };

    let edge_band = (viewport_h * 0.22).max(24.0);
    items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let top = anchor_top + rel[i];
            let h = it.height.max(1.0);
            let is_active = Some(it.index) == active_index;
            let dist = i.abs_diff(anchor_pos) + usize::from(!singing);
            let (base_alpha, target_scale) = match dist {
                0 => (1.0f32, 1.0f32),
                1 => (0.55, 0.86),
                2 => (0.30, 0.80),
                _ => (0.14, 0.78),
            };

            // Smoothstep soft top/bottom viewport edge fade over outer 22%
            let center_y = top + h * 0.5;
            let smooth = |x: f32| {
                let t = x.clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            let top_fade = smooth(center_y / edge_band);
            let bot_fade = smooth((viewport_h - center_y) / edge_band);
            let edge_fade =
                if is_active || (items.len() <= 2 && top >= -0.5 && top + h <= viewport_h + 0.5) {
                    1.0
                } else {
                    top_fade.min(bot_fade)
                };

            PlacedLyricLine {
                index: it.index,
                top,
                height: h,
                is_active,
                target_opacity: (base_alpha * edge_fade).clamp(0.0, 1.0),
                target_scale,
            }
        })
        .collect()
}

/// Select primary and optional secondary lyric text according to `ChannelDisplayMode`.
pub fn select_lyric_lines<'a>(
    source: &'a str,
    translated: &'a str,
    mode: ChannelDisplayMode,
    allow_secondary: bool,
) -> (&'a str, Option<&'a str>) {
    let src = source.trim();
    let tr = translated.trim();
    match mode {
        ChannelDisplayMode::Off => ("", None),
        ChannelDisplayMode::SourceOnly => (if !src.is_empty() { src } else { tr }, None),
        ChannelDisplayMode::TargetOnly => (if !tr.is_empty() { tr } else { src }, None),
        ChannelDisplayMode::Bilingual => {
            if !tr.is_empty() && !src.is_empty() && tr != src {
                (tr, if allow_secondary { Some(src) } else { None })
            } else if !tr.is_empty() {
                (tr, None)
            } else {
                (src, None)
            }
        }
    }
}

/// Smooth animation state for equalizer bars (fallback/compat).
#[derive(Debug, Default)]
pub struct LyricsAnimator {
    eq_phase: f32,
}

impl LyricsAnimator {
    pub fn step(&mut self, _state: &LyricsPanelState, dt_sec: f32) {
        self.eq_phase = (self.eq_phase + dt_sec * 6.5) % 12.0;
    }

    pub fn is_animating(&self, state: &LyricsPanelState, cfg: &MusicLyricsConfig) -> bool {
        panel_visible(state, cfg, 1.0)
            && cfg.show_header_card
            && !state.track_title.trim().is_empty()
    }
}

const RIGHT_FLUSH_VEIL_STOPS: [(f32, f32); 4] =
    [(0.0, 0.0), (0.35, 0.05), (0.65, 0.13), (1.0, 0.24)];

const RIGHT_FEATHERED_VEIL_STOPS: [(f32, f32); 5] = [
    (0.0, 0.0),
    (0.35, 0.05),
    (0.65, 0.13),
    (0.86, 0.24),
    (1.0, 0.0),
];

const LEFT_FLUSH_VEIL_STOPS: [(f32, f32); 4] =
    [(0.0, 0.24), (0.35, 0.13), (0.65, 0.05), (1.0, 0.0)];

const LEFT_FEATHERED_VEIL_STOPS: [(f32, f32); 5] = [
    (0.0, 0.0),
    (0.14, 0.24),
    (0.35, 0.13),
    (0.65, 0.05),
    (1.0, 0.0),
];

const CENTER_VEIL_STOPS: [(f32, f32); 6] = [
    (0.0, 0.0),
    (0.12, 0.09),
    (0.22, 0.20),
    (0.78, 0.20),
    (0.88, 0.09),
    (1.0, 0.0),
];

#[inline]
pub(crate) fn contrast_veil_feathers(
    veil_left: f32,
    veil_right: f32,
    screen_w: f32,
) -> (bool, bool) {
    (veil_left > 1.0, veil_right < screen_w - 1.0)
}

#[inline]
fn contrast_veil_stop_spec(
    align: LyricsAlign,
    feather_left: bool,
    feather_right: bool,
) -> &'static [(f32, f32)] {
    match align {
        LyricsAlign::Right => {
            if feather_right {
                &RIGHT_FEATHERED_VEIL_STOPS
            } else {
                &RIGHT_FLUSH_VEIL_STOPS
            }
        }
        LyricsAlign::Left => {
            if feather_left {
                &LEFT_FEATHERED_VEIL_STOPS
            } else {
                &LEFT_FLUSH_VEIL_STOPS
            }
        }
        LyricsAlign::Center => &CENTER_VEIL_STOPS,
    }
}

/// Draw the soft contrast veil adapted to the active lyrics alignment.
pub fn draw_contrast_veil(
    ctx: &ID2D1DeviceContext,
    display: &DisplayColorInfo,
    rect: D2D_RECT_F,
    alpha: f32,
    align: LyricsAlign,
    feather_left: bool,
    feather_right: bool,
) -> Result<()> {
    if alpha <= 0.0 {
        return Ok(());
    }
    let stops: Vec<D2D1_GRADIENT_STOP> =
        contrast_veil_stop_spec(align, feather_left, feather_right)
            .iter()
            .map(|&(position, weight)| D2D1_GRADIENT_STOP {
                position,
                color: display.color(0.0, 0.0, 0.0, weight * alpha),
            })
            .collect();
    let rt: ID2D1RenderTarget = ctx.cast()?;
    let collection =
        unsafe { rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }?;
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: D2D_POINT_2F {
            x: rect.left,
            y: rect.top,
        },
        endPoint: D2D_POINT_2F {
            x: rect.right,
            y: rect.top,
        },
    };
    let brush = unsafe { rt.CreateLinearGradientBrush(&props, None, &collection) }?;
    unsafe {
        ctx.FillRectangle(&rect, &brush);
    }
    Ok(())
}

fn header_line(
    text: &TextEngine,
    value: &str,
    size: f32,
    width: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: TextAlign,
) -> Result<IDWriteTextLayout> {
    let family = if has_cjk(value) {
        text.ui_family()
    } else {
        text.english_family()
    };
    let fmt = text.create_format(family, size, weight, false, align, false, false)?;
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        ..Default::default()
    };
    unsafe {
        let ellipsis = text.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(&trimming, &ellipsis)?;
    }
    text.create_layout(
        &value.replace(['\n', '\r'], " "),
        &fmt,
        width,
        size.max(8.0) * 2.4,
    )
}

/// Draw song metadata header (title + artist + subtle divider) aligned inside `(x, y, w)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_lyrics_header(
    ctx: &ID2D1DeviceContext,
    text: &TextEngine,
    display: &DisplayColorInfo,
    track_title: &str,
    artist: &str,
    x: f32,
    bottom_y: f32,
    panel_w: f32,
    hud_scale: f32,
    alpha: f32,
    align: LyricsAlign,
) -> Result<(f32, f32, f32)> {
    let main_font_px = 30.0 * hud_scale;
    let text_align = lyrics_text_align(align);
    let mut meta_y = bottom_y;

    let div_w = 96.0 * hud_scale;
    let div_h = (1.0 * hud_scale).max(1.0);
    meta_y -= 10.0 * hud_scale;
    let div_left = match align {
        LyricsAlign::Left => x,
        LyricsAlign::Center => x + (panel_w - div_w) * 0.5,
        LyricsAlign::Right => x + panel_w - div_w,
    };
    let div_brush = solid_brush(ctx, display.hex(0xFFFFFF, 0.18 * alpha))?;
    unsafe {
        ctx.FillRectangle(
            &D2D_RECT_F {
                left: div_left,
                top: meta_y,
                right: div_left + div_w,
                bottom: meta_y + div_h,
            },
            &div_brush,
        );
    }

    if !artist.is_empty() {
        let artist_px = main_font_px * 0.5625;
        let layout = header_line(
            text,
            artist,
            artist_px,
            panel_w,
            TextEngine::weight_normal(),
            text_align,
        )?;
        let (_, h) = TextEngine::measure_layout(&layout);
        meta_y -= h + 4.0 * hud_scale;
        text.draw_outlined_layout(
            ctx,
            &layout,
            x,
            meta_y,
            display.hex(0xC4C4C8, 0.68 * alpha),
            outline_color(display, 0.72 * alpha),
            1.0 * hud_scale,
            0.0,
        )?;
    }

    let mut eq_anchor = (x, meta_y, main_font_px * 0.50);
    if !track_title.is_empty() {
        let title_px = main_font_px * 0.75;
        let eq_w = 22.0 * hud_scale;
        let eq_gap = 10.0 * hud_scale;
        let max_title_w = (panel_w - eq_w - eq_gap).max(80.0 * hud_scale);
        let title_align = match align {
            LyricsAlign::Right => TextAlign::Right,
            LyricsAlign::Left | LyricsAlign::Center => TextAlign::Left,
        };
        let layout = header_line(
            text,
            track_title,
            title_px,
            max_title_w,
            TextEngine::weight_medium(),
            title_align,
        )?;
        let (tw, th) = TextEngine::measure_layout(&layout);
        let measured_tw = tw.min(max_title_w);
        meta_y -= th + 3.0 * hud_scale;

        let (title_x, eq_x) = match align {
            LyricsAlign::Right => (
                x + panel_w - max_title_w,
                (x + panel_w - measured_tw - eq_gap - eq_w).max(x),
            ),
            LyricsAlign::Left => (x + eq_w + eq_gap, x),
            LyricsAlign::Center => {
                let group_w = eq_w + eq_gap + measured_tw;
                let eq_x = (x + (panel_w - group_w) * 0.5).max(x);
                (eq_x + eq_w + eq_gap, eq_x)
            }
        };

        text.draw_outlined_layout(
            ctx,
            &layout,
            title_x,
            meta_y,
            display.hex(0xE5E5E5, 0.85 * alpha),
            outline_color(display, 0.80 * alpha),
            1.1 * hud_scale,
            0.0,
        )?;

        let eq_h = main_font_px * 0.50;
        let eq_bottom = meta_y + th * 0.85;
        eq_anchor = (eq_x, eq_bottom, eq_h);

        const BAR_LEVELS: [f32; 4] = [0.42, 0.92, 0.64, 0.78];
        let bar_w = (3.0 * hud_scale).max(1.5);
        let bar_step = 6.0 * hud_scale;
        let fill_brush = solid_brush(ctx, display.hex(0xC4C4C8, 0.74 * alpha))?;
        let border_brush = solid_brush(ctx, display.hex(0x141418, 0.65 * alpha))?;
        for (i, &lvl) in BAR_LEVELS.iter().enumerate() {
            let bh = (eq_h * lvl).max(2.0 * hud_scale);
            let bx = eq_x + (i as f32) * bar_step;
            let rect = D2D_RECT_F {
                left: bx,
                top: eq_bottom - bh,
                right: bx + bar_w,
                bottom: eq_bottom,
            };
            unsafe {
                ctx.FillRectangle(&rect, &fill_brush);
                ctx.DrawRectangle(&rect, &border_brush, (0.75 * hud_scale).max(0.75), None);
            }
        }
    }

    Ok(eq_anchor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(first: usize, count: usize) -> LyricsPanelState {
        LyricsPanelState {
            lines: (first..first + count)
                .map(|index| LyricsLine {
                    index,
                    start_sec: index as f32 * 4.0 + 1.0,
                    end_sec: index as f32 * 4.0 + 3.0,
                    source: format!("Line {index}"),
                    translated: String::new(),
                    is_active: false,
                    progress: 0.0,
                })
                .collect(),
            ..LyricsPanelState::default()
        }
    }

    #[test]
    fn intro_bridge_and_outro_keep_context_without_singing() {
        for (first, position, expected) in [(0, 0.0, 0), (41, 172.0, 43), (97, 420.0, 101)] {
            let mut state = panel(first, 5);
            state.position_sec = position;
            let window = LyricsWindow::new(&state, 5);
            assert_eq!(window.anchor, Some(expected));
            assert!(window.active.is_none());
            let measured: Vec<_> = window
                .lines
                .iter()
                .map(|line| LyricMeasureInput {
                    index: line.index,
                    height: 42.0,
                })
                .collect();
            let placed = window.place(&measured, 340.0, 1.0);
            assert_eq!(placed.len(), 5);
            assert!(placed
                .iter()
                .all(|p| !p.is_active && p.target_opacity <= 0.55 && p.target_scale < 1.0));
            let center = placed.iter().find(|p| p.index == expected).unwrap();
            assert!(center.target_opacity > 0.5);
            for pair in placed.windows(2) {
                assert!((pair[1].top - pair[0].bottom() - LYRICS_INACTIVE_GAP_1080P).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn visible_window_respects_limit_and_recovers_from_stale_indices() {
        let mut state = panel(30, 12);
        for index in [30, 35, 41] {
            state.active_index = Some(index);
            for limit in 1..=9 {
                let window = LyricsWindow::new(&state, limit);
                assert_eq!(window.lines.len(), limit);
                assert!(window.lines.iter().any(|line| line.index == index));
                assert_eq!(window.active, Some(index));
            }
        }
        state.active_index = Some(99);
        state.position_sec = 140.0;
        let window = LyricsWindow::new(&state, 3);
        assert_eq!(window.anchor, Some(35));
        assert!(window.active.is_none());
        state.lines.clear();
        let window = LyricsWindow::new(&state, 5);
        assert!(window.lines.is_empty() && window.anchor.is_none() && window.active.is_none());
    }

    #[test]
    fn header_off_hides_metadata_only_tracks_without_hiding_lyrics() {
        let mut state = panel(0, 1);
        state.visible = true;
        state.alpha = 1.0;
        state.track_title = "Causeway".into();
        state.artist = "Night Ferry".into();
        let mut cfg = MusicLyricsConfig {
            show_header_card: false,
            ..MusicLyricsConfig::default()
        };
        assert!(!header_visible(&state, &cfg));
        assert!(panel_visible(&state, &cfg, 1.0));
        assert!(!LyricsAnimator::default().is_animating(&state, &cfg));
        state.lines[0].source = "  ".into();
        assert!(LyricsWindow::new(&state, 5).lines.is_empty());
        assert!(!panel_visible(&state, &cfg, 1.0));
        state.lines.clear();
        assert!(!panel_visible(&state, &cfg, 1.0));
        cfg.show_header_card = true;
        assert!(panel_visible(&state, &cfg, 1.0));
        assert!(header_visible(&state, &cfg));
        assert!(!panel_visible(&state, &cfg, 0.0));
        cfg.display = ChannelDisplayMode::Off;
        assert!(!panel_visible(&state, &cfg, 1.0));
    }

    #[test]
    fn long_title_uses_one_measured_header_line() -> Result<()> {
        let text = TextEngine::new(None, None, None)?;
        for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            for size in [5.0, 22.5, 45.0] {
                let layout = header_line(
                    &text,
                    &"海岸\nMidnight ".repeat(50),
                    size,
                    160.0,
                    TextEngine::weight_medium(),
                    align,
                )?;
                let mut metrics = Default::default();
                unsafe {
                    layout.GetMetrics(&mut metrics)?;
                }
                assert_eq!(metrics.lineCount, 1);
                assert!(metrics.width <= 160.0 && metrics.height > 0.0);
            }
        }
        Ok(())
    }

    #[test]
    fn dynamic_lyrics_layout_never_overlaps_multi_line_stanzas() {
        // Simulate 5 consecutive tall wrapped bilingual stanzas (2-3 lines each)
        let items = vec![
            LyricMeasureInput {
                index: 0,
                height: 84.0,
            },
            LyricMeasureInput {
                index: 1,
                height: 112.0,
            },
            LyricMeasureInput {
                index: 2,
                height: 126.0,
            }, // Active 3-line bilingual
            LyricMeasureInput {
                index: 3,
                height: 98.0,
            },
            LyricMeasureInput {
                index: 4,
                height: 76.0,
            },
        ];
        let active_gap = LYRICS_ACTIVE_GAP_1080P;
        let inactive_gap = LYRICS_INACTIVE_GAP_1080P;
        let placed = solve_lyrics_layout(&items, 2, 340.0, active_gap, inactive_gap);
        assert_eq!(placed.len(), 5);

        for pair in placed.windows(2) {
            let gap = pair[1].top - pair[0].bottom();
            let expected = if pair[0].is_active || pair[1].is_active {
                active_gap
            } else {
                inactive_gap
            };
            assert!(
                (gap - expected).abs() < 1e-3,
                "Expected gap {expected}, got {gap} between lines {} and {}",
                pair[0].index,
                pair[1].index
            );
            assert!(gap >= inactive_gap - 1e-3);
        }
        assert!((placed[2].target_opacity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn compact_one_and_two_line_layout_centers_cleanly_without_clipping_or_edge_fade() {
        let one = solve_lyrics_layout(
            &[LyricMeasureInput {
                index: 5,
                height: 76.0,
            }],
            5,
            92.0,
            LYRICS_ACTIVE_GAP_1080P,
            LYRICS_INACTIVE_GAP_1080P,
        );
        assert_eq!(one.len(), 1);
        assert!((one[0].top - 8.0).abs() < 1e-3);
        assert!((one[0].bottom() - 84.0).abs() < 1e-3);
        assert!((one[0].target_opacity - 1.0).abs() < 1e-6);

        let two = solve_lyrics_layout(
            &[
                LyricMeasureInput {
                    index: 5,
                    height: 76.0,
                },
                LyricMeasureInput {
                    index: 6,
                    height: 38.0,
                },
            ],
            5,
            152.0,
            LYRICS_ACTIVE_GAP_1080P,
            LYRICS_INACTIVE_GAP_1080P,
        );
        assert_eq!(two.len(), 2);
        let block_h = 76.0 + LYRICS_ACTIVE_GAP_1080P + 38.0;
        let expected_top = (152.0 - block_h) * 0.5;
        assert!((two[0].top - expected_top).abs() < 1e-3);
        assert!(two[0].top >= 0.0 && two[1].bottom() <= 152.0);
        assert!((two[0].target_opacity - 1.0).abs() < 1e-6);
        assert!((two[1].target_opacity - 0.55).abs() < 1e-6);
    }

    #[test]
    fn contrast_veil_feathers_and_stops_match_all_alignments() {
        assert_eq!(contrast_veil_feathers(0.0, 1920.0, 1920.0), (false, false));
        assert_eq!(contrast_veil_feathers(0.5, 1919.5, 1920.0), (false, false));
        assert_eq!(contrast_veil_feathers(40.0, 1880.0, 1920.0), (true, true));
        assert_eq!(contrast_veil_feathers(40.0, 1920.0, 1920.0), (true, false));
        assert_eq!(contrast_veil_feathers(0.0, 1880.0, 1920.0), (false, true));

        let right_flush = contrast_veil_stop_spec(LyricsAlign::Right, false, false);
        assert_eq!(right_flush.first().copied(), Some((0.0, 0.0)));
        assert_eq!(right_flush.last().copied(), Some((1.0, 0.24)));

        let right_feathered = contrast_veil_stop_spec(LyricsAlign::Right, false, true);
        assert_eq!(right_feathered[right_feathered.len() - 2], (0.86, 0.24));
        assert_eq!(right_feathered.last().copied(), Some((1.0, 0.0)));

        let left_flush = contrast_veil_stop_spec(LyricsAlign::Left, false, false);
        assert_eq!(left_flush.first().copied(), Some((0.0, 0.24)));
        assert_eq!(left_flush.last().copied(), Some((1.0, 0.0)));

        let left_feathered = contrast_veil_stop_spec(LyricsAlign::Left, true, false);
        assert_eq!(left_feathered.first().copied(), Some((0.0, 0.0)));
        assert_eq!(left_feathered[1], (0.14, 0.24));
        assert_eq!(left_feathered.last().copied(), Some((1.0, 0.0)));

        let center = contrast_veil_stop_spec(LyricsAlign::Center, true, true);
        assert_eq!(center.first().copied(), Some((0.0, 0.0)));
        assert_eq!(center.last().copied(), Some((1.0, 0.0)));
        for (a, b) in center.iter().zip(center.iter().rev()) {
            assert!((a.0 + b.0 - 1.0).abs() < 1e-6);
            assert!((a.1 - b.1).abs() < 1e-6);
        }
        assert!(center
            .iter()
            .any(|&(p, w)| (p - 0.22).abs() < 1e-6 && (w - 0.20).abs() < 1e-6));
        assert!(center
            .iter()
            .any(|&(p, w)| (p - 0.78).abs() < 1e-6 && (w - 0.20).abs() < 1e-6));
    }
}
