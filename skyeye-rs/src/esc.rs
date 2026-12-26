use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};

use crate::state::AppState;

/// Double-Esc emergency pause listener (zero global hook DLL, ~0% CPU at 25ms tick).
pub fn spawn_esc_listener(state: Arc<AppState>, running: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("skyeye-esc".to_string())
        .spawn(move || {
            let mut was_down = false;
            let mut last_press: Option<Instant> = None;

            while running.load(Ordering::Relaxed) {
                let down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };
                if down && !was_down {
                    let now = Instant::now();
                    if let Some(prev) = last_press {
                        if now.duration_since(prev) <= Duration::from_millis(500) {
                            state.set_paused("double-esc".to_string());
                            state.overlay.set_mode("paused");
                            last_press = None;
                        } else {
                            last_press = Some(now);
                        }
                    } else {
                        last_press = Some(now);
                    }
                }
                was_down = down;
                thread::sleep(Duration::from_millis(25));
            }
        });
}
