//! rate limits per api key (PRD 06 section 5.2), as token buckets in memory.
//!
//! - ingest (`ingest:write`): 50 requests a second sustained, bursts up to 10x for 10 s (500)
//! - reads (`policy:read`, `ontology:read`, `read`): 60 a minute, burst 60
//! - writes from a browser embed (an end customer's invoice question): a sixth of the read
//!   rate, 10 a minute and a burst of 10 by default
//!
//! over the limit: 429 with Retry-After. the numbers are the Free plan's and can be
//! raised with `PRICELAB_KEY_INGEST_PER_SEC` and `PRICELAB_KEY_READS_PER_MIN`.
//! one bucket per key per instance: with several instances the limit is per
//! instance (a shared bucket store is a follow-up, see the cloud plan).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Ingest,
    Reads,
    Writes,
}

#[derive(Clone, Copy, Debug)]
pub struct LimitConfig {
    pub ingest_per_sec: f64,
    pub ingest_burst: f64,
    pub reads_per_min: f64,
    pub reads_burst: f64,
}

impl Default for LimitConfig {
    fn default() -> Self {
        Self { ingest_per_sec: 50.0, ingest_burst: 500.0, reads_per_min: 60.0, reads_burst: 60.0 }
    }
}

fn env_f64(k: &str) -> Option<f64> {
    std::env::var(k).ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v > 0.0)
}

impl LimitConfig {
    pub fn from_env() -> Self {
        let d = Self::default();
        let ingest = env_f64("PRICELAB_KEY_INGEST_PER_SEC").unwrap_or(d.ingest_per_sec);
        let reads = env_f64("PRICELAB_KEY_READS_PER_MIN").unwrap_or(d.reads_per_min);
        Self { ingest_per_sec: ingest, ingest_burst: ingest * 10.0, reads_per_min: reads, reads_burst: reads }
    }

    /// (tokens added per second, bucket size)
    fn of(&self, c: Class) -> (f64, f64) {
        match c {
            Class::Ingest => (self.ingest_per_sec, self.ingest_burst),
            Class::Reads => (self.reads_per_min / 60.0, self.reads_burst),
            Class::Writes => (self.reads_per_min / 360.0, (self.reads_burst / 6.0).max(1.0)),
        }
    }
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

/// buckets this many keys at most; past it, full buckets are dropped first
const MAX_BUCKETS: usize = 50_000;

pub struct Limiter {
    cfg: LimitConfig,
    buckets: Mutex<HashMap<(String, Class), Bucket>>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(LimitConfig::default())
    }
}

impl Limiter {
    pub fn new(cfg: LimitConfig) -> Self {
        Self { cfg, buckets: Mutex::new(HashMap::new()) }
    }

    /// take one token for this key. Err(seconds until one is free)
    pub fn take(&self, key_id: &str, class: Class, now: Instant) -> Result<(), u64> {
        let (rate, size) = self.cfg.of(class);
        let mut all = self.buckets.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if all.len() >= MAX_BUCKETS {
            all.retain(|(_, c), b| {
                let (r, s) = self.cfg.of(*c);
                b.tokens + now.saturating_duration_since(b.at).as_secs_f64() * r < s
            });
        }
        let b = all.entry((key_id.to_string(), class)).or_insert(Bucket { tokens: size, at: now });
        let elapsed = now.saturating_duration_since(b.at).as_secs_f64();
        b.tokens = (b.tokens + elapsed * rate).min(size);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            return Ok(());
        }
        // a whole number of seconds, at least 1 and at most a day: the cast cannot lose a sign or overflow
        let wait = ((1.0 - b.tokens) / rate).ceil().clamp(1.0, 86_400.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Err(wait as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_key_gets_its_burst_then_waits_and_refills_while_another_key_is_untouched() {
        let l = Limiter::new(LimitConfig { ingest_per_sec: 2.0, ingest_burst: 4.0, reads_per_min: 60.0, reads_burst: 1.0 });
        let t0 = Instant::now();
        for _ in 0..4 {
            assert!(l.take("k1", Class::Ingest, t0).is_ok());
        }
        assert_eq!(l.take("k1", Class::Ingest, t0), Err(1));
        assert!(l.take("k2", Class::Ingest, t0).is_ok(), "another key has its own bucket");
        assert!(l.take("k1", Class::Ingest, t0 + Duration::from_millis(500)).is_ok(), "half a second refills one");
        assert!(l.take("k1", Class::Reads, t0).is_ok(), "reads are a separate bucket");
        assert_eq!(l.take("k1", Class::Reads, t0), Err(1));
    }

    #[test]
    fn writes_have_their_own_smaller_bucket() {
        let l = Limiter::default();
        let t0 = Instant::now();
        for _ in 0..10 {
            assert!(l.take("k1", Class::Writes, t0).is_ok());
        }
        assert_eq!(l.take("k1", Class::Writes, t0), Err(6), "10 a minute: one every 6 s");
        assert!(l.take("k1", Class::Reads, t0).is_ok(), "reads are untouched by writes");
    }
}
