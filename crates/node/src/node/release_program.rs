//! The guest program of the release the node's keys are sealed for (`docs/security-model.md`, "The step's proof"). A
//! node with EVM custody and an operator registry reads, every `INTERVAL` through its own custody quorum at a final
//! block, the program hash the registry's `ReleasePrograms` records for that release, and pages Warning
//! `release_program_missing` while it records none, since a replay dispute over the release's checkpoints then has no
//! program to prove a step with. A recorded program never changes, so the first read that finds one resolves the
//! episode and ends the reads. The task runs in the serve's supervised set, which ends it with the serve.

use std::future::Future;
use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;
use anyhow::Context;
use tokio::task::JoinSet;
use tracing::{info, warn};

use super::shutdown::TaskResult;
use crate::config::NodeConfig;
use crate::custody::ContractQuorum;
use crate::tee::sealing::KeyStore;

/// How often the program is read while none is recorded.
const INTERVAL: Duration = Duration::from_secs(600);

sol! {
    function releasePrograms() external view returns (address);
    function programOf(bytes32 release) external view returns (bytes32);
}

/// Starts the reads in `tasks` for the release `store`'s keys are sealed for, under a config with EVM custody and an
/// operator registry; starts nothing otherwise.
/// Error cases:
/// - the custody quorum cannot be built (`ContractQuorum::connect`)
pub(super) fn spawn(cfg: &NodeConfig, store: Option<&KeyStore>, tasks: &mut JoinSet<TaskResult>) -> anyhow::Result<()> {
    let registry = cfg.custody.evm.as_ref().and_then(|evm| Some(evm.staking.as_ref()?.registry.contract));
    let (Some(registry), Some(store)) = (registry, store) else { return Ok(()) };
    let release = B256::from(store.release().id());
    let quorum = ContractQuorum::connect(&cfg.custody, "release_program")?;
    tasks.spawn(async move { ("release program", watch(&quorum, registry, release).await) });
    Ok(())
}

/// Reads the program until one is recorded, then holds, since the supervisor stops the node at any task's end.
async fn watch(quorum: &ContractQuorum, registry: Address, release: B256) -> anyhow::Result<()> {
    let mut missing = false;
    loop {
        let read = |operation: &'static str, to, data: Bytes| async move {
            let (_, mut answers) = quorum.read(to, move |_| vec![(operation, data)]).await?;
            answers.pop().context("one call answers one value")
        };
        if observe(&mut missing, release, recorded(read, registry, release).await) {
            return std::future::pending().await;
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

/// The program `registry`'s `ReleasePrograms` records for `release`, zero for none, each call made by `read` under an
/// operation name of its own, so the quorum keeps each call's episodes apart.
/// Error cases:
/// - `read` fails, as for a registry deployed before it held a `ReleasePrograms`, or an answer does not decode
async fn recorded<F: Future<Output = anyhow::Result<Bytes>>>(
    read: impl Fn(&'static str, Address, Bytes) -> F,
    registry: Address,
    release: B256,
) -> anyhow::Result<B256> {
    let programs = read("release_programs", registry, releaseProgramsCall {}.abi_encode().into())
        .await
        .context("reading releasePrograms")?;
    let programs = releaseProgramsCall::abi_decode_returns(&programs).context("decoding releasePrograms")?;
    let program = read("program_of", programs, programOfCall { release }.abi_encode().into())
        .await
        .context("reading programOf")?;
    programOfCall::abi_decode_returns(&program).context("decoding programOf")
}

/// Pages or resolves `release_program_missing` for `read`, the program recorded for `release`, `missing` saying
/// whether this process paged it; true once a program is recorded, which ends the reads. The first read that finds one
/// resolves it under the key it is raised with, whatever this process paged, since an episode an earlier process left
/// open ends there too.
fn observe(missing: &mut bool, release: B256, read: anyhow::Result<B256>) -> bool {
    match read {
        Ok(program) if program.is_zero() => {
            if !std::mem::replace(missing, true) {
                warn!(
                    alert = "release_program_missing",
                    %release,
                    "the operator registry's ReleasePrograms records no guest program for this trading server's \
                     release {release}, so no replay dispute over its checkpoints can be proved: record the program \
                     its release manifest names"
                );
            }
            false
        }
        Ok(program) => {
            *missing = false;
            info!(
                alert_resolved = "release_program_missing",
                %release,
                "the release {release} records the program {program}"
            );
            true
        }
        Err(e) => {
            warn!("reading the guest program of the release {release} failed: {e:#}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::address;

    use super::*;
    use crate::alerts::Severity;

    const REGISTRY: Address = address!("0x00000000000000000000000000000000000000aa");
    const PROGRAMS: Address = address!("0x00000000000000000000000000000000000000bb");

    /// A chain whose registry names `PROGRAMS`, which records `program` for the release `0x01..`, each call under the
    /// operation name its contract's read takes.
    async fn chain(program: B256, operation: &str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        if to == REGISTRY && releaseProgramsCall::abi_decode(&data).is_ok() {
            anyhow::ensure!(operation == "release_programs", "the registry read as {operation}");
            return Ok(releaseProgramsCall::abi_encode_returns(&PROGRAMS).into());
        }
        anyhow::ensure!(to == PROGRAMS, "no code at {to}");
        anyhow::ensure!(operation == "program_of", "the record read as {operation}");
        let asked = programOfCall::abi_decode(&data)?.release;
        let recorded = if asked == B256::repeat_byte(1) { program } else { B256::ZERO };
        Ok(programOfCall::abi_encode_returns(&recorded).into())
    }

    #[tokio::test]
    async fn the_program_is_read_through_the_registrys_release_programs() {
        let program = B256::repeat_byte(0x5a);
        let read = |operation, to, data| chain(program, operation, to, data);
        assert_eq!(recorded(read, REGISTRY, B256::repeat_byte(1)).await.unwrap(), program);
        assert_eq!(recorded(read, REGISTRY, B256::repeat_byte(2)).await.unwrap(), B256::ZERO);
        let error = recorded(read, PROGRAMS, B256::repeat_byte(1)).await.unwrap_err();
        assert!(format!("{error:#}").contains("reading releasePrograms"), "{error:#}");
    }

    #[test]
    fn no_program_opens_the_episode_once_and_a_recorded_one_resolves_it_and_ends_the_reads() {
        let release = B256::repeat_byte(1);
        let mut missing = false;
        let mut ended = Vec::new();
        let lines = crate::alerts::capture(|| {
            ended.push(observe(&mut missing, release, Ok(B256::ZERO)));
            assert!(missing);
            ended.push(observe(&mut missing, release, Err(anyhow::anyhow!("no quorum"))));
            assert!(missing, "a failed read leaves the episode open");
            ended.push(observe(&mut missing, release, Ok(B256::ZERO)));
            ended.push(observe(&mut missing, release, Ok(B256::repeat_byte(0x5a))));
            assert!(!missing);
        });
        assert_eq!(ended, [false, false, false, true]);
        // One raise across the missing reads and the failed one, and one resolve at the read that finds the program,
        // each keyed by the release.
        let release_field = vec![("release".to_owned(), release.to_string())];
        let [raised, resolved] = lines.as_slice() else { panic!("expected a raise and a resolve, got {lines:?}") };
        assert_eq!((raised.name.as_str(), raised.severity), ("release_program_missing", Some(Severity::Warning)));
        assert_eq!(raised.fields, release_field);
        assert_eq!((resolved.name.as_str(), resolved.severity), ("release_program_missing", None));
        assert_eq!(resolved.fields, release_field);
    }
}
