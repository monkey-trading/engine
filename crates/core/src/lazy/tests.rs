use std::collections::BTreeMap;

use super::*;

#[test]
fn an_encoded_value_reads_and_encodes_as_the_value_and_decodes_once_read() {
    let value: BTreeMap<String, u64> = [("a".to_owned(), 1), ("b".to_owned(), 2)].into();
    let json = serde_json::to_vec(&value).expect("encodes");
    let lazy: Lazy<BTreeMap<String, u64>> = Lazy::encoded(json.clone().into(), 0..json.len());
    assert!(!lazy.is_decoded() && lazy.get().is_none());
    assert_eq!(lazy.json(), Some(json.as_slice()));
    let copy = lazy.duplicate();
    assert_eq!(*lazy, value);
    assert!(lazy.is_decoded());
    assert_eq!(lazy.json(), Some(json.as_slice()), "reading keeps the JSON given");
    assert!(!copy.is_decoded(), "a copy of an encoded value stays encoded");
    assert_eq!(serde_json::to_vec(&copy).expect("encodes"), json, "it encodes as the value");
    assert_eq!(serde_json::from_slice::<Lazy<BTreeMap<String, u64>>>(&json).expect("decodes").get(), Some(&value));
}

#[test]
fn a_changed_value_drops_the_json_it_was_given_and_encodes_as_changed() {
    let value: BTreeMap<String, u64> = [("a".to_owned(), 1)].into();
    let json = serde_json::to_vec(&value).expect("encodes");
    let mut lazy: Lazy<BTreeMap<String, u64>> = Lazy::encoded(json.clone().into(), 0..json.len());
    lazy.insert("b".to_owned(), 2);
    assert_eq!(lazy.json(), None);
    assert_eq!(serde_json::to_string(&lazy).expect("encodes"), r#"{"a":1,"b":2}"#);
    assert_eq!(Lazy::new(value.clone()).json(), None, "a decoded value has no JSON given");
}
