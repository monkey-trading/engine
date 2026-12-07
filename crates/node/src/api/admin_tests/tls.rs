//! `engine admin` against a live node over TLS: the IPv6 literal target, the pinned-key refusal, and the identity
//! it signs with.

use super::*;

#[tokio::test]
async fn engine_admin_reaches_a_node_on_an_ipv6_literal() {
    let node = Node::start("cli-ipv6").await;
    let url = format!("https://{}", node.serve_on("[::1]:0").await);
    assert!(url.starts_with("https://[::1]:"), "{url}");
    let key = crate::test_support::dev_operator_env();
    admin::run_with_clock(node.args(&url, &["set-reduce-only", "true", "--market", "1"]), key, || NOW).await.unwrap();
    assert!(replay(&node.entries()).unwrap().engine.markets()[&1].reduce_only);
}

#[tokio::test]
async fn engine_admin_refuses_a_node_whose_tls_key_is_not_the_pinned_one() {
    let node = Node::start("cli-pin").await;
    let url = format!("https://{}", node.serve().await);
    let key = crate::test_support::dev_operator_env();
    let other = hex::encode(TlsIdentity::generate().unwrap().public_key_sha256);
    let argv = ["engine", "--config", DEV_CONFIG, "--node", &url, "--pin", &other, "set-reduce-only", "true"];
    let err = admin::run_with_clock(Cli::try_parse_from(argv).unwrap().args, key, || NOW).await.unwrap_err();
    assert!(format!("{err:#}").contains("not the pinned one"), "{err:#}");
    assert!(admin_entries(&node.entries()).is_empty());
}

// `engine admin` signs with the identity the log records: the ECDSA key alone until the log records the operator's
// ML-DSA-65 key id, though the config names the key, since the engine refuses an ML-DSA-65 half it expects none of,
// and both halves once it does.
#[tokio::test]
async fn engine_admin_signs_with_the_ecdsa_key_alone_until_the_log_records_the_id() {
    for (node, hybrid) in
        [(Node::classical("cli-classical").await, false), (Node::start_on("cli-hybrid", true).await, true)]
    {
        let url = format!("https://{}", node.serve().await);
        let key = crate::test_support::dev_operator_env();
        let args = node.args(&url, &["set-reduce-only", "true", "--market", "1"]);
        let request = admin::run_with_clock(args, key, || NOW).await.unwrap();
        assert_eq!(request.auth.pq.is_some(), hybrid);
        assert!(replay(&node.entries()).unwrap().engine.markets()[&1].reduce_only, "hybrid {hybrid}");
    }
}
