//! process counters for /metrics, in the Prometheus text format. counts only: no
//! workspace ids, no customer names, no keys.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub struct Counters {
    pub http: [AtomicU64; 5],
    pub refused_role: AtomicU64,
    pub rate_limited: AtomicU64,
    pub purged: AtomicU64,
}

pub static C: Counters = Counters {
    http: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
    refused_role: AtomicU64::new(0),
    rate_limited: AtomicU64::new(0),
    purged: AtomicU64::new(0),
};

pub fn response(status: u16) {
    let class = (status / 100).clamp(1, 5) as usize - 1;
    C.http[class].fetch_add(1, Relaxed);
    match status {
        403 => C.refused_role.fetch_add(1, Relaxed),
        429 => C.rate_limited.fetch_add(1, Relaxed),
        _ => 0,
    };
}

pub fn render(store: &str, workspaces: usize, db_up: bool) -> String {
    let mut out = String::new();
    out.push_str("# HELP pricelab_http_responses_total responses by status class\n# TYPE pricelab_http_responses_total counter\n");
    for (i, n) in C.http.iter().enumerate() {
        let _ = writeln!(out, "pricelab_http_responses_total{{class=\"{}xx\"}} {}", i + 1, n.load(Relaxed));
    }
    let _ = write!(
        out,
        "# HELP pricelab_refused_total requests refused (403)\n# TYPE pricelab_refused_total counter\npricelab_refused_total {}\n\
         # HELP pricelab_rate_limited_total requests over a key's limit (429)\n# TYPE pricelab_rate_limited_total counter\npricelab_rate_limited_total {}\n\
         # HELP pricelab_workspaces_purged_total workspaces hard deleted by this process\n# TYPE pricelab_workspaces_purged_total counter\npricelab_workspaces_purged_total {}\n\
         # HELP pricelab_workspaces_loaded workspaces in this process's memory\n# TYPE pricelab_workspaces_loaded gauge\npricelab_workspaces_loaded {workspaces}\n\
         # HELP pricelab_store_up the store answers (1) or not (0)\n# TYPE pricelab_store_up gauge\npricelab_store_up{{store=\"{store}\"}} {}\n",
        C.refused_role.load(Relaxed),
        C.rate_limited.load(Relaxed),
        C.purged.load(Relaxed),
        u8::from(db_up),
    );
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_text_is_prometheus_shaped_and_names_no_workspace() {
        super::response(200);
        super::response(429);
        let t = super::render("sqlite", 3, true);
        assert!(t.contains("pricelab_http_responses_total{class=\"2xx\"}"));
        assert!(t.contains("pricelab_workspaces_loaded 3"));
        assert!(t.contains("pricelab_store_up{store=\"sqlite\"} 1"));
        assert!(t.lines().all(|l| l.starts_with('#') || l.starts_with("pricelab_")));
    }
}
