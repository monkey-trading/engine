"""Reduces the publishers' files in `data/raw/` to one fixture for each benchmark in `fixtures/`.

Each fixture has one line for each observation, in the form `date,percent`. The lines are in date order, and
the percent is the publisher's rate in percent a year.

The script reads the same series and date formats as the operator's worker, `crates/node/src/benchmarks/parse.rs`.
It is more lenient than the worker, and it differs from the worker in these ways:

- It skips the marker `ND` as a missing rate, which the worker does not.
- It does not check the range of a rate or a repeated date.
- It skips a row with a malformed date or too few cells, where the worker rejects the file.
- It keeps every date, where the worker keeps the dates in its requested range.
- It reads the Bank of Japan's file by scanning for rows that begin with a date, where the worker reads fixed columns.
- It also reads the Reserve Bank of Australia's history workbook, which the worker does not read.

The script does not download the files, which `fetch.py` does. It does not apply the cap, which `check.py` does.
"""

import csv
from datetime import datetime
from decimal import Decimal
from pathlib import Path

import xlrd

HERE = Path(__file__).resolve().parent
RAW = HERE / "data" / "raw"
FIXTURES = HERE / "fixtures"
MISSING = {"", "NA", "N/A", "..", "ND"}


def rows(path):
    """Returns every row of the CSV file at `path`.

    A publisher's file is not always valid UTF-8. The function therefore replaces each invalid byte, and it drops
    a leading byte order mark.
    """
    with open(path, newline="", encoding="utf-8-sig", errors="replace") as file:
        return list(csv.reader(file))


def named_columns(path, date_column, rate_column, date_format, keep=lambda row: True):
    """Returns a dictionary from date to rate for the rows under a header row that names two columns.

    The header row is the first row that has both `date_column` and `rate_column`. Rows above it are skipped.
    The function reads each date with `date_format`. It skips a row that is too short, a row with no date, a row
    for which `keep(row)` is false, and a row whose rate is in `MISSING`.
    """
    table = rows(path)
    head = next(i for i, row in enumerate(table) if {date_column, rate_column} <= {cell.strip() for cell in row})
    columns = [cell.strip() for cell in table[head]]
    day, rate = columns.index(date_column), columns.index(rate_column)
    observations = {}
    for row in table[head + 1 :]:
        if len(row) <= max(day, rate) or not row[day].strip() or not keep(row) or row[rate].strip() in MISSING:
            continue
        observations[datetime.strptime(row[day].strip(), date_format).date()] = Decimal(row[rate].strip())
    return observations


def tona(path):
    """Returns a dictionary from date to rate for the Bank of Japan's file.

    The file begins with rows of metadata, followed by rows that hold a date and the series' value. The function
    skips every row with fewer than two cells, every row whose first cell is not a date in the form
    `year/month/day`, and every row whose value is in `MISSING`.
    """
    observations = {}
    for row in rows(path):
        if len(row) < 2 or row[1].strip() in MISSING:
            continue
        try:
            day = datetime.strptime(row[0].strip(), "%Y/%m/%d").date()
        except ValueError:
            continue
        observations[day] = Decimal(row[1].strip())
    return observations


def rba_workbook(path):
    """Returns a dictionary from date to rate for series `FIRMMCRID` in the Reserve Bank of Australia's workbook.
    The workbook covers the years up to 2010. Each sheet that has a `Series ID` row and a `FIRMMCRID` column
    contributes its rows that hold a date in the first column and a number in the series' column.
    """
    book = xlrd.open_workbook(path)
    observations = {}
    for sheet in book.sheets():
        head = next((r for r in range(sheet.nrows) if str(sheet.cell_value(r, 0)).strip() == "Series ID"), None)
        if head is None:
            continue
        columns = [str(cell).strip() for cell in sheet.row_values(head)]
        if "FIRMMCRID" not in columns:
            continue
        rate = columns.index("FIRMMCRID")
        for r in range(head + 1, sheet.nrows):
            day, value = sheet.cell(r, 0), sheet.cell(r, rate)
            if day.ctype == xlrd.XL_CELL_DATE and value.ctype == xlrd.XL_CELL_NUMBER:
                year, month, date_of_month, *_ = xlrd.xldate_as_tuple(day.value, book.datemode)
                # The workbook stores each rate as a binary floating-point number. The publisher's rates
                # have at most four decimals, so formatting to four decimals gives the published rate.
                observations[datetime(year, month, date_of_month).date()] = Decimal(f"{value.value:.4f}").normalize()
    return observations


def main():
    """Writes each benchmark's fixture in date order and prints its number of observations.

    For AONIA, the rates from the current table `aonia.csv` replace the workbook's rates on any date that both hold.
    """
    aonia = rba_workbook(RAW / "aonia-hist.xls")
    aonia.update(named_columns(RAW / "aonia.csv", "Series ID", "FIRMMCRID", "%d-%b-%Y"))
    series = {
        "sofr": named_columns(RAW / "sofr.csv", "Effective Date", "Rate (%)", "%m/%d/%Y", lambda row: row[1] == "SOFR"),
        "estr": named_columns(
            RAW / "estr.csv", "TIME_PERIOD", "OBS_VALUE", "%Y-%m-%d", lambda row: row[0] == "EST.B.EU000A2X2A25.WT"
        ),
        "sonia": named_columns(RAW / "sonia.csv", "DATE", "IUDSOIA", "%d %b %Y"),
        "aonia": aonia,
        "tona": tona(RAW / "tona.csv"),
    }
    FIXTURES.mkdir(exist_ok=True)
    for name, observations in series.items():
        with open(FIXTURES / f"{name}.csv", "w", newline="") as file:
            for day in sorted(observations):
                file.write(f"{day},{format(observations[day], 'f')}\n")
        print(f"{name}: {len(observations)} observations")


if __name__ == "__main__":
    main()
