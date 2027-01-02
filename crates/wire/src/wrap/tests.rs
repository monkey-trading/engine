//! The wrap's rules: a message and its answers open only at their own ends, in order, under the key and
//! exchange they were wrapped for; every byte is covered; a wrapped message's length shows its plaintext's only
//! to `PADDING` bytes; and keys round-trip through their encodings.

use super::*;

#[test]
fn a_request_and_its_answer_open_at_the_other_end() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (wrapped, mut client) = wrap(key.encryption_key(), Exchange::Request, b"GET /v1/markets", &mut rng(1)).unwrap();
    let (opened, mut enclave) = unwrap(&key, Exchange::Request, &wrapped, &mut rng(2)).unwrap();
    assert_eq!(opened, b"GET /v1/markets");
    let answer = enclave.wrap(b"{\"markets\":[]}").unwrap();
    assert_eq!(client.unwrap(&answer).unwrap(), b"{\"markets\":[]}");
}

#[test]
fn a_streams_messages_open_in_order_both_ways() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (first, mut client) = wrap(key.encryption_key(), Exchange::Stream, b"op 1", &mut rng(1)).unwrap();
    let (opened, mut enclave) = unwrap(&key, Exchange::Stream, &first, &mut rng(2)).unwrap();
    assert_eq!(opened, b"op 1");
    let frames: Vec<_> = (0..3).map(|n| enclave.wrap(format!("frame {n}").as_bytes()).unwrap()).collect();
    // Only the first answer carries the encapsulation.
    assert!(frames[0].len() > ENCAPSULATION_BYTES && frames[1].len() < ENCAPSULATION_BYTES);
    for (n, frame) in frames.iter().enumerate() {
        assert_eq!(client.unwrap(frame).unwrap(), format!("frame {n}").as_bytes());
    }
    let second = client.wrap_next(b"op 2").unwrap();
    assert_eq!(enclave.unwrap_next(&second).unwrap(), b"op 2");
}

#[test]
fn a_dropped_message_fails_every_later_one_and_a_repeat_fails_alone() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (first, mut client) = wrap(key.encryption_key(), Exchange::Stream, b"op", &mut rng(1)).unwrap();
    let (_, mut enclave) = unwrap(&key, Exchange::Stream, &first, &mut rng(2)).unwrap();
    let frames: Vec<_> = (0..5).map(|n| enclave.wrap(&[n; 10]).unwrap()).collect();
    assert_eq!(client.unwrap(&frames[0]).unwrap(), [0; 10]);
    // A repeat of frame 0 does not open, and frame 1 still opens after it.
    assert_eq!(client.unwrap(&frames[0]), Err(WrapError::DoesNotOpen));
    assert_eq!(client.unwrap(&frames[1]).unwrap(), [1; 10]);
    // Frame 2 is dropped: neither frame 3 nor frame 4 opens where frame 2 was due.
    assert_eq!(client.unwrap(&frames[3]), Err(WrapError::DoesNotOpen));
    assert_eq!(client.unwrap(&frames[4]), Err(WrapError::DoesNotOpen));
    // The client's own messages are held to the same order.
    let (a, b) = (client.wrap_next(b"a").unwrap(), client.wrap_next(b"b").unwrap());
    assert_eq!(enclave.unwrap_next(&b), Err(WrapError::DoesNotOpen));
    assert_eq!(enclave.unwrap_next(&a).unwrap(), b"a");
}

#[test]
fn a_message_opens_only_under_its_key_and_its_exchange() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let other = DecryptionKey::from_seed(&[8; 32]);
    let (wrapped, _) = wrap(key.encryption_key(), Exchange::Request, b"secret", &mut rng(1)).unwrap();
    assert_eq!(unwrap(&other, Exchange::Request, &wrapped, &mut rng(2)).err(), Some(WrapError::DoesNotOpen));
    assert_eq!(unwrap(&key, Exchange::Stream, &wrapped, &mut rng(2)).err(), Some(WrapError::DoesNotOpen));
    assert!(unwrap(&key, Exchange::Request, &wrapped, &mut rng(2)).is_ok());
}

#[test]
fn an_answer_opens_only_as_the_answer_to_its_own_request() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (one, mut first_client) = wrap(key.encryption_key(), Exchange::Request, b"one", &mut rng(1)).unwrap();
    let (two, mut second_client) = wrap(key.encryption_key(), Exchange::Request, b"two", &mut rng(3)).unwrap();
    let (_, mut first_enclave) = unwrap(&key, Exchange::Request, &one, &mut rng(2)).unwrap();
    let (_, mut second_enclave) = unwrap(&key, Exchange::Request, &two, &mut rng(4)).unwrap();
    let (first_answer, second_answer) = (first_enclave.wrap(b"1").unwrap(), second_enclave.wrap(b"2").unwrap());
    // Swapped answers fail, and each end still opens its own answer afterwards.
    assert_eq!(first_client.unwrap(&second_answer), Err(WrapError::DoesNotOpen));
    assert_eq!(second_client.unwrap(&first_answer), Err(WrapError::DoesNotOpen));
    assert_eq!(first_client.unwrap(&first_answer).unwrap(), b"1");
    assert_eq!(second_client.unwrap(&second_answer).unwrap(), b"2");
}

#[test]
fn every_byte_of_a_wrapped_message_or_answer_is_covered() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (wrapped, _) = wrap(key.encryption_key(), Exchange::Request, b"order", &mut rng(1)).unwrap();
    // The suite, a byte of the encapsulation, of the sealed answer key, of the message and of the tag.
    for at in [0, 6, 6 + ENCAPSULATION_BYTES, wrapped.len() - 20, wrapped.len() - 1] {
        let mut altered = wrapped.clone();
        altered[at] ^= 1;
        assert!(unwrap(&key, Exchange::Request, &altered, &mut rng(2)).is_err(), "byte {at} of the request");
    }
    // A byte of the answer's encapsulation, of its sealed message and of its tag, each on a fresh exchange.
    for at in [0, ENCAPSULATION_BYTES, ENCAPSULATION_BYTES + TAG_BYTES + PADDING - 1] {
        let (wrapped, mut client) = wrap(key.encryption_key(), Exchange::Request, b"order", &mut rng(1)).unwrap();
        let (_, mut enclave) = unwrap(&key, Exchange::Request, &wrapped, &mut rng(2)).unwrap();
        let mut answer = enclave.wrap(b"filled").unwrap();
        answer[at] ^= 1;
        assert_eq!(client.unwrap(&answer), Err(WrapError::DoesNotOpen), "byte {at} of the answer");
    }
}

#[test]
fn a_message_naming_another_suite_or_too_short_is_refused() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (wrapped, mut client) = wrap(key.encryption_key(), Exchange::Request, b"x", &mut rng(1)).unwrap();
    let other_suite = [&[0x00, 0x20, 0x00, 0x01, 0x00, 0x03][..], &wrapped[6..]].concat();
    assert_eq!(unwrap(&key, Exchange::Request, &other_suite, &mut rng(2)).err(), Some(WrapError::OtherSuite));
    let short = &wrapped[..6 + ENCAPSULATION_BYTES + TAG_BYTES - 1];
    assert_eq!(unwrap(&key, Exchange::Request, short, &mut rng(2)).err(), Some(WrapError::Truncated));
    assert_eq!(client.unwrap(&[0; ENCAPSULATION_BYTES + TAG_BYTES - 1]), Err(WrapError::Truncated));
}

#[test]
fn a_first_message_whose_answer_key_is_not_an_x_wing_key_is_refused() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let (encapsulation, mut context) = hpke::setup_sender_with_rng::<ChaCha20Poly1305, HkdfSha256, XWing>(
        &OpModeS::Base,
        &key.encryption_key().key,
        &Exchange::Request.request_info(),
        &mut rng(1),
    )
    .unwrap();
    // Every coefficient of the ML-KEM-768 half is 4095, above the modulus, so no encapsulation key has these bytes.
    let plaintext = [&[0xff; ENCRYPTION_KEY_BYTES][..], &frame(b"m").unwrap()].concat();
    let sealed = context.seal(&plaintext, &[]).unwrap();
    let wrapped = [&SUITE[..], &encapsulation.to_bytes(), &sealed].concat();
    assert_eq!(unwrap(&key, Exchange::Request, &wrapped, &mut rng(2)).err(), Some(WrapError::MalformedAnswerKey));
}

#[test]
fn a_wrapped_length_shows_the_plaintexts_only_to_the_padding() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let length = |message: &[u8]| wrap(key.encryption_key(), Exchange::Request, message, &mut rng(1)).unwrap().0.len();
    let fixed = SUITE.len() + ENCAPSULATION_BYTES + ENCRYPTION_KEY_BYTES + TAG_BYTES;
    assert_eq!(length(b""), fixed + PADDING);
    assert_eq!(length(&[1; PADDING - LENGTH_BYTES]), fixed + PADDING);
    assert_eq!(length(&[1; PADDING - LENGTH_BYTES + 1]), fixed + 2 * PADDING);
}

#[test]
fn framing_holds_the_length_the_message_and_zero_padding_alone() {
    let framed = frame(b"abc").unwrap();
    assert_eq!((framed.len(), &framed[..7]), (PADDING, &[0, 0, 0, 3, b'a', b'b', b'c'][..]));
    assert_eq!(unframe(&framed).unwrap(), b"abc");
    let mut nonzero = framed.clone();
    nonzero[PADDING - 1] = 1;
    let mut overlong = framed.clone();
    overlong[3] = 253;
    for (what, bad) in [
        ("a non-zero padding byte", nonzero),
        ("a length past the padding", overlong),
        ("a length not a multiple of the padding", framed[..PADDING - 1].to_vec()),
        ("no length", vec![0, 0, 0]),
    ] {
        assert_eq!(unframe(&bad), Err(WrapError::Framing), "{what}");
    }
}

#[test]
fn an_encryption_key_round_trips_and_its_id_is_the_keccak_of_its_bytes() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let public = key.encryption_key();
    assert_eq!(public.as_bytes().len(), ENCRYPTION_KEY_BYTES);
    assert_eq!(EncryptionKey::from_base64(&public.to_base64()).unwrap(), *public);
    assert_eq!(public.key_id(), <[u8; 32]>::from(Keccak256::digest(public.as_bytes())));
    assert_eq!(DecryptionKey::from_seed(&[7; 32]).encryption_key(), public);
    assert_ne!(DecryptionKey::from_seed(&[8; 32]).encryption_key(), public);
    assert_eq!(EncryptionKey::from_bytes(&public.as_bytes()[1..]), Err(WrapError::MalformedKey));
    assert_eq!(EncryptionKey::from_base64("not base64"), Err(WrapError::MalformedKey));
    // Neither key's `Debug` prints key material: each prints the public key's id.
    let id = hex::encode(public.key_id());
    assert_eq!(format!("{key:?}"), format!("DecryptionKey(0x{id})"));
    assert_eq!(format!("{public:?}"), format!("EncryptionKey(0x{id})"));
}

#[test]
fn a_seeded_generator_wraps_the_same_bytes_each_run() {
    let key = DecryptionKey::from_seed(&[7; 32]);
    let first = wrap(key.encryption_key(), Exchange::Request, b"m", &mut rng(1)).unwrap().0;
    assert_eq!(wrap(key.encryption_key(), Exchange::Request, b"m", &mut rng(1)).unwrap().0, first);
    assert_ne!(wrap(key.encryption_key(), Exchange::Request, b"m", &mut rng(9)).unwrap().0, first);
}

// ── Helpers ──

/// Returns a generator seeded with 32 bytes of `byte`.
fn rng(byte: u8) -> chacha20::ChaCha20Rng {
    seeded_rng([byte; 32])
}
