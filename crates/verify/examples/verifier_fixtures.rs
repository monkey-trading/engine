//! Writes the attestation fixtures `scripts/dev-wasm-verifier.sh` checks with both the CLI and the
//! browser build: test-signed SEV-SNP reports of versions 2, 3, 5 and 6 for the enclave identity
//! given, its address and ML-DSA-65 key, with the encryption key given, in v3 bundles; one in a v2 bundle without
//! the encryption key, as an earlier release attests, which verifies and identifies none; and one in a v1 bundle of the
//! address alone, which every verifier rejects, from the CPU model the release lists and from others, the release
//! manifests and collateral to verify them with, and the cases that must pass or fail.
//!
//! Usage: `verifier_fixtures <out-dir> <enclave address> <ML-DSA-65 public key, base64> <encryption key, base64>`

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use engine_verify::fixtures::*;
use engine_verify::{AttestationBundle, MOCK_QUOTE_MARKER, RelayedCollateral};
use engine_wire::PqPublicKey;
use engine_wire::wrap::EncryptionKey;

/// Writes the fixtures into the directory the first argument names.
/// Error cases:
/// - the arguments are missing, the address is not `0x` and 40 hex digits, the ML-DSA key is not base64 of 1,952
///   bytes, or the encryption key is not base64 of an X-Wing public key
/// - a file cannot be written
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let usage =
        "usage: verifier_fixtures <out-dir> <enclave address> <ML-DSA-65 public key, base64> <encryption key, base64>";
    let dir = PathBuf::from(args.next().context(usage)?);
    let address = args.next().context(usage)?;
    let mut enclave_address = [0; 20];
    hex::decode_to_slice(address.strip_prefix("0x").context("the address has no 0x")?, &mut enclave_address)
        .context("the address is not 40 hex digits")?;
    let pq_public_key = PqPublicKey::from_base64(&args.next().context(usage)?).context("the ML-DSA-65 key")?;
    let encryption = EncryptionKey::from_base64(&args.next().context(usage)?).context("the encryption key")?;
    std::fs::create_dir_all(&dir)?;

    let chip_id = enclave().chip_id;
    let bundle = AttestationBundle {
        enclave_address,
        config_sha256: [0xc0; 32],
        tls_public_key_sha256: [0x71; 32],
        pq_public_key: Some(pq_public_key),
        encryption_key: Some(encryption),
    };
    let classical = AttestationBundle { pq_public_key: None, encryption_key: None, ..bundle.clone() };
    let earlier = AttestationBundle { encryption_key: None, ..bundle.clone() };
    let chain = test_chain(chip_id, REPORTED_TCB);
    let report = |measurement, bundle: &AttestationBundle| {
        serde_json::to_string(&attestation(bundle, &forged_report(&chain, measurement, bundle.report_data(), chip_id)))
    };
    let report_at = |version| {
        serde_json::to_vec(&attestation(
            &bundle,
            &forged_report_at(&chain, version, LAUNCH_DIGEST, bundle.report_data(), chip_id),
        ))
    };
    // A version-6 report edited by `edit` and signed again by the VCEK, so only that field differs.
    let edited = |edit: fn(&mut Vec<u8>)| {
        let mut quote = forged_report_at(&chain, 6, LAUNCH_DIGEST, bundle.report_data(), chip_id);
        edit(&mut quote);
        sign_report(&chain, &mut quote);
        serde_json::to_vec(&attestation(&bundle, &quote))
    };
    // A version-3 report the VCEK `issuer` issues under `product_name` signs, and its collateral.
    let issued = |issuer, product_name| -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
        let (vcek, key) = vcek_issued_by(issuer, chip_id, REPORTED_TCB, product_name);
        let mut quote = forged_report_at(&chain, 3, LAUNCH_DIGEST, bundle.report_data(), chip_id);
        sign_report_with(&key, &mut quote);
        let collateral =
            RelayedCollateral { vcek: vcek.der().to_vec(), ..collateral_of(&chain, &crl_revoking(&chain, &[])) };
        Ok((serde_json::to_vec(&attestation(&bundle, &quote))?, collateral.to_json()))
    };
    let (other_product, other_product_collateral) = issued((&chain.ask_params, &chain.ask_key), "Genoa-B2")?;
    let (milan_ask, milan_ask_params, milan_ask_key) = intermediate_named(&chain, "SEV-Milan");
    let (milan_intermediate, mut milan_intermediate_collateral) =
        issued((&milan_ask_params, &milan_ask_key), PRODUCT_NAME)?;
    let mut milan_collateral = RelayedCollateral::from_json(&milan_intermediate_collateral)?;
    milan_collateral.intermediate = milan_ask.der().to_vec();
    milan_intermediate_collateral = milan_collateral.to_json();
    let unlisted = AttestationBundle { config_sha256: [0xc1; 32], ..bundle.clone() };
    // The report with its served ML-DSA key or encryption key removed, or replaced by another.
    let served_key = |key: Option<String>| -> anyhow::Result<Vec<u8>> {
        let quote = forged_report(&chain, LAUNCH_DIGEST, bundle.report_data(), chip_id);
        Ok(serde_json::to_vec(&engine_verify::Attestation { pq_public_key: key, ..attestation(&bundle, &quote) })?)
    };
    let served_encryption_key = |key: Option<String>| -> anyhow::Result<Vec<u8>> {
        let quote = forged_report(&chain, LAUNCH_DIGEST, bundle.report_data(), chip_id);
        Ok(serde_json::to_vec(&engine_verify::Attestation { encryption_key: key, ..attestation(&bundle, &quote) })?)
    };
    let mut corrupted = forged_report(&chain, LAUNCH_DIGEST, bundle.report_data(), chip_id);
    corrupted[0x2A0] ^= 1;
    let mut mock_quote = MOCK_QUOTE_MARKER.to_vec();
    mock_quote.extend_from_slice(&bundle.report_data());
    let mut mock = attestation(&bundle, &mock_quote);
    mock.provider = "mock".into();

    let ask_serial = rcgen::SerialNumber::from_slice(&serial(chain.ask.der()));
    let mut other_chip = chip_id;
    other_chip[0] ^= 1;
    let good = collateral_of(&chain, &crl_revoking(&chain, &[]));
    let foreign = RelayedCollateral { vcek: vcek_for(&chain, other_chip, REPORTED_TCB).der().to_vec(), ..good.clone() };
    let files: [(&str, Vec<u8>); 34] = [
        ("root.pem", pem(&chain.ark).into_bytes()),
        ("attestation.json", report(LAUNCH_DIGEST, &bundle)?.into_bytes()),
        ("attestation-classical.json", report(LAUNCH_DIGEST, &classical)?.into_bytes()),
        ("pq-key-stripped.json", served_key(None)?),
        ("pq-key-swapped.json", served_key(Some(pq_key(0x5e).to_base64()))?),
        ("bundle-v2.json", report(LAUNCH_DIGEST, &earlier)?.into_bytes()),
        ("encryption-key-stripped.json", served_encryption_key(None)?),
        ("encryption-key-swapped.json", served_encryption_key(Some(encryption_key(0x5e).to_base64()))?),
        ("attestation-v2.json", report_at(2)?),
        ("attestation-v5.json", report_at(5)?),
        ("attestation-v6.json", report_at(6)?),
        ("version-7.json", edited(|quote| quote[0x00..0x04].copy_from_slice(&7u32.to_le_bytes()))?),
        ("family-1a.json", edited(|quote| quote[0x188] = 0x1A)?),
        ("milan-cpuid.json", edited(|quote| quote[0x189] = 0x01)?),
        ("other-product.json", other_product),
        ("collateral-other-product.json", other_product_collateral),
        ("milan-intermediate.json", milan_intermediate),
        ("collateral-milan-intermediate.json", milan_intermediate_collateral),
        ("vlek-signed.json", edited(|quote| quote[0x48] = 0b0_0100)?),
        ("mock.json", serde_json::to_vec(&mock)?),
        ("unlisted-config.json", report(LAUNCH_DIGEST, &unlisted)?.into_bytes()),
        ("altered-measurement.json", report([0x1e; 48], &bundle)?.into_bytes()),
        ("corrupted-signature.json", serde_json::to_vec(&attestation(&bundle, &corrupted))?),
        ("release.toml", release_toml().into_bytes()),
        ("previous-release.toml", previous_release().into_bytes()),
        ("high-tcb-release.toml", release_toml().replace("microcode = 115", "microcode = 206").into_bytes()),
        (
            "other-model-release.toml",
            release_toml()
                .replace(&format!("product_name = \"{PRODUCT_NAME}\""), "product_name = \"Genoa-B1\"")
                .replace("model = 0xa0", "model = 0x11")
                .replace("stepping = 0x02", "stepping = 0x01")
                .into_bytes(),
        ),
        (
            "no-secure-tsc-release.toml",
            release_toml()
                .replace(&format!("guest_features = \"0x{GUEST_FEATURES:x}\""), "guest_features = \"0x1\"")
                .into_bytes(),
        ),
        ("collateral.json", good.to_json()),
        ("collateral-revoked.json", collateral_of(&chain, &crl_revoking(&chain, &[ask_serial])).to_json()),
        ("collateral-foreign-vcek.json", foreign.to_json()),
        (
            "collateral-stale.json",
            collateral_of(&chain, &crl_signed(&chain, &[], (2024, 1, 1), (2025, 1, 1), None)).to_json(),
        ),
        (
            "collateral-early.json",
            collateral_of(&chain, &crl_signed(&chain, &[], (2090, 1, 1), (2091, 1, 1), None)).to_json(),
        ),
        ("cases.json", serde_json::to_vec_pretty(&cases())?),
    ];
    for (name, bytes) in files {
        write(&dir, name, &bytes)?;
    }
    Ok(())
}

/// Each case: the attestation, the manifests in order, the collateral, and whether it verifies.
fn cases() -> serde_json::Value {
    let case = |name: &str, attestation: &str, releases: &[&str], collateral: &str, verifies: bool| {
        serde_json::json!({
            "name": name, "attestation": attestation, "releases": releases, "collateral": collateral,
            "verifies": verifies,
        })
    };
    let release = &["release.toml"][..];
    serde_json::json!({
        "processor": PROCESSOR,
        "root": "root.pem",
        "cases": [
            case("the test-signed report", "attestation.json", release, "collateral.json", true),
            case("a v1 bundle, which no verifier takes", "attestation-classical.json", release, "collateral.json",
                false),
            case("a v3 bundle served without its ML-DSA key", "pq-key-stripped.json", release, "collateral.json",
                false),
            case("a v3 bundle served with another ML-DSA key", "pq-key-swapped.json", release, "collateral.json",
                false),
            case("a v2 bundle, from a release before the encryption key", "bundle-v2.json", release,
                "collateral.json", true),
            case("a v3 bundle served without its encryption key", "encryption-key-stripped.json", release,
                "collateral.json", false),
            case("a v3 bundle served with another encryption key", "encryption-key-swapped.json", release,
                "collateral.json", false),
            case("a version 5 report", "attestation-v5.json", release, "collateral.json", true),
            case("a version 6 report", "attestation-v6.json", release, "collateral.json", true),
            case("a version 2 report, which names no CPU model", "attestation-v2.json", release, "collateral.json",
                false),
            case("a version 7 report", "version-7.json", release, "collateral.json", false),
            case("a report from a family 1Ah CPU", "family-1a.json", release, "collateral.json", false),
            case("a report signed with a VLEK", "vlek-signed.json", release, "collateral.json", false),
            case("a CPU model the release does not list", "attestation.json", &["other-model-release.toml"],
                "collateral.json", false),
            case("a CPUID outside its VCEK's product line", "milan-cpuid.json", release, "collateral.json", false),
            case("a VCEK naming another product than the release", "other-product.json", release,
                "collateral-other-product.json", false),
            case("an intermediate named for another product line", "milan-intermediate.json", release,
                "collateral-milan-intermediate.json", false),
            case("the previous and current releases", "attestation.json",
                &["previous-release.toml", "release.toml"], "collateral.json", true),
            case("a mock quote", "mock.json", release, "collateral.json", false),
            case("an unlisted configuration hash", "unlisted-config.json", release, "collateral.json", false),
            case("an altered measurement", "altered-measurement.json", release, "collateral.json", false),
            case("a corrupted report signature", "corrupted-signature.json", release, "collateral.json", false),
            case("a TCB below its model's minimum", "attestation.json", &["high-tcb-release.toml"], "collateral.json",
                false),
            case("a release without Secure TSC", "attestation.json", &["no-secure-tsc-release.toml"],
                "collateral.json", false),
            case("a revoked intermediate", "attestation.json", release, "collateral-revoked.json", false),
            case("a VCEK for another chip", "attestation.json", release, "collateral-foreign-vcek.json", false),
            case("a stale revocation list", "attestation.json", release, "collateral-stale.json", false),
            case("a revocation list not yet valid", "attestation.json", release, "collateral-early.json", false),
            case("no release lists the quote", "attestation.json", &["previous-release.toml"], "collateral.json", false),
        ],
    })
}

/// A release the fixture quote does not run: another name and launch digest.
fn previous_release() -> String {
    release_toml()
        .replace("test-release-v1", "test-release-v0")
        .replace(&hex::encode(LAUNCH_DIGEST), &hex::encode([0x0d; 48]))
}

/// A certificate's serial content bytes.
fn serial(der: &[u8]) -> Vec<u8> {
    use x509_parser::prelude::FromDer as _;
    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(der).expect("a fixture certificate parses");
    cert.serial.to_bytes_be()
}

/// Writes `bytes` to `name` in `dir`.
/// Error cases:
/// - the file cannot be written
fn write(dir: &Path, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
    std::fs::write(dir.join(name), bytes).with_context(|| format!("writing {name}"))
}
