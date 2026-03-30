use std::time::Duration;

use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{Level, event};

#[must_use]
pub fn init_recorder() -> Snapshotter {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    recorder
        .install()
        .expect("failed to install metrics recorder");
    snapshotter
}

fn flush_metrics(snapshotter: &Snapshotter) {
    let snapshot = snapshotter.snapshot();
    for (key, _unit, _desc, value) in snapshot.into_vec() {
        let name = key.key().name();
        let labels: Vec<String> = key
            .key()
            .labels()
            .map(|l| format!("{}={}", l.key(), l.value()))
            .collect();
        let label_str = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{}}}", labels.join(","))
        };

        match value {
            DebugValue::Counter(v) => {
                event!(
                    Level::INFO,
                    metric = format!("{name}{label_str}"),
                    value = v,
                    "counter"
                );
            }
            DebugValue::Gauge(v) => {
                event!(
                    Level::INFO,
                    metric = format!("{name}{label_str}"),
                    value = format!("{v:?}"),
                    "gauge"
                );
            }
            DebugValue::Histogram(ref vals) => {
                event!(
                    Level::INFO,
                    metric = format!("{name}{label_str}"),
                    count = vals.len(),
                    "histogram"
                );
            }
        }
    }
}

#[must_use]
pub fn spawn_flush_task(snapshotter: Snapshotter, cancel: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    flush_metrics(&snapshotter);
                    break;
                }
                _ = interval.tick() => {
                    flush_metrics(&snapshotter);
                }
            }
        }
    })
}
