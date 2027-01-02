"""What the operator risks by an attack: its share of distributions, its self-bond, and the time until it is removed.

The attack models measure what an attack takes. This module gives what the operator stands to lose
against that: the income of its seat, and the number of days that it can keep attacking once someone acts. The
module does not measure any attack. `model/report.py` combines these figures with the attack models' results.

The house's honest income at launch flow is the mean USDC that the cap calibration study distributes over 90
days. It is the `retained` stage of `research/cap-calibration`, at the recommended liquidity floor of about $107
million and the planned crypto margin bands. `honest_distributions_per_day` reads that mean from the study's
results and divides it by 90. For ten times the flow, `model/report.py` multiplies the daily figure by ten,
because the study's own flow sensitivities change only the cloned markets and so cannot give that figure.

In protocol version `V47` and later, while operator rotation is on, the operator in effect is paid
`OPERATOR_SHARE` of each distribution, one fifth.

Who bears an extraction:
- The operator's own trades win from the house. Latency arbitrage, the held sync, unpriced pairs and altered
  quotes are such attacks. Every dollar that they take comes out of what stakers and the operator are later
  distributed. The operator therefore keeps `(1 - share) * (1 - stake)` of it. Here `stake` is the operator's
  share of the staked MONKEY.
- Skimming clients, and censoring their closes, take money from clients and pay it to the house. The operator
  receives `share + (1 - share) * stake` of it, and the stakers receive the rest.

Removal is measured in days. The count is the days that the operator keeps operating after stakers, or
governance, start to act on what it is doing. The cases are:
- Under the current rules, the vote counts at the next election close. Election epochs are 14 days long, so the
  close is 7 days away on average. The election takes effect 7 days plus the 1-day finality margin after the
  close. The study also assumes that an operator inside its first 90 days cannot be voted out until they end.
  `OperatorRegistry._winner` applies no minimum term. That second case is therefore longer than the contract
  gives.
- The guardian can retire the signer at once, after which the vault accepts no checkpoint. Once the 3-day
  liveness timeout has passed, anyone can promote a standby. The standby resumes from the last checkpoint that
  the vault accepted and drops everything after it. What the operator took before the guardian acted stands.
  The operating days are therefore the guardian's reaction time, taken as six hours. The commands of every
  client during the three days of the timeout are also dropped.
- The timelock, with its delay of 3 days, can turn rotation off and install a fallback operator.
- Under daily rotation, the operator role moves every day at 22:30 UTC, by a stake-weighted draw. A member whose
  `weight` is a share of the rotation's stake therefore runs that share of the days. Its seat is worth that share
  of the operator income. On a day that it runs, it can take a whole day of any attack, and the next operator
  ends the attack.

The self-bond is 0.1% of MONKEY's maximum supply, and it is locked. The study treats it as never slashed, so the
bond deters only through what MONKEY loses in price once the extraction is known. The contracts can slash a bond
through `Staking.slashBond`, for a fault that `FaultProof` proves. That needs a dispute contract of the vault that
the registry follows, and the study assumes that none applies.
"""

import csv
from dataclasses import dataclass
from pathlib import Path

# The directory of the cap calibration study's results, which holds `retained_nav.csv`.
CAP_RESULTS = Path(__file__).resolve().parents[2] / "cap-calibration" / "results"
# The operator's share of each distribution.
OPERATOR_SHARE = 0.20
# The length of an election epoch in days, as `[registry.parameters]` sets it in
# `ops/runbooks/production-deployment.toml`.
EPOCH_DAYS = 14
# The seven days of notice plus the one day of finality margin between an election's close and its effect.
NOTICE_DAYS = 7 + 1
# The days after its election during which the study assumes that an operator cannot be voted out.
MIN_TERM_DAYS = 90
# The timelock's delay in days.
TIMELOCK_DAYS = 3
# The recommended liquidity floor in USDC at which the cap calibration study's `retained` stage is read.
RETAINED_FLOOR = 107_374_182.4


def honest_distributions_per_day(results: Path = CAP_RESULTS) -> float:
    """Returns the mean USDC distributed a day at launch flow, at the recommended floor. The function reads the
    cap calibration study's baseline row for 37 markets at `RETAINED_FLOOR`, whose `distributed_mean` is the mean over
    90 days. Raises `ValueError` when `results` has no such row."""
    with (results / "retained_nav.csv").open() as fh:
        for row in csv.DictReader(fh):
            if row["variant"] == "baseline" and row["markets"] == "37" and abs(float(row["floor"]) - RETAINED_FLOOR) < 1:
                return float(row["distributed_mean"]) / 90
    raise ValueError("no baseline row at the retained floor")


# The days that the guardian takes to react, six hours.
GUARDIAN_DAYS = 0.25


@dataclass
class Removal:
    """One way in which an operator is removed, with the days that it keeps operating and the income it loses."""

    name: str
    operating_days: float  # The average days that the operator keeps operating once someone acts on it.
    seat_share: float = 1.0  # The share of the operator income that the removal forfeits.


def removals() -> list[Removal]:
    """Returns the removals that the study compares. The daily rotation rows are one day long, at a 1%, 5% and
    25% share of the rotation's stake."""
    return [
        Removal("current rules, past the minimum term", EPOCH_DAYS / 2 + NOTICE_DAYS),
        Removal("current rules, just elected", MIN_TERM_DAYS + NOTICE_DAYS),
        Removal("timelock installs a fallback", TIMELOCK_DAYS),
        Removal("guardian retires the signer within 6 h", GUARDIAN_DAYS),
        *(Removal(f"daily rotation, one day, {w:.0%} of the stake", 1.0, w) for w in (0.01, 0.05, 0.25)),
    ]


def own_keep(stake: float, share: float = OPERATOR_SHARE) -> float:
    """Returns the share of an extraction from the house that the operator keeps, given its share `stake` of the
    staked MONKEY."""
    return (1 - share) * (1 - stake)


def house_keep(stake: float, share: float = OPERATOR_SHARE) -> float:
    """Returns the share of a take from clients that the operator receives, given its share `stake` of the staked
    MONKEY."""
    return share + (1 - share) * stake


def seat_value(distributions_per_day: float, weight: float, years: float, share: float = OPERATOR_SHARE) -> float:
    """Returns the operator income in USDC that a removal forfeits: `years` of the operator's share of
    `distributions_per_day`, on the fraction `weight` of the days."""
    return share * distributions_per_day * weight * 365 * years


def breakeven_take_per_day(seat: float, removal: Removal) -> float:
    """Returns the take per operating day above which an extraction pays, even if someone acts on it at once. It is
    the value of the seat `seat` that the removal forfeits, divided by the days that the operator still operates."""
    return seat / removal.operating_days
