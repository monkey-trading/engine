//! The standby's copy is handed to the availability responder at its open and at each reopen after a cut, and taken
//! back while the copy is closed and once the takeover closes it.

use super::*;
use crate::availability::{LogSource, Role};

#[test]
fn the_responder_holds_the_open_copy_and_none_while_it_is_closed() {
    let dir = scratch_dir("standby-answered-copy");
    let (feed, fed) = tokio::sync::watch::channel::<Option<LogSource>>(None);
    let open = || open_copy(&dir, 100, Chain::new(DOMAIN, enclave()));
    // Whether the feed holds the copy that `writer` holds open.
    let holds = |writer: &LogWriter| {
        fed.borrow().as_ref().is_some_and(|log| {
            log.role == Role::Copy && log.dir == dir && log.manifest.same_channel(&writer.subscribe_manifest())
        })
    };

    let (writer, _) = open().unwrap();
    let mut copy = AnsweredCopy::new(&dir, writer, &feed);
    assert!(holds(copy.writer()), "the open copy is handed");
    let (mut copy, ()) = copy
        .reopen(|| {
            assert!(fed.borrow().is_none(), "no copy is handed while the cut has it closed");
            open().map(|(writer, _)| (writer, ()))
        })
        .unwrap();
    assert!(holds(copy.writer()), "the reopened copy is handed");

    let failed = copy.reopen(|| anyhow::Result::<(LogWriter, ())>::Err(anyhow::anyhow!("the cut failed")));
    assert!(failed.is_err() && fed.borrow().is_none(), "a reopen that fails leaves no copy handed");

    let (writer, _) = open().unwrap();
    let copy = AnsweredCopy::new(&dir, writer, &feed);
    // The takeover closes the copy.
    drop(copy);
    assert!(fed.borrow().is_none(), "the closed copy is taken back");
}
