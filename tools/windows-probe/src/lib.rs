//! Aggregate focused-window observations, not a keyboard capture backend.
//! Flags cannot attest input origin; native repeat proof also needs a feeder
//! trace showing one native down, no repeated application downs, and one up.

use serde::Serialize;

pub const OBSERVATION_LIMIT_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    Released,
    Closed,
    Escape,
    FocusLost,
    TimedOut,
    MessageLoopError,
}

#[derive(Debug, Default, Serialize)]
pub struct RepeatAudit {
    pub initial_down_messages: u64,
    pub repeat_messages: u64,
    pub repeat_units: u64,
    pub up_messages: u64,
    pub coalesced_messages: u64,
    pub anomalies: u64,
    pub unrelated_messages: u64,
    pub first_down_ms: Option<u64>,
    pub first_repeat_ms: Option<u64>,
    pub last_repeat_ms: Option<u64>,
    pub up_ms: Option<u64>,
    pub minimum_repeat_message_gap_ms: Option<u64>,
    pub maximum_repeat_message_gap_ms: Option<u64>,
    pub held: bool,
}

impl RepeatAudit {
    /// WM_KEYDOWN/WM_SYSKEYDOWN lParam bits 0..15 and 30, per Winuser.h.
    /// This observes virtual-key messages. It does not map characters/HID keys.
    pub fn down(&mut self, flags: u32, elapsed_ms: u64) {
        let count = u64::from(flags & 0xffff);
        let previous_down = flags & (1 << 30) != 0;
        if count == 0 || flags & (1 << 31) != 0 {
            self.anomalies += 1;
            return;
        }
        if count > 1 {
            self.coalesced_messages += 1;
        }
        let repeats = if previous_down {
            self.repeat_messages += 1;
            if !self.held {
                self.anomalies += 1;
            }
            count
        } else {
            self.initial_down_messages += 1;
            if self.held {
                self.anomalies += 1;
            }
            self.first_down_ms.get_or_insert(elapsed_ms);
            self.held = true;
            count - 1
        };
        self.repeat_units += repeats;
        if repeats != 0 {
            self.first_repeat_ms.get_or_insert(elapsed_ms);
            if let Some(last) = self.last_repeat_ms {
                if let Some(gap) = elapsed_ms.checked_sub(last) {
                    self.minimum_repeat_message_gap_ms = Some(
                        self.minimum_repeat_message_gap_ms
                            .map_or(gap, |g| g.min(gap)),
                    );
                    self.maximum_repeat_message_gap_ms = Some(
                        self.maximum_repeat_message_gap_ms
                            .map_or(gap, |g| g.max(gap)),
                    );
                } else {
                    self.anomalies += 1;
                }
            }
            self.last_repeat_ms = Some(elapsed_ms);
        }
    }

    pub fn up(&mut self, flags: u32, elapsed_ms: u64) {
        self.up_messages += 1;
        if !self.held || flags & 0xc000_0000 != 0xc000_0000 || flags & 0xffff != 1 {
            self.anomalies += 1;
        }
        if self.first_down_ms.is_some_and(|down| elapsed_ms < down) {
            self.anomalies += 1;
        }
        self.held = false;
        self.up_ms = Some(elapsed_ms);
    }

    pub fn balanced_hold(&self) -> bool {
        self.initial_down_messages == 1
            && self.up_messages == 1
            && self.anomalies == 0
            && self.unrelated_messages == 0
            && !self.held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_key_has_one_initial_down_native_repeat_messages_and_one_up() {
        let mut a = RepeatAudit::default();
        a.down(1, 0);
        a.down(0x4000_0001, 250);
        a.down(0x4000_0001, 283);
        a.up(0xc000_0001, 300);
        assert!(a.balanced_hold());
        assert_eq!(a.repeat_units, 2);
        assert_eq!(a.minimum_repeat_message_gap_ms, Some(33));
    }

    #[test]
    fn a_short_tap_is_balanced_without_claiming_repeat() {
        let mut a = RepeatAudit::default();
        a.down(1, 0);
        a.up(0xc000_0001, 50);
        assert!(a.balanced_hold());
        assert_eq!(a.repeat_units, 0);
    }

    #[test]
    fn repeated_initial_downs_are_detected() {
        let mut a = RepeatAudit::default();
        a.down(1, 0);
        a.down(1, 20);
        a.up(0xc000_0001, 40);
        assert!(!a.balanced_hold());
        assert_eq!(a.initial_down_messages, 2);
    }

    #[test]
    fn orphan_repeats_and_ups_are_incomplete_observations() {
        let mut a = RepeatAudit::default();
        a.down(0x4000_0001, 20);
        a.up(0xc000_0001, 30);
        assert!(!a.balanced_hold());
        assert!(a.anomalies > 0);
    }

    #[test]
    fn coalesced_counts_are_not_mistaken_for_individual_timing_samples() {
        let mut a = RepeatAudit::default();
        a.down(1, 0);
        a.down(0x4000_0005, 400);
        a.up(0xc000_0001, 500);
        assert!(a.balanced_hold());
        assert_eq!(a.repeat_units, 5);
        assert_eq!(a.repeat_messages, 1);
        assert_eq!(a.coalesced_messages, 1);
        assert_eq!(a.minimum_repeat_message_gap_ms, None);
    }

    #[test]
    fn invalid_flags_and_regressing_timestamps_are_reported() {
        let mut a = RepeatAudit::default();
        a.down(0, 0);
        a.down(0x8000_0001, 0);
        a.down(1, 10);
        a.down(0x4000_0001, 30);
        a.down(0x4000_0001, 20);
        a.up(1, 5);
        assert!(!a.balanced_hold());
        assert!(a.anomalies >= 4);
    }

    #[test]
    fn output_is_aggregate_only_and_never_attests_input_origin() {
        let value = serde_json::to_value(RepeatAudit::default()).unwrap();
        assert!(value.get("key_code").is_none());
        assert!(value.get("characters").is_none());
        assert!(value.get("native_repeat_passed").is_none());
    }
}
