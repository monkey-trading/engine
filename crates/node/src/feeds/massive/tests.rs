use super::*;

// The event shapes from Massive's WebSocket documentation for each feed.
const FOREX: &str = r#"[{"ev":"C","p":"EUR/USD","x":44,"a":1.16272,"b":1.1627,"t":1792489875714}]"#;
const FUTURES: &str = r#"[{"ev":"Q","sym":"ESZ6","bp":6512.25,"bs":100,"bt":1792489875700,"ap":6512.5,"as":160,"at":1792489875710,"t":1792489875714}]"#;
const STOCKS: &str = r#"[{"ev":"Q","sym":"AAPL","bx":4,"bp":231.12,"bs":100,"ax":7,"ap":231.14,"as":160,"c":0,"i":[604],"t":1792489875714,"pt":1792489875713,"q":50385480,"z":3}]"#;
const CONNECTED: &str = r#"[{"ev":"status","status":"connected","message":"Connected Successfully"}]"#;
const AUTHENTICATED: &str = r#"[{"ev":"status","status":"auth_success","message":"authenticated"}]"#;
const SUBSCRIBED: &str = r#"[{"ev":"status","status":"success","message":"subscribed to: C.EUR-USD"}]"#;

#[test]
fn a_connection_authenticates_then_subscribes_on_its_feed_channel() {
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["EUR-USD", "GBP-USD"]);
    let auth: serde_json::Value = serde_json::from_str(&forex.opening()[0]).unwrap();
    assert_eq!(auth, json!({ "action": "auth", "params": "ms-key" }));
    assert_eq!(forex.read(CONNECTED), Ok(Frame::Books(vec![])));
    let subscription = json!({ "action": "subscribe", "params": "C.EUR-USD,C.GBP-USD" }).to_string();
    assert_eq!(forex.read(AUTHENTICATED), Ok(Frame::Reply(vec![subscription])));
    assert_eq!(forex.read(SUBSCRIBED), Ok(Frame::Subscribed));

    // The channel follows the URL's path, whatever follows it.
    let mut forex = Session::new("wss://socket.massive.com/forex?cluster=1", "ms-key", &["EUR-USD"]);
    let subscription = json!({ "action": "subscribe", "params": "C.EUR-USD" }).to_string();
    assert_eq!(forex.read(AUTHENTICATED), Ok(Frame::Reply(vec![subscription])));

    let mut futures = Session::new("wss://socket.massive.com/futures", "ms-key", &["ESZ6", "ESH7"]);
    let subscription = json!({ "action": "subscribe", "params": "Q.ESZ6,Q.ESH7" }).to_string();
    assert_eq!(futures.read(AUTHENTICATED), Ok(Frame::Reply(vec![subscription])));
}

#[test]
fn quotes_give_books_at_massive_time_with_fx_pairs_named_as_subscribed() {
    let book = |symbol: &str, bid: &str, ask: &str| Book {
        symbol: symbol.into(),
        bid: bid.parse().unwrap(),
        ask: ask.parse().unwrap(),
        ts: 1_792_489_875_714,
    };
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["EUR-USD"]);
    assert_eq!(forex.read(FOREX), Ok(Frame::Books(vec![book("EUR-USD", "1.1627", "1.16272")])));
    let mut futures = Session::new("wss://socket.massive.com/futures", "ms-key", &["ESZ6"]);
    assert_eq!(futures.read(FUTURES), Ok(Frame::Books(vec![book("ESZ6", "6512.25", "6512.5")])));
    let mut stocks = Session::new("wss://socket.massive.com/stocks", "ms-key", &["AAPL"]);
    assert_eq!(stocks.read(STOCKS), Ok(Frame::Books(vec![book("AAPL", "231.12", "231.14")])));
}

// Massive's futures stream sends prices as strings, as it did for `NQH7` on 2026-12-17.
const FUTURES_STRINGS: &str = r#"[{"ev":"Q","sym":"NQH7","bp":"27576.75","bs":3,"bt":1792489875700,"ap":"27577","as":"4","at":1792489875710,"t":1792489875714}]"#;

#[test]
fn prices_and_sizes_read_from_json_numbers_or_strings_alike() {
    let book = |symbol: &str, bid: &str, ask: &str| {
        Frame::Books(vec![Book {
            symbol: symbol.into(),
            bid: bid.parse().unwrap(),
            ask: ask.parse().unwrap(),
            ts: 1_792_489_875_714,
        }])
    };
    let mut futures = Session::new("wss://socket.massive.com/futures", "ms-key", &["NQH7"]);
    assert_eq!(futures.read(FUTURES_STRINGS), Ok(book("NQH7", "27576.75", "27577")));
    let mut stocks = Session::new("wss://socket.massive.com/stocks", "ms-key", &["AAPL"]);
    let stock_strings = STOCKS.replace(r#""bp":231.12"#, r#""bp":"231.12""#).replace(r#""bs":100"#, r#""bs":"100""#);
    assert_eq!(stocks.read(&stock_strings), Ok(book("AAPL", "231.12", "231.14")));
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["EUR-USD"]);
    let fx_strings = FOREX.replace("1.1627,", r#""1.1627","#).replace("1.16272", r#""1.16272""#);
    assert_eq!(forex.read(&fx_strings), Ok(book("EUR-USD", "1.1627", "1.16272")));
}

#[test]
fn string_numbers_that_are_not_plain_decimals_are_refused() {
    let bad = [
        r#""2.5e1""#,
        r#"" 6512.25""#,
        r#""6512.25 ""#,
        r#""65\u00312.25""#,
        r#""6512\n""#,
        r#""""#,
        r#""abc""#,
        r#"".5""#,
        r#""5.""#,
        r#""-.5""#,
        r#""007""#,
        r#""-""#,
        r#"".""#,
        r#""+6512.25""#,
        r#""6512,25""#,
        r#"["6512.25"]"#,
    ];
    for text in bad {
        for field in [r#""bp":6512.25"#, r#""bs":100"#, r#""ap":6512.5"#, r#""as":160"#] {
            let case = FUTURES.replace(field, &format!("{}:{text}", field.split(':').next().unwrap()));
            let mut session = Session::new("wss://socket.massive.com/futures", "ms-key", &["ESZ6"]);
            assert!(matches!(session.read(&case), Err(Refusal::Message(_))), "accepted {case}");
        }
    }
    // A string size is held to the same range as a number's.
    let zero = FUTURES_STRINGS.replace(r#""as":"4""#, r#""as":"0""#);
    let mut session = Session::new("wss://socket.massive.com/futures", "ms-key", &["NQH7"]);
    assert!(matches!(session.read(&zero), Err(Refusal::Message(_))));
}

#[test]
fn a_quote_missing_a_side_gives_no_book() {
    let mut stocks = Session::new("wss://socket.massive.com/stocks", "ms-key", &["AAPL"]);
    let one_sided = STOCKS.replace(r#""ap":231.14,"#, "");
    assert_eq!(stocks.read(&one_sided), Ok(Frame::Books(vec![])));
}

#[test]
fn a_failed_authentication_ends_the_connection() {
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["EUR-USD"]);
    let failed = r#"[{"ev":"status","status":"auth_failed","message":"authentication failed"}]"#;
    assert!(matches!(forex.read(failed), Err(Refusal::Connection(reason)) if reason.contains("authentication failed")));
}

#[test]
fn malformed_messages_are_refused() {
    let cases = [
        FOREX.replace("1.16272", "1.16272e0"),
        FOREX.replace(r#","t":1792489875714"#, ""),
        FOREX.replace(r#""p":"EUR/USD","#, ""),
        FUTURES.replace(r#""bs":100"#, r#""bs":0"#),
        FUTURES.replace(r#""ev":"Q""#, r#""ev":"T""#),
        r#"[{"ev":"status","status":"max_connections","message":"Maximum number of connections exceeded."}]"#
            .to_owned(),
        r#"{"ev":"C"}"#.to_owned(),
    ];
    for case in cases {
        let mut session = Session::new("wss://socket.massive.com/futures", "ms-key", &["ESZ6"]);
        assert!(matches!(session.read(&case), Err(Refusal::Message(_))), "accepted {case}");
    }
}

#[test]
fn a_symbol_stands_only_while_its_latest_quote_has_both_sides() {
    let one_sided = FOREX.replace(r#""a":1.16272,"#, "");
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["EUR-USD"]);
    assert!(forex.tops("EUR-USD"), "nothing read yet");
    assert_eq!(forex.read(&one_sided), Ok(Frame::Books(vec![])));
    assert!(!forex.tops("EUR-USD"), "no ask");
    forex.read(FOREX).unwrap();
    assert!(forex.tops("EUR-USD"), "both sides again");

    // In one array the last quote for a symbol decides.
    let both = format!("[{},{}]", &FOREX[1..FOREX.len() - 1], &one_sided[1..one_sided.len() - 1]);
    forex.read(&both).unwrap();
    assert!(!forex.tops("EUR-USD"), "two-sided, then one-sided");
    let both = format!("[{},{}]", &one_sided[1..one_sided.len() - 1], &FOREX[1..FOREX.len() - 1]);
    forex.read(&both).unwrap();
    assert!(forex.tops("EUR-USD"), "one-sided, then two-sided");
}

#[test]
fn a_one_sided_quote_for_a_symbol_not_subscribed_is_not_kept() {
    let mut forex = Session::new("wss://socket.massive.com/forex", "ms-key", &["GBP-USD"]);
    forex.read(&FOREX.replace(r#""a":1.16272,"#, "")).unwrap();
    assert!(forex.withdrawn.is_empty());
}
