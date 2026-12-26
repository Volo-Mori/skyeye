use std::time::Instant;

use serde::Serialize;
use serde_json::{Value, json};
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::capture;
use crate::win32;

#[derive(Debug, Clone, Serialize)]
pub struct OcrLine {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub cx: i32,
    pub cy: i32,
}

pub fn run_ocr(window: &str, query: &str) -> Value {
    let t0 = Instant::now();
    let mut target_hwnd: isize = 0;
    let mut ox = 0i32;
    let mut oy = 0i32;

    if !window.is_empty() {
        let Some(w) = win32::find_window_by_title(window) else {
            return json!({ "ok": false, "error": format!("window not found: {window}") });
        };
        target_hwnd = w.hwnd;
        unsafe {
            let mut r = RECT::default();
            if GetWindowRect(HWND(target_hwnd as *mut _), &mut r).is_ok() {
                ox = r.left;
                oy = r.top;
            }
        }
    }

    let frame = match capture::capture_bgra(target_hwnd) {
        Ok(f) => f,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(e) => e,
        Err(e) => return json!({ "ok": false, "error": format!("OcrEngine init failed: {e}") }),
    };

    let writer = match DataWriter::new() {
        Ok(w) => w,
        Err(e) => return json!({ "ok": false, "error": format!("DataWriter failed: {e}") }),
    };
    if let Err(e) = writer.WriteBytes(&frame.bgra) {
        return json!({ "ok": false, "error": format!("WriteBytes failed: {e}") });
    }
    let buffer = match writer.DetachBuffer() {
        Ok(b) => b,
        Err(e) => return json!({ "ok": false, "error": format!("DetachBuffer failed: {e}") }),
    };

    let bitmap = match SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        frame.width as i32,
        frame.height as i32,
        BitmapAlphaMode::Premultiplied,
    ) {
        Ok(b) => b,
        Err(e) => return json!({ "ok": false, "error": format!("SoftwareBitmap failed: {e}") }),
    };

    let result = match engine.RecognizeAsync(&bitmap).and_then(|op| op.get()) {
        Ok(r) => r,
        Err(e) => return json!({ "ok": false, "error": format!("RecognizeAsync failed: {e}") }),
    };

    let q_lower = query.to_ascii_lowercase();
    let mut lines: Vec<OcrLine> = Vec::new();
    if let Ok(ocr_lines) = result.Lines() {
        for line in ocr_lines {
            let text = line.Text().map(|s| s.to_string()).unwrap_or_default();
            if !q_lower.is_empty() && !text.to_ascii_lowercase().contains(&q_lower) {
                continue;
            }
            if let Ok(words) = line.Words() {
                let mut min_x = f32::MAX;
                let mut min_y = f32::MAX;
                let mut max_x = f32::MIN;
                let mut max_y = f32::MIN;
                for w in words {
                    if let Ok(b) = w.BoundingRect() {
                        min_x = min_x.min(b.X);
                        min_y = min_y.min(b.Y);
                        max_x = max_x.max(b.X + b.Width);
                        max_y = max_y.max(b.Y + b.Height);
                    }
                }
                if min_x < max_x && min_y < max_y {
                    let x = ox + min_x.round() as i32;
                    let y = oy + min_y.round() as i32;
                    let w = (max_x - min_x).round() as i32;
                    let h = (max_y - min_y).round() as i32;
                    lines.push(OcrLine {
                        text,
                        x,
                        y,
                        w,
                        h,
                        cx: x + w / 2,
                        cy: y + h / 2,
                    });
                }
            }
        }
    }

    let ocr_ms = (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
    json!({
        "ok": true,
        "count": lines.len(),
        "ocr_ms": ocr_ms,
        "window": window,
        "lines": lines,
    })
}
