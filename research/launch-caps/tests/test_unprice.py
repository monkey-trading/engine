"""This module tests the launch rules of the unpriced-pair measure.

The tests check each fill's spread at its stress level and the level that the engine sets at the repricing. They also
check the pair's payoff on paths that the tests build by hand."""

import numpy as np
import pytest

from caps import gaps, unprice
from caps.common import genesis

TERMS = unprice.stress_terms(genesis()["params"])
S1 = 2e-4  # BTC-USD's first band.
FEE = 0.09  # Tier 2's fee, which is the base of 10% less a discount of 10%.


def test_a_stress_level_multiplies_the_first_band_and_adds_its_minimum():
    assert TERMS["move_bps"] == (75, 200) and TERMS["window_s"] == 60 and TERMS["cooldown_s"] == 300
    assert float(unprice.level_spread(0, S1, TERMS)) == pytest.approx(2e-4)
    assert float(unprice.level_spread(1, S1, TERMS)) == pytest.approx(2e-4 + 2 * 2e-4)
    assert float(unprice.level_spread(2, S1, TERMS)) == pytest.approx(10e-4 + 4 * 2e-4)


@pytest.mark.parametrize("move, unpriced_s, level0, since0_s, level", [
    (0.025, 3.0, 0, 1000.0, 2),  # The spell is short, so the window reads the move of 250 basis points, and the level rises at once.
    (0.008, 30.0, 2, 400.0, 1),  # The move reads 80 basis points. Level 2 changed 400 seconds earlier, which is past its cooldown, so the level falls to 1.
    (0.008, 30.0, 2, 100.0, 2),  # The move is the same, but level 2 changed only 130 seconds earlier, so the level holds.
    (0.025, 120.0, 2, 50.0, 2),  # The spell is longer than the window, so the repricing reads no move. The change was 170 seconds earlier, so the level holds.
    (0.025, 300.0, 2, 0.0, 0),  # The market was unpriced for at least as long as the cooldown, so the level falls to 0.
])
def test_the_close_pays_the_level_the_engine_sets_at_the_repricing(move, unpriced_s, level0, since0_s, level):
    assert unprice.close_level(move, unpriced_s, level0, since0_s, TERMS) == level


def jump_path(rise: float, over_s: int, first: float = 0.0) -> np.ndarray:
    """Returns a one-second log path. The path is flat up to 100 seconds, and then rises by `first` at once.

    It then continues up to `rise` in a straight line over `over_s` seconds."""
    x = np.zeros(800)
    x[100:100 + over_s] = np.log1p(first) + (np.log1p(rise) - np.log1p(first)) * np.arange(0, over_s) / max(over_s - 1, 1)
    x[100 + over_s:] = np.log1p(rise)
    return x


def run(x, level0: int, since0: float, opens: str) -> dict:
    level, since = np.full(800, level0), np.full(800, since0)
    goal = unprice.MARGIN / (1 - FEE) + 0.003
    return unprice.causal_spells(x, 100, 1, 1.0, 300, 3, 5, unprice.TRIGGER, goal, FEE, S1, TERMS, level, since, opens)


def test_a_jump_past_the_balance_pays_the_pair_at_the_moves_level():
    # The price jumps by 2.5% in one second. The market is unpriced at once, and priced again 3 seconds later, past the
    # goal. Both legs close at level 2. The pair opens at the trigger's level 0, so each leg's opening fill pays the
    # level-0 spread and its closing fill pays the level-2 spread.
    out = run(jump_path(0.025, 1, first=0.025), 0, 1000.0, "trigger")
    s_close = float(unprice.level_spread(2, S1, TERMS))
    winner, _ = gaps.leg_results(0.025, S1, s_close, unprice.MARGIN, FEE, 0.0)
    loser, bad = gaps.leg_results(-0.025, S1, s_close, unprice.MARGIN, FEE, 0.0)
    assert (out["spells"], out["closing_levels"]) == (1, [0, 0, 1])
    assert out["payoff"] == pytest.approx(float(winner + loser), rel=1e-6)
    assert winner == pytest.approx((0.025 - S1 - s_close) * (1 - FEE))
    assert loser == pytest.approx(-(unprice.MARGIN + S1)) and bad > 0


def test_a_spell_past_the_window_and_the_cooldown_closes_at_level_0():
    # The venues jump by 0.5%, which is the trigger. The move then takes about 80 seconds more to reach the goal, so
    # the repricing reads no move. A level 2 that was set 250 seconds before the spell has passed its cooldown, so the
    # closes pay the first band alone. A level 2 that was set 50 seconds before the spell holds. A standing pair that
    # opens at level 0 pays lower spreads than a pair that opens at level 2, so its payoff is higher.
    x = jump_path(0.05, 400, first=0.005)
    fresh = run(x, 2, 250.0, "trigger")
    held = run(x, 2, 50.0, "trigger")
    standing = run(x, 2, 250.0, "standing")
    assert 60 < fresh["unpriced_s"] < 250
    assert fresh["closing_levels"] == [1, 0, 0] and held["closing_levels"] == [0, 0, 1]
    assert fresh["payoff"] > held["payoff"]
    assert standing["payoff"] > fresh["payoff"]


def test_a_spell_counts_its_move_from_no_earlier_than_the_last_repricing():
    # The venues jump by 2.5% at 100 seconds, and the rule fires at 100 seconds and at 101 seconds. The first spell
    # prices again at once, past the goal. The second spell starts from that repricing, so its move is nothing, and its
    # pair pays only the spreads of its four fills. Counting from 3 seconds before the second spell would have paid the
    # jump twice (`store_quotes` in `marks.rs`).
    x = jump_path(0.025, 1, first=0.025)
    level, since = np.zeros(800, dtype=int), np.full(800, 1000.0)
    goal = unprice.MARGIN / (1 - FEE) + 0.003
    one = unprice.causal_spells(x, 100, 1, 1.0, 300, 3, 5, unprice.TRIGGER, goal, FEE, S1, TERMS, level, since)
    two = unprice.causal_spells(x, 100, 2, 1.0, 300, 3, 5, unprice.TRIGGER, goal, FEE, S1, TERMS, level, since)
    assert two["spells"] == 2
    assert two["payoff"] == pytest.approx(one["payoff"] - 4 * S1, rel=1e-9)


def test_closes_at_the_moves_level_ignore_the_window():
    # A move reaches the goal, which is about 1.4%, 80 seconds after the trigger. The engine reads no move at the
    # repricing, and the level, which was set 250 seconds before, falls to 0. The convention of the loss-rate trigger
    # study closes at the level that the move of 1.4% reads as, which is 1.
    x = jump_path(0.05, 400, first=0.005)
    goal = unprice.MARGIN / (1 - FEE) + 0.003
    level, since = np.full(800, 2), np.full(800, 250.0)
    engine = unprice.causal_spells(x, 100, 1, 1.0, 300, 3, 5, unprice.TRIGGER, goal, FEE, S1, TERMS, level, since, "trigger", "engine")
    move = unprice.causal_spells(x, 100, 1, 1.0, 300, 3, 5, unprice.TRIGGER, goal, FEE, S1, TERMS, level, since, "trigger", "move")
    assert engine["closing_levels"] == [1, 0, 0] and move["closing_levels"] == [0, 1, 0]
    assert engine["payoff"] > move["payoff"]
