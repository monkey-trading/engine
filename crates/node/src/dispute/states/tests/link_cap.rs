//! The places a rebuilt interval link may stand, which a follower told the store's interval cap stores the state at.

use super::*;

/// With the store's interval cap, the follower also stores the state at each whole cap of commands after the last
/// checkpoint entry it passed, where a rebuilt link may stand. A checkpoint entry starts the count again, and a store
/// with no cap stores none. The last place waits for the command after it.
#[test]
fn a_follower_told_the_cap_stores_the_state_where_a_link_may_stand() {
    let (checkpoints, commands) = checkpoints();
    let entries: Vec<u64> = checkpoints.iter().map(|(at, _)| *at).collect();
    let cap = 4;
    let run = |path: &std::path::Path, cap: Option<u64>| {
        let states = Arc::new(States::new(usize::MAX));
        let mut follower = Follower::new(LogClaims::new(path), states.clone()).with_link_cap(cap);
        assert_eq!(follower.pass().unwrap(), commands);
        assert_eq!(follower.pass().unwrap(), commands);
        states.held().0
    };
    assert_eq!(run(&reference(), None), entries, "no cap, no state but at the checkpoint entries");
    assert_eq!(run(&reference(), Some(0)), entries, "a cap of zero is no cap");
    assert_eq!(run(&reference(), Some(cap)), expected(cap, &entries, commands), "the count starts at each entry");
    assert!(run(&reference(), Some(cap)).len() > entries.len(), "the cap stores more than the entries");

    // The log's later checkpoint entries lost, as where they were withheld: the places stand at whole caps from the
    // first, and no state at the entries that are gone.
    let first = entries[0];
    let dir = crate::test_support::scratch_dir("dispute-states-link-cap");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("log.jsonl");
    let kept: String = lines()
        .into_iter()
        .filter(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["entry"] != "checkpoint" || value["seq"] == first - 1
        })
        .collect();
    std::fs::write(&path, kept).unwrap();
    let held = run(&path, Some(cap));
    assert_eq!(held, expected(cap, &[first], commands));
    assert!(held.contains(&(first + cap)) && held.contains(&(first + 2 * cap)), "{held:?}");
}

/// The positions a follower told `cap` stores over a log of `commands` commands with checkpoint entries at `entries`.
fn expected(cap: u64, entries: &[u64], commands: u64) -> Vec<u64> {
    let mut anchor = 0;
    let mut held = Vec::new();
    for position in 1..=commands {
        if entries.contains(&position) {
            anchor = position;
            held.push(position);
        } else if (position - anchor) % cap == 0 && position < commands {
            held.push(position);
        }
    }
    held
}
