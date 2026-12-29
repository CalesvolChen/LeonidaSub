use crate::abi::{HostApi, Overlay, BLOCK_MOUSE, MOUSE_LEFT, MOUSE_RIGHT};
use leonida_core::config::{ChannelDisplayMode, LeonidaConfig};
use leonida_core::placement::{
    effective_police_anchor, Bounds, Edit, LayoutEditor, LyricsViewport, Pointer, RadioViewport,
};

#[derive(Default)]
pub(super) struct Editor {
    layout: LayoutEditor,
    owns_mouse: bool,
}

impl Editor {
    pub fn release(&mut self, host: &HostApi, panel_open: bool) {
        self.layout.cancel();
        if self.owns_mouse {
            (host.input.set_cursor_visible)(host.input.ctx, false);
            if !panel_open {
                (host.input.focus)(host.input.ctx, false);
            }
            self.owns_mouse = false;
        }
    }

    pub fn update(
        &mut self,
        host: &HostApi,
        cfg: &LeonidaConfig,
        (w, h): (f32, f32),
        editing: bool,
        panel_open: bool,
    ) -> (Option<(f32, f32)>, Edit) {
        let input = host.input;
        let Some(buttons) = host.input_more.mouse_buttons.filter(|_| {
            editing
                && w >= 16.0
                && h >= 16.0
                && (input.window_focused)()
                && (input.focus)(input.ctx, true)
        }) else {
            self.release(host, panel_open);
            return (None, Edit::Idle);
        };
        if !self.owns_mouse {
            (input.set_cursor_visible)(input.ctx, true);
            self.owns_mouse = true;
        }
        let (mut x, mut y) = (0.0, 0.0);
        if !unsafe { (input.pointer_pos)(&mut x, &mut y) } {
            self.release(host, panel_open);
            return (None, Edit::Idle);
        }
        (input.block_title)(input.ctx, BLOCK_MOUSE);
        let buttons = unsafe { buttons(host.input_more.ctx) };
        let pointer = Pointer {
            x: x / w,
            y: y / h,
            left: buttons & MOUSE_LEFT != 0,
            right: buttons & MOUSE_RIGHT != 0,
        };
        let edit = self.layout.update_preview(cfg, pointer, (w, h));
        (pointer.cursor(), edit)
    }
}

pub(super) fn draw(overlay: &Overlay, cfg: &LeonidaConfig) {
    let (w, h, scale) = (overlay.width, overlay.height, cfg.render.ui_scale);
    let frame = |rect: Bounds| {
        let mint = [0.44, 0.90, 0.81, 0.94];
        overlay.outline(
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            mint,
            6.0,
            1.5,
        );
        overlay.rect(
            (rect.left + rect.right) * 0.5 - 15.0,
            rect.top + 3.0,
            30.0,
            3.0,
            mint,
            1.5,
        );
    };
    let lyrics_bounds = (cfg.music.display != ChannelDisplayMode::Off).then(|| {
        LyricsViewport::new(w, h, scale, &cfg.music, cfg.music.show_header_card, true).bounds()
    });
    if let Some(bounds) = lyrics_bounds {
        frame(bounds);
    }
    if cfg.radio.display != ChannelDisplayMode::Off {
        frame(RadioViewport::new_for_dialogue(
            w,
            h,
            scale,
            &cfg.radio,
            cfg.npc.native_subtitle_size,
            0,
        ));
    }
    if cfg.police.display != ChannelDisplayMode::Off {
        if cfg.police.show_caption {
            frame(Bounds::dispatch(w, h, scale, cfg));
        }
        if cfg.police.show_status_card || cfg.police.show_major_event_banner {
            let eff_anchor = effective_police_anchor(
                cfg,
                lyrics_bounds.is_some(),
                lyrics_bounds.map_or(0.0, |b| (b.left + b.right) * 0.5),
                w,
            );
            frame(Bounds::police_board(w, h, scale, cfg, eff_anchor));
        }
    }
}

pub(super) fn draw_cursor(overlay: &Overlay, nx: f32, ny: f32) {
    let scale = (overlay.width / 1920.0)
        .min(overlay.height / 1080.0)
        .max(0.75);
    let x = nx * overlay.width;
    let y = ny * overlay.height;
    let dark = [16.0 / 255.0, 25.0 / 255.0, 34.0 / 255.0, 0.96];
    let bright = [1.0, 1.0, 1.0, 1.0];
    overlay.circle(x, y, 8.0 * scale, dark, 4.5 * scale);
    overlay.circle(x, y, 8.0 * scale, bright, 2.0 * scale);
    overlay.circle(x, y, 3.5 * scale, dark, 0.0);
    overlay.circle(x, y, 2.0 * scale, bright, 0.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::test_overlay::{make_mock_overlay, MockOverlayState};
    use leonida_core::snapshot::NativeSubtitleSize;
    use parking_lot::Mutex;

    #[test]
    fn radio_preview_frame_aligns_with_large_native_subtitle_size() {
        static OUTLINES: Mutex<Vec<(f32, f32, f32, f32)>> = Mutex::new(Vec::new());
        unsafe extern "C" fn capture_outline(
            _: usize,
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
        ) {
            OUTLINES.lock().push((x, y, w, h));
        }

        let state = MockOverlayState::default();
        let mut overlay = make_mock_overlay(&state);
        overlay.outline = capture_outline;

        let mut cfg = LeonidaConfig::default();
        cfg.music.display = ChannelDisplayMode::Off;
        cfg.police.display = ChannelDisplayMode::Off;
        cfg.radio.display = ChannelDisplayMode::Bilingual;
        cfg.npc.native_subtitle_size = NativeSubtitleSize::Large;

        OUTLINES.lock().clear();
        draw(&overlay, &cfg);

        let expected = RadioViewport::new_for_dialogue(
            overlay.width,
            overlay.height,
            cfg.render.ui_scale,
            &cfg.radio,
            cfg.npc.native_subtitle_size,
            0,
        );
        let outlines = OUTLINES.lock();
        assert_eq!(outlines.len(), 1);
        let (x, y, w, h) = outlines[0];
        assert!((x - expected.left).abs() < 0.01);
        assert!((y - expected.top).abs() < 0.01);
        assert!((w - (expected.right - expected.left)).abs() < 0.01);
        assert!((h - (expected.bottom - expected.top)).abs() < 0.01);
    }

    #[test]
    fn police_board_preview_frame_follows_visibility_and_offset() {
        static OUTLINES: Mutex<Vec<(f32, f32, f32, f32)>> = Mutex::new(Vec::new());
        unsafe extern "C" fn capture_outline(
            _: usize,
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
            _: f32,
        ) {
            OUTLINES.lock().push((x, y, w, h));
        }

        let state = MockOverlayState::default();
        let mut overlay = make_mock_overlay(&state);
        overlay.outline = capture_outline;

        let mut cfg = LeonidaConfig::default();
        cfg.music.display = ChannelDisplayMode::Off;
        cfg.radio.display = ChannelDisplayMode::Off;
        cfg.police.display = ChannelDisplayMode::Bilingual;
        cfg.police.show_caption = true;
        cfg.police.show_status_card = false;
        cfg.police.show_major_event_banner = false;

        OUTLINES.lock().clear();
        draw(&overlay, &cfg);
        assert_eq!(OUTLINES.lock().len(), 1);

        cfg.police.show_status_card = true;
        cfg.police.card_offset_x = -0.1;
        cfg.police.card_offset_y = 0.05;
        OUTLINES.lock().clear();
        draw(&overlay, &cfg);
        let expected = Bounds::police_board(
            overlay.width,
            overlay.height,
            cfg.render.ui_scale,
            &cfg,
            cfg.police.anchor,
        );
        let outlines = OUTLINES.lock();
        assert_eq!(outlines.len(), 2);
        let (x, y, w, h) = outlines[1];
        assert!((x - expected.left).abs() < 0.01);
        assert!((y - expected.top).abs() < 0.01);
        assert!((w - (expected.right - expected.left)).abs() < 0.01);
        assert!((h - (expected.bottom - expected.top)).abs() < 0.01);
    }
}
