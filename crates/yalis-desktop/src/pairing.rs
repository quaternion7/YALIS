//! Public details exchanged during explicit desktop enrollment.
use eframe::egui;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use yalis_service::{ConfiguredRole, PILOT_CLIENT_PORT, PILOT_HOST_PORT, PeerSettings, Result};

pub fn role_name(role: ConfiguredRole) -> &'static str {
    match role {
        ConfiguredRole::Host => "Host",
        ConfiguredRole::Client => "Client",
    }
}
pub fn opposite(role: ConfiguredRole) -> ConfiguredRole {
    match role {
        ConfiguredRole::Host => ConfiguredRole::Client,
        ConfiguredRole::Client => ConfiguredRole::Host,
    }
}
pub fn port(role: ConfiguredRole) -> u16 {
    match role {
        ConfiguredRole::Host => PILOT_HOST_PORT,
        ConfiguredRole::Client => PILOT_CLIENT_PORT,
    }
}
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| {
            name.trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>()
        })
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "This computer".into())
}
pub fn local_address(peer: Option<SocketAddr>, role: ConfiguredRole) -> Option<SocketAddr> {
    // UDP connect asks the OS which source address it would use. Sends no packet.
    let target = peer.unwrap_or_else(|| SocketAddr::from(([192, 0, 2, 1], 9)));
    let socket = UdpSocket::bind(if target.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })
    .ok()?;
    socket.connect(target).ok()?;
    Some(SocketAddr::new(socket.local_addr().ok()?.ip(), port(role)))
}
#[derive(Default, Clone)]
pub struct Details {
    pub name: String,
    pub address: String,
    pub certificate: String,
}
impl Details {
    pub fn encode(&self) -> String {
        format!(
            "Name: {}\nAddress: {}\nPublic key: {}",
            self.name, self.address, self.certificate
        )
    }
    pub fn parse(text: &str, role: ConfiguredRole) -> Result<Self> {
        if text.len() > 16 * 1024 {
            return Err("Connection details are too long".into());
        }
        let mut parsed = Self::default();
        for line in text.trim().lines() {
            let (key, value) = line
                .split_once(':')
                .ok_or("Copy the full three-line block from the other computer")?;
            let field = match key.trim() {
                "Name" => &mut parsed.name,
                "Address" => &mut parsed.address,
                "Public key" => &mut parsed.certificate,
                _ => return Err("Unrecognized connection detail".into()),
            };
            if !field.is_empty() || value.trim().is_empty() {
                return Err("Empty or duplicate connection detail".into());
            }
            *field = value.trim().to_string();
        }
        parsed.connection(role)?;
        Ok(parsed)
    }
    pub fn connection(&self, role: ConfiguredRole) -> Result<PeerSettings> {
        let name = self.name.trim();
        if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
            return Err("Enter a device name of 1–64 bytes".into());
        }
        let addr = self.address.trim();
        let endpoint = addr
            .parse::<SocketAddr>()
            .or_else(|_| {
                addr.parse::<IpAddr>()
                    .map(|ip| SocketAddr::new(ip, port(role)))
            })
            .map_err(|_| "Enter the other device’s IP address, optionally followed by a port.")?;
        let peer = PeerSettings {
            endpoint,
            certificate_der_base64: self.certificate.split_whitespace().collect(),
        };
        peer.validate()?;
        Ok(peer)
    }
    pub fn fields(
        &mut self,
        ui: &mut egui::Ui,
        role: ConfiguredRole,
        error: &mut Option<String>,
    ) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.strong("Peer connection details");
            if ui.button("Paste details").clicked() {
                match arboard::Clipboard::new()
                    .and_then(|mut c| c.get_text())
                    .map_err(|e| e.to_string())
                    .and_then(|text| Self::parse(&text, role).map_err(|e| e.to_string()))
                {
                    Ok(details) => {
                        *self = details;
                        *error = None;
                        changed = true;
                    }
                    Err(detail) => *error = Some(format!("Could not fill the fields: {detail}")),
                }
            }
        });
        for (label, field) in [
            ("Device name", &mut self.name),
            ("IP and port", &mut self.address),
        ] {
            ui.small(label);
            changed |= ui
                .add(egui::TextEdit::singleline(field).desired_width(f32::INFINITY))
                .changed();
        }
        ui.small("Public key");
        changed |= egui::ScrollArea::vertical()
            .id_salt("peer_certificate")
            .max_height(54.)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.certificate)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                )
                .changed()
            })
            .inner;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pasted_details_use_the_same_certificate_checks_as_manual_entry() {
        let temp = tempfile::tempdir().unwrap();
        let identity = temp.path().join("peer");
        yalis_service::prepare_pilot_identity(&identity).unwrap();
        let details = Details {
            name: "Office PC".into(),
            address: "192.0.2.7".into(),
            certificate: yalis_service::pilot_public_identity(&identity).unwrap(),
        };
        let pasted = Details::parse(
            &details.encode().replace('\n', "\r\n"),
            ConfiguredRole::Host,
        )
        .unwrap();
        assert_eq!(
            pasted
                .connection(ConfiguredRole::Host)
                .unwrap()
                .endpoint
                .port(),
            PILOT_HOST_PORT
        );
        assert_eq!(
            details
                .connection(ConfiguredRole::Client)
                .unwrap()
                .endpoint
                .port(),
            PILOT_CLIENT_PORT
        );
        assert!(
            Details::parse(&(details.encode() + "\nName: extra"), ConfiguredRole::Host).is_err()
        );
        assert!(
            Details::parse(
                &details.encode().replace(&details.certificate, "invalid"),
                ConfiguredRole::Host
            )
            .is_err()
        );
    }
}
