import os
import sys
import unittest
from unittest.mock import Mock, patch

if os.name == "posix":
    import bench_console as bench


@unittest.skipUnless(os.name == "posix", "Unix PTY benchmark")
class ConsoleSampling(unittest.TestCase):
    def test_linux_cpu_ticks_and_resident_pages(self):
        stat = (b"123 (i ) helper) S 1 2 3 4 5 6 7 8 9 10 "
                b"7 3 900 200 20 0 4 0 42 67108864 512 99")
        self.assertEqual(bench.linux_sample(stat, 100, 4096), (2, .1))
        self.assertEqual(bench.linux_sample(stat, 250, 16384), (8, .04))

    @unittest.skipUnless(sys.platform.startswith("linux"), "requires procfs")
    def test_live_procfs(self):
        rss, cpu = bench.sample(os.getpid())
        self.assertGreater(rss, 0)
        self.assertGreaterEqual(cpu, 0)

    @unittest.skipUnless(sys.platform == "darwin", "requires libproc")
    def test_mach_ticks_match_process_cpu_seconds(self):
        import time
        pid = os.getpid()
        rss, cpu = bench.sample(pid)
        self.assertGreater(rss, 0)
        start = time.process_time()
        while time.process_time() - start < .05:
            pass
        elapsed = time.process_time() - start
        self.assertAlmostEqual(bench.sample(pid)[1] - cpu, elapsed, delta=.005)

    def test_idle_counts_redraw_and_subsecond_cpu(self):
        proc = Mock()
        proc.poll.return_value = None
        reader, writer = os.pipe()
        try:
            os.write(writer, b"redraw")
            with patch.object(bench, "sample", side_effect=[(8, 0), (9, .02)]), \
                    patch.object(bench.time, "monotonic", side_effect=[0, 0, 2, 2]):
                self.assertEqual(bench.idle_probe(proc, reader, 2), (9, 6, 1))
        finally:
            os.close(reader)
            os.close(writer)

    def test_child_exit_is_not_idle(self):
        proc = Mock()
        proc.poll.return_value = 0
        with patch.object(bench, "sample", return_value=(8, 0)), \
                patch.object(bench.select, "select", return_value=([], [], [])):
            with self.assertRaisesRegex(RuntimeError, "exited"):
                bench.idle_probe(proc, 0, 1)
