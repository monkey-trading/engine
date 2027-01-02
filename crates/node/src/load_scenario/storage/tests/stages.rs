use super::*;

/// Returns the breach and the times of a window on slow disks. The client's order median is 13,343 µs over a bar of
/// 6,280 µs. The node timed 880 filled market orders at 7,312 µs each. The log's median hold is 0.9 ms, and there is no
/// lateness. Each order spends `own_ms` outside the log's sync and the wait for the log.
fn failing_window(own_ms: f64) -> (Vec<Breach>, Slow) {
    let breaches = vec![breach("order_to_fill_us", "p50", 13_343.0, 6_280.0)];
    let (node, own) = (node_times(&[7.312; 880]), node_times(&[own_ms; 880]));
    (breaches, Slow { hold: Duration::from_micros(900), lateness: Duration::ZERO, node, own })
}

/// The window's median is explained by the stages the disk slows when the node's own stages stand within the bar, as
/// they do where 3.8 ms of the 7.3 ms is the sync and the wait for the log, and not where the node's own work takes
/// the time.
#[test]
fn a_median_over_the_nodes_bound_is_excused_by_the_stages_the_disk_slows_not_by_the_nodes_own() {
    let (breaches, disk) = failing_window(3.5);
    let (storage, held) = (Storage::default(), held(0, 900));
    assert_eq!(disk.node_bound_us(6_280.0), 7_180.0);
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&disk), None), [Rule::Stages]);
    let excused = excuse(&breaches, &storage, &held, Some(&disk), None).expect("the disk's stages explain it");
    assert!(!excused.stalled, "{excused:?}");
    assert!(excused.reason.contains("outside the log's sync and the wait for the log"), "{excused:?}");
    assert_eq!(describe_decided(&breaches, &[Rule::Stages]), "[order_to_fill_us:p50=stages]");
    // The same median with only 0.5 ms in the sync and the rest the node's own: 6.8 ms, over the 6.28 ms bar.
    let (breaches, own) = failing_window(6.8);
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&own), None), [Rule::Unexplained]);
    assert_eq!(excuse(&breaches, &storage, &held, Some(&own), None), None);
}

/// The node's own stages are held to the bar at the median a bucket at a time, as the node's whole median is: half
/// the orders within 6.0 ms, the highest bucket bound at or below the bar's 6.28 ms, excuse it, and within 6.5 ms,
/// a bound the bar is below, do not.
#[test]
fn the_nodes_own_stages_are_read_at_the_highest_bucket_bound_within_the_bar() {
    let (storage, held) = (Storage::default(), held(0, 900));
    let (breaches, within) = failing_window(6.0);
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&within), None), [Rule::Stages]);
    let (breaches, past) = failing_window(6.5);
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&past), None), [Rule::Unexplained]);
    // Half the orders spend 3.7 ms in the node's own stages and half 9 ms: the median order is the last of the
    // first half, within the bar. With all of them at 9 ms it is not.
    let mut mixed = node_times(&[3.7; 440]);
    let slow = node_times(&[9.0; 440]);
    mixed.buckets.iter_mut().zip(&slow.buckets).for_each(|((_, count), (_, more))| *count += more);
    mixed.count += slow.count;
    let half = Slow { own: mixed, ..failing_window(3.5).1 };
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&half), None), [Rule::Stages], "half within the bar");
    assert_eq!(
        decide(&breaches, Some(&storage), &held, Some(&Slow { own: node_times(&[9.0; 880]), ..half }), None),
        [Rule::Unexplained]
    );
}

/// With no order's stages timed, the node's own time is not shown within the bar, so nothing is excused by it.
#[test]
fn a_window_with_no_timed_stages_is_not_excused_by_them() {
    let (breaches, slow) = failing_window(3.5);
    let untimed = Slow { own: Histogram::default(), ..slow };
    let (storage, held) = (Storage::default(), held(0, 900));
    assert_eq!(decide(&breaches, Some(&storage), &held, Some(&untimed), None), [Rule::Unexplained]);
}

/// The stages excuse only the order median: a tail the node's stages would leave within the bar is explained, as it
/// was, by a stall or the log's longest sync, and a price-to-stamp median by nothing.
#[test]
fn the_stages_excuse_only_the_order_median() {
    let (_, slow) = failing_window(3.5);
    let (storage, held) = (Storage::default(), held(0, 900));
    let others = [
        breach("order_to_fill_us", "p99", 50_000.0, 34_200.0),
        breach("order_to_fill_us", "p999", 200_000.0, 136_800.0),
        breach("price_to_stamp_us", "p50", 1_100.0, 1_000.0),
        breach("stream_lag_ms", "p99", 200.0, 137.0),
    ];
    for other in others {
        let rules = decide(std::slice::from_ref(&other), Some(&storage), &held, Some(&slow), None);
        assert_eq!(rules, [Rule::Unexplained], "{other:?}");
    }
}

/// The node's own time is held to the bar whichever rule would excuse the median: within the node's whole median plus the
/// hold, or within the lateness, the median is still a breach when the node's own stages stand over the bar.
#[test]
fn the_nodes_own_stages_over_the_bar_leave_the_median_unexcused_by_every_rule() {
    let (storage, held) = (Storage::default(), held(0, 900));
    // Half the orders take 7.0 ms in the node, 6.5 ms of it their own, so the node's whole median is within the bar and
    // the hold.
    let breaches = vec![breach("order_to_fill_us", "p50", 7_100.0, 6_280.0)];
    let node = Slow { hold: Duration::from_micros(900), node: node_times(&[7.0; 880]), ..Slow::default() };
    let rules = |slow: &Slow| judge(&breaches, Some(&storage), &held, (Some(slow), None), &slow.own).0;
    assert_eq!(rules(&node), [Rule::Lateness], "untimed stages");
    let by_node = Slow { own: node_times(&[6.5; 880]), ..node.clone() };
    assert_eq!(rules(&by_node), [Rule::Unexplained]);
    let within = Slow { own: node_times(&[3.0; 880]), ..node };
    assert_eq!(rules(&within), [Rule::Lateness]);
    let far = vec![breach("order_to_fill_us", "p50", 7_200.0, 6_280.0)];
    let by_far = judge(&far, Some(&storage), &held, (Some(&within), None), &within.own).0;
    assert_eq!(by_far, [Rule::Node], "the node's median is within");
}

/// The node's own time is held to the bar when a stall of the storage excuses the median too. A window whose probe saw a
/// stall that the log's syncs held for longer than the median's excess is excused as a stall while the node's own stages
/// are within the bar, and is not when they are over it.
#[test]
fn the_nodes_own_stages_over_the_bar_leave_a_median_unexcused_by_a_stall_too() {
    let stalled = window(stall());
    let held = held(240, 7_000);
    // The median exceeds the bar by 2.7 ms, which the 7.0 ms median hold over the window explains.
    let breaches = vec![breach("order_to_fill_us", "p50", 9_000.0, 6_280.0)];
    let judged = |own_ms: f64| judge(&breaches, Some(&stalled), &held, (None, None), &node_times(&[own_ms; 880]));
    let (rules, excused) = judged(3.0);
    assert_eq!(rules, [Rule::Stall]);
    assert!(excused.is_some_and(|excuse| excuse.stalled));
    assert_eq!(judged(6.5), (vec![Rule::Unexplained], None));
    let (untimed, excused) = judge(&breaches, Some(&stalled), &held, (None, None), &Histogram::default());
    assert_eq!(untimed, [Rule::Stall], "no order timed, so the node's own time is not read");
    assert!(excused.is_some());
}
