//! Linux StatusNotifierItem. Menu activation stays on the daemon's action queue.
use super::{TrayAction, TrayOpenMode, tooltip_for_mode};
use crate::icon::Role;
use ksni::{Icon, MenuItem, Status, ToolTip, Tray, blocking::TrayMethods, menu::StandardItem};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

struct Item {
    icon: Icon,
    app_png: Vec<u8>,
    send_png: Vec<u8>,
    visible: bool,
    mode: TrayOpenMode,
    last_click: Option<Instant>,
    tx: mpsc::Sender<TrayAction>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Item {
    fn new(
        mode: TrayOpenMode,
        tx: mpsc::Sender<TrayAction>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let egui::IconData {
            mut rgba,
            width,
            height,
        } = Role::Tray.native();
        // StatusNotifierItem pixmaps are unpremultiplied ARGB in network byte order.
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        Self {
            icon: Icon {
                width: width as i32,
                height: height as i32,
                data: rgba,
            },
            app_png: Role::App.menu_png().unwrap_or_default(),
            send_png: Role::Transfer.menu_png().unwrap_or_default(),
            visible: true,
            mode,
            last_click: None,
            tx,
            wake,
        }
    }

    fn dispatch(&self, action: TrayAction) {
        if self.tx.send(action).is_ok() {
            (self.wake)();
        }
    }

    fn click(&mut self, now: Instant) {
        // SNI has Activate, but no separate double-click message.
        if self.mode != TrayOpenMode::DoubleClick {
            return;
        }
        if self
            .last_click
            .take()
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(500))
        {
            self.dispatch(TrayAction::ShowHub);
        } else {
            self.last_click = Some(now);
        }
    }
}

impl Tray for Item {
    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }

    fn title(&self) -> String {
        "小米互联轻量版".into()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.title(),
            description: tooltip_for_mode(self.mode).into(),
            icon_pixmap: self.icon_pixmap(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![self.icon.clone()]
    }

    fn status(&self) -> Status {
        if self.visible {
            Status::Active
        } else {
            Status::Passive
        }
    }

    fn activate(&mut self, _: i32, _: i32, _: Option<String>) {
        self.click(Instant::now());
    }

    fn menu_open(&mut self) {
        if self.mode == TrayOpenMode::RightClick {
            self.dispatch(TrayAction::ShowHub);
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "打开主界面".into(),
                icon_data: self.app_png.clone(),
                activate: Box::new(|tray: &mut Self, _| tray.dispatch(TrayAction::ShowHub)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "发送文件...".into(),
                icon_data: self.send_png.clone(),
                activate: Box::new(|tray: &mut Self, _| tray.dispatch(TrayAction::ShowSend)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "退出小米互联轻量版".into(),
                activate: Box::new(|tray: &mut Self, _| tray.dispatch(TrayAction::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct AppTray {
    handle: ksni::blocking::Handle<Item>,
    rx: mpsc::Receiver<TrayAction>,
}

impl AppTray {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>, mode: TrayOpenMode) -> anyhow::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let sandboxed =
            std::path::Path::new("/.flatpak-info").exists() || std::env::var_os("SNAP").is_some();
        let handle = Item::new(mode, tx, wake)
            .disable_dbus_name(sandboxed)
            .assume_sni_available(true)
            .spawn()?;
        Ok(Self { handle, rx })
    }

    pub fn set_mode(&mut self, mode: TrayOpenMode) {
        self.handle.update(|item| {
            item.mode = mode;
            item.last_click = None;
        });
    }

    pub fn set_visible(&self, visible: bool) {
        self.handle.update(|item| {
            item.visible = visible;
            item.last_click = None;
        });
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        self.rx.try_recv().ok()
    }
}

impl Drop for AppTray {
    fn drop(&mut self) {
        self.handle.shutdown().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Item, mpsc::Receiver<TrayAction>) {
        let (tx, rx) = mpsc::channel();
        (
            Item {
                icon: Icon {
                    width: 1,
                    height: 1,
                    data: vec![255, 0, 0, 0],
                },
                app_png: Vec::new(),
                send_png: Vec::new(),
                visible: true,
                mode: TrayOpenMode::DoubleClick,
                last_click: None,
                tx,
                wake: Arc::new(|| {}),
            },
            rx,
        )
    }

    #[test]
    fn activation_is_paired_only_in_double_click_mode() {
        let (mut item, rx) = fixture();
        let now = Instant::now();
        item.click(now);
        item.click(now + Duration::from_secs(1));
        assert!(rx.try_recv().is_err());
        item.click(now + Duration::from_millis(1250));
        assert!(matches!(rx.try_recv(), Ok(TrayAction::ShowHub)));
        item.menu_open();
        assert!(rx.try_recv().is_err());
        item.mode = TrayOpenMode::RightClick;
        item.click(now);
        item.click(now);
        assert!(rx.try_recv().is_err());
        item.menu_open();
        assert!(matches!(rx.try_recv(), Ok(TrayAction::ShowHub)));
    }

    #[test]
    fn menu_dispatches_all_actions_and_visibility_is_reversible() {
        let (mut item, rx) = fixture();
        for visible in [false, true] {
            item.visible = visible;
            assert_eq!(item.status() == Status::Active, visible);
        }
        for row in item.menu() {
            let MenuItem::Standard(button) = row else {
                panic!("unexpected tray item")
            };
            (button.activate)(&mut item, None);
        }
        assert!(matches!(rx.try_recv(), Ok(TrayAction::ShowHub)));
        assert!(matches!(rx.try_recv(), Ok(TrayAction::ShowSend)));
        assert!(matches!(rx.try_recv(), Ok(TrayAction::Quit)));
        assert!(rx.try_recv().is_err());
    }
}
