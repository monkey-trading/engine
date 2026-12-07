use std::sync::Mutex;

use engine_core::command::AdminCommand;
use k256::ecdsa::SigningKey;

use super::*;

/// The path wallets use encodes as the app reads it, and prints back as written.
#[test]
fn the_default_path_encodes_each_step_big_endian_with_its_hardened_bit() {
    let path: DerivationPath = DEFAULT_PATH.parse().unwrap();
    let mut expected = vec![5];
    for step in [0x8000_002c_u32, 0x8000_003c, 0x8000_0000, 0, 0] {
        expected.extend(step.to_be_bytes());
    }
    assert_eq!(path.encode(), expected);
    assert_eq!(format!("{path:?}"), DEFAULT_PATH);
    assert_eq!("m/44h/60h/0h/0/1".parse::<DerivationPath>().unwrap().encode()[17..], 1u32.to_be_bytes());
    for bad in ["44'/60'", "m/", "m/x", "m/2147483648", "m/1/2/3/4/5/6/7/8/9/10/11"] {
        assert!(bad.parse::<DerivationPath>().is_err(), "{bad}");
    }
}

/// The device's signature over an admin command's two hashes is the operator's ECDSA signature over `admin_hash`,
/// and the APDU the device received carries the path and both hashes.
#[tokio::test]
async fn the_device_signs_an_admin_commands_typed_data_as_admin_hash() {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let device = StandIn::new(key.clone());
    let ledger = Ledger::open(Box::new(device.clone()), DEFAULT_PATH.parse().unwrap()).await.unwrap();
    assert_eq!(ledger.address(), eip712::address(key.verifying_key()));
    let domain = eip712::domain(31337, AccountId([7; 20]));
    let command = AdminCommand::SetNotice { text: "maintenance at noon".into() };
    let (separator, struct_hash) = eip712::admin_typed_hashes(&domain, &command, 3, 1_000);
    let signature = ledger.sign_typed(separator, struct_hash).await.unwrap();
    let digest = eip712::admin_hash(&domain, &command, 3, 1_000);
    assert_eq!(typed_digest(separator, struct_hash), digest);
    assert_eq!(eip712::recover(&digest, &signature), Some(ledger.address()));
    let sent = device.sent.lock().unwrap().last().cloned().unwrap();
    assert_eq!(&sent[..4], &[CLA, INS_SIGN_EIP712, 0, 0]);
    assert_eq!(&sent[5..26], &DEFAULT_PATH.parse::<DerivationPath>().unwrap().encode()[..]);
    assert_eq!(&sent[26..58], separator.as_slice());
    assert_eq!(&sent[58..], struct_hash.as_slice());
}

/// A declined request, a locked device, a signature by another key and an address that is not the device's key
/// are each refused.
#[tokio::test]
async fn a_declined_or_inconsistent_device_is_refused() {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let path = || DEFAULT_PATH.parse::<DerivationPath>().unwrap();
    let hashes = (B256::repeat_byte(1), B256::repeat_byte(2));

    let declining = StandIn { status: SW_DENIED, ..StandIn::new(key.clone()) };
    let ledger = Ledger::open(Box::new(StandIn::new(key.clone())), path()).await.unwrap();
    let ledger = Ledger { transport: Box::new(declining), ..ledger };
    let err = ledger.sign_typed(hashes.0, hashes.1).await.unwrap_err();
    assert!(format!("{err:#}").contains("declined on the Ledger"), "{err:#}");

    let locked = StandIn { status: 0x6d00, ..StandIn::new(key.clone()) };
    let err = Ledger::open(Box::new(locked), path()).await.err().unwrap();
    assert!(format!("{err:#}").contains("open its Ethereum app"), "{err:#}");

    let other = SigningKey::from_slice(&[0x43; 32]).unwrap();
    let swapped = StandIn { signer: other.clone(), ..StandIn::new(key.clone()) };
    let ledger = Ledger::open(Box::new(swapped), path()).await.unwrap();
    let err = ledger.sign_typed(hashes.0, hashes.1).await.unwrap_err();
    assert!(format!("{err:#}").contains("does not recover to its address"), "{err:#}");

    let misnamed = StandIn { named: Some(eip712::address(other.verifying_key())), ..StandIn::new(key) };
    let err = Ledger::open(Box::new(misnamed), path()).await.err().unwrap();
    assert!(format!("{err:#}").contains("which is not its public key's"), "{err:#}");
}

// ── Helpers ──

/// A stand-in for a Ledger running the Ethereum app, holding `key` at every path: it answers the address and
/// EIP-712 instructions as the app does, signing with `signer`, naming `named` as the address when set, and ends
/// a signing request with `status`.
#[derive(Clone)]
pub(crate) struct StandIn {
    key: SigningKey,
    signer: SigningKey,
    named: Option<AccountId>,
    status: u16,
    sent: std::sync::Arc<Mutex<Vec<Vec<u8>>>>,
}

impl StandIn {
    /// A device holding `key`, which signs with it and confirms every request.
    pub(crate) fn new(key: SigningKey) -> Self {
        Self { signer: key.clone(), key, named: None, status: SW_OK, sent: Default::default() }
    }

    /// The answer the app gives to `apdu`.
    fn answer(&self, apdu: &[u8]) -> Answer {
        let (ins, data) = (apdu[1], &apdu[5..]);
        if ins == INS_GET_ADDRESS {
            if self.status != SW_OK && self.status != SW_DENIED {
                return Answer { data: Vec::new(), status: self.status };
            }
            let point = self.key.verifying_key().to_sec1_point(false);
            let address = self.named.unwrap_or_else(|| eip712::address(self.key.verifying_key()));
            let mut out = vec![65];
            out.extend_from_slice(point.as_bytes());
            out.push(40);
            out.extend_from_slice(hex::encode(address.0).as_bytes());
            return Answer { data: out, status: SW_OK };
        }
        assert_eq!(ins, INS_SIGN_EIP712);
        if self.status != SW_OK {
            return Answer { data: Vec::new(), status: self.status };
        }
        let steps = usize::from(data[0]);
        let hashes = &data[1 + 4 * steps..];
        let separator = B256::from_slice(&hashes[..32]);
        let struct_hash = B256::from_slice(&hashes[32..]);
        let signature = eip712::sign(&self.signer, &typed_digest(separator, struct_hash));
        let mut out = vec![signature[64]];
        out.extend_from_slice(&signature[..64]);
        Answer { data: out, status: SW_OK }
    }
}

impl Transport for StandIn {
    fn exchange<'a>(&'a self, apdu: Vec<u8>) -> Exchange<'a> {
        let answer = self.answer(&apdu);
        self.sent.lock().unwrap().push(apdu);
        Box::pin(async move { Ok(answer) })
    }
}
