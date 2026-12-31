//! Holds the watcher's side of the route. It has the queue between the route and the poll loop, and it says how the loop
//! answers each submission.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use tokio::sync::mpsc;
use tracing::{Instrument as _, warn};
use x509_parser::prelude::{FromDer as _, X509Certificate};

use crate::custody::Observed;
use crate::limits::ThrottledAlert;
use crate::watch::chain::WatchChain;
use crate::watch::config::ListenSection;
use crate::watch::evidence::Answers;
use crate::watch::prove::Prover;
use crate::watch::prove::artefact::Signed;
use crate::watch::submit::limits::Window;
use crate::watch::submit::server::Listener;
use crate::watch::submit::{Check, Intake, UNREADABLE, VERDICT_WAIT, Verdict};

/// The most submissions that wait for the poll loop. The route answers 503 to one that finds the queue full.
const MOST_QUEUED: usize = 256;
/// How many submissions one poll answers at most, so a queue of checks cannot hold up the poll's proving.
const PER_POLL: usize = 8;
/// How long before its certificate expires the route raises its alert.
const EXPIRING: Duration = Duration::from_secs(14 * 24 * 3600);

/// Returns how many submissions can wait for the poll loop. The poll answers `PER_POLL` of them every `poll_interval`,
/// so a longer queue holds submissions that the route would answer 503 after `VERDICT_WAIT` anyway. A queue that holds
/// no more than the poll answers in that time refuses the rest at once.
pub(super) fn queue_length(poll_interval: Duration) -> usize {
    let polls = (VERDICT_WAIT.as_secs_f64() / poll_interval.as_secs_f64().max(0.001)).floor() as usize;
    (polls * PER_POLL).clamp(PER_POLL, MOST_QUEUED)
}

/// Creates the queue between the route and the poll loop, which holds `length` submissions.
pub(super) fn queue(length: usize) -> (mpsc::Sender<Check>, mpsc::Receiver<Check>) {
    mpsc::channel(length)
}

/// What the watcher holds of its listener. It holds the listener, which runs while the watcher does. When the config
/// sets `[prove.client]`, it also holds the submissions that wait for the poll loop, and the chain calls they may
/// spend.
pub(in crate::watch) struct Route {
    received: Option<mpsc::Receiver<Check>>,
    reads: Window,
    listener: Option<Listener>,
    /// When the served certificate expires, in seconds since the Unix epoch.
    not_after: Option<i64>,
    expiring: ThrottledAlert,
    /// The sender that marks the watcher's start as over, when the route accepts submissions.
    started: Option<tokio::sync::watch::Sender<bool>>,
}

impl Route {
    /// Binds the listener `listen` describes. It serves the status from `board`. With `answers`, it also accepts clients'
    /// records on the evidence route and appends the verified ones to that file. The queue of records that wait for the
    /// poll loop has the length that `queue_length` gives for `poll_interval`. That length is the number of records the
    /// poll answers within `VERDICT_WAIT`, from 8 to 256.
    /// Error cases:
    /// - the listener cannot be bound, or its certificate and key cannot be read
    pub(in crate::watch) async fn bind(
        listen: &ListenSection,
        answers: Option<PathBuf>,
        board: crate::watch::status::Board,
        poll_interval: Duration,
    ) -> anyhow::Result<Self> {
        let (intake, received) = match answers {
            Some(answers) => {
                let (sender, received) = queue(queue_length(poll_interval));
                let (intake, started) = Intake::new(listen, answers, sender).starting();
                (Some(intake), Some((received, started)))
            }
            None => (None, None),
        };
        let (received, started) = received.unzip();
        let listener = Listener::bind(listen, intake, board).await?;
        let not_after = expiry(&listen.certificate);
        let mut route = Self::from_parts(received, listen.chain_reads_per_minute, Some(listener), not_after);
        route.started = started;
        Ok(route)
    }

    /// Creates a route over `received` that allows `reads` chain calls a minute.
    pub(in crate::watch) fn from_parts(
        received: Option<mpsc::Receiver<Check>>,
        reads: u32,
        listener: Option<Listener>,
        not_after: Option<i64>,
    ) -> Self {
        let expiring = ThrottledAlert::new(
            "watch_submit_certificate_expiring",
            "the watcher's HTTPS certificate expires within 14 days; replace its files and restart the watcher",
        );
        Self { received, reads: Window::new(reads), listener, not_after, expiring, started: None }
    }

    /// Marks the watcher's start as over, from which the route passes submissions on to the poll loop.
    pub(in crate::watch) fn started(&self) {
        if let Some(started) = &self.started {
            started.send_replace(true);
        }
    }

    /// Returns whether the task that accepts connections has ended.
    pub(in crate::watch) fn ended(&self) -> bool {
        self.listener.as_ref().is_some_and(Listener::ended)
    }

    /// Returns the address the route listens on.
    #[cfg(test)]
    pub(in crate::watch) fn address(&self) -> Option<std::net::SocketAddr> {
        self.listener.as_ref().map(|listener| listener.address)
    }

    /// Raises the Warning `watch_submit_certificate_expiring` while the certificate has fewer than 14 days left, and
    /// after it has expired.
    pub(in crate::watch) fn check_certificate(&self, now: std::time::SystemTime) {
        let Some(not_after) = self.not_after else { return };
        let now = now.duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64);
        if expires_within_fourteen_days(not_after, now) {
            self.expiring.raise(&format!("it expires {}", if not_after > now { "soon" } else { "now" }));
        }
    }

    /// Answers up to `PER_POLL` of the submissions that wait, each with the check a line of the client's file passes.
    /// A submission whose client has given up is dropped without a check, which spends no reads. The rest wait for the
    /// next poll once the chain cannot be read.
    pub(in crate::watch) async fn serve(
        &mut self,
        (prover, chain, latest): (&mut Prover, &impl WatchChain, Option<&Observed>),
        answers: &Answers,
        attested: Option<&engine_wire::PqPublicKey>,
    ) {
        let Some(received) = self.received.as_mut() else { return };
        for _ in 0..PER_POLL {
            let Ok(check) = received.try_recv() else { return };
            if check.reply.is_closed() {
                continue;
            }
            let found = verdict((prover, chain, latest), answers, &check.signed, (&mut self.reads, attested))
                .instrument(check.span.clone())
                .await;
            // A route that gave up while the check ran has dropped its end.
            check.reply.send(found).ok();
            if found == Verdict::Unavailable(UNREADABLE) {
                return;
            }
        }
    }
}

/// Returns whether a certificate that expires at `not_after` has fewer than 14 days left at `now`, both in seconds since
/// the Unix epoch, or has expired.
fn expires_within_fourteen_days(not_after: i64, now: i64) -> bool {
    not_after - now < EXPIRING.as_secs() as i64
}

/// Returns when the certificate in the PEM file at `path` expires, in seconds since the Unix epoch. A file that does
/// not parse gives none, as the listener has refused it already.
fn expiry(path: &std::path::Path) -> Option<i64> {
    let der = CertificateDer::pem_file_iter(path).ok()?.next()?.ok()?;
    match X509Certificate::from_der(&der) {
        Ok((_, certificate)) => Some(certificate.validity().not_after.timestamp()),
        Err(e) => {
            warn!("the watcher's HTTPS certificate has no readable expiry date: {e}");
            None
        }
    }
}

/// Returns what the watcher finds of `signed`, a submission. It may hold the record already in its file of kept
/// answers, or it checks the record over the block the last poll read.
async fn verdict(
    (prover, chain, latest): (&mut Prover, &impl WatchChain, Option<&Observed>),
    answers: &Answers,
    signed: &Signed,
    (reads, attested): (&mut Window, Option<&engine_wire::PqPublicKey>),
) -> Verdict {
    // A record that waits for its write is not stored yet, so its submission is checked and appended too.
    if answers.holds(signed) && !answers.writing() {
        return Verdict::Known;
    }
    // The poll passes over a line older than every answer held once as many are held as can be.
    if answers.older_than_held(signed) {
        return Verdict::Invalid("the watcher holds newer answers than this one, and passes over it");
    }
    let Some(observed) = latest else { return Verdict::Unavailable("the watcher has not read the chain yet") };
    prover.submitted(chain, observed, signed, (reads, attested), Instant::now()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_holds_what_the_poll_answers_within_the_wait() {
        let secs = Duration::from_secs;
        assert_eq!(queue_length(secs(5)), 48, "six polls of eight in 30 seconds");
        assert_eq!(queue_length(secs(30)), 8);
        assert_eq!(queue_length(secs(120)), 8, "at least one poll's answers");
        assert_eq!(queue_length(Duration::from_millis(100)), 256, "capped");
    }

    #[test]
    fn a_certificate_is_expiring_for_its_last_fourteen_days_and_after() {
        let day = 24 * 3600;
        let now = 1_800_000_000;
        assert!(!expires_within_fourteen_days(now + 14 * day, now), "exactly 14 days left is not yet");
        assert!(expires_within_fourteen_days(now + 14 * day - 1, now));
        assert!(expires_within_fourteen_days(now, now), "expiring now");
        assert!(expires_within_fourteen_days(now - day, now), "expired");
    }

    #[test]
    fn the_expiry_of_a_certificate_file_is_read_from_its_first_certificate() {
        let dir = crate::test_support::scratch_dir("watch-submit-expiry");
        std::fs::create_dir_all(&dir).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
        params.not_after = rcgen::date_time_ymd(2031, 1, 2);
        std::fs::write(dir.join("cert.pem"), params.self_signed(&key).unwrap().pem()).unwrap();
        // 2031-01-02T00:00:00Z.
        assert_eq!(expiry(&dir.join("cert.pem")), Some(1_925_078_400));
        assert_eq!(expiry(&dir.join("missing.pem")), None);
    }
}
