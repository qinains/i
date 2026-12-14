"""One-shot, read-only SQL worker for the synthetic ledger evaluation."""

import csv
import io
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "plugins" / "script"))
from sqlite_query import query

HEADER = ["id", "revision", "currency", "kind", "cents"]
TYPES = ["TEXT", "INTEGER", "TEXT", "TEXT", "INTEGER"]


def load_rows(text):
    reader = csv.reader(io.StringIO(text, newline=""), strict=True)
    if next(reader, None) != HEADER:
        raise ValueError
    for index, (key, revision, currency, kind, cents) in enumerate(reader):
        if index >= 256:
            raise ValueError
        yield key, int(revision), currency, kind, int(cents)


def run():
    raw = sys.stdin.buffer.read(65537)
    if len(raw) > 65536:
        raise ValueError
    request = json.loads(raw.decode("utf-8"))
    if not isinstance(request, dict) or request.keys() != {"sql", "csv"}:
        raise ValueError
    sources = [("ledger", HEADER, load_rows(request["csv"]))]
    return query(request["sql"], sources, fixture_types=TYPES)


if __name__ == "__main__":
    try:
        print(run())
    except Exception:
        print("ERROR: invalid input, unsupported SELECT or evaluation limit exceeded")
        sys.exit(1)
