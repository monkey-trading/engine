//! The copy's reads: the command at a seq, a line still being written, and the asset-class catalog built by scans each
//! from where the last stopped, within a budget of bytes, taking only applied listings and scanning again when the copy
//! no longer holds its place; nothing of a copy the watcher has not checked, and nothing read from one copy taken as
//! another's.

use std::io::Write;

use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::session::Schedule;
use engine_core::types::AssetClass;

use crate::test_support::scratch_dir;
use crate::vote::copy::{Catalog, Held, checked, command_at, held_at};
use crate::vote::tests::{BTC, EUR, TS, entry, listing, mark_checked, prices, write_segment};

#[test]
fn the_command_at_a_seq_is_read_and_a_seq_the_copy_lacks_or_is_writing_is_not_yet() {
    let dir = scratch_dir("vote-copy-command").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[("coinbase", "100", TS, None)])]);
    write_segment(&dir, 3, &[prices(3, BTC, &[("kraken", "101", TS, None)])]);
    let read = command_at(&dir, 2).unwrap().expect("seq 2 is held");
    assert_eq!(read.seq, 2);
    assert!(matches!(read.cmd, Command::Prices { market: BTC, .. }));
    assert_eq!(command_at(&dir, 3).unwrap().map(|command| command.seq), Some(3), "from the later segment");
    assert_eq!(command_at(&dir, 4).unwrap(), None, "past the copy's end");
    // A line the writer has not ended is not read until it is.
    let line = serde_json::to_string(&prices(4, BTC, &[("kraken", "102", TS, None)])).unwrap();
    let mut segment = std::fs::OpenOptions::new().append(true).open(dir.join(crate::log::segment_name(3))).unwrap();
    segment.write_all(&line.as_bytes()[..line.len() / 2]).unwrap();
    assert_eq!(command_at(&dir, 4).unwrap(), None, "half a line is a write under way");
    segment.write_all(&line.as_bytes()[line.len() / 2..]).unwrap();
    segment.write_all(b"\n").unwrap();
    assert_eq!(command_at(&dir, 4).unwrap().map(|command| command.seq), Some(4));
    assert_eq!(command_at(&scratch_dir("vote-copy-none"), 1).unwrap(), None, "no copy yet");
}

#[test]
fn the_catalog_takes_applied_listings_by_seq_and_scans_on_from_where_it_stopped() {
    let dir = scratch_dir("vote-copy-catalog").join("copy");
    let refused = entry(
        4,
        Command::Admin(AdminCommand::UpsertMarket(crate::common::market(
            7,
            "M7",
            AssetClass::Equity,
            Schedule::AlwaysOpen,
            1_000,
        ))),
        vec![Event::AdminRejected { reason: "past the listing cap".into() }],
    );
    write_segment(
        &dir,
        1,
        &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[]), listing(3, EUR, AssetClass::Fx)],
    );
    let mut catalog = Catalog::default();
    assert!(!catalog.scan(&dir, u64::MAX).unwrap(), "nothing is read of a copy the watcher has not checked");
    assert_eq!(catalog.through(), None);
    mark_checked(&dir);
    assert!(catalog.scan(&dir, u64::MAX).unwrap(), "the first scan reads the listings");
    assert_eq!(catalog.through(), Some(3));
    assert_eq!(catalog.class_at(BTC, 2), Some(AssetClass::Crypto));
    assert_eq!(catalog.class_at(EUR, 2), None, "not listed yet at seq 2");
    assert_eq!(catalog.class_at(EUR, 3), Some(AssetClass::Fx));
    assert!(!catalog.scan(&dir, u64::MAX).unwrap(), "nothing new");
    // A later segment: a refused listing sets nothing, and a relisting under another class counts from its seq.
    let relisted = crate::common::market(BTC, "M1", AssetClass::Index, Schedule::AlwaysOpen, 1_000);
    let relisting =
        entry(5, Command::Admin(AdminCommand::RelistMarkets { specs: vec![relisted] }), vec![Event::AdminApplied]);
    write_segment(&dir, 4, &[refused, relisting]);
    assert!(catalog.scan(&dir, u64::MAX).unwrap());
    assert_eq!(catalog.through(), Some(5));
    assert_eq!(catalog.class_at(7, 5), None, "a refused listing lists nothing");
    assert_eq!(
        (catalog.class_at(BTC, 4), catalog.class_at(BTC, 5)),
        (Some(AssetClass::Crypto), Some(AssetClass::Index))
    );
    let kept: Catalog = serde_json::from_str(&serde_json::to_string(&catalog).unwrap()).unwrap();
    assert_eq!(kept, catalog, "the catalog keeps across a restart");
    // A copy cut back below where the scan stopped is scanned again from its start.
    std::fs::remove_file(dir.join(crate::log::segment_name(4))).unwrap();
    assert!(catalog.scan(&dir, u64::MAX).unwrap());
    assert_eq!((catalog.through(), catalog.class_at(BTC, 5)), (Some(3), Some(AssetClass::Crypto)));
}

#[test]
fn a_copy_cut_and_refilled_past_where_the_scan_stopped_is_scanned_again_from_its_start() {
    let dir = scratch_dir("vote-copy-refilled").join("copy");
    write_segment(
        &dir,
        1,
        &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[]), listing(3, EUR, AssetClass::Fx)],
    );
    mark_checked(&dir);
    let mut catalog = Catalog::default();
    catalog.scan(&dir, u64::MAX).unwrap();
    assert_eq!((catalog.through(), catalog.class_at(EUR, 3)), (Some(3), Some(AssetClass::Fx)));
    // The watcher cuts a tail no accepted signer sealed, with the copy's mark as it was, and the stream fills the
    // segment again past where the scan stopped, with other lines.
    let mut refilled = vec![listing(1, BTC, AssetClass::Index), prices(2, BTC, &[("coinbase", "100", TS, None)])];
    refilled.extend((3..=12).map(|seq| prices(seq, BTC, &[("coinbase", "101", TS, None)])));
    write_segment(&dir, 1, &refilled);
    assert!(catalog.scan(&dir, u64::MAX).unwrap(), "the copy is scanned again");
    assert_eq!(catalog.through(), Some(12));
    assert_eq!(catalog.class_at(BTC, 4), Some(AssetClass::Index), "what the refilled copy lists");
    assert_eq!(catalog.class_at(EUR, 4), None, "and nothing of the dropped tail");
}

#[test]
fn a_scan_stops_at_the_line_that_spends_its_budget_and_the_next_goes_on_from_there() {
    let dir = scratch_dir("vote-copy-budget").join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[])]);
    write_segment(&dir, 3, &[listing(3, EUR, AssetClass::Fx)]);
    mark_checked(&dir);
    let mut catalog = Catalog::default();
    // A budget of one byte is spent by the first line: each scan reads one line, across the segments.
    for through in 1..=3 {
        assert!(catalog.scan(&dir, 1).unwrap());
        assert_eq!(catalog.through(), Some(through), "one line a scan");
    }
    assert_eq!(catalog.class_at(EUR, 3), Some(AssetClass::Fx));
    assert!(!catalog.scan(&dir, 1).unwrap(), "nothing left");
    let whole = {
        let mut whole = Catalog::default();
        whole.scan(&dir, u64::MAX).unwrap();
        whole
    };
    assert_eq!(catalog, whole, "the same catalog as one scan of the whole copy");
}

#[test]
fn only_a_checked_copy_is_read_and_a_copy_set_aside_and_replaced_is_another() {
    let root = scratch_dir("vote-copy-checked");
    let dir = root.join("copy");
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Crypto), prices(2, BTC, &[("coinbase", "100", TS, None)])]);
    assert_eq!(
        held_at(&dir, 2).unwrap(),
        Held::Unchecked,
        "segments a cold start wrote before its replay checked them"
    );
    mark_checked(&dir);
    let first = checked(&dir).unwrap().expect("checked");
    assert!(matches!(held_at(&dir, 2).unwrap(), Held::Command(command, at) if command.seq == 2 && at == first));
    assert_eq!(held_at(&dir, 3).unwrap(), Held::Lacks(first), "a seq the checked copy has not reached");
    let mut catalog = Catalog::default();
    catalog.scan(&dir, u64::MAX).unwrap();
    assert_eq!((catalog.generation(), catalog.through()), (Some(first), Some(2)));
    // The watcher sets the copy aside and fetches another, whose seq 2 differs: unchecked until its replay marks it.
    std::fs::rename(&dir, root.join("copy.refused")).unwrap();
    write_segment(&dir, 1, &[listing(1, BTC, AssetClass::Fx), prices(2, BTC, &[("coinbase", "101", TS, None)])]);
    assert_eq!(held_at(&dir, 2).unwrap(), Held::Unchecked);
    assert!(!catalog.scan(&dir, u64::MAX).unwrap(), "the catalog reads nothing of it meanwhile");
    mark_checked(&dir);
    let second = checked(&dir).unwrap().expect("checked");
    assert_ne!(first, second, "another copy, another generation");
    assert!(matches!(held_at(&dir, 2).unwrap(), Held::Command(_, at) if at == second));
    assert!(catalog.scan(&dir, u64::MAX).unwrap(), "scanned again from the start");
    assert_eq!((catalog.generation(), catalog.class_at(BTC, 2)), (Some(second), Some(AssetClass::Fx)));
}
