from datetime import date, datetime

from gstops import common, rolls


def listed(symbol):
    market = next(m for m in common.launch_markets() if m["symbol"] == symbol)
    return {datetime.fromisoformat(c["from"].replace("Z", "+00:00")) for c in market["contracts"]}


def test_every_roll_the_genesis_lists_is_a_roll_the_rules_give():
    for symbol, kind in common.FUTURES.items():
        assert listed(symbol) <= set(rolls.roll_times(kind, range(2025, 2031))), symbol


def test_index_rolls_eight_days_before_the_third_friday():
    assert date(2026, 9, 10) in rolls.roll_days("index", range(2026, 2027))
    assert date(2026, 9, 3) in rolls.roll_days("index_yen", range(2026, 2027))


def test_business_days_skip_weekends_and_holidays():
    assert rolls.shift_business(date(2026, 12, 28), -2) == date(2026, 12, 23)  # Christmas observed on Friday the 25th
    assert rolls.shift_business(date(2026, 4, 6), -1) == date(2026, 4, 2)      # Good Friday, April 3, is a holiday
    assert not rolls.is_business_day(date(2026, 7, 3))                          # July 4 on a Saturday is observed on Friday


def test_wti_last_trade_counts_back_one_more_day_when_the_25th_is_not_a_business_day():
    assert rolls.last_trade(2026, 11) == date(2026, 10, 20)  # October 25, 2026 is a Sunday
    assert rolls.last_trade(2026, 9) == date(2026, 8, 20)    # August 25, 2026 is a Tuesday: 3 business days before


def test_roll_window_runs_from_the_roll_through_the_artefact_end():
    days = [date(2026, 9, 10)]
    assert rolls.in_roll_window("index", date(2026, 9, 10), days)
    assert rolls.in_roll_window("index", date(2026, 9, 18), days)
    assert not rolls.in_roll_window("index", date(2026, 9, 9), days)
    assert not rolls.in_roll_window("index", date(2026, 9, 19), days)
