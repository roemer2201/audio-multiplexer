//! Retry timing and stall detection for audio devices.
//!
//! Core Audio invalidates a stream not only when its device is removed, but
//! also when the device is reconfigured (for example a new sample rate) or
//! the audio service restarts. Microsoft recommends to open the same device
//! again in that case:
//! https://learn.microsoft.com/en-us/windows/win32/coreaudio/recovering-from-an-invalid-device-error
//!
//! This module only decides when to act, so it is testable without devices.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::config::Config;

/// Delays before consecutive attempts; the last one repeats.
const BACKOFF: [Duration; 6] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

/// Healthy time after which the next failure starts with the shortest delay
/// again. A device that opens but fails right away must not reset the delay.
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// Schedules restart attempts for one device.
#[derive(Default)]
pub struct Retry {
    attempts: usize,
    due: Option<Instant>,
    healthy_since: Option<Instant>,
}

impl Retry {
    /// Feed the current state regularly. Returns true when the caller should
    /// attempt a restart now.
    pub fn poll(&mut self, failed: bool, now: Instant) -> bool {
        if !failed {
            self.due = None;
            let since = *self.healthy_since.get_or_insert(now);
            if now.duration_since(since) >= STABLE_AFTER {
                self.attempts = 0;
            }
            return false;
        }
        self.healthy_since = None;
        match self.due {
            None => {
                self.due = Some(now + BACKOFF[self.attempts.min(BACKOFF.len() - 1)]);
                self.attempts += 1;
                false
            }
            Some(due) if now >= due => {
                self.due = None;
                true
            }
            Some(_) => false,
        }
    }

    /// Time until the next scheduled attempt, if one is pending.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.due.map(|due| due.saturating_duration_since(now))
    }
}

/// Schedule from the saved selection, not just the surviving workers.
/// A failed spawn or a transient enumeration failure can leave no worker
/// (and hence no statistics) for an output that should still be playing.
pub fn due_outputs(
    retries: &mut HashMap<String, Retry>,
    config: &Config,
    source: &str,
    healthy: impl Fn(&str) -> bool,
    now: Instant,
) -> Vec<String> {
    retries.retain(|id, _| id != source && config.target(id).is_some());
    let mut due = Vec::new();
    for target in &config.targets {
        if target.id == source {
            continue;
        }
        let retry = retries.entry(target.id.clone()).or_default();
        if retry.poll(!healthy(&target.id), now) {
            due.push(target.id.clone());
        }
    }
    due
}

/// What to do after a wait for the device event timed out.
#[derive(Debug, PartialEq, Eq)]
pub enum Timeout {
    KeepWaiting,
    /// Call into the device: an invalidated stream reports its error there.
    Probe,
    /// The device answers, but no longer asks for audio data.
    Stalled,
}

/// Detects an output whose buffer events stopped. A running shared-mode
/// stream signals once per device period (typically 10 ms), so consecutive
/// timeouts are abnormal. Counting timeouts instead of elapsed time keeps a
/// system sleep from looking like a stall.
pub struct EventWatch {
    probe_every: u32,
    stalled_after: u32,
    missed: u32,
}

impl EventWatch {
    /// `wait` is the timeout of a single wait for the device event.
    pub fn new(wait: Duration) -> Self {
        let waits = |total: Duration| (total.as_millis() / wait.as_millis().max(1)).max(1) as u32;
        Self {
            probe_every: waits(Duration::from_secs(1)),
            stalled_after: waits(Duration::from_secs(5)),
            missed: 0,
        }
    }

    pub fn signaled(&mut self) {
        self.missed = 0;
    }

    pub fn timed_out(&mut self) -> Timeout {
        self.missed += 1;
        if self.missed >= self.stalled_after {
            Timeout::Stalled
        } else if self.missed.is_multiple_of(self.probe_every) {
            Timeout::Probe
        } else {
            Timeout::KeepWaiting
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_workers_are_retried_until_recovered_or_deselected() {
        let mut config: Config = toml::from_str(
            "[[targets]]\nid='source'\n[[targets]]\nid='healthy'\n[[targets]]\nid='lost'",
        )
        .unwrap();
        let mut retries = HashMap::new();
        let start = Instant::now();
        let poll = |retries: &mut HashMap<String, Retry>, config: &Config, ms, recovered| {
            due_outputs(
                retries,
                config,
                "source",
                |id| id == "healthy" || recovered,
                start + Duration::from_millis(ms),
            )
        };
        assert!(poll(&mut retries, &config, 0, false).is_empty());
        assert_eq!(poll(&mut retries, &config, 500, false), ["lost"]);
        // The first spawn failed. No new hot-plug event arrived.
        assert!(poll(&mut retries, &config, 600, false).is_empty());
        assert_eq!(poll(&mut retries, &config, 1600, false), ["lost"]);
        assert!(poll(&mut retries, &config, 1700, true).is_empty());
        assert!(poll(&mut retries, &config, 1800, false).is_empty());
        config.targets.pop();
        assert!(poll(&mut retries, &config, 4000, false).is_empty());
        assert!(!retries.contains_key("lost"));
        assert!(!retries.contains_key("source"));
    }

    /// Polls a permanently failing device every 100 ms and returns the times
    /// of the attempts in milliseconds.
    fn attempts(retry: &mut Retry, start: Instant, duration: Duration) -> Vec<u128> {
        let mut result = Vec::new();
        let mut elapsed = Duration::ZERO;
        while elapsed <= duration {
            if retry.poll(true, start + elapsed) {
                result.push(elapsed.as_millis());
            }
            elapsed += Duration::from_millis(100);
        }
        result
    }

    #[test]
    fn delays_grow_to_a_fixed_maximum_and_never_end() {
        let times = attempts(
            &mut Retry::default(),
            Instant::now(),
            Duration::from_secs(120),
        );
        let gaps: Vec<u128> = times.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(times[0], 500);
        // The failed state is noticed one poll (100 ms) after each attempt.
        assert_eq!(gaps, [1100, 2100, 5100, 10100, 30100, 30100, 30100]);
    }

    #[test]
    fn short_recovery_keeps_the_delay_and_stable_recovery_resets_it() {
        let start = Instant::now();
        let mut retry = Retry::default();
        assert_eq!(
            attempts(&mut retry, start, Duration::from_secs(2)),
            [500, 1600]
        );

        let mut now = start + Duration::from_secs(3);
        assert!(!retry.poll(false, now));
        now += Duration::from_secs(1);
        assert!(!retry.poll(true, now));
        assert!(retry.remaining(now).unwrap() > Duration::from_secs(1));

        now += Duration::from_secs(1);
        assert!(!retry.poll(false, now));
        now += STABLE_AFTER;
        assert!(!retry.poll(false, now));
        assert_eq!(retry.remaining(now), None);
        assert!(!retry.poll(true, now));
        assert_eq!(retry.remaining(now), Some(BACKOFF[0]));
    }

    #[test]
    fn missing_events_are_probed_before_the_output_counts_as_stalled() {
        let mut watch = EventWatch::new(Duration::from_millis(50));
        let results: Vec<Timeout> = (0..100).map(|_| watch.timed_out()).collect();
        assert_eq!(results.iter().filter(|r| **r == Timeout::Probe).count(), 4);
        assert_eq!(results[18], Timeout::KeepWaiting);
        assert_eq!(results[19], Timeout::Probe);
        assert_eq!(results[98], Timeout::KeepWaiting);
        assert_eq!(results[99], Timeout::Stalled);
    }

    #[test]
    fn a_single_event_restarts_the_stall_detection() {
        let mut watch = EventWatch::new(Duration::from_millis(50));
        for _ in 0..99 {
            watch.timed_out();
        }
        watch.signaled();
        assert_eq!(watch.timed_out(), Timeout::KeepWaiting);
    }
}
