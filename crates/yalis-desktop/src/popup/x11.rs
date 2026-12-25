use super::*;
use gtk::{gdk, prelude::*};
use std::{cell::RefCell, rc::Rc};

pub struct Popup {
    controller: Rc<RefCell<Controller>>,
    window: gtk::Window,
    title: gtk::Label,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    rows: Vec<gtk::ListBoxRow>,
    shown: Option<(u64, InteractionScope)>,
    display: gdk::Display,
}
impl Popup {
    /// Called on the existing GTK tray thread, after gtk::init(). No second
    /// toolkit thread, keyboard grab, focus change or input injection.
    pub fn new() -> io::Result<Self> {
        let display =
            gdk::Display::default().ok_or_else(|| io::Error::other("Popup display unavailable"))?;
        let window = gtk::Window::new(gtk::WindowType::Popup);
        window.set_decorated(false);
        window.set_resizable(false);
        window.set_accept_focus(false);
        window.set_focus_on_map(false);
        window.set_skip_taskbar_hint(true);
        window.set_skip_pager_hint(true);
        window.set_keep_above(true);
        window.set_type_hint(gdk::WindowTypeHint::PopupMenu);
        window.style_context().add_class("yalis-selector");
        let css = gtk::CssProvider::new();
        css.load_from_data(b".yalis-selector { background: #111820; color: #e6ebf0; border: 1px solid #36414e; } .yalis-selector row { padding: 6px 8px; } .yalis-selector row:selected { background: #234563; } .yalis-selector .heading { font-weight: bold; font-size: 15px; } .yalis-selector .hint { color: #a3afbc; font-size: 12px; }")
            .map_err(io::Error::other)?;
        gtk::StyleContext::add_provider_for_screen(
            &display.default_screen(),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 6);
        layout.set_margin_top(10);
        layout.set_margin_bottom(10);
        layout.set_margin_start(10);
        layout.set_margin_end(10);
        let title = gtk::Label::new(None);
        title.set_xalign(0.0);
        title.style_context().add_class("heading");
        layout.pack_start(&title, false, false, 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(false);
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.add(&list);
        layout.pack_start(&scroll, true, true, 0);
        let hint = gtk::Label::new(Some("Enter or click · 1-9 / F1-F9 · Esc cancels"));
        hint.set_xalign(0.0);
        hint.style_context().add_class("hint");
        layout.pack_start(&hint, false, false, 0);
        window.add(&layout);
        Ok(Self {
            controller: Rc::new(RefCell::new(Controller::new(broker().clone()))),
            window,
            title,
            list,
            scroll,
            rows: Vec::new(),
            shown: None,
            display,
        })
    }
    fn pointer(&self) -> Option<(i32, i32)> {
        self.display
            .default_seat()
            .and_then(|s| s.pointer())
            .map(|p| {
                let (_, x, y) = p.position();
                (x, y)
            })
    }
    fn hit(&self) -> Option<usize> {
        self.shown?;
        let (x, y) = self.pointer()?;
        let (wx, wy) = self.window.position();
        self.rows.iter().enumerate().find_map(|(i, row)| {
            let (rx, ry) = row.translate_coordinates(&self.window, 0, 0)?;
            let a = row.allocation();
            (x >= wx + rx && x < wx + rx + a.width() && y >= wy + ry && y < wy + ry + a.height())
                .then_some(i)
        })
    }
    pub fn pump(&mut self) -> io::Result<()> {
        let pointer = self.hit();
        self.controller.borrow_mut().pump(pointer);
        let Some(view) = self.controller.borrow().view() else {
            self.window.hide();
            self.shown = None;
            return Ok(());
        };
        if self.shown != Some((view.id, view.scope)) {
            for row in self.rows.drain(..) {
                self.list.remove(&row);
            }
            self.title.set_text(if view.kind == MenuKind::Devices {
                "Switch device"
            } else {
                "Paste clipboard from"
            });
            for (index, entry) in view.entries.iter().enumerate() {
                let row = gtk::ListBoxRow::new();
                row.set_sensitive(entry.ready);
                row.set_can_focus(false);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let number = gtk::Label::new(Some(&if index < 9 {
                    (index + 1).to_string()
                } else {
                    String::new()
                }));
                number.set_width_chars(2);
                number.set_xalign(0.5);
                line.pack_start(&number, false, false, 0);
                let label = gtk::Label::new(Some(&entry.label));
                label.set_xalign(0.0);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                line.pack_start(&label, true, true, 0);
                let status = if view.focused.as_ref() == Some(&entry.target) {
                    "Current"
                } else if !entry.ready {
                    "Unavailable"
                } else {
                    ""
                };
                let status = gtk::Label::new(Some(status));
                status.style_context().add_class("hint");
                line.pack_end(&status, false, false, 0);
                row.add(&line);
                row.add_events(gdk::EventMask::ENTER_NOTIFY_MASK);
                let c = self.controller.clone();
                row.connect_enter_notify_event(move |_, _| {
                    c.borrow_mut().hover(index);
                    gtk::glib::Propagation::Proceed
                });
                self.list.add(&row);
                self.rows.push(row);
            }
            let (x, y) = self.pointer().unwrap_or((0, 0));
            let area = self
                .display
                .monitor_at_point(x, y)
                .or_else(|| self.display.monitor(0))
                .map(|m| m.workarea())
                .unwrap_or_else(|| gdk::Rectangle::new(0, 0, 1024, 768));
            let width = 360.min(area.width());
            let height = (view.entries.len() as i32 * 34 + 72)
                .min(area.height() * 4 / 5)
                .max(120);
            self.window.set_size_request(width, height);
            self.window.resize(width, height);
            let (left, top) = if view.kind == MenuKind::Devices {
                (
                    area.x() + (area.width() - width) / 2,
                    area.y() + (area.height() - height) / 2,
                )
            } else {
                (x, y + 10)
            };
            self.window.move_(
                left.clamp(area.x(), (area.x() + area.width() - width).max(area.x())),
                top.clamp(area.y(), (area.y() + area.height() - height).max(area.y())),
            );
            self.window.show_all();
            self.display.sync();
            self.shown = Some((view.id, view.scope));
            self.controller.borrow_mut().ready();
        }
        self.list
            .select_row(view.selected.and_then(|i| self.rows.get(i)));
        if let Some(row) = view.selected.and_then(|i| self.rows.get(i)) {
            let a = row.allocation();
            let adjustment = self.scroll.vadjustment();
            let value = adjustment.value();
            if f64::from(a.y()) < value {
                adjustment.set_value(f64::from(a.y()));
            } else if f64::from(a.y() + a.height()) > value + adjustment.page_size() {
                adjustment.set_value(f64::from(a.y() + a.height()) - adjustment.page_size());
            }
        }
        Ok(())
    }
}
impl Drop for Popup {
    fn drop(&mut self) {
        self.window.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Runs in an isolated Xvfb display; never against the operator desktop"]
    fn native_popup_maps_without_focus_and_closes_on_matching_command() {
        assert_eq!(std::env::var("YALIS_POPUP_PROOF").as_deref(), Ok("1"));
        gtk::init().unwrap();
        use x11rb::{connection::Connection, protocol::xproto::ConnectionExt};
        let (x, screen) = x11rb::connect(None).unwrap();
        x.set_input_focus(
            x11rb::protocol::xproto::InputFocus::POINTER_ROOT,
            x.setup().roots[screen].root,
            x11rb::CURRENT_TIME,
        )
        .unwrap()
        .check()
        .unwrap();
        let focus = x.get_input_focus().unwrap().reply().unwrap().focus;
        let mut p = Popup::new().unwrap();
        let scope = InteractionScope {
            run: [1; 16],
            revision: 1,
            selection: 0,
        };
        let roster = DeviceRoster {
            scope,
            receiver: DeviceTarget::Host,
            focused: Some(DeviceTarget::Host),
            entries: ["Windows", "Linux", "Android"]
                .iter()
                .enumerate()
                .map(|(i, name)| DeviceEntry {
                    target: if i == 0 {
                        DeviceTarget::Host
                    } else {
                        DeviceTarget::Peer(format!("{i:032x}"))
                    },
                    label: (*name).into(),
                    ready: i != 2,
                    capabilities: UiCapabilities::default(),
                })
                .collect(),
        };
        broker()
            .menu(
                1,
                scope,
                MenuAction::Open {
                    kind: MenuKind::Devices,
                    roster,
                    selected: Some(DeviceTarget::Peer(format!("{:032x}", 1))),
                },
            )
            .unwrap();
        for _ in 0..8 {
            p.pump().unwrap();
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
        }
        assert!(p.window.is_visible());
        assert!(!p.window.accepts_focus());
        assert_eq!(x.get_input_focus().unwrap().reply().unwrap().focus, focus);
        assert!(matches!(
            broker().reply(),
            Some(InteractionControl::MenuReady { id: 1, .. })
        ));
        if let Ok(path) = std::env::var("YALIS_POPUP_IMAGE") {
            let window = p.window.window().unwrap();
            window
                .pixbuf(0, 0, window.width(), window.height())
                .unwrap()
                .savev(path, "png", &[])
                .unwrap();
        }
        broker().menu(1, scope, MenuAction::Close).unwrap();
        p.pump().unwrap();
        assert!(!p.window.is_visible());
    }
}
