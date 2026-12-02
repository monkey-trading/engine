"""The cut notice: how long a holder has to leave before a change that is worse for it applies.

A change worse for holders (a lower coupon or boost, a higher k, a longer redemption notice or a shorter
cut notice) passes a vote, is logged, and applies `VOTE_DELAY_DAYS` later (`ApplyProposal`). It then waits
`cut_notice` more, and no less than the last queued redemption is due (`crates/core/src/notes/terms.rs`).
A redemption is due its notice after it is asked for. A holder who is to be paid before the change applies
must therefore ask no later than `VOTE_DELAY_DAYS + cut_notice - redemption_notice` days after the vote is
logged: that is the holder's window to notice and act.
"""

VOTE_DELAY_DAYS = 7  # a passed normal change applies seven days after it is logged


def request_window_days(cut_days: float, redemption_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """Days after a vote is logged by which a holder must ask to redeem to be paid before it applies."""
    return vote_delay_days + cut_days - redemption_days


def cut_for_window(window_days: float, redemption_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """The cut notice that gives holders `window_days` to ask."""
    return window_days + redemption_days - vote_delay_days


def stretch_days(cut_days: float, vote_delay_days: float = VOTE_DELAY_DAYS) -> float:
    """Days from the vote being logged to the change applying: what the stakers' coupon runs on after they
    decide to cut it."""
    return vote_delay_days + cut_days
