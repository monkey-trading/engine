//! Test fixtures, for this crate's tests, the node's, and the dev scenarios: a stand-in vendor
//! chain with the real shapes and names of the Genoa product line, forged reports of versions 2 to 6
//! on the firmware's wire layout from a chip shaped like the Siena part the launch host carries, the
//! release manifest, and the collateral a node would relay for them.

use engine_wire::PqPublicKey;
use engine_wire::wrap::{DecryptionKey, EncryptionKey};
use p384::ecdsa::signature::Signer as _;
use p384::pkcs8::DecodePrivateKey as _;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, CustomExtension, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    SerialNumber,
};

use crate::report::REPORT_LEN;
use crate::{
    Attestation, AttestationBundle, CpuModel, Cpuid, MitigationVectors, RelayedCollateral, ReleaseManifest, Tcb,
};

/// A stand-in vendor chain with the real shape: a self-signed root, an intermediate, and the
/// chip key that signs reports, plus the vendor's extension OIDs binding the VCEK to `chip_id`
/// and `tcb`.
pub struct TestChain {
    pub ark: Certificate,
    pub ask: Certificate,
    pub vcek: Certificate,
    pub vcek_key: KeyPair,
    pub ark_params: CertificateParams,
    pub ark_key: KeyPair,
    pub ask_params: CertificateParams,
    pub ask_key: KeyPair,
}

/// The VCEK's serial in every fixture chain, so a revocation list can name it. The high bit of
/// the first significant byte is set, so DER encodings of the serial carry a sign-padding zero.
pub const VCEK_SERIAL: u64 = 0x8A11CE;

/// The product line the stand-in chain certifies under, which `--processor` and `tee.processor` name.
pub const PROCESSOR: &str = "Genoa";
/// The product name the stand-in VCEK carries: the product line alone, as Siena's VCEKs carry it.
pub const PRODUCT_NAME: &str = "Genoa";
pub const POLICY: u64 = 0x30000;
/// SNPActive and SecureTSC, as the image launches with.
pub const GUEST_FEATURES: u64 = 0x201;
pub const REPORTED_TCB: Tcb = Tcb { boot_loader: 4, tee: 0, snp: 8, microcode: 205 };
/// The platform's committed TCB, below the reported one as after a firmware update not yet committed.
pub const COMMITTED_TCB: Tcb = Tcb { boot_loader: 3, tee: 0, snp: 7, microcode: 200 };
/// The CPUID a report of version 3 or later carries: family 19h, model A0h, stepping 2, a Siena part.
pub const CPUID: Cpuid = Cpuid { family: 0x19, model: 0xA0, stepping: 0x02 };
/// The mitigation vectors a report of version 5 or later carries: bit 0 verified at launch, and bits
/// 0 and 1 verified when the report was issued.
pub const MITIGATION_VECTORS: MitigationVectors = MitigationVectors { launch: 0x1, current: 0x3 };

/// A DER INTEGER extension value, the encoding the vendor signs: values with the high bit set
/// take a leading zero so the INTEGER stays positive.
pub fn der_integer(value: u8) -> Vec<u8> {
    if value < 0x80 { vec![0x02, 0x01, value] } else { vec![0x02, 0x02, 0x00, value] }
}

/// A DER IA5String extension value.
pub fn der_ia5(text: &str) -> Vec<u8> {
    let mut value = vec![0x16, text.len() as u8];
    value.extend_from_slice(text.as_bytes());
    value
}

pub fn test_chain(chip_id: [u8; 64], tcb: Tcb) -> TestChain {
    test_chain_with(chip_id, tcb, Variants::default())
}

/// What differs from the vendor-shaped chain in a negative test: nothing by default.
#[derive(Default)]
pub struct Variants<'a> {
    pub struct_version: u8,
    /// The product line the root and intermediate are named for, in place of `PROCESSOR`.
    pub line: Option<&'a str>,
    /// The product name the VCEK carries, in place of `PRODUCT_NAME`.
    pub product_name: Option<&'a str>,
    /// Signs the VCEK with this key while keeping the intermediate's issuer name, so only the
    /// signature differs; likewise for the intermediate and the root's name.
    pub vcek_signer: Option<&'a KeyPair>,
    pub ask_signer: Option<&'a KeyPair>,
    /// Wraps the hardware id extension in an OCTET STRING, the tagged form the vendor may adopt.
    pub tagged_hwid: bool,
    /// Issues the VCEK already expired, for the validity-window test.
    pub expired_vcek: bool,
    /// Issues the VCEK with a not-before in the future, for the validity-window test.
    pub not_yet_valid_vcek: bool,
}

/// A chain with the given variations from the vendor shape, for the negative tests.
pub fn test_chain_with(chip_id: [u8; 64], tcb: Tcb, variants: Variants<'_>) -> TestChain {
    let line = variants.line.unwrap_or(PROCESSOR);
    let ark_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let mut ark_params = ca_params(&format!("ARK-{line}"));
    ark_params.serial_number = Some(SerialNumber::from(1));
    let ark = ark_params.self_signed(&ark_key).unwrap();

    let ask_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let mut ask_params = ca_params(&format!("SEV-{line}"));
    ask_params.serial_number = Some(SerialNumber::from(2));
    let ask_signer = variants.ask_signer.unwrap_or(&ark_key);
    let ask = ask_params.signed_by(&ask_key, &Issuer::from_params(&ark_params, ask_signer)).unwrap();

    let vcek_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let mut vcek_params = CertificateParams::new(Vec::new()).unwrap();
    vcek_params.serial_number = Some(SerialNumber::from(VCEK_SERIAL));
    if variants.expired_vcek {
        vcek_params.not_after = rcgen::date_time_ymd(2020, 1, 1);
    }
    if variants.not_yet_valid_vcek {
        vcek_params.not_before = rcgen::date_time_ymd(2030, 1, 1);
    }
    vcek_params.distinguished_name.push(DnType::CommonName, "VCEK-Test");
    vcek_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    vcek_params.custom_extensions = vcek_extensions(chip_id, tcb, variants.struct_version, variants.tagged_hwid);
    if let Some(name) = variants.product_name {
        vcek_params.custom_extensions[1] =
            CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 2], der_ia5(name));
    }
    let vcek_signer = variants.vcek_signer.unwrap_or(&ask_key);
    let vcek = vcek_params.signed_by(&vcek_key, &Issuer::from_params(&ask_params, vcek_signer)).unwrap();
    TestChain { ark, ask, vcek, vcek_key, ark_params, ark_key, ask_params, ask_key }
}

/// A genuine VCEK of `chain` (signed by its intermediate) for another chip.
pub fn vcek_for(chain: &TestChain, chip_id: [u8; 64], tcb: Tcb) -> Certificate {
    vcek_issued(chain, chip_id, tcb, PRODUCT_NAME).0
}

/// A genuine VCEK of `chain` for `chip_id` at `tcb` that carries `product_name`, and its key, as
/// the vendor issues one to each chip of a model.
pub fn vcek_issued(chain: &TestChain, chip_id: [u8; 64], tcb: Tcb, product_name: &str) -> (Certificate, KeyPair) {
    vcek_issued_by((&chain.ask_params, &chain.ask_key), chip_id, tcb, product_name)
}

/// A VCEK the intermediate `(params, key)` issues for `chip_id` at `tcb`, carrying `product_name`, and
/// its key.
pub fn vcek_issued_by(
    (ask_params, ask_key): (&CertificateParams, &KeyPair),
    chip_id: [u8; 64],
    tcb: Tcb,
    product_name: &str,
) -> (Certificate, KeyPair) {
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.serial_number = Some(SerialNumber::from(VCEK_SERIAL));
    params.distinguished_name.push(DnType::CommonName, "VCEK-Test");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.custom_extensions = vcek_extensions(chip_id, tcb, 0, false);
    params.custom_extensions[1] =
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 2], der_ia5(product_name));
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let cert = params.signed_by(&key, &Issuer::from_params(ask_params, ask_key)).unwrap();
    (cert, key)
}

/// An intermediate named `common_name` that `chain`'s root signs, with its parameters and key: the
/// shape of another product line's intermediate under this root.
pub fn intermediate_named(chain: &TestChain, common_name: &str) -> (Certificate, CertificateParams, KeyPair) {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let mut params = ca_params(common_name);
    params.serial_number = Some(SerialNumber::from(2));
    let cert = params.signed_by(&key, &Issuer::from_params(&chain.ark_params, &chain.ark_key)).unwrap();
    (cert, params, key)
}

/// The vendor's VCEK extension set for `chip_id` and `tcb`.
pub fn vcek_extensions(chip_id: [u8; 64], tcb: Tcb, struct_version: u8, tagged_hwid: bool) -> Vec<CustomExtension> {
    let hwid = if tagged_hwid {
        let mut tagged = vec![0x04, 64];
        tagged.extend_from_slice(&chip_id);
        tagged
    } else {
        // The vendor signs the hardware id with no ASN.1 tag.
        chip_id.to_vec()
    };
    vec![
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 1], der_integer(struct_version)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 2], der_ia5(PRODUCT_NAME)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 3, 1], der_integer(tcb.boot_loader)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 3, 2], der_integer(tcb.tee)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 3, 3], der_integer(tcb.snp)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 3, 8], der_integer(tcb.microcode)),
        CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 3704, 1, 4], hwid),
    ]
}

/// A CRL revoking `revoked_serials` in the vendor's usual form.
pub fn crl_revoking(chain: &TestChain, revoked_serials: &[SerialNumber]) -> String {
    crl_signed(chain, revoked_serials, (2024, 1, 1), (2049, 1, 1), None)
}

/// When a revocation list's `nextUpdate` falls: on a date, or a number of seconds from now.
pub enum CrlEnd {
    Date((i32, u8, u8)),
    SecondsFromNow(i64),
}

impl From<(i32, u8, u8)> for CrlEnd {
    fn from(date: (i32, u8, u8)) -> Self {
        Self::Date(date)
    }
}

/// A revocation list with the given window and signer, in PEM. `signer` keeps the fixture
/// root's issuer name while signing with another key, so only the signature differs.
pub fn crl_signed(
    chain: &TestChain,
    revoked_serials: &[SerialNumber],
    from: (i32, u8, u8),
    to: impl Into<CrlEnd>,
    signer: Option<&KeyPair>,
) -> String {
    use rcgen::{CertificateRevocationListParams, RevokedCertParams};
    let revoked = revoked_serials
        .iter()
        .map(|serial| RevokedCertParams {
            serial_number: serial.clone(),
            revocation_time: rcgen::date_time_ymd(2024, 1, 1),
            reason_code: None,
            invalidity_date: None,
        })
        .collect();
    let params = CertificateRevocationListParams {
        this_update: rcgen::date_time_ymd(from.0, from.1, from.2),
        next_update: match to.into() {
            CrlEnd::Date((year, month, day)) => rcgen::date_time_ymd(year, month, day),
            CrlEnd::SecondsFromNow(secs) => {
                let now = x509_parser::time::ASN1Time::now().timestamp();
                x509_parser::time::ASN1Time::from_timestamp(now + secs).unwrap().to_datetime()
            }
        },
        crl_number: SerialNumber::from(1),
        issuing_distribution_point: None,
        revoked_certs: revoked,
        key_identifier_method: chain.ark_params.key_identifier_method.clone(),
    };
    let signer = signer.unwrap_or(&chain.ark_key);
    let crl = params.signed_by(&Issuer::from_params(&chain.ark_params, signer)).unwrap();
    pem_wrap(crl.der().as_ref(), "X509 CRL")
}

pub fn ca_params(common_name: &str) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, common_name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    params
}

/// A certificate as ASCII PEM, which the issuer-chain endpoint serves and `--root` takes; the
/// crate builds without a PEM writer, so the DER wraps here.
pub fn pem(cert: &Certificate) -> String {
    pem_wrap(cert.der().as_ref(), "CERTIFICATE")
}

/// DER as a PEM block with the given label.
pub fn pem_wrap(der: &[u8], label: &str) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let body = encoded
        .as_bytes()
        .chunks(64)
        .map(|chunk| std::str::from_utf8(chunk).expect("base64 is ASCII"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
}

/// The fixture's enclave identity and configuration: what a real quote would bind.
pub struct Enclave {
    pub bundle: AttestationBundle,
    pub chip_id: [u8; 64],
}

pub fn enclave() -> Enclave {
    Enclave {
        bundle: AttestationBundle {
            enclave_address: [0x5e; 20],
            config_sha256: [0xc0; 32],
            tls_public_key_sha256: [0x71; 32],
            pq_public_key: Some(pq_key(0x5e)),
            encryption_key: Some(encryption_key(0x5e)),
        },
        chip_id: [0x9d; 64],
    }
}

/// An ML-DSA-65 public key: 1,952 bytes of `byte`, which encode a key as any 1,952 bytes do. Nothing
/// in an attestation signs with it.
pub fn pq_key(byte: u8) -> PqPublicKey {
    PqPublicKey::from_bytes(&[byte; engine_wire::PQ_PUBLIC_KEY_BYTES]).expect("1,952 bytes are a key")
}

/// Returns the encryption key X-Wing expands from 32 bytes of `byte`. Nothing in an attestation wraps to it.
pub fn encryption_key(byte: u8) -> EncryptionKey {
    DecryptionKey::from_seed(&[byte; 32]).encryption_key().clone()
}

/// A version-3 report, the earliest a release accepts, the test VCEK signs over the fixture's report
/// data and the given release fields (see `forged_report_at`).
pub fn forged_report(chain: &TestChain, measurement: [u8; 48], report_data: [u8; 64], chip_id: [u8; 64]) -> Vec<u8> {
    forged_report_at(chain, 3, measurement, report_data, chip_id)
}

/// A report of `version` the test VCEK signs over the fixture's report data and the given release
/// fields, with the firmware's wire layout: the TCB packed with boot_loader in byte 0, tee in byte
/// 1, snp in byte 6, and microcode in byte 7, `CPUID` from version 3 and `MITIGATION_VECTORS` from
/// version 5, signed as `sign_report` signs.
pub fn forged_report_at(
    chain: &TestChain,
    version: u32,
    measurement: [u8; 48],
    report_data: [u8; 64],
    chip_id: [u8; 64],
) -> Vec<u8> {
    let mut report = vec![0u8; REPORT_LEN];
    report[0x00..0x04].copy_from_slice(&version.to_le_bytes());
    report[0x08..0x10].copy_from_slice(&POLICY.to_le_bytes());
    report[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
    report[0x38..0x40].copy_from_slice(&REPORTED_TCB.to_packed().to_le_bytes());
    report[0x50..0x90].copy_from_slice(&report_data);
    report[0x90..0xC0].copy_from_slice(&measurement);
    report[0x180..0x188].copy_from_slice(&REPORTED_TCB.to_packed().to_le_bytes());
    if version >= 3 {
        report[0x188..0x18B].copy_from_slice(&[CPUID.family, CPUID.model, CPUID.stepping]);
    }
    report[0x1A0..0x1E0].copy_from_slice(&chip_id);
    report[0x1E0..0x1E8].copy_from_slice(&COMMITTED_TCB.to_packed().to_le_bytes());
    if version >= 5 {
        report[0x1F8..0x200].copy_from_slice(&MITIGATION_VECTORS.launch.to_le_bytes());
        report[0x200..0x208].copy_from_slice(&MITIGATION_VECTORS.current.to_le_bytes());
    }
    sign_report(chain, &mut report);
    report
}

/// Signs `report`'s first `0x2A0` bytes with `chain`'s VCEK, writing each signature scalar
/// little-endian into the first 48 bytes of its 72-byte field, so a test can change a field and
/// sign again.
pub fn sign_report(chain: &TestChain, report: &mut [u8]) {
    sign_report_with(&chain.vcek_key, report);
}

/// Signs `report` as `sign_report` does, with the VCEK key `vcek_key`.
pub fn sign_report_with(vcek_key: &KeyPair, report: &mut [u8]) {
    let key = p384::ecdsa::SigningKey::from_pkcs8_der(&vcek_key.serialize_der()).unwrap();
    let signature: p384::ecdsa::Signature = key.sign(&report[..0x2A0]);
    let signature = signature.to_bytes();
    for (i, byte) in signature[..48].iter().rev().enumerate() {
        report[0x2A0 + i] = *byte;
    }
    for (i, byte) in signature[48..].iter().rev().enumerate() {
        report[0x2E8 + i] = *byte;
    }
}

/// The attestation JSON a node with this quote would serve for `bundle`.
pub fn attestation(bundle: &AttestationBundle, quote: &[u8]) -> Attestation {
    let report_data = bundle.report_data();
    Attestation {
        provider: "sev_guest".into(),
        enclave_address: format!("0x{}", hex::encode(bundle.enclave_address)),
        config_sha256: format!("0x{}", hex::encode(bundle.config_sha256)),
        tls_public_key_sha256: format!("0x{}", hex::encode(bundle.tls_public_key_sha256)),
        pq_public_key: bundle.pq_public_key.as_ref().map(PqPublicKey::to_base64),
        encryption_key: bundle.encryption_key.as_ref().map(EncryptionKey::to_base64),
        bundle: format!("0x{}", hex::encode(bundle.encode())),
        report_data: format!("0x{}", hex::encode(report_data)),
        quote: format!("0x{}", hex::encode(quote)),
    }
}

pub const LAUNCH_DIGEST: [u8; 48] = [0x1d; 48];

/// The release manifest the fixture verifies against, as published text: it lists the fixture's CPU
/// model, whose minimum TCB sits below the fixture's reported TCB in every component.
pub fn release_toml() -> String {
    format!(
        r#"
format = 2
name = "test-release-v1"
launch_digest = "0x{}"
policy = "0x{:x}"
guest_features = "0x{:x}"

[[cpu_models]]
product_name = "{PRODUCT_NAME}"
family = 0x{:02x}
model = 0x{:02x}
stepping = 0x{:02x}
minimum_tcb = {{ boot_loader = 3, tee = 0, snp = 8, microcode = 115 }}

[config_hashes]
"node.toml" = "0x{}"
"#,
        hex::encode(LAUNCH_DIGEST),
        POLICY,
        GUEST_FEATURES,
        CPUID.family,
        CPUID.model,
        CPUID.stepping,
        hex::encode([0xc0; 32])
    )
}

/// The fixture's CPU model at its release minimum, as a node's `[[tee.cpu_models]]` lists it.
pub fn cpu_model() -> CpuModel {
    release().cpu_models.remove(0)
}

pub fn release() -> ReleaseManifest {
    ReleaseManifest::from_toml(&release_toml()).unwrap()
}

/// The standard fixtures every happy-path test shares.
pub fn fixtures() -> (TestChain, Enclave, Attestation) {
    let enclave = enclave();
    let chain = test_chain(enclave.chip_id, REPORTED_TCB);
    let attestation = attestation(
        &enclave.bundle,
        &forged_report(&chain, LAUNCH_DIGEST, enclave.bundle.report_data(), enclave.chip_id),
    );
    (chain, enclave, attestation)
}

/// The release's enclave on a chip of `cpuid` at `tcb`, under `chain`: a report of `version` signed by
/// a VCEK the chain issued for that chip and TCB under `product_name`, and the collateral for it.
pub fn quote_from(
    chain: &TestChain,
    version: u32,
    cpuid: Cpuid,
    product_name: &str,
    tcb: Tcb,
) -> (Attestation, RelayedCollateral) {
    let enclave = enclave();
    let (vcek, key) = vcek_issued(chain, enclave.chip_id, tcb, product_name);
    let mut report = forged_report_at(chain, version, LAUNCH_DIGEST, enclave.bundle.report_data(), enclave.chip_id);
    report[0x38..0x40].copy_from_slice(&tcb.to_packed().to_le_bytes());
    report[0x180..0x188].copy_from_slice(&tcb.to_packed().to_le_bytes());
    if version >= 3 {
        report[0x188..0x18B].copy_from_slice(&[cpuid.family, cpuid.model, cpuid.stepping]);
    }
    sign_report_with(&key, &mut report);
    let collateral = RelayedCollateral { vcek: vcek.der().to_vec(), ..collateral_of(chain, &crl_revoking(chain, &[])) };
    (attestation(&enclave.bundle, &report), collateral)
}

/// The collateral a node would relay for `chain`, with `crl_pem` as its list.
pub fn collateral_of(chain: &TestChain, crl_pem: &str) -> RelayedCollateral {
    let mut blocks = x509_parser::pem::Pem::iter_from_buffer(crl_pem.as_bytes());
    RelayedCollateral {
        vcek: chain.vcek.der().to_vec(),
        intermediate: chain.ask.der().to_vec(),
        root: chain.ark.der().to_vec(),
        crl: blocks.next().expect("a PEM block").expect("well-formed PEM").contents,
        fetched_at: 1,
    }
}
