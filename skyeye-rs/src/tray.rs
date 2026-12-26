use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;
use std::thread;

use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, ShellExecuteW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON,
    HMENU, ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP,
    WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::overlay::{OverlayPatch, POLICY_MODES, POSITIONS, REACTIVE_PRESETS, STYLES, THEMES};
use crate::state::AppState;

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_CLOSE_TRAY: u32 = WM_APP + 2;

const CMD_OPEN_STUDIO: u32 = 900;
const CMD_STYLE_BASE: u32 = 1000;
const CMD_REACTIVE_BASE: u32 = 1050;
const CMD_POLICY_BASE: u32 = 1075;
const CMD_THEME_BASE: u32 = 1100;
const CMD_POS_BASE: u32 = 1200;
const CMD_SCALE_BASE: u32 = 1300;
const CMD_OPACITY_BASE: u32 = 1400;
const CMD_TOGGLE_HIGH_IMPACT: u32 = 1500;
const CMD_TOGGLE_PAUSE: u32 = 1501;
const CMD_QUIT: u32 = 1502;
const CMD_TOGGLE_XRAY: u32 = 1503;
const CMD_TOGGLE_STARTUP: u32 = 1504;

const SCALE_PRESETS: [f32; 5] = [0.6, 0.8, 1.0, 1.2, 1.5];
const OPACITY_PRESETS: [f32; 4] = [0.4, 0.6, 0.8, 1.0];

#[derive(Clone)]
pub struct TrayHandle {
    hwnd: Arc<AtomicIsize>,
    running: Arc<AtomicBool>,
}

impl TrayHandle {
    pub fn disabled() -> Self {
        Self {
            hwnd: Arc::new(AtomicIsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn spawn(state: Arc<AppState>) -> Self {
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let slot = Arc::clone(&hwnd_slot);
        let run = Arc::clone(&running);
        let _ = thread::Builder::new()
            .name("skyeye-tray".to_string())
            .spawn(move || tray_thread(state, slot, run));
        Self {
            hwnd: hwnd_slot,
            running,
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let raw = self.hwnd.swap(0, Ordering::AcqRel);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(HWND(raw as *mut _), WM_CLOSE_TRAY, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct TrayCtx {
    state: Arc<AppState>,
    nid: NOTIFYICONDATAW,
    icon_added: bool,
}

unsafe fn create_skyeye_tray_icon() -> HICON {
    const SZ: i32 = 32;
    let mem_dc = CreateCompatibleDC(None);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SZ,
            biHeight: -SZ,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(hbm_color) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(mem_dc);
        return HICON::default();
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(hbm_color);
        let _ = DeleteDC(mem_dc);
        return HICON::default();
    }

    let old = SelectObject(mem_dc, hbm_color);
    let px = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (SZ * SZ * 4) as usize);
    let cx = 15.5f32;
    let cy = 15.5f32;
    for y in 0..SZ {
        for x in 0..SZ {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let r = (dx * dx + dy * dy).sqrt();
            let idx = ((y * SZ + x) * 4) as usize;

            let (mut cr, mut cg, mut cb, mut ca) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            if r < 14.5 {
                let bg_a = ((14.5 - r) / 2.0).clamp(0.0, 1.0) * 0.88;
                cr = 8.0 * bg_a;
                cg = 28.0 * bg_a;
                cb = 34.0 * bg_a;
                ca = bg_a;
            }
            let d_ring = (r - 11.8).abs();
            if d_ring < 1.9 {
                let aa = (1.0 - d_ring / 1.9).clamp(0.0, 1.0);
                cr = 34.0 * aa + cr * (1.0 - aa);
                cg = 211.0 * aa + cg * (1.0 - aa);
                cb = 238.0 * aa + cb * (1.0 - aa);
                ca = aa + ca * (1.0 - aa);
            }
            if r < 6.0 {
                let k = (1.0 - r / 6.0).clamp(0.0, 1.0);
                let aa = (k * 1.1).clamp(0.0, 1.0);
                let tr = 45.0 + 195.0 * k;
                let tg = 212.0 + 43.0 * k;
                let tb = 191.0 + 64.0 * k;
                cr = tr * aa + cr * (1.0 - aa);
                cg = tg * aa + cg * (1.0 - aa);
                cb = tb * aa + cb * (1.0 - aa);
                ca = aa + ca * (1.0 - aa);
            }

            px[idx] = cb.clamp(0.0, 255.0) as u8;
            px[idx + 1] = cg.clamp(0.0, 255.0) as u8;
            px[idx + 2] = cr.clamp(0.0, 255.0) as u8;
            px[idx + 3] = (ca.clamp(0.0, 1.0) * 255.0) as u8;
        }
    }
    SelectObject(mem_dc, old);
    let _ = DeleteDC(mem_dc);

    let mask_bytes = [0u8; 128];
    let hbm_mask = CreateBitmap(SZ, SZ, 1, 1, Some(mask_bytes.as_ptr() as *const _));
    let info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = CreateIconIndirect(&info).unwrap_or_default();
    let _ = DeleteObject(hbm_color);
    let _ = DeleteObject(hbm_mask);
    hicon
}

fn to_wide_null(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

unsafe fn append_checked_item(menu: HMENU, id: u32, label: &str, checked: bool) {
    let wide = to_wide_null(label);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr()));
}

unsafe fn show_tray_menu(hwnd: HWND, state: &Arc<AppState>) {
    let Ok(root) = CreatePopupMenu() else {
        return;
    };
    let Ok(style_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(reactive_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(policy_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(reactive_menu);
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(theme_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(policy_menu);
        let _ = DestroyMenu(reactive_menu);
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(pos_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(policy_menu);
        let _ = DestroyMenu(reactive_menu);
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(theme_menu);
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(scale_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(policy_menu);
        let _ = DestroyMenu(reactive_menu);
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(theme_menu);
        let _ = DestroyMenu(pos_menu);
        let _ = DestroyMenu(root);
        return;
    };
    let Ok(opacity_menu) = CreatePopupMenu() else {
        let _ = DestroyMenu(policy_menu);
        let _ = DestroyMenu(reactive_menu);
        let _ = DestroyMenu(style_menu);
        let _ = DestroyMenu(theme_menu);
        let _ = DestroyMenu(pos_menu);
        let _ = DestroyMenu(scale_menu);
        let _ = DestroyMenu(root);
        return;
    };

    let cfg = state.overlay.get_config();
    let paused = state.paused.load(Ordering::SeqCst);

    for (idx, s) in STYLES.iter().enumerate() {
        let label = match *s {
            "jarvis" => "JARVIS HUD",
            "arc" => "Arc Reactor",
            "ring" => "Neon Ring",
            "orb" => "Plasma Orb",
            "radar" => "Sonar Radar",
            "matrix" => "Digital Matrix",
            "waveform" => "Waveform EQ",
            "off" => "Off (Hidden)",
            _ => s,
        };
        append_checked_item(style_menu, CMD_STYLE_BASE + idx as u32, label, cfg.style == *s);
    }

    for (idx, rp) in REACTIVE_PRESETS.iter().enumerate() {
        let label = match *rp {
            "theme" => "Theme Default",
            "combat" => "Combat (Blue Idle -> Red Acting)",
            "stealth" => "Stealth (Silver -> Cyan)",
            "overdrive" => "Overdrive (Green -> Magenta)",
            "rainbow" => "Rainbow Cycle",
            _ => rp,
        };
        append_checked_item(
            reactive_menu,
            CMD_REACTIVE_BASE + idx as u32,
            label,
            cfg.reactive_preset == *rp,
        );
    }

    for (idx, pm) in POLICY_MODES.iter().enumerate() {
        let label = match *pm {
            "auto" => "Auto (Execute)",
            "guide" => "Guide (Dry-Run Highlights)",
            "confirm" => "Confirm (Pill Approval)",
            _ => pm,
        };
        append_checked_item(
            policy_menu,
            CMD_POLICY_BASE + idx as u32,
            label,
            cfg.policy_mode == *pm,
        );
    }

    for (idx, th) in THEMES.iter().enumerate() {
        let label = match *th {
            "cyber" => "Cyber (Teal / Cyan)",
            "crimson" => "Crimson (Red / Gold)",
            "amber" => "Amber (Tactical)",
            "emerald" => "Emerald (Matrix)",
            "violet" => "Violet (Synthwave)",
            "mono" => "Mono (Stealth)",
            _ => th,
        };
        append_checked_item(
            theme_menu,
            CMD_THEME_BASE + idx as u32,
            label,
            cfg.accent.is_none() && cfg.reactive_preset == "theme" && cfg.theme == *th,
        );
    }

    for (idx, pos) in POSITIONS.iter().enumerate() {
        let label = match *pos {
            "top-right" => "Top Right",
            "top-left" => "Top Left",
            "top-center" => "Top Center",
            "bottom-right" => "Bottom Right",
            "bottom-left" => "Bottom Left",
            "bottom-center" => "Bottom Center",
            _ => pos,
        };
        append_checked_item(pos_menu, CMD_POS_BASE + idx as u32, label, cfg.position == *pos);
    }

    for (idx, sc) in SCALE_PRESETS.iter().enumerate() {
        let label = format!("{sc:.1}x");
        append_checked_item(
            scale_menu,
            CMD_SCALE_BASE + idx as u32,
            &label,
            (cfg.scale - *sc).abs() < 0.05,
        );
    }

    for (idx, op) in OPACITY_PRESETS.iter().enumerate() {
        let label = format!("{}%", (*op * 100.0).round() as i32);
        append_checked_item(
            opacity_menu,
            CMD_OPACITY_BASE + idx as u32,
            &label,
            (cfg.opacity - *op).abs() < 0.05,
        );
    }

    let _ = AppendMenuW(root, MF_STRING, CMD_OPEN_STUDIO as usize, w!("Open HUD Studio..."));
    let _ = AppendMenuW(root, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(root, MF_POPUP, style_menu.0 as usize, w!("Style"));
    let _ = AppendMenuW(root, MF_POPUP, reactive_menu.0 as usize, w!("Reactive Mode"));
    let _ = AppendMenuW(root, MF_POPUP, policy_menu.0 as usize, w!("Policy Mode"));
    let _ = AppendMenuW(root, MF_POPUP, theme_menu.0 as usize, w!("Theme"));
    let _ = AppendMenuW(root, MF_POPUP, pos_menu.0 as usize, w!("Position"));
    let _ = AppendMenuW(root, MF_POPUP, scale_menu.0 as usize, w!("Scale"));
    let _ = AppendMenuW(root, MF_POPUP, opacity_menu.0 as usize, w!("Opacity"));
    let _ = AppendMenuW(root, MF_SEPARATOR, 0, PCWSTR::null());
    append_checked_item(
        root,
        CMD_TOGGLE_XRAY,
        "Live X-Ray Inspector",
        state.xray_enabled.load(Ordering::Relaxed),
    );
    append_checked_item(
        root,
        CMD_TOGGLE_STARTUP,
        "Launch at Startup",
        cfg.launch_at_startup,
    );
    append_checked_item(
        root,
        CMD_TOGGLE_HIGH_IMPACT,
        "Confirm High-Impact",
        cfg.confirm_high_impact,
    );
    append_checked_item(
        root,
        CMD_TOGGLE_PAUSE,
        if paused { "Resume Automation" } else { "Pause Automation" },
        paused,
    );
    let _ = AppendMenuW(root, MF_STRING, CMD_QUIT as usize, w!("Quit SkyEye"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        root,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(root);

    if cmd.0 > 0 {
        handle_menu_command(cmd.0 as u32, state);
    }
}

fn handle_menu_command(cmd: u32, state: &Arc<AppState>) {
    if cmd == CMD_OPEN_STUDIO {
        let url = format!("http://127.0.0.1:{}/studio#{}", state.port, state.auth_token);
        let wide = to_wide_null(&url);
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    } else if (CMD_STYLE_BASE..CMD_STYLE_BASE + STYLES.len() as u32).contains(&cmd) {
        let s = STYLES[(cmd - CMD_STYLE_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            style: Some(s.to_string()),
            ..Default::default()
        });
    } else if (CMD_REACTIVE_BASE..CMD_REACTIVE_BASE + REACTIVE_PRESETS.len() as u32).contains(&cmd) {
        let rp = REACTIVE_PRESETS[(cmd - CMD_REACTIVE_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            reactive_preset: Some(rp.to_string()),
            ..Default::default()
        });
    } else if (CMD_POLICY_BASE..CMD_POLICY_BASE + POLICY_MODES.len() as u32).contains(&cmd) {
        let pm = POLICY_MODES[(cmd - CMD_POLICY_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            policy_mode: Some(pm.to_string()),
            ..Default::default()
        });
        state.sync_overlay_policy();
    } else if cmd == CMD_TOGGLE_HIGH_IMPACT {
        let cur = state.overlay.get_config().confirm_high_impact;
        let _ = state.overlay.update_config(OverlayPatch {
            confirm_high_impact: Some(!cur),
            ..Default::default()
        });
        state.sync_overlay_policy();
    } else if (CMD_THEME_BASE..CMD_THEME_BASE + THEMES.len() as u32).contains(&cmd) {
        let th = THEMES[(cmd - CMD_THEME_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            theme: Some(th.to_string()),
            reactive_preset: Some("theme".to_string()),
            ..Default::default()
        });
    } else if (CMD_POS_BASE..CMD_POS_BASE + POSITIONS.len() as u32).contains(&cmd) {
        let pos = POSITIONS[(cmd - CMD_POS_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            position: Some(pos.to_string()),
            ..Default::default()
        });
    } else if (CMD_SCALE_BASE..CMD_SCALE_BASE + SCALE_PRESETS.len() as u32).contains(&cmd) {
        let sc = SCALE_PRESETS[(cmd - CMD_SCALE_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            scale: Some(sc),
            ..Default::default()
        });
    } else if (CMD_OPACITY_BASE..CMD_OPACITY_BASE + OPACITY_PRESETS.len() as u32).contains(&cmd) {
        let op = OPACITY_PRESETS[(cmd - CMD_OPACITY_BASE) as usize];
        let _ = state.overlay.update_config(OverlayPatch {
            opacity: Some(op),
            ..Default::default()
        });
    } else if cmd == CMD_TOGGLE_XRAY {
        let next = !state.xray_enabled.load(Ordering::SeqCst);
        state.xray_enabled.store(next, Ordering::SeqCst);
        if !next {
            state.annotate.set_xray(None);
        }
        state.emit_event("xray_state", serde_json::json!({ "enabled": next }));
    } else if cmd == CMD_TOGGLE_STARTUP {
        let cur = state.overlay.get_config().launch_at_startup;
        if let Ok(cfg) = state.overlay.update_config(OverlayPatch {
            launch_at_startup: Some(!cur),
            ..Default::default()
        }) {
            state.launch_at_startup.store(cfg.launch_at_startup, Ordering::SeqCst);
            state.emit_event("overlay", serde_json::to_value(cfg).unwrap_or_default());
        }
    } else if cmd == CMD_TOGGLE_PAUSE {
        if state.paused.load(Ordering::SeqCst) {
            state.resume();
        } else {
            state.set_paused("tray".to_string());
        }
    } else if cmd == CMD_QUIT {
        state.shutdown.notify_waiters();
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                ) as *const TrayCtx;
                if !ptr.is_null() {
                    show_tray_menu(hwnd, &(*ptr).state);
                }
            } else if ev == WM_LBUTTONDBLCLK {
                let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                ) as *const TrayCtx;
                if !ptr.is_null() {
                    handle_menu_command(CMD_TOGGLE_PAUSE, &(*ptr).state);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE_TRAY => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut TrayCtx;
            if !ptr.is_null() && (*ptr).icon_added {
                let _ = Shell_NotifyIconW(NIM_DELETE, &(*ptr).nid);
                (*ptr).icon_added = false;
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut TrayCtx;
            if !ptr.is_null() {
                if (*ptr).icon_added {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &(*ptr).nid);
                    (*ptr).icon_added = false;
                }
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    0,
                );
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn tray_thread(state: Arc<AppState>, hwnd_slot: Arc<AtomicIsize>, running: Arc<AtomicBool>) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeTrayV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            class_name,
            w!("SkyEyeTray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let hicon = create_skyeye_tray_icon();
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: hicon,
            ..Default::default()
        };
        let tip = "SkyEye HUD (Right-click for options)";
        for (i, ch) in tip.encode_utf16().take(127).enumerate() {
            nid.szTip[i] = ch;
        }

        let ctx = Box::new(TrayCtx {
            state,
            nid,
            icon_added: false,
        });
        let ctx_ptr = Box::into_raw(ctx);
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ctx_ptr as isize,
        );
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        if running.load(Ordering::Acquire) {
            (*ctx_ptr).icon_added = Shell_NotifyIconW(NIM_ADD, &(*ctx_ptr).nid).as_bool();
            let mut msg = MSG::default();
            while running.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if (*ctx_ptr).icon_added {
            let _ = Shell_NotifyIconW(NIM_DELETE, &(*ctx_ptr).nid);
            (*ctx_ptr).icon_added = false;
        }
        hwnd_slot.store(0, Ordering::Release);
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            0,
        );
        let _ = DestroyWindow(hwnd);
        if !hicon.is_invalid() {
            let _ = DestroyIcon(hicon);
        }
        drop(Box::from_raw(ctx_ptr));
    }
}
