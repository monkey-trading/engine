use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

#[test]
fn a_part_encodes_and_decodes_as_its_value() {
    let part = Lodged::new(vec![1u32, 2]);
    assert_eq!(serde_json::to_string(&part).unwrap(), "[1,2]");
    let back: Lodged<Vec<u32>> = serde_json::from_str("[1,2]").unwrap();
    assert_eq!(back, part);
    assert_eq!(*back, vec![1, 2]);
}

#[test]
fn every_read_or_change_of_a_part_left_out_ends_the_step() {
    let ended = |read: &dyn Fn(&mut Lodged<Vec<u32>>)| {
        let mut part = Lodged::new(vec![1u32]);
        part.leave_out();
        let payload = catch_unwind(AssertUnwindSafe(|| read(&mut part))).expect_err("the read ends the step");
        assert_eq!(payload.downcast_ref::<Missing>(), Some(&Missing::Lodged));
    };
    ended(&|part| assert!(part.len() < 2));
    ended(&|part| part.push(2));
    ended(&|part| drop(serde_json::to_string(&*part)));
    ended(&|part| drop(part.clone().into_inner()));
    ended(&|part| assert!(*part == Lodged::new(vec![1])));
    let mut part = Lodged::new(vec![1u32]);
    part.leave_out();
    assert!(part.given().is_none(), "the root's writes see it left out without ending the step");
    assert_eq!(format!("{part:?}"), "<left out>");
}

#[test]
fn a_read_of_a_part_or_of_its_copy_is_noted_once_probed() {
    let mut part = Lodged::new(7u32);
    let flag = Arc::new(AtomicBool::new(false));
    part.probe(flag.clone());
    assert_eq!(part.given(), Some(&7), "a root's write reads it without noting a read");
    assert!(!flag.load(Ordering::Relaxed));
    let copy = part.clone();
    assert_eq!(*copy, 7);
    assert!(flag.load(Ordering::Relaxed), "a copy notes the read as the part does");
    flag.store(false, Ordering::Relaxed);
    *part += 1;
    assert!(flag.load(Ordering::Relaxed), "a change is a read");
}
