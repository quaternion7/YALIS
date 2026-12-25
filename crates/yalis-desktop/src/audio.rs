//! Optional user-session audio controller. It cannot stop/restart input sharing.
use crate::preferences;
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
    time::{Duration, Instant},
};
use yalis_audio::app::{Device, Run, Settings};
use yalis_service::{
    AudioOffer, AudioPoll, ConfiguredRole, DesktopRequest, DesktopStatus, EventLog,
    desktop_request,
    multi_peer::{PeerId, TrustedPeer},
};
#[cfg(any(windows, test))]
mod cable;
mod controller;
#[cfg(any(windows, test))]
mod endpoints;
mod settings;
use controller::supervise;
#[cfg(windows)]
use endpoints::inventory;
use settings::{Levels, Preferences, Route};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct View {
    platforms: BTreeMap<String, yalis_service::DesktopPlatform>,
    shared_clients: BTreeMap<String, yalis_service::DeviceMedia>,
    inventory_loading: bool,
    devices: Vec<Device>,
    defaults: Vec<Device>,
    aliases: BTreeMap<String, String>,
    #[cfg(any(windows, test))]
    cables: Vec<cable::Cable>,
    #[cfg(any(windows, test))]
    #[serde(skip)]
    active: endpoints::Active,
    inventory_error: Option<String>,
    phase: String,
    error: Option<String>,
    peer: Option<String>,
    send: bool,
    receive: bool,
    available_peers: Vec<String>,
    routes: BTreeMap<String, PeerView>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct PeerView {
    client_output_ms: Option<u32>,
    host_microphone_ms: Option<u32>,
    phase: String,
    error: Option<String>,
    send: bool,
    receive: bool,
}
fn root() -> PathBuf {
    preferences::path().parent().unwrap().join("audio")
}
fn read_legacy() -> io::Result<Settings> {
    let path = root().join("preferences.json");
    match std::fs::read(path) {
        Ok(bytes) => {
            let s: Settings = serde_json::from_slice(&bytes)?;
            s.validate()?;
            Ok(s)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e),
    }
}
fn reverse_preferences() -> io::Result<Preferences> {
    match std::fs::read(root().join("reverse-peers.json")) {
        Ok(data) => {
            let p: Preferences = serde_json::from_slice(&data)?;
            p.validate()?;
            Ok(p)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Preferences::default()),
        Err(e) => Err(e),
    }
}
fn inventory_routes() -> io::Result<Vec<Route>> {
    let mut routes: Vec<_> = read_preferences(None)?.peers.into_values().collect();
    routes.extend(reverse_preferences()?.peers.into_values());
    Ok(routes)
}
fn read_preferences(status: Option<&DesktopStatus>) -> io::Result<Preferences> {
    // The same peer certificate may be trusted in both roles. A speaker
    // sharing preference must never turn into microphone consent.
    let reverse =
        status.is_some_and(|s| (s.settings.role == ConfiguredRole::Host) != cfg!(windows));
    if reverse {
        return reverse_preferences();
    }
    let path = root().join("peers.json");
    let mut prefs: Preferences = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let Some(status) = status.filter(|s| s.multi.is_some()) else {
                return Ok(Preferences::default());
            };
            let _lock = preferences_lock()?;
            // The controller and renderer can initialize together. Never replace
            // an explicit edit with a migration calculated before it.
            match std::fs::read(&path) {
                Ok(bytes) => serde_json::from_slice(&bytes)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let migrated = Preferences::migrate(
                        read_legacy()?,
                        trusted_peers(status),
                        status.settings.role,
                    );
                    migrated.validate()?;
                    write_json(&path, &migrated)?;
                    migrated
                }
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    };
    prefs.validate()?;
    if let Some(status) = status {
        prefs.respect_legacy(&read_legacy()?, trusted_peers(status), status.settings.role);
    }
    Ok(prefs)
}
fn read_levels() -> io::Result<Levels> {
    match std::fs::read(root().join("levels.json")) {
        Ok(bytes) => {
            let levels: Levels = serde_json::from_slice(&bytes)?;
            levels.validate()?;
            Ok(levels)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Levels::default()),
        Err(error) => Err(error),
    }
}
fn level_profile(host: bool, id: PeerId) -> PathBuf {
    if host {
        root().join("routes").join(id.to_string())
    } else {
        root()
    }
}
fn write_level(profile: &Path, percent: u8) -> io::Result<()> {
    let path = profile.join(yalis_audio::level::FILE);
    let value = yalis_audio::level::Level { percent };
    if yalis_audio::level::Level::read(&path) == Some(value) {
        return Ok(());
    }
    std::fs::create_dir_all(profile)?;
    write_json(&path, &value)
}
fn preferences_lock() -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root().join("preferences.lock"))?;
    file.try_lock()?;
    Ok(file)
}
fn trusted_peers(status: &DesktopStatus) -> &[TrustedPeer] {
    status
        .multi
        .as_ref()
        .map(|m| m.settings.peers.as_slice())
        .unwrap_or_default()
}
fn executable() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .unwrap()
        .join(if cfg!(windows) {
            "yalis-audio-worker.exe"
        } else {
            "yalis-audio-worker"
        }))
}
fn command() -> io::Result<Command> {
    #[allow(unused_mut)]
    let mut c = Command::new(executable()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    Ok(c)
}
fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut f = atomic_write_file::AtomicWriteFile::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(&serde_json::to_vec(value)?)?;
    f.write_all(b"\n")?;
    f.commit()
}
pub struct Agent {
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
}
impl Agent {
    pub fn start(directory: PathBuf, log: Option<EventLog>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ended = stop.clone();
        let task = std::thread::spawn(move || {
            if let Err(e) = supervise(directory, ended)
                && let Some(log) = log
            {
                log.event("audio_controller_failed", e.to_string());
            }
        });
        Self {
            stop,
            task: Some(task),
        }
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.task.take() {
            let _ = t.join();
        }
    }
}
type RouteTiming = Arc<Mutex<Option<(Instant, Option<u32>, Option<u32>)>>>;
struct Running {
    timing: RouteTiming,
    #[cfg(windows)]
    _job: crate::supervisor_windows::AudioJob,
    child: Child,
    signature: String,
    port: Arc<AtomicU16>,
    ready: Arc<AtomicBool>,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.child.stdin.take();
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn launch(config: &Run, signature: String, log: EventLog, peer: PeerId) -> io::Result<Running> {
    let path = config.profile.join("session.json");
    write_json(&path, config)?;
    let mut child = command()?
        .arg("--run")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(windows)]
    let job = match crate::supervisor_windows::AudioJob::attach(&child) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    if let Err(e) = child
        .stdin
        .as_mut()
        .ok_or_else(|| io::Error::other("Missing audio lifetime pipe"))?
        .write_all(b"A")
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Audio diagnostic pipe unavailable"))?;
    let port = Arc::new(AtomicU16::new(0));
    let published = port.clone();
    let ready = Arc::new(AtomicBool::new(false));
    let streaming = ready.clone();
    let timing = RouteTiming::default();
    let readings = timing.clone();
    let worker_pid = child.id();
    std::thread::spawn(move || {
        for line in io::BufReader::new(stderr).lines().map_while(Result::ok) {
            if line.len() > 16 * 1024 {
                break;
            }
            if let Ok(mut event) = serde_json::from_str::<serde_json::Value>(&line) {
                match event["event"].as_str() {
                    Some("audio_waiting") => {
                        if let Some(p) = event["port"].as_u64().filter(|p| *p <= 65535) {
                            published.store(p as u16, Ordering::Release);
                        }
                    }
                    Some("audio_timing") => {
                        let ms =
                            |key: &str| event[key].as_u64().and_then(|v| u32::try_from(v).ok());
                        *readings.lock().unwrap() = Some((
                            Instant::now(),
                            ms("client_output_ms"),
                            ms("host_microphone_ms"),
                        ));
                    }
                    Some("audio_media_ready") => streaming.store(true, Ordering::Release),
                    _ => (),
                }
                event["worker_pid"] = worker_pid.into();
                event["peer_id"] = peer.to_string().into();
                log.event("audio_worker", event.to_string());
            } else {
                log.event(
                    "audio_worker_stderr",
                    line.chars().take(512).collect::<String>(),
                );
            }
        }
        streaming.store(false, Ordering::Release);
    });
    Ok(Running {
        timing,
        #[cfg(windows)]
        _job: job,
        child,
        signature,
        port,
        ready,
    })
}
fn query_devices<T: serde::de::DeserializeOwned>(
    mode: &str,
    stop: &AtomicBool,
) -> io::Result<Vec<T>> {
    let mut child = command()?
        .arg(mode)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().unwrap();
    let read = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output
            .take(128 * 1024)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let until = Instant::now() + Duration::from_secs(25);
    let success = loop {
        if let Some(status) = child.try_wait()? {
            break status.success();
        }
        if stop.load(Ordering::Acquire) || Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let bytes = read
        .join()
        .map_err(|_| io::Error::other("Audio inventory worker stopped"))??;
    if !success {
        return Err(io::Error::other(
            "Audio device list unavailable; click Refresh devices to retry",
        ));
    }
    String::from_utf8_lossy(&bytes)
        .lines()
        .map(|l| serde_json::from_str(l).map_err(io::Error::other))
        .collect()
}
#[cfg(not(windows))]
fn inventory(stop: Arc<AtomicBool>, view: Arc<Mutex<View>>) {
    let mut previous = None;
    let mut next_defaults = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let changed = std::fs::metadata(root().join("refresh"))
            .and_then(|m| m.modified())
            .ok();
        if changed.is_some() && changed != previous {
            previous = changed;
            view.lock().unwrap().inventory_loading = true;
            let result = query_devices("devices", &stop);
            let mut v = view.lock().unwrap();
            v.inventory_loading = false;
            match result {
                Ok(d) => {
                    v.devices = d;
                    v.inventory_error = None;
                }
                Err(e) => v.inventory_error = Some(e.to_string()),
            }
        }
        if Instant::now() >= next_defaults {
            let needed = inventory_routes()
                .unwrap_or_default()
                .iter()
                .any(|r| r.enabled() && (r.input.is_none() || r.output.is_none()));
            if needed {
                // Retain known endpoints across transient metadata stalls.
                if let Ok(defaults) = query_devices("defaults", &stop) {
                    view.lock().unwrap().defaults = defaults;
                }
            } else {
                view.lock().unwrap().defaults.clear();
            }
            next_defaults = Instant::now() + Duration::from_secs(2);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
#[cfg(target_os = "linux")]
struct PulseMic(Vec<String>);
#[cfg(target_os = "linux")]
impl PulseMic {
    fn defaults() -> io::Result<(String, String)> {
        Ok((
            pulse(&["get-default-sink"])?,
            pulse(&["get-default-source"])?,
        ))
    }
    fn present(&self) -> io::Result<bool> {
        let modules = owned_module_ids(&pulse(&["list", "short", "modules"])?);
        Ok(self.0.len() == 2 && self.0.iter().all(|id| modules.contains(id)))
    }
    fn remove_owned() -> io::Result<Option<(String, String)>> {
        let existing = pulse(&["list", "short", "modules"])?;
        let ids = owned_module_ids(&existing);
        // Preserve the real default before our own source disappears. A later
        // get-default-source query sees the temporary fallback without it.
        let before = if ids.is_empty() {
            None
        } else {
            Some(Self::defaults()?)
        };
        for id in ids.iter().rev() {
            pulse(&["unload-module", id])?;
        }
        Ok(before)
    }
    fn new(log: &EventLog, baseline: Option<&(String, String)>) -> io::Result<Self> {
        let before = match baseline {
            Some(value) => value.clone(),
            None => Self::defaults()?,
        };
        // WirePlumber restores explicitly configured defaults when a virtual
        // source returns. Reading that preference never changes OS routing.
        let configured_source = audio_command("pw-metadata", &["-n", "default"])
            .ok()
            .and_then(|text| configured_source(&text));
        let _ = Self::remove_owned()?;
        let mut owner = Self(Vec::new());
        owner.0.push(pulse(&["load-module","module-null-sink","sink_name=yalis_audio_mic_sink","rate=48000","channels=1","sink_properties='device.description=\"YALIS Host Microphone Sink\" priority.session=0 yalis.audio.owner=yalis'"])?);
        owner.0.push(pulse(&["load-module","module-remap-source","master=yalis_audio_mic_sink.monitor","source_name=yalis_host_microphone","channels=1","remix=no","source_properties='device.description=\"YALIS Host Microphone\" priority.session=0 yalis.audio.owner=yalis'"])?);
        let after = Self::defaults()?;
        let restored_fallback = before.0 == after.0
            && before.1 != after.1
            && after.1 == "yalis_host_microphone"
            && configured_source.as_deref().is_some_and(|configured| {
                configured != after.1 && wireplumber_restored(configured, &after.1)
            });
        if !restored_fallback && !defaults_preserved(&before, &after, configured_source.as_deref())
        {
            log.event("audio_default_change_rejected", serde_json::json!({"before":before,"after":after,"configured_source":configured_source}).to_string());
            return Err(io::Error::other(
                "Audio server changed defaults; virtual microphone disabled",
            ));
        }
        if before.1 != after.1 {
            log.event(
                "audio_default_source_restored",
                "Audio server restored a saved YALIS microphone preference",
            );
        }
        Ok(owner)
    }
}
#[cfg(target_os = "linux")]
fn configured_source(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line
            .strip_prefix("update: id:0 key:'default.configured.audio.source' value:'")?
            .rsplit_once("' type:")?
            .0;
        serde_json::from_str::<serde_json::Value>(value)
            .ok()?
            .get("name")?
            .as_str()
            .map(str::to_string)
    })
}
// WirePlumber prefers the first available previously selected source when
// the configured one is unplugged. Verify that choice without writing metadata.
#[cfg(target_os = "linux")]
fn wireplumber_restored(configured: &str, selected: &str) -> bool {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")));
    let Some(history) =
        state.and_then(|p| std::fs::read_to_string(p.join("wireplumber/default-nodes")).ok())
    else {
        return false;
    };
    pulse(&["list", "short", "sources"]).is_ok_and(|sources| {
        first_available_saved_source(&history, configured, &sources) == Some(selected)
    })
}

#[cfg(target_os = "linux")]
fn first_available_saved_source<'a>(
    history: &'a str,
    configured: &str,
    sources: &str,
) -> Option<&'a str> {
    let mut lines = history
        .lines()
        .skip_while(|line| line.trim() != "[default-nodes]");
    lines.next()?;
    let entries: BTreeMap<_, _> = lines
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .collect();
    let key = "default.configured.audio.source";
    let primary = *entries.get(key)?;
    if primary != configured {
        return None;
    }
    let available = |name: &str| {
        sources
            .lines()
            .any(|line| line.split('\t').nth(1) == Some(name))
    };
    if available(primary) {
        return Some(primary);
    }
    for i in 0..entries.len() {
        let name = *entries.get(format!("{key}.{i}").as_str())?;
        if available(name) {
            return Some(name);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn defaults_preserved(
    before: &(String, String),
    after: &(String, String),
    configured_source: Option<&str>,
) -> bool {
    before.0 == after.0
        && (before.1 == after.1
            || (after.1 == "yalis_host_microphone"
                && configured_source == Some("yalis_host_microphone")))
}
#[cfg(target_os = "linux")]
impl Drop for PulseMic {
    fn drop(&mut self) {
        if let Ok(text) = pulse(&["list", "short", "modules"]) {
            let owned = owned_module_ids(&text);
            for id in self.0.iter().rev() {
                if owned.contains(id) {
                    let _ = pulse(&["unload-module", id]);
                }
            }
        }
    }
}
// Some pactl versions omit module IDs from JSON. The short listing retains
// numeric IDs on both PulseAudio and PipeWire, including Pulse compatibility modules.
#[cfg(target_os = "linux")]
fn owned_module_ids(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let id = fields.next()?;
            id.parse::<u32>().ok()?;
            let name = fields.next()?;
            let args = fields.next()?;
            let expected = match name {
                "module-null-sink" => args.contains("sink_name=yalis_audio_mic_sink "),
                "module-remap-source" => args.contains("source_name=yalis_host_microphone "),
                _ => false,
            };
            (expected && args.contains("yalis.audio.owner=yalis")).then(|| id.to_string())
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn only_explicitly_saved_virtual_mic_restore_can_change_reported_default() {
        let metadata = "Found 'default' metadata 41\nupdate: id:0 key:'default.configured.audio.source' value:'{ \"name\": \"yalis_host_microphone\" }' type:'Spa:String:JSON'\n";
        let preference = super::configured_source(metadata).unwrap();
        let before = ("speakers".into(), "built-in-mic".into());
        let restored = ("speakers".into(), "yalis_host_microphone".into());
        assert!(super::defaults_preserved(&before, &before, None));
        // Recreating our own already-default source must compare with the
        // snapshot before teardown, not its temporary hardware fallback.
        assert!(super::defaults_preserved(
            &restored,
            &restored,
            Some("preferred-usb-mic")
        ));
        assert!(super::defaults_preserved(
            &before,
            &restored,
            Some(&preference)
        ));
        assert!(!super::defaults_preserved(&before, &restored, None));
        assert!(!super::defaults_preserved(
            &before,
            &restored,
            Some("built-in-mic")
        ));
        assert!(!super::defaults_preserved(
            &before,
            &("other-speakers".into(), restored.1.clone()),
            Some(&preference)
        ));
        assert!(!super::defaults_preserved(
            &before,
            &(before.0.clone(), "other-mic".into()),
            Some(&preference)
        ));
        assert!(
            super::configured_source(
                &metadata.replace("default.configured.audio.source", "default.audio.source")
            )
            .is_none()
        );
    }
    #[test]
    fn restored_source_must_be_first_available_saved_choice() {
        let history = "[default-nodes]\ndefault.configured.audio.source=headset\ndefault.configured.audio.source.1=yalis_host_microphone\ndefault.configured.audio.source.0=usb\ndefault.configured.audio.source.2=builtin";
        let sources = "44\tbuiltin\tPipeWire\n45\tyalis_host_microphone\tPipeWire";
        let choice =
            |configured, list: &str| super::first_available_saved_source(history, configured, list);
        assert_eq!(choice("headset", sources), Some("yalis_host_microphone"));
        assert_eq!(
            choice("headset", &format!("{sources}\n46\tusb\tPipeWire")),
            Some("usb")
        );
        assert_eq!(
            choice("headset", &format!("{sources}\n47\theadset\tPipeWire")),
            Some("headset")
        );
        assert_eq!(choice("another", sources), None);
        assert_eq!(choice("headset", "44\tunrelated\tPipeWire"), None);
    }
    #[test]
    fn cleanup_ids_ignore_native_and_unmarked_modules() {
        let listing = "1\tlibpipewire-module-rt\t{\n nice.level=-11\n}\n\
            536870917\tmodule-null-sink\tsink_name=yalis_audio_mic_sink rate=48000 yalis.audio.owner=yalis\t\n\
            536870918\tmodule-remap-source\tsource_name=yalis_host_microphone channels=1 yalis.audio.owner=yalis\t\n\
            536870919\tmodule-null-sink\tsink_name=yalis_audio_mic_sink rate=48000\t\n\
            536870920\tmodule-null-sink\tsink_name=other rate=48000 yalis.audio.owner=yalis\t\n\
            invalid\tmodule-null-sink\tsink_name=yalis_audio_mic_sink yalis.audio.owner=yalis\t\n";
        assert_eq!(super::owned_module_ids(listing), ["536870917", "536870918"]);
    }
}
#[cfg(target_os = "linux")]
fn pulse(args: &[&str]) -> io::Result<String> {
    audio_command("pactl", args)
}
#[cfg(target_os = "linux")]
fn audio_command(program: &str, args: &[&str]) -> io::Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        output.take(512 * 1024).read_to_end(&mut b).map(|_| b)
    });
    let until = Instant::now() + Duration::from_secs(5);
    let success = loop {
        if let Some(s) = child.try_wait()? {
            break s.success();
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let out = reader
        .join()
        .map_err(|_| io::Error::other("Audio server query stopped"))??;
    if !success {
        return Err(io::Error::other("YALIS virtual microphone unavailable"));
    }
    Ok(String::from_utf8_lossy(&out).trim().into())
}

#[derive(Default)]
pub struct Ui {
    role: Option<ConfiguredRole>,
    settings: Preferences,
    levels: Levels,
    loaded: bool,
    settings_error: Option<String>,
    view: View,
    next: Option<Instant>,
    requested: bool,
}
impl Ui {
    fn refresh(&mut self, status: &DesktopStatus) {
        if self.role != Some(status.settings.role) {
            *self = Self {
                role: Some(status.settings.role),
                ..Default::default()
            };
        }
        if self.next.is_some_and(|n| Instant::now() < n) {
            return;
        }
        match read_preferences(Some(status)) {
            Ok(p) => {
                self.settings = p;
                self.loaded = true;
                self.settings_error = None;
            }
            Err(e) => self.settings_error = Some(e.to_string()),
        }
        match read_levels() {
            Ok(levels) => self.levels = levels,
            Err(error) => self.settings_error = Some(error.to_string()),
        }
        let path = root().join("status.json");
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(8));
        if fresh
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(view) = serde_json::from_slice(&bytes)
        {
            self.view = view;
        } else {
            self.view.routes.clear();
            self.view.shared_clients.clear();
            self.view.phase.clear();
        }
        self.next = Some(Instant::now() + Duration::from_secs(1));
    }
    pub fn latency(&mut self, status: &DesktopStatus) -> Vec<crate::quality::AudioRoute> {
        if status.phase != "Connected" {
            return Vec::new();
        }
        self.refresh(status);
        let host = status.settings.role == ConfiguredRole::Host;
        trusted_peers(status)
            .iter()
            .filter(|p| {
                !host
                    || status
                        .multi
                        .as_ref()
                        .and_then(|m| m.runtime.as_ref())
                        .is_some_and(|r| {
                            r.peers
                                .iter()
                                .any(|remote| remote.id == p.id && remote.connected)
                        })
            })
            .filter_map(|p| {
                let route = self.view.routes.get(&p.connection.certificate_der_base64)?;
                if route.phase != "Streaming" {
                    return None;
                }
                Some(crate::quality::AudioRoute {
                    id: p.id.to_string(),
                    peer: p.label.clone(),
                    host,
                    output: route.client_output_ms,
                    microphone: route.host_microphone_ms,
                })
            })
            .collect()
    }
    /// Sound and microphone are in host-relative order, independent of focus.
    /// 0 = off, 1 = enabled, 2 = streaming.
    pub fn platform(&self, key: &str) -> Option<&'static str> {
        self.view.platforms.get(key).map(|p| p.label())
    }
    pub fn shared_media(&self, id: &str) -> Option<&yalis_service::DeviceMedia> {
        self.view.shared_clients.get(id)
    }
    pub fn indicators(&mut self, status: Option<&DesktopStatus>, ids: &[PeerId]) -> [u8; 2] {
        let mut result = [0; 2];
        let Some(status) = status else { return result };
        self.refresh(status);
        let host = status.settings.role == ConfiguredRole::Host;
        for peer in trusted_peers(status).iter().filter(|p| ids.contains(&p.id)) {
            let key = &peer.connection.certificate_der_base64;
            let Some(config) = self.settings.peers.get(key) else {
                continue;
            };
            let view = self.view.routes.get(key);
            let online = status.phase == "Connected"
                && (!host
                    || status
                        .multi
                        .as_ref()
                        .and_then(|m| m.runtime.as_ref())
                        .is_some_and(|r| r.peers.iter().any(|p| p.id == peer.id && p.connected)));
            let dirs = if host {
                [
                    (config.receive, view.is_some_and(|r| r.receive)),
                    (config.send, view.is_some_and(|r| r.send)),
                ]
            } else {
                [
                    (config.send, view.is_some_and(|r| r.send)),
                    (config.receive, view.is_some_and(|r| r.receive)),
                ]
            };
            for (slot, (enabled, negotiated)) in result.iter_mut().zip(dirs) {
                if enabled {
                    let active =
                        online && route_phase(&self.view, key, true, negotiated) == "Streaming";
                    *slot = (*slot).max(if active { 2 } else { 1 });
                }
            }
        }
        result
    }
    pub fn peer_ui(&mut self, ui: &mut egui::Ui, status: Option<&DesktopStatus>, id: PeerId) {
        let Some(status) = status else {
            ui.collapsing("Audio", |ui| {
                ui.small("Start the service to configure audio.");
            });
            return;
        };
        self.refresh(status);
        let Some(peer) = trusted_peers(status).iter().find(|p| p.id == id) else {
            ui.collapsing("Audio", |ui| {
                ui.small("Save this device to configure audio.");
            });
            return;
        };
        let host = status.settings.role == ConfiguredRole::Host;
        let key = &peer.connection.certificate_der_base64;
        let mut route = self.settings.peers.get(key).cloned().unwrap_or_default();
        let connected = if host {
            status
                .multi
                .as_ref()
                .and_then(|m| m.runtime.as_ref())
                .is_some_and(|r| r.peers.iter().any(|p| p.id == id && p.connected))
        } else {
            status.phase == "Connected"
        };
        let remote_audio = self.view.available_peers.contains(key);
        let unavailable = connected && !remote_audio && !route.enabled();
        let output = if host { route.receive } else { route.send };
        let mic = if host { route.send } else { route.receive };
        let summary = if unavailable {
            "Unavailable"
        } else {
            match (output, mic) {
                (true, true) => "Output + microphone",
                (true, false) => "Output only",
                (false, true) => "Microphone only",
                _ => "Off",
            }
        };
        let mut changed = false;
        let mut level_changed = false;
        let mut receive_level = self.levels.get(key);
        egui::CollapsingHeader::new(format!("Audio · {summary}"))
            .id_salt(("peer_audio", id.to_string()))
            .show(ui, |ui| {
                if !remote_audio && connected && !route.enabled() {
                    ui.small(
                        "Audio is unavailable on this peer. Its app must support audio sharing.",
                    );
                    return;
                }
                if !self.requested {
                    let _ = std::fs::create_dir_all(root());
                    let _ = std::fs::write(root().join("refresh"), b"refresh\n");
                    self.requested = true;
                }
                let allowed = self.loaded && peer.enabled;
                if self.view.inventory_loading {
                    ui.small("Loading audio devices...");
                }
                if host {
                    ui.horizontal_wrapped(|ui| {
                        changed |= ui
                            .add_enabled(
                                allowed,
                                egui::Checkbox::new(
                                    &mut route.receive,
                                    format!("Receive {} audio", peer.label),
                                ),
                            )
                            .changed();
                        route_status(
                            ui,
                            &self.view,
                            key,
                            route.receive,
                            self.view.routes.get(key).is_some_and(|v| v.receive),
                        );
                    });
                    changed |= device_combo(
                        ui,
                        "Play on this computer",
                        &mut route.output,
                        &self.view,
                        "output",
                    );
                    level_changed |= ui
                        .add_enabled(
                            allowed,
                            egui::Slider::new(&mut receive_level, 0..=100)
                                .suffix("%")
                                .text("Playback volume"),
                        )
                        .changed();
                    ui.add_space(5.);
                    ui.horizontal_wrapped(|ui| {
                        changed |= ui
                            .add_enabled(
                                allowed,
                                egui::Checkbox::new(
                                    &mut route.send,
                                    "Share this computer's microphone",
                                ),
                            )
                            .changed();
                        route_status(
                            ui,
                            &self.view,
                            key,
                            route.send,
                            self.view.routes.get(key).is_some_and(|v| v.send),
                        );
                    });
                    changed |=
                        device_combo(ui, "Microphone", &mut route.input, &self.view, "input");
                } else {
                    ui.horizontal_wrapped(|ui| {
                        changed |= ui
                            .add_enabled(
                                allowed,
                                egui::Checkbox::new(&mut route.send, "Send this computer's audio"),
                            )
                            .changed();
                        route_status(
                            ui,
                            &self.view,
                            key,
                            route.send,
                            self.view.routes.get(key).is_some_and(|v| v.send),
                        );
                    });
                    changed |= device_combo(
                        ui,
                        "Capture output",
                        &mut route.output,
                        &self.view,
                        "output",
                    );
                    ui.add_space(5.);
                    #[cfg(windows)]
                    let can_receive = {
                        let (edited, ready) = cable::select(ui, &mut route, &self.view);
                        changed |= edited;
                        ready || route.receive
                    };
                    #[cfg(not(windows))]
                    let can_receive = true;
                    {
                        ui.horizontal_wrapped(|ui| {
                            changed |= ui
                                .add_enabled(
                                    allowed && can_receive,
                                    egui::Checkbox::new(
                                        &mut route.receive,
                                        format!("Use {} microphone", peer.label),
                                    ),
                                )
                                .changed();
                            route_status(
                                ui,
                                &self.view,
                                key,
                                route.receive,
                                self.view.routes.get(key).is_some_and(|v| v.receive),
                            );
                        });
                        level_changed |= ui
                            .add_enabled(
                                allowed,
                                egui::Slider::new(&mut receive_level, 0..=100)
                                    .suffix("%")
                                    .text("Host microphone volume"),
                            )
                            .changed();
                        #[cfg(not(windows))]
                        if route.receive {
                            ui.small("Available in apps as YALIS Host Microphone.");
                        }
                    }
                }
                if ui.small_button("Refresh audio devices").clicked() {
                    let _ = std::fs::write(root().join("refresh"), b"refresh\n");
                }
                let error = self
                    .settings_error
                    .as_ref()
                    .or(self.view.inventory_error.as_ref())
                    .or_else(|| {
                        route
                            .enabled()
                            .then(|| self.view.routes.get(key).and_then(|v| v.error.as_ref()))
                            .flatten()
                    });
                if let Some(error) = error {
                    ui.colored_label(egui::Color32::from_rgb(240, 181, 126), error);
                }
            });
        if level_changed && self.loaded {
            let result = (|| -> io::Result<()> {
                let _lock = preferences_lock()?;
                let mut levels = read_levels()?;
                levels.peers.insert(key.clone(), receive_level);
                levels.validate()?;
                write_json(&root().join("levels.json"), &levels)?;
                write_level(&level_profile(host, peer.id), receive_level)?;
                self.levels = levels;
                Ok(())
            })();
            self.settings_error = result.err().map(|error| error.to_string());
        }
        if changed && self.loaded {
            let result = (|| -> io::Result<()> {
                let _lock = preferences_lock()?;
                let mut updated = read_preferences(Some(status))?;
                updated.discard_untrusted_consent(trusted_peers(status));
                updated.peers.insert(key.clone(), route.clone());
                updated.validate()?;
                if host != cfg!(windows) {
                    write_json(&root().join("reverse-peers.json"), &updated)?;
                    self.settings = updated;
                    return Ok(());
                }
                let projection = route.settings(peer);
                write_json(&root().join("peers.json"), &updated)?;
                self.settings = updated;
                // Older installed versions retain the latest explicit route on rollback.
                write_json(&root().join("preferences.json"), &projection)
            })();
            self.settings_error = result.err().map(|e| e.to_string());
        }
    }
}
fn route_status(ui: &mut egui::Ui, view: &View, key: &str, enabled: bool, negotiated: bool) {
    let state = route_phase(view, key, enabled, negotiated);
    ui.label(
        egui::RichText::new(state)
            .small()
            .color(if state == "Streaming" {
                egui::Color32::from_rgb(64, 196, 112)
            } else {
                ui.visuals().weak_text_color()
            }),
    );
}
fn route_phase<'a>(view: &'a View, key: &str, enabled: bool, negotiated: bool) -> &'a str {
    if !enabled {
        return "Off";
    }
    let phase = view
        .routes
        .get(key)
        .map(|v| v.phase.as_str())
        .unwrap_or_else(|| {
            if view.peer.as_deref() == Some(key) {
                &view.phase
            } else {
                ""
            }
        });
    if phase == "Off" || phase.is_empty() {
        return "Waiting for peer";
    }
    if phase == "Streaming" && !negotiated {
        return "Waiting for peer";
    }
    phase
}
fn endpoint<'a>(
    saved: Option<&'a str>,
    direction: &str,
    defaults: &'a [Device],
) -> io::Result<&'a str> {
    saved
        .or_else(|| {
            defaults
                .iter()
                .find(|d| d.direction == direction)
                .map(|d| d.id.as_str())
        })
        .ok_or_else(|| io::Error::other("System default audio device unavailable; retrying"))
}
fn device_combo(
    ui: &mut egui::Ui,
    label: &str,
    selection: &mut Option<String>,
    view: &View,
    direction: &str,
) -> bool {
    let devices = &view.devices;
    let selected = selection
        .as_ref()
        .map(|id| view.aliases.get(id).unwrap_or(id).clone());
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(label).small());
        egui::ComboBox::from_id_salt(label)
            .width(ui.available_width().clamp(100., 260.))
            .selected_text(
                devices
                    .iter()
                    .find(|d| Some(&d.id) == selected.as_ref())
                    .map_or_else(
                        || {
                            if selection.is_some() {
                                "Selected device unavailable"
                            } else {
                                "System Default"
                            }
                        },
                        |d| d.name.as_str(),
                    ),
            )
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(selection, None, "System Default")
                    .changed();
                for d in devices.iter().filter(|d| d.direction == direction) {
                    changed |= ui
                        .selectable_value(selection, Some(d.id.clone()), &d.name)
                        .changed();
                }
            });
    });
    changed
}

#[cfg(test)]
mod route_tests {
    use super::*;
    #[test]
    fn system_default_follows_metadata_without_redirecting_saved_devices() {
        let mut defaults = vec![Device {
            id: "first".into(),
            name: "First".into(),
            direction: "output".into(),
        }];
        assert_eq!(endpoint(None, "output", &defaults).unwrap(), "first");
        defaults[0].id = "second".into();
        assert_eq!(endpoint(None, "output", &defaults).unwrap(), "second");
        assert_eq!(
            endpoint(Some("saved"), "output", &defaults).unwrap(),
            "saved"
        );
        assert!(endpoint(None, "input", &defaults).is_err());
        assert!(Settings::default().input.is_none() && Settings::default().output.is_none());
    }
    #[test]
    fn streaming_is_per_direction_and_peer() {
        let view = View {
            peer: Some("one".into()),
            phase: "Streaming".into(),
            ..View::default()
        };
        assert_eq!(route_phase(&view, "one", true, true), "Streaming");
        assert_eq!(route_phase(&view, "one", true, false), "Waiting for peer");
        assert_eq!(route_phase(&view, "one", false, true), "Off");
        assert_eq!(route_phase(&view, "two", true, true), "Waiting for peer");
    }
}
