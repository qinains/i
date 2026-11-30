import json
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class WebsiteTests(unittest.TestCase):
    def test_unlisted_downloads_never_enter_the_public_site(self):
        with tempfile.NamedTemporaryFile(dir=ROOT / "web/downloads", suffix="-private-canary.json") as canary:
            subprocess.run(["python3", str(ROOT / "scripts/build_site.py")], check=True)
            self.assertFalse((ROOT / "dist/site/downloads" / Path(canary.name).name).exists())

    def test_site_build(self):
        subprocess.run(["python3", str(ROOT / "scripts/build_site.py")], check=True)
        output = ROOT / "dist/site"
        plugin_page = (output / "plugins/index.html").read_text()
        self.assertIn("/app/?settings=plugins", plugin_page)
        self.assertIn("connect-src 'self' https://qinains.github.io;", plugin_page)
        self.assertIn("connect-src 'self';", (output / "index.html").read_text())
        self.assertTrue((output / "app/plugins/catalog.js").is_file())
        release = json.loads((ROOT / "site/releases.json").read_text())
        downloads = (output / "downloads/index.html").read_text()
        for client in release["clients"]:
            self.assertIn(f'https://github.com/qinains/i/releases/download/v{release["version"]}/{client["file"]}', downloads)
            self.assertIn(client["sha256"], downloads)
        self.assertIn("macos-arm64-developer-id.dmg", downloads)
        for target, source in [
            ("app/LICENSE.txt", "LICENSE"),
            ("app/THIRD_PARTY_LICENSES.txt", "THIRD_PARTY_LICENSES.txt"),
            ("third-party-licenses.txt", "THIRD_PARTY_LICENSES.txt"),
        ]:
            self.assertEqual((output / target).read_bytes(), (ROOT / source).read_bytes())
        for name in ["index.html", "docs/index.html", "docs/plugin-development/index.html", "docs/wasm-plugin-reference/index.html", "sitemap.xml", "search-index.json", "app/pkg/i_bg.wasm"]:
            self.assertTrue((output / name).is_file(), name)
        for name in ["app/tests", "app/node_modules", "docs/superpowers", "app/app.js.map"]:
            self.assertFalse((output / name).exists(), name)
        tutorial = (output / "docs/plugin-development/index.html").read_text()
        self.assertIn("build_wasm_plugin.sh", tutorial)
        self.assertIn("hplugin.zip", tutorial)
        self.assertIn('https://i.lninl.com/docs/plugin-development/', tutorial)
        self.assertNotIn('href="javascript:', tutorial)
        languages = json.loads((ROOT / "locales/languages.json").read_text())
        sign_in = (output / "docs/chatgpt-login/index.html").read_text()
        for language in languages:
            code, direction = language["code"], language["dir"]
            route = f"docs/chatgpt-login/{'' if code == 'zh-CN' else code + '/'}"
            self.assertIn(f'href="/{route}" hreflang="{code}"', sign_in)
            page = (output / route / "index.html").read_text()
            self.assertIn(f'<html lang="{code}" dir="{direction}">', page)
            self.assertIn(f'https://i.lninl.com/{route}', page)


if __name__ == "__main__":
    unittest.main()
