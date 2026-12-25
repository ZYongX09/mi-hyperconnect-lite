//! Cross-platform system tray and menu dispatch.
//!   - DoubleClick mode: left double-click opens Settings; right-click shows the
//!     native menu （打开主界面 / 发送文件... / 退出小米互联轻量版）.
//!   - RightClick mode : single right-click (button up) directly opens Settings.
//!     On Windows no menu is attached in this mode; on non-Windows (Linux
//!     AppIndicator) the menu stays attached in both modes, as in the baseline,
//!     because some desktop environments only expose the tray icon through its
//!     menu (an icon without one may not show or accept clicks).
//!
//! Uses a single global `TrayIconEvent` dispatcher backed by atomics/mutexes so
//! `tray-icon`'s `OnceCell` handler never goes stale when toggling modes or visibility.
use crate::icon;
use anyhow::Result;
use mi_core::config::TrayOpenMode;
use std::sync::{
    Arc, Mutex, Once,
    atomic::{AtomicU8, Ordering},
    mpsc,
};
use tray_icon::menu::{IconMenuItem, Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub enum TrayAction {
    ShowSend,
    ShowHub,
    Quit,
}

fn mode_to_u8(mode: TrayOpenMode) -> u8 {
    match mode {
        TrayOpenMode::DoubleClick => 0,
        TrayOpenMode::RightClick => 1,
    }
}

fn u8_to_mode(v: u8) -> TrayOpenMode {
    if v == 1 {
        TrayOpenMode::RightClick
    } else {
        TrayOpenMode::DoubleClick
    }
}

fn should_open_hub(mode: TrayOpenMode, event: &TrayIconEvent) -> bool {
    match mode {
        TrayOpenMode::DoubleClick => matches!(
            event,
            TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ),
        TrayOpenMode::RightClick => matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                ..
            }
        ),
    }
}

fn tooltip_for_mode(mode: TrayOpenMode) -> &'static str {
    match mode {
        TrayOpenMode::DoubleClick => "小米互联轻量版（左键双击打开设置）",
        TrayOpenMode::RightClick => "小米互联轻量版（右键单击打开设置）",
    }
}

struct TrayMenuIds {
    open: MenuId,
    send: MenuId,
    quit: MenuId,
}

struct SharedTrayDispatch {
    mode: AtomicU8,
    tx: Mutex<Option<mpsc::Sender<TrayAction>>>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    menu_ids: Mutex<Option<TrayMenuIds>>,
}

static INIT_HANDLER: Once = Once::new();
static DISPATCH: std::sync::LazyLock<SharedTrayDispatch> =
    std::sync::LazyLock::new(|| SharedTrayDispatch {
        mode: AtomicU8::new(0),
        tx: Mutex::new(None),
        wake: Mutex::new(None),
        menu_ids: Mutex::new(None),
    });

fn ensure_global_handler() {
    INIT_HANDLER.call_once(|| {
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let mode = u8_to_mode(DISPATCH.mode.load(Ordering::Acquire));
            if should_open_hub(mode, &event) {
                if let Ok(guard) = DISPATCH.tx.lock()
                    && let Some(tx) = guard.as_ref()
                {
                    let _ = tx.send(TrayAction::ShowHub);
                }
                if let Ok(guard) = DISPATCH.wake.lock()
                    && let Some(wake) = guard.as_ref()
                {
                    wake();
                }
            }
        }));
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let action = {
                let guard = DISPATCH.menu_ids.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().and_then(|ids| {
                    if event.id == ids.open {
                        Some(TrayAction::ShowHub)
                    } else if event.id == ids.send {
                        Some(TrayAction::ShowSend)
                    } else if event.id == ids.quit {
                        Some(TrayAction::Quit)
                    } else {
                        None
                    }
                })
            };
            if let Some(action) = action {
                if let Ok(guard) = DISPATCH.tx.lock()
                    && let Some(tx) = guard.as_ref()
                {
                    let _ = tx.send(action);
                }
                if let Ok(guard) = DISPATCH.wake.lock()
                    && let Some(wake) = guard.as_ref()
                {
                    wake();
                }
            }
        })));
    });
}

/// Whether the native menu is attached (and shown on right-click) for `mode`.
///
/// Windows: only in DoubleClick mode — RightClick mode detaches it so a
/// right-click opens Settings directly. Non-Windows (Linux AppIndicator):
/// always attached, restoring the baseline; AppIndicator cannot remove a
/// menu once set anyway, and some desktop environments only expose the
/// tray icon through its menu.
fn menu_attached(mode: TrayOpenMode) -> bool {
    cfg!(not(target_os = "windows")) || mode == TrayOpenMode::DoubleClick
}

/// Build the native tray right-click menu.
/// Menu-item clicks are routed through `MenuEvent::set_event_handler` into
/// `DISPATCH.tx` and immediately invoke `wake()` so hidden GUI / idle Win32
/// loops respond without delay.
fn build_tray_menu() -> Result<(Menu, TrayMenuIds)> {
    let menu = Menu::new();
    let open_item = IconMenuItem::new("打开主界面", true, icon::Role::App.menu(), None);
    let send_item = IconMenuItem::new("发送文件...", true, icon::Role::Transfer.menu(), None);
    let quit_item = MenuItem::new("退出小米互联轻量版", true, None);
    let ids = TrayMenuIds {
        open: open_item.id().clone(),
        send: send_item.id().clone(),
        quit: quit_item.id().clone(),
    };
    menu.append(&open_item)?;
    menu.append(&send_item)?;
    menu.append(&quit_item)?;
    Ok((menu, ids))
}

pub struct AppTray {
    tray: TrayIcon,
    rx: mpsc::Receiver<TrayAction>,
}

impl AppTray {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>, open_mode: TrayOpenMode) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        DISPATCH
            .mode
            .store(mode_to_u8(open_mode), Ordering::Release);
        *DISPATCH.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        *DISPATCH.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
        ensure_global_handler();

        let egui::IconData {
            rgba,
            width: w,
            height: h,
        } = icon::Role::Tray.native();
        let tray_icon =
            Icon::from_rgba(rgba, w, h).map_err(|e| anyhow::anyhow!("create tray icon: {e}"))?;
        let attach_menu = menu_attached(open_mode);
        let builder = TrayIconBuilder::new()
            .with_tooltip(tooltip_for_mode(open_mode))
            .with_icon(tray_icon)
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(attach_menu);
        // Windows RightClick mode attaches no menu so a right-click opens
        // Settings directly; every other case (Windows DoubleClick, and
        // non-Windows in both modes) keeps the menu attached — see
        // `menu_attached`.
        let builder = if attach_menu {
            let (menu, menu_ids) = build_tray_menu()?;
            *DISPATCH.menu_ids.lock().unwrap_or_else(|e| e.into_inner()) = Some(menu_ids);
            builder.with_menu(Box::new(menu))
        } else {
            *DISPATCH.menu_ids.lock().unwrap_or_else(|e| e.into_inner()) = None;
            builder
        };

        let tray = builder.build()?;
        Ok(Self { tray, rx })
    }

    pub fn set_mode(&mut self, open_mode: TrayOpenMode) {
        DISPATCH
            .mode
            .store(mode_to_u8(open_mode), Ordering::Release);
        let _ = self.tray.set_tooltip(Some(tooltip_for_mode(open_mode)));
        // Windows: dynamically attach/detach the native right-click menu
        // with the mode (DoubleClick attaches, RightClick detaches).
        // Non-Windows: never touch the menu — it stays attached in both
        // modes (baseline behaviour; Linux AppIndicator cannot remove a
        // menu once set, and some desktop environments only expose the
        // tray icon through its menu). `should_open_hub` still gates the
        // direct-open action by mode.
        #[cfg(target_os = "windows")]
        match open_mode {
            TrayOpenMode::DoubleClick => match build_tray_menu() {
                Ok((menu, ids)) => {
                    *DISPATCH.menu_ids.lock().unwrap_or_else(|e| e.into_inner()) = Some(ids);
                    self.tray.set_menu(Some(Box::new(menu)));
                }
                Err(e) => tracing::warn!("[tray] failed to build tray menu: {e:#}"),
            },
            TrayOpenMode::RightClick => {
                *DISPATCH.menu_ids.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.tray.set_menu(None);
            }
        }
        self.tray
            .set_show_menu_on_right_click(menu_attached(open_mode));
        tracing::info!("[tray] updated open_mode={open_mode:?}");
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.tray.set_visible(visible);
        tracing::info!("[tray] updated visible={visible}");
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        self.rx.try_recv().ok()
    }
}

/// Convenience helper for daemon mode using a Win32 message loop (0% idle CPU).
#[cfg(target_os = "windows")]
mod win_loop {
    use super::*;

    const WM_APP_TRAY: u32 = 0x8000 + 17;
    static TRAY_LOOP_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    unsafe extern "system" {
        fn PostThreadMessageW(id_thread: u32, msg: u32, wp: usize, lp: isize) -> i32;
    }

    pub fn wake_daemon_tray_loop() {
        let tid = TRAY_LOOP_TID.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: Posting a `WM_APP_*` message to a live thread ID has no pointer aliasing.
            unsafe {
                let _ = PostThreadMessageW(tid, WM_APP_TRAY, 0, 0);
            }
        }
    }

    pub fn run_daemon_tray_loop(
        initial_show: bool,
        initial_mode: TrayOpenMode,
        state_rx: mpsc::Receiver<(bool, TrayOpenMode)>,
        shutdown_flag: Arc<std::sync::atomic::AtomicBool>,
        on_show_send: impl Fn() + Send + 'static,
        on_show_hub: impl Fn() + Send + 'static,
        on_quit: impl Fn() + Send + 'static,
    ) {
        #[repr(C)]
        #[derive(Default)]
        struct Point {
            x: i32,
            y: i32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct Msg {
            hwnd: isize,
            message: u32,
            wparam: usize,
            lparam: isize,
            time: u32,
            pt: Point,
            lprivate: u32,
        }
        const PM_REMOVE: u32 = 0x0001;
        const QS_ALLINPUT: u32 = 0x04FF;

        unsafe extern "system" {
            fn GetCurrentThreadId() -> u32;
            fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
            fn TranslateMessage(msg: *const Msg) -> i32;
            fn DispatchMessageW(msg: *const Msg) -> isize;
            fn MsgWaitForMultipleObjectsEx(
                count: u32,
                handles: *const isize,
                ms: u32,
                wake_mask: u32,
                flags: u32,
            ) -> u32;
        }

        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let tid = unsafe { GetCurrentThreadId() };
        TRAY_LOOP_TID.store(tid, Ordering::Release);
        // SAFETY: Posting a `WM_APP_*` wake message to `tid` carries no pointers.
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_TRAY, 0, 0);
        });
        let mut cur_show = initial_show;
        let mut cur_mode = initial_mode;
        let mut tray: Option<AppTray> = match AppTray::new(wake.clone(), cur_mode) {
            Ok(t) => {
                if !cur_show {
                    t.set_visible(false);
                }
                Some(t)
            }
            Err(e) => {
                tracing::warn!("[tray] failed to create tray icon: {e:#}");
                None
            }
        };

        let mut msg = Msg::default();
        loop {
            if shutdown_flag.load(Ordering::Acquire) {
                tracing::info!("[tray] shutdown flag set; exiting daemon tray loop");
                break;
            }
            while let Ok((show, mode)) = state_rx.try_recv() {
                if mode != cur_mode {
                    cur_mode = mode;
                    if let Some(t) = &mut tray {
                        t.set_mode(cur_mode);
                    } else {
                        DISPATCH.mode.store(mode_to_u8(cur_mode), Ordering::Release);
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
            // SAFETY: `msg` is valid writable stack storage drained on the owning message-loop thread.
            unsafe {
                while PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(t) = &tray {
                while let Some(action) = t.poll_action() {
                    match action {
                        TrayAction::ShowSend => {
                            tracing::info!("[tray] action=ShowSend");
                            on_show_send();
                        }
                        TrayAction::ShowHub => {
                            tracing::info!("[tray] action=ShowHub mode={cur_mode:?}");
                            on_show_hub();
                        }
                        TrayAction::Quit => {
                            tracing::info!("[tray] action=Quit");
                            on_quit();
                            return;
                        }
                    }
                }
            }
            // Sleep in kernel waiting for OS window/tray messages (0.0% idle CPU).
            if shutdown_flag.load(Ordering::Acquire) {
                break;
            }
            // SAFETY: `count == 0` with null handle array waits only on thread input queue / timeout.
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(0, core::ptr::null(), 500, QS_ALLINPUT, 0);
            }
        }
        TRAY_LOOP_TID.store(0, Ordering::Release);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn wake_daemon_tray_loop() {}

#[cfg(target_os = "windows")]
pub use win_loop::{run_daemon_tray_loop, wake_daemon_tray_loop};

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

#[cfg(test)]
mod tests {
    use super::*;
    use tray_icon::{Rect, TrayIconId, dpi::PhysicalPosition};

    fn dummy_click(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
        TrayIconEvent::Click {
            id: TrayIconId::new("test"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button,
            button_state,
        }
    }

    fn dummy_dblclick(button: MouseButton) -> TrayIconEvent {
        TrayIconEvent::DoubleClick {
            id: TrayIconId::new("test"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button,
        }
    }

    #[test]
    fn double_click_mode_only_triggers_on_left_double_click() {
        let m = TrayOpenMode::DoubleClick;
        assert!(should_open_hub(m, &dummy_dblclick(MouseButton::Left)));
        assert!(!should_open_hub(m, &dummy_dblclick(MouseButton::Right)));
        assert!(!should_open_hub(
            m,
            &dummy_click(MouseButton::Left, MouseButtonState::Up)
        ));
        assert!(!should_open_hub(
            m,
            &dummy_click(MouseButton::Right, MouseButtonState::Up)
        ));
        assert!(!should_open_hub(
            m,
            &dummy_click(MouseButton::Right, MouseButtonState::Down)
        ));
    }

    #[test]
    fn right_click_mode_only_triggers_on_right_up() {
        let m = TrayOpenMode::RightClick;
        assert!(should_open_hub(
            m,
            &dummy_click(MouseButton::Right, MouseButtonState::Up)
        ));
        assert!(!should_open_hub(
            m,
            &dummy_click(MouseButton::Right, MouseButtonState::Down)
        ));
        assert!(!should_open_hub(m, &dummy_dblclick(MouseButton::Left)));
        assert!(!should_open_hub(
            m,
            &dummy_click(MouseButton::Left, MouseButtonState::Up)
        ));
    }

    #[test]
    fn mode_u8_encoding_roundtrips() {
        assert_eq!(
            u8_to_mode(mode_to_u8(TrayOpenMode::DoubleClick)),
            TrayOpenMode::DoubleClick
        );
        assert_eq!(
            u8_to_mode(mode_to_u8(TrayOpenMode::RightClick)),
            TrayOpenMode::RightClick
        );
    }
}
