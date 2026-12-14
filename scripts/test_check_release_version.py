import hashlib
from pathlib import Path
import tempfile
import unittest

from check_release_version import TARGETS, archives, assemble, validate


class ReleaseVersionTests(unittest.TestCase):
    def test_only_complete_verified_target_matrix_can_be_staged(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for target in TARGETS:
                folder = root / 'artifacts' / f'packages-{target}'
                folder.mkdir(parents=True)
                for name in archives(target, '1.0.0'):
                    package = folder / name
                    package.write_bytes(b'archive')
                    digest = hashlib.sha256(b'archive').hexdigest()
                    (folder / (name + '.sha256')).write_text(f'{digest}  {name}\n')
            extra = folder / 'unexpected.zip'
            extra.touch()
            with self.assertRaises(ValueError):
                assemble(root, '1.0.0')
            extra.unlink()
            package.write_bytes(b'changed')
            with self.assertRaises(ValueError):
                assemble(root, '1.0.0')
            self.assertFalse((root / 'release').exists())
            package.write_bytes(b'archive')
            assemble(root, '1.0.0')
            self.assertEqual(len(list((root / 'release').iterdir())), 24)

    def test_matching_tags(self):
        for version in ("0.1.0", "1.2.3-rc.1", "1.2.3+build.4"):
            validate(f"v{version}", version)

    def test_rejects_branches_missing_tags_and_version_mismatches(self):
        for tag in ("", "main", "0.1.0", "v0.2.0", "v0.1.0\n"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                validate(tag, "0.1.0")


if __name__ == "__main__":
    unittest.main()
