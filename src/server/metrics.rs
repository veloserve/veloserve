//! Process-wide server counters
//!
//! A [`RequestHandler`](crate::server::RequestHandler) is constructed per
//! request in `handle_request`, so any counter that has to outlive a single
//! request cannot live on the handler. These counters are therefore held in a
//! process-global [`SERVER_METRICS`] and read back by `GET /api/v1/metrics`.

use std::sync::atomic::{AtomicU64, Ordering};

/// Counters shared by every request this process serves.
pub struct ServerMetrics {
    requests_total: AtomicU64,
}

impl ServerMetrics {
    /// Create a zeroed set of counters.
    pub const fn new() -> Self {
        Self {
            requests_total: AtomicU64::new(0),
        }
    }

    /// Count one request entering the handler.
    ///
    /// This sits on the hot path, so it is a single relaxed increment: the
    /// counter is only ever read for reporting and never orders other memory.
    pub fn record_request(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Requests handled since the process started.
    pub fn requests_total(&self) -> u64 {
        self.requests_total.load(Ordering::Relaxed)
    }
}

impl Default for ServerMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// The counters for this process.
pub static SERVER_METRICS: ServerMetrics = ServerMetrics::new();

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn starts_at_zero() {
        let metrics = ServerMetrics::new();
        assert_eq!(metrics.requests_total(), 0);
    }

    #[test]
    fn counts_every_recorded_request() {
        let metrics = ServerMetrics::new();
        for _ in 0..7 {
            metrics.record_request();
        }
        assert_eq!(metrics.requests_total(), 7);
    }

    #[test]
    fn counts_are_not_lost_across_threads() {
        let metrics = Arc::new(ServerMetrics::new());
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let metrics = Arc::clone(&metrics);
                std::thread::spawn(move || {
                    for _ in 0..1_000 {
                        metrics.record_request();
                    }
                })
            })
            .collect();

        for thread in threads {
            thread.join().expect("counter thread panicked");
        }

        assert_eq!(metrics.requests_total(), 8_000);
    }
}
