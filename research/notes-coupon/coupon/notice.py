"""This module computes the cut notice, which is how long a holder has to leave before a change that is worse for holders applies.

A change is worse for holders when it lowers the coupon or a boost, raises k, lengthens the redemption notice or
shortens the cut notice. Such a change passes a vote and is logged. It is applied `VOTE_DELAY_DAYS` later
(`ApplyProposal`). The change then waits for `cut_notice` more. It applies no earlier than the day on which the last queued
redemption is due (`crates/core/src/notes/terms.rs`).

A redemption is due its notice after the holder asks for it. A holder who is to be paid before the change applies must
therefore ask no later than `VOTE_DELAY_DAYS + cut_notice - redemption_notice` days after the vote is logged. This is the
holder's window to notice the change and act.

This module does not read any engine state. The functions take the notices as arguments."""

VOTE_DELAY_DAYS = 7  # A passed normal change applies seven days after it is logged.


def request_window_days(cut_days: float, redemption_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """Returns the number of days after a vote is logged by which a holder must ask to redeem, in order to be paid before the change applies."""
    return vote_delay_days + cut_days - redemption_days


def cut_for_window(window_days: float, redemption_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """Returns the cut notice in days that gives holders `window_days` to ask to redeem."""
    return window_days + redemption_days - vote_delay_days


def stretch_days(cut_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """Returns the number of days from the vote being logged to the change applying.

    The stakers' coupon runs on for this time after the stakers decide to cut it."""
    return vote_delay_days + cut_days
