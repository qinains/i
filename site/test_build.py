import html
import json
import subprocess
import tempfile
import unittest
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parent.parent


class LocalLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.paths = set()

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key in {"href", "src"} and value and value.startswith("/") and not value.startswith("//"):
                self.paths.add(unquote(urlsplit(value).path))


class WebsiteTests(unittest.TestCase):
    def test_public_site_and_app_share_one_wordmark(self):
        subprocess.run(["python3", str(ROOT / "scripts/build_site.py")], check=True)
        site = ROOT / "dist/site"
        self.assertEqual((site / "assets/wordmark.svg").read_bytes(),
                         (site / "app/icons/wordmark.svg").read_bytes())

    def test_unlisted_downloads_never_enter_the_public_site(self):
        with tempfile.NamedTemporaryFile(dir=ROOT / "clients/web/app/downloads", suffix="-private-canary.json") as canary:
            subprocess.run(["python3", str(ROOT / "scripts/build_site.py")], check=True)
            self.assertFalse((ROOT / "dist/site/downloads" / Path(canary.name).name).exists())

    def test_site_build(self):
        subprocess.run(["python3", str(ROOT / "scripts/build_site.py")], check=True)
        output = ROOT / "dist/site"
        self.assertEqual((output / "CNAME").read_text().strip(), "i.lninl.com")
        for page in output.rglob("*.html"):
            if page.is_relative_to(output / "app"):
                continue
            links = LocalLinks()
            links.feed(page.read_text())
            for path in links.paths:
                target = output / path.lstrip("/")
                if target.is_dir():
                    target /= "index.html"
                self.assertTrue(target.is_file(), f"{page.relative_to(output)} -> {path}")
        fleet = (output / "docs/fleet-threads/index.html").read_text()
        self.assertIn('href="/docs/fleet-autonomy.goal/"', fleet)
        for name in ("fleet-autonomy.verify.json", "fleet-autonomy.bench.json"):
            self.assertIn(f'href="https://github.com/qinains/i/blob/main/docs/{name}"', fleet)
        plugin_page = (output / "plugins/index.html").read_text()
        self.assertIn("/app/?view=plugins", plugin_page)
        self.assertIn("connect-src 'self' https://qinains.github.io;", plugin_page)
        self.assertIn("connect-src 'self';", (output / "index.html").read_text())
        self.assertTrue((output / "app/plugins/catalog.js").is_file())
        release = json.loads((ROOT / "site/releases.json").read_text())
        cors = json.loads((output / "downloads/cors-helper.json").read_text())
        source_manifest = json.loads((ROOT / "extensions/cors-helper/manifest.json").read_text())
        self.assertEqual(cors["version"], source_manifest["version"])
        homepage = (output / "index.html").read_text()
        app_links = (output / "app/cors-downloads.js").read_text()
        for package in cors["packages"]:
            file = package["file"]
            self.assertIn(f'href="/downloads/{file}"', homepage)
            self.assertIn(f'"downloads/{file}"', app_links)
            with ZipFile(output / "downloads" / file) as archive:
                packaged = json.loads(archive.read("manifest.json"))
                self.assertEqual(packaged["name"], "lninl helper")
                self.assertEqual(packaged["action"]["default_title"], packaged["name"])
                self.assertEqual(packaged["permissions"], source_manifest["permissions"])
                if package["browser"] == "firefox":
                    self.assertEqual(packaged["browser_specific_settings"]["gecko"]["id"], "harness-cors-helper@lninl.local")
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
            prefix = "" if code == "zh-CN" else f"{code}/"
            route = f"docs/chatgpt-login/{'' if code == 'zh-CN' else code + '/'}"
            self.assertIn(f'href="/{route}" hreflang="{code}"', sign_in)
            page = (output / route / "index.html").read_text()
            self.assertIn(f'<html lang="{code}" dir="{direction}">', page)
            self.assertIn(f'https://i.lninl.com/{route}', page)
            copy = json.loads((ROOT / "site/locales" / f"{code}.json").read_text())
            self.assertIn('ln<span>i</span>nl helper', (output / prefix / "index.html").read_text())
            expected = {
                prefix: copy["home"]["hero"],
                f"{prefix}downloads/": copy["downloads"]["title"],
                f"{prefix}plugins/": copy["plugins"]["title"],
            }
            for landing, heading in expected.items():
                with self.subTest(locale=code, landing=landing):
                    rendered = (output / landing / "index.html").read_text()
                    self.assertIn(f'<html lang="{code}" dir="{direction}">', rendered)
                    self.assertIn(html.escape(heading), rendered)
                    self.assertIn(f'<a href="/{prefix}downloads/">', rendered)
                    self.assertIn(f'<a href="/{prefix}plugins/">', rendered)
                    self.assertIn(f'<link rel="canonical" href="https://i.lninl.com/{landing}">', rendered)
                    self.assertIn('rel="alternate" hreflang="x-default"', rendered)
                    self.assertIn(html.escape(copy["site"]["search_empty"]), rendered)
                    self.assertIn(f'data-index="/{prefix}search-index.json"', rendered)
                    self.assertIn(f'lang={code}', rendered)
                    self.assertNotIn("{{site.", rendered)
            index = json.loads((output / prefix / "search-index.json").read_text())
            login = next(entry for entry in index if entry["url"].startswith("/docs/chatgpt-login/"))
            self.assertEqual((login["url"], login["lang"], login["dir"]), ("/" + route, code, direction))
            self.assertIn(login["title"], login["text"])
            self.assertIn(f'href="/{prefix}docs/"', page)
            reference = (output / prefix / "docs/wasm/index.html").read_text()
            article_lang = "en" if code == "en" else "zh-CN"
            canonical = "/en/docs/wasm/" if code == "en" else "/docs/wasm/"
            self.assertIn(f'<article id="main-source" lang="{article_lang}" dir="ltr">', reference)
            self.assertIn(f'<link rel="canonical" href="https://i.lninl.com{canonical}">', reference)
            if prefix:
                if code == "en":
                    self.assertNotIn('class="translation-note"', reference)
                    for guide in ("deployment", "wasm", "plugin-development", "cors-extension"):
                        translated = (output / f"en/docs/{guide}/index.html").read_text()
                        self.assertIn('<article id="main-source" lang="en" dir="ltr">', translated)
                        self.assertIn(f'href="https://i.lninl.com/en/docs/{guide}/"', translated)
                        self.assertIn(f'/docs/translations/en/{guide}.md', translated)
                else:
                    self.assertIn('class="translation-note"', reference)
                    self.assertIn(html.escape(copy["quickstart"]["browser"]), reference)
                    self.assertIn('href="#main-source"', reference)
                hub = (output / prefix / "docs/index.html").read_text()
                self.assertIn(html.escape(copy["quickstart"]["title"]), hub)
                self.assertIn(f'href="/{prefix}docs/deployment/"', hub)
                self.assertTrue(any(entry["lang"] == code and copy["quickstart"]["browser"] in entry["text"]
                                    for entry in index))
            publishing = (output / prefix / "docs/plugin-publishing/index.html").read_text()
            self.assertIn(f'<a href="/{prefix}plugins/">插件目录</a>', publishing)


if __name__ == "__main__":
    unittest.main()
