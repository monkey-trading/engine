"""This module tests the holders' window under a cut notice."""

from coupon import notice


def test_a_holder_asking_as_the_vote_applies_is_paid_before_it_does():
    # The vote applies 7 days after it is logged. The change then waits for a cut notice of 28 days, so it takes effect on day 35.
    # A holder who asks on day 7 has a redemption due after the redemption notice of 28 days, which is also day 35.
    assert notice.request_window_days(28, 28) == 7


def test_the_window_grows_with_the_cut_notice_and_shrinks_with_the_redemption_notice():
    assert notice.request_window_days(56, 28) == 35
    assert notice.request_window_days(56, 28) > notice.request_window_days(42, 28)
    assert notice.request_window_days(56, 35) < notice.request_window_days(56, 28)


def test_the_cut_for_a_window_inverts_it():
    assert notice.cut_for_window(35, 28) == 56
    assert notice.request_window_days(notice.cut_for_window(21, 28), 28) == 21


def test_stakers_wait_the_vote_delay_and_the_cut_notice():
    assert notice.stretch_days(56) == 63
