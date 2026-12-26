use std::mem::size_of;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::win32;

pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Capture full primary screen or a specific window rect via BitBlt into BGRA pixels.
pub fn capture_bgra(hwnd_val: isize) -> Result<RawFrame, String> {
    let (x, y, w, h) = if hwnd_val != 0 {
        unsafe {
            let mut r = RECT::default();
            if GetWindowRect(HWND(hwnd_val as *mut _), &mut r).is_err() {
                return Err("GetWindowRect failed".to_string());
            }
            let w = (r.right - r.left).max(0);
            let h = (r.bottom - r.top).max(0);
            if w == 0 || h == 0 {
                return Err("empty window rect".to_string());
            }
            (r.left, r.top, w, h)
        }
    } else {
        let (sw, sh) = win32::screen_size();
        (0, 0, sw, sh)
    };

    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return Err("GetDC failed".to_string());
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
        let old = SelectObject(hdc_mem, hbm);

        let blt_ok = BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY).is_ok();

        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let mut got_bits = false;
        if blt_ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let rows = GetDIBits(
                hdc_mem,
                hbm,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            got_bits = rows == h;
        }

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        if !got_bits {
            return Err("BitBlt/GetDIBits failed".to_string());
        }
        Ok(RawFrame {
            width: w as u32,
            height: h as u32,
            bgra,
        })
    }
}

/// Fast downsampled grayscale thumbnail (width <= 160) for diff detection.
pub fn luma_thumb(frame: &RawFrame, step: u32) -> Vec<u8> {
    let s = step.max(1) as usize;
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut out = Vec::with_capacity((w / s + 1) * (h / s + 1));
    for y in (0..h).step_by(s) {
        let row = y * w * 4;
        for x in (0..w).step_by(s) {
            let i = row + x * 4;
            let b = frame.bgra[i] as u32;
            let g = frame.bgra[i + 1] as u32;
            let r = frame.bgra[i + 2] as u32;
            out.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
        }
    }
    out
}

pub fn diff_pct(prev: &[u8], cur: &[u8]) -> f64 {
    if prev.is_empty() || prev.len() != cur.len() {
        return 100.0;
    }
    let changed = prev
        .iter()
        .zip(cur.iter())
        .filter(|(a, b)| a.abs_diff(**b) > 12)
        .count();
    ((changed as f64 * 100.0 / cur.len() as f64) * 100.0).round() / 100.0
}

pub fn save_jpeg(frame: &RawFrame, max_width: u32, quality: u8, name: &str) -> Result<PathBuf, String> {
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    let (dst_w, dst_h) = if max_width > 0 && src_w > max_width as usize {
        let scale = max_width as f64 / src_w as f64;
        (max_width as usize, ((src_h as f64 * scale).round() as usize).max(1))
    } else {
        (src_w, src_h)
    };

    let mut rgb = Vec::with_capacity(dst_w * dst_h * 3);
    for dy in 0..dst_h {
        let sy = (dy * src_h) / dst_h;
        let row = sy * src_w * 4;
        for dx in 0..dst_w {
            let sx = (dx * src_w) / dst_w;
            let i = row + sx * 4;
            rgb.push(frame.bgra[i + 2]);
            rgb.push(frame.bgra[i + 1]);
            rgb.push(frame.bgra[i]);
        }
    }

    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("TEMP").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("SkyEye").join("frames");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(name);

    let mut encoded = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut encoded, quality.clamp(10, 95));
    encoder
        .encode(&rgb, dst_w as u16, dst_h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| e.to_string())?;
    std::fs::write(&path, encoded).map_err(|e| e.to_string())?;
    Ok(path)
}
