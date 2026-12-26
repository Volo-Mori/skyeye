use std::collections::{HashMap, VecDeque};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP,
    HGDIOBJ, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
    GetWindowLongPtrW, GetWindowLongW, GWLP_USERDATA, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_HIDE, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowLongW,
    ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::overlay::{OverlayHandle, Rgb, TextDraw, blend_px, draw_text_premul, parse_hex_rgb};
use crate::win32;

const MAX_HISTORY: usize = 20;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DiagramNode {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DiagramEdge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HudRequest {
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub diagram: Option<String>,
    #[serde(default)]
    pub nodes: Option<Vec<DiagramNode>>,
    #[serde(default)]
    pub edges: Option<Vec<DiagramEdge>>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub typewriter: Option<bool>,
}

fn default_mode() -> String {
    "text".to_string()
}

#[derive(Clone, Debug, Serialize)]
pub struct HudCardRecord {
    pub id: u64,
    pub ts: u64,
    pub mode: String,
    pub title: String,
    pub text: String,
    pub nodes: Vec<DiagramNode>,
    pub edges: Vec<DiagramEdge>,
    pub color: String,
    pub duration_ms: u64,
}

#[derive(Clone)]
enum ActiveCard {
    Text {
        title: String,
        lines: Vec<String>,
        total_chars: usize,
        color: Rgb,
        typewriter: bool,
        created: Instant,
        duration: Option<Duration>,
    },
    Diagram {
        title: String,
        nodes: Vec<DiagramNode>,
        edges: Vec<DiagramEdge>,
        color: Rgb,
        created: Instant,
        duration: Option<Duration>,
    },
}

#[derive(Clone)]
pub struct HudCardHandle {
    active: Arc<(Mutex<Option<ActiveCard>>, Condvar)>,
    history: Arc<Mutex<VecDeque<HudCardRecord>>>,
    running: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
    force_click_through: Arc<AtomicBool>,
}

impl HudCardHandle {
    pub fn disabled() -> Self {
        Self {
            active: Arc::new((Mutex::new(None), Condvar::new())),
            history: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_HISTORY))),
            running: Arc::new(AtomicBool::new(false)),
            next_id: Arc::new(AtomicU64::new(1)),
            force_click_through: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn spawn(overlay: OverlayHandle) -> Self {
        let active = Arc::new((Mutex::new(None), Condvar::new()));
        let history = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_HISTORY)));
        let running = Arc::new(AtomicBool::new(true));
        let next_id = Arc::new(AtomicU64::new(1));
        let hwnd = Arc::new(AtomicIsize::new(0));
        let force_click_through = Arc::new(AtomicBool::new(false));

        let a = Arc::clone(&active);
        let r = Arc::clone(&running);
        let h = Arc::clone(&hwnd);
        let fct = Arc::clone(&force_click_through);
        let _ = thread::Builder::new()
            .name("skyeye-hud-card".to_string())
            .spawn(move || hud_card_thread(a, r, h, fct, overlay));

        Self {
            active,
            history,
            running,
            next_id,
            force_click_through,
        }
    }

    pub fn set_click_through(&self, on: bool) {
        self.force_click_through.store(on, Ordering::SeqCst);
        let (_, cv) = &*self.active;
        cv.notify_one();
    }

    pub fn apply(&self, req: HudRequest) -> Result<Option<HudCardRecord>, String> {
        let mode = req.mode.trim().to_ascii_lowercase();
        if mode == "clear" {
            let (lock, cv) = &*self.active;
            if let Ok(mut guard) = lock.lock() {
                *guard = None;
                cv.notify_all();
            }
            return Ok(None);
        }

        let color_hex = req
            .color
            .as_deref()
            .and_then(|s| parse_hex_rgb(s).map(|_| s.trim().to_ascii_uppercase()))
            .unwrap_or_else(|| "#22D3EE".to_string());
        let color = parse_hex_rgb(&color_hex).unwrap_or(Rgb(34.0, 211.0, 238.0));

        let dur_ms = match req.duration_ms {
            Some(0) => 0,
            Some(ms) => ms.clamp(500, 120_000),
            None => 8_000,
        };
        let duration = if dur_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(dur_ms))
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let (card, record) = match mode.as_str() {
            "text" => {
                let body = req.body.or(req.text).unwrap_or_default();
                let title = if req.title.trim().is_empty() {
                    "SkyEye HUD".to_string()
                } else {
                    req.title.trim().chars().take(48).collect()
                };
                let lines = wrap_text(&body, 42, 10);
                let total_chars: usize = lines.iter().map(|l| l.chars().count()).sum();
                let tw = req.typewriter.unwrap_or(true);
                let card = ActiveCard::Text {
                    title: title.clone(),
                    lines,
                    total_chars,
                    color,
                    typewriter: tw,
                    created: Instant::now(),
                    duration,
                };
                let rec = HudCardRecord {
                    id,
                    ts,
                    mode: "text".to_string(),
                    title,
                    text: body,
                    nodes: Vec::new(),
                    edges: Vec::new(),
                    color: color_hex,
                    duration_ms: dur_ms,
                };
                (card, rec)
            }
            "diagram" => {
                let title = if req.title.trim().is_empty() {
                    "Architecture Flow".to_string()
                } else {
                    req.title.trim().chars().take(48).collect()
                };
                let (nodes, edges, raw_txt) = if let Some(ns) = req.nodes {
                    if ns.is_empty() {
                        return Err("diagram nodes cannot be empty".to_string());
                    }
                    let es = req.edges.unwrap_or_default();
                    (ns, es, req.diagram.or(req.text).unwrap_or_default())
                } else {
                    let raw = req.diagram.or(req.text).or(req.body).unwrap_or_default();
                    let (ns, es) = parse_arrow_diagram(&raw);
                    if ns.is_empty() {
                        return Err("could not parse diagram nodes (use 'A -> B -> C' or nodes/edges)".to_string());
                    }
                    (ns, es, raw)
                };
                let card = ActiveCard::Diagram {
                    title: title.clone(),
                    nodes: nodes.clone(),
                    edges: edges.clone(),
                    color,
                    created: Instant::now(),
                    duration,
                };
                let rec = HudCardRecord {
                    id,
                    ts,
                    mode: "diagram".to_string(),
                    title,
                    text: raw_txt,
                    nodes,
                    edges,
                    color: color_hex,
                    duration_ms: dur_ms,
                };
                (card, rec)
            }
            _ => {
                return Err(format!(
                    "invalid hud mode '{mode}' (expected text, diagram, or clear)"
                ));
            }
        };

        if let Ok(mut hist) = self.history.lock() {
            hist.push_front(record.clone());
            while hist.len() > MAX_HISTORY {
                hist.pop_back();
            }
        }
        let (lock, cv) = &*self.active;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(card);
            cv.notify_all();
        }
        Ok(Some(record))
    }

    pub fn history(&self) -> Vec<HudCardRecord> {
        self.history
            .lock()
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let (_, cv) = &*self.active;
        cv.notify_all();
    }
}

pub fn wrap_text(input: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in input.replace("\r\n", "\n").split('\n') {
        if out.len() >= max_lines {
            break;
        }
        let trimmed = para.trim();
        if trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in trimmed.split_whitespace() {
            if cur.is_empty() {
                cur = word.chars().take(max_cols).collect();
            } else if cur.chars().count() + 1 + word.chars().count() <= max_cols {
                cur.push(' ');
                cur.push_str(word);
            } else {
                out.push(cur);
                if out.len() >= max_lines {
                    cur = String::new();
                    break;
                }
                cur = word.chars().take(max_cols).collect();
            }
        }
        if !cur.is_empty() && out.len() < max_lines {
            out.push(cur);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

pub fn parse_arrow_diagram(raw: &str) -> (Vec<DiagramNode>, Vec<DiagramEdge>) {
    let mut nodes: Vec<DiagramNode> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<DiagramEdge> = Vec::new();

    let mut ensure_node = |raw_lbl: &str| -> String {
        let lbl = raw_lbl.trim().trim_matches('"').trim_matches('\'');
        let id = lbl
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
            .trim_matches('_')
            .to_string();
        let key = if id.is_empty() {
            format!("n{}", nodes.len())
        } else {
            id
        };
        if !seen.contains_key(&key) && nodes.len() < 12 {
            seen.insert(key.clone(), nodes.len());
            nodes.push(DiagramNode {
                id: key.clone(),
                label: lbl.chars().take(24).collect(),
            });
        }
        key
    };

    for line in raw.replace("\r\n", "\n").lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split("->").collect();
        if parts.len() == 1 {
            if !parts[0].is_empty() {
                let _ = ensure_node(parts[0]);
            }
            continue;
        }
        let mut prev_id: Option<String> = None;
        for part in parts {
            let mut seg = part.trim();
            let mut edge_lbl: Option<String> = None;
            // Support -->|label| Target syntax
            if let Some(rest) = seg.strip_prefix('|') {
                if let Some((el, after)) = rest.split_once('|') {
                    edge_lbl = Some(el.trim().chars().take(16).collect());
                    seg = after.trim();
                }
            }
            if seg.is_empty() {
                continue;
            }
            let cur_id = ensure_node(seg);
            if let Some(p) = prev_id {
                if p != cur_id {
                    edges.push(DiagramEdge {
                        from: p,
                        to: cur_id.clone(),
                        label: edge_lbl,
                    });
                }
            }
            prev_id = Some(cur_id);
        }
    }

    (nodes, edges)
}

fn fill_rounded_card(buf: &mut [u8], w: i32, h: i32, border_col: Rgb, fade: f32) {
    let bg = Rgb(11.0, 14.0, 22.0);
    let r = 10.0f32;
    for y in 0..h {
        for x in 0..w {
            let qx = ((x as f32 + 0.5) - w as f32 * 0.5).abs() - (w as f32 * 0.5 - r);
            let qy = ((y as f32 + 0.5) - h as f32 * 0.5).abs() - (h as f32 * 0.5 - r);
            let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            if sdf <= 0.8 {
                if sdf < 0.0 {
                    blend_px(buf, w, h, x, y, bg, 0.93 * fade);
                }
                let rim = (1.0 - sdf.abs() / 1.4).clamp(0.0, 1.0);
                if rim > 0.0 {
                    blend_px(buf, w, h, x, y, border_col, rim * 0.85 * fade);
                }
            }
        }
    }
}

fn draw_line_aa(buf: &mut [u8], dims: (i32, i32), pts: (f32, f32, f32, f32), col: Rgb, alpha: f32) {
    let (w, h) = dims;
    let (x0, y0, x1, y1) = pts;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil() as i32;
    if steps <= 0 {
        return;
    }
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let px = x0 + dx * t;
        let py = y0 + dy * t;
        let ix = px.round() as i32;
        let iy = py.round() as i32;
        for oy in -1..=1 {
            for ox in -1..=1 {
                let d = (((ix + ox) as f32 - px).powi(2) + ((iy + oy) as f32 - py).powi(2)).sqrt();
                if d < 1.5 {
                    let aa = (1.0 - d / 1.5).clamp(0.0, 1.0);
                    blend_px(buf, w, h, ix + ox, iy + oy, col, alpha * aa);
                }
            }
        }
    }
}

fn draw_node_box(
    buf: &mut [u8],
    dims: (i32, i32),
    rect: (i32, i32, i32, i32),
    label: &str,
    col: Rgb,
    fade: f32,
) {
    let (cw, ch) = dims;
    let (bx, by, bw, bh) = rect;
    let fill = Rgb(18.0, 26.0, 40.0);
    for yy in by..(by + bh) {
        for xx in bx..(bx + bw) {
            let edge = yy <= by + 1 || yy >= by + bh - 2 || xx <= bx + 1 || xx >= bx + bw - 2;
            blend_px(
                buf,
                cw,
                ch,
                xx,
                yy,
                if edge { col } else { fill },
                (if edge { 0.90 } else { 0.92 }) * fade,
            );
        }
    }
    let tx = bx + 8;
    draw_text_premul(
        buf,
        cw,
        ch,
        TextDraw {
            rect: [tx, by + 4, (bw - 14).max(10), (bh - 8).max(10)],
            text: label,
            font_px: 13,
            bold: true,
            rgb: Rgb(236.0, 244.0, 255.0),
            alpha: 0.98 * fade,
        },
    );
}

fn render_text_card(
    buf: &mut [u8],
    dims: (i32, i32),
    title: &str,
    lines: &[String],
    total_chars: usize,
    col: Rgb,
    anim: (bool, f32, f32),
) {
    let (cw, ch) = dims;
    let (typewriter, elapsed, fade) = anim;
    buf.fill(0);
    fill_rounded_card(buf, cw, ch, col, fade);

    // Header
    draw_text_premul(
        buf,
        cw,
        ch,
        TextDraw {
            rect: [16, 10, cw - 32, 22],
            text: title,
            font_px: 14,
            bold: true,
            rgb: col,
            alpha: 0.98 * fade,
        },
    );
    for x in 16..(cw - 16) {
        blend_px(buf, cw, ch, x, 35, col, 0.30 * fade);
    }

    let mut budget = if typewriter {
        ((elapsed * 115.0).floor() as usize).max(1)
    } else {
        total_chars + 1
    };

    for (idx, line) in lines.iter().enumerate() {
        if budget == 0 {
            break;
        }
        let lc = line.chars().count();
        let take = lc.min(budget);
        budget = budget.saturating_sub(take);
        let mut shown: String = line.chars().take(take).collect();
        if typewriter && budget == 0 && take < total_chars && ((elapsed * 4.0) as i32) % 2 == 0 {
            shown.push('▌');
        }
        draw_text_premul(
            buf,
            cw,
            ch,
            TextDraw {
                rect: [16, 44 + (idx as i32) * 21, cw - 32, 20],
                text: &shown,
                font_px: 13,
                bold: false,
                rgb: Rgb(228.0, 236.0, 248.0),
                alpha: 0.96 * fade,
            },
        );
    }
}

pub fn layout_diagram(
    nodes: &[DiagramNode],
    edges: &[DiagramEdge],
    cw: i32,
) -> (Vec<(i32, i32, i32, i32)>, i32) {
    let n = nodes.len();
    let idx_map: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.as_str(), i))
        .collect();
    let mut depth = vec![0usize; n];
    for _ in 0..n {
        for e in edges {
            if let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str()))
            {
                if depth[v] <= depth[u] && depth[u] + 1 < n {
                    depth[v] = depth[u] + 1;
                }
            }
        }
    }

    let max_d = depth.iter().copied().max().unwrap_or(0);
    let cols = (max_d + 1).clamp(1, 4);
    let mut col_counts = vec![0usize; cols];
    let mut col_pos = Vec::with_capacity(n);
    for &d in &depth {
        let c = d % cols;
        let r = col_counts[c];
        col_counts[c] += 1;
        col_pos.push((c, r));
    }
    let max_rows = col_counts.into_iter().max().unwrap_or(1).max(1);
    let pad_x = 18;
    let top_y = 48;
    let gap_x = 24;
    let gap_y = 18;
    let avail_w = (cw - pad_x * 2 - gap_x * (cols as i32 - 1)).max(80);
    let box_w = (avail_w / cols as i32).clamp(84, 150);
    let box_h = 34;

    let total_used_w = cols as i32 * box_w + (cols as i32 - 1) * gap_x;
    let start_x = ((cw - total_used_w) / 2).max(pad_x);

    let rects = col_pos
        .into_iter()
        .map(|(c, r)| {
            let x = start_x + c as i32 * (box_w + gap_x);
            let y = top_y + r as i32 * (box_h + gap_y);
            (x, y, box_w, box_h)
        })
        .collect();
    let total_h = (top_y + max_rows as i32 * box_h + (max_rows as i32 - 1) * gap_y + 20).clamp(120, 420);
    (rects, total_h)
}

type DiagramGraph<'a> = (&'a [DiagramNode], &'a [DiagramEdge], &'a [(i32, i32, i32, i32)]);

fn render_diagram_card(
    buf: &mut [u8],
    dims: (i32, i32),
    title: &str,
    graph: DiagramGraph<'_>,
    col: Rgb,
    anim: (f32, f32),
) {
    let (cw, ch) = dims;
    let (nodes, edges, rects) = graph;
    let (elapsed, fade) = anim;
    buf.fill(0);
    fill_rounded_card(buf, cw, ch, col, fade);

    draw_text_premul(
        buf,
        cw,
        ch,
        TextDraw {
            rect: [16, 10, cw - 32, 22],
            text: title,
            font_px: 14,
            bold: true,
            rgb: col,
            alpha: 0.98 * fade,
        },
    );
    for x in 16..(cw - 16) {
        blend_px(buf, cw, ch, x, 35, col, 0.30 * fade);
    }

    let anim_p = (elapsed / 0.65).clamp(0.0, 1.0);
    let idx_map: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.as_str(), i))
        .collect();

    // Draw edges with animated progressive reveal + arrowheads
    for (ei, e) in edges.iter().enumerate() {
        let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str()))
        else {
            continue;
        };
        let edge_p = (anim_p * (edges.len().max(1) as f32) - ei as f32 * 0.45).clamp(0.0, 1.0);
        if edge_p <= 0.02 {
            continue;
        }
        let (ux, uy, uw, uh) = rects[u];
        let (vx, vy, vw, vh) = rects[v];
        let (sx, sy, ex, ey) = if vx > ux + uw - 4 {
            ((ux + uw) as f32, (uy + uh / 2) as f32, vx as f32, (vy + vh / 2) as f32)
        } else if ux > vx + vw - 4 {
            (ux as f32, (uy + uh / 2) as f32, (vx + vw) as f32, (vy + vh / 2) as f32)
        } else {
            ((ux + uw / 2) as f32, (uy + uh) as f32, (vx + vw / 2) as f32, vy as f32)
        };
        let cur_ex = sx + (ex - sx) * edge_p;
        let cur_ey = sy + (ey - sy) * edge_p;
        draw_line_aa(buf, (cw, ch), (sx, sy, cur_ex, cur_ey), col, 0.90 * fade);

        if edge_p > 0.85 {
            let ang = (ey - sy).atan2(ex - sx);
            let head_len = 7.5f32;
            let a1 = ang + 2.65;
            let a2 = ang - 2.65;
            draw_line_aa(
                buf,
                (cw, ch),
                (
                    cur_ex,
                    cur_ey,
                    cur_ex + head_len * a1.cos(),
                    cur_ey + head_len * a1.sin(),
                ),
                col,
                0.95 * fade,
            );
            draw_line_aa(
                buf,
                (cw, ch),
                (
                    cur_ex,
                    cur_ey,
                    cur_ex + head_len * a2.cos(),
                    cur_ey + head_len * a2.sin(),
                ),
                col,
                0.95 * fade,
            );
        }
    }

    // Draw nodes
    for (i, nd) in nodes.iter().enumerate() {
        let node_p = (anim_p * 1.4 - (i as f32) * 0.12).clamp(0.0, 1.0);
        if node_p <= 0.02 {
            continue;
        }
        draw_node_box(buf, (cw, ch), rects[i], &nd.label, col, fade * node_p);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_RBUTTONUP {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Arc<(Mutex<Option<ActiveCard>>, Condvar)>;
        if !ptr.is_null() {
            let (lock, cv) = &**ptr;
            if let Ok(mut g) = lock.lock() {
                *g = None;
                cv.notify_all();
            }
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn create_dib(
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    w: i32,
    h: i32,
) -> Option<(HBITMAP, HGDIOBJ, *mut u8)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(hbmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut ptr, None, 0) else {
        return None;
    };
    if ptr.is_null() {
        let _ = DeleteObject(hbmp);
        return None;
    }
    let old = SelectObject(mem_dc, hbmp);
    Some((hbmp, old, ptr as *mut u8))
}

fn hud_card_thread(
    active: Arc<(Mutex<Option<ActiveCard>>, Condvar)>,
    running: Arc<AtomicBool>,
    hwnd_slot: Arc<AtomicIsize>,
    force_click_through: Arc<AtomicBool>,
    overlay: OverlayHandle,
) {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = w!("SkyEyeHudCardV2");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("SkyEyeCard"),
            WS_POPUP,
            100,
            100,
            380,
            160,
            None,
            None,
            hinst,
            None,
        ) else {
            return;
        };

        let active_box = Box::into_raw(Box::new(Arc::clone(&active)));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, active_box as isize);
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        let mut was_cap_vis = overlay.is_capture_visible();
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
        let mut cur_w = 380i32;
        let mut cur_h = 160i32;
        let Some((mut hbmp, mut old_obj, mut bits_ptr)) = create_dib(mem_dc, cur_w, cur_h) else {
            hwnd_slot.store(0, Ordering::Release);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DeleteDC(mem_dc);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(active_box));
            return;
        };
        let mut was_ct = false;
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();

        while running.load(Ordering::Acquire) {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let cur_card: Option<ActiveCard> = {
                let (lock, cv) = &*active;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                if let Some(ref c) = *guard {
                    let expired = match c {
                        ActiveCard::Text { created, duration, .. }
                        | ActiveCard::Diagram { created, duration, .. } => {
                            duration.map(|d| created.elapsed() >= d).unwrap_or(false)
                        }
                    };
                    if expired {
                        *guard = None;
                    }
                }
                if guard.is_none() {
                    if visible {
                        visible = false;
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    let _ = cv.wait_timeout(guard, Duration::from_millis(200));
                    continue;
                }
                guard.clone()
            };

            let Some(card) = cur_card else {
                continue;
            };

            let want_cv = overlay.is_capture_visible();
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

            let want_ct = force_click_through.load(Ordering::SeqCst);
            if want_ct != was_ct {
                was_ct = want_ct;
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let next = if want_ct {
                    ex | WS_EX_TRANSPARENT.0 as i32
                } else {
                    ex & !(WS_EX_TRANSPARENT.0 as i32)
                };
                if next != ex {
                    let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next);
                }
            }

            let (need_w, need_h, diag_rects) = match &card {
                ActiveCard::Text { lines, .. } => {
                    let h = (56 + (lines.len() as i32) * 21).clamp(96, 320);
                    (380, h, Vec::new())
                }
                ActiveCard::Diagram { nodes, edges, .. } => {
                    let cw = if nodes.len() <= 3 { 440 } else { 540 };
                    let (rects, h) = layout_diagram(nodes, edges, cw);
                    (cw, h, rects)
                }
            };

            if need_w != cur_w || need_h != cur_h {
                SelectObject(mem_dc, old_obj);
                let _ = DeleteObject(hbmp);
                if let Some((nb, no, np)) = create_dib(mem_dc, need_w, need_h) {
                    hbmp = nb;
                    old_obj = no;
                    bits_ptr = np;
                    cur_w = need_w;
                    cur_h = need_h;
                } else {
                    break;
                }
            }

            if !visible {
                visible = true;
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }

            let pixels = std::slice::from_raw_parts_mut(bits_ptr, (cur_w * cur_h * 4) as usize);
            match &card {
                ActiveCard::Text {
                    title,
                    lines,
                    total_chars,
                    color,
                    typewriter,
                    created,
                    duration,
                } => {
                    let el = created.elapsed().as_secs_f32();
                    let fade = duration
                        .map(|d| {
                            let rem = d.as_secs_f32() - el;
                            if rem < 0.35 { (rem / 0.35).clamp(0.0, 1.0) } else { 1.0 }
                        })
                        .unwrap_or(1.0);
                    render_text_card(
                        pixels,
                        (cur_w, cur_h),
                        title,
                        lines,
                        *total_chars,
                        *color,
                        (*typewriter, el, fade),
                    );
                }
                ActiveCard::Diagram {
                    title,
                    nodes,
                    edges,
                    color,
                    created,
                    duration,
                } => {
                    let el = created.elapsed().as_secs_f32();
                    let fade = duration
                        .map(|d| {
                            let rem = d.as_secs_f32() - el;
                            if rem < 0.35 { (rem / 0.35).clamp(0.0, 1.0) } else { 1.0 }
                        })
                        .unwrap_or(1.0);
                    render_diagram_card(
                        pixels,
                        (cur_w, cur_h),
                        title,
                        (nodes, edges, &diag_rects),
                        *color,
                        (el, fade),
                    );
                }
            }

            // Anchor card beside the orb's live (x, y) position, auto-flipping within work area
            let (ox, oy, ow, _oh) = overlay.orb_bounds();
            let (wl, wt, wr, wb) = win32::work_area_rect();
            let px = if ox + ow + 14 + cur_w <= wr - 8 {
                ox + ow + 14
            } else if ox - 14 - cur_w >= wl + 8 {
                ox - 14 - cur_w
            } else {
                (wr - cur_w - 16).max(wl + 8)
            };
            let py = oy.clamp(wt + 8, (wb - cur_h - 8).max(wt + 8));

            let dst_pos = POINT { x: px, y: py };
            let src_pos = POINT { x: 0, y: 0 };
            let win_size = SIZE { cx: cur_w, cy: cur_h };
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

        hwnd_slot.store(0, Ordering::Release);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(active_box));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_diagram_parser_handles_chains_and_multiline() {
        let (nodes, edges) = parse_arrow_diagram("User -> SkyEye -> Win32 UIA -> Notepad");
        assert_eq!(nodes.len(), 4);
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[0].from, "User");
        assert_eq!(edges[2].to, "Notepad");

        let (n2, e2) = parse_arrow_diagram("A -> |boot| B\nB -> C\nA -> C");
        assert_eq!(n2.len(), 3);
        assert_eq!(e2.len(), 3);
        assert_eq!(e2[0].label.as_deref(), Some("boot"));

        let (rects, h) = layout_diagram(&n2, &e2, 460);
        assert_eq!(rects.len(), 3);
        assert!(h >= 120);
    }
}
