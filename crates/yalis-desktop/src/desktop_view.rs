//! Desktop workspace. Browsing a device never requests an input handoff.
use crate::{
    App,
    devices::{self, Key, Row},
    pairing::{self, Details, opposite, role_name},
    preferences, service_control, tray,
};
use eframe::egui::{self, Align, Align2, Color32, FontId, RichText};
use std::{net::SocketAddr, path::PathBuf};
use yalis_service::*;

const GREEN: Color32 = Color32::from_rgb(146, 227, 168);
const BLUE: Color32 = Color32::from_rgb(150, 201, 255);
const MUTED: Color32 = Color32::from_rgb(172, 183, 191);
const WARN: Color32 = Color32::from_rgb(240, 181, 126);
const PANEL: Color32 = Color32::from_rgb(29, 38, 45);
pub(crate) fn validate_switch(status: &DesktopStatus, change: &ShortcutChange) -> Result<()> {
    change.validate()?;
    let keys: Vec<_> = change
        .after
        .iter()
        .map(|&[page, usage]| SwitchKey { page, usage })
        .collect();
    let prefs = preferences::Preferences::load(&preferences::path())?;
    crate::edge_control::Settings::load()?.validate_bindings(
        Some(status),
        &keys,
        &prefs.paste_shortcut,
    )?;
    let binding = crate::edge_control::canonical(&keys);
    if binding.is_some()
        && (binding == crate::edge_control::binding(&prefs.paste_shortcut)?
            || status
                .multi
                .as_ref()
                .and_then(|m| m.roster.as_ref())
                .is_some_and(|r| {
                    r.entries
                        .iter()
                        .any(|e| e.capabilities.paste_shortcut == binding)
                }))
    {
        return Err("Switch and clipboard shortcuts must differ".into());
    }
    if status.settings.role == ConfiguredRole::Host {
        status.configuration().remap_switch(change)?;
    }
    Ok(())
}
fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1., Color32::from_rgb(55, 68, 77)))
        .inner_margin(11)
        .corner_radius(7)
}
fn show_keyboard_focus(ui: &egui::Ui, response: &egui::Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.shrink(1.),
            4,
            egui::Stroke::new(2., BLUE),
            egui::StrokeKind::Inside,
        );
    }
}
fn choose_role(ui: &mut egui::Ui) -> Option<ConfiguredRole> {
    let mut chosen = None;
    ui.heading("Choose this computer’s role");
    for (role, description) in [
        (
            ConfiguredRole::Host,
            "Share this computer’s keyboard and mouse.",
        ),
        (ConfiguredRole::Client, "Control this computer from a host."),
    ] {
        let bounds = card()
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(role_name(role)).strong().size(17.));
                ui.label(description);
            })
            .response
            .rect;
        let tile = ui.interact(
            bounds,
            ui.scope_id().with(("setup-role", role_name(role))),
            egui::Sense::click(),
        );
        show_keyboard_focus(ui, &tile);
        tile.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, tile.enabled(), role_name(role))
        });
        if tile.clicked() {
            chosen = Some(role);
        }
        tile.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    chosen
}
fn aside(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::right_to_left(Align::Center), f);
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Devices,
    Computer,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Pair,
    Order,
    Role,
}
pub struct Workspace {
    tab: Tab,
    switch_draft: Option<String>,
    switch_pending: Option<(ShortcutChange, std::time::Instant)>,
    selected: Option<Key>,
    dialog: Option<Dialog>,
    pub(super) confirm_quit: bool,
    form: Details,
    known_peers: Vec<Details>,
    order_draft: Option<devices::Editor>,
    message: Option<String>,
    name: String,
    setup_role: Option<ConfiguredRole>,
    pub connect_after_save: Option<yalis_service::multi_peer::PeerId>,
    pub change_after_disconnect: bool,
    address_checked: Option<std::time::Instant>,
    address: Option<(Option<SocketAddr>, ConfiguredRole, Option<SocketAddr>)>,
}
impl Workspace {
    pub fn action_error(&mut self, error: &str) {
        self.switch_pending = None;
        self.message = Some(error.into());
    }

    pub fn new() -> Self {
        Self {
            tab: Tab::Devices,
            switch_draft: None,
            switch_pending: None,
            selected: None,
            dialog: None,
            confirm_quit: false,
            form: Details::default(),
            known_peers: Vec::new(),
            order_draft: None,
            message: None,
            name: pairing::computer_name(),
            setup_role: None,
            connect_after_save: None,
            change_after_disconnect: false,
            address_checked: None,
            address: None,
        }
    }
}
fn route_icon(ui: &egui::Ui, origin: egui::Pos2, mic: bool, color: Color32) {
    let pen = egui::Stroke::new(1.25, color);
    let p = |x, y| origin + egui::vec2(x, y);
    let line = |a, b| {
        ui.painter().line_segment([a, b], pen);
    };
    if mic {
        ui.painter().rect_stroke(
            egui::Rect::from_min_max(p(4., -6.), p(9., 2.)),
            3,
            pen,
            egui::StrokeKind::Inside,
        );
        ui.painter().add(egui::Shape::line(
            vec![
                p(1., -1.),
                p(2., 3.),
                p(5., 5.),
                p(8., 5.),
                p(11., 3.),
                p(12., -1.),
            ],
            pen,
        ));
        line(p(6.5, 5.), p(6.5, 7.));
        line(p(4., 7.), p(9., 7.));
    } else {
        ui.painter().add(egui::Shape::closed_line(
            vec![
                p(0., -2.),
                p(3., -2.),
                p(7., -5.),
                p(7., 5.),
                p(3., 2.),
                p(0., 2.),
            ],
            pen,
        ));
        ui.painter().add(egui::Shape::line(
            vec![p(9., -3.), p(11., 0.), p(9., 3.)],
            pen,
        ));
    }
}
fn monitor(painter: &egui::Painter, center: egui::Pos2, color: Color32, scale: f32) {
    let rect = egui::Rect::from_center_size(
        center - egui::vec2(0., 2. * scale),
        egui::vec2(24., 16.) * scale,
    );
    let stroke = egui::Stroke::new(1.4 * scale, color);
    painter.rect_stroke(rect, 2, stroke, egui::StrokeKind::Inside);
    let foot = center + egui::vec2(0., 10. * scale);
    painter.line_segment([rect.center_bottom(), foot], stroke);
    painter.line_segment(
        [
            foot - egui::vec2(6. * scale, 0.),
            foot + egui::vec2(6. * scale, 0.),
        ],
        stroke,
    );
}
pub(super) fn device_row(
    ui: &mut egui::Ui,
    index: usize,
    row: &Row,
    selected: bool,
    routes: [u8; 2],
    platform: Option<&str>,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.), egui::Sense::click());
    let state = if row.focused {
        "Input here"
    } else if row.ready {
        "Online"
    } else if row.local {
        "Local input"
    } else {
        "Offline"
    };
    let color = if row.focused {
        GREEN
    } else if row.ready {
        BLUE
    } else {
        MUTED
    };
    let note = if row.local {
        "This computer"
    } else {
        platform.unwrap_or(if row.host { "Host" } else { "Client" })
    };
    let paint = ui.painter_at(rect);
    paint.rect_filled(
        rect,
        4,
        if selected {
            Color32::from_rgb(39, 56, 66)
        } else if response.hovered() {
            Color32::from_rgb(38, 47, 55)
        } else {
            PANEL
        },
    );
    if selected {
        paint.line_segment(
            [
                rect.left_top() + egui::vec2(1., 2.),
                rect.left_bottom() + egui::vec2(1., -2.),
            ],
            egui::Stroke::new(2., BLUE),
        );
    }
    let center = egui::pos2(rect.left() + 36., rect.center().y);
    monitor(&paint, center, MUTED, 0.78);
    let x = rect.left() + 54.;
    let right = rect.right() - 10.;
    let top = rect.top() + 15.;
    let bottom = rect.bottom() - 14.;
    paint.text(
        egui::pos2(rect.left() + 10., rect.center().y),
        Align2::LEFT_CENTER,
        index + 1,
        FontId::proportional(12.),
        MUTED,
    );
    let meta = paint.text(
        egui::pos2(right, top),
        Align2::RIGHT_CENTER,
        note,
        FontId::proportional(12.),
        MUTED,
    );
    paint
        .with_clip_rect(egui::Rect::from_min_max(
            rect.min,
            egui::pos2(meta.left() - 6., rect.bottom()),
        ))
        .text(
            egui::pos2(x, top),
            Align2::LEFT_CENTER,
            &row.name,
            FontId::proportional(15.),
            Color32::WHITE,
        );
    paint.circle_filled(egui::pos2(x + 3., bottom), 3.3, color);
    paint.text(
        egui::pos2(x + 12., bottom),
        Align2::LEFT_CENTER,
        state,
        FontId::proportional(12.),
        color,
    );
    let mut description = format!("{}. {} · {note} · {state}", index + 1, row.name);
    for (n, (label, offset)) in [("Sound", 95.), ("Mic", 39.)].into_iter().enumerate() {
        if routes[n] == 0 {
            continue;
        }
        let c = if routes[n] == 2 { GREEN } else { MUTED };
        let p = egui::pos2(right - offset, bottom);
        route_icon(ui, p, n == 1, c);
        paint.text(
            p + egui::vec2(16., 0.),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.),
            c,
        );
        description.push_str(&format!(
            " · {label} {}",
            if routes[n] == 2 {
                "active"
            } else {
                "enabled, idle"
            }
        ));
    }
    show_keyboard_focus(ui, &response);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &description)
    });
    response.on_hover_text(description)
}
impl App {
    pub(super) fn desktop(&mut self, ui: &mut egui::Ui) {
        let present = tray::Presentation::from_status(self.status.as_ref());
        let busy = self.action_pending || self.queued_action.is_some();
        let editable = self.status.is_some() && !busy && present.disconnect == Some(false);
        let roster_editable =
            editable || !busy && self.status.as_ref().is_some_and(|s| s.multi.is_some());
        if self.layout.change_after_disconnect && editable {
            self.layout.change_after_disconnect = false;
            if let Err(e) = self.change_role() {
                self.layout.message = Some(e.to_string());
            }
        }
        let first = self.status.is_some() && self.devices.is_none() && self.settings.peer.is_none();
        let role = self.settings.role;
        let phase = self
            .status
            .as_ref()
            .map(|s| s.phase.as_str())
            .unwrap_or(match self.service_state {
                service_control::State::Stopped => "Service stopped",
                service_control::State::Starting => "Starting service",
                service_control::State::Missing => "Service not installed",
                _ => "Service unavailable",
            })
            .to_owned();
        let mut opened_quit = false;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(23, 30, 36))
                    .inner_margin(16),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(&self.logo).max_size(egui::vec2(24., 24.)));
                    ui.label(RichText::new("YALIS").size(21.).strong());
                    ui.separator();
                    ui.label(if first {
                        "Setup".to_owned()
                    } else {
                        format!(
                            "{} {}",
                            if cfg!(windows) {
                                "Windows"
                            } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                                "Linux Wayland"
                            } else {
                                "Linux X11"
                            },
                            role_name(role)
                        )
                    });
                    aside(ui, |ui| {
                        if ui.add_enabled(!busy && !self.quit_requested,egui::Button::new("Quit")).on_hover_text("Disconnect and exit YALIS on this computer").clicked(){
                            self.layout.confirm_quit = true;
                            opened_quit = true;
                        }
                        ui.colored_label(if present.connected { BLUE } else { MUTED }, &phase);
                    });
                });
                if !first {
                    ui.horizontal(|ui| {
                        for (tab,title) in [(Tab::Devices,"Devices"),(Tab::Computer,"Settings")] {
                            let active=self.layout.tab==tab;
                            let response=ui.add(egui::Button::new(RichText::new(title).color(if active{Color32::WHITE}else{MUTED})).frame(false));
                            show_keyboard_focus(ui, &response);
                            if active {ui.painter().line_segment([response.rect.left_bottom(),response.rect.right_bottom()],egui::Stroke::new(2.,BLUE));}
                            if response.clicked(){self.layout.tab=tab;}
                        }
                    });
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt(("page", self.layout.tab == Tab::Devices))

                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.updates.reminder(ui);
                        if first {
                            self.onboarding(ui, editable);
                        } else {
                            let rows = self.rows();
                            let focus = rows.iter().find(|r| r.focused);
                            let title = if present.connected {
                                focus
                                    .map(|r| r.name.clone())
                                    .unwrap_or_else(|| self.status.as_ref().unwrap().focus_label())
                            } else {
                                phase.clone()
                            };
                            card()
                                .fill(if present.connected {
                                    Color32::from_rgb(31, 46, 40)
                                } else {
                                    PANEL
                                })
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (icon,_)=ui.allocate_exact_size(egui::vec2(36.,38.),egui::Sense::hover());
                                        monitor(ui.painter(),icon.center(),if present.connected{GREEN}else{MUTED},1.2);
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(if present.connected {
                                                    "KEYBOARD & MOUSE ON"
                                                } else {
                                                    "CONNECTION"
                                                })
                                                .size(11.)
                                                .color(if present.connected {
                                                    GREEN
                                                } else {
                                                    MUTED
                                                }),
                                            );
                                            ui.label(RichText::new(title).size(20.).strong());
                                            if let Some(row)=focus{ui.small(if row.local{"This computer"}else if row.host{"Remote host"}else{"Remote client"});}
                                            if cfg!(target_os="linux")&&role==ConfiguredRole::Host{ui.small("Select your keyboard and mouse in the host-inputs file.");}
                                        });
                                        aside(ui, |ui| {
                                            if let Some(stop) = present.disconnect {
                                                if ui
                                                    .add_enabled(
                                                        !busy && (stop || !self.dirty),
                                                        egui::Button::new(if stop {
                                                            "Disconnect"
                                                        } else {
                                                            "Connect"
                                                        }),
                                                    )
                                                    .clicked()
                                                {
                                                    if !stop
                                                        && self
                                                            .devices
                                                            .as_ref()
                                                            .is_some_and(|d| d.len() == 0)
                                                    {
                                                        self.open_dialog(Dialog::Pair)
                                                    } else {
                                                        self.request(if stop {
                                                            DesktopRequest::Disconnect {}
                                                        } else {
                                                            DesktopRequest::Connect {}
                                                        });
                                                    }
                                                }
                                            } else if (self.service_state
                                                == service_control::State::Stopped
                                                || self.service_starting())
                                                && ui
                                                    .add_enabled(
                                                        !busy && !self.service_starting(),
                                                        egui::Button::new("Start service"),
                                                    )
                                                    .clicked()
                                            {
                                                self.request(
                                                    service_control::Request::StartService,
                                                );
                                            }
                                        });
                                    });
                                });
                            ui.add_space(6.);
                            match self.layout.tab {
                                Tab::Devices => {
                                     self.devices_page(ui, &rows, roster_editable, busy);
                                     self.connection_quality(ui, &rows);
                                 },
                                Tab::Computer => self.computer_page(ui, editable, busy),
                            }
                        }
                        if self.status.is_none() && self.service_state == service_control::State::Missing {
                            ui.label("Run YALIS setup again to install the input service.");
                        }
                        if let Some(e) = self
                            .service_start_error
                            .as_ref()
                            .or(self.layout.message.as_ref())
                            .or(self.error.as_ref())
                            .or_else(|| self.status.as_ref().and_then(|s| s.error.as_ref()))
                        {
                            ui.colored_label(WARN, e);
                        }

                        if self.dirty && !first {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(roster_editable, egui::Button::new("Save settings"))
                                    .clicked()
                                {
                                    self.save();
                                }
                                ui.small("Unsaved connection settings");
                            });
                        }
                    });
            });
        if self.layout.confirm_quit {
            let sharing = present.disconnect == Some(true);
            let modal = egui::Modal::new(egui::Id::unique("confirm_quit")).show(ui.ctx(), |ui| {
                ui.heading("Quit YALIS?");
                ui.label(if sharing {
                    "Sharing will disconnect and YALIS will close on this computer."
                } else {
                    "YALIS will close on this computer."
                });
                ui.horizontal(|ui| {
                    let cancel = ui.button("Cancel");
                    if opened_quit {
                        cancel.request_focus();
                    }
                    if cancel.clicked() {
                        self.layout.confirm_quit = false;
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Quit YALIS"))
                        .clicked()
                    {
                        self.layout.confirm_quit = false;
                        if sharing {
                            self.quit_requested = true;
                            self.request(DesktopRequest::Disconnect {});
                        } else {
                            self.exit_desktop(ui.ctx());
                        }
                    }
                });
            });
            if !opened_quit && modal.should_close() {
                self.layout.confirm_quit = false;
            }
        } else {
            self.dialog(ui, editable, roster_editable, busy);
        }
    }
    fn connection_quality(&self, ui: &mut egui::Ui, rows: &[Row]) {
        let host = self.settings.role == ConfiguredRole::Host;
        let row = if host {
            rows.iter()
                .find(|r| Some(&r.key) == self.layout.selected.as_ref())
        } else {
            rows.iter().find(|r| r.host && !r.local)
        };
        let id = row.and_then(|r| r.id).map(|id| id.to_string());
        let heading = row.map_or_else(
            || "Connection quality".into(),
            |r| format!("Connection quality · {}", r.name),
        );
        let show_local = !host || row.is_some_and(|r| r.local);
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            egui::CollapsingHeader::new(heading)
                .id_salt("connection_quality")
                .show(ui, |ui| {
                    self.quality.ui(ui, id.as_deref(), show_local);
                });
        });
    }
    fn rows(&self) -> Vec<Row> {
        if let Some(devices) = &self.devices {
            return devices.rows(self.settings.role, self.status.as_ref(), &self.layout.name);
        }
        let host = self.settings.role == ConfiguredRole::Host;
        let online = self.status.as_ref().is_some_and(|s| s.phase == "Connected");
        let focused = self
            .status
            .as_ref()
            .is_some_and(DesktopStatus::input_focused);
        let mut rows = vec![Row {
            key: Key::Local,
            name: self.layout.name.clone(),
            local: true,
            host,
            ready: online,
            focused,
            id: None,
            edge: None,
        }];
        if self.settings.peer.is_some() {
            let remote = Row {
                key: Key::Host,
                name: if host { "Peer".into() } else { "Host".into() },
                local: false,
                host: !host,
                ready: online,
                focused: online
                    && !focused
                    && self.status.as_ref().is_some_and(|s| s.route != "Switching"),
                id: None,
                edge: None,
            };
            rows.insert(if host { 1 } else { 0 }, remote);
        }
        rows
    }
    fn devices_page(&mut self, ui: &mut egui::Ui, rows: &[Row], editable: bool, busy: bool) {
        if !rows
            .iter()
            .any(|r| Some(&r.key) == self.layout.selected.as_ref())
        {
            self.layout.selected = rows
                .iter()
                .find(|r| !r.local)
                .or(rows.first())
                .map(|r| r.key.clone());
        }
        if ui.available_width() >= 690. {
            let width = ui.available_width();
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2((width * 0.39).clamp(262., 380.), 0.),
                    egui::Layout::top_down(Align::Min),
                    |ui| self.roster(ui, rows, busy),
                );
                ui.vertical(|ui| self.inspector(ui, rows, editable, busy));
            });
        } else {
            self.roster(ui, rows, busy);
            ui.add_space(6.);
            self.inspector(ui, rows, editable, busy);
        }
    }
    fn roster(&mut self, ui: &mut egui::Ui, rows: &[Row], busy: bool) {
        let host = self.settings.role == ConfiguredRole::Host;
        ui.horizontal(|ui| {
            ui.strong("Devices");
            aside(ui, |ui| {
                if host && self.devices.is_some() {
                    if ui
                        .add_enabled(!busy, egui::Button::new("Edit order"))
                        .clicked()
                    {
                        self.open_dialog(Dialog::Order);
                    }
                } else if !host {
                    ui.weak("From Host");
                }
            });
        });
        let ids = self.devices.as_ref().map(|d| d.ids()).unwrap_or_default();
        for (i, row) in rows.iter().enumerate() {
            let peers = if row.local && host {
                &ids[..]
            } else {
                row.id.as_slice()
            };
            let mut routes = self.audio_ui.indicators(self.status.as_ref(), peers);
            let mut platform = row
                .id
                .and_then(|id| {
                    self.status
                        .as_ref()?
                        .multi
                        .as_ref()?
                        .settings
                        .peers
                        .iter()
                        .find(|p| p.id == id)
                })
                .and_then(|p| self.audio_ui.platform(&p.connection.certificate_der_base64));
            if !host
                && !row.local
                && let Key::Peer(interactions::DeviceTarget::Peer(id)) = &row.key
                && let Some(media) = self.audio_ui.shared_media(id)
            {
                platform = media.platform.map(|p| p.label());
                routes = media.routes.map(|v| if row.ready { v } else { v.min(1) });
            }
            if device_row(
                ui,
                i,
                row,
                self.layout.selected.as_ref() == Some(&row.key),
                routes,
                platform,
            )
            .clicked()
            {
                self.layout.selected = Some(row.key.clone());
            }
        }
        if (host || self.devices.as_ref().is_some_and(|d| d.len() == 0))
            && ui
                .add_enabled(
                    !busy,
                    egui::Button::new(if host { "Add device" } else { "Add host" }),
                )
                .clicked()
        {
            self.open_dialog(Dialog::Pair);
        }
    }
    fn inspector(&mut self, ui: &mut egui::Ui, rows: &[Row], editable: bool, busy: bool) {
        let Some(row) = rows
            .iter()
            .find(|r| Some(&r.key) == self.layout.selected.as_ref())
        else {
            return;
        };
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.small(if row.local {
                "THIS COMPUTER"
            } else {
                "DEVICE SETTINGS"
            });
            ui.heading(&row.name);
            ui.separator();
            if row.local {
                if ui.button("Open local settings").clicked() {
                    self.layout.tab = Tab::Computer;
                }
                return;
            }
            if let Some(editor) = &mut self.devices {
                let update = ui
                    .push_id(format!("{:?}", row.key), |ui| {
                        editor.inspect(
                            ui,
                            row,
                            self.status.as_ref(),
                            devices::Access {
                                editable,
                                actions: !busy && !self.dirty && self.status.is_some(),
                            },
                            &mut self.preferences,
                            &mut self.audio_ui,
                        )
                    })
                    .inner;
                self.dirty |= update.changed;
                if update.local_changed {
                    self.preferences_changed();
                }
                if let Some(e) = update.error {
                    self.layout.message = Some(e);
                }
                if let Some(request) = update.request {
                    self.request(request);
                }
            } else {
                ui.collapsing("Trust and connection", |ui| {
                    ui.add_enabled_ui(editable, |ui| {
                        ui.small("Peer address");
                        self.dirty |= ui.text_edit_singleline(&mut self.peer).changed();
                        ui.small("Public key");
                        self.dirty |= ui.text_edit_multiline(&mut self.certificate).changed();
                    });
                });
            }
        });
    }
    fn computer_page(&mut self, ui: &mut egui::Ui, editable: bool, busy: bool) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.small("Role");
            ui.horizontal(|ui| {
                ui.heading(role_name(self.settings.role));
                aside(ui, |ui| {
                    if ui
                        .add_enabled(
                            !busy && !self.dirty && self.status.is_some(),
                            egui::Button::new("Change role…"),
                        )
                        .clicked()
                    {
                        self.open_dialog(Dialog::Role);
                    }
                });
            });
            ui.small(if self.settings.role == ConfiguredRole::Host {
                "Share this computer’s keyboard and mouse with clients."
            } else {
                "Use the host’s keyboard and mouse on this computer."
            });
        });
        self.share(ui, self.settings.role);
        self.local_controls(ui, editable);
        if self.devices.is_none() {
            ui.collapsing("Connection mode", |ui| {
                if ui
                    .add_enabled(editable, egui::Button::new("Enable multi-device mode"))
                    .clicked()
                {
                    self.set_multi(true);
                }
            });
        }
    }
    fn share(&mut self, ui: &mut egui::Ui, role: ConfiguredRole) {
        let peer = self.settings.peer.as_ref().map(|p| p.endpoint);
        if self
            .layout
            .address
            .as_ref()
            .is_none_or(|(p, r, _)| *p != peer || *r != role)
            || self
                .layout
                .address_checked
                .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(5))
        {
            self.layout.address_checked = Some(std::time::Instant::now());
            self.layout.address = Some((peer, role, pairing::local_address(peer, role)));
        }
        let addr = self.layout.address.as_ref().and_then(|(_, _, a)| *a);
        let cert = self
            .status
            .as_ref()
            .map(|s| s.public_identity.as_str())
            .unwrap_or_default();
        let name = &self.layout.name;
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("My connection details");
                aside(ui, |ui| {
                    if ui
                        .add_enabled(
                            addr.is_some() && !cert.is_empty(),
                            egui::Button::new("Copy details"),
                        )
                        .clicked()
                    {
                        ui.ctx().copy_text(
                            Details {
                                name: name.clone(),
                                address: addr.unwrap().to_string(),
                                certificate: cert.into(),
                            }
                            .encode(),
                        );
                        self.layout.message = Some("Public connection details copied.".into());
                    }
                });
            });
            egui::Grid::new("my_details").num_columns(2).show(ui, |ui| {
                ui.weak("Name");
                ui.label(name);
                ui.end_row();
                ui.weak("IP and port");
                ui.label(
                    addr.map(|a| a.to_string())
                        .unwrap_or_else(|| "No LAN address available".into()),
                );
                ui.end_row();
                ui.weak("Public key");
                if cert.is_empty() {
                    ui.weak("Waiting for service");
                } else {
                    ui.collapsing("Show public certificate", |ui| {
                        ui.add(egui::Label::new(cert).wrap().selectable(true));
                    });
                }
                ui.end_row();
            });
        });
    }
    fn open_dialog(&mut self, d: Dialog) {
        self.layout.form = Details::default();
        self.layout.message = None;
        self.layout.order_draft = if d == Dialog::Order {
            self.devices.clone()
        } else {
            None
        };
        self.layout.known_peers.clear();
        if d == Dialog::Pair
            && let Ok(previous) = Configuration::load(&self.role_path(opposite(self.settings.role)))
        {
            let data: Vec<_> = match previous {
                Configuration::Multi(m) => m
                    .peers
                    .into_iter()
                    .map(|p| (p.label, p.connection))
                    .collect(),
                Configuration::Pair(s) => s.peer.into_iter().map(|p| ("Peer".into(), p)).collect(),
            };
            for (name, peer) in data {
                self.layout.known_peers.push(Details {
                    name,
                    address: SocketAddr::new(
                        peer.endpoint.ip(),
                        pairing::port(opposite(self.settings.role)),
                    )
                    .to_string(),
                    certificate: peer.certificate_der_base64,
                });
            }
        }
        self.layout.dialog = Some(d);
    }
    fn onboarding(&mut self, ui: &mut egui::Ui, editable: bool) {
        let Some(role) = self.layout.setup_role else {
            self.layout.setup_role = choose_role(ui);
            return;
        };
        if ui.button("Back to role selection").clicked() {
            self.layout.setup_role = None;
            return;
        }
        ui.heading(if role == ConfiguredRole::Host {
            "Add the computer you want to control"
        } else {
            "Connect to the computer with the keyboard"
        });
        self.share(ui, role);
        if cfg!(target_os = "linux") && role == ConfiguredRole::Host {
            ui.small(
                "Linux Host requires read access to the keyboard and mouse listed in host-inputs.",
            );
        }
        self.pair_fields(ui, role, editable, true);
    }
    fn pair_fields(
        &mut self,
        ui: &mut egui::Ui,
        role: ConfiguredRole,
        editable: bool,
        connect: bool,
    ) {
        self.layout
            .form
            .fields(ui, opposite(role), &mut self.layout.message);
        ui.small("Compare the public key on the other computer before trusting it.");
        if ui
            .add_enabled(
                editable,
                egui::Button::new(if connect {
                    "Trust peer and connect"
                } else {
                    "Trust and save peer"
                }),
            )
            .clicked()
        {
            let result = (|| -> Result<()> {
                let details = &self.layout.form;
                let peer = details.connection(opposite(role))?;
                if self
                    .status
                    .as_ref()
                    .is_some_and(|s| s.public_identity == peer.certificate_der_base64)
                {
                    return Err("These are this computer’s own connection details".into());
                }
                let mut common = self.common_draft()?;
                common.role = role;
                let mut editor = match &self.devices {
                    Some(d) => d.clone(),
                    None => devices::Editor::from_pair(&common)?,
                };
                let id = editor.add(details, role)?;
                let config = editor.configuration(&common)?;
                self.dirty = true;
                self.settings = common;
                self.devices = Some(editor);
                self.layout.selected = Some(if role == ConfiguredRole::Host {
                    Key::Peer(interactions::DeviceTarget::Peer(id.to_string()))
                } else {
                    Key::Host
                });
                self.layout.connect_after_save = connect.then_some(id);
                self.layout.dialog = None;
                self.layout.message = None;
                self.request(DesktopRequest::SaveConfiguration {
                    configuration: Configuration::Multi(config),
                });
                Ok(())
            })();
            if let Err(e) = result {
                self.layout.message = Some(e.to_string());
            }
        }
    }
    fn role_path(&self, role: ConfiguredRole) -> PathBuf {
        self.preference_path
            .with_file_name("role-profiles")
            .join(role_name(role).to_lowercase())
            .join("settings.toml")
    }
    fn change_role(&mut self) -> Result<()> {
        let current = self
            .status
            .as_ref()
            .ok_or("Service unavailable")?
            .configuration();
        let previous = current.common();
        let next = opposite(previous.role);
        let path = self.role_path(next);
        let mut config = if path.try_exists()? {
            let c = Configuration::load(&path)?;
            if c.common().role != next {
                return Err("Saved profile role does not match".into());
            }
            c
        } else {
            let mut common = Settings::initial(next);
            common.switch = previous.switch.clone();
            common.repeat = previous.repeat;
            Configuration::Multi(devices::Editor::from_pair(&common)?.configuration(&common)?)
        };
        match &mut config {
            Configuration::Pair(s) => s.start_automatically = previous.start_automatically,
            Configuration::Multi(s) => s.start_automatically = previous.start_automatically,
        }
        // Preserve the outgoing trust/order before committing a change of direction.
        let outgoing = self.role_path(previous.role);
        std::fs::create_dir_all(outgoing.parent().ok_or("Missing profile directory")?)?;
        current.save(&outgoing)?;
        self.layout.selected = None;
        self.layout.dialog = None;
        self.layout.setup_role = None;
        self.layout.tab = Tab::Devices;
        self.request(DesktopRequest::SaveConfiguration {
            configuration: config,
        });
        Ok(())
    }
    fn dialog(&mut self, ui: &mut egui::Ui, editable: bool, roster_editable: bool, busy: bool) {
        let Some(dialog) = self.layout.dialog else {
            return;
        };
        let panel=egui::Modal::new(egui::Id::unique("desktop_dialog")).show(ui.ctx(),|ui|{
            ui.set_width((ui.ctx().content_rect().width()-64.).clamp(280.,460.));
            egui::ScrollArea::vertical().max_height((ui.ctx().content_rect().height()-90.).max(180.)).show(ui,|ui|{
                let role=self.settings.role;
                ui.heading(match dialog{Dialog::Role=>"Change this computer’s role?",Dialog::Pair=>if role==ConfiguredRole::Host{"Add a trusted client"}else{"Connect to a host"},Dialog::Order=>"Edit device order"});
                ui.separator();
                if dialog==Dialog::Role{
                    let next=opposite(role);
                    ui.label(format!("{} to {}",role_name(role),role_name(next)));
                    if cfg!(target_os="linux")&&next==ConfiguredRole::Host{ui.label("Configure host-inputs before connecting as a Linux Host.");}
                    ui.label("Sharing stops and input returns to the host. This role’s trusted devices and order are saved.");
                    if self.role_path(next).is_file(){ui.label("Your previously saved setup for this role will be restored.");}
                    else{ui.label("Choose a trusted peer for the new role. Automatic connection starts off.");}
                    if ui.add_enabled(!busy,egui::Button::new(format!("Change to {}",role_name(next)))).clicked(){
                        if editable{if let Err(e)=self.change_role(){self.layout.message=Some(e.to_string());}}
                        else if self.status.is_some(){self.layout.change_after_disconnect=true;self.request(DesktopRequest::Disconnect{});}
                    }
                }else if !roster_editable && self.devices.is_none(){
                    ui.label("Switching from single-pair to multi-device mode requires disconnecting the legacy session.");
                    if ui.add_enabled(!busy&&self.status.is_some(),egui::Button::new("Disconnect to edit")).clicked(){self.request(DesktopRequest::Disconnect{});}
                }else if dialog==Dialog::Order{
                    if let Some(editor)=&mut self.layout.order_draft{editor.edit_order(ui,&self.layout.name);}
                    if ui.add_enabled(roster_editable,egui::Button::new("Save order")).clicked() && let Some(draft)=self.layout.order_draft.take(){self.devices=Some(draft);self.dirty=true;self.layout.dialog=None;self.save();}
                }else{
                    self.share(ui,role);
                    if !self.layout.known_peers.is_empty(){ui.collapsing("Previously paired on this computer",|ui|{
                        for peer in &self.layout.known_peers{if ui.button(&peer.name).clicked(){self.layout.form=peer.clone();}}
                    });}
                    self.pair_fields(ui,role,roster_editable,!editable);
                }
                if let Some(e)=&self.layout.message{ui.colored_label(WARN,e);}
            });
            if ui.button("Close").clicked(){self.layout.dialog=None;self.layout.change_after_disconnect=false;}
        });
        if panel.should_close() {
            self.layout.dialog = None;
            self.layout.change_after_disconnect = false;
        }
    }
    fn local_controls(&mut self, ui: &mut egui::Ui, editable: bool) {
        let mut local_changed = false;
        if ui.available_width() >= 780. {
            ui.columns(2, |cols| {
                local_changed |= self.switch_controls(&mut cols[0]);
                local_changed |= self.machine_controls(&mut cols[1], editable);
            });
        } else {
            local_changed |= self.switch_controls(ui);
            local_changed |= self.machine_controls(ui, editable);
        }
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.updates.settings(ui);
        });
        if local_changed {
            self.preferences_changed();
        }
        if let Some(error) = &self.preference_error {
            ui.colored_label(WARN, error);
        }
    }
    fn switch_hint(&self) -> Option<String> {
        if self.settings.role == ConfiguredRole::Host {
            return Some(crate::shortcut::format(&self.settings.switch));
        }
        let report = self.status.as_ref()?.multi.as_ref()?.links.as_ref()?;
        let keys: Vec<_> = report
            .switch
            .iter()
            .map(|&[page, usage]| SwitchKey { page, usage })
            .collect();
        Some(crate::shortcut::format(&keys))
    }

    fn switch_editor(&mut self, ui: &mut egui::Ui) {
        let host = self.settings.role == ConfiguredRole::Host;
        let current = self.switch_hint();
        let receipt = self
            .status
            .as_ref()
            .and_then(|s| s.multi.as_ref()?.shortcut_receipt.as_ref());
        if let Some((req, at)) = &self.layout.switch_pending {
            let expected: Vec<_> = req
                .after
                .iter()
                .map(|&[page, usage]| SwitchKey { page, usage })
                .collect();
            let error = receipt
                .filter(|r| r.id == req.id)
                .and_then(|r| r.error.clone());
            if current.as_ref() == Some(&crate::shortcut::format(&expected)) {
                self.layout.switch_pending = None;
                self.layout.switch_draft = None;
                self.layout.message = Some("Switch shortcut saved.".into());
            } else if let Some(e) = error.or_else(|| {
                (at.elapsed() > std::time::Duration::from_secs(16)).then(|| {
                    "Host did not confirm the change. Check its connection and try again.".into()
                })
            }) {
                self.layout.message = Some(e);
                self.layout.switch_pending = None;
            }
        }
        let available = self.status.is_some() && current.is_some() && (host || receipt.is_some());
        ui.label("Main switch shortcut");
        let mut draft = self
            .layout
            .switch_draft
            .clone()
            .or_else(|| current.clone())
            .unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            let enabled = available && self.layout.switch_pending.is_none() && !self.dirty;
            if ui
                .add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut draft)
                        .desired_width(124.)
                        .hint_text("Ctrl+F9"),
                )
                .changed()
            {
                self.layout.switch_draft = Some(draft.clone());
                self.layout.message = None;
            }
            if ui
                .add_enabled(
                    enabled && !self.action_pending && current.as_ref() != Some(&draft),
                    egui::Button::new("Apply"),
                )
                .clicked()
            {
                let make = || -> Result<ShortcutChange> {
                    let encode = |s: &str| -> Result<Vec<[u16; 2]>> {
                        Ok(crate::shortcut::parse(s)?
                            .iter()
                            .map(|k| [k.page, k.usage])
                            .collect())
                    };
                    let req = ShortcutChange {
                        id: multi_peer::PeerId::generate()?.to_string(),
                        before: encode(current.as_deref().ok_or("Missing Host binding")?)?,
                        after: encode(&draft)?,
                    };
                    validate_switch(self.status.as_ref().ok_or("Service unavailable")?, &req)?;
                    Ok(req)
                };
                match make() {
                    Ok(change) => {
                        self.layout.switch_pending =
                            Some((change.clone(), std::time::Instant::now()));
                        self.request(DesktopRequest::SetSwitch { change });
                    }
                    Err(e) => self.layout.message = Some(e.to_string()),
                }
            }
        });
        ui.small(if self.layout.switch_pending.is_some() {
            "Waiting for Host confirmation…"
        } else if !available {
            "Connect to an updated Host to edit its shortcut."
        } else {
            "Applies to all devices. Sharing reconnects when changed."
        });
    }
    fn switch_controls(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("Switching & clipboard");
            self.switch_editor(ui);
            if self.devices.is_some() {
                self.edge_ui.show(
                    ui,
                    self.status.as_ref(),
                    self.settings.role,
                    &self.settings.switch,
                    &self.preferences.paste_shortcut,
                );
            } else {
                changed |= ui
                    .checkbox(
                        &mut self.preferences.edge_enabled,
                        "Switch at screen edge or corner",
                    )
                    .changed();
                ui.add_enabled_ui(self.preferences.edge_enabled, |ui| {
                    egui::ComboBox::from_id_salt("edge")
                        .selected_text(self.preferences.edge.label())
                        .show_ui(ui, |ui| {
                            for edge in preferences::Edge::ALL {
                                changed |= ui
                                    .selectable_value(
                                        &mut self.preferences.edge,
                                        edge,
                                        edge.label(),
                                    )
                                    .changed();
                            }
                        });
                    egui::ComboBox::from_id_salt("modifier")
                        .selected_text(self.preferences.edge_modifier.label())
                        .show_ui(ui, |ui| {
                            for modifier in preferences::Modifier::ALL {
                                changed |= ui
                                    .selectable_value(
                                        &mut self.preferences.edge_modifier,
                                        modifier,
                                        modifier.label(),
                                    )
                                    .changed();
                            }
                        });
                    changed |= ui
                        .add_enabled(
                            self.preferences.edge_modifier != preferences::Modifier::None,
                            egui::Checkbox::new(
                                &mut self.preferences.edge_allow_held_key,
                                "Allow holding the key before arrival",
                            ),
                        )
                        .changed();
                });
            }
            ui.horizontal(|ui| {
                ui.label("Paste peer clipboard");
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(&mut self.preferences.paste_shortcut)
                            .desired_width(125.),
                    )
                    .changed();
            });
        });
        changed
    }
    fn machine_controls(&mut self, ui: &mut egui::Ui, editable: bool) -> bool {
        let mut local_changed = false;
        let muted = MUTED;
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.strong("On this computer");
            ui.add_enabled_ui(editable, |ui| {
                ui.horizontal_wrapped(|ui| {
                    self.dirty |= ui
                        .checkbox(
                            &mut self.settings.start_automatically,
                            "Start with the system",
                        )
                        .changed();
                    self.dirty |= ui
                        .checkbox(
                            &mut self.settings.connect_automatically,
                            "Connect automatically",
                        )
                        .changed();
                });
            });
            local_changed |= ui
                .checkbox(&mut self.preferences.event_sounds, "Play event sounds")
                .changed();
            ui.add_enabled_ui(self.preferences.event_sounds, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Sounds");
                    egui::ComboBox::from_id_salt("sound_pack")
                        .selected_text(self.preferences.sound_pack.label())
                        .show_ui(ui, |ui| {
                            for pack in preferences::SoundPack::ALL {
                                local_changed |= ui
                                    .selectable_value(
                                        &mut self.preferences.sound_pack,
                                        pack,
                                        pack.label(),
                                    )
                                    .changed();
                            }
                        });
                    let volume = ui.add(
                        egui::Slider::new(&mut self.preferences.sound_volume, 0..=100).suffix("%"),
                    );
                    local_changed |= volume.changed();
                    volume.on_hover_text("Event sound volume");
                });
            });
            #[cfg(target_os = "linux")]
            if self.settings.role == ConfiguredRole::Client {
                let mut speed = self.preferences.mouse_speed.unwrap_or(0.);
                if ui
                    .add(
                        egui::Slider::new(&mut speed, -1.0..=1.0)
                            .text("Mouse sensitivity")
                            .show_value(false),
                    )
                    .changed()
                {
                    self.preferences.mouse_speed = Some(speed);
                    local_changed = true;
                }
                ui.label(egui::RichText::new(&self.mouse_detail).small().color(muted));
            }
            #[cfg(windows)]
            if self.settings.role == ConfiguredRole::Client {
                ui.label(
                    egui::RichText::new("Mouse sensitivity follows Windows settings.")
                        .small()
                        .color(muted),
                );
            }
        });
        local_changed
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;

    #[test]
    fn role_selection_works_with_tab_and_enter_at_both_scales() {
        use egui::{Event, Key, RawInput};
        for scale in [1., 2.] {
            for (tabs, expected) in [(1, ConfiguredRole::Host), (2, ConfiguredRole::Client)] {
                let ctx = egui::Context::default();
                let frame = |key: Option<Key>| {
                    let mut input = RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(480., 600.),
                        )),
                        ..Default::default()
                    };
                    input
                        .viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(scale);
                    if let Some(key) = key {
                        for pressed in [true, false] {
                            input.events.push(Event::Key {
                                key,
                                physical_key: None,
                                pressed,
                                repeat: false,
                                modifiers: Default::default(),
                            });
                        }
                    }
                    let mut chosen = None;
                    let mut output = ctx.run_ui(input, |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            chosen = choose_role(ui);
                        });
                    });
                    output.textures_delta.clear();
                    chosen
                };
                frame(None);
                for _ in 0..tabs {
                    assert_eq!(frame(Some(Key::Tab)), None);
                }
                assert_eq!(frame(Some(Key::Enter)), Some(expected));
            }
        }
    }
}
