//! Keeps one router from taking the database away from all others.
//!
//! Whoever is too fast has to wait, and is never turned away: a router that
//! cannot get through while it tests a config goes back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// So many at once, and then one in each interval.
pub struct Pace {
    every: Duration,
    burst: u32,
    /// When it may do as many at once again.
    recovered: Instant,
}

impl Pace {
    pub fn new(burst: u32, every: Duration) -> Self {
        Self {
            every,
            burst,
            recovered: Instant::now(),
        }
    }

    /// When the next one may come, which can be in the past.
    pub fn next(&self) -> Instant {
        let ahead = self.every * (self.burst - 1);
        self.recovered.checked_sub(ahead).unwrap_or(self.recovered)
    }

    /// Whether it may go on now. If so, that counts.
    pub fn take(&mut self) -> bool {
        let now = Instant::now();
        if self.next() > now {
            return false;
        }
        self.recovered = self.recovered.max(now) + self.every;
        true
    }

    pub async fn wait(&mut self) {
        while !self.take() {
            tokio::time::sleep_until(self.next()).await;
        }
    }
}

/// While it tests a config, a router connects every two seconds at most. After
/// a restart of the server, all come at once, but each only counts for itself.
const HANDSHAKES: u32 = 60;
const HANDSHAKE_EVERY: Duration = Duration::from_secs(1);

/// The handshakes of each router, by its key.
#[derive(Default)]
pub struct Handshakes(Mutex<HashMap<Vec<u8>, Arc<tokio::sync::Mutex<Pace>>>>);

impl Handshakes {
    /// Only one at a time may use the database. They would wait for each other
    /// there anyway, but each with a connection that others need.
    pub fn of(&self, key: &[u8]) -> Arc<tokio::sync::Mutex<Pace>> {
        let mut all = self.0.lock().unwrap();
        if !all.contains_key(key) && all.len() == all.capacity() {
            // Before it grows: anyone can make up new keys.
            let now = Instant::now();
            all.retain(|_, pace| {
                Arc::strong_count(pace) > 1 || pace.try_lock().is_ok_and(|p| p.recovered > now)
            });
        }
        let new = || Pace::new(HANDSHAKES, HANDSHAKE_EVERY);
        let pace = all
            .entry(key.to_vec())
            .or_insert_with(|| Arc::new(new().into()));
        pace.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn recovers() {
        let mut pace = Pace::new(3, Duration::from_secs(2));
        assert_eq!(
            [(); 5].map(|()| pace.take()),
            [true, true, true, false, false]
        );
        let started = Instant::now();
        pace.wait().await;
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert!(!pace.take());
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!([(); 4].map(|()| pace.take()), [true, true, true, false]);
    }

    #[tokio::test(start_paused = true)]
    async fn forgets_routers() {
        let handshakes = Handshakes::default();
        for i in 0..10_000_u32 {
            handshakes.of(&i.to_be_bytes()).lock().await.wait().await;
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        assert!(handshakes.0.lock().unwrap().len() < 100);
    }
}
