"""Tests the price models of `execution.py` for protocol versions `V17` and `V52`.

The tests check each charge against a hand calculation. They separate the charge for closing from the market's move
and from the impact of opening. They also check that each model agrees with the engine's `Engine::apply` fills in
the shared vectors of `fixtures/`.
"""

import importlib.util
import json
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("execution", Path(__file__).resolve().parents[1] / "execution.py")
EXEC = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(EXEC)
raw = EXEC.raw


class ExecutionTests(unittest.TestCase):
    def test_units_refuse_nonfinite_and_sub_atom_inputs(self):
        self.assertEqual(raw("0.000000001"), 1)
        for value in ("NaN", "Infinity", "0.0000000001"):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "nine decimal"):
                raw(value)

    def price(self, **changes):
        """Returns the `V17` adjustment of a sale of 5 from a long of 10 at 100, with `changes` to the arguments."""
        arguments = dict(mid=raw("100"), current=raw("10"), quantity=raw("5"), buy=False,
                         tiers=[(None, 100)], minimum_bps=10, toxicity_bps=3)
        return EXEC.adjustment(**(arguments | changes))

    def test_pure_close_has_no_size_spread_even_with_expensive_tiers(self):
        self.assertEqual(self.price()["price_raw"], raw("99.87"))
        self.assertEqual(self.price()["reported_spread_bps"], 13)

    def test_liquidation_waives_toxicity(self):
        self.assertEqual(self.price(liquidation=True)["price_raw"], raw("99.9"))

    def test_reversal_applies_size_only_to_new_side_then_divides_by_entire_fill(self):
        # The order sells 15 from a long of 10. The five new units cost 5 * $100 * 1%, spread over the 15 units and
        # rounded up.
        result = self.price(quantity=raw("15"), minimum_bps=0, toxicity_bps=0)
        self.assertEqual(result["adjustment_raw"], 333_333_334)

    def test_reduce_only_clamps_quantity_before_size_calculation(self):
        result = self.price(quantity=raw("15"), reduce_only=True)
        self.assertEqual(result["quantity_raw"], raw("10"))
        self.assertEqual(result["adjustment_raw"], raw("0.13"))
        with self.assertRaisesRegex(ValueError, "does not reduce"):
            self.price(reduce_only=True, buy=True)

    def test_sub_basis_point_price_rounding_is_not_visible_in_integer_bps(self):
        result = self.price(mid=333, minimum_bps=1, toxicity_bps=0)
        self.assertEqual(result["adjustment_raw"], 1)
        self.assertEqual(result["reported_spread_bps"], 30)
        self.assertGreater(result["adjustment_raw"] * 10_000, 333 * result["reported_spread_bps"])

    def test_precision_floor_sell_and_buy_and_unfillable_charge(self):
        self.assertEqual(self.price(mid=1, minimum_bps=1, toxicity_bps=0)["price_raw"], 1)
        self.assertEqual(self.price(mid=1, current=-raw("10"), buy=True,
                                   minimum_bps=1, toxicity_bps=0)["price_raw"], 2)
        with self.assertRaisesRegex(ValueError, "reaches the price"):
            self.price(minimum_bps=10_000)

    def test_eur_and_jpy_conversion_direction_and_rounded_inverse(self):
        self.assertEqual(EXEC.convert(raw("100"), "EUR", raw("1.25"), True, True), raw("125"))
        self.assertEqual(EXEC.convert(raw("100"), "JPY", raw("125"), True, True), raw("0.8"))
        self.assertEqual(EXEC.convert(1, "EUR", raw("3"), False, True), 1)
        with self.assertRaisesRegex(ValueError, "positive FX"):
            EXEC.convert(raw("100"), "JPY", None, True, True)

    def test_staircase_rounds_each_band_before_summing(self):
        self.assertEqual(EXEC.staircase([(1, 1), (None, 1)], 0, 2, True), 2)
        self.assertEqual(EXEC.staircase([(1, 1), (None, 1)], 0, 2, False), 0)

    def test_model_matches_shared_engine_apply_vectors(self):
        path = Path(__file__).resolve().parents[1] / "fixtures/engine-v17.json"
        for vector in json.loads(path.read_text()):
            with self.subTest(name=vector["name"]):
                arguments = {key: value for key, value in vector.items()
                             if key not in ("name", "opening_mid", "deposit") and not key.startswith("expected_")}
                for key in ("mid", "current", "quantity"):
                    arguments[key] = raw(arguments[key])
                arguments["fx"] = None if arguments["fx"] is None else raw(arguments["fx"])
                arguments["tiers"] = [(None if high is None else raw(high), bps)
                                      for high, bps in arguments["tiers"]]
                result = EXEC.adjustment(**arguments)
                self.assertEqual(result["price_raw"], vector["expected_price_raw"])
                self.assertEqual(result["quantity_raw"], vector["expected_quantity_raw"])
                self.assertEqual(result["reported_spread_bps"], vector["expected_spread_bps"])


class V52Tests(unittest.TestCase):
    """Tests the `V52` model, in which the closing slice also pays through the bands, in tenths of a bp.

    A pure close is clamped to its ceiling before the check that the spread stays under the price.
    """

    BANDS = [(raw("1000"), 15), (raw("3000"), 37), (None, 120)]

    def price(self, **changes):
        """Returns the `V52` adjustment of a sale of 10 from a long of 50 at 100, with `changes` to the arguments."""
        arguments = dict(mid=raw("100"), current=raw("50"), quantity=raw("10"), buy=False, tiers=self.BANDS,
                         minimum_bps=0, toxicity_bps=0, ceiling_bps=9_999)
        return EXEC.adjustment_v52(**(arguments | changes))

    def test_closing_slice_pays_each_band_it_closes_through(self):
        # The order sells 25 of 50 units at $100, so it closes from $5,000 down to $2,500 of notional. It pays $2,000
        # at 12 bps and $500 at 3.7 bps, which is $2.585 over 25 units.
        self.assertEqual(self.price(quantity=raw("25"))["adjustment_raw"], raw("0.1034"))
        # The order sells 5 of 8 units at $100, so it closes from $800 down to $300 of notional, inside the first
        # band. It pays $500 at 1.5 bps over 5 units.
        self.assertEqual(self.price(current=raw("8"), quantity=raw("5"))["adjustment_raw"], raw("0.015"))

    def test_tenths_round_each_band_upwards(self):
        self.assertEqual(EXEC.staircase_tenths([(1, 1), (None, 1)], 0, 2, True), 2)
        self.assertEqual(EXEC.staircase_tenths([(None, 15)], 0, raw("1"), True), 150_000)
        self.assertEqual(EXEC.staircase_tenths([(None, 15)], 0, raw("1"), False), 150_000)
        self.assertEqual(EXEC.staircase_tenths([(None, 1)], 0, 99_999, True), 1)
        self.assertEqual(EXEC.staircase_tenths([(None, 1)], 0, 99_999, False), 0)

    def test_multiplier_applies_once_to_the_summed_slices(self):
        # The order sells 25 from a long of 10, at a multiplier of 4x. Closing $1,000 costs $0.15, and opening
        # $1,500 costs $0.335. The multiplier applies to their sum of $0.485, which is $1.94. Over 25 units that is
        # $0.0776, in addition to the 13 bps of the stress minimum and the add-on.
        result = self.price(current=raw("10"), quantity=raw("25"), minimum_bps=10, toxicity_bps=3,
                            multiplier_bps=40_000, ceiling_bps=30)
        self.assertEqual(result["adjustment_raw"], raw("0.2076"))
        self.assertEqual(EXEC.closing(raw("10"), -raw("25")), (0, raw("10")))
        self.assertEqual(EXEC.closing(raw("10"), raw("5")), (0, 0))
        self.assertEqual(EXEC.closing(-raw("10"), raw("4")), (raw("6"), raw("10")))

    def test_liquidation_waives_toxicity_but_pays_the_size_spread(self):
        result = self.price(current=raw("10"), quantity=raw("10"), minimum_bps=10, toxicity_bps=3,
                            multiplier_bps=40_000, liquidation=True)
        self.assertEqual(result["adjustment_raw"], raw("0.16"))

    def test_pure_close_clamps_to_its_ceiling_before_the_price_check(self):
        # With no ceiling, the close costs three times the price ($1,200 a unit against $400), so the order fails. The ceiling clamps the charge to
        # its exact bound, which is the index times the ceiling in bps over 10,000, rounded down to a raw unit.
        steep = [(raw("1000"), 10), (None, 100_000)]
        arguments = dict(mid=raw("400"), current=raw("10"), quantity=raw("10"), tiers=steep, minimum_bps=10,
                         toxicity_bps=3, multiplier_bps=40_000)
        with self.assertRaisesRegex(ValueError, "reaches the price"):
            self.price(**arguments, ceiling_bps=None)
        self.assertEqual(self.price(**arguments, ceiling_bps=30)["price_raw"], raw("398.8"))
        self.assertEqual(self.price(mid=raw("99.987654321"), current=-raw("50"), quantity=raw("50"), buy=True,
                                    minimum_bps=10, toxicity_bps=3, multiplier_bps=40_000,
                                    ceiling_bps=25)["adjustment_raw"], 99_987_654_321 * 25 // 10_000)

    def test_reversal_over_its_ceiling_is_refused_even_when_it_reaches_the_price(self):
        arguments = dict(current=raw("10"), quantity=raw("40"), minimum_bps=10, toxicity_bps=3,
                         multiplier_bps=40_000)
        self.assertEqual(self.price(**arguments, ceiling_bps=None)["reported_spread_bps"], 23)
        with self.assertRaises(EXEC.CeilingRefusal):
            self.price(**arguments, ceiling_bps=20)
        with self.assertRaises(EXEC.CeilingRefusal):
            self.price(current=raw("10"), quantity=raw("30"), tiers=[(raw("1000"), 10), (None, 100_000)],
                       multiplier_bps=40_000, ceiling_bps=30)

    def test_an_add_pays_only_its_growing_slice_and_no_ceiling_bounds_it(self):
        result = self.price(current=raw("10"), quantity=raw("25"), buy=True, minimum_bps=10, toxicity_bps=3,
                            multiplier_bps=40_000, ceiling_bps=20)
        self.assertEqual(result["adjustment_raw"], raw("0.3444"))

    def test_model_matches_shared_engine_apply_vectors(self):
        path = Path(__file__).resolve().parents[1] / "fixtures/engine-v52.json"
        vectors = json.loads(path.read_text())
        self.assertEqual(len(vectors), 26)
        for vector in vectors:
            with self.subTest(name=vector["name"]):
                arguments = {key: vector[key] for key in (
                    "buy", "minimum_bps", "toxicity_bps", "multiplier_bps", "ceiling_bps", "reduce_only",
                    "liquidation", "currency")}
                arguments |= {key: raw(vector[key]) for key in ("mid", "current", "quantity")}
                arguments["fx"] = None if vector["fx"] is None else raw(vector["fx"])
                arguments["tiers"] = [(None if high is None else raw(high), rate)
                                      for high, rate in vector["tiers_tenth_bps"]]
                if vector.get("expected_refusal"):
                    self.assertEqual(vector["expected_refusal"], "close_spread_ceiling")
                    with self.assertRaises(EXEC.CeilingRefusal):
                        EXEC.adjustment_v52(**arguments)
                    continue
                result = EXEC.adjustment_v52(**arguments)
                self.assertEqual(result["price_raw"], vector["expected_price_raw"])
                self.assertEqual(result["quantity_raw"], vector["expected_quantity_raw"])
                self.assertEqual(result["reported_spread_bps"], vector["expected_spread_bps"])


if __name__ == "__main__":
    unittest.main()
