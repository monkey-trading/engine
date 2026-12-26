<!-- prose-check -->
# Runbooks

These are the operator's procedures for running the trading server in production. Commands,
configuration keys and output call a running trading server a node.

Each runbook is written for an operator who has not read the code, and who may be in the middle of
an incident. Each procedure starts from the alert, symptom or decision that brings you to it, and
says what is happening and how it affects clients. Numbered steps follow, one action each, with the
exact command and the output that shows it worked. The procedure ends with how to tell that the
problem is resolved, and when to escalate.

Start with [Reference](reference.md), which sets up the variables and the checks that the other
runbooks use.

| To do this | Read |
| --- | --- |
| Set up the shared variables and checks | [Reference](reference.md) |
| Find what an alert means and which runbook answers it | [Alerts](alerts.md) |
| Install a release, upgrade to one, or return to the previous one | [Deploy and rollback](deploy-and-rollback.md) |
| Deploy the contracts, and initialise emissions and staking | [Deploy the contracts](deploy-and-rollback.md#deploy-the-contracts), with the values in [production-deployment.toml](production-deployment.toml) |
| Deploy the contracts that daily operator turns need | [Deploy the rotation contracts](deploy-and-rollback.md#deploy-the-rotation-contracts), with the values in [production-deployment.toml](production-deployment.toml) |
| Set the configurations a release ships | [config/release/](../../config/release), which start from [production-node.toml](production-node.toml) |
| Move from the alpha's vault to the launch vault, carrying MONKEY, its stakes and the awards into the launch log | [Move to a new vault](vault-move.md) |
| Stop new positions in one market or in all of them | [Make markets reduce-only](reduce-only.md) |
| Run the worker that sets the volatility level binary options are priced from, or act when `binary_vol_stale` fires | [Binary options](binary-options.md) |
| Bring a stopped or crashed trading server back | [Restart and recovery](restart-and-recovery.md) |
| Act when `daily_snapshot_failed` or `daily_snapshot_unreadable` fires | [Daily snapshots](restart-and-recovery.md#daily-snapshots) |
| Replace, rotate or recover a key, or deliver the trading server's secrets | [Key recovery](key-recovery.md) |
| Create, name, back up, restore or replace the operator's ML-DSA-65 key, or sign as the operator on a Ledger | [The operator's ML-DSA-65 key](operator-pq-key.md) |
| Schedule a dividend or a split | [Corporate actions](corporate-actions.md) |
| Respond to an unfamiliar alert, or to anything that looks like an attack | [Incident response](incident-response.md) |
| Act when withdrawals stop being authorised, or when `checkpoint_backlog` fires | [Withdrawal stalls](withdrawal-stalls.md) |
| Act when a price feed, a custody RPC provider or the checkpoint endpoint fails | [Feed and custody failures](feed-and-custody-failures.md) |
| Tighten a market's `max_age_ms` | [Tightening `max_age_ms`](feed-and-custody-failures.md#tightening-max_age_ms) |
| Act when the API certificate is missing or does not renew | [Certificate renewal failure](certificate-renewal-failure.md) |
| Act when `unattested_certificate` fires | [`unattested_certificate`](unattested-certificate.md) |
| Stand for election as the operator, take daily turns, or hand the trading server to or from the current operator | [Standing as an operator candidate](operator-candidate.md) |
| Run a standby, take over after a promotion, or recover when no standby qualifies | [Running as a standby](standby.md) |
| Run the seed relayer, or act when one of its alerts fires | [Seed relay](seed-relay.md) |
| Set up the bucket that keeps the public log, or act when one of the archive's alerts fires | [Log archive](log-archive.md) |
| Run a watcher that checks the vault's checkpoints against the log, or act when one of its alerts fires | [Running a watcher](watcher.md) |
| Set up an SEV-SNP host, boot the image on it, verify its attestation and measure it there | [SEV-SNP host](sev-snp-host.md) |

## How the steps are marked

- **Changes the live system.** Some steps restart or reconfigure a trading server, send an
  administrative instruction, call a contract, move house capital, or write or hand over a key. The
  house is the account that takes the other side of every trade. Each such step says so, and names
  the approval that it needs. A step without that mark only reads.
- **One approval covers one action.** An approval to deploy is not an approval to change the
  configuration, and an approval for a test network is not one for mainnet. If you are unsure
  whether you have approval, you do not have it. Write down the exact command, and ask.
- **Who approves.** The deployment's owner approves changes to the trading server, to its
  configuration and to administrative instructions. The contracts' timelock approves its own calls.
  The deployment's multisig schedules each timelock call, and anyone can execute the call once the
  delay has passed. The guardian is the same multisig acting without the delay, and it can only
  pause withdrawals for seven days or retire the signing key.
- **Commands run on an administrative workstation,** not on the trading server's host, unless a step
  says otherwise. No step asks you to log in to the enclave, which has no shell.
- **Warnings** are in bold, at the step that they apply to, and say what goes wrong.

## What is not yet in place

The runbooks describe the system as the code builds it. A runbook that depends on one of the
following parts says so where it does:

- **The image has run on SEV-SNP hardware only on a test host.** On an AMD EPYC 8224P, the `dev`
  variant's attestation report and launch measurement verify against a release with no firmware
  floor. A guest's sealed keys open again after a restart, as [SEV-SNP host](sev-snp-host.md)
  records.
- **The test host's firmware.** That host's firmware is below the floor that production's
  configuration sets. Staging's configurations set their floor to the host's own level.
- **Secrets and handovers on hardware.** The delivery of secrets and a handover between enclaves
  have not yet run on a real host.
- **Staging is not yet running.** Its three members' configurations are in
  [config/release/](../../config/release), `staging.toml`, `staging-b.toml` and `staging-c.toml`,
  but no host runs them. The deployment and rollback procedures have been checked against the parts
  that run locally, but not end to end.
- **The values marked `OWNER` in [config/release/](../../config/release)** wait on the vendor
  accounts and the screening source.
- **The contracts' launch values** are set in
  [production-deployment.toml](production-deployment.toml), and only the opening day is still to be
  confirmed.
