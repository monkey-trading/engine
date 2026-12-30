//! This module is the local backend, which proves a step on the machine that the side runs on. It runs the
//! `engine-guest` host tool with the releases' guest programs (`guest/`).
//!
//! For each step, the backend writes the guest's input into a directory of its own under the work directory, named by
//! the statement's hash. It then runs `engine-guest prove`, which proves the step through SP1's prover and checks the
//! proof. The backend passes the release's program hash as `--program`. `engine-guest prove` then rejects a guest of
//! any other program before any prover starts. The backend then runs `engine-guest parts`, which cuts the proof into
//! the parts that the verifier's transactions carry. Each command's output goes to a log file in the step's directory.
//!
//! A restart does not repeat hours of work. Parts that are already in the step's directory, with the step's statement,
//! are read back without proving. A saved proof whose parts are missing is cut again without proving.
//!
//! Each command runs in a process group of its own. A command that runs past its time limit, or whose task is dropped,
//! is killed with its whole group, so a wrapper's child dies with the wrapper. The proof's limit is the queue's, which
//! moves when a game whose window closes later asks for the proof.
//!
//! The backend reads nothing of the chain. The caller checks the release's recorded program against the backend's
//! guests (`crate::dispute::prove::release`).

use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use alloy::primitives::{B256, keccak256};
use anyhow::{Context, bail, ensure};
use futures_util::future::BoxFuture;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::process::Command;
use tracing::{info, warn};

use crate::config::LocalProver;
use crate::dispute::prove::Step;
use crate::dispute::prove::parts::Proof;
use crate::dispute::prove::queue::{Backend, Limit};

/// How long `engine-guest program` may take. It sets the guest up without proving, which takes seconds.
const PROGRAM_TIMEOUT: Duration = Duration::from_secs(600);
/// How long `engine-guest parts` may take. It reads a proof of a few MiB and writes its parts.
const PARTS_TIMEOUT: Duration = Duration::from_secs(600);
/// The most bytes of a failed command's log that an error quotes, from the log's end.
const LOG_TAIL: u64 = 2_048;

/// The local backend's tool, guests and work directory, and each guest's program hash once read.
#[derive(Clone, Debug)]
pub(crate) struct Local {
    engine_guest: PathBuf,
    guests: Vec<PathBuf>,
    work_dir: PathBuf,
    programs: Arc<tokio::sync::OnceCell<Vec<(B256, PathBuf)>>>,
}

/// Kills a command's process group when it drops while armed. A command that exits disarms it, as its group may then
/// be gone and its id reused.
struct Group(Option<Pid>);

impl Local {
    /// Returns the backend that `section` configures.
    pub(crate) fn new(section: &LocalProver) -> Self {
        Self {
            engine_guest: section.engine_guest.clone(),
            guests: section.guests.clone(),
            work_dir: section.work_dir.clone(),
            programs: Default::default(),
        }
    }

    /// Returns each guest's program hash beside its path, which `engine-guest program` prints once for each guest.
    /// Error cases:
    /// - the tool fails for a guest, runs past `PROGRAM_TIMEOUT`, or prints no program hash
    async fn guests(&self) -> anyhow::Result<&[(B256, PathBuf)]> {
        let read = self.programs.get_or_try_init(|| async {
            let mut programs = Vec::with_capacity(self.guests.len());
            for guest in &self.guests {
                programs.push((self.program_of(guest).await?, guest.clone()));
            }
            anyhow::Ok(programs)
        });
        Ok(read.await?.as_slice())
    }

    /// Returns the program hash of the guest at `guest`, as `engine-guest program` prints it.
    /// Error cases:
    /// - the tool fails, runs past `PROGRAM_TIMEOUT`, or prints no program hash
    async fn program_of(&self, guest: &Path) -> anyhow::Result<B256> {
        let child = Command::new(&self.engine_guest)
            .arg("program")
            .arg(guest)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .with_context(|| format!("starting {}", self.engine_guest.display()))?;
        let mut group = Group::of(&child);
        let output = tokio::time::timeout(PROGRAM_TIMEOUT, child.wait_with_output())
            .await
            .with_context(|| format!("engine-guest program {} ran past its time", guest.display()))?;
        group.0 = None;
        let output = output.context("waiting for engine-guest program")?;
        ensure!(output.status.success(), "engine-guest program {} failed with {}", guest.display(), output.status);
        let printed = String::from_utf8_lossy(&output.stdout);
        printed.trim().parse().with_context(|| format!("engine-guest program printed no program hash: {printed:?}"))
    }

    /// Proves `step` with the guest of `program` within `limit`, as `Backend::prove` describes.
    /// Error cases:
    /// - the backend holds no guest of `program`
    /// - a file cannot be written or read, a command fails or runs past its time limit, or the parts state another
    ///   statement than the step's
    async fn proved(self, step: Arc<Step>, program: B256, limit: Limit) -> anyhow::Result<Proof> {
        let guests = self.guests().await?;
        let guest = guests.iter().find(|(held, _)| *held == program).map(|(_, guest)| guest.clone());
        let guest = guest.with_context(|| format!("no guest of program {program} among {}", self.guests.len()))?;
        let dir = self.work_dir.join(hex::encode(keccak256(&step.statement)));
        let (input, proof, parts) = (dir.join("input"), dir.join("proof"), dir.join("parts"));
        if let Ok(read) = read(&parts).await
            && read.statement == step.statement
        {
            info!(dir = %dir.display(), "reading back the step's proof made before");
            return Ok(read);
        }
        if tokio::fs::try_exists(&proof).await.unwrap_or(false) {
            match self.cut(&dir, step.statement.as_slice()).await {
                Ok(read) => {
                    info!(dir = %dir.display(), "cut the step's proof saved before into its parts");
                    return Ok(read);
                }
                Err(e) => warn!(dir = %dir.display(), "the saved proof does not cut into the step's parts: {e:#}"),
            }
        }
        tokio::fs::create_dir_all(&dir).await.with_context(|| format!("creating {}", dir.display()))?;
        let staged = dir.join("input.partial");
        tokio::fs::write(&staged, &step.input).await.with_context(|| format!("writing {}", staged.display()))?;
        tokio::fs::rename(&staged, &input).await.with_context(|| format!("moving {}", staged.display()))?;
        let program = program.to_string();
        let prove = [
            OsStr::new("prove"),
            guest.as_os_str(),
            input.as_os_str(),
            proof.as_os_str(),
            OsStr::new("--program"),
            OsStr::new(&program),
        ];
        self.run(&prove, &dir.join("prove.log"), limit).await?;
        self.cut(&dir, step.statement.as_slice()).await
    }

    /// Cuts the proof saved in the step's directory `dir` into its parts, and returns them once they state `statement`.
    /// `engine-guest parts` replaces the parts' directory whole.
    /// Error cases:
    /// - the tool fails or runs past `PARTS_TIMEOUT`, the parts cannot be read, or they state another statement
    async fn cut(&self, dir: &Path, statement: &[u8]) -> anyhow::Result<Proof> {
        let (proof, parts) = (dir.join("proof"), dir.join("parts"));
        let cut = [OsStr::new("parts"), proof.as_os_str(), parts.as_os_str()];
        self.run(&cut, &dir.join("parts.log"), fixed(PARTS_TIMEOUT)).await?;
        let read = read(&parts).await?;
        ensure!(read.statement == statement, "the proof states another statement than the one computed natively");
        Ok(read)
    }

    /// Runs `engine-guest` with `args` in a process group of its own, its output to the file at `log`, until the time
    /// that `limit` holds. A command that runs past that time, or whose future is dropped, is killed with its group. A
    /// limit that moves while the command runs moves the time the command is killed at.
    /// Error cases:
    /// - the tool cannot start, exits other than successfully, or runs past its limit
    async fn run(&self, args: &[&OsStr], log: &Path, mut limit: Limit) -> anyhow::Result<()> {
        let file = tokio::fs::File::create(log).await.with_context(|| format!("creating {}", log.display()))?;
        let file = file.into_std().await;
        let mut child = Command::new(&self.engine_guest)
            .args(args)
            .stdin(Stdio::null())
            .stdout(file.try_clone().context("sharing the log file")?)
            .stderr(file)
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .with_context(|| format!("starting {}", self.engine_guest.display()))?;
        let mut group = Group::of(&child);
        let what = args.first().map(|arg| arg.to_string_lossy().into_owned()).unwrap_or_default();
        let (began, mut moving) = (tokio::time::Instant::now(), true);
        let waited = loop {
            let until = *limit.borrow_and_update();
            tokio::select! {
                waited = child.wait() => break waited,
                () = tokio::time::sleep_until(until) => {
                    if *limit.borrow() > until {
                        continue;
                    }
                    drop(group);
                    child.kill().await.with_context(|| format!("stopping engine-guest {what}"))?;
                    let ran = began.elapsed().as_secs();
                    bail!("engine-guest {what} ran past its limit, after {ran} s; its output is in {}", log.display());
                }
                // A limit whose sender is gone stays where it is.
                changed = limit.changed(), if moving => moving = changed.is_ok(),
            }
        };
        group.0 = None;
        let status = waited.with_context(|| format!("waiting for engine-guest {what}"))?;
        ensure!(status.success(), "engine-guest {what} failed with {status}: {}", tail(log));
        Ok(())
    }
}

impl Group {
    /// Returns the guard of `child`'s process group, armed. The group's id is its leader's process id, which no other
    /// process takes while the leader is unreaped.
    fn of(child: &tokio::process::Child) -> Self {
        Self(child.id().and_then(|id| i32::try_from(id).ok()).map(Pid::from_raw))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.0.take() {
            // The group may already be gone, which leaves nothing to kill.
            let _ = killpg(group, Signal::SIGKILL);
        }
    }
}

impl Backend for Local {
    fn programs(&self) -> BoxFuture<'_, anyhow::Result<Vec<B256>>> {
        Box::pin(async move { Ok(self.guests().await?.iter().map(|(program, _)| *program).collect()) })
    }

    fn prove(&self, step: Arc<Step>, program: B256, limit: Limit) -> BoxFuture<'static, anyhow::Result<Proof>> {
        Box::pin(self.clone().proved(step, program, limit))
    }
}

/// Returns a limit that stays `after` from now.
fn fixed(after: Duration) -> Limit {
    tokio::sync::watch::channel(tokio::time::Instant::now() + after).1
}

/// Reads the proof whose parts are in `dir`, on a blocking thread.
/// Error cases:
/// - as `Proof::read`
async fn read(dir: &Path) -> anyhow::Result<Proof> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || Proof::read(&dir)).await.context("reading the proof's parts")?
}

/// Returns the end of the log at `path`, at most `LOG_TAIL` bytes, or why it cannot be read.
fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<String> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(LOG_TAIL)))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    match read() {
        Ok(text) => format!("its output ends {:?} ({})", text.trim(), path.display()),
        Err(e) => format!("its output in {} cannot be read: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests;
