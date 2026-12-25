//! Match a returning USB endpoint only to the physical interface selected locally.
use super::{Device, Route};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Bindings(BTreeMap<String, String>);

#[derive(Clone, Default)]
pub(super) struct Active {
    // (saved selection, direction) -> currently usable endpoint ID
    ids: BTreeMap<(String, String), String>,
}

impl Active {
    pub fn scan(
        devices: &[Device],
        selections: &[(String, String)],
        bindings: &mut Bindings,
        usb_parent: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut active = Self::default();
        bindings
            .0
            .retain(|id, _| selections.iter().any(|(key, _)| key == id));
        let mut parents = BTreeMap::<(&str, &str), Vec<&str>>::new();
        let hardware: Vec<_> = devices.iter().map(|d| usb_parent(&d.id)).collect();
        for (d, parent) in devices.iter().zip(&hardware) {
            if let Some(parent) = parent {
                parents
                    .entry((&d.direction, parent))
                    .or_default()
                    .push(&d.id);
            }
        }
        for d in devices {
            active
                .ids
                .insert((d.id.clone(), d.direction.clone()), d.id.clone());
        }
        for (saved, direction) in selections {
            let current = if let Some(index) = devices
                .iter()
                .position(|d| d.id == *saved && d.direction == *direction)
            {
                // A USB interface may expose multiple capture/playback endpoints.
                // Learn only a one-to-one association, even before removal.
                if let Some(parent) = &hardware[index] {
                    if parents[&(direction.as_str(), parent.as_str())].len() == 1 {
                        bindings.0.insert(saved.clone(), parent.clone());
                    } else {
                        bindings.0.remove(saved);
                    }
                }
                Some(saved.as_str())
            } else {
                let matches = bindings
                    .0
                    .get(saved)
                    .and_then(|parent| parents.get(&(direction.as_str(), parent.as_str())));
                match matches.map(Vec::as_slice) {
                    Some([only]) => Some(*only),
                    Some(_) => {
                        // Once indistinguishable siblings appear, losing one
                        // cannot establish which one was originally selected.
                        bindings.0.remove(saved);
                        None
                    }
                    None => None,
                }
            };
            if let Some(id) = current {
                active
                    .ids
                    .insert((saved.clone(), direction.clone()), id.into());
            }
        }
        active
    }

    pub fn resolve(&self, route: &Route, defaults: &[Device]) -> (Route, Option<String>) {
        let mut effective = route.clone();
        let mut waiting = Vec::new();
        for (enabled, selected, direction, label) in [
            (
                &mut effective.send,
                &mut effective.input,
                "input",
                "microphone",
            ),
            (
                &mut effective.receive,
                &mut effective.output,
                "output",
                "output",
            ),
        ] {
            if !*enabled {
                continue;
            }
            let current = match selected.as_ref() {
                Some(id) => self.ids.get(&(id.clone(), direction.into())).cloned(),
                None => defaults
                    .iter()
                    .find(|d| d.direction == direction)
                    .map(|d| d.id.clone()),
            };
            if current.is_none() {
                *enabled = false;
                waiting.push(label);
            } else {
                *selected = current;
            }
        }
        let message = (!waiting.is_empty())
            .then(|| format!("Waiting for audio {} to reconnect", waiting.join(" and ")));
        (effective, message)
    }

    pub fn aliases(&self) -> BTreeMap<String, String> {
        self.ids
            .iter()
            .filter(|((saved, _), id)| saved != *id)
            .map(|((saved, _), id)| (saved.clone(), id.clone()))
            .collect()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn device_parent(id: &str) -> Option<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Device_IDW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
        MAX_DEVICE_ID_LEN,
    };
    let endpoint = id.strip_prefix("wasapi:")?;
    let instance: Vec<_> = format!(r"SWD\MMDEVAPI\{endpoint}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let (mut node, mut parent) = (0, 0);
    let mut name = [0u16; MAX_DEVICE_ID_LEN as usize];
    // SAFETY: The input is NUL-terminated, and all three output buffers are
    // valid for the indicated sizes for the duration of these synchronous calls.
    unsafe {
        if CM_Locate_DevNodeW(&mut node, instance.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS
            || CM_Get_Parent(&mut parent, node, 0) != CR_SUCCESS
            || CM_Get_Device_IDW(parent, name.as_mut_ptr(), MAX_DEVICE_ID_LEN, 0) != CR_SUCCESS
        {
            return None;
        }
    }
    let parent = String::from_utf16(&name[..name.iter().position(|c| *c == 0)?])
        .ok()?
        .to_ascii_uppercase();
    Some(parent)
}

#[cfg(windows)]
pub(super) fn usb_parent(id: &str) -> Option<String> {
    device_parent(id).filter(|p| p.starts_with(r"USB\VID_"))
}

#[cfg(windows)]
pub(super) fn inventory(
    stop: std::sync::Arc<super::AtomicBool>,
    view: std::sync::Arc<super::Mutex<super::View>>,
) {
    use super::*;
    #[derive(Deserialize)]
    struct Entry {
        #[serde(flatten)]
        device: Device,
        default: bool,
    }
    let path = root().join("usb-endpoints.json");
    let mut bindings: Bindings = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut previous = None;
    let mut next = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let changed = std::fs::metadata(root().join("refresh"))
            .and_then(|m| m.modified())
            .ok();
        let manual = changed.is_some() && changed != previous;
        if manual || Instant::now() >= next {
            previous = changed;
            if let Ok(routes) = inventory_routes()
                && (manual || routes.iter().any(Route::enabled))
            {
                if manual {
                    view.lock().unwrap().inventory_loading = true;
                }
                match query_devices::<Entry>("endpoints", &stop) {
                    Ok(entries) => {
                        let defaults = entries
                            .iter()
                            .filter(|e| e.default)
                            .map(|e| e.device.clone())
                            .collect();
                        let devices: Vec<_> = entries.into_iter().map(|e| e.device).collect();
                        let cables = cable::discover(&devices, device_parent);
                        let mut selections = Vec::new();
                        for route in &routes {
                            for (id, direction) in
                                [(&route.input, "input"), (&route.output, "output")]
                            {
                                if let Some(id) = id {
                                    selections.push((id.clone(), direction.into()));
                                }
                            }
                        }
                        let mut updated = bindings.clone();
                        let active = Active::scan(&devices, &selections, &mut updated, usb_parent);
                        let result = if updated != bindings {
                            super::write_json(&path, &updated).map(|()| bindings = updated)
                        } else {
                            Ok(())
                        };
                        let mut v = view.lock().unwrap();
                        v.aliases = active.aliases();
                        v.active = active;
                        v.devices = devices;
                        v.cables = cables;
                        v.defaults = defaults;
                        v.inventory_error = result.err().map(|e| e.to_string());
                    }
                    Err(e) => {
                        let mut v = view.lock().unwrap();
                        v.cables.clear();
                        v.inventory_error = Some(e.to_string());
                    }
                }
                view.lock().unwrap().inventory_loading = false;
            }
            next = Instant::now() + Duration::from_secs(3);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn device(id: &str, direction: &str) -> Device {
        Device {
            id: id.into(),
            direction: direction.into(),
            name: "Same USB headset".into(),
        }
    }
    #[test]
    fn removal_and_return_rebind_only_the_unique_selected_usb_interface() {
        let selected = vec![
            ("old".into(), "output".into()),
            ("mic".into(), "input".into()),
        ];
        let route = Route {
            send: true,
            receive: true,
            input: Some("mic".into()),
            output: Some("old".into()),
        };
        let mut history = Bindings::default();
        let parent = |id: &str| Some(if id == "other" { "usb-b" } else { "usb-a" }.to_owned());
        Active::scan(
            &[device("old", "output"), device("mic", "input")],
            &selected,
            &mut history,
            parent,
        );
        let mut history = serde_json::from_slice(&serde_json::to_vec(&history).unwrap()).unwrap();
        let missing = Active::scan(
            &[device("other", "output"), device("mic", "input")],
            &selected,
            &mut history,
            parent,
        );
        let (effective, wait) = missing.resolve(&route, &[device("other", "output")]);
        assert!(effective.send && !effective.receive && wait.is_some());
        let only_speakers = Active::scan(
            &[device("new", "output"), device("other", "input")],
            &selected,
            &mut history,
            parent,
        );
        let (effective, wait) = only_speakers.resolve(&route, &[device("other", "input")]);
        assert!(effective.receive && !effective.send && wait.is_some());
        let restored = Active::scan(
            &[device("new", "output"), device("mic", "input")],
            &selected,
            &mut history,
            parent,
        );
        let (effective, wait) = restored.resolve(&route, &[]);
        assert!(effective.send && effective.receive && wait.is_none());
        assert_eq!(effective.output.as_deref(), Some("new"));
        assert_eq!(restored.aliases()["old"], "new");
        let ambiguous = Active::scan(
            &[device("new", "output"), device("second", "output")],
            &selected,
            &mut history,
            parent,
        );
        assert!(!ambiguous.resolve(&route, &[]).0.receive);
        let ambiguous_sibling = Active::scan(
            &[device("second", "output")],
            &selected,
            &mut history,
            parent,
        );
        assert!(!ambiguous_sibling.resolve(&route, &[]).0.receive);
        let exact = Active::scan(
            &[device("old", "output"), device("second", "output")],
            &selected,
            &mut history,
            parent,
        );
        assert!(exact.resolve(&route, &[]).0.receive);
        let only_sibling = Active::scan(
            &[device("second", "output")],
            &selected,
            &mut history,
            parent,
        );
        assert!(!only_sibling.resolve(&route, &[]).0.receive);
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "Requires the active endpoint IDs of one duplex USB interface"]
    fn native_usb_endpoint_return() {
        let input = std::env::var("YALIS_TEST_USB_INPUT").unwrap();
        let output = std::env::var("YALIS_TEST_USB_OUTPUT").unwrap();
        let parent = usb_parent(&input).expect("USB capture interface");
        assert_eq!(usb_parent(&output).as_ref(), Some(&parent));
        let old = Route {
            send: true,
            receive: true,
            input: Some("old-capture".into()),
            output: Some("old-playback".into()),
        };
        let selections = vec![
            ("old-capture".into(), "input".into()),
            ("old-playback".into(), "output".into()),
        ];
        let mut bindings = Bindings::default();
        Active::scan(
            &[
                device("old-capture", "input"),
                device("old-playback", "output"),
            ],
            &selections,
            &mut bindings,
            |_| Some(parent.clone()),
        );
        let absent = Active::scan(&[], &selections, &mut bindings, usb_parent);
        assert!(!absent.resolve(&old, &[]).0.enabled());
        let returned = Active::scan(
            &[device(&input, "input"), device(&output, "output")],
            &selections,
            &mut bindings,
            usb_parent,
        );
        let (bound, wait) = returned.resolve(&old, &[]);
        assert!(bound.send && bound.receive && wait.is_none());
        assert_eq!(bound.input, Some(input));
        assert_eq!(bound.output, Some(output));
    }
}
