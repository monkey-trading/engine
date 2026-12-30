//! The capture of alerts, and of the lines that resolve them, for the tests that assert them.

use std::fmt::Debug;

use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::subscriber::DefaultGuard;
use tracing::{Event as LogEvent, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use crate::test_support::Alert;
use crate::test_tracing::keep_callsites_interested;
use crate::trusted_time::tests::logs::Logs;

/// Collects the fields of every event that carries the `key` field: `alert`, or `alert_resolved`.
struct AlertLayer(mpsc::UnboundedSender<Alert>, &'static str);

/// Records an event's fields as strings.
#[derive(Default)]
struct Fields(Alert);

impl<S: Subscriber> Layer<S> for AlertLayer {
    fn on_event(&self, event: &LogEvent<'_>, _: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.0.contains_key(self.1) {
            fields.0.insert("level".to_owned(), event.metadata().level().to_string());
            let _ = self.0.send(fields.0);
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

/// Routes this thread's logs to an alert collector until the guard drops. `#[tokio::test]` runs
/// every task on the test's thread, so the alerts of the tasks a test spawns all arrive.
pub fn capture_alerts() -> (DefaultGuard, mpsc::UnboundedReceiver<Alert>) {
    keep_callsites_interested();
    let (tx, rx) = mpsc::unbounded_channel();
    (tracing::subscriber::set_default(Registry::default().with(AlertLayer(tx, "alert"))), rx)
}

/// As `capture_alerts`, and every line at `debug` and above is also written to the returned `Logs`, for a test
/// whose failure message names what the node logged.
pub fn capture_alerts_and_logs() -> (DefaultGuard, mpsc::UnboundedReceiver<Alert>, Logs) {
    keep_callsites_interested();
    let (tx, rx) = mpsc::unbounded_channel();
    let logs = Logs::default();
    let writer = logs.clone();
    let lines = fmt::layer().with_writer(move || writer.clone()).with_ansi(false).with_filter(LevelFilter::DEBUG);
    let subscriber = Registry::default().with(AlertLayer(tx, "alert")).with(lines);
    (tracing::subscriber::set_default(subscriber), rx, logs)
}

/// Routes every thread's logs to an alert collector for the rest of the process, for a scenario whose
/// node runs on several threads, as `#[tokio::test(flavor = "multi_thread")]` and the sequencer's own
/// thread do, and which runs alone in its process. It sets the process's global subscriber, so it is
/// called once, before any other collector.
pub fn capture_alerts_everywhere() -> mpsc::UnboundedReceiver<Alert> {
    let (tx, rx) = mpsc::unbounded_channel();
    tracing::subscriber::set_global_default(Registry::default().with(AlertLayer(tx, "alert")))
        .expect("no other global subscriber");
    rx
}

/// As `capture_alerts_everywhere`, and the fields of every event that carries a `key` field arrive on the second
/// receiver. Every line at `info` and above is also written to standard error, so a run that fails shows what the
/// node did.
pub fn capture_alerts_and_field_everywhere(
    key: &'static str,
) -> (mpsc::UnboundedReceiver<Alert>, mpsc::UnboundedReceiver<Alert>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let (field_tx, field_rx) = mpsc::unbounded_channel();
    let lines = fmt::layer().with_writer(std::io::stderr).with_ansi(false).with_filter(LevelFilter::INFO);
    let subscriber = Registry::default().with(AlertLayer(tx, "alert")).with(AlertLayer(field_tx, key)).with(lines);
    tracing::subscriber::set_global_default(subscriber).expect("no other global subscriber");
    (rx, field_rx)
}

/// Collects the fields of every event that carries a `key` field, as `capture_alerts` does for alerts.
pub fn capture_field(key: &'static str) -> (DefaultGuard, mpsc::UnboundedReceiver<Alert>) {
    keep_callsites_interested();
    let (tx, rx) = mpsc::unbounded_channel();
    (tracing::subscriber::set_default(Registry::default().with(AlertLayer(tx, key))), rx)
}

/// As `capture_alerts`, and the events that end an alert's episode (those with an `alert_resolved`
/// field) arrive on the second receiver.
pub fn capture_alerts_and_resolutions() -> (DefaultGuard, mpsc::UnboundedReceiver<Alert>, mpsc::UnboundedReceiver<Alert>)
{
    keep_callsites_interested();
    let (alerts_tx, alerts) = mpsc::unbounded_channel();
    let (resolved_tx, resolved) = mpsc::unbounded_channel();
    let subscriber =
        Registry::default().with(AlertLayer(alerts_tx, "alert")).with(AlertLayer(resolved_tx, "alert_resolved"));
    (tracing::subscriber::set_default(subscriber), alerts, resolved)
}

/// As `capture_alerts_and_resolutions`, and every line at `info` and above is also written to standard error, for a
/// dev scenario whose run a person reads.
pub fn capture_alerts_and_resolutions_printed()
-> (DefaultGuard, mpsc::UnboundedReceiver<Alert>, mpsc::UnboundedReceiver<Alert>) {
    keep_callsites_interested();
    let (alerts_tx, alerts) = mpsc::unbounded_channel();
    let (resolved_tx, resolved) = mpsc::unbounded_channel();
    let lines = fmt::layer().with_writer(std::io::stderr).with_ansi(false).with_filter(LevelFilter::INFO);
    let subscriber = Registry::default()
        .with(AlertLayer(alerts_tx, "alert"))
        .with(AlertLayer(resolved_tx, "alert_resolved"))
        .with(lines);
    (tracing::subscriber::set_default(subscriber), alerts, resolved)
}
