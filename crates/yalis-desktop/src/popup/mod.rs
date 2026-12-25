//! Native selector surface, isolated from configuration rendering and input.
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use yalis_service::interactions::*;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(windows)]
pub use windows::Popup;
#[cfg(target_os = "linux")]
pub use x11::Popup;

const QUEUE: usize = 16;
enum Request {
    Menu {
        id: u64,
        scope: InteractionScope,
        action: MenuAction,
    },
    Reset,
}
#[derive(Default)]
pub struct Broker {
    available: AtomicBool,
    requests: Mutex<VecDeque<Request>>,
    replies: Mutex<VecDeque<InteractionControl>>,
}
pub fn broker() -> &'static Arc<Broker> {
    static BROKER: OnceLock<Arc<Broker>> = OnceLock::new();
    BROKER.get_or_init(|| Arc::new(Broker::default()))
}
impl Broker {
    pub fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }
    pub fn menu(&self, id: u64, scope: InteractionScope, action: MenuAction) -> io::Result<()> {
        InteractionControl::Menu {
            id,
            scope,
            action: action.clone(),
        }
        .validate()?;
        let mut q = self.requests.lock().unwrap();
        if q.len() >= QUEUE {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        q.push_back(Request::Menu { id, scope, action });
        Ok(())
    }
    pub fn reset(&self) {
        self.replies.lock().unwrap().clear();
        let mut q = self.requests.lock().unwrap();
        q.clear();
        q.push_back(Request::Reset);
    }
    pub fn reply(&self) -> Option<InteractionControl> {
        self.replies.lock().unwrap().pop_front()
    }
    fn respond(&self, p: InteractionControl) {
        let mut q = self.replies.lock().unwrap();
        if q.len() < QUEUE {
            q.push_back(p);
        } else {
            self.available.store(false, Ordering::Release);
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct View {
    pub id: u64,
    pub scope: InteractionScope,
    pub kind: MenuKind,
    pub entries: Vec<DeviceEntry>,
    pub focused: Option<DeviceTarget>,
    pub selected: Option<usize>,
}
struct Menu {
    view: View,
    opened: Instant,
    ready: bool,
}
pub struct Controller {
    broker: Arc<Broker>,
    active: Option<Menu>,
    last: Option<([u8; 16], u64)>,
}
impl Controller {
    fn new(broker: Arc<Broker>) -> Self {
        broker.available.store(true, Ordering::Release);
        Self {
            broker,
            active: None,
            last: None,
        }
    }
    fn view(&self) -> Option<View> {
        self.active.as_ref().map(|m| m.view.clone())
    }
    #[cfg(windows)]
    fn available(&self, value: bool) {
        self.broker.available.store(value, Ordering::Release);
    }
    fn cancel(&mut self) {
        if let Some(m) = self.active.take() {
            self.broker.respond(InteractionControl::MenuCancelled {
                id: m.view.id,
                scope: m.view.scope,
            });
        }
    }
    fn hover(&mut self, index: usize) {
        if let Some(m) = &mut self.active
            && m.view.entries.get(index).is_some_and(|e| e.ready)
        {
            m.view.selected = Some(index);
        }
    }
    fn ready(&mut self) {
        if let Some(m) = &mut self.active
            && !m.ready
        {
            m.ready = true;
            self.broker.respond(InteractionControl::MenuReady {
                id: m.view.id,
                scope: m.view.scope,
            });
        }
    }
    fn pump(&mut self, pointer: Option<usize>) {
        // No toolkit call occurs while a mailbox lock is held.
        let requests = self
            .broker
            .requests
            .lock()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>();
        for request in requests {
            match request {
                Request::Reset => {
                    self.active = None;
                    self.last = None;
                }
                Request::Menu { id, scope, action } => match action {
                    MenuAction::Open {
                        kind,
                        roster,
                        selected,
                    } => {
                        if self
                            .last
                            .is_some_and(|(run, last)| run == scope.run && id <= last)
                        {
                            continue;
                        }
                        self.cancel();
                        self.last = Some((scope.run, id));
                        let selected = selected
                            .and_then(|t| {
                                roster.entries.iter().position(|e| e.ready && e.target == t)
                            })
                            .or_else(|| roster.entries.iter().position(|e| e.ready));
                        self.active = Some(Menu {
                            view: View {
                                id,
                                scope,
                                kind,
                                entries: roster.entries,
                                focused: roster.focused,
                                selected,
                            },
                            opened: Instant::now(),
                            ready: false,
                        });
                    }
                    MenuAction::Close => {
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|m| m.view.id == id && m.view.scope == scope)
                        {
                            self.active = None;
                        }
                        if self
                            .last
                            .is_none_or(|(run, last)| run != scope.run || id > last)
                        {
                            self.last = Some((scope.run, id));
                        }
                    }
                    action => {
                        let Some(m) = &mut self.active else {
                            continue;
                        };
                        if m.view.id != id || m.view.scope != scope {
                            continue;
                        }
                        match action {
                            MenuAction::Step { reverse } => {
                                let len = m.view.entries.len();
                                let from =
                                    m.view.selected.unwrap_or(if reverse { 0 } else { len - 1 });
                                m.view.selected = (1..=len)
                                    .map(|n| {
                                        if reverse {
                                            (from + len - n) % len
                                        } else {
                                            (from + n) % len
                                        }
                                    })
                                    .find(|i| m.view.entries[*i].ready);
                            }
                            MenuAction::Confirm | MenuAction::PointerConfirm => {
                                let index = if matches!(action, MenuAction::PointerConfirm) {
                                    pointer
                                } else {
                                    m.view.selected
                                };
                                if let Some(entry) = index
                                    .and_then(|i| m.view.entries.get(i))
                                    .filter(|e| e.ready)
                                {
                                    self.broker.respond(InteractionControl::MenuSelected {
                                        id,
                                        scope,
                                        target: entry.target.clone(),
                                    });
                                    self.active = None;
                                } else {
                                    self.cancel();
                                }
                            }
                            _ => (),
                        }
                    }
                },
            }
        }
        if self
            .active
            .as_ref()
            .is_some_and(|m| m.opened.elapsed() > Duration::from_secs(30))
        {
            self.cancel();
        }
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.broker.available.store(false, Ordering::Release);
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn roster() -> DeviceRoster {
        DeviceRoster {
            scope: InteractionScope {
                run: [1; 16],
                revision: 1,
                selection: 0,
            },
            receiver: DeviceTarget::Host,
            focused: Some(DeviceTarget::Host),
            entries: (0..3)
                .map(|n| DeviceEntry {
                    target: if n == 0 {
                        DeviceTarget::Host
                    } else {
                        DeviceTarget::Peer(format!("{n:032x}"))
                    },
                    label: format!("Device {n}"),
                    ready: n != 1,
                    capabilities: UiCapabilities::default(),
                })
                .collect(),
        }
    }
    #[test]
    fn popup_preserves_indices_skips_unavailable_and_late_close_cannot_close_a_new_menu() {
        let b = Arc::new(Broker::default());
        let mut c = Controller::new(b.clone());
        let r = roster();
        b.menu(
            1,
            r.scope,
            MenuAction::Open {
                kind: MenuKind::Devices,
                roster: r.clone(),
                selected: None,
            },
        )
        .unwrap();
        c.pump(None);
        c.ready();
        assert!(matches!(
            b.reply(),
            Some(InteractionControl::MenuReady { id: 1, .. })
        ));
        b.menu(1, r.scope, MenuAction::Step { reverse: false })
            .unwrap();
        c.pump(None);
        assert_eq!(c.view().unwrap().selected, Some(2));
        b.menu(
            2,
            r.scope,
            MenuAction::Open {
                kind: MenuKind::Devices,
                roster: r.clone(),
                selected: None,
            },
        )
        .unwrap();
        c.pump(None);
        b.reply();
        b.menu(1, r.scope, MenuAction::Close).unwrap();
        c.pump(None);
        assert_eq!(c.view().unwrap().id, 2);
        b.menu(2, r.scope, MenuAction::Confirm).unwrap();
        c.pump(None);
        assert!(c.view().is_none());
        assert!(matches!(
            b.reply(),
            Some(InteractionControl::MenuSelected {
                id: 2,
                target: DeviceTarget::Host,
                ..
            })
        ));
    }
    #[test]
    fn pointer_confirm_outside_the_card_cancels_instead_of_pasting_from_old_highlight() {
        let b = Arc::new(Broker::default());
        let mut c = Controller::new(b.clone());
        let r = roster();
        b.menu(
            1,
            r.scope,
            MenuAction::Open {
                kind: MenuKind::ClipboardSources,
                roster: r.clone(),
                selected: None,
            },
        )
        .unwrap();
        c.pump(None);
        b.menu(1, r.scope, MenuAction::PointerConfirm).unwrap();
        c.pump(None);
        assert!(matches!(
            b.reply(),
            Some(InteractionControl::MenuCancelled { id: 1, .. })
        ));
        assert!(c.view().is_none());
    }
    #[test]
    fn reset_drops_old_replies_and_close_before_open_is_a_tombstone() {
        let b = Arc::new(Broker::default());
        let mut c = Controller::new(b.clone());
        let r = roster();
        b.menu(3, r.scope, MenuAction::Close).unwrap();
        c.pump(None);
        b.menu(
            3,
            r.scope,
            MenuAction::Open {
                kind: MenuKind::Devices,
                roster: r.clone(),
                selected: None,
            },
        )
        .unwrap();
        c.pump(None);
        assert!(c.view().is_none());
        b.reset();
        c.pump(None);
        b.menu(
            1,
            r.scope,
            MenuAction::Open {
                kind: MenuKind::Devices,
                roster: r,
                selected: None,
            },
        )
        .unwrap();
        c.pump(None);
        assert!(c.view().is_some());
    }
}
