#!/usr/bin/env bash
# Runs the portfolio margin scenarios on a dev node.
#
# The scenarios use the signed order routes, the signed admin route over TLS and the account endpoint. They run on
# deterministic time with isolated temporary state. Three tests run.
#
# ## The account read
#
# The test uses the fixture group of `config/dev.toml`, which holds BTC-USD and ETH-USD. It checks the following:
#
# - Account A opens a $1M long in BTC-USD and a $1M short in ETH-USD. Account B opens a $1M long in BTC-USD alone. Each
#   read is verified in the same way as `engine verify-response` verifies it.
# - A's matched exposure takes the group's credit. A's portfolio requirement is therefore below its per-position
#   requirement, and above the group's floor share of that requirement.
# - B's exposure matches nothing, so B's portfolio requirement equals its per-position requirement.
# - After BTC-USD moves by 2%, both reads follow the new marks.
# - Once A closes its ETH-USD leg, A's portfolio requirement equals its per-position requirement.
#
# ## Close-outs, in protocol version `V81` and later
#
# The genesis parameters hold a crypto group and a metals group. The metals group is XAU-USD with XAG-USD, which the
# scenario lists. The test checks the following:
#
# 1. A opens a BTC-USD/ETH-USD pair in alternating slices, and opens AAPL, which is in no group. B opens the BTC-USD
#    leg alone.
# 2. ETH-USD rises until A's equity is between the close-out level of its portfolio requirement and the close-out level
#    of its per-position requirement. A is not closed out.
# 3. The basis widens a little further, and A still holds. Then AAPL falls. A's close-out closes AAPL first, and then the
#    BTC-USD/ETH-USD pair together, with BTC-USD before ETH-USD. No leg closes alone.
# 4. E holds XAU-USD/XAG-USD, a group of two markets on one weekly calendar with no weekend margin. E holds the pair to
#    Friday's close, with equity above the close-out level of its portfolio requirement and below the full close-out
#    level of its per-position requirement. The metals keep no weekend gap, so nothing more is asked of E, and E holds
#    the pair past the close.
# 5. C's pair holds above its portfolio level. ETH-USD's quotes go stale, and BTC-USD falls below the level. ETH-USD
#    waits at its last mark, and BTC-USD closes alone.
# 6. D closes a pair with a close-all while D is below the level after the first entry. Both entries fill before any
#    close-out check, and neither is a close-out.
# 7. A higher residual shock is announced. A `SetParams` command before the notice time is rejected, and one after that
#    time applies. A lower shock, a shock past its limit and a changed loading are rejected at the announcement.
# 8. Both metals are relisted with a holiday added, in one command. A relisting of one member alone, with another
#    holiday, is rejected.
# 9. The public log replays to the same state, and a restart recovers the root that the replay reaches.
#
# On the clock, steps 5, 6 and 4 run in that order. The holders of the pairs trade on Tuesday, and the metals close on
# Friday.
#
# ## New risk and withdrawals, in protocol version `V84` and later
#
# The genesis holds one crypto group, BTC-USD with ETH-USD, at 2.5% bands, a residual shock of 0.05% and a floor share of
# 10%. The tier table has margin floors of 5% at tier 0 and 2% at tier 1. Tier 2 starts at $400k of counted volume. The
# test checks the following:
#
# 0. A earns tier 2 by volume.
# 1. A holds about $20,000. It opens a $1M BTC-USD/ETH-USD pair in alternating slices. Each slice leaves the book hedged.
#    Per-position margin would ask $50,000 for the pair.
# 2. B, at tier 0, is rejected when it opens a lone BTC-USD long at 20x, and opens one just below 20x. Its hedged pair
#    opens past 20x gross, and each band holds its tier's floor.
# 3. A withdraws up to its portfolio initial requirement, and is rejected when it asks for one dollar more.
# 4. A previews closing its winning BTC-USD leg alone. The preview is rejected for margin. The order is rejected in the
#    same way, and the close in the signed quote says the same. The selling side of the quote offers a partial close that
#    fits, and each step agrees with the preview of its own size. A close-all of both legs fills both legs.
# 5. A reopens half of the pair. ETH-USD's quotes go stale. An order that adds to BTC-USD is checked against the pair at
#    per-position margin and is rejected, as its preview says.
# 6. C is below its initial requirement and above its close-out level. C previews ETH-USD hedges between two signed
#    quote steps. A small hedge is rejected, and larger ones are admitted. A hedge that goes past the over-hedge is
#    rejected. Each result agrees with an order of the same size, and each step agrees with the preview of its own size.
# 7. A's stop on its BTC-USD leg is a close that an order could not make. It fills as BTC-USD falls through the stop.
#    A is above its close-out level, so A is not closed out.
# 8. The public log replays to the same state, and a restart recovers the root that the replay reaches.
#
# Step 6 runs before step 5 on the clock, so C's fall in BTC-USD finds A with no positions.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tests=(
  api::access_tests::portfolio_margin::dev_scenario_a_hedged_pair_reads_a_portfolio_requirement_below_its_bands
  api::access_tests::portfolio_margin::closeouts::dev_scenario_close_outs_read_the_portfolio_requirement
  api::access_tests::portfolio_margin::new_risk::dev_scenario_new_risk_and_withdrawals_read_the_portfolio_requirement
)
for test in "${tests[@]}"; do
  output=$(cargo test -p engine-node --lib --locked "$test" -- --exact 2>&1) || { echo "$output"; exit 1; }
  echo "$output"
  # A renamed or moved test would otherwise pass by running nothing.
  grep -q '^test result: ok. 1 passed' <<<"$output" || { echo "the dev scenario test $test did not run" >&2; exit 1; }
done
