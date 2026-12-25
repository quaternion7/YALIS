//! Windows Client microphone bridge. The app writes to the cable's render
//! endpoint. Recording applications read the other end. No default fallback.
use super::{Device, Route, View};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Cable {
    pub render: String,
    pub label: String,
    pub recording: String,
    pub mixer: bool,
}

pub(super) fn discover(devices: &[Device], parent: impl Fn(&str) -> Option<String>) -> Vec<Cable> {
    let mut pairs = vec![];
    for render in devices.iter().filter(|d| d.direction == "output") {
        let name = render.name.to_ascii_lowercase();
        let Some((port, driver)) = name.split_once(" (") else {
            continue;
        };
        let mixer = port.starts_with("voicemeeter ") && driver.starts_with("vb-audio voicemeeter ");
        let direct = port.starts_with("cable")
            && driver.starts_with("vb-audio ")
            && driver.contains("cable");
        if !(mixer || direct) || !port.ends_with(" input") {
            continue;
        }
        let Some(node) = parent(&render.id).filter(|p| p.starts_with(r"ROOT\MEDIA\")) else {
            continue;
        };
        let target = name.replacen(" input (", " output (", 1);
        let mut matches = devices.iter().filter(|d| {
            d.direction == "input"
                && d.name.eq_ignore_ascii_case(&target)
                && parent(&d.id).as_ref() == Some(&node)
        });
        if let Some(recording) = matches.next()
            && matches.next().is_none()
        {
            pairs.push(Cable {
                render: render.id.clone(),
                label: render.name.clone(),
                recording: recording.name.clone(),
                mixer,
            });
        }
    }
    pairs.sort_by_key(|c| (c.mixer, c.label.clone()));
    pairs
}

// On Windows Clients only, Route.input pins the microphone cable's render ID.
// Never let the desktop loopback send a received microphone back to its Host.
pub(super) fn resolve(saved: &Route, view: &View) -> (Route, Option<String>) {
    let playback = Route {
        receive: saved.send,
        output: saved.output.clone(),
        ..Route::default()
    };
    let (resolved, mut waiting) = view.active.resolve(&playback, &view.defaults);
    let mut route = Route {
        send: resolved.receive,
        output: resolved.output,
        input: saved.input.clone(),
        receive: false,
    };
    if saved.receive {
        let issue = match route.input.as_ref() {
            Some(id) if view.cables.iter().any(|c| c.render == *id) => {
                if route.send && route.output.as_ref() == Some(id) {
                    Some("Choose a different capture output to avoid microphone feedback")
                } else {
                    route.receive = true;
                    None
                }
            }
            _ => Some("Waiting for the selected virtual microphone cable"),
        };
        if let Some(issue) = issue {
            waiting = Some(waiting.map_or_else(|| issue.to_owned(), |s| format!("{s}. {issue}")));
        }
    }
    (route, waiting)
}

#[cfg(windows)]
pub(super) fn select(ui: &mut super::egui::Ui, route: &mut Route, view: &View) -> (bool, bool) {
    use super::egui;
    let mut changed = false;
    // Preselect a single direct cable only for first use. Never substitute a
    // different device on reconnect, or start a mixer without a user choice.
    if route.input.is_none() && !route.receive {
        let mut direct = view.cables.iter().filter(|c| !c.mixer);
        if let Some(c) = direct.next()
            && direct.next().is_none()
        {
            route.input = Some(c.render.clone());
        }
    }
    let selected = |route: &Route| {
        view.cables
            .iter()
            .find(|c| route.input.as_ref() == Some(&c.render))
    };
    if !view.cables.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.small("Microphone route");
            egui::ComboBox::from_id_salt("mic_cable")
                .width(ui.available_width().clamp(110., 290.))
                .selected_text(selected(route).map_or(
                    if route.input.is_some() {
                        "Cable unavailable"
                    } else {
                        "Select a cable"
                    },
                    |c| c.label.as_str(),
                ))
                .show_ui(ui, |ui| {
                    for cable in &view.cables {
                        changed |= ui
                            .selectable_value(
                                &mut route.input,
                                Some(cable.render.clone()),
                                &cable.label,
                            )
                            .changed();
                    }
                });
        });
    }
    if let Some(c) = selected(route) {
        if c.mixer {
            ui.small("Route this strip to the matching recording bus in VoiceMeeter. Turn off speaker monitoring.");
        }
        ui.small(format!(
            "In your call or recording app, choose {} as the microphone.",
            c.recording
        ));
        (changed, true)
    } else {
        if !view.inventory_loading {
            ui.small(if route.input.is_some() {
                "The saved microphone cable is unavailable."
            } else if view.cables.is_empty() {
                "No compatible virtual cable found."
            } else {
                "Select a route to receive the Host microphone."
            });
            ui.collapsing("Set up a virtual microphone", |ui| {
                ui.hyperlink_to("Get VB-CABLE from VB-Audio", "https://vb-audio.com/Cable/");
                ui.small("Install it separately, restart Windows, then refresh audio devices. Use CABLE Input here and CABLE Output in your recording app. Keep your regular speakers as the capture output.");
            });
        }
        (changed, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> View {
        let mut v = View::default();
        for (id, name, direction) in [
            ("headset", "Speakers", "output"),
            ("cable", "CABLE Input (VB-Audio Virtual Cable)", "output"),
            ("record", "CABLE Output (VB-Audio Virtual Cable)", "input"),
            (
                "mix",
                "VoiceMeeter Aux Input (VB-Audio VoiceMeeter AUX VAIO)",
                "output",
            ),
            (
                "bus",
                "VoiceMeeter Aux Output (VB-Audio VoiceMeeter AUX VAIO)",
                "input",
            ),
        ] {
            v.devices.push(Device {
                id: id.into(),
                name: name.into(),
                direction: direction.into(),
            });
        }
        v.defaults.push(v.devices[0].clone());
        v.active =
            super::super::endpoints::Active::scan(&v.devices, &[], &mut Default::default(), |_| {
                None
            });
        v.cables = discover(&v.devices, |_| Some(r"ROOT\MEDIA\0001".into()));
        v
    }
    #[test]
    fn only_known_complete_virtual_pairs_are_choices() {
        let mut v = fixture();
        assert_eq!(v.cables.len(), 2);
        assert!(!v.cables[0].mixer && v.cables[1].mixer);
        assert!(discover(&v.devices, |_| Some("USB".into())).is_empty());
        assert!(discover(&v.devices, |id| Some(format!(r"ROOT\MEDIA\{id}"))).is_empty());
        v.devices.retain(|d| d.direction == "output");
        assert!(discover(&v.devices, |_| Some(r"ROOT\MEDIA\0001".into())).is_empty());
    }
    #[test]
    fn loss_and_feedback_stop_only_the_mic_until_the_pinned_pair_returns() {
        let mut v = fixture();
        let mut saved = Route {
            send: true,
            receive: true,
            input: Some("cable".into()),
            output: None,
        };
        assert!(resolve(&saved, &v).0.receive);
        let cable = v.cables.remove(0);
        let (r, msg) = resolve(&saved, &v);
        assert!(r.send && !r.receive && msg.is_some());
        v.cables.push(cable);
        assert!(resolve(&saved, &v).0.receive);
        v.defaults[0] = v.devices[1].clone();
        let (r, msg) = resolve(&saved, &v);
        assert!(r.send && !r.receive && msg.unwrap().contains("feedback"));
        saved.input = Some("headset".into());
        assert!(!resolve(&saved, &v).0.receive);
        saved.input = None;
        assert!(!resolve(&saved, &v).0.receive);
    }
}
