//! A deposit to a sub-account's address made before its owner opens it, from `V94`: the engine records it pending
//! for the owner's declaration, and once the index is opened the node's screening retry asks the source about the
//! owner, so the deposit credits the sub-account.

use super::*;
use crate::custody::pending::retry_batch;
use engine_core::sub_accounts::{OpenSubAccountRequest, SubAccountFactory};

/// A factory from the shared derivation vectors.
fn factory() -> SubAccountFactory {
    SubAccountFactory {
        factory: "0x5FbDB2315678afecb367f032d93F642f64180aa3".parse().unwrap(),
        init_code_hash: "0xa84f59ff415cd4ee28ad880ae68a3f84d45f5f088c8b28d956e63c5d0ed38b27".parse().unwrap(),
    }
}

/// `owner`'s signed, screened request to open its sub-account `index`, sequenced on its second nonce, after its declaration's.
async fn open(node: &Node, owner: AccountId, index: u8) -> Vec<Event> {
    let operator = operator();
    let (nonce, expires_at) = (1, now_ms() + 60_000);
    let hash = eip712::open_sub_account_hash(
        &eip712::domain(operator.chain_id, operator.vault),
        owner,
        index,
        nonce,
        expires_at,
    );
    let request = OpenSubAccountRequest {
        account: owner,
        index,
        auth: RequestAuth { nonce, expires_at, signature: eip712::sign(&client_key(), &hash), pq: None },
    };
    let query = serde_json::json!({ "request_hash": hash, "account": owner, "payer": null });
    let screening = Screening { jurisdiction: Jurisdiction::Allowed, ..signed_answer(&query, SanctionsStatus::Clear) };
    let evidence = AccessEvidence::Screened(signed(screening));
    node.submit(Command::AccessOpenSubAccount { request, evidence }).await
}

#[tokio::test]
async fn a_deposit_before_the_opening_credits_the_sub_account_on_the_retry_screened_as_its_owner() {
    let dir = scratch("access-sub-account-pre-opening");
    let (config, clear, calls, source_task) = source(answer).await;
    clear.store(true, Ordering::SeqCst);
    let client = Arc::new(AccessClient::new(&config).unwrap());
    let node = Node::start_with_policy(&dir, Some(config.policy()));
    activate(&node, config.policy()).await;
    for version in [ProtocolVersion::V26, ProtocolVersion::LATEST] {
        let activation = Command::Admin(AdminCommand::ActivateProtocol { version });
        assert_eq!(node.submit(activation).await, [Event::AdminApplied]);
    }
    let set = Command::Admin(AdminCommand::SetSubAccountFactory(factory()));
    assert_eq!(node.submit(set).await, [Event::AdminApplied]);
    let owner = eip712::address(client_key().verifying_key());
    attest(&node, owner).await;
    let sub = factory().address(owner, 0);

    // The vault credits the owner, then the sub-account's address before the owner opens it.
    let chains = chains(10);
    add(&chains, &funding(0, Beneficiary::Trader(owner), owner));
    add(&chains, &funding(1, Beneficiary::Trader(sub), owner));
    let mut watch = screened_watcher(&chains, &dir, &client);
    assert!(matches!(watch.poll(&node.tx).await, Ok(Polled::Read { caught_up: true })));
    let pending = node.read(|engine| engine.pending_deposits().values().map(|d| d.account).collect::<Vec<_>>()).await;
    assert_eq!(pending, [Some(sub)]);
    assert_eq!(node.balance(sub).await, None);
    assert_eq!(node.balance(owner).await, Some(Fixed::from_int(50)), "opening needs a credited owner");
    let logged = log_entries(&dir.join("log"));
    let reasons: Vec<_> = logged
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => command.events.as_ref(),
            _ => None,
        })
        .flatten()
        .filter_map(|event| match event {
            Event::DepositPending { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, [AccessReject::EligibilityRequired]);
    let screened = calls.load(Ordering::SeqCst);

    // Opening index 0 makes it retryable: the retry screens the owner, and the deposit credits the sub-account.
    let opened = open(&node, owner, 0).await;
    assert!(matches!(opened.as_slice(), [Event::SubAccountOpened(_)]), "{opened:?}");
    let mut after = None;
    let turn = retry_batch(Some(&client), &node.tx, &mut after, true).await.unwrap();
    assert!(!turn.failing && !turn.unsettled);
    assert_eq!(node.balance(sub).await, Some(Fixed::from_int(50)));
    assert!(node.read(|engine| engine.pending_deposits().is_empty() && engine.held_deposits().is_empty()).await);
    assert_eq!(calls.load(Ordering::SeqCst), screened + 1, "one screening for the retry");
    let asked: Vec<_> = log_entries(&dir.join("log"))
        .into_iter()
        .filter_map(|entry| match entry {
            LogEntry::Command(command) => match command.sequenced.cmd {
                Command::RetryDepositScreening { evidence: AccessEvidence::Screened(screening), .. } => {
                    Some((screening.account, screening.payer))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(asked, [(Some(owner), Some(owner))], "the source was asked about the owner, not the sub-account");
    node.stop().await;
    source_task.abort();
    let _ = source_task.await;
}
