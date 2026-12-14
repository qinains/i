"""Optional query_sql NDJSON plugin. Run with python3 -I -S -B."""

import argparse
import csv
import io
import json
import os
import re
import stat
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from sqlite_query import SQL_BYTES, compact, query

TOTAL = 12 * 1024 * 1024
STRUCTURED = 2 * 1024 * 1024
FRAME = 48 * 1024 * 1024
FORMATS = {".csv", ".json", ".txt", ".log"}


def file_mode():
    return (os.name == "posix" and os.open in os.supports_dir_fd
            and os.stat in os.supports_dir_fd and hasattr(os, "O_NOFOLLOW"))


def validate_options(opts):
    if opts.root is not None and not os.path.isabs(opts.root):
        raise ValueError("use an absolute --root")
    if opts.allow_file and (not opts.root or not file_mode()):
        raise ValueError("file input requires --root and POSIX no-follow directory handles")
    for path in opts.allow_file:
        if (len(path) > 512 or "\\" in path or ":" in path
                or any(p in {"", ".", ".."} for p in path.split("/"))
                or Path(path).suffix.lower() not in FORMATS):
            raise ValueError("expected relative CSV, JSON, TXT or LOG filenames")


def read_file(root, path, limit):
    # Keep lookups relative to already-open directories. Reject links and
    # non-regular files before opening and recheck the descriptor after open.
    *parents, leaf = path.split("/")
    directory = os.dup(root)
    try:
        for component in parents:
            sub = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
            os.close(directory)
            directory = sub
        meta = os.stat(leaf, dir_fd=directory, follow_symlinks=False)
        if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1 or meta.st_size > limit:
            raise ValueError
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        with os.fdopen(fd, "rb") as file:
            opened = os.fstat(fd)
            if not os.path.samestat(meta, opened) or opened.st_nlink != 1:
                raise ValueError
            content = file.read(limit + 1)
            if len(content) > limit:
                raise ValueError
            return content
    finally:
        os.close(directory)


def csv_value(cell):
    if re.fullmatch(r"-?(0|[1-9][0-9]{0,18})", cell):
        number = int(cell)
        if -(2**63) <= number < 2**63:
            return number
    return cell


def objects(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError
    return fields


def records(fmt, text):
    if fmt == ".json":
        rows = json.loads(text, object_pairs_hook=objects)
        if not isinstance(rows, list) or not 1 <= len(rows) <= 50000:
            raise ValueError
        keys = rows[0].keys()
        if any(row.keys() != keys for row in rows):
            raise ValueError
        return keys, (tuple(row[k] for k in keys) for row in rows)
    if fmt == ".csv":
        reader = csv.reader(io.StringIO(text, newline=""), strict=True)
        header = next(reader)

        def values():
            for index, row in enumerate(reader):
                if index >= 50000 or len(row) != len(header):
                    raise ValueError
                yield tuple(map(csv_value, row))

        return header, values()

    def lines():
        for index, line in enumerate(io.StringIO(text, newline=None)):
            if index >= 500000 or len(line.encode()) > 65536:
                raise ValueError
            yield (line.removesuffix("\n"),)

    return ["line"], lines()


def sources(files, inputs, root, allowed):
    remaining = TOTAL
    for source in files:
        if source.keys() == {"path", "table"} and source["path"] in allowed:
            path = source["path"]
            fmt = Path(path).suffix.lower()
            limit = min(remaining, STRUCTURED) if fmt in {".csv", ".json"} else remaining
            raw = read_file(root, path, limit)
            text = raw.decode("utf-8-sig")
            remaining -= len(raw)
        elif source.keys() == {"output_id", "table"} and re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", source["output_id"]):
            fmt = ".txt"
            text = inputs[source["output_id"]]
            remaining -= len(text.encode())
        else:
            raise ValueError
        if remaining < 0 or "\0" in text:
            raise ValueError
        yield source["table"], *records(fmt, text)


def handle(request, root, allowed):
    if request["event"] != "tool" or request["data"]["name"] != "query_sql":
        raise ValueError
    if root is not None:
        workspace = request["workspace"]
        if not os.path.isabs(workspace) or not os.path.samestat(os.fstat(root), os.lstat(workspace)):
            raise ValueError
    args = request["data"]["arguments"]
    if args.keys() != {"sql", "files"} or not isinstance(args["files"], list) or not 1 <= len(args["files"]) <= 8:
        raise ValueError
    inputs = request["data"].get("inputs", {})
    return query(args["sql"], sources(args["files"], inputs, root, allowed))


def manifest(opts):
    command = [sys.executable, "-I", "-S", "-B", str(Path(__file__).resolve()), "sql"]
    props = {
        "table": {"type": "string", "pattern": "^[a-zA-Z_][a-zA-Z_0-9]{0,62}$"},
        "output_id": {"type": "string", "maxLength": 128,
                      "description": "Host-provided output ID; one text column: line. Up to 4 IDs per call."},
    }
    if opts.root:
        command.extend(["--root", opts.root])
    if opts.allow_file:
        props["path"] = {"type": "string", "enum": opts.allow_file}
        command.extend(f"--allow-file={name}" for name in opts.allow_file)
    item = {"type": "object", "properties": props, "additionalProperties": False,
            "required": ["table"] if opts.allow_file else ["table", "output_id"]}
    parameters = {"type": "object", "additionalProperties": False, "required": ["sql", "files"],
                  "properties": {"sql": {"type": "string", "maxLength": SQL_BYTES},
                                 "files": {"type": "array", "items": item, "minItems": 1,
                                           "maxItems": 8 if opts.allow_file else 4}}}
    tool = {"name": "query_sql", "exec": command, "archive_inputs": True, "parameters": parameters,
            "description": "Run one read-only SQLite SELECT or WITH query. Each table needs exactly one "
                           "output_id or allowed path. CSV headers and JSON records define columns; "
                           "text and logs have one column (line). Returns columns and up to 64 rows."}
    doc = {"tools": [tool], "hooks": []}
    if opts.shell_output_inputs:
        doc["shell_output_inputs"] = True
    return doc


def serve(opts):
    root = os.open(opts.root, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY) if opts.allow_file else None
    try:
        while raw := sys.stdin.buffer.readline(FRAME + 1):
            if len(raw) > FRAME:
                return
            ident = 0
            try:
                request = json.loads(raw.decode("utf-8"), object_pairs_hook=objects)
                if type(request["id"]) is not int or not 0 <= request["id"] < 2**64:
                    raise ValueError
                ident = request["id"]
                result = handle(request, root, opts.allow_file)
                reply = {"id": ident, "data": {"output": result}}
            except Exception:
                reply = {"id": ident, "error": "Unsupported query, inaccessible input or limit exceeded"}
            print(compact(reply), flush=True)
    finally:
        if root is not None:
            os.close(root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("mode", choices=["sql", "manifest"])
    parser.add_argument("--root")
    parser.add_argument("--allow-file", action="append", default=[])
    parser.add_argument("--shell-output-inputs", action="store_true",
                        help="also advertise approved output IDs on the native shell tool")
    options = parser.parse_args()
    if options.shell_output_inputs and options.mode != "manifest":
        parser.error("--shell-output-inputs is only valid for manifest")
    try:
        validate_options(options)
        if options.mode == "manifest":
            query("SELECT count(*) FROM probe", [("probe", ["line"], [("ok",)])])
            print(compact(manifest(options)))
        else:
            serve(options)
    except ValueError as exc:
        parser.error(str(exc))
    except Exception:
        sys.exit("Unable to start query_sql; check Python 3.11+, SQLite limits and workspace settings")
