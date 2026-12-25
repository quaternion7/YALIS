use std::collections::BTreeSet;
use yalis_core::{Change, Input};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub device: u8,
    pub data: Vec<u8>,
}

/// Bound one helper transaction while preserving every report and its order.
/// Each packet's held bit describes its own last report, not a later batch.
#[derive(Default)]
#[cfg(any(target_os = "android", test))]
pub(crate) struct ReportBatch {
    packet: Vec<u8>,
}
#[cfg(any(target_os = "android", test))]
impl ReportBatch {
    const LIMIT: usize = 1024;
    pub fn push(&mut self, report: Report, held: bool) -> Option<Vec<u8>> {
        if self.packet.is_empty() {
            self.packet.extend_from_slice(&[2, 0]);
        }
        let completed = if self.packet.len() + report.data.len() + 3 > Self::LIMIT {
            Some(std::mem::replace(&mut self.packet, vec![2, 0]))
        } else {
            None
        };
        self.packet[1] = u8::from(held);
        self.packet.push(report.device);
        self.packet
            .extend_from_slice(&(report.data.len() as u16).to_be_bytes());
        self.packet.extend_from_slice(&report.data);
        completed
    }
    pub fn finish(self) -> Option<Vec<u8>> {
        (self.packet.len() > 2).then_some(self.packet)
    }
}

/// Projection only. Android's input stack owns layout, cursor and native repeat.
#[derive(Clone, Default)]
pub struct HidState {
    keys: BTreeSet<u16>,
    consumers: BTreeSet<u16>,
    buttons: u16,
    horizontal: i64,
    vertical: i64,
    pub unsupported: u64,
}

impl HidState {
    /// Normalized Ctrl/Shift/Alt/Super bits, never the ordinary pressed keys.
    pub fn modifiers(&self) -> u8 {
        (0..4).fold(0, |mask, bit| {
            mask | (u8::from(
                self.keys.contains(&(0xe0 + bit)) || self.keys.contains(&(0xe4 + bit)),
            ) << bit)
        })
    }
    pub fn held(&self) -> bool {
        !self.keys.is_empty() || !self.consumers.is_empty() || self.buttons != 0
    }

    fn keyboard(&self) -> Report {
        let mut data = vec![0; 32];
        for &usage in &self.keys {
            data[usize::from(usage / 8)] |= 1 << (usage % 8);
        }
        Report { device: 1, data }
    }
    fn consumer(&self) -> Report {
        let mut data = vec![0; 64];
        for (index, usage) in self.consumers.iter().enumerate() {
            data[index * 2..index * 2 + 2].copy_from_slice(&usage.to_le_bytes());
        }
        Report { device: 3, data }
    }
    fn mouse(&self, x: i16, y: i16, vertical: i16, horizontal: i16) -> Report {
        let mut data = Vec::with_capacity(10);
        for value in [
            self.buttons,
            x as u16,
            y as u16,
            vertical as u16,
            horizontal as u16,
        ] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        Report { device: 2, data }
    }
    pub fn apply(&mut self, change: &Change) -> Vec<Report> {
        match *change {
            Change::Down { input, .. } | Change::Up { input, .. } => {
                let down = matches!(change, Change::Down { .. });
                match input {
                    Input::Key {
                        page: 7,
                        usage: 1..=255,
                    } => {
                        let Input::Key { usage, .. } = input else {
                            unreachable!()
                        };
                        if down {
                            self.keys.insert(usage);
                        } else {
                            self.keys.remove(&usage);
                        }
                        vec![self.keyboard()]
                    }
                    Input::Key {
                        page: 12,
                        usage: 1..=767,
                    } => {
                        let Input::Key { usage, .. } = input else {
                            unreachable!()
                        };
                        if down && self.consumers.len() >= 32 && !self.consumers.contains(&usage) {
                            self.unsupported += 1;
                            return Vec::new();
                        }
                        if down {
                            self.consumers.insert(usage);
                        } else {
                            self.consumers.remove(&usage);
                        }
                        vec![self.consumer()]
                    }
                    Input::Button(button @ 1..=16) => {
                        let mask = 1 << (button - 1);
                        if down {
                            self.buttons |= mask;
                        } else {
                            self.buttons &= !mask;
                        }
                        vec![self.mouse(0, 0, 0, 0)]
                    }
                    _ => {
                        self.unsupported += 1;
                        Vec::new()
                    }
                }
            }
            Change::Motion { x, y } => {
                // A malformed giant delta must not allocate/spin without a bound.
                if x.unsigned_abs() > 1_000_000 || y.unsigned_abs() > 1_000_000 {
                    self.unsupported += 1;
                    return Vec::new();
                }
                self.axes(i64::from(x), i64::from(y), 0, 0)
            }
            Change::Wheel {
                horizontal,
                vertical,
            } => {
                self.horizontal += i64::from(horizontal);
                self.vertical += i64::from(vertical);
                let h = self.horizontal / 120;
                let v = self.vertical / 120;
                self.horizontal %= 120;
                self.vertical %= 120;
                if h.unsigned_abs() > 1_000_000 || v.unsigned_abs() > 1_000_000 {
                    self.unsupported += 1;
                    return Vec::new();
                }
                self.axes(0, 0, v, h)
            }
        }
    }
    fn axes(&self, mut x: i64, mut y: i64, mut v: i64, mut h: i64) -> Vec<Report> {
        let mut reports = Vec::new();
        while x != 0 || y != 0 || v != 0 || h != 0 {
            let chunk = |n: i64| n.clamp(-32767, 32767) as i16;
            let (cx, cy, cv, ch) = (chunk(x), chunk(y), chunk(v), chunk(h));
            reports.push(self.mouse(cx, cy, cv, ch));
            x -= i64::from(cx);
            y -= i64::from(cy);
            v -= i64::from(cv);
            h -= i64::from(ch);
        }
        reports
    }
    pub fn release(&mut self) -> Vec<Report> {
        self.keys.clear();
        self.consumers.clear();
        self.buttons = 0;
        self.horizontal = 0;
        self.vertical = 0;
        vec![self.keyboard(), self.mouse(0, 0, 0, 0), self.consumer()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modifier_view_merges_both_sides_without_exposing_other_keys() {
        let mut state = HidState::default();
        for usage in [0xe0, 0xe4, 0xe5, 0xe2, 0xe7, 4] {
            state.apply(&Change::Down {
                input: Input::Key { page: 7, usage },
                press: u64::from(usage),
            });
        }
        assert_eq!(state.modifiers(), 15);
        state.apply(&Change::Up {
            input: Input::Key {
                page: 7,
                usage: 0xe0,
            },
            press: 0xe0,
        });
        assert_eq!(state.modifiers(), 15);
        state.release();
        assert_eq!(state.modifiers(), 0);
    }
    fn batched(changes: &[Change]) -> Vec<Vec<u8>> {
        let mut state = HidState::default();
        let mut batch = ReportBatch::default();
        let mut packets = Vec::new();
        for change in changes {
            for report in state.apply(change) {
                if let Some(packet) = batch.push(report, state.held()) {
                    packets.push(packet);
                }
            }
        }
        if let Some(packet) = batch.finish() {
            packets.push(packet);
        }
        packets
    }
    fn unpack(packet: &[u8]) -> Vec<Report> {
        assert_eq!(packet[0], 2);
        assert!(packet.len() <= ReportBatch::LIMIT);
        let mut reports = Vec::new();
        let mut bytes = &packet[2..];
        while !bytes.is_empty() {
            let length = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
            reports.push(Report {
                device: bytes[0],
                data: bytes[3..3 + length].to_vec(),
            });
            bytes = &bytes[3 + length..];
        }
        reports
    }
    #[test]
    fn helper_batch_keeps_click_motion_key_and_wheel_order() {
        let changes = [
            Change::Down {
                input: Input::Button(1),
                press: 1,
            },
            Change::Motion { x: 40, y: -12 },
            Change::Down {
                input: Input::key(4),
                press: 2,
            },
            Change::Wheel {
                horizontal: 0,
                vertical: 120,
            },
            Change::Up {
                input: Input::Button(1),
                press: 1,
            },
            Change::Up {
                input: Input::key(4),
                press: 2,
            },
        ];
        let mut single = HidState::default();
        let expected: Vec<_> = changes.iter().flat_map(|c| single.apply(c)).collect();
        let packets = batched(&changes);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0][1], 0);
        assert_eq!(unpack(&packets[0]), expected);
    }
    #[test]
    fn helper_batch_boundaries_cannot_advertise_a_future_release() {
        let changes: Vec<_> = (0..30)
            .map(|i| {
                if i % 2 == 0 {
                    Change::Down {
                        input: Input::key(4),
                        press: i + 1,
                    }
                } else {
                    Change::Up {
                        input: Input::key(4),
                        press: i,
                    }
                }
            })
            .collect();
        let packets = batched(&changes);
        assert_eq!(packets.len(), 2);
        assert_eq!(unpack(&packets[0]).len(), 29);
        assert_eq!(packets[0][1], 1);
        assert_eq!(packets[1][1], 0);
        assert_eq!(unpack(&packets[1]).len(), 1);
    }
    #[test]
    fn helper_motion_burst_keeps_every_delta_in_bounded_packets() {
        let changes: Vec<_> = (0..500).map(|_| Change::Motion { x: 3, y: -2 }).collect();
        let packets = batched(&changes);
        assert!(packets.len() < 10);
        let reports: Vec<_> = packets.iter().flat_map(|p| unpack(p)).collect();
        assert_eq!(reports.len(), 500);
        let sum = |offset| {
            reports
                .iter()
                .map(|r| i64::from(i16::from_le_bytes([r.data[offset], r.data[offset + 1]])))
                .sum::<i64>()
        };
        assert_eq!(sum(2), 1500);
        assert_eq!(sum(4), -1000);
        assert!(packets.iter().all(|p| p[1] == 0));
    }
    #[test]
    fn modifiers_and_more_than_six_keys_keep_physical_usages() {
        let mut state = HidState::default();
        for usage in [4, 5, 6, 7, 8, 9, 10, 0xe0, 0xe6] {
            state.apply(&Change::Down {
                input: Input::key(usage),
                press: 1,
            });
        }
        let report = state.keyboard();
        for usage in [4, 5, 6, 7, 8, 9, 10, 0xe0, 0xe6] {
            assert_ne!(report.data[usage / 8] & (1 << (usage % 8)), 0);
        }
        assert!(state.held());
        assert!(
            state
                .release()
                .iter()
                .all(|r| r.data.iter().all(|b| *b == 0))
        );
        assert!(!state.held());
    }
    #[test]
    fn motion_chunks_preserve_displacement_and_wheel_preserves_remainders() {
        let mut state = HidState::default();
        let reports = state.apply(&Change::Motion {
            x: 100_000,
            y: -50_000,
        });
        let sum = |offset| {
            reports
                .iter()
                .map(|r| i32::from(i16::from_le_bytes([r.data[offset], r.data[offset + 1]])))
                .sum::<i32>()
        };
        assert_eq!(sum(2), 100_000);
        assert_eq!(sum(4), -50_000);
        assert!(
            state
                .apply(&Change::Wheel {
                    horizontal: 0,
                    vertical: 60
                })
                .is_empty()
        );
        assert_eq!(
            state.apply(&Change::Wheel {
                horizontal: 0,
                vertical: 60
            })[0]
                .data[6],
            1
        );
        state.release();
        assert!(
            state
                .apply(&Change::Wheel {
                    horizontal: 0,
                    vertical: 60
                })
                .is_empty()
        );
    }
    #[test]
    fn unsupported_usage_is_counted_without_losing_existing_holds() {
        let mut state = HidState::default();
        state.apply(&Change::Down {
            input: Input::key(4),
            press: 1,
        });
        assert!(
            state
                .apply(&Change::Down {
                    input: Input::Key { page: 99, usage: 1 },
                    press: 2
                })
                .is_empty()
        );
        assert_eq!(state.unsupported, 1);
        assert!(state.held());
        let reports = state.apply(&Change::Up {
            input: Input::key(4),
            press: 1,
        });
        assert!(reports[0].data.iter().all(|b| *b == 0));
    }
}
