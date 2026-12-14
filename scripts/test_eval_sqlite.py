import json
import subprocess
import sys
import unittest
from pathlib import Path

WORKER = Path(__file__).with_name("eval_sqlite.py")
HEADER = "id,revision,currency,kind,cents\n"
LEDGER = HEADER + """A,2,USD,sale,2530
B,1,USD,sale,1300
C,1,USD,sale,1000
D,1,EUR,sale,6100
E,1,USD,refund,403
A,1,USD,sale,1340
B,2,USD,void,1300
"""


class LedgerWorker(unittest.TestCase):
    def invoke(self, sql, csv=LEDGER, reject=False):
        result = subprocess.run(
            [sys.executable, "-I", "-S", "-B", str(WORKER)],
            input=json.dumps({"sql": sql, "csv": csv}),
            text=True,
            capture_output=True,
            timeout=5,
        )
        self.assertEqual(result.stderr, "")
        self.assertEqual(len(result.stdout.splitlines()), 1)
        if reject:
            self.assertEqual(result.returncode, 1)
            self.assertTrue(result.stdout.startswith("ERROR: "))
            self.assertNotIn("PRIVATE", result.stdout)
            self.assertNotIn(str(WORKER), result.stdout)
        else:
            self.assertEqual(result.returncode, 0, result.stdout)
            return json.loads(result.stdout)

    def test_select_latest_revision(self):
        result = self.invoke("""
            WITH ranked AS (
                SELECT *, row_number() OVER (PARTITION BY id ORDER BY revision DESC) AS rn
                FROM ledger
            )
            SELECT sum(CASE kind WHEN 'refund' THEN -cents ELSE cents END) AS net, count(*) AS n
            FROM ranked WHERE rn=1 AND kind!='void' AND currency='USD';
        """)
        self.assertEqual(result, {"columns": ["net", "n"], "rows": [[3127, 3]]})

    def test_parameterized_csv_and_grouping(self):
        data = HEADER + '"O\'Neil,Co",1,USD,sale,1\r\n"O\'Neil,Co",2,USD,sale,9\r\n'
        result = self.invoke("SELECT id, max(cents) FROM (SELECT * FROM ledger) GROUP BY id", data)
        self.assertEqual(result["rows"], [["O'Neil,Co", 9]])
        self.assertEqual(self.invoke("SELECT COUNT(*) FROM ledger")["rows"], [[7]])

    def test_deny_writes_metadata_extensions_and_stacked_queries(self):
        for sql in [
            "DELETE FROM ledger",
            "WITH a AS (SELECT 1) UPDATE ledger SET cents=0 RETURNING *",
            "WITH a AS (SELECT 1) DELETE FROM ledger RETURNING *",
            "CREATE TABLE another(a)",
            "ATTACH ':memory:' AS other",
            "PRAGMA database_list",
            "SELECT * FROM pragma_database_list",
            "SELECT sql FROM sqlite_master",
            "SELECT sqlite_version()",
            "SELECT load_extension('PRIVATE')",
            "SELECT readfile('PRIVATE')",
            "SELECT 1; SELECT 2",
            "SELECT * FROM PRIVATE",
        ]:
            with self.subTest(sql=sql):
                self.invoke(sql, reject=True)

    def test_bounded_work_and_output(self):
        for sql in [
            "SELECT 1" + " " * 4090,
            "SELECT * FROM ledger a, ledger b, ledger c LIMIT 65",
            "SELECT COUNT(*) FROM ledger a, ledger b, ledger c, ledger d, ledger e, ledger f",
            "SELECT '" + "X" * 1000 + "' FROM ledger a, ledger b LIMIT 20",
            "SELECT randomblob(999999)",
            "SELECT 1e500",
        ]:
            with self.subTest(prefix=sql[:48]):
                self.invoke(sql, reject=True)

    def test_invalid_fixtures(self):
        for data in ["", HEADER + "wrong,row\n", HEADER + "A,1,USD,sale,1.9\n",
                     HEADER + "A,1,USD,sale,1\n" * 257, "x" * 65536]:
            with self.subTest(length=len(data)):
                self.invoke("SELECT 1", data, reject=True)


if __name__ == "__main__":
    unittest.main()
