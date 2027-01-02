//! The KEM a handover and a delivery run under. From this release on, the keys, the log's tail and the delivered
//! secrets travel under HPKE with X-Wing (KEM `0x647a`), and every challenge, request and delivery offer names it. A
//! release from before X-Wing names none and speaks DHKEM(X25519).
//!
//! A successor or an `engine admin` from before X-Wing cannot read the challenge or the offer of a release with it,
//! whose `kem` field its schema refuses: the successor stops before it sends a request, and the tool before it encrypts
//! anything. A holder with X-Wing refuses a request that names no KEM, which only a connection altered after its
//! challenge can carry (`ensure_requested_kem`), and the tool refuses an enclave from before X-Wing, naming both
//! formats (`ensure_kem`).
//!
//! The upgrade into X-Wing is the one exception (owner, 2026-12-05): a successor takes the keys and the delivered
//! secrets from a holder from before X-Wing once, over DHKEM(X25519) in that release's format (`Format::Classical`). It
//! raises the Warning `handover_classical_kem`, since the delivered secrets crossed a classical KEM and are rotated after
//! the upgrade. The keys themselves are classical keys, which a quantum computer reads from their public halves anyway.
//!
//! The KEM's name stays the same across X-Wing's drafts, so a change in the bytes it produces or accepts, which the
//! recorded vector catches (`tests`), needs new tags and a new KEM named in every message, or the releases on either
//! side of it cannot hand over to each other.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::{X25519HkdfSha256, XWing};
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use tracing::warn;

use crate::handover::KEY_SET_FORMAT;

/// The HPKE suite: X-Wing (X25519 and ML-KEM-768), HKDF-SHA256, ChaCha20-Poly1305. What it carries stays private
/// unless both X25519 and ML-KEM-768 fall.
pub(crate) type Kx = XWing;

/// The KEM of a holder from before X-Wing, which a successor reads once (`Format::Classical`).
pub(crate) type ClassicalKx = X25519HkdfSha256;

/// The KEM every handover challenge and request names, and every delivery offer: X-Wing's, `0x647a`.
pub(crate) const KEM_ID: u16 = <Kx as Kem>::KEM_ID;

/// The tag of a request for the keys naming `KEY_SET_FORMAT` under X-Wing, as this release's holder derives it.
pub(super) const HYBRID_REQUEST_TAG: &[u8] = b"engine.handover.request.v6";
/// The tag of a tail request naming `KEY_SET_FORMAT` under X-Wing, as this release's holder derives it.
pub(super) const HYBRID_TAIL_TAG: &[u8] = b"engine.handover.tail-request.v3";
/// The key-set format of a holder from before the encryption key, whose keys carry no X-Wing seed. It is 2 because
/// that holder states format 2. A successor asks that holder under the tags that the holder derives,
/// `engine.handover.request.v5` and `engine.handover.tail-request.v2`.
pub(super) const KEY_SET_BEFORE_ENCRYPTION: u32 = 2;
// The tags above bind format 3 alone: a new key-set format needs tags of its own, or a quote over a request naming one
// would pass for the other.
const _: () = assert!(KEY_SET_FORMAT == 3, "a new key-set format needs report data tags of its own");

/// The refusal of a request naming key-set format `key_set` in `format`, which no report data tag binds.
fn unbound(format: Format, key_set: u32) -> anyhow::Error {
    anyhow::anyhow!(
        "no report data binds key-set format {key_set} in the {format:?} handover: this release binds formats \
         {KEY_SET_BEFORE_ENCRYPTION} and {KEY_SET_FORMAT}, under X-Wing alone"
    )
}

/// What a release from before X-Wing speaks, by its formats.
const CLASSICAL: &str = "DHKEM(X25519), as every release before X-Wing does (handover request v3, secret delivery v1)";

/// The format a successor asks a holder in: X-Wing's, or, from a holder from before X-Wing, that release's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    XWing,
    Classical,
}

impl Format {
    /// The format of the holder whose challenge names `kem`: X-Wing's for `KEM_ID`, the classical one for none, as a
    /// holder from before X-Wing names none.
    ///
    /// The host carries the challenge and can strip the field. That moves nothing: a holder with X-Wing refuses the
    /// classical request before its stop (`ensure_requested_kem`), and the keys or secrets of a holder from before
    /// X-Wing open only under the tags its quote binds, so the request asks only the holder that answers it.
    /// Error cases:
    /// - `kem` names another KEM
    pub(crate) fn of_holder(kem: Option<u16>) -> anyhow::Result<Self> {
        match kem {
            None => Ok(Self::Classical),
            kem => ensure_kem("the predecessor", kem).map(|()| Self::XWing),
        }
    }

    /// The KEM a request in this format names: none in the classical one, whose holder refuses a field it does not
    /// read.
    pub(crate) fn kem(self) -> Option<u16> {
        match self {
            Self::XWing => Some(KEM_ID),
            Self::Classical => None,
        }
    }

    /// Returns the tag of the report data of a request for the keys that states the key-set format `key_set`. The tag
    /// puts the format under the request's quote and standby signature. A request that states `KEY_SET_FORMAT` has a
    /// tag of its own. A request that states `KEY_SET_BEFORE_ENCRYPTION` goes to a holder from before the encryption
    /// key, and has the tag that holder derives. A classical request states none, because its holder is from before
    /// X-Wing and so from before the hybrid identity too.
    /// Error cases:
    /// - `key_set` names another format, or any in the classical format: no tag binds it (`unbound`)
    pub(super) fn request_tag(self, key_set: Option<u32>) -> anyhow::Result<&'static [u8]> {
        match (self, key_set) {
            (Self::XWing, Some(KEY_SET_FORMAT)) => Ok(HYBRID_REQUEST_TAG),
            (Self::XWing, Some(KEY_SET_BEFORE_ENCRYPTION)) => Ok(b"engine.handover.request.v5"),
            (Self::XWing, None) => Ok(b"engine.handover.request.v4"),
            (Self::Classical, None) => Ok(b"engine.handover.request.v3"),
            (format, Some(other)) => Err(unbound(format, other)),
        }
    }

    /// The tag of a tail request's report data, for a request naming the key-set format `key_set`, as `request_tag`.
    /// Error cases:
    /// - `key_set` names another format, or any in the classical format: no tag binds it (`unbound`)
    pub(super) fn tail_tag(self, key_set: Option<u32>) -> anyhow::Result<&'static [u8]> {
        match (self, key_set) {
            (Self::XWing, Some(KEY_SET_FORMAT)) => Ok(HYBRID_TAIL_TAG),
            (Self::XWing, Some(KEY_SET_BEFORE_ENCRYPTION)) => Ok(b"engine.handover.tail-request.v2"),
            (Self::XWing, None) => Ok(b"engine.handover.tail-request.v1"),
            (Self::Classical, None) => Ok(b"engine.handover.request.v2"),
            (format, Some(other)) => Err(unbound(format, other)),
        }
    }

    /// The tag of the report data the keys' quote binds.
    pub(super) fn keys_tag(self) -> &'static [u8] {
        match self {
            Self::XWing => b"engine.handover.keys.v2",
            Self::Classical => b"engine.handover.keys.v1",
        }
    }

    /// The tag of the keys' HPKE `info`.
    pub(super) fn keys_info_tag(self) -> &'static [u8] {
        match self {
            Self::XWing => b"engine.handover.v2",
            Self::Classical => b"engine.handover.v1",
        }
    }

    /// The tag of a request for the secrets alone.
    pub(super) fn secrets_request_tag(self) -> &'static [u8] {
        match self {
            Self::XWing => b"engine.handover.secrets-request.v2",
            Self::Classical => b"engine.handover.secrets-request.v1",
        }
    }

    /// The tag of the moved secrets' report data and HPKE `info`.
    pub(super) fn secrets_tag(self) -> &'static [u8] {
        match self {
            Self::XWing => b"engine.handover.secrets.v2",
            Self::Classical => b"engine.handover.secrets.v1",
        }
    }

    /// `refusal` from a holder, saying for a classical request that its format came from a challenge naming no KEM,
    /// which only a host's alteration explains if the holder runs X-Wing.
    pub(crate) fn refused(self, refusal: anyhow::Error) -> anyhow::Error {
        match self {
            Self::XWing => refusal,
            Self::Classical => refusal.context(
                "this successor asked in the format before X-Wing, as the holder's challenge named no KEM; if that \
                 holder runs X-Wing, the host altered its challenge",
            ),
        }
    }

    /// Raises the Warning `handover_classical_kem` once `what` came over DHKEM(X25519); nothing for X-Wing.
    pub(super) fn warn_if_classical(self, what: &str) {
        if self == Self::Classical {
            warn!(
                alert = "handover_classical_kem",
                what,
                holder = CLASSICAL,
                "took the {what} from a holder from before X-Wing over DHKEM(X25519), once, for the upgrade into \
                 X-Wing: rotate the delivered secrets, which crossed a classical KEM"
            );
        }
    }
}

/// Refuses a peer whose message names another KEM than `KEM_ID`, or none, as a release from before X-Wing names
/// none: what `peer` speaks and what this release speaks, by name and format.
/// Error cases:
/// - `kem` is not `KEM_ID`
pub(crate) fn ensure_kem(peer: &str, kem: Option<u16>) -> anyhow::Result<()> {
    let theirs = match kem {
        Some(KEM_ID) => return Ok(()),
        Some(other) => format!("KEM 0x{other:04x}, which this release does not speak"),
        None => CLASSICAL.to_owned(),
    };
    Err(anyhow::anyhow!(
        "{peer} speaks {theirs}, and this release hands over and takes secrets only under X-Wing, KEM 0x{KEM_ID:04x} \
         (handover request v4 or v5, secret delivery v2)"
    ))
}

/// Refuses a successor's request that names another KEM than `KEM_ID`, or none. A release from before X-Wing cannot
/// read this holder's challenge, which names X-Wing, so a request naming none comes from a connection altered after it.
/// Error cases:
/// - `kem` is not `KEM_ID`
pub(crate) fn ensure_requested_kem(kem: Option<u16>) -> anyhow::Result<()> {
    match kem {
        None => Err(anyhow::anyhow!(
            "the successor's request names no KEM, though this holder's challenge named X-Wing, KEM 0x{KEM_ID:04x}: a \
             release from before X-Wing cannot read that challenge, so the connection was altered after it"
        )),
        kem => ensure_kem("the successor", kem),
    }
}

/// A successor's one-time key, in the format of the holder it asks. X-Wing's is boxed: it holds its ML-KEM key inline.
pub(crate) enum OneTimeKey {
    XWing(Box<<Kx as Kem>::PrivateKey>),
    Classical(<ClassicalKx as Kem>::PrivateKey),
}

impl OneTimeKey {
    /// A fresh key in `format`, and its public half's bytes.
    pub(crate) fn generate(format: Format) -> (Self, Vec<u8>) {
        match format {
            Format::XWing => {
                let (secret, public) = Kx::gen_keypair();
                (Self::XWing(Box::new(secret)), public.to_bytes().to_vec())
            }
            Format::Classical => {
                let (secret, public) = ClassicalKx::gen_keypair();
                (Self::Classical(secret), public.to_bytes().to_vec())
            }
        }
    }

    /// The format this key is for.
    pub(crate) fn format(&self) -> Format {
        match self {
            Self::XWing(_) => Format::XWing,
            Self::Classical(_) => Format::Classical,
        }
    }

    /// Opens what was sealed to this key's public half under `info` and `aad`.
    /// Error cases:
    /// - the encapsulated key is malformed, or the ciphertext does not open
    pub(crate) fn open(&self, info: &[u8], aad: &[u8], encapped: &[u8], ciphertext: &[u8]) -> anyhow::Result<Vec<u8>> {
        match self {
            Self::XWing(secret) => open_in::<Kx>(info, secret, aad, encapped, ciphertext),
            Self::Classical(secret) => open_in::<ClassicalKx>(info, secret, aad, encapped, ciphertext),
        }
    }
}

/// HPKE base-mode encryption under `K`, HKDF-SHA256 and ChaCha20-Poly1305: the encapsulated key and the ciphertext.
/// Its errors name nothing of the plaintext.
/// Error cases:
/// - the public key is not one of `K`'s, or encryption fails
pub(crate) fn seal_in<K: Kem>(
    info: &[u8],
    public_key: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let recipient =
        K::PublicKey::from_bytes(public_key).map_err(|_| anyhow::anyhow!("the key is not one this KEM takes"))?;
    let (encapped, ciphertext) =
        hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, K>(&OpModeS::Base, &recipient, info, plaintext, aad)
            .map_err(|_| anyhow::anyhow!("encrypting failed"))?;
    Ok((encapped.to_bytes().to_vec(), ciphertext))
}

/// Opens what `seal_in` encrypted under `K`. Its errors name nothing of the plaintext.
/// Error cases:
/// - the encapsulated key is malformed, or the ciphertext does not open
pub(crate) fn open_in<K: Kem>(
    info: &[u8],
    secret: &K::PrivateKey,
    aad: &[u8],
    encapped: &[u8],
    ciphertext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let encapped =
        K::EncappedKey::from_bytes(encapped).map_err(|_| anyhow::anyhow!("the encapsulated key is malformed"))?;
    hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, K>(&OpModeR::Base, secret, &encapped, info, ciphertext, aad)
        .map_err(|_| anyhow::anyhow!("the ciphertext does not open"))
}

#[cfg(test)]
mod tests;
