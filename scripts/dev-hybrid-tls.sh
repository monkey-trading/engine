#!/usr/bin/env bash
# This script runs the dev scenario for the hybrid key exchange on loopback TLS. The key exchange combines X25519 and
# ML-KEM-768 and is named `X25519MLKEM768`. The scenario runs a list of `engine-node` library tests, and fails when
# any of them does not run.
#
# The tests check that:
#   1. The node's TLS provider agrees on `X25519MLKEM768` with a peer that offers it. With a peer that does not offer
#      it, the provider agrees on X25519.
#   2. The clients that `reqwest` builds offer the hybrid group first. They serve the custody RPC, the checkpoint and
#      log-heads endpoints, and the archive bucket.
#   3. The API serves a hybrid client and a classical client. It takes the hybrid group from a client that lists the
#      group second.
#   4. These clients accept the hybrid group alone. Each of them rejects a peer without ML-KEM:
#      - `engine admin`;
#      - the reads that `engine ct-watch` makes of the node;
#      - every link between trading servers, that is a follower's stream, its vouch client, and the archive and
#        snapshot reads that one trading server makes from another. Each read site uses its own client.
#   5. These reads offer the hybrid group first:
#      - reads from a mirror;
#      - reads from the bucket;
#      - reads from a trading server's redirect to the bucket;
#      - reads from a URL on the command line.
#   6. Venue links offer the hybrid group first, and report the key exchange that they agreed on.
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
