use crate::{CaptureBuffer, hook_key_code};
use std::{cell::Cell, collections::VecDeque, io, ptr::null_mut};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
use yalis_core::MAX_RECORDS;
use yalis_windows_input::KeyCode;

// Low-level hooks expose a logical Windows seat, not a physical device handle.
// Keep this limitation explicit; never invent per-device ownership evidence.
const KEYBOARD: u64 = u64::MAX - 1;
const MOUSE: u64 = u64::MAX - 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseKind {
    Button(u16, bool),
    Wheel(i32, i32),
}
#[derive(Clone, Copy)]
struct MousePacket {
    x: i32,
    y: i32,
    native_motion: bool,
}
enum Event {
    Key(KeyCode, bool),
    Button(u16, bool, bool),
    Motion(i32, i32),
    Wheel(i32, i32),
    PendingMouse {
        kind: MouseKind,
        native: Option<bool>,
        raw: Option<MousePacket>,
        tick: u64,
    },
}
pub(super) struct HookQueue {
    queue: VecDeque<Event>,
    switch: Vec<KeyCode>,
    switch_held: u8,
    modifiers: u8,
    switch_latched: bool,
    blocked_switch: Option<KeyCode>,
    unsupported_held: [u64; 4],
    unsupported_native: [u64; 4],
    unsupported: [Option<(u16, u16, u16)>; 16],
    unsupported_logged: usize,
    unsupported_reports: u64,
    blocked_switches: u64,
    blocked_switches_logged: u64,
    native_mouse: bool,
    buttons: u8,
    quarantined: u8,
    failure: Option<&'static str>,
    hook_reports: u64,
    raw_reports: u64,
    remote_reports: u64,
    remote_fingerprint: u64,
}
thread_local! { static QUEUE: Cell<*mut HookQueue> = const { Cell::new(null_mut()) }; }
impl HookQueue {
    pub(super) fn available() -> bool {
        QUEUE.with(|queue| queue.get().is_null())
    }
    pub(super) fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(MAX_RECORDS),
            switch: Vec::new(),
            switch_held: 0,
            modifiers: 0,
            switch_latched: false,
            blocked_switch: None,
            unsupported_held: [0; 4],
            unsupported_native: [0; 4],
            unsupported: [None; 16],
            unsupported_logged: 0,
            unsupported_reports: 0,
            blocked_switches: 0,
            blocked_switches_logged: 0,
            native_mouse: false,
            buttons: 0,
            quarantined: 0,
            failure: None,
            hook_reports: 0,
            raw_reports: 0,
            remote_reports: 0,
            remote_fingerprint: 0xcbf29ce484222325,
        }
    }
    pub(super) fn bind(&mut self) -> io::Result<()> {
        QUEUE.with(|queue| {
            if !queue.get().is_null() {
                return Err(io::Error::other("One capture owner per thread"));
            }
            queue.set(self);
            Ok(())
        })
    }
    pub(super) fn unbind(&self) {
        QUEUE.with(|queue| {
            if std::ptr::eq(queue.get(), self) {
                queue.set(null_mut());
            }
        });
    }
    pub(super) fn switch_binding(&mut self, binding: Vec<KeyCode>) {
        self.switch = binding;
    }
    pub(super) fn begin_edge(&mut self) -> bool {
        if !self.drained() || self.unsupported_native.iter().any(|held| *held != 0) {
            return false;
        }
        self.native_mouse = false;
        self.quarantined |= self.buttons;
        true
    }
    pub(super) fn local_mouse(&mut self, local: bool) {
        // A shortcut can arrive while the guardian RPC pumps messages. Do not
        // undo its immediate suppression before the owning loop consumes it.
        self.native_mouse = local && (self.native_mouse || self.queue.is_empty());
    }
    fn key(&mut self, key: KeyCode, down: bool) {
        if let Some(yalis_core::Input::Key {
            page: 7,
            usage: usage @ 0xe0..=0xe7,
        }) = yalis_windows_input::windows_to_hid(key)
        {
            let bit = 1 << (usage - 0xe0);
            if down {
                self.modifiers |= bit;
            } else {
                self.modifiers &= !bit;
            }
        }
        let expected_modifiers = self
            .switch
            .iter()
            .filter_map(|key| match yalis_windows_input::windows_to_hid(*key) {
                Some(yalis_core::Input::Key {
                    page: 7,
                    usage: usage @ 0xe0..=0xe7,
                }) => Some(1 << (usage - 0xe0)),
                _ => None,
            })
            .fold(0u8, |a, b| a | b);
        let mut skip = self.blocked_switch == Some(key);
        if let Some(index) = self.switch.iter().position(|item| *item == key) {
            let bit = 1u8 << index;
            let first_down = down && self.switch_held & bit == 0;
            if down {
                self.switch_held |= bit;
            } else {
                self.switch_held &= !bit;
            }
            if !self.switch_latched
                && first_down
                && self.modifiers == expected_modifiers
                && u16::from(self.switch_held) == (1u16 << self.switch.len()) - 1
            {
                self.switch_latched = true;
                if self.unsupported_native.iter().any(|held| *held != 0) {
                    // Native unknown holds cannot be projected/released at a
                    // route boundary. Keep Local until this chord is released.
                    self.blocked_switch = Some(key);
                    self.blocked_switches = self.blocked_switches.saturating_add(1);
                    skip = true;
                } else {
                    self.native_mouse = false;
                    self.quarantined |= self.buttons;
                }
            }
            if self.switch_held == 0 {
                self.switch_latched = false;
                self.blocked_switch = None;
            }
        }
        if !skip {
            self.push(Event::Key(key, down));
        }
    }
    fn note_unsupported(&mut self, scan: u16, flags: u16, vk: u16) {
        self.unsupported_reports = self.unsupported_reports.saturating_add(1);
        let identity = (scan, flags & 2, vk);
        if !self.unsupported.contains(&Some(identity))
            && let Some(slot) = self.unsupported.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(identity);
        }
    }
    fn unsupported_key(&mut self, scan: u16, flags: u16, vk: u16, down: bool) -> bool {
        self.note_unsupported(scan, flags, vk);
        if vk > 255 {
            return false;
        }
        let index = usize::from(vk / 64);
        let bit = 1u64 << (vk % 64);
        let native = self.unsupported_native[index] & bit != 0;
        if down {
            let first = self.unsupported_held[index] & bit == 0;
            self.unsupported_held[index] |= bit;
            if self.native_mouse && (first || native) {
                self.unsupported_native[index] |= bit;
                return true;
            }
            false
        } else {
            self.unsupported_held[index] &= !bit;
            self.unsupported_native[index] &= !bit;
            native
        }
    }
    pub(super) fn warnings(&mut self) -> Vec<String> {
        // Called outside native callbacks. At most 16 distinct identities per
        // helper lifetime; repeats and additional identities only update counts.
        let mut warnings = Vec::new();
        while let Some(Some((scan, flags, vk))) = self.unsupported.get(self.unsupported_logged) {
            warnings.push(format!(
                "Unsupported key; scan={scan:#x}; extended={}; vk={vk:#x}; native in Local, omitted in Remote",
                flags & 2 != 0
            ));
            self.unsupported_logged += 1;
        }
        if self.blocked_switches != self.blocked_switches_logged {
            warnings.push("Switch kept Local; release the unsupported native key and shortcut before trying again".into());
            self.blocked_switches_logged = self.blocked_switches;
        }
        warnings
    }
    fn fail(&mut self, reason: &'static str) {
        self.failure.get_or_insert(reason);
        super::capture::gate_failed();
    }
    fn motion(&mut self) {
        // A hook is a suppression decision, not a physical movement report.
        // Windows may generate it without a nonzero Raw Input counterpart.
        self.hook_reports = self.hook_reports.saturating_add(1);
    }
    fn record_motion(&mut self, x: i32, y: i32) {
        self.remote_reports = self.remote_reports.saturating_add(1);
        // Equality fingerprint only, not authentication or a trajectory log.
        for byte in x.to_le_bytes().into_iter().chain(y.to_le_bytes()) {
            self.remote_fingerprint =
                (self.remote_fingerprint ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    fn raw_motion(&mut self, x: i32, y: i32) {
        if x == 0 && y == 0 {
            return;
        }
        self.raw_reports = self.raw_reports.saturating_add(1);
        // An earlier raw movement packet belongs before a mouse transition
        // whose raw packet has not arrived. No movement-hook matching is used.
        let before = self
            .queue
            .iter()
            .position(|event| matches!(event, Event::PendingMouse { raw: None, .. }));
        let local = before
            .and_then(|i| match &self.queue[i] {
                Event::PendingMouse { native, .. } => *native,
                _ => None,
            })
            .unwrap_or(self.native_mouse);
        if !local {
            if self.queue.len() == MAX_RECORDS {
                self.fail("Native mouse event queue capacity");
            } else if let Some(index) = before {
                self.queue.insert(index, Event::Motion(x, y));
            } else {
                self.push(Event::Motion(x, y));
            }
        }
    }
    fn mouse_side(&mut self, kind: MouseKind, native: Option<bool>, raw: Option<MousePacket>) {
        if kind == MouseKind::Wheel(0, 0) {
            return;
        }
        let index = self.queue.iter().position(|event| match event {
            Event::PendingMouse {
                kind: pending,
                native: hook,
                raw: packet,
                ..
            } if *pending == kind => {
                if native.is_some() {
                    hook.is_none()
                } else {
                    packet.is_none()
                }
            }
            _ => false,
        });
        let index = if let Some(index) = index {
            if let Event::PendingMouse {
                native: hook,
                raw: packet,
                ..
            } = &mut self.queue[index]
            {
                if native.is_some() {
                    *hook = native;
                } else {
                    *packet = raw;
                }
            }
            index
        } else {
            if self.queue.len() == MAX_RECORDS {
                self.fail("Native mouse transition queue capacity");
                return;
            }
            self.queue.push_back(Event::PendingMouse {
                kind,
                native,
                raw,
                tick: super::uptime_ms(),
            });
            self.queue.len() - 1
        };
        let (kind, native, raw) = match self.queue[index] {
            Event::PendingMouse {
                kind,
                native: Some(native),
                raw: Some(raw),
                ..
            } => (kind, native, raw),
            _ => return,
        };
        let movement = !native && !raw.native_motion && (raw.x != 0 || raw.y != 0);
        if movement && self.queue.len() == MAX_RECORDS {
            self.fail("Native mouse packet expansion capacity");
            return;
        }
        self.queue.remove(index);
        match kind {
            MouseKind::Button(button, down) => self
                .queue
                .insert(index, Event::Button(button, down, native)),
            MouseKind::Wheel(x, y) if !native => self.queue.insert(index, Event::Wheel(x, y)),
            MouseKind::Wheel(_, _) => (),
        }
        if movement {
            self.queue.insert(index, Event::Motion(raw.x, raw.y));
        }
    }
    fn raw_packet(&mut self, x: i32, y: i32, flags: u16, value: i32) {
        let mut kinds = [None; 12];
        let mut count = 0;
        for (button, down, up) in [
            (1, 1, 2),
            (2, 4, 8),
            (3, 16, 32),
            (4, 64, 128),
            (5, 256, 512),
        ] {
            for (flag, pressed) in [(down, true), (up, false)] {
                if flags & flag != 0 {
                    kinds[count] = Some(MouseKind::Button(button, pressed));
                    count += 1;
                }
            }
        }
        if flags & 0x400 != 0 && value != 0 {
            kinds[count] = Some(MouseKind::Wheel(0, value));
            count += 1;
        }
        if flags & 0x800 != 0 && value != 0 {
            kinds[count] = Some(MouseKind::Wheel(value, 0));
            count += 1;
        }
        if count == 0 {
            self.raw_motion(x, y);
            return;
        }
        if x != 0 || y != 0 {
            self.raw_reports = self.raw_reports.saturating_add(1);
        }
        for (index, kind) in kinds.into_iter().flatten().enumerate() {
            self.mouse_side(
                kind,
                None,
                Some(MousePacket {
                    x: if index == 0 { x } else { 0 },
                    y: if index == 0 { y } else { 0 },
                    native_motion: self.native_mouse,
                }),
            );
        }
    }
    pub(super) fn summary(&self) -> String {
        format!(
            "motion_hooks={}; raw_motion_reports={}; remote_motion_reports={}; remote_motion_fingerprint={:016x}; unsupported_key_reports={}; blocked_switches={}",
            self.hook_reports,
            self.raw_reports,
            self.remote_reports,
            self.remote_fingerprint,
            self.unsupported_reports,
            self.blocked_switches
        )
    }
    pub(super) fn drained(&self) -> bool {
        self.queue.is_empty()
    }
    fn push(&mut self, event: Event) {
        if self.queue.len() == MAX_RECORDS {
            self.fail("Native hook event queue capacity");
        } else {
            self.queue.push_back(event);
        }
    }
    pub(super) fn drain(&mut self, buffer: &mut CaptureBuffer) -> io::Result<()> {
        let now = super::uptime_ms();
        if self.queue.iter().any(|event| {
            matches!(event,
            Event::PendingMouse { tick, .. } if now.saturating_sub(*tick)>=yalis_core::OWNER_STALL_MS)
        }) {
            self.fail("Mouse transition missing hook or Raw Input counterpart");
        }
        if let Some(reason) = self.failure {
            buffer.fail();
            return Err(io::Error::other(format!(
                "{reason}; events={}; hook_reports={}; raw_reports={}; local={}",
                self.queue.len(),
                self.hook_reports,
                self.raw_reports,
                self.native_mouse,
            )));
        }
        while !matches!(self.queue.front(), None | Some(Event::PendingMouse { .. })) {
            let event = self.queue.pop_front().unwrap();
            let (result, kind) = match event {
                Event::Key(code, down) => {
                    if yalis_windows_input::windows_to_hid(code).is_none() {
                        buffer.fail();
                        return Err(io::Error::other(
                            "Unvalidated key entered normalized history",
                        ));
                    }
                    (buffer.key(KEYBOARD, code, down), "keyboard")
                }
                Event::Button(button, down, native) => (
                    buffer.button_delivery(MOUSE, button, down, native),
                    "button",
                ),
                Event::Motion(0, 0) => (Ok(()), "neutral motion"),
                Event::Motion(x, y) => {
                    self.record_motion(x, y);
                    (buffer.motion(MOUSE, x, y), "motion")
                }
                Event::PendingMouse { .. } => unreachable!(),
                Event::Wheel(x, y) => (buffer.wheel(MOUSE, x, y), "wheel"),
            };
            result.map_err(|error| {
                io::Error::other(format!(
                    "Native {kind} normalization failed: {error:?}; pending={}; held={}",
                    self.queue.len(),
                    buffer.held_count()
                ))
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yalis_core::Input;
    use yalis_runtime::PhysicalInput;

    #[test]
    fn ctrl_f12_and_its_repeat_do_not_gate_the_plain_f12_switch() {
        let mut queue = HookQueue::new();
        let f12 = KeyCode::Scan {
            code: 0x58,
            extended: false,
        };
        let ctrl = KeyCode::Scan {
            code: 0x1d,
            extended: false,
        };
        queue.switch_binding(vec![f12]);
        queue.local_mouse(true);
        queue.key(ctrl, true);
        queue.key(f12, true);
        assert!(queue.native_mouse);
        queue.key(ctrl, false);
        queue.key(f12, true);
        assert!(
            queue.native_mouse,
            "A repeat after Ctrl release changed routing"
        );
        queue.key(f12, false);
        queue.key(f12, true);
        assert!(!queue.native_mouse);
    }

    #[test]
    fn suppressed_events_keep_order_without_a_raw_input_copy() {
        let mut queue = HookQueue::new();
        let key = KeyCode::Scan {
            code: 0x1e,
            extended: false,
        };
        for event in [
            Event::Key(key, true),
            Event::Key(key, true),
            Event::Motion(1, 0),
            Event::Motion(2, 0),
            Event::Button(1, true, false),
            Event::Motion(4, 0),
            Event::Button(1, false, false),
            Event::Key(key, false),
        ] {
            queue.push(event);
        }
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        let events: Vec<_> = buffer.drain().map(|event| event.input).collect();
        assert_eq!(
            events,
            [
                PhysicalInput::Down(Input::key(4)),
                PhysicalInput::Motion { x: 1, y: 0 },
                PhysicalInput::Motion { x: 2, y: 0 },
                PhysicalInput::Down(Input::Button(1)),
                PhysicalInput::Motion { x: 4, y: 0 },
                PhysicalInput::Up(Input::Button(1)),
                PhysicalInput::Up(Input::key(4))
            ]
        );
    }

    #[test]
    fn shortcut_blocks_native_mouse_before_the_owner_drains_its_queue() {
        let mut queue = HookQueue::new();
        let shortcut = KeyCode::Scan {
            code: 0x58,
            extended: false,
        };
        queue.switch_binding(vec![shortcut]);
        queue.local_mouse(true);
        queue.buttons = 1;
        queue.key(
            KeyCode::Scan {
                code: 0x1e,
                extended: false,
            },
            true,
        );
        queue.local_mouse(true);
        assert!(
            queue.native_mouse,
            "Ordinary pending typing must not interrupt Local movement"
        );
        queue.key(shortcut, true);
        assert!(!queue.native_mouse);
        assert_eq!(queue.quarantined, 1);
        queue.local_mouse(true);
        assert!(
            !queue.native_mouse,
            "An RPC callback cannot undo the queued switch barrier"
        );
        queue.key(shortcut, true);
        assert!(queue.switch_latched);
        queue.key(shortcut, false);
        assert!(!queue.switch_latched);
    }

    #[test]
    fn native_local_button_delivery_survives_normalization_without_a_copy() {
        let mut queue = HookQueue::new();
        queue.push(Event::Button(1, true, true));
        queue.push(Event::Button(1, true, true));
        queue.push(Event::Button(1, false, true));
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        let events: Vec<_> = buffer.drain().collect();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| event.delivered_locally));
    }

    #[test]
    fn raw_motion_and_discrete_events_keep_os_callback_order() {
        let mut queue = HookQueue::new();
        let key = KeyCode::Scan {
            code: 0x1e,
            extended: false,
        };
        queue.key(key, true);
        queue.raw_motion(1, 0);
        queue.push(Event::Button(1, true, false));
        queue.raw_motion(-1, 0);
        queue.key(key, false);
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        assert_eq!(
            buffer.drain().map(|e| e.input).collect::<Vec<_>>(),
            [
                PhysicalInput::Down(Input::key(4)),
                PhysicalInput::Motion { x: 1, y: 0 },
                PhysicalInput::Down(Input::Button(1)),
                PhysicalInput::Motion { x: -1, y: 0 },
                PhysicalInput::Up(Input::key(4)),
            ]
        );
        assert!(queue.drained());
    }

    #[test]
    fn extra_hooks_and_neutral_reports_cannot_invent_gaps_or_movement() {
        let mut queue = HookQueue::new();
        for _ in 0..MAX_RECORDS * 2 {
            queue.motion();
        }
        queue.raw_motion(0, 0);
        queue.raw_motion(1, 0);
        queue.raw_motion(0, 0);
        queue.raw_motion(-1, 0);
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        assert_eq!(
            buffer.drain().map(|e| e.input).collect::<Vec<_>>(),
            [
                PhysicalInput::Motion { x: 1, y: 0 },
                PhysicalInput::Motion { x: -1, y: 0 },
            ]
        );
        assert!(queue.drained());
        queue.local_mouse(true);
        queue.raw_motion(12, 0);
        assert!(queue.drained(), "Local mouse remains entirely native");
    }

    #[test]
    fn packet_movement_precedes_its_click_in_both_callback_orders() {
        let mut queue = HookQueue::new();
        let key = KeyCode::Scan {
            code: 0x1e,
            extended: false,
        };
        queue.mouse_side(MouseKind::Button(1, true), Some(false), None);
        queue.key(key, true);
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        assert_eq!(buffer.drain().count(), 0);
        assert!(!queue.drained());
        queue.raw_packet(12, 0, 1, 0);
        queue.drain(&mut buffer).unwrap();
        assert_eq!(
            buffer.drain().map(|e| e.input).collect::<Vec<_>>(),
            [
                PhysicalInput::Motion { x: 12, y: 0 },
                PhysicalInput::Down(Input::Button(1)),
                PhysicalInput::Down(Input::key(4)),
            ]
        );
        queue.raw_packet(-12, 0, 2, 0);
        queue.key(key, false);
        queue.mouse_side(MouseKind::Button(1, false), Some(false), None);
        queue.drain(&mut buffer).unwrap();
        assert_eq!(
            buffer.drain().map(|e| e.input).collect::<Vec<_>>(),
            [
                PhysicalInput::Motion { x: -12, y: 0 },
                PhysicalInput::Up(Input::Button(1)),
                PhysicalInput::Up(Input::key(4)),
            ]
        );
        queue.raw_packet(0, 0, 0x400, 0);
        assert!(queue.drained());
    }

    #[test]
    fn a_native_local_click_stays_before_a_shortcut_while_its_raw_packet_arrives() {
        let mut queue = HookQueue::new();
        let shortcut = KeyCode::Scan {
            code: 0x58,
            extended: false,
        };
        queue.switch_binding(vec![shortcut]);
        queue.local_mouse(true);
        queue.mouse_side(MouseKind::Button(1, true), Some(true), None);
        queue.key(shortcut, true);
        queue.raw_packet(12, 0, 1, 0);
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        let events: Vec<_> = buffer.drain().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].input, PhysicalInput::Down(Input::Button(1)));
        assert!(events[0].delivered_locally);
        assert_eq!(events[1].input, PhysicalInput::Down(Input::key(0x45)));
    }

    #[test]
    fn overflow_never_reallocates_or_repairs_missing_events() {
        let mut queue = HookQueue::new();
        let capacity = queue.queue.capacity();
        for _ in 0..=MAX_RECORDS {
            queue.push(Event::Button(1, true, false));
        }
        assert_eq!(queue.queue.capacity(), capacity);
        assert!(queue.drain(&mut CaptureBuffer::default()).is_err());
        let mut queue = HookQueue::new();
        for _ in 0..=MAX_RECORDS {
            queue.raw_motion(1, 0);
        }
        assert!(queue.drain(&mut CaptureBuffer::default()).is_err());
    }

    #[test]
    fn failed_second_owner_cannot_unbind_the_first() {
        let mut first = HookQueue::new();
        let mut second = HookQueue::new();
        first.bind().unwrap();
        assert!(second.bind().is_err());
        second.unbind();
        assert!(!HookQueue::available());
        first.unbind();
        assert!(HookQueue::available());
    }

    #[test]
    fn unsupported_remote_keys_cannot_fill_history_or_repeat_the_warning() {
        let mut queue = HookQueue::new();
        for _ in 0..MAX_RECORDS * 2 {
            assert!(!queue.unsupported_key(0x7e, 0, 0xc2, true));
        }
        assert!(!queue.unsupported_key(0x7e, 0, 0xc2, false));
        assert!(queue.drained());
        assert!(queue.failure.is_none());
        assert_eq!(queue.warnings().len(), 1);
        assert!(queue.warnings().is_empty());
        queue.key(
            KeyCode::Scan {
                code: 0x1e,
                extended: false,
            },
            true,
        );
        let mut buffer = CaptureBuffer::default();
        queue.drain(&mut buffer).unwrap();
        assert_eq!(
            buffer.drain().next().unwrap().input,
            PhysicalInput::Down(Input::key(4))
        );
        for vk in 1..=255 {
            queue.unsupported_key(0x7f, 0, vk, true);
        }
        assert_eq!(
            queue.warnings().len(),
            15,
            "Diagnostic identity cache is capped"
        );
        assert!(queue.failure.is_none());
    }

    #[test]
    fn unsupported_native_holds_keep_the_switch_local_without_failing_capture() {
        let mut queue = HookQueue::new();
        let shortcut = KeyCode::Scan {
            code: 0x58,
            extended: false,
        };
        queue.switch_binding(vec![shortcut]);
        queue.local_mouse(true);
        assert!(queue.unsupported_key(0x7e, 0, 0xc2, true));
        queue.key(shortcut, true);
        assert!(queue.native_mouse);
        assert!(queue.drained());
        assert!(queue.failure.is_none());
        assert!(queue.unsupported_key(0x7e, 0, 0xc2, false));
        queue.key(shortcut, true); // An autorepeat is still the blocked activation.
        queue.key(shortcut, false);
        assert!(queue.drained());
        queue.key(shortcut, true);
        assert!(!queue.native_mouse);
        assert!(!queue.drained());
    }

    #[test]
    fn unsupported_remote_holds_remain_quarantined_after_returning_local() {
        let mut queue = HookQueue::new();
        assert!(!queue.unsupported_key(0x7e, 0, 0xc2, true));
        queue.local_mouse(true);
        assert!(!queue.unsupported_key(0x7e, 0, 0xc2, true));
        assert!(!queue.unsupported_key(0x7e, 0, 0xc2, false));
        assert!(queue.unsupported_key(0x7e, 0, 0xc2, true));
        assert!(queue.unsupported_key(0x7e, 0, 0xc2, false));
        assert!(queue.drained());
    }
}

pub(super) unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Documented hook record on the installing thread. The bound box
    // outlives hooks. Queue capacity is reserved before installation; no IPC,
    // injection, allocation or mutable borrow crosses CallNextHookEx.
    unsafe {
        if code == HC_ACTION as i32 {
            let event = &*(l as *const KBDLLHOOKSTRUCT);
            if event.flags & LLKHF_INJECTED == 0 && super::capture::suppress() {
                let mut blocked = true;
                QUEUE.with(|queue| {
                    if let Some(queue) = queue.get().as_mut() {
                        let flags = if event.flags & LLKHF_EXTENDED != 0 {
                            2
                        } else {
                            0
                        };
                        match hook_key_code(event.scanCode as u16, flags, event.vkCode as u16) {
                            Ok(Some(key)) if yalis_windows_input::windows_to_hid(key).is_some() => {
                                queue.key(key, event.flags & LLKHF_UP == 0)
                            }
                            Ok(None) => (),
                            _ => {
                                blocked = !queue.unsupported_key(
                                    event.scanCode as u16,
                                    flags,
                                    event.vkCode as u16,
                                    event.flags & LLKHF_UP == 0,
                                );
                            }
                        }
                    }
                });
                if blocked {
                    return 1;
                }
            }
        }
        CallNextHookEx(null_mut(), code, w, l)
    }
}
pub(super) unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Same ownership rules as keyboard. Hooks decide native delivery;
    // WM_INPUT alone supplies relative motion. No native call is made while
    // borrowing the queue.
    unsafe {
        if code == HC_ACTION as i32 {
            let event = &*(l as *const MSLLHOOKSTRUCT);
            let injected = event.flags & LLMHF_INJECTED != 0;
            let armed = !injected && super::capture::suppress();
            let mut blocked = armed;
            QUEUE.with(|queue| {
                if let Some(queue) = queue.get().as_mut() {
                    if !armed {
                        return;
                    }
                    if w as u32 == WM_MOUSEMOVE {
                        blocked = !queue.native_mouse;
                        queue.motion();
                        return;
                    }
                    let value = (event.mouseData >> 16) as i16 as i32;
                    let captured = match w as u32 {
                        WM_LBUTTONDOWN => Some(Event::Button(1, true, false)),
                        WM_LBUTTONUP => Some(Event::Button(1, false, false)),
                        WM_RBUTTONDOWN => Some(Event::Button(2, true, false)),
                        WM_RBUTTONUP => Some(Event::Button(2, false, false)),
                        WM_MBUTTONDOWN => Some(Event::Button(3, true, false)),
                        WM_MBUTTONUP => Some(Event::Button(3, false, false)),
                        WM_XBUTTONDOWN | WM_XBUTTONUP if value == 1 || value == 2 => Some(
                            Event::Button((value + 3) as u16, w as u32 == WM_XBUTTONDOWN, false),
                        ),
                        WM_MOUSEWHEEL => Some(Event::Wheel(0, value)),
                        WM_MOUSEHWHEEL => Some(Event::Wheel(value, 0)),
                        _ => None,
                    };
                    if let Some(mut event) = captured {
                        if let Event::Button(button, down, native) = &mut event {
                            let bit = 1u8 << (*button - 1);
                            *native = queue.native_mouse && queue.quarantined & bit == 0;
                            blocked = !*native;
                            if *down {
                                queue.buttons |= bit;
                            } else {
                                queue.buttons &= !bit;
                                queue.quarantined &= !bit;
                            }
                        }
                        match event {
                            Event::Button(button, down, native) => queue.mouse_side(
                                MouseKind::Button(button, down),
                                Some(native),
                                None,
                            ),
                            Event::Wheel(x, y) => {
                                let native = queue.native_mouse;
                                blocked = !native;
                                queue.mouse_side(MouseKind::Wheel(x, y), Some(native), None);
                            }
                            _ => unreachable!(),
                        }
                    } else {
                        queue.fail("Unsupported mouse hook record");
                    }
                }
            });
            if blocked {
                return 1;
            }
        }
        CallNextHookEx(null_mut(), code, w, l)
    }
}

/// Raw mouse movement survives low-level mouse suppression on Windows. Append
/// counts in the same OS callback queue as discrete input; hook counts are not
/// a reliable packet index and must never manufacture a missing input gap.
pub(super) fn raw_mouse(x: i32, y: i32, flags: u16, value: i32) {
    QUEUE.with(|queue| {
        // SAFETY: Bound on this same thread; callbacks borrow only for enqueue.
        if let Some(queue) = unsafe { queue.get().as_mut() } {
            queue.raw_packet(x, y, flags, value);
        }
    });
}

pub(super) fn unsupported_raw_key(scan: u16, flags: u16, vk: u16) {
    QUEUE.with(|queue| {
        // SAFETY: Same-thread bounded diagnostic state, no allocation or FFI.
        if let Some(queue) = unsafe { queue.get().as_mut() } {
            queue.note_unsupported(scan, flags, vk);
        }
    });
}
