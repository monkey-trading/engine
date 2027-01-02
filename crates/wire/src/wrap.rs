//! Wrapped messages: what a client sends to the enclave's attested encryption key, and what the enclave
//! answers. They stay private unless both X25519 and ML-KEM-768 fall, whatever a party that holds a TLS
//! certificate the client trusts reads in transit. Signatures are not this module's concern: the enclave signs
//! the plaintext it wraps exactly as it signs an answer it does not wrap.
//!
//! The suite is HPKE (RFC 9180) in base mode with X-Wing (KEM `0x647a`, X25519 with ML-KEM-768),
//! HKDF-SHA256 and ChaCha20-Poly1305, the suite the handover runs under, from the `hpke` crate the workspace
//! pins. An exchange runs one HPKE context in each direction:
//!
//! - The client's first message is `SUITE`, then the 1,120-byte encapsulation to the encryption key, then the
//!   sealed plaintext: a fresh X-Wing public key for the answers (1,216 bytes), then the framed message. Its
//!   context's `info` is the exchange's request tag followed by `SUITE`.
//! - The enclave's first message is the 1,120-byte encapsulation to that answer key, then the sealed framed
//!   answer. Its context's `info` is the exchange's answer tag, `SUITE` and the client's encapsulation, so an
//!   answer opens only as the answer to the message it answers.
//! - Each later message in either direction is sealed in that direction's context alone, at the next nonce of the
//!   context's sequence. A dropped message makes every later message fail to open. A reordered message fails until
//!   the one due before it has opened. A repeated message fails to open, and the next message still opens.
//!
//! A framed message is its length (u32, big-endian), the message, then zero bytes up to the next multiple of
//! `PADDING` bytes. A party that sees the ciphertext learns the message's length only to that granularity, and
//! learns when each message was sent.
//!
//! The exchange's kind is in both tags, so a message wrapped for one kind never opens as the other. The key
//! id, which an attestation bundle binds, is keccak-256 of the 1,216-byte public key. Keys travel as standard
//! base64 with padding. No error message contains any part of a plaintext.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hpke::aead::{AeadCtxR, AeadCtxS, ChaCha20Poly1305};
use hpke::kdf::HkdfSha256;
use hpke::kem::XWing;
use hpke::rand_core::{CryptoRng, SeedableRng};
use hpke::{Deserializable, Kem, OpModeR, OpModeS, Serializable};
use sha3::{Digest, Keccak256};

mod api;
pub use api::{InnerAnswer, InnerRequest, WRAPPED_PATH};

/// The HPKE suite's KEM, KDF and AEAD ids, each a big-endian u16: X-Wing (`0x647a`), HKDF-SHA256 (`0x0001`)
/// and ChaCha20-Poly1305 (`0x0003`). Every first message from a client starts with them.
pub const SUITE: [u8; 6] = [0x64, 0x7a, 0x00, 0x01, 0x00, 0x03];
/// An X-Wing public key's length, which an encryption key and an answer key have.
pub const ENCRYPTION_KEY_BYTES: usize = 1216;
/// An X-Wing encapsulation's length, which starts the first message in each direction.
pub const ENCAPSULATION_BYTES: usize = 1120;
/// The granularity a framed message is padded to. A message shorter than 252 bytes is sent as 256.
pub const PADDING: usize = 256;
/// ChaCha20-Poly1305's tag, which ends every sealed message.
const TAG_BYTES: usize = 16;
/// A framed message's length prefix.
const LENGTH_BYTES: usize = 4;

const _: () = assert!(<XWing as Kem>::KEM_ID.to_be_bytes()[0] == SUITE[0] && <XWing as Kem>::KEM_ID == 0x647a);

type Sender = AeadCtxS<ChaCha20Poly1305, HkdfSha256, XWing>;
type Receiver = AeadCtxR<ChaCha20Poly1305, HkdfSha256, XWing>;

/// What a wrapped exchange carries, which both its HPKE contexts' `info` specify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exchange {
    /// One API request and its answer.
    Request,
    /// The client messages of one stream connection and the frames that answer them.
    Stream,
}

/// An enclave's attested encryption key: the X-Wing public key clients wrap to, and its key id.
#[derive(Clone)]
pub struct EncryptionKey {
    key: <XWing as Kem>::PublicKey,
    encoded: Vec<u8>,
    id: [u8; 32],
}

/// The enclave's half of the encryption key. `Debug` prints only the public key's id.
#[derive(Clone)]
pub struct DecryptionKey {
    key: <XWing as Kem>::PrivateKey,
    public: EncryptionKey,
}

/// A client's end of one exchange: the context it seals its messages in, the answer key it made for the
/// exchange, and, once the first answer has arrived, the context the answers open in.
pub struct ClientEnd {
    to_enclave: Sender,
    answer_key: <XWing as Kem>::PrivateKey,
    /// The answer tag, `SUITE` and the client's encapsulation: the `info` of the answers' context.
    answer_info: Vec<u8>,
    from_enclave: Option<Receiver>,
}

/// The enclave's end of one exchange: what opens the client's later messages, and what seals the answers.
pub struct EnclaveEnd {
    opener: EnclaveOpener,
    sealer: EnclaveSealer,
}

/// The half of the enclave's end that opens the client's messages after the first.
pub struct EnclaveOpener {
    from_client: Receiver,
}

/// The half of the enclave's end that seals its answers: the context, and the encapsulation the first answer still
/// has to carry.
pub struct EnclaveSealer {
    to_client: Sender,
    pending_encapsulation: Option<Vec<u8>>,
}

/// Why a key or a message was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WrapError {
    #[error("the encryption key is not a 1216-byte X-Wing public key, in standard base64 where it is text")]
    MalformedKey,
    #[error("the wrapped message's answer key is not a 1216-byte X-Wing public key")]
    MalformedAnswerKey,
    #[error("the wrapped message names another HPKE suite than X-Wing, HKDF-SHA256 and ChaCha20-Poly1305")]
    OtherSuite,
    #[error("the wrapped message is too short to hold its encapsulation and tag")]
    Truncated,
    #[error("the wrapped message does not open: it was not wrapped to this key, or it was altered")]
    DoesNotOpen,
    #[error("the opened message is not its length, the message and zero padding")]
    Framing,
    #[error("the message is too long to frame")]
    TooLong,
    #[error("this exchange has sealed as many messages as its HPKE context allows")]
    Exhausted,
}

impl Exchange {
    /// Returns the tag the client's messages' context `info` starts with.
    fn request_tag(self) -> &'static [u8] {
        match self {
            Self::Request => b"engine.wrap.request.v1",
            Self::Stream => b"engine.wrap.stream.v1",
        }
    }

    /// Returns the tag the answers' context `info` starts with.
    fn answer_tag(self) -> &'static [u8] {
        match self {
            Self::Request => b"engine.wrap.answer.v1",
            Self::Stream => b"engine.wrap.frames.v1",
        }
    }

    /// Returns the `info` of the client's messages' context, which is the request tag followed by `SUITE`.
    fn request_info(self) -> Vec<u8> {
        [self.request_tag(), &SUITE[..]].concat()
    }

    /// Returns the `info` of the answers' context, which is the answer tag, `SUITE` and the client's encapsulation.
    fn answer_info(self, client_encapsulation: &[u8]) -> Vec<u8> {
        [self.answer_tag(), &SUITE[..], client_encapsulation].concat()
    }
}

impl PartialEq for EncryptionKey {
    /// Compares two keys by their encodings.
    fn eq(&self, other: &Self) -> bool {
        self.encoded == other.encoded
    }
}

impl Eq for EncryptionKey {}

impl fmt::Debug for EncryptionKey {
    /// Returns the key's id, which identifies it without its 1,216 bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EncryptionKey(0x{})", hex::encode(self.id))
    }
}

impl fmt::Debug for DecryptionKey {
    /// Returns the public key's id, and nothing of the secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DecryptionKey(0x{})", hex::encode(self.public.id))
    }
}

impl EncryptionKey {
    /// Returns the key whose encoding is `bytes`.
    /// Error cases:
    /// - `bytes` is not 1,216 bytes, or its ML-KEM-768 half is not a valid encapsulation key
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WrapError> {
        let key = <XWing as Kem>::PublicKey::from_bytes(bytes).map_err(|_| WrapError::MalformedKey)?;
        Ok(Self { key, encoded: bytes.to_vec(), id: Keccak256::digest(bytes).into() })
    }

    /// Returns the key `text` holds, in standard base64 with padding, as `/v1/attestation` serves it.
    /// Error cases:
    /// - `text` is not canonical standard base64, or not of a key that `from_bytes` accepts
    pub fn from_base64(text: &str) -> Result<Self, WrapError> {
        Self::from_bytes(&BASE64.decode(text.trim()).map_err(|_| WrapError::MalformedKey)?)
    }

    /// Returns the key's 1,216-byte encoding.
    pub fn as_bytes(&self) -> &[u8] {
        &self.encoded
    }

    /// Returns the key's encoding in standard base64 with padding.
    pub fn to_base64(&self) -> String {
        BASE64.encode(&self.encoded)
    }

    /// Returns the key id, which is the keccak-256 of the encoding.
    pub fn key_id(&self) -> [u8; 32] {
        self.id
    }
}

impl DecryptionKey {
    /// Returns the key X-Wing expands from the 32-byte `seed`, its decapsulation key, as the enclave seals it.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        // X-Wing's decapsulation key is any 32 bytes: `from_bytes` checks only the length, which the array fixes.
        let key = <XWing as Kem>::PrivateKey::from_bytes(seed).expect("every 32 bytes are an X-Wing seed");
        let public = <XWing as Kem>::sk_to_pk(&key);
        let encoded = public.to_bytes().to_vec();
        let id = Keccak256::digest(&encoded).into();
        Self { key, public: EncryptionKey { key: public, encoded, id } }
    }

    /// Returns the public half, which the attestation identifies.
    pub fn encryption_key(&self) -> &EncryptionKey {
        &self.public
    }
}

impl ClientEnd {
    /// Wraps the client's next message after the first, in the exchange's own context.
    /// Error cases:
    /// - the message is too long to frame, or the context is exhausted
    pub fn wrap_next(&mut self, message: &[u8]) -> Result<Vec<u8>, WrapError> {
        seal(&mut self.to_enclave, &frame(message)?)
    }

    /// Opens the enclave's next answer: the first carries the encapsulation to this exchange's answer key, and
    /// each after it must arrive in order.
    /// Error cases:
    /// - the first answer is too short to hold its encapsulation and tag
    /// - the answer does not open: it is a repeat, it was altered, or one before it was dropped
    /// - its framing is not valid
    pub fn unwrap(&mut self, answer: &[u8]) -> Result<Vec<u8>, WrapError> {
        if let Some(context) = &mut self.from_enclave {
            return open(context, answer);
        }
        let (encapsulation, sealed) = split_encapsulation(answer)?;
        let encapsulated =
            <XWing as Kem>::EncappedKey::from_bytes(encapsulation).map_err(|_| WrapError::DoesNotOpen)?;
        let mut context = hpke::setup_receiver::<ChaCha20Poly1305, HkdfSha256, XWing>(
            &OpModeR::Base,
            &self.answer_key,
            &encapsulated,
            &self.answer_info,
        )
        .map_err(|_| WrapError::DoesNotOpen)?;
        // The context is kept only once the first answer opens in it, so an answer that does not open leaves
        // this end waiting for the first answer still.
        let message = open(&mut context, sealed)?;
        self.from_enclave = Some(context);
        Ok(message)
    }
}

impl EnclaveEnd {
    /// Wraps the enclave's next answer (see `EnclaveSealer::wrap`).
    /// Error cases:
    /// - see `EnclaveSealer::wrap`
    pub fn wrap(&mut self, answer: &[u8]) -> Result<Vec<u8>, WrapError> {
        self.sealer.wrap(answer)
    }

    /// Opens the client's next message after the first (see `EnclaveOpener::unwrap_next`).
    /// Error cases:
    /// - see `EnclaveOpener::unwrap_next`
    pub fn unwrap_next(&mut self, message: &[u8]) -> Result<Vec<u8>, WrapError> {
        self.opener.unwrap_next(message)
    }

    /// Returns the two halves, for a connection whose reading and sending run apart.
    pub fn split(self) -> (EnclaveOpener, EnclaveSealer) {
        (self.opener, self.sealer)
    }
}

impl EnclaveOpener {
    /// Opens the client's next message after the first, which must arrive in order.
    /// Error cases:
    /// - the message does not open: it is a repeat, it was altered, or one before it was dropped
    /// - its framing is not valid
    pub fn unwrap_next(&mut self, message: &[u8]) -> Result<Vec<u8>, WrapError> {
        open(&mut self.from_client, message)
    }
}

impl EnclaveSealer {
    /// Wraps the enclave's next answer to the exchange's answer key: the first carries the encapsulation.
    /// Error cases:
    /// - the answer is too long to frame, or the context is exhausted
    pub fn wrap(&mut self, answer: &[u8]) -> Result<Vec<u8>, WrapError> {
        let sealed = seal(&mut self.to_client, &frame(answer)?)?;
        Ok(match self.pending_encapsulation.take() {
            Some(encapsulation) => [encapsulation, sealed].concat(),
            None => sealed,
        })
    }
}

/// Wraps a client's first message of an `exchange` to `key`, with a fresh answer key from `rng`, and returns it
/// with the client's end of the exchange, which opens the answers.
/// Error cases:
/// - the message is too long to frame
pub fn wrap(
    key: &EncryptionKey,
    exchange: Exchange,
    message: &[u8],
    rng: &mut impl CryptoRng,
) -> Result<(Vec<u8>, ClientEnd), WrapError> {
    let (answer_key, answer_public) = <XWing as Kem>::gen_keypair_with_rng(rng);
    let (encapsulation, mut to_enclave) = hpke::setup_sender_with_rng::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeS::Base,
        &key.key,
        &exchange.request_info(),
        rng,
    )
    .map_err(|_| WrapError::MalformedKey)?;
    let encapsulation = encapsulation.to_bytes().to_vec();
    let plaintext = [&answer_public.to_bytes()[..], &frame(message)?].concat();
    let sealed = seal(&mut to_enclave, &plaintext)?;
    let wrapped = [&SUITE[..], &encapsulation, &sealed].concat();
    let answer_info = exchange.answer_info(&encapsulation);
    Ok((wrapped, ClientEnd { to_enclave, answer_key, answer_info, from_enclave: None }))
}

/// Opens a client's first message of an `exchange` with the enclave's `key`, and returns the message with the
/// enclave's end of the exchange, whose answers go to the answer key the message carries, encapsulated with
/// randomness from `rng`.
/// Error cases:
/// - the message specifies another suite, or is too short to hold its encapsulation, answer key and tag
/// - it does not open under `key` for this exchange, or its framing is not valid
/// - its answer key is not an X-Wing public key
pub fn unwrap(
    key: &DecryptionKey,
    exchange: Exchange,
    wrapped: &[u8],
    rng: &mut impl CryptoRng,
) -> Result<(Vec<u8>, EnclaveEnd), WrapError> {
    let rest = wrapped.strip_prefix(&SUITE[..]).ok_or(WrapError::OtherSuite)?;
    let (encapsulation, sealed) = split_encapsulation(rest)?;
    let encapsulated = <XWing as Kem>::EncappedKey::from_bytes(encapsulation).map_err(|_| WrapError::DoesNotOpen)?;
    let mut from_client = hpke::setup_receiver::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeR::Base,
        &key.key,
        &encapsulated,
        &exchange.request_info(),
    )
    .map_err(|_| WrapError::DoesNotOpen)?;
    let opened = from_client.open(sealed, &[]).map_err(|_| WrapError::DoesNotOpen)?;
    if opened.len() < ENCRYPTION_KEY_BYTES {
        return Err(WrapError::Framing);
    }
    let (answer_key, framed) = opened.split_at(ENCRYPTION_KEY_BYTES);
    let answer_key = <XWing as Kem>::PublicKey::from_bytes(answer_key).map_err(|_| WrapError::MalformedAnswerKey)?;
    let message = unframe(framed)?;
    let (answer_encapsulation, to_client) = hpke::setup_sender_with_rng::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeS::Base,
        &answer_key,
        &exchange.answer_info(encapsulation),
        rng,
    )
    .map_err(|_| WrapError::MalformedAnswerKey)?;
    let pending_encapsulation = Some(answer_encapsulation.to_bytes().to_vec());
    let sealer = EnclaveSealer { to_client, pending_encapsulation };
    Ok((message, EnclaveEnd { opener: EnclaveOpener { from_client }, sealer }))
}

/// Returns a deterministic ChaCha20 generator seeded with `seed`, as RustCrypto's `chacha20` runs it. Only the
/// known-answer vectors and the browser verifier's seeded test wraps use it, so that each run makes the same bytes.
pub fn seeded_rng(seed: [u8; 32]) -> chacha20::ChaCha20Rng {
    SeedableRng::from_seed(seed)
}

/// Returns `message` framed. A framed message is its length as a big-endian u32, then the message, then zero bytes up
/// to the next multiple of `PADDING`.
/// Error cases:
/// - the message is longer than a u32 counts, or its framing would be
fn frame(message: &[u8]) -> Result<Vec<u8>, WrapError> {
    let length = u32::try_from(message.len()).map_err(|_| WrapError::TooLong)?;
    let framed_length = (LENGTH_BYTES + message.len()).checked_next_multiple_of(PADDING).ok_or(WrapError::TooLong)?;
    let mut framed = Vec::with_capacity(framed_length);
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(message);
    framed.resize(framed_length, 0);
    Ok(framed)
}

/// Returns the message `framed` holds.
/// Error cases:
/// - it is shorter than its length prefix or the length it states, its length is not a multiple of `PADDING`,
///   or a padding byte is not zero
fn unframe(framed: &[u8]) -> Result<Vec<u8>, WrapError> {
    let (length, rest) = framed.split_first_chunk::<LENGTH_BYTES>().ok_or(WrapError::Framing)?;
    let length = usize::try_from(u32::from_be_bytes(*length)).map_err(|_| WrapError::Framing)?;
    if !framed.len().is_multiple_of(PADDING) || rest.len() < length {
        return Err(WrapError::Framing);
    }
    let (message, padding) = rest.split_at(length);
    if padding.iter().any(|&byte| byte != 0) {
        return Err(WrapError::Framing);
    }
    Ok(message.to_vec())
}

/// Returns `plaintext` sealed in `context` with no associated data.
/// Error cases:
/// - the context's sequence is exhausted
fn seal(context: &mut Sender, plaintext: &[u8]) -> Result<Vec<u8>, WrapError> {
    context.seal(plaintext, &[]).map_err(|_| WrapError::Exhausted)
}

/// Returns the framed message `sealed` holds, opened in `context`.
/// Error cases:
/// - it does not open at the context's next nonce, or its framing is not valid
fn open(context: &mut Receiver, sealed: &[u8]) -> Result<Vec<u8>, WrapError> {
    unframe(&context.open(sealed, &[]).map_err(|_| WrapError::DoesNotOpen)?)
}

/// Returns `message` split into its leading encapsulation and the sealed rest, which holds at least a tag.
/// Error cases:
/// - it is shorter than an encapsulation and a tag
fn split_encapsulation(message: &[u8]) -> Result<(&[u8], &[u8]), WrapError> {
    if message.len() < ENCAPSULATION_BYTES + TAG_BYTES {
        return Err(WrapError::Truncated);
    }
    Ok(message.split_at(ENCAPSULATION_BYTES))
}

#[cfg(test)]
mod tests;
