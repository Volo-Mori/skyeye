use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::state::AppState;
use crate::win32;

const VK_ESC: i32 = 0x1B;

/// Check whether any physical non-mouse, non-lock key transitioned down outside injected windows.
fn detect_physical_keypress(prev_keys: &mut [bool; 256]) -> bool {
    let mut triggered = false;
    for (vk, slot) in prev_keys.iter_mut().enumerate().take(0xFF).skip(0x08) {
        // Skip mouse buttons (0x01..0x06), Caps/Num/Scroll lock toggles, and IME/reserved keys
        if matches!(vk, 0x14 | 0x90 | 0x91 | 0xA0..=0xA5) {
            continue;
        }
        let down = unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 };
        if down && !*slot {
            triggered = true;
        }
        *slot = down;
    }
    triggered
}

/// Double-Esc emergency pause + instant physical user takeover monitor during active `/act` batches.
pub fn spawn_esc_listener(state: Arc<AppState>, running: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("skyeye-esc".to_string())
        .spawn(move || {
            let mut was_esc_down = false;
            let mut last_esc_press: Option<Instant> = None;
            let mut was_acting = false;
            let mut last_cursor = win32::get_cursor_pos();
            let mut prev_keys = [false; 256];

            while running.load(Ordering::Relaxed) {
                let esc_down = unsafe { (GetAsyncKeyState(VK_ESC) as u16 & 0x8000) != 0 };
                if esc_down && !was_esc_down {
                    let now = Instant::now();
                    if let Some(prev) = last_esc_press {
                        if now.duration_since(prev) <= Duration::from_millis(500) {
                            state.set_paused("double-esc".to_string());
                            state.overlay.set_mode("paused");
                            state.overlay.trigger_flash();
                            last_esc_press = None;
                        } else {
                            last_esc_press = Some(now);
                        }
                    } else {
                        last_esc_press = Some(now);
                    }
                }
                was_esc_down = esc_down;

                let acting = state.acting.load(Ordering::SeqCst);
                let takeover_on = state.physical_takeover.load(Ordering::SeqCst);
                let dragging_orb = state.dragging_orb.load(Ordering::SeqCst);
                if acting && takeover_on && !dragging_orb {
                    let cur_pt = win32::get_cursor_pos();
                    if !was_acting {
                        last_cursor = cur_pt;
                        let _ = detect_physical_keypress(&mut prev_keys);
                    } else {
                        let mut takeover = false;
                        if win32::in_injected_mouse_window() {
                            last_cursor = cur_pt;
                        } else {
                            let dx = cur_pt.0 - last_cursor.0;
                            let dy = cur_pt.1 - last_cursor.1;
                            if dx * dx + dy * dy > 30 * 30 {
                                takeover = true;
                            }
                        }

                        if win32::in_injected_key_window() {
                            let _ = detect_physical_keypress(&mut prev_keys);
                        } else if detect_physical_keypress(&mut prev_keys) {
                            takeover = true;
                        }

                        if takeover && !state.paused.load(Ordering::SeqCst) {
                            win32::release_all_modifiers();
                            state.set_paused("paused_by_user".to_string());
                            state.overlay.set_mode("paused");
                            state.overlay.trigger_flash();
                        }
                    }
                }
                was_acting = acting;

                thread::sleep(Duration::from_millis(25));
            }
        });
}
