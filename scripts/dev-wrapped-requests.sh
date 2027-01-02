#!/usr/bin/env bash
# Wrapped requests on a dev node, on deterministic time with isolated temporary state. A TLS-inspecting proxy, whose
# certificate a root the client trusts issued, sits in front of the trading server and keeps every byte it relays.
# The client verifies the attestation the proxy relays and wraps each request to the encryption key it names: a
# signed order fills, an account read shows the position, and the account's quotes arrive wrapped on the signed
# stream, every answer and frame verifying under the attested identity. The proxy reads no route, account, order,
# signature or quote in either direction. When the proxy swaps the encryption key in the attestation it relays for its
# own, the client's check of the attestation fails and it sends nothing.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
test=api::access_tests::wrapped_scenario::dev_scenario_a_tls_inspecting_proxy_sees_only_wrapped_requests
output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
echo "$output"
# A renamed or moved test would otherwise pass by running nothing.
grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test did not run" >&2; exit 1; }
