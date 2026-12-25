//! Editable trusted roster. IDs survive renames, reordering and address changes.
use crate::preferences::{DeviceEdge, Edge, Modifier, Preferences};
use eframe::egui;
use yalis_service::interactions::DeviceTarget;
use yalis_service::{multi_peer::*, *};

#[derive(Clone, Debug)]
struct Device {
    id: PeerId,
    label: String,
    address: String,
    certificate: String,
    enabled: bool,
    automatic: bool,
}
#[derive(Clone, Debug)]
pub struct Editor {
    devices: Vec<Device>,
    order: Vec<Destination>,
}
#[derive(Default)]
pub struct Update {
    pub changed: bool,
    pub local_changed: bool,
    pub request: Option<DesktopRequest>,
    pub error: Option<String>,
}
#[derive(Clone, Copy)]
pub struct Access {
    pub editable: bool,
    pub actions: bool,
}
impl Editor {
    pub fn from_settings(s: &MultiPeerSettings) -> Self {
        Self {
            devices: s
                .peers
                .iter()
                .map(|p| Device {
                    id: p.id,
                    label: p.label.clone(),
                    address: p.connection.endpoint.to_string(),
                    certificate: p.connection.certificate_der_base64.clone(),
                    enabled: p.enabled,
                    automatic: p.connect_automatically,
                })
                .collect(),
            order: s.cycle_order.clone(),
        }
    }
    pub fn from_pair(s: &Settings) -> Result<Self> {
        Ok(Self::from_settings(&MultiPeerSettings::from_legacy(
            s,
            PeerId::generate()?,
            if s.role == ConfiguredRole::Host {
                "Peer"
            } else {
                "Host"
            },
        )?))
    }
    pub fn len(&self) -> usize {
        self.devices.len()
    }
    fn order(&self, role: ConfiguredRole) -> Vec<Destination> {
        if role == ConfiguredRole::Client {
            return self
                .devices
                .iter()
                .map(|d| Destination::Peer(d.id))
                .collect();
        }
        let mut order = self.order.clone();
        if !order.contains(&Destination::Host) {
            order.insert(0, Destination::Host);
        }
        for d in &self.devices {
            if !order.contains(&Destination::Peer(d.id)) {
                order.push(Destination::Peer(d.id));
            }
        }
        order
    }
    pub fn configuration(&self, common: &Settings) -> Result<MultiPeerSettings> {
        let s = MultiPeerSettings {
            schema_version: 2,
            role: common.role,
            start_automatically: common.start_automatically,
            connect_automatically: !self.devices.is_empty() && common.connect_automatically,
            repeat: common.repeat,
            switch: common.switch.clone(),
            cycle_order: if common.role == ConfiguredRole::Host {
                self.order(common.role)
            } else {
                Vec::new()
            },
            peers: self
                .devices
                .iter()
                .map(|d| {
                    Ok(TrustedPeer {
                        id: d.id,
                        label: d.label.trim().into(),
                        enabled: d.enabled,
                        connect_automatically: d.automatic,
                        role: if common.role == ConfiguredRole::Host {
                            ConfiguredRole::Client
                        } else {
                            ConfiguredRole::Host
                        },
                        connection: PeerSettings {
                            endpoint: d
                                .address
                                .trim()
                                .parse()
                                .or_else(|_| {
                                    d.address.trim().parse::<std::net::IpAddr>().map(|ip| {
                                        std::net::SocketAddr::new(
                                            ip,
                                            crate::pairing::port(crate::pairing::opposite(
                                                common.role,
                                            )),
                                        )
                                    })
                                })
                                .map_err(|_| {
                                    format!("{}: enter a valid device address and port", d.label)
                                })?,
                            certificate_der_base64: d.certificate.split_whitespace().collect(),
                        },
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        };
        s.validate()?;
        Ok(s)
    }
    pub fn rows(&self, role: ConfiguredRole, status: Option<&DesktopStatus>, me: &str) -> Vec<Row> {
        let multi = status.and_then(|s| s.multi.as_ref());
        let online = status.is_some_and(|s| s.phase == "Connected");
        if role == ConfiguredRole::Client
            && online
            && let Some(roster) = multi.and_then(|m| m.roster.as_ref())
        {
            return roster
                .entries
                .iter()
                .map(|entry| {
                    let local = entry.target == roster.receiver;
                    let host = entry.target == DeviceTarget::Host;
                    Row {
                        key: if local {
                            Key::Local
                        } else if host {
                            Key::Host
                        } else {
                            Key::Peer(entry.target.clone())
                        },
                        name: if host {
                            self.devices
                                .first()
                                .map(|d| d.label.clone())
                                .unwrap_or_else(|| entry.label.clone())
                        } else {
                            entry.label.clone()
                        },
                        local,
                        host,
                        ready: entry.ready,
                        focused: roster.focused.as_ref() == Some(&entry.target),
                        id: if host || local {
                            self.devices.first().map(|d| d.id)
                        } else {
                            None
                        },
                        edge: (!local).then_some(entry.target.clone()),
                    }
                })
                .collect();
        }
        let runtime = multi.and_then(|m| m.runtime.as_ref());
        let mut list = Vec::new();
        for target in self.order(role) {
            match target {
                Destination::Host => list.push(Row {
                    key: Key::Local,
                    name: me.into(),
                    host: true,
                    local: true,
                    ready: online,
                    focused: status.is_some_and(DesktopStatus::input_focused),
                    id: None,
                    edge: None,
                }),
                Destination::Peer(id) => {
                    let Some(d) = self.devices.iter().find(|d| d.id == id) else {
                        continue;
                    };
                    let host = role == ConfiguredRole::Client;
                    let peer_target = DeviceTarget::Peer(id.to_string());
                    list.push(Row {
                        key: if host {
                            Key::Host
                        } else {
                            Key::Peer(peer_target.clone())
                        },
                        name: d.label.clone(),
                        host,
                        local: false,
                        ready: if host {
                            online
                        } else {
                            runtime
                                .is_some_and(|r| r.peers.iter().any(|p| p.id == id && p.connected))
                        },
                        focused: online
                            && if host {
                                status.is_some_and(|s| s.route == "Host")
                            } else {
                                runtime.and_then(|r| r.focused) == Some(target)
                            },
                        id: Some(id),
                        edge: Some(if host {
                            DeviceTarget::Host
                        } else {
                            peer_target
                        }),
                    })
                }
            }
        }
        if role == ConfiguredRole::Client {
            list.push(Row {
                key: Key::Local,
                name: me.into(),
                host: false,
                local: true,
                ready: online,
                focused: status.is_some_and(DesktopStatus::input_focused),
                id: self.devices.first().map(|d| d.id),
                edge: None,
            });
        }
        list
    }
    pub fn ids(&self) -> Vec<PeerId> {
        self.devices.iter().map(|d| d.id).collect()
    }
    pub fn add(
        &mut self,
        details: &crate::pairing::Details,
        role: ConfiguredRole,
    ) -> Result<PeerId> {
        let connection = details.connection(crate::pairing::opposite(role))?;
        if self
            .devices
            .iter()
            .any(|d| d.certificate == connection.certificate_der_base64)
        {
            return Err("This device is already trusted".into());
        }
        if self.len()
            >= if role == ConfiguredRole::Host {
                MAX_PEERS
            } else {
                1
            }
        {
            return Err("Device limit reached for this role".into());
        }
        let id = PeerId::generate()?;
        self.devices.push(Device {
            id,
            label: details.name.trim().into(),
            address: connection.endpoint.to_string(),
            certificate: connection.certificate_der_base64,
            enabled: true,
            automatic: false,
        });
        self.order.push(Destination::Peer(id));
        Ok(id)
    }
    pub fn edit_order(&mut self, ui: &mut egui::Ui, me: &str) -> bool {
        let order = self.order(ConfiguredRole::Host);
        let mut shift = None;
        for (n, target) in order.iter().enumerate() {
            ui.horizontal(|ui| {
                let label = match target {
                    Destination::Host => me,
                    Destination::Peer(id) => self
                        .devices
                        .iter()
                        .find(|d| &d.id == id)
                        .map_or("Peer", |d| &d.label),
                };
                ui.label(format!("{}. {label}", n + 1));
                order_buttons(ui, n, order.len(), true, &mut shift);
            });
        }
        if let Some((from, to)) = shift {
            self.order = order;
            self.order.swap(from, to);
            return true;
        }
        false
    }
    pub fn inspect(
        &mut self,
        ui: &mut egui::Ui,
        row: &Row,
        status: Option<&DesktopStatus>,
        access: Access,
        preferences: &mut Preferences,
        audio: &mut crate::audio::Ui,
    ) -> Update {
        let mut update = Update::default();
        if let Some(target) = &row.edge {
            update.local_changed |= device_edge_ui(ui, target.clone(), preferences);
        }
        let Some(id) = row.id else { return update };
        let Some(d) = self.devices.iter_mut().find(|d| d.id == id) else {
            return update;
        };
        audio.peer_ui(ui, status, id);
        let mut remove = false;
        ui.collapsing("Trust and connection", |ui| {
            ui.add_enabled_ui(access.editable, |ui| {
                let mut details = crate::pairing::Details {
                    name: d.label.clone(),
                    address: d.address.clone(),
                    certificate: d.certificate.clone(),
                };
                if details.fields(
                    ui,
                    if row.host {
                        ConfiguredRole::Host
                    } else {
                        ConfiguredRole::Client
                    },
                    &mut update.error,
                ) {
                    d.label = details.name;
                    d.address = details.address;
                    d.certificate = details.certificate;
                    update.changed = true;
                }
                update.changed |= ui.checkbox(&mut d.enabled, "Enabled").changed();
                update.changed |= ui
                    .checkbox(&mut d.automatic, "Connect automatically to this device")
                    .changed();
                remove = ui.button("Remove from settings").clicked();
            });
        });
        let wanted = status
            .and_then(|s| s.multi.as_ref())
            .is_some_and(|m| m.wanted.contains(&id));
        if ui
            .add_enabled(
                access.actions && d.enabled,
                egui::Button::new(if wanted {
                    "Disconnect device"
                } else {
                    "Connect device"
                }),
            )
            .clicked()
        {
            update.request = Some(if wanted {
                DesktopRequest::DisconnectPeer { peer: id }
            } else {
                DesktopRequest::ConnectPeer { peer: id }
            });
        }
        if remove {
            self.devices.retain(|d| d.id != id);
            self.order.retain(|t| *t != Destination::Peer(id));
            update.changed = true;
        }
        update
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Local,
    Host,
    Peer(DeviceTarget),
}
#[derive(Clone)]
pub struct Row {
    pub key: Key,
    pub name: String,
    pub host: bool,
    pub local: bool,
    pub ready: bool,
    pub focused: bool,
    pub id: Option<PeerId>,
    pub edge: Option<DeviceTarget>,
}

fn device_edge_ui(ui: &mut egui::Ui, target: DeviceTarget, preferences: &mut Preferences) -> bool {
    let index = preferences
        .device_edges
        .iter()
        .position(|r| r.target == target);
    let mut rule = index
        .map(|i| preferences.device_edges[i].clone())
        .unwrap_or_else(|| DeviceEdge::new(target));
    let mut changed = false;
    ui.collapsing("Screen edge on this computer", |ui| {
        changed |= ui
            .checkbox(&mut rule.enabled, "Switch to this device")
            .changed();
        ui.add_enabled_ui(rule.enabled, |ui| {
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("edge")
                    .selected_text(rule.edge.label())
                    .show_ui(ui, |ui| {
                        for edge in Edge::ALL {
                            changed |= ui
                                .selectable_value(&mut rule.edge, edge, edge.label())
                                .changed();
                        }
                    });
                egui::ComboBox::from_id_salt("modifier")
                    .selected_text(rule.modifier.label())
                    .show_ui(ui, |ui| {
                        for key in Modifier::ALL {
                            changed |= ui
                                .selectable_value(&mut rule.modifier, key, key.label())
                                .changed();
                        }
                    });
            });
            ui.add_enabled_ui(rule.modifier != Modifier::None, |ui| {
                changed |= ui
                    .checkbox(
                        &mut rule.allow_held_key,
                        "Allow holding the key before reaching the edge",
                    )
                    .changed();
            });
        });
    });
    if changed {
        if let Some(i) = index {
            preferences.device_edges[i] = rule;
        } else {
            preferences.device_edges.push(rule);
        }
    }
    changed
}
fn order_buttons(
    ui: &mut egui::Ui,
    position: usize,
    len: usize,
    editable: bool,
    shift: &mut Option<(usize, usize)>,
) {
    if order_button(ui, editable && position > 0, true).clicked() {
        *shift = Some((position, position - 1));
    }
    if order_button(ui, editable && position + 1 < len, false).clicked() {
        *shift = Some((position, position + 1));
    }
}

fn order_button(ui: &mut egui::Ui, enabled: bool, earlier: bool) -> egui::Response {
    let label = if earlier {
        "Earlier in switch order"
    } else {
        "Later in switch order"
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new("").min_size(egui::vec2(24., ui.spacing().interact_size.y)),
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), label));
    let direction = if earlier { -1. } else { 1. };
    let center = response.rect.center();
    let stroke = ui.style().interact(&response).fg_stroke;
    // Geometry stays visible even when the bundled text font lacks arrow glyphs.
    let stroke = egui::Stroke::new(1.5, stroke.color);
    let tip = center + egui::vec2(0., direction * 4.);
    ui.painter()
        .line_segment([center - egui::vec2(0., direction * 4.), tip], stroke);
    ui.painter()
        .line_segment([tip, center + egui::vec2(-3., 0.)], stroke);
    ui.painter()
        .line_segment([tip, center + egui::vec2(3., 0.)], stroke);
    response.on_hover_text(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn editor() -> Editor {
        let root = std::env::temp_dir().join(format!(
            "yalis-device-editor-{}",
            PeerId::generate().unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        let devices = (1..=2)
            .map(|n| {
                let path = root.join(n.to_string());
                prepare_pilot_identity(&path).unwrap();
                Device {
                    id: format!("{n:032x}").parse().unwrap(),
                    label: format!("Device {n}"),
                    address: format!("127.0.0.1:{}", 24193 + n),
                    certificate: pilot_public_identity(&path).unwrap(),
                    enabled: true,
                    automatic: n == 1,
                }
            })
            .collect::<Vec<_>>();
        std::fs::remove_dir_all(root).unwrap();
        Editor {
            order: vec![
                Destination::Host,
                Destination::Peer(devices[0].id),
                Destination::Peer(devices[1].id),
            ],
            devices,
        }
    }
    #[test]
    fn rename_and_reorder_keep_ids_pins_and_per_device_preferences() {
        let mut editor = editor();
        let mut common = Settings::initial(ConfiguredRole::Host);
        common.connect_automatically = true;
        let before = editor.configuration(&common).unwrap();
        editor.order.swap(0, 2);
        editor.devices[0].label = "Laptop".into();
        let after = editor.configuration(&common).unwrap();
        assert_eq!(after.peers[0].id, before.peers[0].id);
        assert_eq!(after.peers[0].connection, before.peers[0].connection);
        assert!(after.peers[0].connect_automatically);
        assert!(!after.peers[1].connect_automatically);
        assert_eq!(after.cycle_order[0], Destination::Peer(before.peers[1].id));
        assert_eq!(
            Editor::from_settings(&after)
                .configuration(&common)
                .unwrap(),
            after
        );
        common.role = ConfiguredRole::Client;
        assert!(editor.configuration(&common).is_err());
    }
    #[test]
    fn collapsed_roster_fits_the_minimum_window_width_without_touching_native_ui() {
        let editor = editor();
        let ctx = egui::Context::default();
        ctx.style_mut_of(egui::Theme::Dark, |style| {
            style.spacing.item_spacing = egui::vec2(8., 4.);
            style.spacing.button_padding = egui::vec2(10., 3.);
        });
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480., 900.),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::Frame::new().inner_margin(20).show(ui, |ui| {
                let right = ui.max_rect().right();
                let rows = editor.rows(ConfiguredRole::Host, None, "Host");
                for (i, row) in rows.iter().enumerate() {
                    crate::desktop_view::device_row(ui, i, row, false, [2, 1], None);
                }
                assert!(
                    ui.min_rect().right() <= right + 1.,
                    "Roster overflowed minimum width: {:?}",
                    ui.min_rect()
                );
            });
        });
        output.textures_delta.clear();
    }
}
