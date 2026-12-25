//! Source-side tap/hold semantics, independent of any GUI or network task.
//!
//! The capture adapter passes physical transitions after repeat filtering.
//! Menu actions are intent only: they never grant a route or input freshness.
pub use yalis_wire::interaction::SelectorAction;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Pending { since: u64 },
    Open { since: u64 },
    Submitted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectorIntent {
    pub activation: u64,
    pub gesture: u64,
    pub action: SelectorAction,
}

pub const SELECTOR_HOLD_MS: u64 = 300;
pub const SELECTOR_LIFETIME_MS: u64 = 30_000;

/// One owner-thread gesture. `trigger` accepts aggregated chord edges, never
/// source repeat ticks. After a terminal action, only the matching coordinator
/// completion/cancellation may reset it. This prevents duplicate commits.
pub struct SelectorGesture {
    state: State,
    trigger_held: bool,
    pointer_confirm: bool,
}
impl Default for SelectorGesture {
    fn default() -> Self {
        Self {
            state: State::Idle,
            trigger_held: false,
            pointer_confirm: false,
        }
    }
}
impl SelectorGesture {
    pub fn modal(&self) -> bool {
        matches!(
            self.state,
            State::Pending { .. } | State::Open { .. } | State::Submitted
        )
    }
    pub fn external_open(&mut self, now: u64) {
        self.state = State::Open { since: now };
        self.pointer_confirm = true;
    }
    pub fn pointer_down(&mut self, button: u16) -> Option<SelectorAction> {
        if !self.open() || !self.pointer_confirm {
            return None;
        }
        match button {
            1 => self.submit(SelectorAction::PointerConfirm),
            2 => self.submit(SelectorAction::Cancel),
            _ => None,
        }
    }
    pub fn open(&self) -> bool {
        matches!(self.state, State::Open { .. })
    }
    pub fn cancel(&mut self) -> Option<SelectorAction> {
        if matches!(self.state, State::Pending { .. } | State::Open { .. }) {
            self.submit(SelectorAction::Cancel)
        } else {
            None
        }
    }
    pub fn pending(&self) -> bool {
        matches!(self.state, State::Pending { .. })
    }
    pub fn trigger(&mut self, down: bool, now: u64) -> Option<SelectorAction> {
        if self.trigger_held == down {
            return None;
        }
        self.trigger_held = down;
        match (self.state, down) {
            (State::Idle, true) => {
                self.pointer_confirm = true;
                self.state = State::Pending { since: now };
                None
            }
            (State::Pending { since }, false) => {
                if now.saturating_sub(since) < SELECTOR_HOLD_MS {
                    self.state = State::Idle;
                    Some(SelectorAction::TogglePrevious)
                } else {
                    self.state = State::Open { since: now };
                    Some(SelectorAction::Open)
                }
            }
            (State::Open { .. }, true) => self.submit(SelectorAction::Confirm),
            _ => None,
        }
    }
    pub fn tick(&mut self, now: u64) -> Option<SelectorAction> {
        match self.state {
            State::Pending { since } if now.saturating_sub(since) >= SELECTOR_HOLD_MS => {
                self.state = State::Open { since: now };
                Some(SelectorAction::Open)
            }
            State::Open { since } if now.saturating_sub(since) >= SELECTOR_LIFETIME_MS => {
                self.submit(SelectorAction::Cancel)
            }
            _ => None,
        }
    }
    /// Physical digits and F1-F9 are aliases inside a selector gesture. Compact
    /// keyboards apply Fn in firmware, so Fn+number can arrive as an F key.
    pub fn key_down(&mut self, usage: u16, shift: bool) -> Option<SelectorAction> {
        let index = match usage {
            0x1e..=0x26 => Some(usize::from(usage - 0x1e)),
            0x3a..=0x42 => Some(usize::from(usage - 0x3a)),
            _ => None,
        };
        if let Some(index) = index {
            return if self.pending() {
                self.submit(SelectorAction::FastChoose { index })
            } else if self.open() {
                self.submit(SelectorAction::Choose { index })
            } else {
                None
            };
        }
        if !self.open() {
            return None;
        }
        match usage {
            0x28 | 0x58 => self.submit(SelectorAction::Confirm),
            0x2b => Some(SelectorAction::Step { reverse: shift }),
            0x29 => self.submit(SelectorAction::Cancel),
            _ => None,
        }
    }
    fn submit(&mut self, action: SelectorAction) -> Option<SelectorAction> {
        self.state = State::Submitted;
        Some(action)
    }
    /// Do not clear trigger_held: a delayed release/repeat after cancellation
    /// belongs to the old physical activation, not a fresh tap.
    pub fn finish(&mut self) {
        self.state = State::Idle;
    }
    /// An unavailable numbered entry leaves the menu usable. The physical
    /// digit remains quarantined by capture until released.
    pub fn retry(&mut self, now: u64) -> bool {
        if self.state != State::Submitted {
            return false;
        }
        self.state = State::Open { since: now };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_keyboard_f_keys_match_numbers_while_trigger_stays_held() {
        for base in [0x1e, 0x3a] {
            for index in 0..9 {
                for open in [false, true] {
                    let usage = base + index as u16;
                    let mut g = SelectorGesture::default();
                    assert_eq!(g.key_down(usage, false), None);
                    g.trigger(true, 0);
                    if open {
                        assert_eq!(g.tick(300), Some(SelectorAction::Open));
                    }
                    let expected = if open {
                        SelectorAction::Choose { index }
                    } else {
                        SelectorAction::FastChoose { index }
                    };
                    assert_eq!(g.key_down(usage, false), Some(expected));
                    assert_eq!(g.key_down(usage, false), None);
                    assert_eq!(g.trigger(false, 350), None);
                }
            }
        }
    }
    #[test]
    fn number_during_initial_hold_selects_without_open_or_release() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 10);
        assert!(g.modal());
        assert_eq!(
            g.key_down(0x20, false),
            Some(SelectorAction::FastChoose { index: 2 })
        );
        assert_eq!(g.key_down(0x20, false), None);
        assert_eq!(g.trigger(false, 30), None);
        assert_eq!(g.tick(400), None);
    }
    #[test]
    fn enter_keypad_enter_and_pointer_confirm_open_device_selector() {
        for usage in [0x28, 0x58] {
            let mut g = SelectorGesture::default();
            g.trigger(true, 0);
            g.tick(300);
            assert_eq!(g.key_down(usage, false), Some(SelectorAction::Confirm));
            assert_eq!(g.key_down(usage, false), None);
        }
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        g.tick(300);
        assert_eq!(g.pointer_down(1), Some(SelectorAction::PointerConfirm));
        assert_eq!(g.pointer_down(1), None);
    }
    #[test]
    fn tap_once_and_source_repeats_are_inert() {
        let mut g = SelectorGesture::default();
        assert_eq!(g.trigger(true, 0), None);
        assert_eq!(g.trigger(true, 10), None);
        assert_eq!(g.trigger(false, 20), Some(SelectorAction::TogglePrevious));
        assert_eq!(g.trigger(false, 30), None);
        assert_eq!(g.trigger(true, 40), None);
        assert_eq!(g.trigger(false, 50), Some(SelectorAction::TogglePrevious));
    }
    #[test]
    fn initial_release_leaves_menu_open_second_press_confirms_once() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        assert_eq!(g.tick(SELECTOR_HOLD_MS - 1), None);
        assert_eq!(g.tick(SELECTOR_HOLD_MS), Some(SelectorAction::Open));
        assert_eq!(g.trigger(false, SELECTOR_HOLD_MS + 1), None);
        assert!(g.modal());
        assert_eq!(g.trigger(true, 500), Some(SelectorAction::Confirm));
        assert_eq!(g.trigger(true, 510), None);
        assert_eq!(g.trigger(false, 520), None);
        assert_eq!(g.key_down(0x1e, false), None);
    }
    #[test]
    fn release_after_an_owner_stall_opens_instead_of_accidental_tap() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        assert_eq!(g.trigger(false, 1000), Some(SelectorAction::Open));
        assert_eq!(g.tick(1001), None);
        assert!(g.modal());
    }
    #[test]
    fn tab_shift_tab_digits_and_escape_only_apply_inside_menu() {
        let mut g = SelectorGesture::default();
        assert_eq!(g.key_down(0x1e, false), None);
        assert_eq!(g.key_down(0x29, false), None);
        g.trigger(true, 0);
        g.tick(300);
        g.trigger(false, 301);
        assert_eq!(
            g.key_down(0x2b, false),
            Some(SelectorAction::Step { reverse: false })
        );
        assert_eq!(
            g.key_down(0x2b, true),
            Some(SelectorAction::Step { reverse: true })
        );
        assert_eq!(
            g.key_down(0x26, false),
            Some(SelectorAction::Choose { index: 8 })
        );
        assert_eq!(g.key_down(0x29, false), None);
        g.finish();
        g.trigger(true, 400);
        g.tick(700);
        g.trigger(false, 701);
        assert_eq!(g.key_down(0x29, false), Some(SelectorAction::Cancel));
    }
    #[test]
    fn cancellation_does_not_turn_the_remaining_hold_into_another_tap() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        g.tick(300);
        g.finish();
        assert_eq!(g.trigger(true, 400), None);
        assert_eq!(g.trigger(false, 401), None);
        assert_eq!(g.trigger(true, 402), None);
        assert_eq!(g.trigger(false, 403), Some(SelectorAction::TogglePrevious));
    }
    #[test]
    fn rejected_number_keeps_menu_open_without_replaying_the_choice() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        g.tick(300);
        g.trigger(false, 301);
        assert_eq!(
            g.key_down(0x26, false),
            Some(SelectorAction::Choose { index: 8 })
        );
        assert!(g.retry(302));
        assert!(!g.retry(303));
        assert_eq!(
            g.key_down(0x2b, false),
            Some(SelectorAction::Step { reverse: false })
        );
        assert_eq!(g.trigger(true, 304), Some(SelectorAction::Confirm));
    }
    #[test]
    fn forgotten_menu_has_one_bounded_cancel() {
        let mut g = SelectorGesture::default();
        g.trigger(true, 0);
        g.tick(300);
        g.trigger(false, 301);
        assert_eq!(
            g.tick(SELECTOR_LIFETIME_MS + 300),
            Some(SelectorAction::Cancel)
        );
        assert_eq!(g.tick(SELECTOR_LIFETIME_MS + 301), None);
    }
}
