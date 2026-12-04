#!/usr/bin/env bash
# The hybrid key exchange on loopback TLS. The node's provider agrees on X25519MLKEM768 with a peer that offers it
# and on X25519 with one that does not, and reqwest's own clients (custody RPC, the checkpoint and log-heads
# endpoints, the archive bucket) offer it first. The API serves a hybrid client and a classical one, and takes the
# hybrid group from a client that lists it second. `engine admin` and `engine ct-watch`'s reads of the node take
# nothing else. A standby's or member's stream and vouch client offer it first and still reach a node on an earlier
# release, whose classical stream raises `peer_tls_classical`. Venue links offer it first and report what they agree.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  tls::provider::tests::the_provider_offers_the_hybrid_group_first_and_hybrid_only_offers_nothing_else
  tls::provider::tests::both_providers_agree_on_the_hybrid_group_with_the_node
  tls::provider::tests::a_peer_without_ml_kem_connects_to_the_provider_on_x25519
  tls::provider::tests::a_hybrid_only_client_refuses_a_peer_without_ml_kem
  tls::provider::tests::reqwests_own_clients_agree_on_the_hybrid_group
  tls::tests::key_exchange::the_api_agrees_on_the_hybrid_group_and_serves_a_client_without_it
  tls::tests::key_exchange::the_api_takes_the_hybrid_group_from_a_client_that_lists_it_after_a_classical_one
  admin::tls::tests::the_admin_client_connects_on_the_hybrid_group_and_refuses_a_node_without_it
  ct_watch::attestation::key_exchange_tests::the_watcher_reads_the_node_on_the_hybrid_group_and_refuses_a_node_without_it
  standby::tls::tests::the_stream_offers_the_hybrid_group_first_with_or_without_certificate_checks
  standby::tls::tests::the_node_client_prefers_the_hybrid_group_and_reaches_an_earlier_release
  standby::tls::tests::the_node_clients_deadline_covers_a_body_that_never_comes
  standby::tls::tests::a_stream_on_a_classical_exchange_raises_peer_tls_classical_once_until_it_is_hybrid_again
  standby::tls::tests::a_restarted_follower_resolves_an_episode_an_earlier_process_left_open
  feeds::venue::setup::tests::venue_connections_offer_the_hybrid_group_first_and_classical_ones_after
  feeds::venue::transport::tests::a_link_reports_the_key_exchange_its_handshake_agreed_on
)
output=$(cargo test -p engine-node --lib --locked -- --exact "${tests[@]}" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q "^test result: ok. ${#tests[@]} passed" <<<"$output" || { echo "not every dev scenario test ran" >&2; exit 1; }
