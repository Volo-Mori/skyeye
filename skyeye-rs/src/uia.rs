use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationInvokePattern, TreeScope_Children, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_InvokePatternId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId,
};

use crate::win32;

#[derive(Debug, Clone, Serialize)]
pub struct UiItem {
    pub id: usize,
    #[serde(rename = "ref")]
    pub elem_ref: String,
    #[serde(rename = "type")]
    pub control_type: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub password: bool,
}

enum UiaReq {
    Tree {
        max_items: usize,
        hwnd: isize,
        window: String,
        as_text: bool,
        diff_only: bool,
        reply: oneshot::Sender<Value>,
    },
    InvokeRef {
        elem_ref: String,
        reply: oneshot::Sender<Value>,
    },
    ResolveRef {
        elem_ref: String,
        reply: oneshot::Sender<Option<(i32, i32, i32, i32)>>,
    },
}

#[derive(Clone)]
pub struct UiaHandle {
    tx: mpsc::Sender<UiaReq>,
}

impl UiaHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<UiaReq>();
        thread::Builder::new()
            .name("skyeye-uia8".to_string())
            .spawn(move || uia_worker_main(rx))
            .expect("failed to spawn UIA worker thread");
        Self { tx }
    }

    pub async fn tree(
        &self,
        max_items: usize,
        hwnd: isize,
        window: String,
        as_text: bool,
        diff_only: bool,
    ) -> Value {
        let (reply, recv) = oneshot::channel();
        if self
            .tx
            .send(UiaReq::Tree {
                max_items,
                hwnd,
                window,
                as_text,
                diff_only,
                reply,
            })
            .is_err()
        {
            return json!({ "ok": false, "error": "uia_worker_down" });
        }
        recv.await
            .unwrap_or_else(|_| json!({ "ok": false, "error": "uia_reply_dropped" }))
    }

    pub async fn invoke_ref(&self, elem_ref: String) -> Value {
        let (reply, recv) = oneshot::channel();
        if self.tx.send(UiaReq::InvokeRef { elem_ref, reply }).is_err() {
            return json!({ "ok": false, "error": "uia_worker_down" });
        }
        recv.await
            .unwrap_or_else(|_| json!({ "ok": false, "error": "uia_reply_dropped" }))
    }

    pub async fn resolve_ref(&self, elem_ref: String) -> Option<(i32, i32, i32, i32)> {
        let (reply, recv) = oneshot::channel();
        if self.tx.send(UiaReq::ResolveRef { elem_ref, reply }).is_err() {
            return None;
        }
        recv.await.ok().flatten()
    }
}

fn control_type_name(id: i32) -> &'static str {
    match id {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        _ => "Control",
    }
}

fn is_interesting_type(id: i32) -> bool {
    matches!(
        id,
        50000 // Button
            | 50002 // CheckBox
            | 50003 // ComboBox
            | 50004 // Edit
            | 50005 // Hyperlink
            | 50007 // ListItem
            | 50011 // MenuItem
            | 50013 // RadioButton
            | 50015 // Slider
            | 50019 // TabItem
            | 50020 // Text
            | 50024 // TreeItem
            | 50029 // DataItem
            | 50031 // SplitButton
    )
}

fn uia_worker_main(rx: mpsc::Receiver<UiaReq>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let automation: Result<IUIAutomation, _> =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER);

        let automation = match automation {
            Ok(a) => a,
            Err(e) => {
                while let Ok(req) = rx.recv() {
                    let msg = json!({ "ok": false, "error": format!("CUIAutomation8 init failed: {e}") });
                    match req {
                        UiaReq::Tree { reply, .. } | UiaReq::InvokeRef { reply, .. } => {
                            let _ = reply.send(msg);
                        }
                        UiaReq::ResolveRef { reply, .. } => {
                            let _ = reply.send(None);
                        }
                    }
                }
                CoUninitialize();
                return;
            }
        };

        let cache_req: Option<IUIAutomationCacheRequest> = automation.CreateCacheRequest().ok();
        if let Some(ref cr) = cache_req {
            let _ = cr.AddProperty(UIA_NamePropertyId);
            let _ = cr.AddProperty(UIA_ControlTypePropertyId);
            let _ = cr.AddProperty(UIA_BoundingRectanglePropertyId);
            let _ = cr.AddProperty(UIA_IsOffscreenPropertyId);
            let _ = cr.AddProperty(UIA_IsPasswordPropertyId);
        }

        let mut gen: u64 = 0;
        let mut handle_cache: HashMap<String, IUIAutomationElement> = HashMap::new();
        let mut prev_window = String::new();
        let mut prev_map: HashMap<String, (i32, i32, bool)> = HashMap::new();

        while let Ok(req) = rx.recv() {
            match req {
                UiaReq::Tree {
                    max_items,
                    hwnd,
                    window,
                    as_text,
                    diff_only,
                    reply,
                } => {
                    let mut target_hwnd = hwnd;
                    if target_hwnd == 0 && !window.is_empty() {
                        if let Some(w) = win32::find_window_by_title(&window) {
                            target_hwnd = w.hwnd;
                        }
                    }
                    if target_hwnd == 0 {
                        target_hwnd = win32::top_visible_non_self_hwnd();
                    }
                    if target_hwnd == 0 {
                        let _ = reply.send(json!({ "ok": false, "error": "no target window" }));
                        continue;
                    }

                    let root_res = if let Some(ref cr) = cache_req {
                        automation
                            .ElementFromHandleBuildCache(HWND(target_hwnd as *mut _), cr)
                    } else {
                        automation.ElementFromHandle(HWND(target_hwnd as *mut _))
                    };

                    let root = match root_res {
                        Ok(el) => el,
                        Err(e) => {
                            let _ = reply.send(json!({
                                "ok": false,
                                "error": format!("ElementFromHandle failed: {e}"),
                            }));
                            continue;
                        }
                    };

                    gen += 1;
                    handle_cache.clear();

                    let win_title = root
                        .CachedName()
                        .ok()
                        .map(|s| s.to_string())
                        .unwrap_or_default();

                    let mut items = Vec::with_capacity(max_items.min(128));
                    if let (Some(cr), Ok(cond)) = (&cache_req, automation.CreateTrueCondition()) {
                        let mut stack: Vec<(IUIAutomationElement, u8)> = vec![(root, 0)];
                        let mut visited = 0usize;
                        while let Some((el, depth)) = stack.pop() {
                            if items.len() >= max_items || visited > 1500 {
                                break;
                            }
                            visited += 1;

                            if depth > 0 {
                                let offscreen = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                                if !offscreen {
                                    let ct_id = el.CachedControlType().map(|c| c.0).unwrap_or(0);
                                    let name = el.CachedName().ok().map(|s| s.to_string()).unwrap_or_default();
                                    let name_trimmed = name.trim();
                                    if is_interesting_type(ct_id) || !name_trimmed.is_empty() {
                                        if let Ok(rect) = el.CachedBoundingRectangle() {
                                            let w = rect.right - rect.left;
                                            let h = rect.bottom - rect.top;
                                            if w > 0 && h > 0 && is_interesting_type(ct_id) {
                                                let id = items.len();
                                                let elem_ref = format!("g{gen}:{id}");
                                                let pw = el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);
                                                let safe_name = if pw {
                                                    "[REDACTED]".to_string()
                                                } else {
                                                    name_trimmed.chars().take(80).collect()
                                                };
                                                handle_cache.insert(elem_ref.clone(), el.clone());
                                                items.push(UiItem {
                                                    id,
                                                    elem_ref,
                                                    control_type: control_type_name(ct_id).to_string(),
                                                    name: safe_name,
                                                    x: rect.left + w / 2,
                                                    y: rect.top + h / 2,
                                                    password: pw,
                                                });
                                            }
                                        }
                                    }
                                }
                            }

                            if depth < 8 && items.len() < max_items {
                                if let Ok(children) = el.FindAllBuildCache(TreeScope_Children, &cond, cr) {
                                    let count = children.Length().unwrap_or(0);
                                    for i in (0..count).rev() {
                                        if let Ok(child) = children.GetElement(i) {
                                            stack.push((child, depth + 1));
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let mut cur_map: HashMap<String, (i32, i32, bool)> = HashMap::new();
                    let mut changed_items: Vec<&UiItem> = Vec::new();
                    let mut unchanged_count = 0usize;
                    let same_window = diff_only && !prev_window.is_empty() && prev_window == win_title;
                    for it in &items {
                        let key = format!("{}|{}", it.control_type, it.name);
                        let sig = (it.x, it.y, it.password);
                        if same_window && prev_map.get(&key) == Some(&sig) {
                            unchanged_count += 1;
                        } else {
                            changed_items.push(it);
                        }
                        cur_map.insert(key, sig);
                    }
                    prev_window = win_title.clone();
                    prev_map = cur_map;

                    if as_text {
                        let mut lines = Vec::with_capacity(changed_items.len() + 2);
                        if same_window {
                            lines.push(format!(
                                "WINDOW: {win_title} (diff: {} changed, {unchanged_count} unchanged)",
                                changed_items.len()
                            ));
                            for it in &changed_items {
                                let pw = if it.password { " [PW]" } else { "" };
                                lines.push(format!(
                                    "[{}] {}{} \"{}\" @ ({},{})",
                                    it.elem_ref, it.control_type, pw, it.name, it.x, it.y
                                ));
                            }
                        } else {
                            lines.push(format!("WINDOW: {win_title} ({} controls)", items.len()));
                            for it in &items {
                                let pw = if it.password { " [PW]" } else { "" };
                                lines.push(format!(
                                    "[{}] {}{} \"{}\" @ ({},{})",
                                    it.elem_ref, it.control_type, pw, it.name, it.x, it.y
                                ));
                            }
                        }
                        let _ = reply.send(json!({
                            "ok": true,
                            "gen": gen,
                            "window": win_title,
                            "count": items.len(),
                            "diff": same_window,
                            "unchanged_count": unchanged_count,
                            "text": lines.join("\n"),
                        }));
                    } else {
                        let _ = reply.send(json!({
                            "ok": true,
                            "gen": gen,
                            "window": win_title,
                            "count": items.len(),
                            "diff": same_window,
                            "unchanged_count": unchanged_count,
                            "items": items,
                        }));
                    }
                }
                UiaReq::InvokeRef { elem_ref, reply } => {
                    let Some(el) = handle_cache.get(&elem_ref) else {
                        let _ = reply.send(json!({
                            "ok": false,
                            "error": "stale_element",
                            "ref": elem_ref,
                        }));
                        continue;
                    };
                    let rect_opt = el.CachedBoundingRectangle().ok();
                    let center = rect_opt.as_ref().map(|rect| {
                        (
                            rect.left + (rect.right - rect.left) / 2,
                            rect.top + (rect.bottom - rect.top) / 2,
                        )
                    });
                    let invoked = el
                        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        .and_then(|p| p.Invoke())
                        .is_ok();
                    if invoked {
                        let (cx, cy) = center.unwrap_or((0, 0));
                        let _ = reply.send(json!({
                            "ok": true,
                            "ref": elem_ref,
                            "x": cx,
                            "y": cy,
                            "method": "invoke",
                        }));
                    } else if let Some((cx, cy)) = center {
                        let ok = win32::click_at(cx, cy, "left", 1);
                        let _ = reply.send(json!({ "ok": ok, "ref": elem_ref, "x": cx, "y": cy, "method": "click" }));
                    } else {
                        let _ = reply.send(json!({ "ok": false, "error": "stale_element", "ref": elem_ref }));
                    }
                }
                UiaReq::ResolveRef { elem_ref, reply } => {
                    let rect = handle_cache
                        .get(&elem_ref)
                        .and_then(|el| el.CachedBoundingRectangle().ok())
                        .map(|r| {
                            (
                                r.left,
                                r.top,
                                (r.right - r.left).max(8),
                                (r.bottom - r.top).max(8),
                            )
                        });
                    let _ = reply.send(rect);
                }
            }
        }
        CoUninitialize();
    }
}
