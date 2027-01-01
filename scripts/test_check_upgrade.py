import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from check_upgrade import digest, restore_binary


def denied(code):
    error = PermissionError('file still in use')
    if code is not None:
        error.winerror = code
    return error


class RollbackTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.backup = Path(tmp.name) / 'i.exe.backup'
        self.installed = Path(tmp.name) / 'i.exe'
        self.backup.write_bytes(b'old')
        self.installed.write_bytes(b'new')
        self.args = self.backup, self.installed, digest(self.backup), digest(self.installed)

    def test_transient_windows_lock_preserves_both_files_until_replace(self):
        real_replace = type(self.backup).replace
        failures = [5, 32]

        def replace(source, target):
            self.assertEqual((source, target), self.args[:2])
            self.assertEqual((source.read_bytes(), target.read_bytes()), (b'old', b'new'))
            if failures:
                raise denied(failures.pop(0))
            return real_replace(source, target)

        with patch.object(type(self.backup), 'replace', autospec=True, side_effect=replace) as call:
            restore_binary(*self.args)
            self.assertEqual(call.call_count, 3)
        self.assertFalse(self.backup.exists())
        self.assertEqual(self.installed.read_bytes(), b'old')

    def test_persistent_or_unrelated_denial_is_not_silenced(self):
        for code, attempts in [(5, 4), (87, 1), (None, 1)]:
            with self.subTest(code=code), patch('time.sleep') as sleep, \
                    patch.object(type(self.backup), 'replace', side_effect=denied(code)) as call:
                with self.assertRaises(PermissionError):
                    restore_binary(*self.args)
                self.assertEqual(call.call_count, attempts)
                self.assertEqual(sleep.call_count, attempts - 1)
                self.assertEqual(self.backup.read_bytes(), b'old')
                self.assertEqual(self.installed.read_bytes(), b'new')

    def test_never_clobber_changes_while_waiting(self):
        for changed in self.args[:2]:
            def change(_):
                changed.write_bytes(b'other')

            with self.subTest(changed=changed.name), patch('time.sleep', side_effect=change), \
                    patch.object(type(self.backup), 'replace', side_effect=denied(5)) as call:
                before = changed.read_bytes()
                with self.assertRaisesRegex(RuntimeError, 'changed'):
                    restore_binary(*self.args)
                self.assertEqual(call.call_count, 1)
                self.assertEqual(changed.read_bytes(), b'other')
                changed.write_bytes(before)

    def test_ambiguous_result_is_not_replayed(self):
        real_replace = self.backup.replace

        def moved(target):
            real_replace(target)
            raise denied(5)

        with patch.object(type(self.backup), 'replace', side_effect=moved) as call:
            with self.assertRaises(OSError):
                restore_binary(*self.args)
            self.assertEqual(call.call_count, 1)
        self.assertFalse(self.backup.exists())
        self.assertEqual(self.installed.read_bytes(), b'old')


if __name__ == '__main__':
    unittest.main()
