//! Optional Android surfaces have a separate runtime/thread. Clipboard JSON,
//! UI mailbox pressure and retries cannot end the native input lane.
use std::{sync::Arc, thread};
use tokio::sync::watch;
use yalis_transport::{InteractionHub, Link};

/// Optional edges may observe only recently confirmed native input state.
/// No UI lock, JSON, window API or key history enters the input thread.
#[cfg(any(target_os = "android", test))]
#[derive(Default)]
struct EdgeInput(std::sync::atomic::AtomicU64);
#[cfg(any(target_os = "android", test))]
impl EdgeInput {
    fn publish(&self, active: bool, modifiers: u8, now_ms: u64) {
        let value = if active {
            (now_ms << 8) | 16 | u64::from(modifiers & 15)
        } else {
            0
        };
        self.0.store(value, std::sync::atomic::Ordering::Release);
    }
    fn read(&self, now_ms: u64) -> u8 {
        let value = self.0.load(std::sync::atomic::Ordering::Acquire);
        if now_ms.checked_sub(value >> 8).is_some_and(|age| age <= 250) {
            value as u8
        } else {
            0
        }
    }
}
#[cfg(target_os = "android")]
static EDGE_INPUT: EdgeInput = EdgeInput(std::sync::atomic::AtomicU64::new(0));
#[cfg(target_os = "android")]
static MODIFIERS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(target_os = "android")]
static MODIFIER_PRESSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "android")]
fn input_time() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}
#[cfg(target_os = "android")]
pub(crate) fn accepted_modifiers(mask: u8, presses: [u16; 4]) {
    MODIFIERS.store(mask, std::sync::atomic::Ordering::Release);
    // Preserve short down/up gestures between UI polls without exporting keys.
    // One input owner writes four wrapping 12-bit modifier counters.
    let counters = advance_presses(
        MODIFIER_PRESSES.load(std::sync::atomic::Ordering::Relaxed),
        presses,
    );
    MODIFIER_PRESSES.store(counters, std::sync::atomic::Ordering::Release);
}
#[cfg(any(target_os = "android", test))]
fn advance_presses(mut counters: u64, presses: [u16; 4]) -> u64 {
    for (bit, count) in presses.into_iter().enumerate() {
        let shift = bit * 12;
        let next = ((counters >> shift) + u64::from(count)) & 4095;
        counters = (counters & !(4095 << shift)) | (next << shift);
    }
    counters
}
#[cfg(target_os = "android")]
pub(crate) fn publish_input(active: bool) {
    EDGE_INPUT.publish(
        active,
        MODIFIERS.load(std::sync::atomic::Ordering::Acquire),
        input_time(),
    );
}
#[cfg(target_os = "android")]
pub(crate) fn edge_input() -> u64 {
    let flags = EDGE_INPUT.read(input_time());
    if flags & 16 == 0 {
        0
    } else {
        u64::from(flags) | (MODIFIER_PRESSES.load(std::sync::atomic::Ordering::Acquire) << 8)
    }
}

pub(crate) struct InteractionOwner {
    stop: watch::Sender<bool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl InteractionOwner {
    pub fn start(
        link: Link,
        hub: Arc<InteractionHub>,
        audio: bool,
        edges: bool,
    ) -> std::io::Result<Self> {
        let (stop, mut stopped) = watch::channel(false);
        let thread = thread::Builder::new()
            .name("yalis-optional-ui".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    crate::log_event(
                        "Optional interaction runtime unavailable; input retained".into(),
                    );
                    return;
                };
                runtime.block_on(async {
                    if audio {
                        let audio_link = link.clone();
                        let audio_hub = hub.audio.clone();
                        tokio::spawn(async move {
                            if yalis_transport::audio_offers(audio_link, false, audio_hub)
                                .await
                                .is_err()
                            {
                                crate::log_event(
                                    "Optional audio enrollment ended; input retained".into(),
                                );
                            }
                        });
                    }
                    loop {
                        tokio::select! {
                            _=stopped.changed()=>return,
                            _=link.closed()=>return,
                            _=yalis_transport::serve_interaction_ui_with_edges(&link, hub.clone(),edges)=>(),
                        }
                        crate::log_event(
                            "Optional interaction streams retired; input retained".into(),
                        );
                        tokio::select! {
                            _=stopped.changed()=>return,
                            _=link.closed()=>return,
                            _=tokio::time::sleep(std::time::Duration::from_millis(750))=>(),
                        }
                    }
                });
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for InteractionOwner {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) fn hub() -> &'static Arc<InteractionHub> {
    static HUB: std::sync::OnceLock<Arc<InteractionHub>> = std::sync::OnceLock::new();
    HUB.get_or_init(|| Arc::new(InteractionHub::default()))
}

#[cfg(test)]
mod input_tests {
    use super::*;
    #[test]
    fn short_modifier_press_counters_wrap_without_crossing_other_modifiers() {
        let first = advance_presses(0, [1, 2, 4095, 3]);
        let next = advance_presses(first, [4095, 4095, 2, 0]);
        assert_eq!(next & 4095, 0);
        assert_eq!((next >> 12) & 4095, 1);
        assert_eq!((next >> 24) & 4095, 1);
        assert_eq!((next >> 36) & 4095, 3);
    }
    #[test]
    fn stale_standby_or_backwards_clock_cannot_activate_an_edge() {
        let input = EdgeInput::default();
        input.publish(true, 9, 1000);
        assert_eq!(input.read(1000), 25);
        assert_eq!(input.read(1250), 25);
        assert_eq!(input.read(1251), 0);
        assert_eq!(input.read(999), 0);
        input.publish(false, 15, 1300);
        assert_eq!(input.read(1300), 0);
    }
}
