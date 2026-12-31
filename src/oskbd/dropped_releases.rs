//! Key releases that could not reach the macOS output sink, kept so they can
//! be written again once the sink is back.
//!
//! The Karabiner DriverKit client keeps its own set of held keys and posts
//! the whole set in every keyboard report. While the sink is disconnected,
//! its `send_key` returns before touching that set. A release written during
//! the outage is therefore lost and the key stays in the set: every report
//! after the sink comes back still holds it down, so macOS sees the key as
//! held until it is pressed and released again.
//!
//! The event loop in `src/kanata/macos.rs` releases tracked keys when it
//! notices the outage, but a disconnect that ends before it next checks
//! `output_ready()` goes unnoticed, and that cleanup never runs. See
//! jtroo/kanata#2224.

// Used by the macOS DriverKit output only; elsewhere it is compiled for its
// tests.
#![cfg_attr(
    any(
        not(target_os = "macos"),
        feature = "simulated_output",
        feature = "passthru_ahk"
    ),
    allow(dead_code)
)]

/// Keys whose release was dropped and is still owed to the sink.
#[derive(Debug)]
pub(crate) struct DroppedReleases<K> {
    keys: Vec<K>,
}

impl<K: Copy + PartialEq> DroppedReleases<K> {
    pub(crate) fn new() -> Self {
        Self { keys: Vec::new() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Note a write that did not reach the sink.
    ///
    /// A dropped release leaves the key held in the client, so it is owed.
    /// A dropped press leaves the client's set as it was: if a release was
    /// owed, the key is held in the client and kanata now holds it too, so
    /// nothing is owed any more.
    pub(crate) fn dropped(&mut self, key: K, is_release: bool) {
        if is_release {
            if !self.keys.contains(&key) {
                self.keys.push(key);
            }
        } else {
            self.keys.retain(|k| *k != key);
        }
    }

    /// Note a press or release of `key` that reached the sink: the client's
    /// set now agrees with kanata about `key`.
    pub(crate) fn written(&mut self, key: K) {
        self.keys.retain(|k| *k != key);
    }

    /// Write each owed release with `send`, oldest first.
    ///
    /// Stops at the first error, keeping that key and the ones after it for
    /// the next attempt. Returns the keys that were released, and the error
    /// if there was one.
    pub(crate) fn resend<E>(
        &mut self,
        mut send: impl FnMut(K) -> Result<(), E>,
    ) -> (Vec<K>, Option<E>) {
        let mut sent = Vec::new();
        let mut error = None;
        for &key in &self.keys {
            match send(key) {
                Ok(()) => sent.push(key),
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        self.keys.drain(..sent.len());
        (sent, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSFT: u32 = 0xe1;
    const RSFT: u32 = 0xe5;
    const A: u32 = 0x04;

    #[test]
    fn a_dropped_release_is_owed_until_resent() {
        let mut owed = DroppedReleases::new();
        owed.dropped(RSFT, true);
        assert!(!owed.is_empty());

        let mut written = Vec::new();
        let (sent, error) = owed.resend(|k| -> Result<(), ()> {
            written.push(k);
            Ok(())
        });
        assert_eq!(written, vec![RSFT]);
        assert_eq!(sent, vec![RSFT]);
        assert!(error.is_none());
        assert!(owed.is_empty());
    }

    #[test]
    fn a_dropped_press_is_not_owed() {
        let mut owed = DroppedReleases::new();
        owed.dropped(A, false);
        assert!(owed.is_empty());
    }

    #[test]
    fn a_dropped_press_after_a_dropped_release_cancels_it() {
        // The client still holds the key from before the outage, and kanata
        // holds it again: both agree, nothing to release.
        let mut owed = DroppedReleases::new();
        owed.dropped(RSFT, true);
        owed.dropped(RSFT, false);
        assert!(owed.is_empty());
    }

    #[test]
    fn a_write_that_reaches_the_sink_settles_the_key() {
        let mut owed = DroppedReleases::new();
        owed.dropped(RSFT, true);
        owed.dropped(LSFT, true);
        owed.written(RSFT);
        let (sent, _) = owed.resend(|_| -> Result<(), ()> { Ok(()) });
        assert_eq!(sent, vec![LSFT]);
    }

    #[test]
    fn a_key_released_twice_is_owed_once() {
        let mut owed = DroppedReleases::new();
        owed.dropped(RSFT, true);
        owed.dropped(RSFT, true);
        let (sent, _) = owed.resend(|_| -> Result<(), ()> { Ok(()) });
        assert_eq!(sent, vec![RSFT]);
    }

    #[test]
    fn a_failed_resend_keeps_the_rest_for_later() {
        let mut owed = DroppedReleases::new();
        owed.dropped(LSFT, true);
        owed.dropped(RSFT, true);
        owed.dropped(A, true);

        // The sink drops again after the first release goes out.
        let mut calls = 0;
        let (sent, error) = owed.resend(|_| {
            calls += 1;
            if calls == 1 {
                Ok(())
            } else {
                Err("not connected")
            }
        });
        assert_eq!(sent, vec![LSFT]);
        assert_eq!(error, Some("not connected"));

        let (sent, error) = owed.resend(|_| -> Result<(), &str> { Ok(()) });
        assert_eq!(sent, vec![RSFT, A]);
        assert!(error.is_none());
        assert!(owed.is_empty());
    }

    #[test]
    fn nothing_owed_sends_nothing() {
        let mut owed: DroppedReleases<u32> = DroppedReleases::new();
        let (sent, error) = owed.resend(|_| -> Result<(), ()> { panic!("nothing to send") });
        assert!(sent.is_empty());
        assert!(error.is_none());
    }
}
