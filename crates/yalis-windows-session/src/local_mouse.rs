//! Source-only native Local mouse delivery. The routing projection still sees
//! button lifetimes, but must not inject copies of already delivered reports.
use std::{cell::Cell, collections::BTreeSet, io};
use yalis_windows_input::{NativeEvent, NativeSink};

pub(crate) struct LocalMouseSink<S: NativeSink> {
    inner: S,
    observing: Cell<bool>,
    preserve: Cell<bool>,
    native: BTreeSet<u16>,
}
impl<S: NativeSink> LocalMouseSink<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            observing: Cell::new(false),
            preserve: Cell::new(false),
            native: BTreeSet::new(),
        }
    }
    pub(crate) fn observe(&self, enabled: bool) {
        self.observing.set(enabled);
    }
    pub(crate) fn preserve_native_on_shutdown(&self) {
        self.preserve.set(true);
    }
    #[cfg(windows)]
    pub(crate) fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }
}
impl<S: NativeSink> NativeSink for LocalMouseSink<S> {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        if self.observing.get() {
            if events
                .iter()
                .any(|event| !matches!(event, NativeEvent::Button { button: 1..=5, .. }))
            {
                return Err(io::Error::other(
                    "Native Local observation must contain only mouse buttons",
                ));
            }
            for event in events {
                if let NativeEvent::Button { button, down } = event {
                    if *down {
                        self.native.insert(*button);
                    } else {
                        self.native.remove(button);
                    }
                }
            }
            return Ok(());
        }
        // At a switch the ordinary release-all balances native Local holds.
        // At a normal Local shutdown their physical releases remain native.
        let forwarded: Vec<_> = events
            .iter()
            .copied()
            .filter(|event| {
                if let NativeEvent::Button {
                    button,
                    down: false,
                } = event
                {
                    let native = self.native.remove(button);
                    return !(native && self.preserve.get());
                }
                true
            })
            .collect();
        if !forwarded.is_empty() {
            self.inner.emit(&forwarded)?;
        }
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        self.inner.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Sink(Vec<NativeEvent>);
    impl NativeSink for Sink {
        fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
            self.0.extend_from_slice(events);
            Ok(())
        }
    }
    fn button(button: u16, down: bool) -> NativeEvent {
        NativeEvent::Button { button, down }
    }
    #[test]
    fn native_clicks_are_not_reinjected_but_a_switch_balances_native_holds() {
        let mut sink = LocalMouseSink::new(Sink::default());
        sink.observe(true);
        sink.emit(&[button(1, true), button(1, false), button(2, true)])
            .unwrap();
        assert!(sink.inner.0.is_empty());
        sink.observe(false);
        sink.emit(&[button(2, false)]).unwrap();
        assert_eq!(sink.inner.0, [button(2, false)]);
        assert!(sink.native.is_empty());
    }
    #[test]
    fn normal_shutdown_preserves_native_holds_and_releases_injected_holds() {
        let mut sink = LocalMouseSink::new(Sink::default());
        sink.observe(true);
        sink.emit(&[button(1, true)]).unwrap();
        sink.observe(false);
        sink.emit(&[button(2, true)]).unwrap();
        sink.preserve_native_on_shutdown();
        sink.emit(&[button(1, false), button(2, false)]).unwrap();
        assert_eq!(sink.inner.0, [button(2, true), button(2, false)]);
    }
    #[test]
    fn native_observation_cannot_hide_keyboard_or_routed_movement() {
        let mut sink = LocalMouseSink::new(Sink::default());
        sink.observe(true);
        assert!(
            sink.emit(&[button(1, true), NativeEvent::Motion { x: 1, y: 0 }])
                .is_err()
        );
        assert!(sink.native.is_empty());
        assert!(sink.inner.0.is_empty());
    }
}
