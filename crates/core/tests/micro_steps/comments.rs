//! The source scan of `no_engine_code_rewrites_events_outside_a_declared_buffer` reads code, not comments.

use std::path::Path;

use super::event_rewrites;

/// `source` with each comment replaced by spaces, its line breaks kept so line numbers stay. Strings, raw strings and
/// character literals are skipped over, so a `//` inside one is no comment, and block comments nest as Rust's do.
pub fn without_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut [u8], from: usize, to: usize| {
        out[from..to].iter_mut().filter(|byte| **byte != b'\n').for_each(|byte| *byte = b' ');
    };
    let mut at = 0;
    while at < bytes.len() {
        let next = bytes.get(at + 1).copied();
        match (bytes[at], next) {
            (b'/', Some(b'/')) => {
                let end = bytes[at..].iter().position(|byte| *byte == b'\n').map_or(bytes.len(), |end| at + end);
                blank(&mut out, at, end);
                at = end;
            }
            (b'/', Some(b'*')) => {
                let (start, mut depth) = (at, 0);
                while at < bytes.len() {
                    match (bytes[at], bytes.get(at + 1).copied()) {
                        (b'/', Some(b'*')) => (depth, at) = (depth + 1, at + 2),
                        (b'*', Some(b'/')) => {
                            (depth, at) = (depth - 1, at + 2);
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => at += 1,
                    }
                }
                blank(&mut out, start, at.min(bytes.len()));
            }
            (b'r', Some(b'"' | b'#'))
                if at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') =>
            {
                let hashes = bytes[at + 1..].iter().take_while(|byte| **byte == b'#').count();
                if bytes.get(at + 1 + hashes) == Some(&b'"') {
                    let close = format!("\"{}", "#".repeat(hashes));
                    let from = at + 2 + hashes;
                    at = source[from..].find(&close).map_or(bytes.len(), |end| from + end + close.len());
                } else {
                    at += 1;
                }
            }
            (b'"', _) => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
            }
            (b'\'', Some(b'\\')) => at += 4,
            (b'\'', _) if bytes.get(at + 2) == Some(&b'\'') => at += 3,
            _ => at += 1,
        }
    }
    String::from_utf8(out).expect("only ASCII bytes were replaced")
}

#[test]
fn a_comment_holding_the_scanned_text_leaves_the_scan_unchanged() {
    let path = Path::new("src/engine/example.rs");
    let code = "fn f(events: &mut Events) {\n    events.push(1);\n}\n";
    let commented = "/// A step never receives a raw `&mut Vec<Event>`, or calls `events.pop()`.\n\
                     fn f(events: &mut Events) {\n    // Never `events.clear()` here.\n    events.push(1); /* events.truncate(0) */\n}\n\
                     /* A block /* that nests */ with `&mut Vec<Event>` and\n   events.retain(|e| e.keep()) */\n";
    assert_eq!(event_rewrites(path, code), Vec::<String>::new());
    assert_eq!(event_rewrites(path, commented), Vec::<String>::new());
}

#[test]
fn code_that_rewrites_events_is_still_found() {
    let path = Path::new("src/engine/example.rs");
    let text = "// A comment first.\nfn f(events: &mut Vec<Event>) {\n    events.pop(); // and a comment after\n}\n";
    let found = event_rewrites(path, text);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].contains(":2:") && found[1].contains(":3:"), "{found:?}");
}

#[test]
fn a_comment_marker_inside_a_string_or_character_hides_nothing() {
    let path = Path::new("src/engine/example.rs");
    let text = "const URL: &str = \"http://example\"; const Q: char = '\"'; fn f(events: &mut Vec<Event>) {}\n";
    assert_eq!(event_rewrites(path, text).len(), 1);
    let raw = "const R: &str = r#\"// not a comment \"#; fn f(events: &mut Vec<Event>) {}\n";
    assert_eq!(event_rewrites(path, raw).len(), 1);
}
