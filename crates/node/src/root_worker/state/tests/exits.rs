//! Exit reads: an account holding more exit items than a step proves, which the worker lists across steps from the
//! last one proved, and the checkpoint a read is answered at once the vault names the exit's.

use super::*;
use crate::checkpoints::LatestCheckpoint;

#[test]
fn an_exit_read_of_more_items_than_a_step_proves_lists_them_across_steps_as_the_inline_proof_does() {
    let (mut h, account) = (Harness::zero_house_operated(ProtocolVersion::V22), trader(1));
    // Room for the house to lose with no capital of its own, so a client's win leaves the vault holding
    // less than the client's balance, and requests past what it holds queue.
    let mut params = h.engine.params().expect("params").clone();
    params.house_total_cap_floor = f("1000000");
    h.operator_admin(AdminCommand::SetParams(params));
    let mut spec = h.engine.markets()[&BTC].spec.clone();
    spec.house_cap_floor = f("1000000");
    h.operator_admin(AdminCommand::UpsertMarket(spec));
    h.deposit(account, "100");
    h.price(BTC, "100");
    _ = h.market_order(account, BTC, Side::Buy, "1", "100");
    h.price(BTC, "200");
    _ = h.market_order(account, BTC, Side::Sell, "1", "200");
    let withdraw = |amount| Command::Withdraw { account, amount: f(amount), auth: None };
    _ = h.cmd(withdraw("100"));
    (0..2 * PROOF_STEP).for_each(|_| _ = h.cmd(withdraw("1")));
    h.admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V38 });
    let root = B256::from(h.engine.state_root());
    let inline = h.engine.exit_proof(account).expect("an exit proof under V38");
    assert_eq!(inline.queued.len(), 2 * PROOF_STEP, "every request past the vault's cash queues");

    let tree = h.engine.detach_tree().expect("a root under V9 leaves a tree");
    let seq = tree.newest().expect("committed").seq();
    let (mut state, progress): (_, Progress) = (WorkerState::new(StateTree::default()), Progress::default());
    state.take(Message::Work(Work::Install(Box::new(tree))));
    state.take(Message::Work(Work::Release(seq, root)));
    let (reply, mut answer) = oneshot::channel();
    state.take(Message::Read(Read::Exit(account, reply)));
    let mut steps = 0;
    let exit = loop {
        if let Ok(exit) = answer.try_recv() {
            break exit;
        }
        state.step(&progress).expect("the read is answered");
        steps += 1;
    };
    assert!(steps > 3, "the queued requests take more than one step: {steps}");
    assert_eq!(exit, Some(inline), "the worker proves every item once, in the inline proof's order");
}

/// A newer checkpoint is released after the exit's: an exit read proves at the exit's, which stays kept while the
/// vault names it, and at the newest released only while the vault names none; a later exit checkpoint lets the
/// older version go.
#[test]
fn an_exit_read_proves_at_the_vaults_exit_checkpoint_while_a_newer_one_is_released() {
    let mut run = Run::new();
    let account = trader(1);
    run.take(Op::Release, &mut Coverage::default()).unwrap();
    let exit_seq = run.released.expect("the first checkpoint is released");
    let latest =
        |exit_seq| LatestCheckpoint { seq: 0, claimable: true, payable_from: None, exit_seq, past_window: None };
    // The vault names the first checkpoint as the exit's, then later ones are committed and released.
    run.state.take(Message::Work(Work::Accept(latest(Some(exit_seq)))));
    for _ in 0..2 {
        run.command(1, trader(2));
        run.take(Op::Commit, &mut Coverage::default()).unwrap();
        run.take(Op::Release, &mut Coverage::default()).unwrap();
    }
    let newest = run.released.expect("later checkpoints are released");
    assert!(newest > exit_seq);
    let read = |run: &mut Run| {
        let (reply, mut answer) = oneshot::channel();
        run.state.take(Message::Read(Read::Exit(account, reply)));
        loop {
            if let Ok(proof) = answer.try_recv() {
                break proof;
            }
            run.state.step(&run.progress).expect("the read is answered");
        }
    };
    let at_exit = read(&mut run).expect("the exit's checkpoint is kept");
    assert_eq!(Some(at_exit.clone()), run.proven[&exit_seq].exits[&account], "the inline proof at the exit's seq");
    assert_eq!(at_exit.seq, exit_seq);
    // A vault that names none, or a read that failed, leaves the exit's checkpoint known; a new one drops the old.
    run.state.take(Message::Work(Work::Accept(latest(None))));
    assert_eq!(read(&mut run).map(|proof| proof.seq), Some(exit_seq));
    run.state.take(Message::Work(Work::Accept(latest(Some(newest)))));
    assert_eq!(read(&mut run).map(|proof| proof.seq), Some(newest), "the exit moved to the newer checkpoint");
    while run.state.step(&run.progress).is_some() {}
    assert!(run.state.tree.at_seq(exit_seq).is_none(), "the checkpoint before the exit's is let go");
    // An exit checkpoint the node does not hold is answered with none, not with another checkpoint's proof.
    run.state.take(Message::Work(Work::Accept(latest(Some(newest + 1_000)))));
    assert_eq!(read(&mut run), None);
}

/// Before the vault names an exit checkpoint, a read proves at the newest released and no version is kept.
#[test]
fn with_no_exit_checkpoint_named_an_exit_read_proves_at_the_newest_released_and_keeps_no_older_one() {
    let mut run = Run::new();
    run.take(Op::Release, &mut Coverage::default()).unwrap();
    let first = run.released.expect("released");
    run.command(1, trader(2));
    run.take(Op::Commit, &mut Coverage::default()).unwrap();
    run.take(Op::Release, &mut Coverage::default()).unwrap();
    let (reply, mut answer) = oneshot::channel();
    run.state.take(Message::Read(Read::Exit(trader(1), reply)));
    let proof = loop {
        if let Ok(proof) = answer.try_recv() {
            break proof;
        }
        run.state.step(&run.progress).expect("answered");
    };
    assert_eq!(proof.map(|proof| proof.seq), run.released);
    assert!(run.state.tree.at_seq(first).is_none(), "the older checkpoint is let go, as before");
}

/// Past the most it keeps, the worker lets go of the oldest version after the exit's checkpoint, never the exit's own.
#[test]
fn at_the_most_kept_the_exits_own_checkpoint_stays() {
    let mut run = Run::new();
    run.take(Op::Release, &mut Coverage::default()).unwrap();
    let exit_seq = run.released.expect("released");
    run.state.take(Message::Work(Work::Accept(LatestCheckpoint {
        seq: 0,
        claimable: true,
        payable_from: None,
        exit_seq: Some(exit_seq),
        past_window: None,
    })));
    for _ in 0..MAX_KEPT + 2 {
        run.command(1, trader(2));
        run.take(Op::Commit, &mut Coverage::default()).unwrap();
        run.take(Op::Release, &mut Coverage::default()).unwrap();
    }
    assert_eq!(run.state.kept.len(), MAX_KEPT);
    assert!(run.state.tree.at_seq(exit_seq).is_some(), "the exit's own checkpoint is never the one let go");
    let first_after = run.state.kept.keys().nth(1).copied().expect("another is kept");
    assert!(first_after > exit_seq + 1, "the oldest after the exit's went instead");
}
