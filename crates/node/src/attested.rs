//! The attestation check `engine replay --attestation` and `engine verify-attestation` share.

use anyhow::Context as _;
use engine_node::{VerifiedAttestation, VerifyOptions, load_relayed_collateral, verify_attestation_files};

/// Verifies the attestation file against the release manifest file, on a runtime for the
/// collateral fetches. See `verify_attestation`'s error cases.
pub(crate) fn verify(
    attestation: &std::path::Path,
    release: &std::path::Path,
    processor: &Option<String>,
    (kds, root, collateral): (&str, Option<&std::path::Path>, Option<&str>),
) -> anyhow::Result<VerifiedAttestation> {
    let processor = processor.as_deref().context("--processor is required with --attestation")?;
    let root_pem = root.map(std::fs::read_to_string).transpose()?;
    let options = VerifyOptions { processor, kds_base: kds, root_pem: root_pem.as_deref(), collateral: None };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("building the subcommand runtime")
        .block_on(async {
            let relayed = match collateral {
                Some(source) => Some(load_relayed_collateral(source, &options).await?),
                None => None,
            };
            let options = VerifyOptions { collateral: relayed.as_ref(), ..options };
            verify_attestation_files(attestation, release, &options).await
        })
}
