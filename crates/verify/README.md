<!-- prose-check -->
# engine-verify

Verification of an enclave's AMD SEV-SNP attestation against published release manifests.

An enclave is a virtual machine whose memory the host machine can neither read nor change. An
attestation is a report, signed by the processor, that identifies the exact code an enclave is
running. `engine-verify` checks one against the release manifests that the caller trusts, and names
the release that admits it.

The caller passes in everything that the check needs:

- the attestation that the server's `/v1/attestation` serves;
- the release manifests;
- the vendor's certificates and revocation list;
- an optional extra root, for a test or private chain;
- the time at which to check dates.

The crate performs no input or output, reads no clock and builds no C code. As a result,
`engine verify-attestation`, `engine replay --attestation`, the server's collateral relay and the
[browser verifier](../verify-wasm/README.md) all run this one implementation.

## Usage

The server serves a bundle beside its attestation, and the attestation's report data holds the
bundle's hash. The bundle holds the enclave address, the SHA-256 of the configuration file and the
hash of the TLS key. A v2 bundle also holds the post-quantum (PQ) key id of the server's ML-DSA-65
key. A v3 bundle also holds the id of the server's X-Wing encryption key, to which clients wrap
their requests. `verify_attestation` passes only if all of the following hold:

- The report is of version 3, 5 or 6, as revision 1.59 of AMD's SEV-SNP firmware specification
  defines them, or of version 4. AMD has not published version 4, and the crate reads it as
  version 3. Each of these versions names the processor.
- The report comes from CPUID family 19h, the only family whose security-version layout the crate
  reads. That family covers the Milan, Genoa, Bergamo and Siena processors.
- The report's certificate chain leads to a vendor root that is compiled into the binary.
- The chip's certificate, the VCEK, matches the report's chip id and reported security version.
- The report's CPUID, the VCEK's product name and the product line that the root and intermediate
  are named for identify one CPU model.
- The root's revocation list is current, and does not revoke the intermediate certificate.
- The report names the VCEK as its signing key, and the VCEK signed it.
- The report data binds the bundle that the server serves. In a v2 or v3 bundle, the PQ key id is
  the keccak-256 hash of the ML-DSA-65 key that the server serves beside it. In a v3 bundle, the
  encryption key id is the keccak-256 hash of the encryption key that the server serves beside it.
- A release in the list admits the report by its launch measurement, guest policy, configuration
  hashes and CPU model. For each CPU model that it accepts, the release sets the minimum security
  version that a report must meet.

AMD numbers security versions per CPU model. A report's versions are therefore compared only with
the minimum that its own model's entry sets. A model that a release does not list is rejected,
whatever its versions.

A release lists the SEV-SNP features that its guests launch with as `guest_features`. SNPActive
marks a guest that runs under SEV-SNP. SecureTSC keeps the host from altering the guest's timestamp
counter, which the guest's clock reads.

A release whose `guest_features` lack SNPActive or SecureTSC admits no report. The report does not
carry the guest features, but the launch measurement covers every vCPU's features. A report that
matches a release's measurement was therefore launched with that release's features.

The result names these:

- the release;
- the enclave address and its ML-DSA-65 key;
- the encryption key, or none for a v2 bundle;
- the configuration;
- the hash of the TLS key;
- the validity window, the span of time in which every date check passes.

A v1 bundle, which binds no ML-DSA key, is rejected. A v2 bundle, which binds no encryption key, is
accepted, so the attestations of earlier releases' signing keys still verify. A client that wraps
its requests rejects an attestation that identifies no encryption key.

When the list holds one release, a rejection says which check failed. When it holds several, the
rejection gives each release's reason. Errors are messages for a person, which the command-line
tools print and the browser build throws word for word.

```rust
use engine_verify::{ReleaseManifest, RelayedCollateral, verify_attestation};

let attestation = serde_json::from_str(&attestation_json)?; // GET /v1/attestation
let releases = [ReleaseManifest::from_toml(&current)?, ReleaseManifest::from_toml(&previous)?];
let collateral = RelayedCollateral::from_json(collateral_json.as_bytes())?; // GET /v1/attestation/collateral
let verified = verify_attestation(&attestation, &releases, &collateral, None, now_unix_secs)?;
println!("{} runs {} with {}", hex::encode(verified.enclave_address), verified.release_name, verified.config_name);
```

The crate also provides these items:

| Item | Purpose |
| --- | --- |
| `verify_quote` | Runs the same chain, revocation, signature and CPU model checks without matching the report to any release, against a list of CPU models that the caller gives. It returns the report's measurement, policy, security version and report data for the caller to judge. An enclave calls `verify_quote` on the next release's report before it hands its keys to that release. |
| `verify_mock_attestation` | Reads a development server's simulated report, and returns only the v2 or v3 bundle that the report binds, because a simulated report never verifies. |
| `ReleaseManifest` | The release's published TOML, of format 2, with the release's replay dispute guest in an optional `[guest]` table. It rejects unknown keys and a manifest of another format. |
| `CpuModel` | One CPU model that a release accepts, which a manifest and a server's configuration list. |
| `RelayedCollateral` | The vendor's certificates and revocation list as the server relays them, with the limits and checks that the server applies before it serves them. |
| `Attestation`, `AttestationBundle` | The attestation's JSON, and the bundle whose hash the report data holds, which the server builds. A v3 bundle, `engine.attestation.v3`, carries the PQ key id after the TLS key's hash, then the encryption key id. A v2 bundle, `engine.attestation.v2`, ends after the PQ key id. A v1 bundle names the enclave by its address alone and binds no ML-DSA key, and this crate decodes it only to reject it. `Attestation::served_bundle` decodes the bundle with the keys that the attestation serves beside it. |

Signatures use the RustCrypto `p384` and `rsa` crates. The vendor's chains use RSASSA-PSS with
SHA-384, and the report and the test chain use ECDSA on P-384 with SHA-384. Any other algorithm is
rejected.

## Layout

| Path | Contents |
| --- | --- |
| `src/lib.rs` | `verify_attestation`, `verify_quote`, `verify_mock_attestation` and the matching of releases |
| `src/attestation.rs`, `src/report.rs`, `src/release.rs`, `src/collateral.rs` | The attestation and its bundle, the SEV-SNP report, the release manifest and the relayed collateral |
| `src/cpu.rs` | The CPU models that a release accepts, and the matching of a report's model to one |
| `src/chain.rs`, `src/signature.rs`, `src/roots/` | The certificate chain, its signatures and revocation list, and the vendor roots compiled in |
| `src/fixtures.rs` | A stand-in vendor chain, forged reports and a release manifest, behind the `test-fixtures` feature |
| `src/tests/` | Unit tests, with the vendor's real intermediate certificates |

## Configuration

The `test-fixtures` feature exposes the stand-in vendor chain for this crate's tests, the server's
tests and the development scenarios. `examples/verifier_fixtures.rs` writes the attestation fixtures
that the browser verifier's scenario checks.

## Testing

```shell
cargo test -p engine-verify
```

The command needs the Rust toolchain that the root README's [Getting it](../../README.md#getting-it)
names.

## License

Licensed under the Apache License, Version 2.0, whose text is in [LICENSE](../../LICENSE).
