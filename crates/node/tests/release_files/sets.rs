//! What each release configuration sets for itself, apart from the configuration it is held to.

/// The values each deployment sets for itself: its chain, contracts, accounts, providers and domain.
pub(super) const DEPLOYMENT: [&str; 40] = [
    "api.allowed_origins",
    "api.tls.acme.domain",
    "api.tls.acme.contact",
    "tee.sealing.handover.mirrors",
    "operator.public_key",
    "custody.chain_id",
    "custody.vault",
    "custody.evm.providers",
    "custody.evm.usdc",
    "custody.evm.minter",
    "custody.evm.start_block",
    "custody.evm.staking.contract",
    "custody.evm.staking.registry.contract",
    "custody.evm.staking.registry.lens",
    "custody.evm.staking.registry.schedule",
    "custody.evm.staking.registry.vote.contract",
    "custody.evm.staking.registry.fault_proof.contract",
    "custody.sub_accounts.factory",
    "custody.sub_accounts.init_code_hash",
    "checkpoints.rpc_url",
    "checkpoints.relayer",
    "checkpoints.relayer_gas.min_balance",
    "log_heads.contract",
    "log_heads.relayer",
    "liveness.caller",
    "liveness.min_balance",
    "seed_relay.providers",
    "seed_relay.chain_id",
    "seed_relay.rpc_url",
    "seed_relay.relayer",
    "seed_relay.beacon_api",
    "seed_relay.relay",
    "seed_relay.receiver",
    "seed_relay.min_balance",
    "seed_relay.l2_max_fee_per_gas",
    "access.source",
    "access.endpoint",
    "archive.endpoint",
    "archive.bucket",
    "archive.public_url",
];
/// Values that each deployment sets for itself when its config holds them. There are four:
/// - the enclave that a later release's recovery caches pin;
/// - the operator's ML-DSA-65 key, which staging's members name once they have generated theirs;
/// - the vault's `InputProof`, which the alpha's vault does not name, and which staging names once its contracts are
///   replaced with one;
/// - the watchers, which a deployment lists once its watchers run.
pub(super) const DEPLOYMENT_IF_SET: [&str; 4] =
    ["snapshots.trusted_signers", "operator.pq_public_key", "checkpoints.input_proof", "watchers"];
/// What staging sets apart from production beyond `DEPLOYMENT`: its CPU floor, one below AMD's while the SEV-SNP
/// host's firmware reports 0x1C, its rotation switch, on from its first release, with `[snapshots]`, which a
/// rotation-set member leaves out, the host's proxy in front of its guests' APIs, and its trusted clock's debug log.
pub(super) const STAGING: [&str; 5] =
    ["tee.cpu_models", "operator.rotation_enabled", "snapshots.", "api.proxy_protocol.", "logging.level"];
/// Staging's TCB[SNP] floor, one below AMD's while the SEV-SNP host's firmware reports 0x1C.
pub(super) const STAGING_SNP_FLOOR: u8 = 0x1C;
/// What each member of a rotation set sets for itself (operator-candidate.md, "The candidate's
/// configuration"): staging's members share everything else, providers and endpoints included.
pub(super) const MEMBER: [&str; 6] = [
    "operator.public_key",
    "api.tls.acme.domain",
    "checkpoints.relayer",
    "log_heads.relayer",
    "liveness.caller",
    "seed_relay.relayer",
];
