use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};
use yalis_service::{ConfiguredRole, DesktopStatus, QualitySample, interactions::DeviceTarget};

const HISTORY: Duration = Duration::from_secs(60);
const SAMPLE_GAP: Duration = Duration::from_millis(750);
pub const SAMPLE_INTERVAL: Duration = Duration::from_millis(250);

pub struct AudioRoute {
    pub id: String,
    pub peer: String,
    pub host: bool,
    pub output: Option<u32>,
    pub microphone: Option<u32>,
}

type Points = VecDeque<(Instant, Option<f64>)>;
struct Line {
    label: String,
    color: egui::Color32,
    points: Points,
}
impl Line {
    fn gap(&mut self, now: Instant) {
        if self.points.back().is_some_and(|(_, v)| v.is_some()) {
            self.points.push_back((now, None));
        }
    }
}
const LOCAL: egui::Color32 = egui::Color32::from_rgb(93, 176, 247);
const LINK_GAP: Duration = Duration::from_secs(3);
#[derive(Default)]
pub struct Graph {
    pub visible: bool,
    points: Points,
    links: BTreeMap<String, Line>,
    audio: BTreeMap<(String, bool), Line>,
    next_audio: Option<Instant>,
    last_report: Option<u64>,
    local_owner: Option<(ConfiguredRole, Option<String>)>,
}
impl Graph {
    pub fn visibility(&mut self, visible: bool) {
        if self.visible != visible {
            self.points.clear();
            self.links.clear();
            self.audio.clear();
            self.next_audio = None;
            self.last_report = None;
            self.local_owner = None;
        }
        self.visible = visible;
    }
    pub fn sample(&mut self, sample: Option<&QualitySample>, connected: bool, now: Instant) {
        if !self.visible {
            return;
        }
        self.points
            .retain(|(at, _)| now.saturating_duration_since(*at) < HISTORY);
        let value = sample
            .filter(|_| connected)
            .and_then(|s| s.response_delay_us)
            .map(|us| us as f64 / 1000.);
        self.points.push_back((now, value));
        while self.points.len() > 256 {
            self.points.pop_front();
        }
    }
    pub fn sample_links(&mut self, status: Option<&DesktopStatus>, now: Instant) {
        if !self.visible {
            return;
        }
        if let Some(s) = status {
            let host_id = s
                .multi
                .as_ref()
                .filter(|m| m.settings.role == ConfiguredRole::Client)
                .and_then(|m| m.settings.peers.first())
                .map(|p| p.id.to_string());
            let owner = (s.settings.role, host_id);
            if self.local_owner.as_ref() != Some(&owner) {
                self.points.clear();
                if self
                    .local_owner
                    .as_ref()
                    .is_some_and(|(role, _)| *role != s.settings.role)
                {
                    self.audio.clear();
                    self.links.clear();
                }
                self.last_report = None;
                self.local_owner = Some(owner);
            }
        }
        self.links.retain(|_, line| {
            line.points
                .retain(|(at, _)| now.saturating_duration_since(*at) < HISTORY);
            line.points.iter().any(|(_, value)| value.is_some())
        });
        let multi = status
            .filter(|s| s.phase == "Connected")
            .and_then(|s| s.multi.as_ref());
        let report = multi.and_then(|m| m.links.as_ref());
        let mut connected = BTreeSet::new();
        let mut measured = BTreeSet::new();
        if let Some(m) = multi {
            for peer in &m.settings.peers {
                let id = peer.id.to_string();
                let (wire_id, label) =
                    match m.settings.role {
                        ConfiguredRole::Host => {
                            if !m.runtime.as_ref().is_some_and(|r| {
                                r.peers.iter().any(|p| p.id == peer.id && p.connected)
                            }) {
                                continue;
                            }
                            (id.as_str(), format!("Host to {}", peer.label))
                        }
                        ConfiguredRole::Client => {
                            connected.insert(id.clone());
                            let Some(DeviceTarget::Peer(receiver)) =
                                m.roster.as_ref().map(|r| &r.receiver)
                            else {
                                continue;
                            };
                            (
                                receiver.as_str(),
                                format!("This computer to {}", peer.label),
                            )
                        }
                    };
                connected.insert(id.clone());
                let Some(report) = report else { continue };
                let Some(us) = report.rtt_us.get(wire_id) else {
                    continue;
                };
                measured.insert(id.clone());
                let line = self.links.entry(id).or_insert_with(|| Line {
                    label: String::new(),
                    color: egui::Color32::from_rgb(177, 215, 128),
                    points: Points::new(),
                });
                line.label = label;
                if self.last_report != Some(report.sample)
                    || line.points.back().is_none_or(|(_, v)| v.is_none())
                {
                    line.points.push_back((now, Some(f64::from(*us) / 1000.)));
                }
            }
        }
        for (id, line) in &mut self.links {
            if !connected.contains(id) || (report.is_some() && !measured.contains(id)) {
                line.gap(now);
            }
        }
        for ((id, _), line) in &mut self.audio {
            if !connected.contains(id) {
                line.gap(now);
            }
        }
        self.last_report = report.map(|r| r.sample);
    }
    pub fn audio_due(&self, now: Instant) -> bool {
        self.visible && self.next_audio.is_none_or(|next| next <= now)
    }
    pub fn sample_audio(&mut self, routes: Vec<AudioRoute>, now: Instant) {
        if !self.audio_due(now) {
            return;
        }
        self.next_audio = Some(now + Duration::from_secs(1));
        let mut active = BTreeSet::new();
        for route in routes {
            for (mic, value) in [(false, route.output), (true, route.microphone)] {
                let Some(ms) = value else {
                    continue;
                };
                let key = (route.id.clone(), mic);
                active.insert(key.clone());
                let label = match (route.host, mic) {
                    (true, false) => format!("{} output to Host", route.peer),
                    (true, true) => format!("Host microphone to {}", route.peer),
                    (false, false) => format!("This computer’s output to {}", route.peer),
                    (false, true) => format!("{} microphone to this computer", route.peer),
                };
                let line = self.audio.entry(key).or_insert_with(|| Line {
                    label: String::new(),
                    color: if mic {
                        egui::Color32::from_rgb(223, 155, 228)
                    } else {
                        egui::Color32::from_rgb(255, 183, 108)
                    },
                    points: Points::new(),
                });
                line.label = label;
                line.points.push_back((now, Some(f64::from(ms))));
            }
        }
        self.audio.retain(|key, line| {
            line.points
                .retain(|(at, _)| now.saturating_duration_since(*at) < HISTORY);
            if !active.contains(key) {
                line.gap(now);
            }
            line.points.iter().any(|(_, v)| v.is_some())
        });
    }
    fn peer_lines(&self, id: &str) -> impl Iterator<Item = (bool, &Line)> {
        self.links
            .get(id)
            .into_iter()
            .map(|line| (true, line))
            .chain([false, true].into_iter().filter_map(move |mic| {
                self.audio
                    .get(&(id.to_owned(), mic))
                    .map(|line| (false, line))
            }))
    }
    pub fn ui(&self, ui: &mut egui::Ui, peer: Option<&str>, show_local: bool) {
        let lines = || peer.into_iter().flat_map(|id| self.peer_lines(id));
        let now = Instant::now();
        let muted = egui::Color32::from_rgb(154, 168, 184);
        let current = self
            .points
            .back()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= SAMPLE_GAP)
            .and_then(|(_, value)| *value);
        if show_local {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(LOCAL, "Input response on this computer")
                    .on_hover_text("Largest observed network round trip, input-worker round trip, or overdue input update in this sample.");
                let reading = current.map_or_else(|| "No sample".to_string(), |ms| format!("{ms:.1} ms"));
                ui.strong(reading);
            });
        }
        if !show_local && lines().next().is_none() {
            ui.weak("No recent measurements");
        }
        for (is_rtt, line) in lines() {
            let reading = line
                .points
                .back()
                .filter(|(at, _)| now.saturating_duration_since(*at) < LINK_GAP)
                .and_then(|(_, v)| *v)
                .map_or_else(
                    || "—".to_owned(),
                    |ms| {
                        if is_rtt {
                            format!("{ms:.1} ms")
                        } else {
                            format!("~{ms:.0} ms")
                        }
                    },
                );
            let (label, hint) = if is_rtt {
                (
                    format!("Network RTT · {}", line.label),
                    "Smoothed network round-trip time for this link.",
                )
            } else {
                (
                    line.label.clone(),
                    "Estimated one-way audio delay. The audio worker updates its measurement every five seconds.",
                )
            };
            ui.colored_label(line.color, format!("{label}  {reading}"))
                .on_hover_text(hint);
        }
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 136.), egui::Sense::hover());
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 4., egui::Color32::from_rgb(18, 23, 29));
        let plot = egui::Rect::from_min_max(
            rect.min + egui::vec2(42., 9.),
            rect.max - egui::vec2(8., 22.),
        );
        let maximum = show_local
            .then_some(&self.points)
            .into_iter()
            .flatten()
            .chain(lines().flat_map(|(_, line)| line.points.iter()))
            .filter(|(at, _)| now.saturating_duration_since(*at) < HISTORY)
            .filter_map(|(_, v)| *v)
            .fold(10., f64::max);
        let top = (maximum * 1.1 / 10.).ceil() * 10.;
        let font = egui::FontId::monospace(10.);
        for fraction in [0., 0.5, 1.] {
            let y = plot.bottom() - fraction * plot.height();
            painter.line_segment(
                [egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
                egui::Stroke::new(1., egui::Color32::from_rgb(39, 49, 61)),
            );
            painter.text(
                egui::pos2(plot.left() - 5., y),
                egui::Align2::RIGHT_CENTER,
                format!("{:.0}", top * f64::from(fraction)),
                font.clone(),
                muted,
            );
        }
        for (fraction, label) in [(0., "−60 s"), (0.5, "−30 s"), (1., "Now")] {
            painter.text(
                egui::pos2(plot.left() + fraction * plot.width(), plot.bottom() + 7.),
                egui::Align2::CENTER_TOP,
                label,
                font.clone(),
                muted,
            );
        }
        let draw = |points: &Points, color, gap| {
            let mut previous: Option<(Instant, egui::Pos2)> = None;
            for (at, value) in points {
                let age = now.saturating_duration_since(*at);
                if age >= HISTORY {
                    continue;
                }
                let Some(value) = value else {
                    previous = None;
                    continue;
                };
                let point = egui::pos2(
                    plot.right() - age.as_secs_f32() / 60. * plot.width(),
                    plot.bottom() - (*value / top) as f32 * plot.height(),
                );
                if let Some((before, from)) = previous
                    && at.saturating_duration_since(before) <= gap
                {
                    painter.line_segment([from, point], egui::Stroke::new(1.6, color));
                } else {
                    painter.circle_filled(point, 1.8, color);
                }
                previous = Some((*at, point));
            }
        };
        if show_local {
            draw(&self.points, LOCAL, SAMPLE_GAP);
        }
        for (_, line) in lines() {
            draw(&line.points, line.color, LINK_GAP);
        }
        ui.label(
            egui::RichText::new("Milliseconds · Lower is better · Last 60 seconds")
                .small()
                .color(muted),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_history_separates_directions_and_breaks_at_disconnect() {
        let mut g = Graph::default();
        let now = Instant::now();
        let route = || AudioRoute {
            id: "peer".into(),
            peer: "Laptop".into(),
            host: true,
            output: Some(134),
            microphone: Some(98),
        };
        g.sample_audio(vec![route()], now);
        assert!(g.audio.is_empty());
        g.visibility(true);
        g.sample_audio(vec![route()], now);
        g.sample_audio(vec![route()], now + SAMPLE_INTERVAL);
        for (mic, ms) in [(false, 134.), (true, 98.)] {
            let points = &g.audio[&("peer".into(), mic)].points;
            assert_eq!(points.len(), 1);
            assert_eq!(points[0].1, Some(ms));
        }
        g.sample_audio(vec![], now + Duration::from_secs(1));
        assert!(
            g.audio
                .values()
                .all(|s| s.points.back().unwrap().1.is_none())
        );
        g.sample_audio(vec![], now + HISTORY);
        assert!(g.audio.is_empty());
    }
    const LAPTOP: &str = "00000000000000000000000000000001";
    const STUDIO: &str = "00000000000000000000000000000002";
    const HOST: &str = "00000000000000000000000000000003";

    fn status_with_links(role: ConfiguredRole) -> DesktopStatus {
        use serde_json::json;
        use yalis_service::{Configuration, Settings, multi_peer::MultiPeerSettings};
        let settings = Settings::initial(role);
        let mut status = DesktopStatus::idle(settings.clone());
        let mut config =
            MultiPeerSettings::from_legacy(&settings, HOST.parse().unwrap(), "Desk").unwrap();
        let peers = match role {
            ConfiguredRole::Client => vec![(HOST, "Desk", "host")],
            ConfiguredRole::Host => {
                vec![(LAPTOP, "Laptop", "client"), (STUDIO, "Studio", "client")]
            }
        };
        for (id, label, role) in peers {
            config.peers.push(serde_json::from_value(json!({"id":id,"label":label,"role":role,"enabled":true,"connect_automatically":true,
                "connection":{"endpoint":"127.0.0.1:24192","certificate_der_base64":""}})).unwrap());
        }
        status.set_configuration(Configuration::Multi(config));
        status.phase = "Connected".into();
        let m = status.multi.as_mut().unwrap();
        m.runtime=Some(serde_json::from_value(json!({"connected":2,"peers":[
            {"id":LAPTOP,"connect_intent":true,"connected":true},{"id":STUDIO,"connect_intent":true,"connected":true}],
            "requested":{"kind":"host"},"stopped":false,"cancelled_capture":0})).unwrap());
        m.roster=Some(serde_json::from_value(json!({"scope":{"run":vec![1;16],"revision":1,"selection":1},"receiver":{"kind":"peer","id":LAPTOP},"focused":{"kind":"host"},"entries":[]})).unwrap());
        m.links = Some(
            serde_json::from_value(
                json!({"sample":1,"rtt_us":{(LAPTOP):3200,(STUDIO):9100},"switch":[[7,69]]}),
            )
            .unwrap(),
        );
        status
    }

    #[test]
    fn client_maps_its_own_report_to_the_trusted_host() {
        let mut status = status_with_links(ConfiguredRole::Client);
        let mut graph = Graph::default();
        graph.visibility(true);
        let start = Instant::now();
        graph.sample_links(Some(&status), start);
        graph.sample_links(Some(&status), start + SAMPLE_INTERVAL);
        assert_eq!(graph.links.len(), 1);
        assert_eq!(graph.links[HOST].points, [(start, Some(3.2))]);
        status.multi.as_mut().unwrap().roster = None;
        graph.sample_links(Some(&status), start + SAMPLE_INTERVAL * 2);
        assert_eq!(graph.links[HOST].points.back().unwrap().1, None);
    }

    #[test]
    fn host_selection_keeps_each_clients_history_and_disconnect_gap() {
        let mut status = status_with_links(ConfiguredRole::Host);
        let mut g = Graph::default();
        g.visibility(true);
        let start = Instant::now();
        let route = |id: &str, output, microphone| AudioRoute {
            id: id.into(),
            peer: id.into(),
            host: true,
            output: Some(output),
            microphone: Some(microphone),
        };
        g.sample_links(Some(&status), start);
        g.sample_audio(vec![route(LAPTOP, 120, 92), route(STUDIO, 65, 45)], start);
        let readings = |graph: &Graph, id: &str| {
            graph
                .peer_lines(id)
                .map(|(_, l)| l.points.back().unwrap().1)
                .collect::<Vec<_>>()
        };
        assert_eq!(readings(&g, LAPTOP), [Some(3.2), Some(120.), Some(92.)]);
        assert_eq!(readings(&g, STUDIO), [Some(9.1), Some(65.), Some(45.)]);
        status
            .multi
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .peers[1]
            .connected = false;
        g.sample_links(Some(&status), start + SAMPLE_INTERVAL);
        assert_eq!(readings(&g, STUDIO), [None, None, None]);
        assert_eq!(readings(&g, LAPTOP), [Some(3.2), Some(120.), Some(92.)]);
        status
            .multi
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .peers[1]
            .connected = true;
        let next = start + Duration::from_secs(2);
        g.sample_links(Some(&status), next);
        g.sample_audio(vec![route(STUDIO, 70, 46)], next);
        for (_, line) in g.peer_lines(STUDIO) {
            assert_eq!(line.points.len(), 3);
            assert_eq!(line.points[1], (start + SAMPLE_INTERVAL, None));
            assert_eq!(line.points[2].0, next);
        }
        g.sample_links(None, next + HISTORY);
        g.sample_audio(vec![], next + HISTORY);
        assert_eq!(g.peer_lines(STUDIO).count(), 0);
    }
    #[test]
    fn only_visible_windows_keep_a_bounded_rolling_history_with_gaps() {
        let mut graph = Graph::default();
        let now = Instant::now();
        let sample = QualitySample {
            response_delay_us: Some(2500),
        };
        graph.sample(Some(&sample), true, now);
        assert!(graph.points.is_empty());
        graph.visibility(true);
        for i in 0..400 {
            graph.sample(Some(&sample), true, now + SAMPLE_INTERVAL * i);
        }
        assert_eq!(graph.points.len(), 240);
        graph.sample(None, false, now + Duration::from_secs(100));
        assert_eq!(graph.points.back().unwrap().1, None);
        graph.visibility(false);
        assert!(graph.points.is_empty());
        graph.visibility(true);
        assert!(graph.points.is_empty());
    }
}
