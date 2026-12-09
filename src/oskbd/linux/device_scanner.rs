//! A background thread that scans for input devices.
//!
//! Scanning (sleeping, then opening every node under /dev/input) can take up to
//! ~1 s. Doing it on the loop that reads key events stalls input, so the scan
//! runs here instead: callers send a request without blocking, and the finished
//! batch is handed back through a channel while a `mio::Waker` wakes the poll.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ScanRequest {
    /// Scan every device node and keep the ones that match the configuration.
    Autodetect,
    /// Try to open these specific paths.
    Paths(Vec<String>),
}

pub(super) struct DeviceScanner<T> {
    requests: Sender<ScanRequest>,
    results: Receiver<Vec<T>>,
}

impl<T: Send + 'static> DeviceScanner<T> {
    /// Spawns the thread "kanata-devscan". `scan` runs on that thread.
    pub(super) fn spawn(
        waker: mio::Waker,
        mut scan: impl FnMut(ScanRequest) -> Vec<T> + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, request_rx) = mpsc::channel::<ScanRequest>();
        let (result_tx, results) = mpsc::channel::<Vec<T>>();
        std::thread::Builder::new()
            .name("kanata-devscan".into())
            .spawn(move || {
                // Exits when the scanner is dropped (all senders gone).
                while let Ok(mut request) = request_rx.recv() {
                    // Coalesce requests that piled up during the last scan,
                    // keeping the newest one.
                    while let Ok(newer) = request_rx.try_recv() {
                        request = newer;
                    }
                    let found = scan(request);
                    if result_tx.send(found).is_err() {
                        return;
                    }
                    if let Err(e) = waker.wake() {
                        log::warn!("failed to wake the poll after a device scan: {e}");
                    }
                }
            })?;
        Ok(Self { requests, results })
    }

    /// Never blocks. If the thread is gone, logs an error and returns.
    pub(super) fn request(&self, request: ScanRequest) {
        if self.requests.send(request).is_err() {
            log::error!("device scan thread is not running; scan request dropped");
        }
    }

    /// Drains every finished batch without blocking.
    pub(super) fn take_results(&self) -> Vec<Vec<T>> {
        self.results.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mio::{Events, Poll, Token, Waker};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const WAKER_TOKEN: Token = Token(0);

    fn poll_and_waker() -> (Poll, Waker) {
        let poll = Poll::new().unwrap();
        let waker = Waker::new(poll.registry(), WAKER_TOKEN).unwrap();
        (poll, waker)
    }

    #[test]
    fn request_does_not_block_while_scanning() {
        let (_poll, waker) = poll_and_waker();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let scanner = DeviceScanner::spawn(waker, move |_| {
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(300));
            vec![1u8]
        })
        .unwrap();
        scanner.request(ScanRequest::Autodetect);
        // Wait until the scan is really running, however late the thread starts.
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        scanner.request(ScanRequest::Autodetect);
        // Far below the 300 ms scan, with headroom for loaded CI runners.
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn results_wake_the_poll() {
        let (mut poll, waker) = poll_and_waker();
        let scanner = DeviceScanner::spawn(waker, |_| vec![42u8]).unwrap();
        scanner.request(ScanRequest::Paths(vec!["/dev/input/fake".into()]));
        let mut events = Events::with_capacity(4);
        poll.poll(&mut events, Some(Duration::from_secs(2)))
            .unwrap();
        assert!(events.iter().any(|e| e.token() == WAKER_TOKEN));
        assert_eq!(scanner.take_results(), vec![vec![42u8]]);
    }

    #[test]
    fn requests_during_a_scan_are_coalesced() {
        let (_poll, waker) = poll_and_waker();
        let scans = Arc::new(AtomicUsize::new(0));
        let scans_in_thread = scans.clone();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let scanner = DeviceScanner::spawn(waker, move |_| {
            scans_in_thread.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(300));
            vec![0u8]
        })
        .unwrap();
        scanner.request(ScanRequest::Autodetect);
        // The first scan must be running before the burst, or the first
        // request would merge with it and the count would be 1.
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..5 {
            scanner.request(ScanRequest::Autodetect);
        }
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(scans.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn thread_exits_when_scanner_is_dropped() {
        let (_poll, waker) = poll_and_waker();
        let (tx, rx) = mpsc::channel::<()>();
        let scanner = DeviceScanner::spawn(waker, move |_| {
            let _keep = &tx;
            vec![0u8]
        })
        .unwrap();
        scanner.request(ScanRequest::Autodetect);
        drop(scanner);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
