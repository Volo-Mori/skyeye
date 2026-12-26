use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow,
    TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::overlay::{Rgb, TextDraw, blend_px, draw_text_premul, parse_hex_rgb};
use crate::win32;

#[derive(Clone)]
enum AnnotationKind {
    Box {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        label: String,
    },
    ClickRing {
        cx: i32,
        cy: i32,
    },
}

#[derive(Clone)]
struct AnnotationItem {
    kind: AnnotationKind,
    color: Rgb,
    created: Instant,
    duration: Duration,
}

#[derive(Clone)]
pub struct XrayOverlay {
    pub rect: [i32; 4],
    pub cursor: (i32, i32),
    pub name: String,
    pub control_type: String,
    pub automation_id: String,
    pub window: String,
    pub password: bool,
    pub copied_until: Option<Instant>,
}

#[derive(Clone)]
pub struct AnnotateHandle {
    items: Arc<(Mutex<Vec<AnnotationItem>>, Condvar)>,
    xray: Arc<Mutex<Option<XrayOverlay>>>,
    capture_visible: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
}

impl AnnotateHandle {
    pub fn disabled() -> Self {
        Self {
            items: Arc::new((Mutex::new(Vec::new()), Condvar::new())),
            xray: Arc::new(Mutex::new(None)),
            capture_visible: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn spawn() -> Self {
        let items = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let xray = Arc::new(Mutex::new(None));
        let capture_visible = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let next_id = Arc::new(AtomicU64::new(1));
        let it = Arc::clone(&items);
        let xr = Arc::clone(&xray);
        let cv_flag = Arc::clone(&capture_visible);
        let run = Arc::clone(&running);
        let _ = thread::Builder::new()
            .name("skyeye-annotate".to_string())
            .spawn(move || annotate_thread(it, xr, cv_flag, run));
        Self {
            items,
            xray,
            capture_visible,
            running,
            next_id,
        }
    }

    pub fn set_capture_visible(&self, visible: bool) {
        self.capture_visible.store(visible, Ordering::SeqCst);
        let (_, cv) = &*self.items;
        cv.notify_one();
    }

    pub fn set_xray(&self, data: Option<XrayOverlay>) {
        if let Ok(mut g) = self.xray.lock() {
            *g = data;
        }
        let (_, cv) = &*self.items;
        cv.notify_one();
    }

    pub fn add_box(
        &self,
        rect: [i32; 4],
        label: String,
        color_hex: &str,
        duration_ms: u64,
    ) -> (u64, u64) {
        let [x, y, w, h] = rect;
        let dur_ms = duration_ms.clamp(100, 15_000);
        let color = parse_hex_rgb(color_hex).unwrap_or(Rgb(34.0, 211.0, 238.0));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (lock, cv) = &*self.items;
        if let Ok(mut guard) = lock.lock() {
            if guard.len() >= 32 {
                guard.remove(0);
            }
            guard.push(AnnotationItem {
                kind: AnnotationKind::Box {
                    x,
                    y,
                    w: w.max(8),
                    h: h.max(8),
                    label,
                },
                color,
                created: Instant::now(),
                duration: Duration::from_millis(dur_ms),
            });
            cv.notify_one();
        }
        (id, dur_ms)
    }

    pub fn add_click_ring(&self, cx: i32, cy: i32) {
        let (lock, cv) = &*self.items;
        if let Ok(mut guard) = lock.lock() {
            if guard.len() >= 32 {
                guard.remove(0);
            }
            guard.push(AnnotationItem {
                kind: AnnotationKind::ClickRing { cx, cy },
                color: Rgb(34.0, 211.0, 238.0),
                created: Instant::now(),
                duration: Duration::from_millis(450),
            });
            cv.notify_one();
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let (_, cv) = &*self.items;
        cv.notify_all();
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn draw_box(
    buf: &mut [u8],
    sw: i32,
    sh: i32,
    rect: [i32; 4],
    label: &str,
    col: Rgb,
    fade: f32,
) {
    let [x, y, w, h] = rect;
    let x0 = x.clamp(0, sw - 1);
    let y0 = y.clamp(0, sh - 1);
    let x1 = (x + w).clamp(x0 + 1, sw);
    let y1 = (y + h).clamp(y0 + 1, sh);

    // Translucent interior tint
    for yy in y0..y1 {
        for xx in x0..x1 {
            blend_px(buf, sw, sh, xx, yy, col, 0.08 * fade);
        }
    }

    // Crisp 2.5px border
    let thick = 3;
    for t in 0..thick {
        for xx in x0..x1 {
            blend_px(buf, sw, sh, xx, y0 + t, col, 0.92 * fade);
            blend_px(buf, sw, sh, xx, y1 - 1 - t, col, 0.92 * fade);
        }
        for yy in y0..y1 {
            blend_px(buf, sw, sh, x0 + t, yy, col, 0.92 * fade);
            blend_px(buf, sw, sh, x1 - 1 - t, yy, col, 0.92 * fade);
        }
    }

    if !label.trim().is_empty() {
        let lbl: String = label.trim().chars().take(48).collect();
        let pill_w = ((lbl.chars().count() as i32) * 8 + 18).clamp(72, 360);
        let pill_h = 24;
        let px = x0.min(sw - pill_w - 4).max(4);
        let py = if y0 >= pill_h + 6 { y0 - pill_h - 4 } else { (y1 + 4).min(sh - pill_h - 4) };
        let bg = Rgb(10.0, 14.0, 22.0);
        for yy in py..(py + pill_h) {
            for xx in px..(px + pill_w) {
                let border = yy == py || yy == py + pill_h - 1 || xx == px || xx == px + pill_w - 1;
                blend_px(
                    buf,
                    sw,
                    sh,
                    xx,
                    yy,
                    if border { col } else { bg },
                    (if border { 0.88 } else { 0.86 }) * fade,
                );
            }
        }
        draw_text_premul(
            buf,
            sw,
            sh,
            TextDraw {
                rect: [px + 8, py + 2, pill_w - 14, pill_h - 4],
                text: &lbl,
                font_px: 13,
                bold: true,
                rgb: Rgb(240.0, 250.0, 255.0),
                alpha: 0.96 * fade,
            },
        );
    }
}

fn draw_click_ring(buf: &mut [u8], sw: i32, sh: i32, cx: i32, cy: i32, col: Rgb, progress: f32) {
    let p = progress.clamp(0.0, 1.0);
    let r_outer = 6.0 + p * 28.0;
    let fade = (1.0 - p).powf(1.4);
    let span = (r_outer + 4.0).ceil() as i32;

    let y_min = (cy - span).max(0);
    let y_max = (cy + span).min(sh - 1);
    let x_min = (cx - span).max(0);
    let x_max = (cx + span).min(sw - 1);

    for yy in y_min..=y_max {
        let dy = (yy - cy) as f32;
        for xx in x_min..=x_max {
            let dx = (xx - cx) as f32;
            let r = (dx * dx + dy * dy).sqrt();
            let d = (r - r_outer).abs();
            if d < 2.6 {
                let aa = (1.0 - d / 2.6).clamp(0.0, 1.0);
                blend_px(buf, sw, sh, xx, yy, col, aa * fade * 0.95);
            }
            let d_in = (r - (r_outer * 0.55)).abs();
            if d_in < 1.5 {
                let aa = (1.0 - d_in / 1.5).clamp(0.0, 1.0);
                blend_px(buf, sw, sh, xx, yy, Rgb(255.0, 255.0, 255.0), aa * fade * 0.72);
            }
        }
    }
}

fn draw_xray_overlay(buf: &mut [u8], sw: i32, sh: i32, xr: &XrayOverlay) {
    let copied = xr.copied_until.map(|t| t > Instant::now()).unwrap_or(false);
    let col = if copied {
        Rgb(16.0, 185.0, 129.0)
    } else if xr.password {
        Rgb(245.0, 158.0, 11.0)
    } else {
        Rgb(34.0, 211.0, 238.0)
    };
    let head = if copied {
        format!("COPIED /act STEP | {}", xr.control_type)
    } else {
        format!("{} ({}, {})", xr.control_type, xr.cursor.0, xr.cursor.1)
    };
    draw_box(buf, sw, sh, xr.rect, &head, col, 1.0);

    if copied {
        let [rx, ry, rw, rh] = xr.rect;
        draw_click_ring(buf, sw, sh, rx + rw / 2, ry + rh / 2, col, 0.45);
    }

    // Multi-line frosted tooltip near rect
    let tip_w = 320;
    let tip_h = 104;
    let [rx, ry, _rw, rh] = xr.rect;
    let tx = (rx + 6).clamp(8, (sw - tip_w - 8).max(8));
    let ty = if ry + rh + tip_h + 12 <= sh {
        ry + rh + 8
    } else {
        (ry - tip_h - 8).clamp(8, (sh - tip_h - 8).max(8))
    };
    let bg = Rgb(11.0, 14.0, 20.0);
    for yy in ty..(ty + tip_h).min(sh) {
        for xx in tx..(tx + tip_w).min(sw) {
            let edge = yy <= ty + 1 || yy >= ty + tip_h - 2 || xx <= tx + 1 || xx >= tx + tip_w - 2;
            blend_px(buf, sw, sh, xx, yy, if edge { col } else { bg }, 0.92);
        }
    }
    let lines = [
        format!("Name: {}", if xr.name.is_empty() { "(none)" } else { &xr.name }),
        format!("Type: {}   Pt: ({}, {})", xr.control_type, xr.cursor.0, xr.cursor.1),
        format!("AutoId: {}", if xr.automation_id.is_empty() { "(none)" } else { &xr.automation_id }),
        format!("Window: {}", if xr.window.is_empty() { "(unknown)" } else { &xr.window }),
        "Ctrl+Shift+C / Middle-Click to copy /act JSON".to_string(),
    ];
    for (li, line) in lines.iter().enumerate() {
        let tc = if li == 0 {
            Rgb(240.0, 248.0, 255.0)
        } else if li == 4 {
            Rgb(148.0, 163.0, 184.0)
        } else {
            Rgb(186.0, 210.0, 232.0)
        };
        draw_text_premul(
            buf,
            sw,
            sh,
            TextDraw {
                rect: [tx + 10, ty + 6 + (li as i32) * 19, tip_w - 20, 18],
                text: line,
                font_px: if li == 4 { 11 } else { 13 },
                bold: li == 0,
                rgb: tc,
                alpha: 0.96,
            },
        );
    }
}

fn annotate_thread(
    items: Arc<(Mutex<Vec<AnnotationItem>>, Condvar)>,
    xray: Arc<Mutex<Option<XrayOverlay>>>,
    capture_visible: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeAnnotateV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (sw, sh) = win32::screen_size();
        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            class_name,
            w!("SkyEyeAnnotate"),
            WS_POPUP,
            0,
            0,
            sw,
            sh,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let mut was_cap_vis = capture_visible.load(Ordering::SeqCst);
        let _ = SetWindowDisplayAffinity(
            hwnd,
            if was_cap_vis {
                WDA_NONE
            } else {
                WDA_EXCLUDEFROMCAPTURE
            },
        );
        let mut visible = false;
        let _ = ShowWindow(hwnd, SW_HIDE);

        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw,
                biHeight: -sh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            return;
        }
        let old_obj = SelectObject(mem_dc, hbmp);
        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (sw * sh * 4) as usize);
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Acquire) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let want_cv = capture_visible.load(Ordering::SeqCst);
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

            let (snapshot, xr_snap) = {
                let (lock, cv) = &*items;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                let now = Instant::now();
                guard.retain(|it| now.duration_since(it.created) < it.duration);
                let xr_snap = xray.lock().ok().and_then(|g| g.clone());
                if guard.is_empty() && xr_snap.is_none() {
                    if visible {
                        visible = false;
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    let _ = cv.wait_timeout(guard, Duration::from_millis(250));
                    continue;
                }
                (guard.clone(), xr_snap)
            };

            if !visible {
                visible = true;
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }

            pixels.fill(0);
            let now = Instant::now();
            for it in &snapshot {
                let elapsed = now.duration_since(it.created).as_secs_f32();
                let total = it.duration.as_secs_f32().max(0.05);
                let p = (elapsed / total).clamp(0.0, 1.0);
                match &it.kind {
                    AnnotationKind::Box { x, y, w, h, label } => {
                        let fade = if p > 0.80 { (1.0 - p) / 0.20 } else { 1.0 };
                        draw_box(pixels, sw, sh, [*x, *y, *w, *h], label, it.color, fade);
                    }
                    AnnotationKind::ClickRing { cx, cy } => {
                        draw_click_ring(pixels, sw, sh, *cx, *cy, it.color, p);
                    }
                }
            }
            if let Some(ref xr) = xr_snap {
                draw_xray_overlay(pixels, sw, sh, xr);
            }

            let dst_pos = POINT { x: 0, y: 0 };
            let src_pos = POINT { x: 0, y: 0 };
            let win_size = SIZE { cx: sw, cy: sh };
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

            thread::sleep(Duration::from_millis(33));
        }

        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
    }
}
