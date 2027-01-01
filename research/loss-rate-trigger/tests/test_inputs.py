import sys

import pytest


@pytest.fixture
def isolated_imports():
    """Restores the import path and the imported modules after a test.

    While the cap study's flow loads, its `model` and `run` replace this study's names on the path. The fixture puts this
    study's names back."""
    from trigger import inputs  # noqa: F401  # puts the spread study on the path first, which stays there
    modules, path = set(sys.modules), list(sys.path)
    yield
    for name in [n for n in set(sys.modules) - modules if n.split(".")[0] != "numpy"]:
        del sys.modules[name]
    sys.path[:] = path


def test_accounts_post_margin_on_the_bands_less_the_discount(monkeypatch, isolated_imports):
    from trigger import inputs  # The import is not at module level, because it puts the spread study, which has a `run`, ahead of this study's `run` on the path.

    spec = {"margin_tiers": [{"up_to": "5000000", "bps": 50}, {"bps": 300}]}
    assert inputs.initial_bands(spec) == spec["margin_tiers"]
    monkeypatch.setattr(inputs, "DISCOUNT", 0.3)
    assert inputs.initial_bands(spec) == [{"up_to": "5000000", "bps": 35}, {"bps": 210}]


def test_a_discounted_flow_carries_more_notional_per_margin_on_every_market(monkeypatch, isolated_imports):
    from trigger import inputs

    base = inputs.cap_flow(target=False)
    from model.flow import schedule_key

    monkeypatch.setattr(inputs, "DISCOUNT", 0.3)
    symbols, bars, flow, mix, open_hours, specs = inputs.cap_flow(target=False)
    for spec in specs:
        old = base[2].leverage[("directional", "capped", schedule_key(spec["margin_tiers"]))]
        new = flow.leverage[("directional", "capped", schedule_key(inputs.initial_bands(spec)))]
        assert (new >= old - 1e-9).all() and (new > old).any(), spec["symbol"]
        assert new.max() <= 1e4 / inputs.initial_bands(spec)[0]["bps"] + 1e-9


def test_a_run_reads_the_markets_own_bands_for_close_outs_only_when_it_sets_a_discount(monkeypatch, isolated_imports):
    from trigger import inputs

    symbols, bars, flow, mix, open_hours, specs = inputs.cap_flow(target=False)
    default = inputs.market_flows(symbols[:1], flow, mix[:1], open_hours[:1], specs[:1], 1e8)
    assert default[symbols[0]].closeout_tiers is None  # This is the rule of the committed results, which is half the balance.
    monkeypatch.setattr(inputs, "DISCOUNT", 0.0)
    zero = inputs.market_flows(symbols[:1], flow, mix[:1], open_hours[:1], specs[:1], 1e8)[symbols[0]]
    assert zero.closeout_tiers == specs[0]["margin_tiers"] and zero.margin_tiers == specs[0]["margin_tiers"]
