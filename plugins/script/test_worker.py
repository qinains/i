"""Exercise the plugin as an isolated NDJSON subprocess using only synthetic inputs."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PLUGIN = Path(__file__).resolve().parent
PYTHON = [sys.executable, "-I", "-S", "-B"]
WORKER = [*PYTHON, str(PLUGIN / "worker.py")]
ENV = {k: os.environ[k] for k in ("PATH", "SystemRoot") if k in os.environ}


class ScriptTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()

    def worker(self, *files):
        opts = ["--root", str(self.root)] if files else []
        opts.extend(f"--allow-file={name}" for name in files)
        doc = subprocess.check_output([*WORKER, "manifest", *opts], env=ENV, timeout=5)
        plugin = json.loads(doc)
        tool, = plugin["tools"]
        self.assertEqual(tool["name"], "query_sql")
        self.assertTrue(tool["archive_inputs"])
        self.assertNotIn("shell_output_inputs", plugin)
        props = tool["parameters"]["properties"]["files"]["items"]["properties"]
        self.assertEqual(props.get("path", {}).get("enum", []), list(files))
        return tool["exec"]

    def test_shell_binding_is_independent_of_sql(self):
        opts = [*WORKER, "manifest", "--shell-output-inputs"]
        doc = json.loads(subprocess.check_output(opts, env=ENV, timeout=5))
        self.assertTrue(doc["shell_output_inputs"])
        self.assertEqual(doc["tools"][0]["exec"], self.worker())

    def request(self, sql, *files, inputs=None):
        return {"event": "tool", "workspace": str(self.root), "data": {
            "name": "query_sql", "arguments": {"sql": sql, "files": files},
            "inputs": inputs or {},
        }}

    def send(self, command, *requests):
        wire = "".join(json.dumps(dict(r, id=i)) + "\n" for i, r in enumerate(requests))
        proc = subprocess.run(command, env=ENV, cwd=PLUGIN, input=wire, text=True,
                              capture_output=True, timeout=12, check=True)
        self.assertEqual(proc.stderr, "")
        replies = [json.loads(line) for line in proc.stdout.splitlines()]
        self.assertEqual([r["id"] for r in replies], list(range(len(requests))))
        for reply in replies:
            if "error" in reply:
                self.assertNotIn(str(self.root), str(reply))
                self.assertNotIn("PRIVATE", str(reply))
        return [None if "error" in r else json.loads(r["data"]["output"]) for r in replies]

    @unittest.skipUnless(os.name == "posix", "no-follow file mode requires POSIX")
    def test_bulk_csv_json_and_ten_mib_log(self):
        (self.root / "sub").mkdir()
        (self.root / "sub/bulk.csv").write_text(
            "id,cents\n" + "".join(f"{i:05d},{i}\n" for i in range(3000)), encoding="utf-8")
        (self.root / "scope.json").write_text('[{"id":"00001"},{"id":"00002"}]', encoding="utf-8")
        (self.root / "data.log").write_bytes((b"INFO " + b"x" * 314 + b"\n") * 32768)
        answer, log = self.send(
            self.worker("sub/bulk.csv", "scope.json", "data.log"),
            self.request("SELECT sum(cents) AS n FROM sales JOIN scope USING(id) WHERE typeof(cents)='integer'",
                         {"path": "sub/bulk.csv", "table": "sales"},
                         {"path": "scope.json", "table": "scope"}),
            self.request("SELECT count(*) AS n FROM logs WHERE instr(line,'INFO ')=1 AND line GLOB 'INFO *'",
                         {"path": "data.log", "table": "logs"}),
        )
        self.assertEqual(answer, {"columns": ["n"], "rows": [[3]]})
        self.assertEqual(log, {"columns": ["n"], "rows": [[32768]]})

    def test_virtual_input_only_and_per_call_isolation(self):
        table = {"output_id": "out-1", "table": "items"}
        (self.root / "out-1.txt").write_text("PRIVATE")
        sql = "SELECT line FROM items"
        request = self.request(sql, table, inputs={"out-1": "a\nb\n"})
        replies = self.send(
            self.worker(), request, self.request(sql, table),
            self.request(sql, {"path": "out-1.txt", "table": "items"}),
            self.request(sql, dict(table, path="out-1.txt"), inputs={"out-1": "x"}),
            self.request(sql, {"output_id": "../x", "table": "items"}, inputs={"../x": "x"}),
            self.request(sql, dict(table, table="other"), inputs={"out-1": "x"}),
            self.request(sql, table, inputs={"out-1": "second"}),
        )
        self.assertEqual(replies[0], {"columns": ["line"], "rows": [["a"], ["b"]]})
        self.assertEqual(replies[1:-1], [None] * 5)
        self.assertEqual(replies[-1]["rows"], [["second"]])

    def test_deny_arbitrary_sql_and_arguments(self):
        table = {"output_id": "key", "table": "logs"}
        bad = [
            self.request(sql, table, inputs={"key": "x"}) for sql in [
                "SELECT load_extension('PRIVATE')", "SELECT * FROM sqlite_master",
                "ATTACH ':memory:' AS other", "DELETE FROM logs", "SELECT 1; SELECT 2",
                "SELECT readfile('PRIVATE')", "WITH c AS (SELECT 1) DELETE FROM logs RETURNING *",
            ]
        ]
        bad.append(self.request("SELECT 1", dict(table, table='x"); --'), inputs={"key": "x"}))
        extra = self.request("SELECT 1", table, inputs={"key": "x"})
        extra["data"]["arguments"]["inputs"] = {"key": "injected"}
        bad.append(extra)
        other = self.request("SELECT 1", table, inputs={"key": "x"})
        other["data"]["name"] = "shell"
        bad.append(other)
        self.assertEqual(self.send(self.worker(), *bad), [None] * len(bad))

    @unittest.skipUnless(os.name == "posix", "no-follow file mode requires POSIX")
    def test_workspace_links_nonregular_files_and_limits(self):
        (self.root / "real.txt").write_text("PRIVATE")
        (self.root / "safe.txt").write_text("ok")
        (self.root / "link.txt").symlink_to("real.txt")
        (self.root / "sub").symlink_to(".", target_is_directory=True)
        os.link(self.root / "real.txt", self.root / "hard.txt")
        os.mkfifo(self.root / "pipe.txt")
        (self.root / "large.log").touch()
        os.truncate(self.root / "large.log", 12 * 1024 * 1024 + 1)
        (self.root / "bad.json").write_text('[{"x":0,"x":1}]')
        (self.root / "bad.csv").write_text('a,a\n1,2')
        names = ["link.txt", "sub/safe.txt", "hard.txt", "pipe.txt", "large.log", "bad.json", "bad.csv"]
        bad = [self.request("SELECT 1", {"path": name, "table": "t"})
               for name in [*names, "real.txt", "../safe.txt", str(self.root / "safe.txt")]]
        wrong = self.request("SELECT 1", {"path": "safe.txt", "table": "t"})
        wrong["workspace"] = str(self.root.parent)
        bad.append(wrong)
        self.assertEqual(self.send(self.worker(*names, "safe.txt"), *bad), [None] * len(bad))

    def test_manifest_rejects_nonportable_paths(self):
        names = ["../other.csv", "sub//a.log", "C:\\file.txt", "/etc/x.json", "db.sqlite"]
        if os.name != "posix":
            names.append("a.csv")
        for name in names:
            command = [*WORKER, "manifest", "--root", str(self.root), "--allow-file", name]
            self.assertNotEqual(subprocess.run(command, capture_output=True, timeout=5).returncode, 0)

    def test_examples_batch_integer_lines_without_float_rounding(self):
        inputs = json.dumps({"a": "9007199254740993\n-2\n+4\r\n", "b": "ignored\n-012\n"})
        expected = {"a": {"count": 3, "sum": "9007199254740995", "invalid": 0},
                    "b": {"count": 1, "sum": "-12", "invalid": 1}}
        for command in [[*PYTHON, "aggregate.py"], ["node", "aggregate.mjs"]]:
            output = subprocess.check_output(command, cwd=PLUGIN, input=inputs, text=True, timeout=5)
            self.assertEqual(json.loads(output), expected)


if __name__ == "__main__":
    unittest.main()
