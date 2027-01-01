"""This module holds what every stage needs: the hourly bars, the genesis specifications and the study's standard.

`Ctx` holds the hourly bars, the specifications of the genesis markets, the tail quantile `q`, the horizon `h`
in seconds, and the close-out level. The quantile, the horizon and the level are the standard. `make` builds a
`Ctx`. `params_from` builds the grid parameters from the contents of `results/groups.json`, which the `groups`
stage writes.
"""

from dataclasses import dataclass

from pm import horizon, model
from pm.common import CANDIDATES
from pm.hourly import Hourly

QUANTILE = 0.995  # The quantile of the absolute move that a shock covers.
HORIZON_S = 60  # The length of the fast-move window, in seconds. The engine calls it `stress_move_window_ms`.
LEVEL = 0.5  # The close-out level at launch, as a share of the requirement.
# The margin floor of each volume tier, as a rate. Tier 3 uses the floor of tier 2. The launch genesis names no
# positive `margin_floor_bps` for any tier. These floors are the study's own assumption.
TIER_FLOORS = {0: 0.05, 1: 0.02, 2: 0.0}
SEED = 914  # The seed of the random generators that choose books and start hours.


@dataclass
class Ctx:
    hr: Hourly
    specs: dict
    q: float = QUANTILE
    h: float = HORIZON_S
    level: float = LEVEL

    @property
    def scale(self) -> float:
        """Returns the ratio that takes a one-hour quantile to the horizon. Each read recomputes it from the grids."""
        return horizon.ratio(horizon.table(), self.h, self.q)


def make() -> Ctx:
    """Returns a context that reads the hourly bars and the genesis specifications."""
    return Ctx(Hourly(), model.load_specs())


def params_from(groups_json: dict, phi: float | None = None, kept_only: bool = True) -> model.Params:
    """Returns the grid parameters of the groups in `groups_json`.

    The function skips groups that the `groups` stage dropped, unless `kept_only` is false. A `phi` replaces every
    group's floor share. The weekend shocks and the close-out level come from `groups_json`.
    """
    gs = []
    for name, g in groups_json["groups"].items():
        if kept_only and not g["kept"]:
            continue
        w = g.get("weekend", {})
        gs.append(model.Group(name, g["members"], g["beta"], 0.0, g["rho"], g["phi"], 0.0, w.get("rho", {})))
    return model.Params(gs, phi, groups_json.get("level", LEVEL))


__all__ = ["CANDIDATES", "Ctx", "make", "params_from"]
