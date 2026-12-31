#!/usr/bin/env python3
"""Create a source-only release snapshot without copying local Git history."""
import hashlib
import argparse
import json
from pathlib import Path
import shutil
import tempfile

ROOT = Path(__file__).resolve().parent.parent
DIRECTORIES = {".github", "adapters", "assets", "benches", "completions", "crates", "docs", "examples", "extensions", "locales", "plugins", "scripts", "server", "site", "apps", "tests", "third_party", "tools", "clients"}
FILES = {".gitattributes", ".gitignore", ".gitleaks.toml", "AGENTS.md", "CHANGELOG.md", "Cargo.toml", "Cargo.lock", "LICENSE", "THIRD_PARTY_LICENSES.txt", "README.md", "README.zh-CN.md", "CONTRIBUTING.md", "SECURITY.md"}
SKIP_PARTS = {".git", ".i", ".1k", ".gstack", ".superpowers", "superpowers", "target", "dist", "node_modules", "__pycache__", "test-results", "playwright-report", "xcuserdata"}
SKIP_PATHS = {"examples/plugins.json", "docs/tools-composer-verification.md", "docs/dependency-size-history.md", "clients/web/app/pkg", "clients/web/app/plugin-pkg", "clients/web/app/assets.json", "clients/web/app/service-worker.js", "clients/web/app/downloads", "clients/web/app/icons/icon-192.png", "clients/web/app/icons/icon-512.png"}


SKIP_PATHS |= {"docs/dependency-audit.md", "docs/dependency-size.md", "docs/size-report.md"}
SKIP_PATHS.add("clients/web/app/plugins/vendor")
SKIP_PATHS.add("plugins/wasm-protocol/pkg")
SKIP_PATHS |= {"clients/web/app/locale-catalog.js", "clients/web/app/locale-index.js", "clients/web/app/locale-packs"}
SKIP_PATHS |= {"clients/web/app/LICENSE.txt", "clients/web/app/THIRD_PARTY_LICENSES.txt"}
SKIP_PATHS |= {
    "clients/web/app/markdown.js",
    "clients/web/app/chat-ui.js",
    "clients/web/app/chat-ui.css",
    "clients/web/app/cors-downloads.js",
}
SKIP_PATHS |= {
    "docs/product",
    "scripts/check_product_delivery.mjs",
    "scripts/check_delivery_cost.mjs",
    "scripts/delivery_cost.mjs",
    "scripts/delivery_cost.test.mjs",
}


def included(relative):
    if not relative.parts or (relative.as_posix() not in FILES and relative.parts[0] not in DIRECTORIES):
        return False
    if any(part in SKIP_PARTS for part in relative.parts):
        return False
    if any(parent.as_posix() in SKIP_PATHS for parent in (relative, *relative.parents)):
        return False
    if relative.parent == Path("clients/web/app") and relative.match("manifest.*.webmanifest"):
        return False
    if relative.name == ".DS_Store" or relative.name.startswith(".env"):
        return False
    return not relative.name.endswith((".pyc", ".local.json", ".pem", ".key", ".log", ".swp", ".profraw", ".profdata"))


def source_files(source):
    paths = []

    def visit(path):
        if path.is_symlink():
            raise SystemExit("Release source must not contain symbolic links: " + path.name)
        if path.is_dir():
            for child in path.iterdir():
                if included(child.relative_to(ROOT)):
                    visit(child)
        else:
            paths.append(path)

    visit(source)
    return sorted(paths)


def inventory_entry(relative, target):
    return {"path": relative.as_posix(), "sha256": hashlib.sha256(target.read_bytes()).hexdigest()}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--destination", default="dist/release-source", help="fresh snapshot path inside dist/")
    args = parser.parse_args(argv)
    destination = (ROOT / args.destination).resolve()
    dist = (ROOT / "dist").resolve()
    if destination == dist or not destination.is_relative_to(dist):
        raise SystemExit("Release snapshot must be inside dist/")
    destination.parent.mkdir(exist_ok=True)
    if destination.exists():
        raise SystemExit("Release snapshot already exists; choose a fresh snapshot rather than overwrite an audited tree")
    staging = Path(tempfile.mkdtemp(prefix="release-source-", dir=destination.parent))
    inventory = []
    for name in sorted(FILES | DIRECTORIES):
        for path in source_files(ROOT / name):
            relative = path.relative_to(ROOT)
            if path.is_symlink():
                raise SystemExit("Release source must not contain symbolic links: " + str(relative))
            if not path.is_file():
                continue
            target = staging / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
            inventory.append(inventory_entry(relative, target))
    staging.rename(destination)
    inventory_name = "release-inventory.json" if destination.name == "release-source" else destination.name + "-inventory.json"
    (destination.parent / inventory_name).write_text(json.dumps(inventory, indent=2) + "\n")
    print(f"Exported {len(inventory)} source files to {destination}; not yet audited or published")


if __name__ == "__main__":
    main()
