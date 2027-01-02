#!/usr/bin/env bash
# The hybrid key exchange on loopback TLS. The node's provider agrees on X25519MLKEM768 with a peer that offers it
# and on X25519 with one that does not, and reqwest's own clients (custody RPC, the checkpoint and log-heads
# endpoints, the archive bucket) offer it first. The API serves a hybrid client and a classical one, and takes the
# hybrid group from a client that lists it second. `engine admin`, `engine ct-watch`'s reads of the node and every
# link between trading servers (a follower's stream, its vouch client, and its archive and snapshot reads from a
# trading server, each read site through its own client) take nothing else, while reads from a mirror, the bucket, a
# trading server's redirect to it and a URL on the command line offer it first. The client that calls the operator's
# own API, such as for a standby key's vouch, has a deadline that also covers a response body that never arrives.
# Venue links offer the hybrid group first and report the group they agree on.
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
  standby::tls::tests::the_stream_takes_the_hybrid_group_alone_with_or_without_certificate_checks
  standby::tls::tests::the_stream_agrees_on_the_hybrid_group_and_refuses_an_operator_without_it
  standby::tls::tests::the_node_client_agrees_on_the_hybrid_group_and_refuses_a_node_without_it
  standby::tls::archive_tests::the_segment_manifest_and_a_segment_are_read_on_the_hybrid_group_alone_from_a_trading_server
  standby::tls::archive_tests::the_snapshot_manifest_and_a_snapshot_are_read_on_the_hybrid_group_alone_from_a_trading_server
  standby::tls::archive_tests::a_backfill_reads_a_trading_server_on_the_hybrid_group_alone_and_the_bucket_with_classical_groups_after_it
  standby::tls::archive_tests::a_restore_reads_the_operator_on_the_hybrid_group_alone_and_a_mirror_with_classical_groups_after_it
  standby::tls::archive_tests::the_command_line_reads_a_url_with_classical_groups_after_the_hybrid_one
  standby::tls::tests::the_node_clients_deadline_covers_a_body_that_never_comes
  feeds::venue::setup::tests::venue_connections_offer_the_hybrid_group_first_and_classical_ones_after
  feeds::venue::transport::tests::a_link_reports_the_key_exchange_its_handshake_agreed_on
)
output=$(cargo test -p engine-node --lib --locked -- --exact "${tests[@]}" 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q "^test result: ok. ${#tests[@]} passed" <<<"$output" || { echo "not every dev scenario test ran" >&2; exit 1; }
