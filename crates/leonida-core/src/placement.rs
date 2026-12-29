//! Shared layout for drawing, hit testing and dragging in preview mode.
use crate::caption_layout::{RadioBand, ScreenRect, LYRICS_BOTTOM, SAFE_TOP};
use crate::config::{
    ChannelDisplayMode, LeonidaConfig, MusicLyricsConfig, OverlayAnchor, RadioCaptionConfig,
};
use crate::snapshot::NativeSubtitleSize;

pub const MAX_LYRICS_LINE_SURFACE_W: u32 = 1536;
pub const POLICE_BOARD_WIDTH_1080P: f32 = 372.0;
const POLICE_BOARD_PREVIEW_HEIGHT_1080P: f32 = 264.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LyricsAlign {
    Left,
    Center,
    Right,
}

pub fn flip_anchor_horizontal(anchor: OverlayAnchor) -> OverlayAnchor {
    match anchor {
        OverlayAnchor::TopLeft => OverlayAnchor::TopRight,
        OverlayAnchor::TopRight | OverlayAnchor::BelowWanted => OverlayAnchor::TopLeft,
        OverlayAnchor::BottomLeft | OverlayAnchor::AboveMinimap => OverlayAnchor::BottomRight,
        OverlayAnchor::BottomRight => OverlayAnchor::BottomLeft,
    }
}

pub fn effective_police_anchor(
    cfg: &LeonidaConfig,
    lyrics_visible: bool,
    lyrics_center_x: f32,
    screen_w: f32,
) -> OverlayAnchor {
    if cfg.police.card_offset_x != 0.0 || cfg.police.card_offset_y != 0.0 || !lyrics_visible {
        return cfg.police.anchor;
    }
    let lyrics_on_right = lyrics_center_x >= screen_w * 0.5;
    let anchor_on_right = matches!(
        cfg.police.anchor,
        OverlayAnchor::TopRight | OverlayAnchor::BottomRight | OverlayAnchor::BelowWanted
    );
    if lyrics_on_right == anchor_on_right {
        flip_anchor_horizontal(cfg.police.anchor)
    } else {
        cfg.police.anchor
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub type RadioViewport = Bounds;

impl Bounds {
    pub fn new(w: f32, h: f32, ui_scale: f32, radio: &RadioCaptionConfig) -> Self {
        Self::new_for_dialogue(w, h, ui_scale, radio, NativeSubtitleSize::Medium, 0)
    }

    pub fn new_for_dialogue(
        w: f32,
        h: f32,
        ui_scale: f32,
        radio: &RadioCaptionConfig,
        native_size: NativeSubtitleSize,
        native_lines: u8,
    ) -> Self {
        let scale = ((w / 1920.0).min(h / 1080.0) * ui_scale).max(1e-3);
        let width = (radio.max_width_px.max(160.0) * scale).min(w * 0.58);
        let left = (w - width) * 0.5;
        let band =
            RadioBand::new_for_dialogue(h, radio.bottom_margin_px, native_size, native_lines);
        let ui_boost = ui_scale.clamp(1.0, 2.5);
        let top = if ui_boost > 1.0 {
            let band_h = (band.baseline_bottom - band.top).max(1.0);
            (band.baseline_bottom - (band_h * ui_boost).ceil()).max((h * SAFE_TOP).ceil())
        } else {
            band.top
        };
        Self {
            left,
            right: left + width,
            top,
            bottom: band.baseline_bottom,
        }
        .shifted(w, h, radio.offset_x, radio.offset_y)
    }

    pub fn radio_clip_bottom(self, h: f32) -> f32 {
        let band = RadioBand::new(h, 142.0);
        (self.top + (band.clip_bottom - band.top)).min(h)
    }

    pub fn default_dispatch(w: f32, h: f32, ui_scale: f32, cfg: &LeonidaConfig) -> Self {
        let scale = ((w / 1920.0).min(h / 1080.0) * ui_scale).max(1e-3);
        let limit = if cfg.police.caption_max_width_px == 0.0 {
            cfg.radio.max_width_px
        } else {
            cfg.police.caption_max_width_px
        };
        let width = (limit.max(160.0) * scale).min(w * 0.58);
        let px = h / 1080.0;
        let bottom = h - cfg.police.caption_bottom_margin_px.clamp(7.0, 32.0) * px;
        let top = h - 69.0 * px;
        Self {
            left: (w - width) * 0.5,
            right: (w + width) * 0.5,
            top,
            bottom,
        }
    }

    pub fn dispatch(w: f32, h: f32, ui_scale: f32, cfg: &LeonidaConfig) -> Self {
        Self::default_dispatch(w, h, ui_scale, cfg).shifted(
            w,
            h,
            cfg.police.caption_offset_x,
            cfg.police.caption_offset_y,
        )
    }

    pub fn default_police_board(w: f32, h: f32, ui_scale: f32, anchor: OverlayAnchor) -> Self {
        let right = matches!(
            anchor,
            OverlayAnchor::TopRight | OverlayAnchor::BottomRight | OverlayAnchor::BelowWanted
        );
        let bottom_aligned = matches!(
            anchor,
            OverlayAnchor::BottomLeft | OverlayAnchor::BottomRight | OverlayAnchor::AboveMinimap
        );
        let base_scale = (w / 1920.0).min(h / 1080.0);
        let margin = 32.0 * base_scale;
        let lane_top = h * if right { 0.26 } else { 0.155 };
        let lane_bottom = h * if anchor == OverlayAnchor::AboveMinimap {
            0.655
        } else {
            0.69
        };
        let desired = base_scale * ui_scale.clamp(0.5, 2.5);
        let width = (POLICE_BOARD_WIDTH_1080P * desired).min((w * 0.33 - margin).max(1.0));
        let height = (POLICE_BOARD_PREVIEW_HEIGHT_1080P * desired)
            .min((lane_bottom - lane_top).max(1.0))
            .max(1.0);
        let (left, right_x) = if right {
            (w - margin - width, w - margin)
        } else {
            (margin, margin + width)
        };
        let (top, bottom) = if bottom_aligned {
            (lane_bottom - height, lane_bottom)
        } else {
            (lane_top, lane_top + height)
        };
        Self {
            left,
            top,
            right: right_x,
            bottom,
        }
    }

    pub fn police_board(
        w: f32,
        h: f32,
        ui_scale: f32,
        cfg: &LeonidaConfig,
        effective_anchor: OverlayAnchor,
    ) -> Self {
        Self::default_police_board(w, h, ui_scale, effective_anchor).shifted(
            w,
            h,
            cfg.police.card_offset_x,
            cfg.police.card_offset_y,
        )
    }

    pub fn translation(self, w: f32, h: f32, x: f32, y: f32) -> (f32, f32) {
        (
            (x * w).clamp(-self.left, (w - self.right).max(-self.left)),
            (y * h).clamp(-self.top, (h - self.bottom).max(-self.top)),
        )
    }

    pub fn shifted(self, w: f32, h: f32, x: f32, y: f32) -> Self {
        let (dx, dy) = self.translation(w, h, x, y);
        Self {
            left: self.left + dx,
            right: self.right + dx,
            top: self.top + dy,
            bottom: self.bottom + dy,
        }
    }

    fn contains(self, x: f32, y: f32) -> bool {
        (self.left..=self.right).contains(&x) && (self.top..=self.bottom).contains(&y)
    }
}

impl From<Bounds> for ScreenRect {
    fn from(rect: Bounds) -> Self {
        Self {
            x: rect.left,
            y: rect.top,
            w: rect.right - rect.left,
            h: rect.bottom - rect.top,
        }
    }
}

pub struct LyricsViewport {
    pub hud_scale: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub panel_x: f32,
    pub panel_w: f32,
    pub lyrics_y: f32,
    pub lyrics_h: f32,
    pub veil_left: f32,
    pub veil_right: f32,
    pub veil_top: f32,
    pub veil_bottom: f32,
    pub align: LyricsAlign,
}

impl LyricsViewport {
    pub fn new(
        w: f32,
        h: f32,
        ui_scale: f32,
        music: &MusicLyricsConfig,
        header: bool,
        has_lines: bool,
    ) -> Self {
        // Match the right-side HUD lane above the radio caption band.
        let top = (h * 0.26).ceil();
        let bottom = (h * LYRICS_BOTTOM).floor();
        let room = (bottom - top).max(1.0);
        let scale_ref_header = if header { 104.0 } else { 24.0 };
        let desired = (w / 1920.0).min(h / 1080.0) * ui_scale.clamp(0.5, 2.5);
        let hud_scale = desired.min(room / (scale_ref_header + 260.0 + 24.0));
        let pad_x = (8.0 * hud_scale).ceil();
        let pad_y = (6.0 * hud_scale).ceil();
        let fade_pad = 36.0 * hud_scale;
        let max_panel_w = (w * 0.33).min(MAX_LYRICS_LINE_SURFACE_W as f32) - 2.0 * pad_x;
        let panel_w = (music.width_px.max(280.0) * hud_scale)
            .min(max_panel_w)
            .max(1.0);
        let margin = (music.right_margin_px * hud_scale)
            .clamp(pad_x, (w * 0.33 - panel_w - pad_x).max(pad_x));
        let base_panel_x = w - margin - panel_w;
        let header_h = if header {
            // DirectWrite enforces an 8px font minimum, even at the smallest UI scale.
            (104.0 * hud_scale).max(2.0 * 8.0 * 2.4 + 27.0 * hud_scale)
        } else {
            10.0 * hud_scale
        };
        let footer_h = 10.0 * hud_scale;
        let max_lyrics_h = (bottom - top - header_h - footer_h).max(1.0);
        let lyrics_h = if has_lines {
            let default_full_h = (h * 0.34).max(260.0 * hud_scale).min(max_lyrics_h).max(1.0);
            let lines = music.max_visible_lines.clamp(1, 9);
            let fs = music.font_scale.clamp(0.5, 2.0);
            let active_h = if music.display == ChannelDisplayMode::Bilingual {
                76.0
            } else {
                44.0
            } * fs
                * hud_scale;
            let other_h = 38.0 * fs * hud_scale;
            let active_gap = 22.0 * hud_scale;
            let inactive_gap = 14.0 * hud_scale;
            let vertical_pad = 16.0 * hud_scale;
            let target_h = match lines {
                1 => active_h + vertical_pad,
                2 => active_h + other_h + active_gap + vertical_pad,
                n => {
                    let others = (n - 1) as f32;
                    let inactive_gaps = n.saturating_sub(3) as f32;
                    active_h
                        + others * other_h
                        + 2.0 * active_gap
                        + inactive_gaps * inactive_gap
                        + vertical_pad
                }
            };
            if lines >= 5 {
                target_h.max(default_full_h).min(max_lyrics_h).max(1.0)
            } else {
                target_h.min(max_lyrics_h).max(1.0)
            }
        } else {
            0.0
        };
        let lyrics_y = (h * 0.32)
            .min(bottom - lyrics_h - footer_h)
            .max(top + header_h);
        let base_veil_left = (base_panel_x - fade_pad).max(0.0);
        let base_veil_right = (base_panel_x + panel_w + pad_x).min(w);
        let base_veil_top = (lyrics_y - header_h).max(top);
        let base_veil_bottom = (lyrics_y + lyrics_h + footer_h).min(bottom);
        let bounds = Bounds {
            left: base_veil_left,
            top: base_veil_top,
            right: base_veil_right,
            bottom: base_veil_bottom,
        };
        let (dx, dy) = bounds.translation(w, h, music.offset_x, music.offset_y);
        let veil_left = base_veil_left + dx;
        let veil_right = base_veil_right + dx;
        let veil_top = base_veil_top + dy;
        let veil_bottom = base_veil_bottom + dy;
        let center_frac = ((veil_left + veil_right) * 0.5) / w.max(1.0);
        let align = if center_frac < 0.38 {
            LyricsAlign::Left
        } else if center_frac > 0.62 {
            LyricsAlign::Right
        } else {
            LyricsAlign::Center
        };
        let panel_x = match align {
            LyricsAlign::Right => (veil_right - pad_x - panel_w).max(veil_left),
            LyricsAlign::Left => (veil_left + pad_x).min((veil_right - panel_w).max(veil_left)),
            LyricsAlign::Center => veil_left + ((veil_right - veil_left - panel_w) * 0.5).max(0.0),
        };
        Self {
            hud_scale,
            pad_x,
            pad_y,
            panel_x,
            panel_w,
            lyrics_y: lyrics_y + dy,
            lyrics_h,
            veil_left,
            veil_right,
            veil_top,
            veil_bottom,
            align,
        }
    }

    pub fn bounds(&self) -> Bounds {
        Bounds {
            left: self.veil_left,
            right: self.veil_right,
            top: self.veil_top,
            bottom: self.veil_bottom,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub left: bool,
    pub right: bool,
}

impl Pointer {
    pub fn cursor(self) -> Option<(f32, f32)> {
        ((0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)).then_some((self.x, self.y))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Channel {
    Music,
    Radio,
    Dispatch,
    PoliceBoard,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    channel: Channel,
    x: f32,
    y: f32,
}

impl Placement {
    pub fn apply(self, cfg: &mut LeonidaConfig) {
        match self.channel {
            Channel::Music => (cfg.music.offset_x, cfg.music.offset_y) = (self.x, self.y),
            Channel::Radio => (cfg.radio.offset_x, cfg.radio.offset_y) = (self.x, self.y),
            Channel::Dispatch => {
                (cfg.police.caption_offset_x, cfg.police.caption_offset_y) = (self.x, self.y)
            }
            Channel::PoliceBoard => {
                (cfg.police.card_offset_x, cfg.police.card_offset_y) = (self.x, self.y)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    channel: Channel,
    start: (f32, f32),
    grab: (f32, f32),
}

#[derive(Default)]
pub struct LayoutEditor {
    buttons: Option<(bool, bool)>,
    drag: Option<Drag>,
}

#[derive(Debug, PartialEq)]
pub enum Edit {
    Idle,
    Preview(Placement),
    Save(Placement),
    Cancel,
}

impl LayoutEditor {
    pub fn discard_drag(&mut self) {
        self.drag = None;
    }

    pub fn cancel(&mut self) -> Edit {
        self.buttons = None;
        if self.drag.take().is_some() {
            Edit::Cancel
        } else {
            Edit::Idle
        }
    }

    pub fn update_preview(
        &mut self,
        cfg: &LeonidaConfig,
        pointer: Pointer,
        size: (f32, f32),
    ) -> Edit {
        let (w, h) = size;
        if !w.is_finite()
            || !h.is_finite()
            || w < 1.0
            || h < 1.0
            || !pointer.x.is_finite()
            || !pointer.y.is_finite()
        {
            return self.cancel();
        }
        if self.drag.is_none() && self.buttons == Some((pointer.left, pointer.right)) {
            return Edit::Idle;
        }
        let scale = cfg.render.ui_scale;
        let music = MusicLyricsConfig {
            offset_x: 0.0,
            offset_y: 0.0,
            ..cfg.music.clone()
        };
        let radio = RadioCaptionConfig {
            offset_x: 0.0,
            offset_y: 0.0,
            ..cfg.radio.clone()
        };
        let lyrics_active =
            LyricsViewport::new(w, h, scale, &cfg.music, cfg.music.show_header_card, true);
        let eff_board_anchor = effective_police_anchor(
            cfg,
            cfg.music.display != ChannelDisplayMode::Off,
            (lyrics_active.veil_left + lyrics_active.veil_right) * 0.5,
            w,
        );
        let board_base = Bounds::default_police_board(w, h, scale, cfg.police.anchor);
        let board_current = if cfg.police.card_offset_x == 0.0 && cfg.police.card_offset_y == 0.0 {
            Bounds::default_police_board(w, h, scale, eff_board_anchor)
        } else {
            board_base.shifted(w, h, cfg.police.card_offset_x, cfg.police.card_offset_y)
        };
        self.update(
            cfg,
            pointer,
            size,
            LyricsViewport::new(w, h, scale, &music, music.show_header_card, true).bounds(),
            RadioViewport::new_for_dialogue(w, h, scale, &radio, cfg.npc.native_subtitle_size, 0),
            Bounds::default_dispatch(w, h, scale, cfg),
            board_base,
            board_current,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        cfg: &LeonidaConfig,
        pointer: Pointer,
        size: (f32, f32),
        music: Bounds,
        radio: Bounds,
        dispatch: Bounds,
        board_base: Bounds,
        board_current: Bounds,
    ) -> Edit {
        let (w, h) = size;
        let Some((left, right)) = self.buttons.replace((pointer.left, pointer.right)) else {
            return Edit::Idle;
        };
        if let Some(drag) = self.drag {
            let original = match drag.channel {
                Channel::Music => music,
                Channel::Radio => radio,
                Channel::Dispatch => dispatch,
                Channel::PoliceBoard => board_base,
            };
            let (dx, dy) = original.translation(
                w,
                h,
                drag.start.0 + (pointer.x - drag.grab.0),
                drag.start.1 + (pointer.y - drag.grab.1),
            );
            let placement = Placement {
                channel: drag.channel,
                x: dx / w,
                y: dy / h,
            };
            return if pointer.left {
                Edit::Preview(placement)
            } else {
                self.drag = None;
                if (pointer.x, pointer.y) == drag.grab {
                    Edit::Cancel
                } else {
                    Edit::Save(placement)
                }
            };
        }
        if !(pointer.left && !left || pointer.right && !right) || pointer.cursor().is_none() {
            return Edit::Idle;
        }
        let candidates = [
            (
                Channel::Music,
                music,
                music.shifted(w, h, cfg.music.offset_x, cfg.music.offset_y),
                cfg.music.display,
            ),
            (
                Channel::Radio,
                radio,
                radio.shifted(w, h, cfg.radio.offset_x, cfg.radio.offset_y),
                cfg.radio.display,
            ),
            (
                Channel::Dispatch,
                dispatch,
                dispatch.shifted(
                    w,
                    h,
                    cfg.police.caption_offset_x,
                    cfg.police.caption_offset_y,
                ),
                if cfg.police.show_caption {
                    cfg.police.display
                } else {
                    ChannelDisplayMode::Off
                },
            ),
            (
                Channel::PoliceBoard,
                board_base,
                board_current,
                if cfg.police.show_status_card || cfg.police.show_major_event_banner {
                    cfg.police.display
                } else {
                    ChannelDisplayMode::Off
                },
            ),
        ];
        let hits = candidates
            .into_iter()
            .filter_map(|(channel, original, bounds, display)| {
                if display == ChannelDisplayMode::Off
                    || !bounds.contains(pointer.x * w, pointer.y * h)
                {
                    return None;
                }
                let start = (
                    (bounds.left - original.left) / w,
                    (bounds.top - original.top) / h,
                );
                let distance = (pointer.x * w - (bounds.left + bounds.right) * 0.5)
                    .hypot(pointer.y * h - bounds.top);
                Some((
                    distance,
                    (bounds.right - bounds.left) * (bounds.bottom - bounds.top),
                    Drag {
                        channel,
                        start,
                        grab: (pointer.x, pointer.y),
                    },
                ))
            });
        let Some((_, _, drag)) =
            hits.min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)))
        else {
            return Edit::Idle;
        };
        if pointer.right && !right {
            return Edit::Save(Placement {
                channel: drag.channel,
                x: 0.0,
                y: 0.0,
            });
        }
        self.drag = Some(drag);
        Edit::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigWatcher;

    fn cursor(x: f32, y: f32, left: bool) -> Pointer {
        Pointer {
            x,
            y,
            left,
            right: false,
        }
    }

    #[test]
    fn legacy_config_keeps_comments_and_drag_survives_resize_and_reload() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("LeonidaSub.toml");
        std::fs::write(
            &path,
            "[radio]\nbottom_margin_px=180.0 # custom\n[other]\nkeep=true\n",
        )?;
        let mut watcher = ConfigWatcher::new(path.clone());
        let initial = watcher.reload()?;
        let mut editor = LayoutEditor::default();
        let size = (1920., 1080.);
        editor.update_preview(&initial, cursor(0.5, 0.74, false), size);
        editor.update_preview(&initial, cursor(0.5, 0.74, true), size);
        let next = (3440., 1440.);
        let Edit::Preview(change) = editor.update_preview(&initial, cursor(0.8, 0.14, true), next)
        else {
            panic!()
        };
        let mut cfg = initial.clone();
        change.apply(&mut cfg);
        assert_eq!(watcher.reload()?.radio.offset_y, 0.0);
        let Edit::Save(change) = editor.update_preview(&initial, cursor(0.8, 0.14, false), next)
        else {
            panic!()
        };
        change.apply(&mut cfg);
        watcher.persist(&initial, &cfg)?;
        let disk = watcher.reload()?;
        assert!((disk.radio.offset_y + 0.60).abs() < 1e-6);
        assert_eq!(disk.music.offset_y, 0.0);
        assert_eq!(disk.police.caption_offset_x, 0.0);
        let text = std::fs::read_to_string(path)?;
        assert!(text.contains("# custom") && text.contains("keep=true"));
        Ok(())
    }

    #[test]
    fn relocated_panels_stay_reachable_at_all_display_edges() {
        let mut cfg = LeonidaConfig::default();
        for (w, h) in [
            (800., 600.),
            (1280., 720.),
            (1920., 1080.),
            (3440., 1440.),
            (3840., 2160.),
        ] {
            for scale in [0.5, 1., 2.5] {
                for (x, y) in [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)] {
                    cfg.music.offset_x = x;
                    cfg.music.offset_y = y;
                    cfg.radio.offset_x = x;
                    cfg.radio.offset_y = y;
                    cfg.police.caption_offset_x = x;
                    cfg.police.caption_offset_y = y;
                    for rect in [
                        LyricsViewport::new(w, h, scale, &cfg.music, true, true).bounds(),
                        Bounds::new(w, h, scale, &cfg.radio),
                        Bounds::dispatch(w, h, scale, &cfg),
                    ] {
                        assert!(
                            rect.left >= 0.0
                                && rect.right <= w + 0.001
                                && rect.top >= 0.0
                                && rect.bottom <= h + 0.001,
                            "{rect:?}"
                        );
                        assert!(rect.left < rect.right && rect.top < rect.bottom);
                    }
                }
            }
        }
    }

    #[test]
    fn reentry_ignores_held_buttons_and_hidden_channels() {
        let mut cfg = LeonidaConfig::default();
        let mut editor = LayoutEditor::default();
        let size = (1920., 1080.);
        for p in [
            cursor(0.5, 0.74, true),
            cursor(0.2, 0.20, true),
            cursor(0.2, 0.20, false),
        ] {
            assert_eq!(editor.update_preview(&cfg, p, size), Edit::Idle);
        }
        cfg.radio.display = ChannelDisplayMode::Off;
        for p in [cursor(0.5, 0.74, true), cursor(0.2, 0.20, false)] {
            assert_eq!(editor.update_preview(&cfg, p, size), Edit::Idle);
        }
        editor.update_preview(&cfg, cursor(0.8, 0.5, true), size);
        assert_eq!(
            editor.update_preview(&cfg, cursor(f32::NAN, 0.5, false), size),
            Edit::Cancel
        );
        assert_eq!(
            editor.update_preview(&cfg, cursor(0.1, 0.1, false), size),
            Edit::Idle
        );
    }

    #[test]
    fn lyrics_right_edge_hugs_panel_and_allows_rightward_shift() {
        let mut cfg = LeonidaConfig::default();
        cfg.music.right_margin_px = 180.0;
        let vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert!(
            vp.veil_right < 1920.0 - 100.0,
            "veil_right={}",
            vp.veil_right
        );

        // Clicking in the empty margin to the right of the lyrics panel should not start a drag.
        let mut editor = LayoutEditor::default();
        let right_margin_x = (vp.veil_right + 40.0) / 1920.0;
        let mid_y = (vp.veil_top + vp.veil_bottom) * 0.5 / 1080.0;
        editor.update_preview(&cfg, cursor(right_margin_x, mid_y, false), (1920.0, 1080.0));
        editor.update_preview(&cfg, cursor(right_margin_x, mid_y, true), (1920.0, 1080.0));
        assert_eq!(
            editor.update_preview(
                &cfg,
                cursor(right_margin_x - 0.05, mid_y, true),
                (1920.0, 1080.0)
            ),
            Edit::Idle
        );

        // Positive offset_x should move the lyrics panel rightward up to the screen edge.
        cfg.music.offset_x = 0.05;
        let shifted = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert!(shifted.panel_x > vp.panel_x);
        assert!(shifted.veil_right <= 1920.0 + 1e-3);
    }

    #[test]
    fn radio_and_dispatch_bounds_expand_at_high_scale_or_large_subtitle_size() {
        let mut cfg = LeonidaConfig::default();
        let base_radio = Bounds::new(1280.0, 720.0, 1.0, &cfg.radio);
        let scaled_radio =
            Bounds::new_for_dialogue(1280.0, 720.0, 1.5, &cfg.radio, NativeSubtitleSize::Large, 2);
        assert!(scaled_radio.bottom < base_radio.bottom);
        assert!(scaled_radio.bottom - scaled_radio.top > base_radio.bottom - base_radio.top);

        let base_dispatch = Bounds::default_dispatch(1280.0, 720.0, 1.0, &cfg);
        let story_floor = 720.0 - 69.0 * (720.0 / 1080.0);
        assert!((base_dispatch.top - story_floor).abs() < 1e-4);
        cfg.npc.native_subtitle_size = NativeSubtitleSize::Large;
        let large_dispatch = Bounds::default_dispatch(1280.0, 720.0, 1.5, &cfg);
        assert!(large_dispatch.top >= story_floor - 1e-4);
        assert!(
            large_dispatch.right - large_dispatch.left > base_dispatch.right - base_dispatch.left
        );
    }

    #[test]
    fn preview_hit_box_matches_large_native_subtitle_radio_bounds() {
        let size = (1920.0, 1080.0);
        let mut cfg = LeonidaConfig::default();
        cfg.npc.native_subtitle_size = NativeSubtitleSize::Large;

        let medium_bounds = RadioViewport::new(size.0, size.1, cfg.render.ui_scale, &cfg.radio);
        let large_bounds = RadioViewport::new_for_dialogue(
            size.0,
            size.1,
            cfg.render.ui_scale,
            &cfg.radio,
            cfg.npc.native_subtitle_size,
            0,
        );
        assert!(
            large_bounds.top < medium_bounds.top,
            "large={large_bounds:?} medium={medium_bounds:?}"
        );

        let hit_y = (large_bounds.top + medium_bounds.top) * 0.5 / size.1;
        let mut editor = LayoutEditor::default();
        assert_eq!(
            editor.update_preview(&cfg, cursor(0.5, hit_y, false), size),
            Edit::Idle
        );
        assert_eq!(
            editor.update_preview(&cfg, cursor(0.5, hit_y, true), size),
            Edit::Idle
        );
        let Edit::Save(placement) =
            editor.update_preview(&cfg, cursor(0.5, hit_y - 0.10, false), size)
        else {
            panic!("expected hit on expanded large-subtitle radio preview bounds");
        };
        let mut updated = cfg.clone();
        placement.apply(&mut updated);
        assert!((updated.radio.offset_y + 0.10).abs() < 1e-5);
        assert_eq!(updated.music.offset_y, 0.0);
        assert_eq!(updated.police.caption_offset_y, 0.0);
    }

    #[test]
    fn lyrics_auto_aligns_by_horizontal_zone_and_hugs_edges() {
        let mut cfg = LeonidaConfig::default();
        let default_vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert_eq!(default_vp.align, LyricsAlign::Right);

        cfg.music.offset_x = -1.0;
        let left_vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert_eq!(left_vp.align, LyricsAlign::Left);
        assert!(left_vp.veil_left <= 0.01);
        assert!((left_vp.panel_x - (left_vp.veil_left + left_vp.pad_x)).abs() < 1e-3);

        cfg.music.offset_x = -0.36;
        let center_vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert_eq!(center_vp.align, LyricsAlign::Center);
    }

    #[test]
    fn lyrics_height_shrinks_for_few_lines_and_hugs_top_and_bottom_edges() {
        let mut cfg = LeonidaConfig::default();
        cfg.music.max_visible_lines = 1;
        let one_line = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        cfg.music.max_visible_lines = 2;
        let two_lines = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        cfg.music.max_visible_lines = 5;
        let five_lines = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);

        assert!(one_line.lyrics_h < two_lines.lyrics_h);
        assert!(two_lines.lyrics_h < five_lines.lyrics_h);
        assert!(one_line.bounds().bottom - one_line.bounds().top < 140.0);

        cfg.music.max_visible_lines = 1;
        cfg.music.offset_y = -1.0;
        let top_vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert!(top_vp.veil_top <= 0.01);
        assert!(top_vp.lyrics_y <= 15.0);

        cfg.music.offset_y = 1.0;
        let bot_vp = LyricsViewport::new(1920.0, 1080.0, 1.0, &cfg.music, false, true);
        assert!((bot_vp.veil_bottom - 1080.0).abs() < 0.01);
        assert!(1080.0 - (bot_vp.lyrics_y + bot_vp.lyrics_h) <= 15.0);
    }

    #[test]
    fn police_board_drag_preserves_auto_flipped_start_resets_and_hides_when_disabled() {
        let size = (1920.0, 1080.0);
        let mut cfg = LeonidaConfig::default();
        // Move lyrics to left so the default TopLeft police board auto-flips to TopRight.
        cfg.music.offset_x = -0.8;
        let lyrics_vp = LyricsViewport::new(size.0, size.1, 1.0, &cfg.music, false, true);
        let eff = effective_police_anchor(
            &cfg,
            true,
            (lyrics_vp.veil_left + lyrics_vp.veil_right) * 0.5,
            size.0,
        );
        assert_eq!(eff, OverlayAnchor::TopRight);

        let flipped_bounds = Bounds::default_police_board(size.0, size.1, 1.0, eff);
        let grab_x = (flipped_bounds.left + flipped_bounds.right) * 0.5 / size.0;
        let grab_y = (flipped_bounds.top + flipped_bounds.bottom) * 0.5 / size.1;

        let mut editor = LayoutEditor::default();
        assert_eq!(
            editor.update_preview(&cfg, cursor(grab_x, grab_y, false), size),
            Edit::Idle
        );
        assert_eq!(
            editor.update_preview(&cfg, cursor(grab_x, grab_y, true), size),
            Edit::Idle
        );
        let Edit::Save(placement) =
            editor.update_preview(&cfg, cursor(grab_x, grab_y + 0.10, false), size)
        else {
            panic!("expected police board drag to save");
        };
        let mut moved = cfg.clone();
        placement.apply(&mut moved);
        // Should stay on the right side (no jump back to left) and shift down by ~0.10.
        assert!(moved.police.card_offset_x > 0.5);
        assert!(moved.police.card_offset_y > 0.15);
        // Once manually positioned, moving lyrics back to right must not auto-flip the board.
        moved.music.offset_x = 0.0;
        assert_eq!(
            effective_police_anchor(&moved, true, 1600.0, size.0),
            moved.police.anchor
        );

        // Right-click resets card_offset back to (0, 0).
        let moved_bounds = Bounds::police_board(size.0, size.1, 1.0, &moved, moved.police.anchor);
        let rx = (moved_bounds.left + moved_bounds.right) * 0.5 / size.0;
        let ry = (moved_bounds.top + moved_bounds.bottom) * 0.5 / size.1;
        let mut reset_editor = LayoutEditor::default();
        reset_editor.update_preview(&moved, cursor(rx, ry, false), size);
        let Edit::Save(reset_place) = reset_editor.update_preview(
            &moved,
            Pointer {
                x: rx,
                y: ry,
                left: false,
                right: true,
            },
            size,
        ) else {
            panic!("expected right-click on police board to reset");
        };
        reset_place.apply(&mut moved);
        assert_eq!(moved.police.card_offset_x, 0.0);
        assert_eq!(moved.police.card_offset_y, 0.0);

        // When both status card and event banner are off (captions-only mode), board is not hit-testable.
        cfg.police.show_status_card = false;
        cfg.police.show_major_event_banner = false;
        let mut hidden_editor = LayoutEditor::default();
        hidden_editor.update_preview(&cfg, cursor(grab_x, grab_y, false), size);
        hidden_editor.update_preview(&cfg, cursor(grab_x, grab_y, true), size);
        assert_eq!(
            hidden_editor.update_preview(&cfg, cursor(grab_x, grab_y + 0.10, false), size),
            Edit::Idle
        );
    }
}
