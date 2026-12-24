<!-- prose-check -->
# Benchmark rate cap

This study asks whether the trading server's cap on the daily move of a benchmark interest rate
would ever have rejected a rate that a publisher actually published. Across the whole published
daily history of the five benchmarks used at launch, the cap rejects 185 rates.

All of the rejected rates are rates of AONIA, the Australian dollar benchmark, published between
1976 and 10 June 1988. The cap rejects no rate of the other four benchmarks, and no rate of AONIA
published after 10 June 1988.

The daily rollover is the time each day at which financing is charged. A position held open at the
rollover pays or receives financing at a benchmark interest rate. The operator runs the trading
server. The operator signs each day's rate and sends it to the engine, the part of the trading
server that applies the trading rules.

The engine rejects a signed rate that moves more than 300 basis points (bps) a day from the last
rate that it applied. That limit of 300 bps a day is the cap. One basis point is one hundredth of
one percent.

The launch benchmarks are the five rates that set the financing of positions when the trading
server launches. They are the following:

- SOFR, the Secured Overnight Financing Rate, in US dollars;
- €STR, the euro short-term rate, in euros;
- SONIA, the Sterling Overnight Index Average, in pounds sterling;
- AONIA, the AUD Overnight Index Average, in Australian dollars;
- TONA, the Tokyo Overnight Average Rate, in Japanese yen.

## Results

| Benchmark | Observations | From | To | Rejected | Closest move after 10 June 1988 |
| --- | ---: | --- | --- | ---: | --- |
| SOFR | 2,144 | 2018-04-02 | 2026-10-30 | 0 | 2019-09-16 2.43% to 2019-09-17 5.25%: 282 bps of 300 |
| €STR | 1,815 | 2019-10-01 | 2026-10-30 | 0 | 2022-09-13 -0.083% to 2022-09-14 0.662%: 74.5 bps of 300 |
| SONIA | 7,537 | 1997-01-02 | 2026-10-29 | 0 | 1998-12-23 7.109% to 1998-12-24 4.9611%: 214.79 bps of 300 |
| AONIA | 12,813 | 1976-04-07 | 2026-10-30 | 185 | 1988-06-15 12.875% to 1988-06-16 14.75%: 187.5 bps of 300 |
| TONA | 7,064 | 1998-01-05 | 2026-10-29 | 0 | 1998-03-30 0.39% to 1998-03-31 0.7%: 31 bps of 300 |

Since 10 June 1988, the closest any benchmark has come to the cap is SOFR on 17 September 2019. That
day, rates in the US repo market spiked. The repo market is the market for short-term loans secured
by securities. SOFR measures the cost of overnight loans secured by US Treasury securities. SOFR
rose 282 bps that day, which is 94% of the cap, and fell 270 bps the next day.

The 185 rejected AONIA rates fall in these years:

| Year | 1976 | 1977 | 1978 | 1979 | 1980 | 1981 | 1982 | 1983 | 1984 | 1985 | 1986 | 1987 | 1988 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Rejected | 7 | 18 | 13 | 12 | 29 | 11 | 19 | 59 | 8 | 6 | 1 | 1 | 1 |

Among the rejected rates, the largest change from one published rate to the next is 66 percentage
points in a day, from 85% to 19% on 9 March 1983. June 1985 holds two published changes of about 15
percentage points each. The cap rejects the rise on 12 June and the rates of 13 and 14 June. It
accepts the fall on 17 June, because it measures that rate from the rate last applied on 11 June.

The cash rate target is the Reserve Bank of Australia's target for the overnight cash rate, which
AONIA measures. Every rejected rate predates the target, whose series starts on 2 August 1990 in the
daily history workbook that [Data and sources](#data-and-sources) describes.

The operator's worker is the program that reads each publisher's rate and signs it for the engine.
The worker downloads each benchmark's rates from an endpoint, a URL that the publisher serves. The
endpoint from which the worker reads AONIA starts in 2011, so that endpoint holds none of the
rejected rates.

A second count measures each published rate from the rate published before it, as if every published
rate had been applied. By that count, 192 AONIA moves exceed the cap, and no move of any other
benchmark does.

The study's replay applies the cap to each benchmark's published rates in date order, as the engine
would. [Method](#method) describes the replay. The replay rejects fewer rates than the second count,
because a rejected rate does not change the rate from which the next one is measured.

`results/refused.csv` lists each rejected rate with the following:

- the applied rate that it is measured from;
- the number of days between the two rates;
- the move;
- the allowed move, 300 bps multiplied by that number of days, in the column `limit_bps`.

`check.py`, the study's replay script, writes `results/summary.md`. That file holds the first table
under Results, in the script's own format, with the second count as an extra column.

## Method

The study's `check.py` reimplements the engine's rule in Python, and applies it to each benchmark's
history. The engine applies the rule in `engine_core::benchmark::split_by_cap`. A protocol version
is a numbered set of the engine's rules. The results were computed at commit
[360a25bed](https://github.com/monkey-trading/engine/commit/360a25bed), at protocol version V46
([version list](../../crates/core/src/protocol/versions.rs)).

The rule takes each benchmark's rates in date order, and measures each rate from the last rate
applied. The allowed move is 300 bps multiplied by the number of calendar days between the two
rates' dates. A rejected rate is not applied. The next rate is measured from the same applied rate,
and its allowed move grows with the longer gap.

A benchmark's first observation has no earlier rate. The engine accepts it anywhere between -100%
and +100% a year, and every published rate lies inside that range.

`derive.py` reduces each publisher's file to one dated rate a line, in one file for each benchmark
in `fixtures/`. The engine's test `crates/core/tests/benchmark_cap_history.rs` runs the rates in
`fixtures/` through `split_by_cap` itself. The test requires the engine to reject exactly the rates
that `results/refused.csv` lists, so the study's arithmetic and the engine's must agree. If the cap
or the data changes, the test fails and shows the rates whose treatment by the cap changed.

## Data and sources

Each series is the publisher's own. Except where a source below says otherwise, each source is also
the endpoint that the operator's worker reads, as `config/benchmark-publishers.toml` sets it. All
five sources were reached on 2 November 2026. Each series holds one daily rate, in percent a year.

- **SOFR.** The Federal Reserve Bank of New York publishes it at
  `markets.newyorkfed.org/api/rates/secured/sofr/search.csv`. The series starts on 2 April 2018.
- **€STR.** The European Central Bank publishes it at
  `data-api.ecb.europa.eu/service/data/EST/B.EU000A2X2A25.WT`. The series starts on 1 October 2019.
- **SONIA.** The Bank of England publishes it as series `IUDSOIA` in its statistical database. The
  series starts on 2 January 1997.
- **AONIA.** The Reserve Bank of Australia publishes it as series `FIRMMCRID`. From 4 January 2011,
  the series comes from table F1 (`f1-data.csv`), which is the worker's endpoint. Before that, it
  comes from the daily history workbook (`xls-hist/f01dhist.xls`), which the worker does not read.
  The workbook covers 7 April 1976 to 31 December 2010.
- **TONA.** The Bank of Japan publishes it as series `FM01'STRDCLUCON` (`fm01_d_1_en.csv`). The
  series starts on 5 January 1998.

## Limits

- A history with no rejection does not show that every future move stays within the cap. When a
  signed rate exceeds the cap, the engine rejects it, and financing continues at the last applied
  rate. The allowed move grows with the calendar days since that applied rate's date, so a lasting
  move is accepted once enough days have passed.
- Every rejected rate comes from AONIA's daily history workbook, which the worker does not read. The
  study therefore tests the cap against the published series, not against the endpoint that the
  worker uses.
- The study does not check SOFR's indicative values before its launch, the European Central Bank's
  estimates before €STR, or the Japanese overnight call rates before 1998. None of them is the
  series that the worker reads.

## Re-running

The scripts need Python 3.7 or later, and `xlrd` 2.0.1 to read the workbook. They were last run with
Python 3.14. The engine's test needs the latest stable Rust toolchain, as the
[root README](../../README.md) describes.

A Python virtual environment is an isolated set of packages. Create one outside the repository. Then
install the requirements and run the study, all from the repository root:

```shell
python3 -m venv ../benchmark-cap-venv
. ../benchmark-cap-venv/bin/activate
pip install -r research/benchmark-cap/requirements.txt
python -I research/benchmark-cap/fetch.py    # research/benchmark-cap/data/raw/, gitignored
python -I research/benchmark-cap/derive.py   # research/benchmark-cap/fixtures/
python -I research/benchmark-cap/check.py    # research/benchmark-cap/results/
cargo test -p engine-core --test benchmark_cap_history --locked
```

`fetch.py` names any source that it cannot reach. `check.py` writes `results/refused.csv` and
`results/summary.md`. The test checks that the engine rejects exactly the listed rates. It also
checks that every listed rate is AONIA's, and that the last is dated 10 June 1988.

`derive.py` prints the number of observations for each benchmark, and `check.py` prints the summary
table. With the committed data, the last command in the block runs on its own, without the Python
steps, and both tests in `benchmark_cap_history` pass.

Running the whole block fetches the publishers' current files, which include rates published after
the committed data. `derive.py` and `check.py` then rewrite `fixtures/` and `results/`. The test
reads its list of rejected rates from `results/refused.csv`. The test's date check is fixed in code
at 10 June 1988, the date of the last rejected rate in the committed data.

A rejection of any rate published after 10 June 1988 fails that check, and is a new result that the
committed data does not hold. Open an issue with the rate and its date, and do not edit the date in
the test.

The scripts never execute fetched content, and `derive.py` keeps only a date and a decimal from each
row.
