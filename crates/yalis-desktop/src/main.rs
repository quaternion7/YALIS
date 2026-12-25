#![cfg_attr(windows, windows_subsystem = "windows")]
mod audio;
mod desktop_features;
#[cfg(target_os = "linux")]
mod desktop_instance;
mod desktop_view;
mod devices;
mod edge_control;
mod file_paste;
mod pairing;
#[cfg(target_os = "linux")]
mod pointer;
mod popup;
mod preferences;
mod quality;
#[cfg(any(windows, test))]
mod recovery;
#[allow(unsafe_code)]
mod service_control;
mod shortcut;
mod sound;
#[allow(unsafe_code)]
mod startup;
#[cfg(windows)]
#[allow(unsafe_code)]
mod supervisor_windows;
mod tray;
mod updates;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};
use yalis_service::*;

struct App {
    layout: desktop_view::Workspace,
    updates: updates::Updates,
    audio_ui: audio::Ui,
    edge_ui: edge_control::Ui,
    #[cfg(target_os = "linux")]
    _audio: audio::Agent,
    #[cfg(target_os = "linux")]
    instance: desktop_instance::Owner,
    log: Option<EventLog>,
    status: Option<DesktopStatus>,
    settings: Settings,
    devices: Option<devices::Editor>,
    peer: String,
    certificate: String,
    shortcut: String,
    error: Option<String>,
    dirty: bool,
    pending: bool,
    action_pending: bool,
    queued_action: Option<service_control::Request>,
    service_state: service_control::State,
    starting_service: bool,
    service_start_error: Option<String>,
    saving: bool,
    requests: mpsc::SyncSender<service_control::Request>,
    replies: mpsc::Receiver<std::result::Result<DesktopReply, service_control::Failure>>,
    tray: Option<tray::Tray>,
    next_poll: Instant,
    window_open: bool,
    monitor_stop_pending: bool,
    quality: quality::Graph,
    quitting: bool,
    quit_requested: bool,
    quit_in_flight: bool,
    tray_logged: bool,
    logo: egui::TextureHandle,
    sounds: Option<sound::Sounds>,
    preferences: preferences::Preferences,
    preference_path: PathBuf,
    preference_error: Option<String>,
    preference_save_at: Option<Instant>,
    #[cfg(target_os = "linux")]
    _features: desktop_features::Agent,
    #[cfg(target_os = "linux")]
    mouse: pointer::Mouse,
    #[cfg(target_os = "linux")]
    mouse_detail: String,
}
impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
        directory: PathBuf,
        window_open: bool,
        #[cfg(target_os = "linux")] mut instance: desktop_instance::Owner,
    ) -> Self {
        let mut style = (*cc.egui_ctx.style_of(egui::Theme::Dark)).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = egui::Color32::from_rgb(18, 23, 29);
        style.visuals.override_text_color = Some(egui::Color32::from_rgb(224, 230, 237));
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(38, 92, 150);
        style.spacing.item_spacing = egui::vec2(8., 4.);
        style.spacing.button_padding = egui::vec2(10., 3.);
        style.spacing.interact_size.y = 24.;
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(12.));
        cc.egui_ctx.set_style_of(egui::Theme::Dark, style);
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let icon = image::load_from_memory(include_bytes!(
            "../../../assets/branding/light/yalis-48.png"
        ))
        .unwrap()
        .into_rgba8();
        let logo = cc.egui_ctx.load_texture(
            "Bridge",
            egui::ColorImage::from_rgba_unmultiplied([48, 48], &icon),
            Default::default(),
        );
        let configuration = Configuration::load(&directory.join("settings.toml"))
            .unwrap_or_else(|_| Configuration::Pair(Settings::initial(ConfiguredRole::Client)));
        let devices = configuration.multi().map(devices::Editor::from_settings);
        let settings = configuration.common();
        let (send, receive) = mpsc::sync_channel(4);
        let (replies, reader) = mpsc::sync_channel(4);
        let path = directory.clone();
        let context = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let mut worker = service_control::Worker::default();
            while let Ok(request) = receive.recv() {
                if replies.send(worker.request(&path, &request)).is_err() {
                    break;
                }
                context.request_repaint();
            }
            // Stop observation on normal UI exit. A crashed UI is bounded by
            // the service's short observer lease instead.
            let _ = desktop_request(&path, &DesktopRequest::Monitor { enabled: false });
        });
        #[cfg(not(windows))]
        let tray = Some(tray::Tray::start(cc.egui_ctx.clone()));
        #[cfg(windows)]
        let tray = None;
        let log = EventLog::new(&startup::log_directory(), "desktop").ok();
        let preference_path = preferences::path();
        let (preferences, preference_error) = match preferences::Preferences::load(&preference_path)
        {
            Ok(p) => (p, None),
            Err(e) => {
                if let Some(log) = &log {
                    log.event("preferences_load_failed", e.to_string());
                }
                (
                    preferences::Preferences::default(),
                    Some(format!("Local preferences: {e}")),
                )
            }
        };
        #[cfg(not(windows))]
        let sounds = Some(sound::Sounds::start(log.clone(), &preferences));
        #[cfg(windows)]
        let sounds = None;
        #[cfg(target_os = "linux")]
        let mouse = pointer::Mouse::start(preferences.mouse_speed, log.clone());
        #[cfg(target_os = "linux")]
        let audio_agent = audio::Agent::start(directory.clone(), log.clone());
        #[cfg(target_os = "linux")]
        let features = desktop_features::Agent::start(directory, log.clone());
        #[cfg(target_os = "linux")]
        if let Err(error) = instance.attach(&cc.egui_ctx)
            && let Some(log) = &log
        {
            log.event("desktop_handoff_wake_failed", error.to_string());
        }
        let mut app = Self {
            layout: desktop_view::Workspace::new(),
            updates: updates::Updates::new(&preference_path),
            audio_ui: audio::Ui::default(),
            edge_ui: edge_control::Ui::default(),
            #[cfg(target_os = "linux")]
            _audio: audio_agent,
            #[cfg(target_os = "linux")]
            instance,
            log,
            status: None,
            settings,
            devices,
            peer: String::new(),
            certificate: String::new(),
            shortcut: String::new(),
            error: None,
            dirty: false,
            pending: false,
            action_pending: false,
            queued_action: None,
            service_state: service_control::State::Unknown,
            starting_service: false,
            service_start_error: None,
            saving: false,
            requests: send,
            replies: reader,
            tray,
            next_poll: Instant::now(),
            window_open,
            monitor_stop_pending: false,
            quality: quality::Graph::default(),
            quitting: false,
            quit_requested: false,
            quit_in_flight: false,
            tray_logged: false,
            logo,
            sounds,
            preferences,
            preference_path,
            preference_error,
            preference_save_at: None,
            #[cfg(target_os = "linux")]
            mouse,
            #[cfg(target_os = "linux")]
            _features: features,
            #[cfg(target_os = "linux")]
            mouse_detail: "Applies to the YALIS mouse when available.".into(),
        };
        app.refresh_fields();
        if let Some(log) = &app.log {
            log.event(
                "ui_started",
                format!(
                    "pid={}; supervised_renderer={}; service owns input independently",
                    std::process::id(),
                    cfg!(windows)
                ),
            );
        }
        app
    }
    fn refresh_fields(&mut self) {
        self.peer = self
            .settings
            .peer
            .as_ref()
            .map(|p| p.endpoint.to_string())
            .unwrap_or_default();
        self.certificate = self
            .settings
            .peer
            .as_ref()
            .map(|p| p.certificate_der_base64.clone())
            .unwrap_or_default();
        self.shortcut = shortcut::format(&self.settings.switch);
    }
    fn service_starting(&self) -> bool {
        self.starting_service
            || matches!(
                self.queued_action,
                Some(service_control::Request::StartService)
            )
    }
    fn exit_desktop(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        if let Err(e) = supervisor_windows::quit() {
            self.layout.action_error(&e.to_string());
            return;
        }
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    fn request(&mut self, request: impl Into<service_control::Request>) {
        let request = request.into();
        if self.pending {
            if !request.is_observation() && self.queued_action.is_none() {
                self.queued_action = Some(request);
            }
            return;
        }
        self.quit_in_flight = self.quit_requested
            && matches!(&request, service_control::Request::Control(r) if matches!(r.as_ref(),DesktopRequest::Disconnect{}));
        self.action_pending = !request.is_observation();
        self.saving = matches!(
            request,
            service_control::Request::Control(ref action) if matches!(action.as_ref(),
                DesktopRequest::Save { .. } | DesktopRequest::SaveConfiguration { .. })
        );
        self.starting_service = matches!(request, service_control::Request::StartService);
        if self.starting_service {
            self.service_start_error = None;
            if let Some(log) = &self.log {
                log.event(
                    "service_start_requested",
                    "Explicit UI action; startup and connection preferences unchanged",
                );
            }
        }
        if self.requests.try_send(request).is_ok() {
            self.pending = true;
        }
    }
    fn common_draft(&self) -> Result<Settings> {
        let mut settings = self.settings.clone();
        settings.switch = shortcut::parse(&self.shortcut)?;
        if self.settings.role == ConfiguredRole::Host {
            edge_control::Settings::load()?.validate_bindings(
                self.status.as_ref(),
                &settings.switch,
                &self.preferences.paste_shortcut,
            )?;
        }
        if settings.switch == desktop_features::binding(&self.preferences.paste_shortcut)? {
            return Err("Switch and peer clipboard shortcuts must differ".into());
        }
        if self.devices.is_none() {
            settings.peer = if self.peer.trim().is_empty() && self.certificate.trim().is_empty() {
                None
            } else {
                Some(PeerSettings {
                    endpoint: self.peer.trim().parse()?,
                    certificate_der_base64: self.certificate.split_whitespace().collect(),
                })
            };
            settings.validate()?;
        }
        Ok(settings)
    }
    fn set_multi(&mut self, enabled: bool) {
        let result = (|| -> Result<()> {
            let common = self.common_draft()?;
            if enabled {
                self.devices = Some(devices::Editor::from_pair(&common)?);
            } else if let Some(editor) = &self.devices {
                self.settings = Configuration::Multi(editor.configuration(&common)?).into_pair()?;
                self.devices = None;
                self.refresh_fields();
            }
            self.dirty = true;
            Ok(())
        })();
        if let Err(error) = result {
            self.error = Some(error.to_string());
        }
    }
    fn save(&mut self) {
        let result = (|| -> Result<DesktopRequest> {
            let common = self.common_draft()?;
            if let Some(devices) = &self.devices {
                Ok(DesktopRequest::SaveConfiguration {
                    configuration: Configuration::Multi(devices.configuration(&common)?),
                })
            } else if self.status.as_ref().is_some_and(|s| s.multi.is_some()) {
                Ok(DesktopRequest::SaveConfiguration {
                    configuration: Configuration::Pair(common),
                })
            } else {
                Ok(DesktopRequest::Save { settings: common })
            }
        })();
        match result {
            Ok(request) => self.request(request),
            Err(error) => self.error = Some(error.to_string()),
        }
    }
    fn preferences_changed(&mut self) {
        if let Some(sounds) = &mut self.sounds {
            sounds.configure(&self.preferences);
        }
        #[cfg(target_os = "linux")]
        if let Some(speed) = self.preferences.mouse_speed {
            self.mouse.set_speed(speed);
        }
        self.preference_save_at = Some(Instant::now() + Duration::from_millis(300));
    }
    fn save_preferences(&mut self) {
        self.preference_save_at = None;
        let result = (|| -> std::io::Result<()> {
            let paste = desktop_features::binding(&self.preferences.paste_shortcut)?;
            if paste == self.settings.switch {
                return Err(std::io::Error::other(
                    "Paste and switch shortcuts must differ",
                ));
            }
            if self.settings.role == ConfiguredRole::Host {
                edge_control::Settings::load()?.validate_bindings(
                    None,
                    &self.settings.switch,
                    &self.preferences.paste_shortcut,
                )?;
            }
            self.preferences.save(&self.preference_path)
        })();
        self.preference_error = match result {
            Ok(()) => None,
            Err(e) => {
                if let Some(log) = &self.log {
                    log.event("preferences_save_failed", e.to_string());
                }
                Some(format!("Local preferences could not be saved: {e}"))
            }
        };
    }
}
impl Drop for App {
    fn drop(&mut self) {
        if self.preference_save_at.is_some() {
            self.save_preferences();
        }
    }
}
impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        if self.instance.open_requested() {
            self.window_open = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        #[cfg(windows)]
        if supervisor_windows::renderer_stopping() {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        #[cfg(target_os = "linux")]
        while let Some(update) = self.mouse.update() {
            match update {
                pointer::Update::Applied(speed) => {
                    self.mouse_detail = "YALIS mouse only · Acceleration off".into();
                    if self.preferences.mouse_speed.is_none() {
                        self.preferences.mouse_speed = Some(speed);
                        self.preferences_changed();
                    }
                }
                pointer::Update::Absent => {
                    self.mouse_detail = "Applies to the YALIS mouse when available.".into()
                }
                pointer::Update::Failed(error) => {
                    self.mouse_detail = format!("Mouse settings unavailable: {error}")
                }
            }
        }
        if self
            .preference_save_at
            .is_some_and(|at| Instant::now() >= at)
        {
            self.save_preferences();
        }
        if self.tray.as_ref().is_some_and(tray::Tray::available) && !self.tray_logged {
            if let Some(log) = &self.log {
                log.event("tray_ready", "Native notification-area icon registered");
            }
            self.tray_logged = true;
        }
        while let Ok(result) = self.replies.try_recv() {
            self.pending = false;
            self.action_pending = false;
            self.starting_service = false;
            if std::mem::take(&mut self.quit_in_flight) {
                self.quit_requested = false;
                if result.as_ref().is_ok_and(|r| r.error.is_none()) {
                    self.exit_desktop(ctx);
                }
            }
            match result {
                Ok(reply) => {
                    self.service_state = service_control::State::Running;
                    self.service_start_error = None;
                    let now = Instant::now();
                    self.quality.sample_links(Some(&reply.status), now);
                    if self.quality.audio_due(now) {
                        self.quality
                            .sample_audio(self.audio_ui.latency(&reply.status), now);
                    }
                    self.quality.sample(
                        reply.quality.as_ref(),
                        reply.status.phase == "Connected",
                        Instant::now(),
                    );
                    if self.status.is_none()
                        && let Some(log) = &self.log
                    {
                        log.event(
                            "control_connected",
                            format!(
                                "{} | {} | {}",
                                reply.status.role_name(),
                                reply.status.phase,
                                reply.status.route
                            ),
                        );
                    }
                    if let Some(error) = &reply.error {
                        self.layout.action_error(error);
                    }
                    self.error = reply.error.clone();
                    if !self.dirty || self.saving && reply.error.is_none() {
                        self.settings = reply.status.settings.clone();
                        self.devices = reply
                            .status
                            .multi
                            .as_ref()
                            .map(|m| devices::Editor::from_settings(&m.settings));
                        self.refresh_fields();
                        self.dirty = false;
                    }
                    if self.saving
                        && reply.error.is_none()
                        && self.status.as_ref().is_none_or(|prior| {
                            !reply
                                .status
                                .configuration()
                                .is_roster_edit_of(&prior.configuration())
                        })
                        && let Err(error) =
                            startup::configure(reply.status.settings.start_automatically)
                    {
                        self.error = Some(format!("Tray startup could not be updated: {error}"));
                    }
                    if let Some(tray) = &self.tray {
                        tray.status(tray::Presentation::from_status(Some(&reply.status)));
                    }
                    if let Some(sounds) = &mut self.sounds {
                        sounds.observe(Some(&reply.status));
                    }
                    let saved = self.saving && reply.error.is_none();
                    if self.saving && !saved {
                        self.layout.connect_after_save = None;
                    }
                    self.status = Some(reply.status);
                    if saved && let Some(peer) = self.layout.connect_after_save.take() {
                        self.request(DesktopRequest::ConnectPeer { peer });
                    }
                    if self.layout.change_after_disconnect && reply.error.is_some() {
                        self.layout.change_after_disconnect = false;
                    }
                }
                Err(error) => {
                    self.layout.change_after_disconnect = false;
                    if self.saving {
                        self.layout.connect_after_save = None;
                    }
                    self.quality.sample_audio(Vec::new(), Instant::now());
                    self.quality.sample_links(None, Instant::now());
                    self.quality.sample(None, false, Instant::now());
                    self.service_state = error.state;
                    if error.start_failed {
                        self.service_start_error =
                            Some(format!("Could not start service: {}", error.error));
                        if let Some(log) = &self.log {
                            log.event("service_start_failed", error.error.to_string());
                        }
                    }
                    self.error = (!matches!(
                        error.state,
                        service_control::State::Stopped | service_control::State::Starting
                    ))
                    .then(|| format!("Service unavailable: {}", error.error));
                    if self.status.is_some()
                        && let Some(log) = &self.log
                    {
                        log.event("control_unavailable", error.error.to_string());
                    }
                    self.status = None;
                    if let Some(sounds) = &mut self.sounds {
                        sounds.observe(None);
                    }
                    if let Some(tray) = &self.tray {
                        tray.status(tray::Presentation::from_status(None));
                    }
                }
            }
            self.saving = false;
        }
        if !self.pending
            && let Some(request) = self.queued_action.take()
        {
            self.request(request);
        }
        while let Some(action) = self.tray.as_ref().and_then(tray::Tray::action) {
            match action {
                tray::Action::Open => {
                    self.window_open = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                tray::Action::Connect => self.request(DesktopRequest::Connect {}),
                tray::Action::Disconnect => self.request(DesktopRequest::Disconnect {}),
                #[cfg(windows)]
                tray::Action::DisplayChanged { .. } => (),
                tray::Action::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        let closing_to_tray = ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && (cfg!(windows) || self.tray.as_ref().is_some_and(tray::Tray::available));
        if closing_to_tray {
            self.layout.confirm_quit = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.window_open = false;
            #[cfg(windows)]
            {
                // The native tray owns visibility intent independently of GPU
                // repaint/output processing, including Close while minimized.
                if let Err(error) = supervisor_windows::hide()
                    && let Some(log) = &self.log
                {
                    log.event("ui_hide_request_failed", error.to_string());
                }
                if let Some(window) = frame.winit_window() {
                    window.set_visible(false);
                }
            }
        }
        // The framework can show the native window after its first frame even
        // when started in tray mode. Follow the window, not the startup intent.
        let native_visible = frame.winit_window().and_then(|window| window.is_visible());
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let visible = !closing_to_tray && native_visible.unwrap_or(self.window_open) && !minimized;
        self.updates.tick(visible);
        if visible != self.quality.visible {
            if let Some(log) = &self.log {
                log.event(
                    "quality_visibility",
                    format!(
                        "enabled={visible}; native_visible={native_visible:?}; minimized={minimized}; requested_open={}",
                        self.window_open
                    ),
                );
            }
            self.monitor_stop_pending = !visible;
            self.quality.visibility(visible);
            self.next_poll = Instant::now();
        }
        if self.monitor_stop_pending && !self.pending {
            self.request(DesktopRequest::Monitor { enabled: false });
            self.monitor_stop_pending = false;
        }
        if Instant::now() >= self.next_poll && !self.pending {
            self.request(DesktopRequest::Monitor { enabled: visible });
            self.next_poll = Instant::now()
                + if visible {
                    quality::SAMPLE_INTERVAL
                } else {
                    Duration::from_millis(500)
                };
        }
        ctx.request_repaint_after(if visible {
            quality::SAMPLE_INTERVAL
        } else {
            Duration::from_millis(500)
        });
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.desktop(ui);
    }
}
fn directory() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(yalis_service::windows_state::application_directory(
            &std::env::current_exe()?,
        )?)
    }
    #[cfg(not(windows))]
    {
        Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config"))
            .join("yalis"))
    }
}
fn main() -> Result<()> {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--clipboard-file-choice"))
    {
        return file_paste::dialog().map_err(|e| e.to_string().into());
    }
    if yalis_build_info::print_if_requested(env!("CARGO_BIN_NAME")) {
        return Ok(());
    }
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--apply-update")) {
        let digest = std::env::args().nth(2).ok_or("Missing release digest")?;
        return updates::install::elevated(&digest);
    }
    let mut args = std::env::args().skip(1);
    let mut path = directory()?;
    let mut action = None;
    let mut minimized = false;
    #[cfg(windows)]
    let (mut renderer, mut quit) = (false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state" => path = PathBuf::from(args.next().ok_or("Missing state directory")?),
            "--status" => action = Some(DesktopRequest::Status {}),
            "--connect" => action = Some(DesktopRequest::Connect {}),
            "--disconnect" => action = Some(DesktopRequest::Disconnect {}),
            "--minimized" => minimized = true,
            #[cfg(windows)]
            "--renderer" => renderer = true,
            #[cfg(windows)]
            "--quit" => quit = true,
            _ => return Err("Use YALIS, --minimized, --status, --connect or --disconnect".into()),
        }
    }
    if let Some(action) = action {
        let reply = desktop_request(&path, &action)?;
        println!("{}", serde_json::to_string(&reply)?);
        if let Some(error) = reply.error {
            return Err(error.into());
        }
        return Ok(());
    }
    #[cfg(windows)]
    {
        if quit {
            return Ok(supervisor_windows::quit()?);
        }
        if !renderer {
            return Ok(supervisor_windows::run(path, minimized)?);
        }
        supervisor_windows::renderer_entry()?;
    }
    #[cfg(target_os = "linux")]
    let Some(instance) = desktop_instance::Owner::claim(&user_instance_directory()?, !minimized)?
    else {
        return Ok(());
    };
    let icon =
        image::load_from_memory(include_bytes!("../../../assets/branding/dark/yalis-48.png"))?
            .into_rgba8();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("YALIS")
            .with_app_id("yalis")
            .with_inner_size([900., 580.])
            .with_min_inner_size([480., 400.])
            .with_visible(!minimized)
            .with_icon(egui::IconData {
                rgba: icon.into_raw(),
                width: 48,
                height: 48,
            }),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    let options = eframe::NativeOptions {
        viewport: options
            .viewport
            .with_window_type(egui::X11WindowType::Dialog),
        ..options
    };
    eframe::run_native(
        "YALIS",
        options,
        Box::new(move |cc| {
            Ok(Box::new(App::new(
                cc,
                path,
                !minimized,
                #[cfg(target_os = "linux")]
                instance,
            )))
        }),
    )
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(())
}
