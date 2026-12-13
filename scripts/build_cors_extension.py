#!/usr/bin/env python3
"""Create deterministic, source-only browser extension packages."""
import hashlib
import json
from pathlib import Path
import shutil
import struct
import zipfile
import zlib

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "extensions/cors-helper"
OUTPUT = ROOT / "clients/web/app/downloads"
STAGE = ROOT / "dist/cors-helper"
FILES = ["rules.js", "actions.js", "background.js", "popup.html", "popup.css", "popup.js", "popup-i18n.js", "README.md"]


def icon(size):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            mark = size * 0.42 <= x < size * 0.58 and (size * 0.2 <= y < size * 0.35 or size * 0.45 <= y < size * 0.8)
            rows.extend((80, 160, 255) if mark else (24, 30, 40))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    manifest = json.loads((SOURCE / "manifest.json").read_text())
    languages = json.loads((ROOT / "locales/languages.json").read_text())
    catalogs = {item["code"]: json.loads((SOURCE / "locales" / (item["code"] + ".json")).read_text()) for item in languages}
    schema = catalogs["en"].keys()
    if any(copy.keys() != schema or any(not isinstance(value, str) or not value.strip() for value in copy.values())
           for copy in catalogs.values()):
        raise SystemExit("Incomplete lninl helper locale")
    directions = {item["code"]: item["dir"] for item in languages}
    native_locales = {
        f"_locales/{code.replace('-', '_')}/messages.json": {
            "extensionDescription": {"message": copy["description"]},
        } for code, copy in catalogs.items()
    }
    if any(len(copy["description"]) > 132 for copy in catalogs.values()):
        raise SystemExit("lninl helper description exceeds 132 characters")
    locale_module = ("export const catalogs=" + json.dumps(catalogs, ensure_ascii=False, separators=(",", ":"))
                     + ";\nexport const directions=" + json.dumps(directions, separators=(",", ":")) + ";\n")
    packages = []
    for browser in ["chromium", "firefox", "safari"]:
        folder = STAGE / browser
        folder.mkdir(parents=True, exist_ok=True)
        variant = dict(manifest)
        if browser != "chromium":
            variant.pop("minimum_chrome_version", None)
            variant["background"] = {"scripts": ["background.js"]}
        if browser == "firefox":
            variant["browser_specific_settings"] = {"gecko": {"id": "harness-cors-helper@lninl.local", "strict_min_version": "142.0", "data_collection_permissions": {"required": ["none"]}}}
        for name in FILES:
            shutil.copyfile(SOURCE / name, folder / name)
        for name, copy in native_locales.items():
            path = folder / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(copy, ensure_ascii=False) + "\n", encoding="utf-8")
        (folder / "popup-locales.js").write_text(locale_module, encoding="utf-8")
        for size in [48, 128]:
            (folder / f"icon-{size}.png").write_bytes(icon(size))
        (folder / "manifest.json").write_text(json.dumps(variant, indent=2) + "\n")
        name = f"lninl-helper-{browser}-{manifest['version']}.zip"
        path = OUTPUT / name
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
            for filename in sorted(FILES + ["popup-locales.js", "manifest.json", "icon-48.png", "icon-128.png"] + list(native_locales)):
                info = zipfile.ZipInfo(filename, (2026, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.external_attr = 0o100644 << 16
                archive.writestr(info, (folder / filename).read_bytes())
        packages.append({"browser": browser, "file": name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "bytes": path.stat().st_size})
    (OUTPUT / "cors-helper.json").write_text(json.dumps({"version": manifest["version"], "packages": packages}, indent=2) + "\n")
    print(json.dumps(packages, indent=2))


if __name__ == "__main__":
    main()
