#[cfg(not(windows))]
use eframe::egui;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
type Wake = Arc<dyn Fn() + Send + Sync>;
#[cfg(target_os = "linux")]
#[path = "tray_x11.rs"]
mod platform;
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "tray_windows.rs"]
mod platform;
#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Connect,
    Disconnect,
    Quit,
    #[cfg(windows)]
    DisplayChanged {
        width: u16,
        height: u16,
    },
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    pub title: String,
    pub connected: bool,
    pub focused: bool,
    pub disconnect: Option<bool>,
}
impl Presentation {
    pub fn icon_state(&self) -> usize {
        if !self.connected {
            0
        } else if self.focused {
            2
        } else {
            1
        }
    }
    pub fn from_status(status: Option<&yalis_service::DesktopStatus>) -> Self {
        match status {
            Some(s) => Self {
                title: format!(
                    "YALIS · {} · {} · Input: {}",
                    s.role_name(),
                    s.phase,
                    s.focus_label()
                ),
                connected: s.phase == "Connected",
                focused: s.input_focused(),
                disconnect: Some(!matches!(s.phase.as_str(), "Disconnected" | "Stopped")),
            },
            None => Self {
                title: "YALIS · Service unavailable".into(),
                ..Self::default()
            },
        }
    }
}
/// Shared tray raster: keep the chosen Bridge mark and add only a status dot.
pub fn icon(state: usize) -> image::RgbaImage {
    let mut icon = image::load_from_memory(include_bytes!(
        "../../../assets/branding/light/yalis-24.png"
    ))
    .expect("Embedded tray mark")
    .into_rgba8();
    for y in 15..24 {
        for x in 15..24 {
            let distance = (x as i32 - 19).pow(2) + (y as i32 - 19).pow(2);
            if distance <= 16 {
                icon.put_pixel(
                    x,
                    y,
                    image::Rgba(if distance > 9 {
                        [24, 29, 35, 255]
                    } else if state == 2 {
                        [64, 196, 112, 255]
                    } else if state == 1 {
                        [58, 150, 245, 255]
                    } else {
                        [137, 146, 157, 255]
                    }),
                );
            }
        }
    }
    icon
}
pub struct Tray {
    actions: mpsc::Receiver<Action>,
    status: Arc<Mutex<Presentation>>,
    stop: Arc<AtomicBool>,
    available: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}
impl Tray {
    #[cfg(not(windows))]
    pub fn start(context: egui::Context) -> Self {
        Self::start_with_wake(Arc::new(move || context.request_repaint()))
    }
    pub fn start_with_wake(wake: Wake) -> Self {
        let (send, actions) = mpsc::sync_channel(8);
        let status = Arc::new(Mutex::new(Presentation::from_status(None)));
        let stop = Arc::new(AtomicBool::new(false));
        let available = Arc::new(AtomicBool::new(false));
        let (state, ended, ready) = (status.clone(), stop.clone(), available.clone());
        let task = std::thread::spawn(move || {
            if let Err(error) = platform::run(send, wake, state, ended, ready) {
                eprintln!("System tray unavailable: {error}");
            }
        });
        Self {
            actions,
            status,
            stop,
            available,
            task: Some(task),
        }
    }
    pub fn status(&self, value: Presentation) {
        *self.status.lock().unwrap() = value;
    }
    pub fn action(&self) -> Option<Action> {
        self.actions.try_recv().ok()
    }
    pub fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_service::{ConfiguredRole, DesktopStatus, Settings};
    #[cfg(windows)]
    #[test]
    #[ignore = "Requires the interactive Windows tray; no input is sent"]
    fn native_tray_publishes_popup_capability() {
        let tray = Tray::start_with_wake(Arc::new(|| {}));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !crate::popup::broker().available() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(tray.available(), "Native tray did not become ready");
        assert!(
            crate::popup::broker().available(),
            "Tray did not publish selector capability"
        );
    }
    #[test]
    fn green_only_for_the_connected_peer_with_input_focus() {
        for role in [ConfiguredRole::Host, ConfiguredRole::Client] {
            let mut status = DesktopStatus::idle(Settings::initial(role));
            assert_eq!(Presentation::from_status(Some(&status)).icon_state(), 0);
            status.phase = "Connected".into();
            for route in ["Host", "Client", "Switching", "Recovering"] {
                status.route = route.into();
                let focused = (role == ConfiguredRole::Host && route == "Host")
                    || (role == ConfiguredRole::Client && route == "Client");
                let state = Presentation::from_status(Some(&status)).icon_state();
                assert_eq!(state, if focused { 2 } else { 1 });
                assert_eq!(
                    icon(state).get_pixel(19, 19).0,
                    if focused {
                        [64, 196, 112, 255]
                    } else {
                        [58, 150, 245, 255]
                    }
                );
            }
        }
    }
}
