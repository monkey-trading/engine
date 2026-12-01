"""Known-answer vectors for the fixed-point maths, over the domain the surface bounds imply."""

import json

import numpy as np

from opts import mathref as ref


def domain(sigma_lo: float, sigma_hi: float, tenor_max_days: float, listing_sd: float):
    """The ranges the maths is called over, from the surface bounds.

    sigma is a volatility as a fraction. A quote's standard deviation s = sigma sqrt(T) ranges from one
    minute at the floor to the longest tenor at the ceiling. A listed strike lies within `listing_sd`
    of its own forward when listed, and the spot can then move by anything the house keeps quoting
    through, so the CDF's argument is taken to 40, far past where it is zero at nine decimals.
    """
    t_min, t_max = 1.0 / ref.YEAR_MIN, tenor_max_days / 365.0
    return {"sigma_lo": sigma_lo, "sigma_hi": sigma_hi, "t_min_years": t_min, "t_max_years": t_max,
            "s_min": sigma_lo * t_min**0.5, "s_max": sigma_hi * t_max**0.5, "listing_sd": listing_sd,
            "ncdf_arg": 40.0, "exp_arg": [-30.0, 30.0], "ln_arg": [1e-3, 1e3]}


def grid(lo, hi, n):
    return [float(x) for x in np.linspace(lo, hi, n)]


def entry(**kw):
    return kw


def build(dom: dict) -> dict:
    out = {"reference": "mpmath 1.3.0 at 60 digits: exp, log, erfc; Black-Scholes on a unit forward at rate zero",
           "units": "decimal strings to 18 places and the same value in 1e-9 units, round half even",
           "domain": dom, "exp": [], "ln": [], "ncdf": [], "call": [], "put": []}
    xs = sorted(set(grid(*dom["exp_arg"], 241) + [0.0, 1.0, -1.0, 1e-9, -1e-9, 0.5, -0.5, 2.302585093, -20.723265837]))
    for x in xs:
        v = ref.exp(repr(x))
        out["exp"].append({"x": repr(x), "y": ref.dec(v), "raw": ref.raw9(v)})
    lns = sorted(set(10 ** p for p in np.linspace(np.log10(dom["ln_arg"][0]), np.log10(dom["ln_arg"][1]), 181)) | {1.0, 2.0, 0.5, 1.000000001, 0.999999999, 10.0, 1e-9})
    for x in lns:
        v = ref.ln(repr(float(x)))
        out["ln"].append({"x": repr(float(x)), "y": ref.dec(v), "raw": ref.raw9(v)})
    ds = sorted(set(grid(-10, 10, 401) + grid(-dom["ncdf_arg"], dom["ncdf_arg"], 81) + [0.0, 1e-9, -1e-9, -6.0, 6.0, -8.0, 8.0]))
    for d in ds:
        v = ref.ncdf(repr(d))
        out["ncdf"].append({"x": repr(d), "y": ref.dec(v), "raw": ref.raw9(v)})
    sig = grid(dom["sigma_lo"], dom["sigma_hi"], 6)
    tens = [dom["t_min_years"], 60 / ref.YEAR_MIN, 1 / 365 / 24, 1 / 365, 7 / 365, 30 / 365, dom["t_max_years"]]
    for s in sig:
        for t in tens:
            width = s * t**0.5
            for m in (-4, -3, -2, -1, -0.5, -0.1, 0, 0.1, 0.5, 1, 2, 3, 4, 12, -12):
                k = float(np.exp(m * width))
                if not (1e-3 <= k <= 1e3):
                    continue
                kv = repr(k)
                rec = {"strike": kv, "sigma": repr(s), "t_years": repr(t)}
                c, p = ref.call(kv, repr(s), repr(t)), ref.put(kv, repr(s), repr(t))
                out["call"].append(rec | {"y": ref.dec(c), "raw": ref.raw9(c)})
                out["put"].append(rec | {"y": ref.dec(p), "raw": ref.raw9(p)})
    return out


def write(path, vec):
    path.write_text(json.dumps(vec, indent=0, separators=(",", ":")) + "\n")


TARGETS = {"exp": None, "ln": None, "ncdf": 1e-7, "call": 1e-9, "put": 1e-9}


def score(vec: dict, impl: dict) -> dict:
    """Worst absolute error of candidate implementations against the vectors, as floats.

    `impl` maps a function name to a callable on floats: exp(x), ln(x), ncdf(d), call(strike, sigma, t_years)
    and put(...), each returning a float (a fixed-point implementation converts its raw result). Returns
    {name: (worst error, the input it came at)} for the names given.
    """
    out = {}
    for name, fn in impl.items():
        worst = (0.0, None)
        for e in vec[name]:
            args = [float(e[k]) for k in (("x",) if "x" in e else ("strike", "sigma", "t_years"))]
            err = abs(fn(*args) - float(e["y"]))
            if err > worst[0]:
                worst = (err, args)
        out[name] = worst
    return out
