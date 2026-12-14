"""Bounded read-only SQLite shared by the optional plugin and ledger fixture."""

import json
import re
import sqlite3
from contextlib import closing
from functools import partial

FUNCTIONS = frozenset(
    "abs avg coalesce count dense_rank first_value group_concat ifnull iif lag "
    "last_value lead length like lower max min nullif rank round row_number "
    "substr substring sum total trim upper glob instr typeof".split()
)
SQL_BYTES = 4096
OUTPUT_BYTES = 16384


def identifier(name):
    if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]{0,62}", name) or name.lower().startswith("sqlite_"):
        raise ValueError
    return f'"{name}"'


def authorize(tables, action, table, detail, database, source):
    if action == sqlite3.SQLITE_SELECT:
        return sqlite3.SQLITE_OK
    # SQLite can omit the database for count(*) without column reads.
    if action == sqlite3.SQLITE_READ and table in tables and database in (None, "main"):
        return sqlite3.SQLITE_OK
    if action == sqlite3.SQLITE_FUNCTION and detail in FUNCTIONS:
        return sqlite3.SQLITE_OK
    return sqlite3.SQLITE_DENY


def configure(db, fixture):
    # This limit is SQLite-process-wide. Only run inside a dedicated worker.
    limit_bytes = (16 if fixture else 64) * 1024 * 1024
    heap = db.execute(f"PRAGMA hard_heap_limit={limit_bytes}").fetchone()
    if not heap or not 0 < heap[0] <= limit_bytes:
        raise RuntimeError
    db.execute("PRAGMA temp_store=MEMORY")
    db.execute("PRAGMA trusted_schema=OFF")
    for limit, value in (
        (sqlite3.SQLITE_LIMIT_SQL_LENGTH, SQL_BYTES),
        (sqlite3.SQLITE_LIMIT_LENGTH, 8192 if fixture else 131072),
        (sqlite3.SQLITE_LIMIT_COLUMN, 32),
        (sqlite3.SQLITE_LIMIT_EXPR_DEPTH, 32),
        (sqlite3.SQLITE_LIMIT_COMPOUND_SELECT, 8),
        (sqlite3.SQLITE_LIMIT_FUNCTION_ARG, 16),
        (sqlite3.SQLITE_LIMIT_VDBE_OP, 32768),
        (sqlite3.SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 128),
        (sqlite3.SQLITE_LIMIT_ATTACHED, 0),
        (sqlite3.SQLITE_LIMIT_VARIABLE_NUMBER, 5 if fixture else 32),
        (sqlite3.SQLITE_LIMIT_WORKER_THREADS, 0),
    ):
        db.setlimit(limit, value)


def compact(value):
    return json.dumps(value, separators=(",", ":"), allow_nan=False)


def query(sql, sources, *, fixture_types=None):
    if len(sql.encode()) > SQL_BYTES or not re.match(r"\s*(SELECT|WITH)\b", sql, re.I | re.ASCII):
        raise ValueError
    fixture = fixture_types is not None
    with closing(sqlite3.connect(":memory:", cached_statements=0, isolation_level=None)) as db:
        configure(db, fixture)
        tables = set()
        with db:
            db.execute("BEGIN")
            for name, columns, records in sources:
                table = identifier(name)
                if not 1 <= len(columns) <= 32:
                    raise ValueError
                fields = [identifier(col) for col in columns]
                if fixture:
                    fields = [f"{c} {t}" for c, t in zip(fields, fixture_types, strict=True)]
                db.execute(f"CREATE TABLE {table} ({','.join(fields)})")
                params = ",".join("?" for _ in fields)
                db.executemany(f"INSERT INTO {table} VALUES ({params})", records)
                tables.add(name)
        db.execute("PRAGMA query_only=ON")
        db.set_authorizer(partial(authorize, tables))
        # Bound VM work even for a query returning only one aggregate row.
        ticks = iter(range(250 if fixture else 8000))
        db.set_progress_handler(lambda: next(ticks, None) is None, 1000)
        cursor = db.execute(sql)
        columns = [column[0] for column in cursor.description]
        rows = []
        remaining = OUTPUT_BYTES
        for row in cursor:
            remaining -= len(compact(row))
            if len(rows) >= 64 or remaining < 0:
                raise ValueError
            rows.append(row)
        result = compact({"columns": columns, "rows": rows})
        if len(result) > OUTPUT_BYTES:
            raise ValueError
        return result
