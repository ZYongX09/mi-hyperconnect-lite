//! Platform tray adapters share the same actions and daemon callbacks.
use mi_core::config::TrayOpenMode;
#[cfg(not(target_os = "windows"))]
use std::sync::{Arc, atomic::Ordering, mpsc};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::AppTray;
#[cfg(not(target_os = "linux"))]
mod native;
#[cfg(not(target_os = "linux"))]
pub use native::AppTray;
#[cfg(target_os = "windows")]
pub use native::{run_daemon_tray_loop, wake_daemon_tray_loop};

pub enum TrayAction {
    ShowSend,
    ShowHub,
    Quit,
}

fn tooltip_for_mode(mode: TrayOpenMode) -> &'static str {
    match mode {
        TrayOpenMode::DoubleClick => "小米互联轻量版（左键双击打开设置）",
        TrayOpenMode::RightClick => "小米互联轻量版（右键单击打开设置）",
    }
}

#[cfg(not(target_os = "windows"))]
pub fn wake_daemon_tray_loop() {}

#[cfg(not(target_os = "windows"))]
pub fn run_daemon_tray_loop(
    initial_show: bool,
    initial_mode: TrayOpenMode,
    state_rx: mpsc::Receiver<(bool, TrayOpenMode)>,
    shutdown_flag: Arc<std::sync::atomic::AtomicBool>,
    on_show_send: impl Fn() + Send + 'static,
    on_show_hub: impl Fn() + Send + 'static,
    on_quit: impl Fn() + Send + 'static,
) {
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let mut cur_show = initial_show;
    let mut cur_mode = initial_mode;
    let mut tray: Option<AppTray> = AppTray::new(wake.clone(), cur_mode).ok();
    if !cur_show && let Some(t) = &tray {
        t.set_visible(false);
    }
    loop {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        while let Ok((show, mode)) = state_rx.try_recv() {
            if mode != cur_mode {
                cur_mode = mode;
                if let Some(t) = &mut tray {
                    t.set_mode(cur_mode);
                }
            }
            if show != cur_show {
                cur_show = show;
                if let Some(t) = &tray {
                    t.set_visible(cur_show);
                } else if cur_show {
                    tray = AppTray::new(wake.clone(), cur_mode).ok();
                }
            }
        }
        if let Some(t) = &tray {
            while let Some(action) = t.poll_action() {
                match action {
                    TrayAction::ShowSend => on_show_send(),
                    TrayAction::ShowHub => on_show_hub(),
                    TrayAction::Quit => {
                        on_quit();
                        return;
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}
