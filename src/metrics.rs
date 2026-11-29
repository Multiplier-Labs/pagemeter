// SPDX-License-Identifier: MIT OR Apache-2.0

//! Process metrics in the Prometheus text exposition format (SPEC §12.3).

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::model::DropReason;

/// Latency histogram bucket upper bounds, in seconds.
const BUCKETS: [f64; 12] = [
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
];

#[derive(Debug, Default)]
pub struct Histogram {
    counts: [AtomicU64; BUCKETS.len()],
    count: AtomicU64,
    /// Sum in microseconds.
    sum_us: AtomicU64,
}

impl Histogram {
    pub fn observe(&self, d: Duration) {
        let secs = d.as_secs_f64();
        if let Some(i) = BUCKETS.iter().position(|b| secs <= *b) {
            self.counts[i].fetch_add(1, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_us
            .fetch_add(d.as_micros() as u64, Ordering::Relaxed);
    }

    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let sep = if labels.is_empty() { "" } else { "," };
        let mut cumulative = 0;
        for (i, b) in BUCKETS.iter().enumerate() {
            cumulative += self.counts[i].load(Ordering::Relaxed);
            let _ = writeln!(out, "{name}_bucket{{{labels}{sep}le=\"{b}\"}} {cumulative}");
        }
        let count = self.count.load(Ordering::Relaxed);
        let _ = writeln!(out, "{name}_bucket{{{labels}{sep}le=\"+Inf\"}} {count}");
        let sum = self.sum_us.load(Ordering::Relaxed) as f64 / 1e6;
        let braces = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{labels}}}")
        };
        let _ = writeln!(out, "{name}_sum{braces} {sum}");
        let _ = writeln!(out, "{name}_count{braces} {count}");
    }
}

#[derive(Debug, Default)]
pub struct Metrics {
    pub accepted: AtomicU64,
    dropped: [AtomicU64; DropReason::ALL.len()],
    pub queue_depth: AtomicUsize,
    pub queue_capacity: AtomicUsize,
    pub batch_write: Histogram,
    http: Mutex<Vec<(&'static str, &'static Histogram)>>,
}

impl Metrics {
    pub fn drop_hit(&self, reason: DropReason) {
        self.dropped[reason.index()].fetch_add(1, Ordering::Relaxed);
    }

    pub fn dropped(&self, reason: DropReason) -> u64 {
        self.dropped[reason.index()].load(Ordering::Relaxed)
    }

    pub fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Relaxed)
    }

    /// The latency histogram for a route, created on first use. Routes are a
    /// small fixed set, so histograms are leaked deliberately.
    pub fn http_route(&self, route: &'static str) -> &'static Histogram {
        let mut routes = self.http.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, h)) = routes.iter().find(|(r, _)| *r == route) {
            return h;
        }
        let h: &'static Histogram = Box::leak(Box::default());
        routes.push((route, h));
        h
    }

    /// Render all metrics. `db_size` is the database size in bytes.
    pub fn render(&self, db_size: u64) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str(
            "# HELP pagemeter_hits_accepted_total Hits accepted into the ingestion queue.\n",
        );
        out.push_str("# TYPE pagemeter_hits_accepted_total counter\n");
        let _ = writeln!(out, "pagemeter_hits_accepted_total {}", self.accepted());
        out.push_str("# HELP pagemeter_hits_dropped_total Hits dropped, by reason.\n");
        out.push_str("# TYPE pagemeter_hits_dropped_total counter\n");
        for r in DropReason::ALL {
            let _ = writeln!(
                out,
                "pagemeter_hits_dropped_total{{reason=\"{}\"}} {}",
                r.as_str(),
                self.dropped(r)
            );
        }
        out.push_str("# HELP pagemeter_queue_depth Hits waiting in the ingestion queue.\n");
        out.push_str("# TYPE pagemeter_queue_depth gauge\n");
        let _ = writeln!(
            out,
            "pagemeter_queue_depth {}",
            self.queue_depth.load(Ordering::Relaxed)
        );
        out.push_str("# HELP pagemeter_queue_capacity Capacity of the ingestion queue.\n");
        out.push_str("# TYPE pagemeter_queue_capacity gauge\n");
        let _ = writeln!(
            out,
            "pagemeter_queue_capacity {}",
            self.queue_capacity.load(Ordering::Relaxed)
        );
        out.push_str("# HELP pagemeter_batch_write_seconds Time to write one batch of hits.\n");
        out.push_str("# TYPE pagemeter_batch_write_seconds histogram\n");
        self.batch_write
            .render(&mut out, "pagemeter_batch_write_seconds", "");
        out.push_str("# HELP pagemeter_http_request_seconds HTTP request latency by route.\n");
        out.push_str("# TYPE pagemeter_http_request_seconds histogram\n");
        let routes = self.http.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (route, h) in routes {
            h.render(
                &mut out,
                "pagemeter_http_request_seconds",
                &format!("route=\"{route}\""),
            );
        }
        out.push_str("# HELP pagemeter_database_bytes Size of the database file and WAL.\n");
        out.push_str("# TYPE pagemeter_database_bytes gauge\n");
        let _ = writeln!(out, "pagemeter_database_bytes {db_size}");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_counters_and_histograms() {
        let m = Metrics::default();
        m.accepted.fetch_add(3, Ordering::Relaxed);
        m.drop_hit(DropReason::Bot);
        m.drop_hit(DropReason::Bot);
        m.batch_write.observe(Duration::from_millis(3));
        m.http_route("/api/event")
            .observe(Duration::from_micros(300));
        let text = m.render(4096);
        assert!(text.contains("pagemeter_hits_accepted_total 3\n"));
        assert!(text.contains("pagemeter_hits_dropped_total{reason=\"bot\"} 2\n"));
        assert!(text.contains("pagemeter_hits_dropped_total{reason=\"queue_full\"} 0\n"));
        assert!(text.contains("pagemeter_batch_write_seconds_bucket{le=\"0.005\"} 1\n"));
        assert!(text.contains("pagemeter_batch_write_seconds_bucket{le=\"0.0025\"} 0\n"));
        assert!(text.contains(
            "pagemeter_http_request_seconds_bucket{route=\"/api/event\",le=\"0.0005\"} 1\n"
        ));
        assert!(text.contains("pagemeter_database_bytes 4096\n"));
    }
}
