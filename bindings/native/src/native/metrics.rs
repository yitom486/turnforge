//! Per-turn accounting. Correlation keys stay private and never enter Chord.
use super::stdio::ToolCallStatus;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
#[cfg(feature = "chord")]
use turnforge::chord::{Observer, Publisher};
use turnforge::{ToolStats, UsageScope, UsageSnapshot};

#[cfg(feature = "chord")]
pub type MetricsObserver = Observer<TurnMetrics, ToolTiming>;

/// Observations only. Consult the durable receipt for execution status.
#[cfg(feature = "chord")]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnMetrics {
    pub tools: ToolStats,
    pub context_used: Option<u64>,
    pub context_limit: Option<u64>,
    /// Native intervals are independent. Never add session totals to turn usage.
    pub usage: Vec<(UsageScope, UsageSnapshot)>,
    /// Local prompt duration, absent on replay or interruption of the observer.
    pub elapsed_ms: Option<u64>,
}

/// One terminal tool observation. No timing is inferred from a pending request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolTiming {
    pub failed: bool,
    pub elapsed_ms: Option<u64>,
}

#[derive(Default)]
enum Call {
    #[default]
    Pending,
    Running(Instant),
    Done,
}

pub(crate) struct Meter {
    calls: HashMap<String, Call>,
    tools: ToolStats,
    #[cfg(feature = "chord")]
    snapshot: TurnMetrics,
    #[cfg(feature = "chord")]
    feed: Publisher<TurnMetrics, ToolTiming>,
}

fn millis(d: Duration) -> u64 {
    d.as_millis().try_into().unwrap_or(u64::MAX)
}

impl Meter {
    pub(crate) fn new() -> Self {
        Self {
            calls: HashMap::new(),
            tools: ToolStats::default(),
            #[cfg(feature = "chord")]
            snapshot: TurnMetrics::default(),
            #[cfg(feature = "chord")]
            feed: Publisher::new(TurnMetrics::default(), 32).expect("valid event capacity"),
        }
    }

    #[cfg(feature = "chord")]
    pub(crate) fn observer(&self) -> MetricsObserver {
        self.feed.observer()
    }

    fn publish(&mut self) {
        #[cfg(feature = "chord")]
        {
            self.snapshot.tools = self.tools;
            self.feed.set_state(self.snapshot.clone());
        }
    }

    pub(crate) fn lagged(&mut self) {
        if !self.tools.partial {
            self.tools.partial = true;
            self.publish();
        }
    }

    #[cfg(feature = "chord")]
    pub(crate) fn context(&mut self, used: u64, limit: u64) {
        if limit != 0
            && (self.snapshot.context_used, self.snapshot.context_limit)
                != (Some(used), Some(limit))
        {
            self.snapshot.context_used = Some(used);
            self.snapshot.context_limit = Some(limit);
            self.publish();
        }
    }

    pub(crate) fn tool(&mut self, id: &str, status: Option<ToolCallStatus>) {
        self.observe(id, status, Instant::now());
    }

    fn observe(&mut self, id: &str, status: Option<ToolCallStatus>, now: Instant) {
        // Bound retained provider data independently of the number of deltas.
        if id.is_empty()
            || id.len() > 512
            || (self.calls.len() >= 4096 && !self.calls.contains_key(id))
        {
            self.lagged();
            return;
        }
        let previous = self.calls.len();
        let call = self.calls.entry(id.to_owned()).or_default();
        if matches!(call, Call::Done) {
            return;
        }
        let terminal = match status {
            Some(ToolCallStatus::InProgress) if matches!(call, Call::Pending) => {
                *call = Call::Running(now);
                None
            }
            Some(status @ (ToolCallStatus::Completed | ToolCallStatus::Failed)) => {
                let failed = status == ToolCallStatus::Failed;
                if failed {
                    self.tools.failed += 1;
                } else {
                    self.tools.completed += 1;
                }
                let elapsed_ms = match call {
                    Call::Running(start) => {
                        let duration = millis(now.saturating_duration_since(*start));
                        self.tools.timed += 1;
                        self.tools.elapsed_ms =
                            Some(self.tools.elapsed_ms.unwrap_or(0).saturating_add(duration));
                        Some(duration)
                    }
                    _ => None,
                };
                *call = Call::Done;
                Some(ToolTiming { failed, elapsed_ms })
            }
            _ => None,
        };
        if previous != self.calls.len() || terminal.is_some() {
            self.tools.observed = self.calls.len() as u64;
            self.publish();
        }
        #[cfg(feature = "chord")]
        if let Some(event) = terminal {
            self.feed.emit(event);
        }
    }

    pub(crate) fn finish(
        &mut self,
        elapsed: Duration,
        usage: impl IntoIterator<Item = (UsageScope, UsageSnapshot)>,
    ) {
        self.tools.record();
        for (scope, sample) in usage {
            sample.record(scope);
            #[cfg(feature = "chord")]
            {
                if let Some(used) = sample.context_used.and_then(|v| v.try_into().ok()) {
                    self.snapshot.context_used = Some(used);
                }
                if let Some(limit) = sample
                    .context_limit
                    .and_then(|v| v.try_into().ok())
                    .filter(|v| *v > 0)
                {
                    self.snapshot.context_limit = Some(limit);
                }
                self.snapshot.usage.push((scope, sample));
            }
        }
        #[cfg(feature = "chord")]
        {
            self.snapshot.elapsed_ms = Some(millis(elapsed));
            self.publish();
        }
        #[cfg(not(feature = "chord"))]
        let _ = elapsed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "chord")]
    #[test]
    fn slow_windows_can_recover_counts_without_fabricating_times() {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut meter = Meter::new();
        let view = meter.observer();
        let mut events = view.subscribe().unwrap();
        for id in 0..40 {
            meter.tool(&id.to_string(), Some(ToolCallStatus::Completed));
        }
        assert!(matches!(events.try_recv(), Err(TryRecvError::Lagged(_))));
        let stats = view.snapshot().tools;
        assert_eq!(stats.completed, 40);
        assert_eq!(stats.elapsed_ms, None);
        assert!(!stats.partial);
        meter.lagged();
        assert!(view.snapshot().tools.partial);
    }

    #[test]
    fn progress_never_resets_a_timer_or_reopens_finished_ids() {
        use ToolCallStatus::*;
        let mut meter = Meter::new();
        let start = Instant::now();
        for (ms, status) in [
            (0, Pending),
            (5, InProgress),
            (8, InProgress),
            (15, Failed),
            (21, Completed),
        ] {
            meter.observe("private", Some(status), start + Duration::from_millis(ms));
        }
        meter.tool("pending", Some(Pending));
        meter.tool("pending", Some(Completed));
        meter.tool("no-start", Some(Completed));
        meter.tool("unfinished", None);
        assert_eq!(
            meter.tools,
            ToolStats {
                observed: 4,
                completed: 2,
                failed: 1,
                timed: 1,
                elapsed_ms: Some(10),
                partial: false
            }
        );
        assert_eq!(meter.tools.unresolved(), 1);
        meter.tool(&"x".repeat(513), Some(Completed));
        assert!(meter.tools.partial);
        assert_eq!(meter.tools.observed, 4);
    }
}
