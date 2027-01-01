use super::*;
use crate::dispute::prove::parts::tests::fixture_dir;

/// The program hash the stand-in tool prints for the guest `guest.elf`, and the one for `other.elf`.
const PROGRAM: B256 = B256::repeat_byte(0x9a);
const OTHER: B256 = B256::repeat_byte(0x9b);

/// Writes a stand-in for `engine-guest` in `dir`, and returns the path of a wrapper that runs it as a child, in the
/// same way as GNU time. The stand-in answers each command as follows:
/// - `program` prints `PROGRAM` for `guest.elf` and `OTHER` for any other guest.
/// - `prove` writes a proof file. An input that starts with `fail` makes it fail instead. An input that starts with
///   `slow` makes it write its process id to `slow.pid` and sleep for 30 seconds instead, without writing a proof file.
/// - `parts` copies the verifier's fixture proof into its output directory.
///
/// Each call is appended to `calls`, with its guest and its `--program` for `prove`.
fn tool(dir: &Path) -> PathBuf {
    let (inner, wrapper) = (dir.join("engine-guest-inner"), dir.join("engine-guest"));
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  prove) echo "prove $(basename "$2") $5 $6" >> '{calls}' ;;
  *) echo "$1" >> '{calls}' ;;
esac
case "$1" in
  program) case "$2" in *guest.elf) echo {PROGRAM} ;; *) echo {OTHER} ;; esac ;;
  prove)
    case "$(head -c 4 "$3")" in
      fail) echo "the prover ran out of memory" >&2; exit 3 ;;
      slow) echo $$ > '{slow}'; exec sleep 30 ;;
    esac
    echo proof > "$4" ;;
  parts) mkdir -p "$3" && cp '{fixture}'/*.bin '{fixture}'/meta.json "$3" ;;
esac
"#,
        calls = dir.join("calls").display(),
        slow = dir.join("slow.pid").display(),
        fixture = fixture_dir().display(),
    );
    write_executable(&inner, &script);
    // The wrapper waits for the tool as its child, so killing the wrapper alone would leave the tool running.
    write_executable(&wrapper, &format!("#!/bin/sh\n'{}' \"$@\"\nexit $?\n", inner.display()));
    wrapper
}

/// Writes `text` to `path` as an executable through `install`, so this process never holds `path` open for writing.
/// A test thread that forks while this process holds a file open for writing gives its child that file too, until the
/// child execs. Starting the file in that time fails with ETXTBSY ("Text file busy").
fn write_executable(path: &Path, text: &str) {
    let staged = path.with_extension("staged");
    std::fs::write(&staged, text).unwrap();
    let installed = std::process::Command::new("install").arg("-m").arg("755").arg(&staged).arg(path).status();
    assert!(installed.unwrap().success(), "installing {}", path.display());
}

/// Returns a scratch directory of the test's own and a backend over the stand-in tool in it. The backend holds the
/// guests `guest.elf` and `other.elf`, and its work directory is in the scratch directory.
fn backend(name: &str) -> (PathBuf, Local) {
    let dir = crate::test_support::scratch_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let section = LocalProver {
        engine_guest: tool(&dir),
        guests: vec![dir.join("other.elf"), dir.join("guest.elf")],
        work_dir: dir.join("work"),
        at_once: std::num::NonZeroUsize::MIN,
    };
    (dir, Local::new(&section))
}

/// Returns the step whose proof the fixture holds, with an input that starts with `input`.
fn fixture_step(input: &[u8]) -> Arc<Step> {
    let statement = Proof::read(&fixture_dir()).unwrap().statement;
    Arc::new(Step { input: input.to_vec(), statement })
}

/// Returns a limit `secs` seconds from now, which nothing moves.
fn limit(secs: u64) -> Limit {
    fixed(Duration::from_secs(secs))
}

/// Returns the calls that the stand-in tool received.
fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls")).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// Returns the calls that the stand-in tool receives when the backend proves a step with the guest of `PROGRAM`. The
/// backend first runs `program` for each guest, then `prove` with `--program` set to `PROGRAM`, then `parts`.
fn proved_calls() -> Vec<String> {
    let prove = format!("prove guest.elf --program {PROGRAM}");
    ["program", "program", prove.as_str(), "parts"].map(str::to_owned).to_vec()
}

/// The backend proves with `engine-guest prove`, with the guest of the program asked for, cuts the proof with
/// `engine-guest parts`, and reads the parts back with the step's statement. The step's input and each command's log
/// stay in its directory.
#[tokio::test]
async fn a_step_is_proved_with_the_programs_guest_and_cut_by_engine_guest() {
    let (dir, local) = backend("prover-local-proves");
    let step = fixture_step(b"the step's input");
    let proof = local.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!((proof.statement.clone(), proof.transcript.len(), proof.queries.len()), (step.statement.clone(), 7, 62));
    assert_eq!(calls(&dir), proved_calls());
    let step_dir = local.work_dir.join(hex::encode(keccak256(&step.statement)));
    assert_eq!(std::fs::read(step_dir.join("input")).unwrap(), step.input);
    assert!(step_dir.join("prove.log").exists() && step_dir.join("parts.log").exists());
    let none = local.prove(step, B256::repeat_byte(0x01), limit(60)).await.unwrap_err();
    assert!(none.to_string().contains("no guest of program"), "{none:#}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The backend's programs are each guest's, as `engine-guest program` prints them, read once.
#[tokio::test]
async fn the_programs_are_each_guests_read_once() {
    let (dir, local) = backend("prover-local-programs");
    assert_eq!(local.programs().await.unwrap(), [OTHER, PROGRAM]);
    assert_eq!(local.programs().await.unwrap(), [OTHER, PROGRAM]);
    assert_eq!(calls(&dir), ["program", "program"], "once for each guest");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Parts already in the step's directory, as after a restart, are read back without running the tool. A saved proof
/// whose parts are missing is cut without proving again.
#[tokio::test]
async fn a_proof_made_or_saved_before_is_not_proved_again() {
    let (dir, local) = backend("prover-local-reuse");
    let step = fixture_step(b"input");
    local.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    let again = local.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!(again.transcript.len(), 7);
    assert_eq!(calls(&dir), proved_calls(), "read back with no command");
    let step_dir = local.work_dir.join(hex::encode(keccak256(&step.statement)));
    std::fs::remove_dir_all(step_dir.join("parts")).unwrap();
    local.prove(step, PROGRAM, limit(60)).await.unwrap();
    assert_eq!(calls(&dir)[4..], ["parts"], "the saved proof cut again, not proved");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Parts that state another statement than the step's are rejected, as the step's input is not what was proved.
#[tokio::test]
async fn parts_stating_another_statement_are_rejected() {
    let (dir, local) = backend("prover-local-statement");
    let step = Arc::new(Step { input: b"input".to_vec(), statement: vec![0x77; 576] });
    let error = local.prove(step, PROGRAM, limit(60)).await.unwrap_err();
    assert!(error.to_string().contains("another statement"), "{error:#}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A prover that fails is an error that quotes the end of its output. A prover whose limit is moved to the present is
/// killed with its process group, so the tool behind the wrapper dies too.
#[tokio::test]
async fn a_failed_prover_is_an_error_and_a_slow_one_is_killed_with_its_group() {
    let (dir, local) = backend("prover-local-fails");
    let error = local.prove(fixture_step(b"fail"), PROGRAM, limit(60)).await.unwrap_err();
    assert!(format!("{error:#}").contains("ran out of memory"), "{error:#}");
    let (moves, limit) = tokio::sync::watch::channel(tokio::time::Instant::now() + Duration::from_secs(60));
    let proving = tokio::spawn(local.prove(fixture_step(b"slow"), PROGRAM, limit));
    // The limit moves once the tool behind the wrapper has started.
    let pid_file = dir.join("slow.pid");
    crate::test_support::wait_for("the slow tool to start", async {
        while std::fs::read_to_string(&pid_file).map_or(true, |pid| pid.trim().is_empty()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let began = std::time::Instant::now();
    moves.send_replace(tokio::time::Instant::now());
    let error = proving.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("ran past"), "{error:#}");
    assert!(began.elapsed() < Duration::from_secs(20), "stopped once its limit moved, not after the tool's sleep");
    let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    let gone = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        nix::sys::signal::kill(Pid::from_raw(pid), None).is_err()
    });
    assert!(gone, "the tool behind the wrapper, process {pid}, was killed");
    std::fs::remove_dir_all(&dir).unwrap();
}
