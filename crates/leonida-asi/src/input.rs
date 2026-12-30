use crate::{
    emergency_hide_overlay_hwnd, HIDE_ON_INTERRUPT, IS_PRIMARY_INSTANCE, OVERLAY_HWND_RAW,
};
use leonida_core::config::HotkeysConfig;
use leonida_core::controls::{
    Chord, ALT, CTRL, SHIFT, XINPUT_A, XINPUT_B, XINPUT_BACK, XINPUT_DPAD_DOWN, XINPUT_DPAD_LEFT,
    XINPUT_DPAD_RIGHT, XINPUT_DPAD_UP, XINPUT_LEFT_SHOULDER, XINPUT_LEFT_THUMB,
    XINPUT_RIGHT_SHOULDER, XINPUT_RIGHT_THUMB, XINPUT_START, XINPUT_X, XINPUT_Y,
};
use leonida_core::placement::Pointer;
use leonida_probe::types::Bool;
use leonida_vicehook::ViceHook;
use parking_lot::Mutex;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, GUITHREADINFO,
};

struct Keyboard {
    target: usize,
    hotkeys: HotkeysConfig,
    panel_open: bool,
    pending: Vec<Chord>,
}

static KEYBOARD: Mutex<Option<Keyboard>> = Mutex::new(None);

pub fn detach() {
    *KEYBOARD.lock() = None;
}

pub fn attach(target: usize, hotkeys: &HotkeysConfig, panel_open: bool) {
    *KEYBOARD.lock() = Some(Keyboard {
        target,
        hotkeys: hotkeys.clone(),
        panel_open,
        pending: Vec::new(),
    });
}

pub fn update(hotkeys: &HotkeysConfig, panel_open: bool) {
    if let Some(state) = KEYBOARD.lock().as_mut() {
        state.hotkeys = hotkeys.clone();
        state.panel_open = panel_open;
    }
}

pub fn poll_xinput_buttons() -> Option<u16> {
    use std::sync::OnceLock;
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    #[repr(C)]
    #[derive(Default)]
    struct XInputGamepad {
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct XInputState {
        packet_number: u32,
        gamepad: XInputGamepad,
    }

    type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
    static FN: OnceLock<Option<XInputGetStateFn>> = OnceLock::new();
    let get_state = (*FN.get_or_init(|| unsafe {
        for dll in [
            w!("xinput1_4.dll"),
            w!("xinput1_3.dll"),
            w!("xinput9_1_0.dll"),
        ] {
            let hmod = GetModuleHandleW(dll).or_else(|_| LoadLibraryW(dll));
            if let Ok(m) = hmod {
                if !m.is_invalid() {
                    if let Some(proc) = GetProcAddress(m, s!("XInputGetState")) {
                        return Some(core::mem::transmute_copy(&proc));
                    }
                }
            }
        }
        None
    }))?;

    let mut merged = 0u16;
    let mut any_connected = false;
    for user in 0..4u32 {
        let mut state = XInputState::default();
        if unsafe { get_state(user, &mut state) } == 0 {
            any_connected = true;
            merged |= state.gamepad.buttons;
        }
    }
    any_connected.then_some(merged)
}

const SONY_VID: u16 = 0x054C;
const SONY_PLAYSTATION_PIDS: &[u16] = &[
    0x0CE6, // DualSense
    0x0DF2, // DualSense Edge
    0x05C4, // DualShock 4 v1
    0x09CC, // DualShock 4 v2
    0x0BA0, // DualShock 4 USB wireless adaptor
];

fn is_sony_playstation_pad(vid: u16, pid: u16) -> bool {
    vid == SONY_VID && SONY_PLAYSTATION_PIDS.contains(&pid)
}

/// Map Windows WinMM / DirectInput DualSense & DualShock 4 (`dwButtons` + `dwPOV`) onto XInput bitmask.
fn map_sony_winmm_buttons(dw_buttons: u32, dw_pov: u32) -> u16 {
    let mut out = 0u16;
    if dw_buttons & (1 << 0) != 0 {
        out |= XINPUT_X; // Square
    }
    if dw_buttons & (1 << 1) != 0 {
        out |= XINPUT_A; // Cross
    }
    if dw_buttons & (1 << 2) != 0 {
        out |= XINPUT_B; // Circle
    }
    if dw_buttons & (1 << 3) != 0 {
        out |= XINPUT_Y; // Triangle
    }
    if dw_buttons & (1 << 4) != 0 {
        out |= XINPUT_LEFT_SHOULDER; // L1
    }
    if dw_buttons & (1 << 5) != 0 {
        out |= XINPUT_RIGHT_SHOULDER; // R1
    }
    if dw_buttons & (1 << 8) != 0 {
        out |= XINPUT_BACK; // Create / Share
    }
    if dw_buttons & (1 << 9) != 0 {
        out |= XINPUT_START; // Options
    }
    if dw_buttons & (1 << 10) != 0 {
        out |= XINPUT_LEFT_THUMB; // L3
    }
    if dw_buttons & (1 << 11) != 0 {
        out |= XINPUT_RIGHT_THUMB; // R3
    }
    if dw_pov < 36_000 {
        if dw_pov <= 4_500 || dw_pov >= 31_500 {
            out |= XINPUT_DPAD_UP;
        }
        if (4_500..=13_500).contains(&dw_pov) {
            out |= XINPUT_DPAD_RIGHT;
        }
        if (13_500..=22_500).contains(&dw_pov) {
            out |= XINPUT_DPAD_DOWN;
        }
        if (22_500..=31_500).contains(&dw_pov) {
            out |= XINPUT_DPAD_LEFT;
        }
    }
    out
}

pub fn poll_winmm_playstation_buttons() -> Option<u16> {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use windows::core::{s, w};
    use windows::Win32::Media::Multimedia::{
        JOYCAPSW, JOYINFOEX, JOY_RETURNBUTTONS, JOY_RETURNPOV,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    type JoyGetNumDevsFn = unsafe extern "system" fn() -> u32;
    type JoyGetDevCapsWFn = unsafe extern "system" fn(usize, *mut JOYCAPSW, u32) -> u32;
    type JoyGetPosExFn = unsafe extern "system" fn(u32, *mut JOYINFOEX) -> u32;

    struct WinmmFns {
        num_devs: JoyGetNumDevsFn,
        dev_caps: JoyGetDevCapsWFn,
        pos_ex: JoyGetPosExFn,
    }

    static FNS: OnceLock<Option<WinmmFns>> = OnceLock::new();
    let fns = FNS
        .get_or_init(|| unsafe {
            let m = GetModuleHandleW(w!("winmm.dll"))
                .or_else(|_| LoadLibraryW(w!("winmm.dll")))
                .ok()?;
            if m.is_invalid() {
                return None;
            }
            let num_devs = GetProcAddress(m, s!("joyGetNumDevs"))?;
            let dev_caps = GetProcAddress(m, s!("joyGetDevCapsW"))?;
            let pos_ex = GetProcAddress(m, s!("joyGetPosEx"))?;
            Some(WinmmFns {
                num_devs: core::mem::transmute_copy(&num_devs),
                dev_caps: core::mem::transmute_copy(&dev_caps),
                pos_ex: core::mem::transmute_copy(&pos_ex),
            })
        })
        .as_ref()?;

    struct ScanCache {
        last_scan: Option<Instant>,
        ps_mask: u16,
    }
    static CACHE: Mutex<ScanCache> = Mutex::new(ScanCache {
        last_scan: None,
        ps_mask: 0,
    });

    let ps_mask = {
        let mut cache = CACHE.lock();
        let should_scan = cache
            .last_scan
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if should_scan {
            let count = unsafe { (fns.num_devs)() }.min(16);
            let mut mask = 0u16;
            for id in 0..count {
                let mut caps = JOYCAPSW::default();
                if unsafe { (fns.dev_caps)(id as usize, &mut caps, size_of::<JOYCAPSW>() as u32) }
                    == 0
                    && is_sony_playstation_pad(caps.wMid, caps.wPid)
                {
                    mask |= 1u16 << id;
                }
            }
            cache.ps_mask = mask;
            cache.last_scan = Some(Instant::now());
        }
        cache.ps_mask
    };

    if ps_mask == 0 {
        return None;
    }

    let mut merged = 0u16;
    let mut any_connected = false;
    for id in 0..16u32 {
        if ps_mask & (1u16 << id) == 0 {
            continue;
        }
        let mut info = JOYINFOEX {
            dwSize: size_of::<JOYINFOEX>() as u32,
            dwFlags: (JOY_RETURNBUTTONS | JOY_RETURNPOV) as u32,
            ..Default::default()
        };
        if unsafe { (fns.pos_ex)(id, &mut info) } == 0 {
            any_connected = true;
            merged |= map_sony_winmm_buttons(info.dwButtons, info.dwPOV);
        }
    }
    any_connected.then_some(merged)
}

pub fn accepts_input(target: usize) -> bool {
    let owner = HWND(target as *mut _);
    unsafe {
        let foreground = GetForegroundWindow();
        if (!foreground.0.is_null() && IsWindow(foreground).as_bool() && foreground != owner)
            || !IsWindowVisible(owner).as_bool()
            || IsIconic(owner).as_bool()
        {
            return false;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let thread = GetWindowThreadProcessId(owner, None);
        if thread == 0
            || GetGUIThreadInfo(thread, &mut info).is_err()
            || info.hwndActive != owner
            || info.hwndFocus != owner
            || !info.hwndCaret.0.is_null()
            || !info.hwndMenuOwner.0.is_null()
        {
            return false;
        }
        let ime = ImmGetContext(owner);
        if ime.0.is_null() {
            return true;
        }
        let composing = ImmGetCompositionStringW(ime, GCS_COMPSTR, None, 0) > 0;
        let _ = ImmReleaseContext(owner, ime);
        !composing
    }
}

pub fn pointer(vh: &ViceHook, target: usize, size: (f32, f32)) -> Option<Pointer> {
    if let Some(mouse) = vh.get_mouse_state() {
        return Some(Pointer {
            x: mouse.x,
            y: mouse.y,
            left: mouse.buttons & 1 != 0,
            right: mouse.buttons & 2 != 0,
        });
    }
    let mut point = POINT::default();
    unsafe {
        GetCursorPos(&mut point).ok()?;
        ScreenToClient(HWND(target as *mut _), &mut point)
            .ok()
            .ok()?;
        Some(Pointer {
            x: point.x as f32 / size.0,
            y: point.y as f32 / size.1,
            left: GetAsyncKeyState(VK_LBUTTON.0.into()) < 0,
            right: GetAsyncKeyState(VK_RBUTTON.0.into()) < 0,
        })
    }
}

pub fn take(in_view: bool) -> Option<Vec<Chord>> {
    let (target, open, pending) = {
        let mut queue = KEYBOARD.lock();
        let state = queue.as_mut()?;
        (
            state.target,
            state.panel_open,
            std::mem::take(&mut state.pending),
        )
    };
    if !in_view || ((open || !pending.is_empty()) && !accepts_input(target)) {
        return None;
    }
    Some(pending)
}

pub unsafe extern "C" fn on_keyboard(
    vk: u32,
    _repeats: u16,
    _scan_code: u8,
    _is_extended: Bool,
    with_alt: Bool,
    was_down: Bool,
    is_up: Bool,
) {
    if !IS_PRIMARY_INSTANCE.load(Ordering::Relaxed) || is_up != 0 || was_down != 0 {
        return;
    }
    let down = |key| GetKeyState(key) < 0;
    if vk == 0x1b && with_alt == 0 && !down(0x11) && !down(0x10) && !down(0x5b) && !down(0x5c) {
        let panel_target = KEYBOARD
            .lock()
            .as_ref()
            .and_then(|s| s.panel_open.then_some(s.target));
        if let Some(target) = panel_target.filter(|&target| accepts_input(target)) {
            if let Some(state) = KEYBOARD.lock().as_mut().filter(|s| s.target == target) {
                state.pending.push(Chord { vk: 0x1b, mods: 0 });
            }
            return;
        }
    }
    if Chord::interrupts(vk, with_alt != 0) {
        if vk == 0x1b {
            crate::EXIT_PREVIEW.store(true, Ordering::Release);
        }
        HIDE_ON_INTERRUPT.store(true, Ordering::Release);
        emergency_hide_overlay_hwnd(OVERLAY_HWND_RAW.load(Ordering::Acquire));
        return;
    }
    if !Chord::accepts_key(vk) {
        return;
    }
    if down(0x5b) || down(0x5c) {
        return;
    }
    let key = Chord {
        vk,
        mods: (u8::from(down(0x11)) * CTRL)
            | (u8::from(down(0x10)) * SHIFT)
            | (u8::from(with_alt != 0 || down(0x12)) * ALT),
    };
    let Some(target) = KEYBOARD.lock().as_ref().and_then(|state| {
        (state.panel_open || !state.pending.is_empty() || state.hotkeys.action(key).is_some())
            .then_some(state.target)
    }) else {
        return;
    };
    if accepts_input(target) {
        if let Some(state) = KEYBOARD.lock().as_mut().filter(|s| s.target == target) {
            state.pending.push(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use leonida_core::controls::DEFAULT_PANEL_PAD_MASK;

    #[test]
    fn sony_dualsense_winmm_mapping_matches_xinput_panel_controls() {
        assert!(is_sony_playstation_pad(0x054C, 0x0CE6));
        assert!(is_sony_playstation_pad(0x054C, 0x0DF2));
        assert!(is_sony_playstation_pad(0x054C, 0x09CC));
        assert!(!is_sony_playstation_pad(0x045E, 0x02EA)); // Xbox controller

        // L1 (bit 4) + R1 (bit 5) + D-Pad Down (18000) triggers default panel chord.
        assert_eq!(
            map_sony_winmm_buttons((1 << 4) | (1 << 5), 18_000),
            DEFAULT_PANEL_PAD_MASK
        );
        // Cross (bit 1 -> A), Circle (bit 2 -> B), Square (bit 0 -> X), Triangle (bit 3 -> Y).
        assert_eq!(map_sony_winmm_buttons(1 << 1, 0xFFFF), XINPUT_A);
        assert_eq!(map_sony_winmm_buttons(1 << 2, 0xFFFF), XINPUT_B);
        assert_eq!(map_sony_winmm_buttons(1 << 0, 0xFFFF), XINPUT_X);
        assert_eq!(map_sony_winmm_buttons(1 << 3, 0xFFFF), XINPUT_Y);
        // Create (bit 8 -> Back), Options (bit 9 -> Start), L3 (bit 10), R3 (bit 11).
        assert_eq!(
            map_sony_winmm_buttons((1 << 8) | (1 << 9) | (1 << 10) | (1 << 11), 0xFFFF),
            XINPUT_BACK | XINPUT_START | XINPUT_LEFT_THUMB | XINPUT_RIGHT_THUMB
        );
        // Cardinal + diagonal POV directions.
        assert_eq!(map_sony_winmm_buttons(0, 0), XINPUT_DPAD_UP);
        assert_eq!(map_sony_winmm_buttons(0, 9_000), XINPUT_DPAD_RIGHT);
        assert_eq!(map_sony_winmm_buttons(0, 27_000), XINPUT_DPAD_LEFT);
        assert_eq!(
            map_sony_winmm_buttons(0, 31_500),
            XINPUT_DPAD_UP | XINPUT_DPAD_LEFT
        );
        assert_eq!(map_sony_winmm_buttons(0, 65_535), 0);
    }
}
