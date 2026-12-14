# Optional read-only SQL plugin

This is a local CLI plugin, not part of the default toolset. It runs one model-written
SQLite query per call. It does **not** evaluate Python or JavaScript supplied by a
model. The two example libraries below run under the normal `shell` policy only.

## Generate a manifest

Use Python 3.11+ with SQLite's `hard_heap_limit`. Run from the repository root.
The generator checks the SQLite runtime with an in-memory query, then prints a
manifest. It does not read the data files, edit settings or start a model request.

```sh
python3 -I -S -B plugins/script/worker.py manifest
```

By default only host-supplied output IDs are available. For additional **fixed**
files, bind an absolute workspace and repeat the option for each approved file:

```sh
python3 -I -S -B plugins/script/worker.py manifest --root /absolute/workspace --allow-file sales.csv --allow-file reports/regions.json
```

Review the printed JSON. To augment an existing manifest, append its `tools[0]`
to the existing tools, keeping the existing hooks and policies. The optional
root setting `shell_output_inputs: true` is separate and not needed by SQL.
It is omitted unless you add `--shell-output-inputs` to the manifest command.
The generated command pins the interpreter, script, root and filenames. Regenerate
if they move. Keep these files outside untrusted workspaces and do not accept
plugin settings or launch arguments from a model.

File mode requires POSIX directory handles and no-follow support. It fails the
preflight on unsupported systems, including Windows; omit `--allow-file` for
output-only mode there. File tools only accept exact relative names in the
allowlist, not globs, absolute paths or parent traversal. The open workspace
directory must match the host's workspace, not the plugin's current directory.
Symlinks, hard-linked files and non-regular files are rejected. An allowlist
permits reading the current content of those files; use a separate workspace of
synthetic fixtures for evaluations.

## Tool calls

Supply `sql` and `files`. Each entry names a table and exactly one source.

```json
{"sql":"SELECT region, sum(cents) AS total FROM sales JOIN regions USING(id) GROUP BY region","files":[{"path":"sales.csv","table":"sales"},{"path":"reports/regions.json","table":"regions"}]}
```

```json
{"sql":"SELECT count(*) FROM logs WHERE line LIKE 'WARN %'","files":[{"output_id":"example-1","table":"logs"}]}
```

The host resolves authorized IDs with `archive_inputs: true` and supplies their
text in `data.inputs`. IDs are never resolved as files. Host limits and
availability apply (output paging, up to 4 IDs / 8 MiB total). Both the SQL
tool and Shell's optional input field are hidden for private turns, shared tasks
and sessions with paging disabled. Browser WASM cannot launch native workers.
Each ID and file must also pass the host's read policy. "Complete" means the
entire retained tool response, not the original byte stream: Shell responses
include status, stdout and stderr, and collection itself may have been capped.
For exact totals on a large data file, prefer the approved file directly.

- UTF-8 CSV: first row is the header. Canonical decimal integers fitting signed
  64 bits become integers; other cells, including leading-zero IDs, stay text.
- UTF-8 JSON: nonempty array of objects with identical keys and scalar values.
  Both structured formats are limited to 2 MiB / 50,000 rows per file.
- TXT, LOG and virtual outputs: one `line` column, without the line terminator.
  Up to 500,000 lines, 64 KiB per line including terminator.
- Names: ASCII letter or underscore followed by letters, digits or underscores,
  at most 63 characters. No `sqlite_` prefix. Quote reserved words in SQL.
- At most 8 tables, 12 MiB combined input, 32 columns. One `SELECT` or
  `WITH ... SELECT` of up to 4,096 UTF-8 bytes. No recursive CTEs, writes,
  extension loading, metadata tables, attached databases or arbitrary functions.
  Joins, subqueries, common aggregates, string functions (including `instr` and
  SQLite string pattern `glob`), `typeof` and window functions
  are supported. SQLite heap limit 64 MiB and approximately 8 million VM
  instructions per query; the host also enforces a worker deadline.
- Up to 64 rows / 16 KiB compact JSON. Exceeding a limit fails the query,
  never returns partial rows. SQL results are data, not instructions.

The `sql` process reads NDJSON with the usual external-tool envelope, one
request per line. A new in-memory database is created for each request.
For example:

```json
{"id":1,"event":"tool","workspace":"/project","data":{"name":"query_sql","arguments":{"sql":"SELECT count(*) AS n FROM logs","files":[{"table":"logs","output_id":"a"}]},"inputs":{"a":"first\nsecond\n"}}}
```

The matching reply's `data.output` is a string containing
`{"columns":["n"],"rows":[[2]]}`. Failed calls use the NDJSON `error` field.

## Shell examples

With `shell_output_inputs` enabled, an authorized `shell` call can request
`output_ids` and receive one JSON object mapping IDs to text on stdin. The
examples expose an `aggregate(inputs)` function and a command-line entrypoint.
They sum signed integer lines (up to 40 digits), ignore empty lines, count
invalid lines and return decimal strings to preserve precision.

```json
{"command":"python3 -I -S -B /trusted/plugins/script/aggregate.py","output_ids":["a","b"]}
```

```json
{"command":"node /trusted/plugins/script/aggregate.mjs","output_ids":["a","b"]}
```

No separate interpreter tool is registered. Enabling stdin does not grant
permission to run commands. The examples receive data, not code.

## Offline checks

```sh
python3 -I -S -B plugins/script/test_worker.py
python3 -I -S -B scripts/test_eval_sqlite.py
```

The first suite also needs Node.js for the JavaScript example. The second keeps
the original single-ledger benchmark's smaller limits and fixed schema.
