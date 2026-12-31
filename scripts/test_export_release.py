import importlib.util
import json
from pathlib import Path, PurePosixPath, PureWindowsPath
import runpy
import shutil
import sys
import unittest
import tempfile
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("export_release", Path(__file__).with_name("export_release.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ExportPolicyTests(unittest.TestCase):
    def test_inventory_uses_portable_paths_and_hashes_the_copied_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            target = Path(temporary) / "index.md"
            target.write_bytes(b"abc")
            expected = {
                "path": "docs/index.md",
                "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            }
            for relative in (PurePosixPath("docs/index.md"), PureWindowsPath(r"docs\index.md")):
                with self.subTest(relative=relative):
                    self.assertEqual(release.inventory_entry(relative, target), expected)

    def test_cli_exports_only_public_files_and_inventory_without_git(self):
        public = [
            ".gitleaks.toml", "AGENTS.md", "CHANGELOG.md", "docs/index.md",
            "scripts/export_release.py", "scripts/check_fleet_quality.mjs",
            "plugins/services/src/lib.rs", "clients/web/app/package-lock.json",
            "clients/web/app/manifest.webmanifest", "plugins/web/markdown.js",
        ]
        private = [
            "services/private-api/src/main.rs", "services/private-worker/src/lib.rs",
            "docs/product/records/internal.md", "scripts/check_product_delivery.mjs",
            "scripts/check_delivery_cost.mjs", "scripts/delivery_cost.mjs",
            "scripts/delivery_cost.test.mjs", "default_1.profraw", "apps/i/default_2.profraw",
            "default.profdata", "plugins/services/coverage/report.profdata",
            "clients/web/app/LICENSE.txt", "clients/web/app/THIRD_PARTY_LICENSES.txt",
            "clients/web/app/markdown.js", "clients/web/app/chat-ui.js",
            "clients/web/app/chat-ui.css", "clients/web/app/cors-downloads.js",
            "clients/web/app/manifest.zh-CN.webmanifest",
        ]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in public + private:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("fixture")
            script = root / "scripts/export_release.py"
            shutil.copy2(release.__file__, script)
            with patch.object(sys, "argv", [str(script)]):
                runpy.run_path(str(script), run_name="__main__")
            snapshot = root / "dist/release-source"
            files = {p.relative_to(snapshot).as_posix() for p in snapshot.rglob("*") if p.is_file()}
            inventory = json.loads((root / "dist/release-inventory.json").read_text())
            self.assertEqual(files, set(public))
            self.assertEqual({item["path"] for item in inventory}, files)
            for name in private:
                self.assertFalse(release.included(Path(name)), name)

    def test_private_directories_are_pruned_before_descent(self):
        self.assertFalse(release.included(Path(".")))
        self.assertFalse(release.included(Path("docs/.DS_Store")))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "docs/product").mkdir(parents=True)
            (root / "docs/product/internal.md").write_text("fixture")

            def public_children(path):
                self.assertEqual(path, root / "docs")
                return [path / "product"]

            with patch.object(release, "ROOT", root), patch.object(Path, "iterdir", public_children):
                self.assertEqual(release.source_files(root / "docs"), [])

    def test_nested_symlink_rejection_does_not_publish_snapshot(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "docs").mkdir()
            (root / "docs/alias").symlink_to(root / "services", target_is_directory=True)
            with patch.object(release, "ROOT", root), self.assertRaises(SystemExit):
                release.main([])
            self.assertFalse((root / "dist/release-source").exists())
            self.assertFalse((root / "dist/release-inventory.json").exists())

    def test_symlink_inserted_after_listing_is_not_copied(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "LICENSE"
            source.symlink_to(root / "private")
            with (
                patch.object(release, "ROOT", root),
                patch.object(release, "source_files", return_value=[source]),
                self.assertRaises(SystemExit),
            ):
                release.main([])
            self.assertFalse((root / "dist/release-source").exists())

    def test_fresh_named_snapshot_keeps_an_existing_audited_snapshot(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "dist/release-source").mkdir(parents=True)
            audited = root / "dist/release-source/keep.txt"
            audited.write_text("audited")
            (root / "LICENSE").write_text("fixture license")
            with patch.object(release, "ROOT", root), patch.object(release, "DIRECTORIES", set()), patch.object(release, "FILES", {"LICENSE"}):
                release.main(["--destination", "dist/final-source"])
                self.assertEqual((root / "dist/final-source/LICENSE").read_text(), "fixture license")
                self.assertEqual(audited.read_text(), "audited")
                self.assertTrue((root / "dist/final-source-inventory.json").is_file())
                with self.assertRaises(SystemExit):
                    release.main(["--destination", "dist/final-source"])
                with self.assertRaises(SystemExit):
                    release.main(["--destination", "outside"])
                with self.assertRaises(SystemExit):
                    release.main(["--destination", "dist"])

    def test_declared_bench_targets_are_included_in_source_releases(self):
        self.assertIn("benches", release.DIRECTORIES)
        self.assertTrue(release.included(Path("benches/benchmarks.rs")))
        self.assertTrue(release.included(Path("benches/performance.rs")))

    def test_native_runtime_and_pty_helper_are_exported_together(self):
        self.assertIn("tools", release.DIRECTORIES)
        for name in ["plugins/Cargo.toml", "plugins/catalog.rs", "clients/terminal/Cargo.toml", "clients/web/Cargo.toml", "crates/session/Cargo.toml", "plugins/tools/Cargo.toml", "plugins/runtime/Cargo.toml", "plugins/runtime/src/lib.rs", "tools/test-fixtures/Cargo.toml", "tools/test-fixtures/src/main.rs"]:
            self.assertTrue(release.included(Path(name)), name)

    def test_top_level_symlink_is_rejected_before_traversal(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "external").mkdir()
            (root / "assets").symlink_to(root / "external", target_is_directory=True)
            with self.assertRaises(SystemExit):
                release.source_files(root / "assets")

    def test_private_and_generated_files_are_excluded(self):
        for name in ["examples/plugins.json", "docs/superpowers/plan.md", "clients/web/app/node_modules/package/index.js", "clients/web/app/pkg/i.wasm", "examples/wasm-word-count/target/file", "clients/web/app/downloads/private.json", "server/.env", "plugins/key.local.json", "site/__pycache__/x.pyc", ".DS_Store"]:
            self.assertFalse(release.included(Path(name)), name)

    def test_source_tests_and_licenses_are_retained(self):
        self.assertIn("THIRD_PARTY_LICENSES.txt", release.FILES)
        self.assertIn("third_party", release.DIRECTORIES)
        for directory in ("crates", "apps", "clients", "plugins"):
            self.assertIn(directory, release.DIRECTORIES)
        self.assertNotIn("vendor", release.DIRECTORIES)
        for name in ["LICENSE", "third_party/licenses/index.json", "third_party/licenses/cordis-MIT.txt", "crates/context/Cargo.toml", "clients/web/app/module-lexer.LICENSE", "tests/network.rs", "examples/wasm-word-count/src/lib.rs", ".github/workflows/pages.yml"]:
            self.assertTrue(release.included(Path(name)), name)

    def test_generated_protocol_bindings_do_not_enter_source_snapshots(self):
        for name in ["plugins/wasm-protocol/pkg/.gitignore", "plugins/wasm-protocol/pkg/i_wasm_protocol.js", "plugins/wasm-protocol/pkg/i_wasm_protocol_bg.wasm"]:
            self.assertFalse(release.included(Path(name)), name)
        self.assertTrue(release.included(Path("plugins/wasm-protocol/src/lib.rs")))


if __name__ == "__main__":
    unittest.main()
