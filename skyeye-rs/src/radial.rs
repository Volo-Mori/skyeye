use std::f32::consts::{PI, TAU};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
    GetWindowLongPtrW, PM_REMOVE, PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::hud_card::HudRequest;
use crate::macro_rec::MacroHandle;
use crate::ocr;
use crate::overlay::{OverlayPatch, Rgb, TextDraw, blend_px, draw_text_premul};
use crate::state::AppState;
use crate::win32;
use crate::xray::XrayHandle;

const PIE_SIZE: i32 = 256;

const WEDGE_LABELS: [&str; 6] = [
    "Studio",
    "X-Ray",
    "Record",
    "Quick OCR",
    "Gravity",
    "Pause",
];

type OpenSlot = Arc<(Mutex<Option<(i32, i32)>>, Condvar)>;

#[derive(Clone)]
pub struct RadialHandle {
    req_open: OpenSlot,
    running: Arc<AtomicBool>,
}

impl RadialHandle {
    pub fn spawn(state: Arc<AppState>, xray: XrayHandle, macro_rec: MacroHandle) -> Self {
        let req_open = Arc::new((Mutex::new(None), Condvar::new()));
        let running = Arc::new(AtomicBool::new(true));
        let rq = Arc::clone(&req_open);
        let rn = Arc::clone(&running);
        let _ = thread::Builder::new()
            .name("skyeye-radial".to_string())
            .spawn(move || radial_thread(state, xray, macro_rec, rq, rn));
        Self { req_open, running }
    }

    pub fn open_at(&self, cx: i32, cy: i32) {
        let (lock, cv) = &*self.req_open;
        if let Ok(mut g) = lock.lock() {
            *g = Some((cx, cy));
            cv.notify_one();
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let (_, cv) = &*self.req_open;
        cv.notify_all();
    }
}

struct PieWndState {
    clicked_wedge: Option<usize>,
    close_requested: bool,
    hover_wedge: Option<usize>,
    win_x: i32,
    win_y: i32,
}

fn wedge_at(dx: f32, dy: f32) -> Option<usize> {
    let r = (dx * dx + dy * dy).sqrt();
    if !(30.0..=118.0).contains(&r) {
        return None;
    }
    // Wedge 0 centered at top (-90 deg -> 0..60 deg shifted)
    let ang = (dy.atan2(dx) + PI * 0.5 + TAU / 12.0).rem_euclid(TAU);
    Some(((ang / (TAU / 6.0)).floor() as usize).min(5))
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PieWndState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_MOUSEMOVE | WM_LBUTTONDOWN => {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let dx = (pt.x - (st.win_x + PIE_SIZE / 2)) as f32;
                    let dy = (pt.y - (st.win_y + PIE_SIZE / 2)) as f32;
                    st.hover_wedge = wedge_at(dx, dy);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let dx = (pt.x - (st.win_x + PIE_SIZE / 2)) as f32;
                    let dy = (pt.y - (st.win_y + PIE_SIZE / 2)) as f32;
                    if let Some(w) = wedge_at(dx, dy) {
                        st.clicked_wedge = Some(w);
                    } else {
                        st.close_requested = true;
                    }
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN => {
                st.close_requested = true;
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn render_pie(
    buf: &mut [u8],
    scale: f32,
    hover: Option<usize>,
    flags: (bool, bool, bool, bool, f32),
) {
    // flags: (xray_on, rec_on, gravity_on, paused_on, t_sec)
    let (xray_on, rec_on, grav_on, paused_on, t_sec) = flags;
    buf.fill(0);
    let cx = (PIE_SIZE as f32) * 0.5;
    let cy = (PIE_SIZE as f32) * 0.5;
    let r_in = 32.0 * scale;
    let r_out = 114.0 * scale;
    let gap = 0.045f32;
    let rec_pulse = 0.5 + 0.5 * (t_sec * 6.0).sin();

    for y in 0..PIE_SIZE {
        let dy = (y as f32) + 0.5 - cy;
        for x in 0..PIE_SIZE {
            let dx = (x as f32) + 0.5 - cx;
            let r = (dx * dx + dy * dy).sqrt();
            if r > r_out + 2.0 {
                continue;
            }
            if r < r_in - 2.0 {
                let d_hub = (r - (r_in - 5.0)).abs();
                if r < r_in - 4.0 {
                    blend_px(buf, PIE_SIZE, PIE_SIZE, x, y, Rgb(10.0, 14.0, 22.0), 0.88 * scale);
                }
                if d_hub < 1.4 {
                    blend_px(buf, PIE_SIZE, PIE_SIZE, x, y, Rgb(34.0, 211.0, 238.0), 0.82 * scale);
                }
                continue;
            }
            if r < r_in || r > r_out {
                continue;
            }

            let ang = (dy.atan2(dx) + PI * 0.5 + TAU / 12.0).rem_euclid(TAU);
            let slice_f = ang / (TAU / 6.0);
            let idx = (slice_f.floor() as usize).min(5);
            let frac = slice_f - (idx as f32);
            if frac < gap || frac > (1.0 - gap) {
                continue;
            }

            let is_hov = hover == Some(idx);
            let accent = match idx {
                1 if xray_on => Rgb(34.0, 211.0, 238.0),
                2 if rec_on => Rgb(244.0, 63.0, 94.0),
                4 if grav_on => Rgb(245.0, 158.0, 11.0),
                5 if paused_on => Rgb(245.0, 158.0, 11.0),
                _ => Rgb(34.0, 211.0, 238.0),
            };
            let active_slice = (idx == 1 && xray_on)
                || (idx == 2 && rec_on)
                || (idx == 4 && grav_on)
                || (idx == 5 && paused_on);

            let base_bg = if idx == 2 && rec_on {
                Rgb(58.0 + 38.0 * rec_pulse, 14.0, 24.0)
            } else if is_hov {
                Rgb(26.0, 38.0, 58.0)
            } else if active_slice {
                Rgb(18.0, 30.0, 44.0)
            } else {
                Rgb(13.0, 18.0, 28.0)
            };

            let edge = (r - r_in) < 1.8 || (r_out - r) < 1.8;
            let col = if edge { accent } else { base_bg };
            let alpha = if edge {
                if is_hov || active_slice { 0.96 } else { 0.55 }
            } else if is_hov {
                0.94
            } else {
                0.88
            };
            blend_px(buf, PIE_SIZE, PIE_SIZE, x, y, col, alpha * scale);
        }
    }

    // Center label
    draw_text_premul(
        buf,
        PIE_SIZE,
        PIE_SIZE,
        TextDraw {
            rect: [(cx as i32) - 24, (cy as i32) - 9, 48, 18],
            text: "EYE",
            font_px: 12,
            bold: true,
            rgb: Rgb(148.0, 163.0, 184.0),
            alpha: 0.92 * scale,
        },
    );

    // Wedge labels
    let label_r = 74.0 * scale;
    for (idx, &raw_lbl) in WEDGE_LABELS.iter().enumerate() {
        let lbl = if idx == 5 && paused_on {
            "Resume"
        } else if idx == 2 && rec_on {
            "Stop Rec"
        } else {
            raw_lbl
        };
        let theta = -PI * 0.5 + (idx as f32) * (TAU / 6.0);
        let lx = (cx + label_r * theta.cos()).round() as i32;
        let ly = (cy + label_r * theta.sin()).round() as i32;
        let is_hov = hover == Some(idx);
        let col = if idx == 2 && rec_on {
            Rgb(255.0, 160.0, 175.0)
        } else if is_hov {
            Rgb(255.0, 255.0, 255.0)
        } else {
            Rgb(218.0, 232.0, 248.0)
        };
        draw_text_premul(
            buf,
            PIE_SIZE,
            PIE_SIZE,
            TextDraw {
                rect: [lx - 34, ly - 10, 68, 20],
                text: lbl,
                font_px: 12,
                bold: is_hov || (idx == 2 && rec_on),
                rgb: col,
                alpha: 0.96 * scale,
            },
        );
    }
}

fn execute_wedge(idx: usize, state: &Arc<AppState>, xray: &XrayHandle, macro_rec: &MacroHandle, active_win: &str) {
    match idx {
        0 => {
            let url = format!("http://127.0.0.1:{}/studio#{}\0", state.port, state.auth_token);
            let wide: Vec<u16> = url.encode_utf16().collect();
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
        }
        1 => {
            xray.toggle();
        }
        2 => {
            if macro_rec.is_recording() {
                let _ = macro_rec.stop(None, true);
            } else {
                let _ = macro_rec.start();
            }
        }
        3 => {
            let win_q = active_win.to_string();
            let hud = state.hud_card.clone();
            let _ = thread::spawn(move || {
                let res = ocr::run_ocr(&win_q, "");
                let text = res
                    .get("text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("No text detected in active window.")
                    .chars()
                    .take(480)
                    .collect::<String>();
                let _ = hud.apply(HudRequest {
                    mode: "text".to_string(),
                    title: if win_q.is_empty() {
                        "Quick OCR".to_string()
                    } else {
                        format!("OCR: {}", win_q.chars().take(28).collect::<String>())
                    },
                    text: Some(text),
                    body: None,
                    diagram: None,
                    nodes: None,
                    edges: None,
                    color: Some("#22D3EE".to_string()),
                    duration_ms: Some(9000),
                    typewriter: Some(false),
                });
            });
        }
        4 => {
            let cur_g = state.overlay.get_config().gravity;
            let next_g = if cur_g > 0.05 { 0.0 } else { 1.15 };
            let _ = state.overlay.update_config(OverlayPatch {
                gravity: Some(next_g),
                physics: Some(true),
                flick: if next_g > 0.05 { Some([30.0, 220.0]) } else { None },
                ..Default::default()
            });
            state.emit_event("overlay", serde_json::to_value(state.overlay.get_config()).unwrap_or_default());
        }
        5 => {
            if state.paused.load(Ordering::SeqCst) {
                state.resume();
            } else {
                state.set_paused("radial".to_string());
            }
        }
        _ => {}
    }
}

fn radial_thread(
    state: Arc<AppState>,
    xray: XrayHandle,
    macro_rec: MacroHandle,
    req_open: OpenSlot,
    running: Arc<AtomicBool>,
) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeRadialV3");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeRadial"),
            WS_POPUP,
            0,
            0,
            PIE_SIZE,
            PIE_SIZE,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };
        let mut was_cap_vis = state.overlay.is_capture_visible();
        let _ = SetWindowDisplayAffinity(
            hwnd,
            if was_cap_vis {
                WDA_NONE
            } else {
                WDA_EXCLUDEFROMCAPTURE
            },
        );
        let _ = ShowWindow(hwnd, SW_HIDE);

        let wnd_state = Box::new(PieWndState {
            clicked_wedge: None,
            close_requested: false,
            hover_wedge: None,
            win_x: 0,
            win_y: 0,
        });
        let wnd_ptr = Box::into_raw(wnd_state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, wnd_ptr as isize);

        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: PIE_SIZE,
                biHeight: -PIE_SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(wnd_ptr));
            return;
        };
        if bits_ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(wnd_ptr));
            return;
        }
        let old_obj = SelectObject(mem_dc, hbmp);
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (PIE_SIZE * PIE_SIZE * 4) as usize);
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Acquire) {
            let open_pt = {
                let (lock, cv) = &*req_open;
                let mut g = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                while g.is_none() && running.load(Ordering::Acquire) {
                    g = cv.wait(g).unwrap();
                }
                g.take()
            };
            let Some((cx, cy)) = open_pt else {
                break;
            };

            let active_win = win32::active_window_title();
            let (wl, wt, wr, wb) = win32::work_area_rect();
            let wx = (cx - PIE_SIZE / 2).clamp(wl + 4, (wr - PIE_SIZE - 4).max(wl + 4));
            let wy = (cy - PIE_SIZE / 2).clamp(wt + 4, (wb - PIE_SIZE - 4).max(wt + 4));

            let st = &mut *wnd_ptr;
            st.win_x = wx;
            st.win_y = wy;
            st.clicked_wedge = None;
            st.close_requested = false;
            st.hover_wedge = None;

            let want_cv = state.overlay.is_capture_visible();
            if want_cv != was_cap_vis {
                was_cap_vis = want_cv;
                let _ = SetWindowDisplayAffinity(
                    hwnd,
                    if want_cv {
                        WDA_NONE
                    } else {
                        WDA_EXCLUDEFROMCAPTURE
                    },
                );
            }

            state.radial_open.store(true, Ordering::SeqCst);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                wx,
                wy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            let opened = Instant::now();
            let mut was_lbtn = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;

            while running.load(Ordering::Acquire) {
                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if st.close_requested || (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 {
                    break;
                }
                if let Some(w_idx) = st.clicked_wedge.take() {
                    execute_wedge(w_idx, &state, &xray, &macro_rec, &active_win);
                    break;
                }

                let mut pt = POINT::default();
                let mut inside_pie = false;
                if GetCursorPos(&mut pt).is_ok() {
                    let dx = (pt.x - (wx + PIE_SIZE / 2)) as f32;
                    let dy = (pt.y - (wy + PIE_SIZE / 2)) as f32;
                    let r = (dx * dx + dy * dy).sqrt();
                    inside_pie = r <= 122.0;
                    st.hover_wedge = wedge_at(dx, dy);
                }
                let lbtn = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
                if lbtn && !was_lbtn && !inside_pie {
                    break;
                }
                was_lbtn = lbtn;

                // Close if another open request arrived
                if let Ok(mut g) = req_open.0.lock() {
                    if g.take().is_some() {
                        break;
                    }
                }

                let el = opened.elapsed().as_secs_f32();
                let scale = (el / 0.14).clamp(0.25, 1.0);
                let xray_on = state.xray_enabled.load(Ordering::Relaxed);
                let rec_on = state.macro_recording.load(Ordering::Relaxed);
                let grav_on = state.overlay.get_config().gravity > 0.05;
                let paused_on = state.paused.load(Ordering::Relaxed);
                render_pie(pixels, scale, st.hover_wedge, (xray_on, rec_on, grav_on, paused_on, el));

                let dst_pos = POINT { x: wx, y: wy };
                let src_pos = POINT { x: 0, y: 0 };
                let win_size = SIZE { cx: PIE_SIZE, cy: PIE_SIZE };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    None,
                    Some(&dst_pos),
                    Some(&win_size),
                    mem_dc,
                    Some(&src_pos),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                thread::sleep(Duration::from_millis(16));
            }

            state.radial_open.store(false, Ordering::SeqCst);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(wnd_ptr));
    }
}
