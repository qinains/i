#!/usr/bin/env python3
"""Build the public static site and copy only verified application assets."""
import argparse
import hashlib
import html
import json
from pathlib import Path
import re
import shutil
import tempfile
from urllib.parse import parse_qsl, quote, urlencode, urlsplit, urlunsplit

ROOT = Path(__file__).resolve().parent.parent
REPOSITORY = "https://github.com/qinains/i"
PUBLIC_ORIGIN = "https://i.lninl.com"
EXCLUDED = {"tools-composer-verification.md", "dependency-size-history.md", "dependency-audit.md", "dependency-size.md", "size-report.md"}
FEATURED = ["index", "system-overview", "plugin-development", "wasm-plugin-reference", "plugins", "wasm", "deployment", "chatgpt-login", "providers", "file-tools", "cors-extension", "site-deployment", "opfs-concurrency"]
DEFAULT_LOCALE = "zh-CN"
LOGIN_URL = "/docs/chatgpt-login/"
LANDINGS = {"/", "/plugins/", "/downloads/"}
GUIDES = {
    "/docs/deployment/": ("home.install", "desktop", "i setup\ni start -C /path/to/project"),
    "/docs/wasm/": ("home.browser_guide", "browser", ""),
    "/docs/plugin-development/": ("site.develop", "plugin", "rustup target add wasm32-unknown-unknown\nsh scripts/build_wasm_plugin.sh examples/wasm-word-count dist/plugins"),
    "/docs/cors-extension/": ("home.cors", "cors", ""),
}
ENGLISH_DOCS = {
    "compaction.md", "composer.md", "console.md", "CORDIS_ARCHITECTURE.md", "cordis-runtime.md",
    "file-tools.md", "licenses.md", "native-connection-helpers.md", "network.md",
    "opfs-concurrency.md", "verification.md", "wasm-size.md",
}


def localized_url(url, code):
    if code == DEFAULT_LOCALE:
        return url
    if url == LOGIN_URL:
        return f"{url}{code}/"
    return f"/{code}{url}"


def localize_links(text, routes, code, origin):
    def replace(match):
        parsed = urlsplit(html.unescape(match[1]))
        if parsed.netloc and f"{parsed.scheme}://{parsed.netloc}" not in (origin, PUBLIC_ORIGIN):
            return match[0]
        if parsed.path == "/app/":
            params = dict(parse_qsl(parsed.query, keep_blank_values=True))
            params["lang"] = code
            path, query = parsed.path, urlencode(params)
        elif parsed.path in routes:
            path, query = localized_url(parsed.path, code), parsed.query
        else:
            return match[0]
        url = urlunsplit(("", "", path, query, parsed.fragment))
        return f'href="{html.escape(url, quote=True)}"'
    return re.sub(r'(?<![\w-])href="((?:/(?!/)|https://)[^"]*)"', replace, text)


def render(template, copy, **markup):
    return re.sub(r"\{\{([\w.]+)\}\}", lambda match: markup[match[1]] if match[1] in markup
                  else html.escape(copy[match[1]], quote=True), template)


def read_site_copy(languages):
    catalogs = {}
    for language in languages:
        code = language["code"]
        groups = json.loads((ROOT / "site/locales" / f"{code}.json").read_text())
        catalogs[code] = {f"{group}.{key}": value for group, messages in groups.items() for key, value in messages.items()}
    schema = catalogs[DEFAULT_LOCALE].keys()
    for code, copy in catalogs.items():
        if copy.keys() != schema or any(not isinstance(value, str) or not value.strip() for value in copy.values()):
            raise SystemExit(f"Incomplete website messages: {code}")
        if copy["plugins.loaded"].count("{count}") != 1 or copy["downloads.version"].count("{version}") != 1:
            raise SystemExit(f"Invalid website message placeholders: {code}")
    return catalogs


def starter(page, copy):
    title_key, guide_key, commands = GUIDES[page]
    key = f"quickstart.{guide_key}"
    command_block = f'<pre dir="ltr"><code>{html.escape(commands)}</code></pre>' if commands else ""
    return render('<aside class="quickstart" aria-label="{{quickstart.title}}"><p><strong>{{TITLE}}</strong></p>'
                  f'<p>{{{{{key}}}}}</p>{{{{COMMANDS}}}}'
                  '<p><a href="#main-source">{{quickstart.reference}}</a></p></aside>',
                  copy, TITLE=html.escape(copy[title_key]), COMMANDS=command_block)


def docs_hub(copy, login_title):
    listing = []
    for base, (title, key, _) in GUIDES.items():
        listing.append(render(f'<li><a href="{base}">{{{{LABEL}}}}</a><p>{{{{quickstart.{key}}}}}</p></li>',
                              copy, LABEL=html.escape(copy[title])))
    listing.append(f'<li><a href="{LOGIN_URL}">{html.escape(login_title)}</a></li>')
    return render('<article><h1>{{site.docs}}</h1><h2>{{quickstart.title}}</h2><ul>{{GUIDES}}</ul></article>',
                  copy, GUIDES="".join(listing))


def slug(text):
    return re.sub(r"[^\w\-\u4e00-\u9fff]+", "-", text.lower()).strip("-")


def route(path):
    path = path.resolve()
    if path == ROOT / "LICENSE":
        return "/license/"
    if path in [ROOT / "CONTRIBUTING.md", ROOT / "SECURITY.md"]:
        return "/docs/" + path.stem.lower() + "/"
    if path.name == "README.zh-CN.md" and path.parent == ROOT:
        return "/docs/overview-zh/"
    if path.name == "README.md" and path.parent == ROOT:
        return "/docs/overview/"
    if path.parent == ROOT / "docs" and path.suffix == ".md" and path.name not in EXCLUDED:
        return "/docs/" + ("" if path.stem == "index" else path.stem + "/")
    return None


def href(target, source):
    parsed = urlsplit(target)
    if parsed.scheme:
        return target if parsed.scheme in ["https", "http", "mailto"] else "#"
    if target.startswith("//"):
        return "#"
    if not parsed.path:
        return target
    path = (source.parent / parsed.path).resolve()
    if not path.is_relative_to(ROOT):
        return "#"
    public = route(path) if path.is_file() else None
    if public:
        return public + ("#" + parsed.fragment if parsed.fragment else "")
    return REPOSITORY + "/blob/main/" + quote(str(path.relative_to(ROOT))) + ("#" + parsed.fragment if parsed.fragment else "")


def inline(text, source):
    parts = re.split(r"(`[^`]+`|!\[[^\]]*\]\([^)]+\)|\[[^\]]+\]\([^)]+\)|\*\*[^*]+\*\*)", text)
    result = []
    for part in parts:
        if part.startswith("`") and part.endswith("`"):
            result.append("<code>" + html.escape(part[1:-1]) + "</code>")
        elif part.startswith("!["):
            match = re.fullmatch(r"!\[([^\]]*)\]\(([^)]+)\)", part)
            result.append(html.escape(match[1]) if match else html.escape(part))
        elif part.startswith("["):
            match = re.fullmatch(r"\[([^\]]+)\]\(([^)]+)\)", part)
            result.append(f'<a href="{html.escape(href(match[2], source), quote=True)}">{html.escape(match[1])}</a>' if match else html.escape(part))
        elif part.startswith("**") and part.endswith("**"):
            result.append("<strong>" + html.escape(part[2:-2]) + "</strong>")
        else:
            result.append(html.escape(part))
    return "".join(result)


def markdown(text, source, copy):
    lines = text.splitlines(); result = []; toc = []; index = 0; identifiers = {}
    while index < len(lines):
        line = lines[index]
        if not line.strip():
            index += 1; continue
        if line.startswith("```"):
            language = line[3:].strip(); code = []; index += 1
            while index < len(lines) and not lines[index].startswith("```"):
                code.append(lines[index]); index += 1
            result.append(f'<div class="code-block"><span>{html.escape(language or "text")}</span><pre><code>{html.escape(chr(10).join(code))}</code></pre></div>'); index += 1; continue
        heading = re.match(r"^(#{1,6})\s+(.+)$", line)
        if heading:
            level, title = len(heading[1]), heading[2]; identifier = slug(title)
            identifiers[identifier] = identifiers.get(identifier, 0) + 1
            if identifiers[identifier] > 1:
                identifier += "-" + str(identifiers[identifier])
            result.append(f'<h{level} id="{html.escape(identifier)}">{inline(title, source)}<a class="anchor" href="#{html.escape(identifier)}" aria-label="{html.escape(copy["site.section_link"])}">#</a></h{level}>')
            if 2 <= level <= 3:
                toc.append((level, title, identifier))
            index += 1; continue
        if line.startswith("|") and index + 1 < len(lines) and re.match(r"^\|[\s:|\-]+\|?$", lines[index + 1]):
            cells = lambda value: [inline(cell.strip(), source) for cell in value.strip().strip("|").split("|")]
            table = '<div class="table-scroll"><table><thead><tr>' + "".join("<th>" + cell + "</th>" for cell in cells(line)) + "</tr></thead><tbody>"; index += 2
            while index < len(lines) and lines[index].startswith("|"):
                table += "<tr>" + "".join("<td>" + cell + "</td>" for cell in cells(lines[index])) + "</tr>"; index += 1
            result.append(table + "</tbody></table></div>"); continue
        item = re.match(r"^\s*(?:[-*]|\d+\.)\s+(.+)$", line)
        if item:
            ordered = bool(re.match(r"^\s*\d+\.", line)); tag = "ol" if ordered else "ul"; items = []
            while index < len(lines):
                item = re.match(r"^\s*(?:[-*]|\d+\.)\s+(.+)$", lines[index])
                if not item:
                    break
                items.append("<li>" + inline(item[1], source) + "</li>"); index += 1
            result.append(f"<{tag}>" + "".join(items) + f"</{tag}>"); continue
        if line.strip() in ["---", "***"]:
            result.append("<hr>"); index += 1; continue
        paragraph = []
        while index < len(lines) and lines[index].strip() and not re.match(r"^(#{1,6}\s|```|\||\s*[-*]\s|\s*\d+\.\s)", lines[index]):
            paragraph.append(lines[index]); index += 1
        if not paragraph:
            paragraph.append(lines[index]); index += 1
        result.append("<p>" + inline(" ".join(paragraph), source) + "</p>")
    return "\n".join(result), toc


def copy_downloads(destination):
    directory = ROOT / "clients/web/app/downloads"
    metadata = directory / "cors-helper.json"
    if metadata.is_symlink():
        raise SystemExit("Download metadata must not be a symbolic link")
    manifest = json.loads(metadata.read_text())
    version = manifest["version"]
    declared = json.loads((ROOT / "extensions/cors-helper/manifest.json").read_text())["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version) or version != declared:
        raise SystemExit("Invalid or stale extension version; rebuild the browser assets")
    packages = manifest["packages"]
    if len(packages) != 3 or {item["browser"] for item in packages} != {"chromium", "firefox", "safari"}:
        raise SystemExit("Invalid extension package list")
    destination.mkdir(parents=True, exist_ok=True)
    for item in packages:
        name = f'lninl-helper-{item["browser"]}-{version}.zip'
        if item["file"] != name:
            raise SystemExit("Invalid extension package filename")
        source = directory / name
        if source.is_symlink() or not source.is_file():
            raise SystemExit("Invalid extension package: " + name)
        data = source.read_bytes()
        if len(data) != item["bytes"] or hashlib.sha256(data).hexdigest() != item["sha256"]:
            raise SystemExit("Extension package checksum mismatch: " + name)
        (destination / name).write_bytes(data)
    shutil.copyfile(metadata, destination / metadata.name)
    return {f'{item["browser"].upper()}_EXTENSION_URL': f'/downloads/{item["file"]}' for item in packages}


def client_downloads(release, copy):
    version = release["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Invalid client release version")
    formats = {
        "macos": ("macOS Apple Silicon", "aarch64-apple-darwin", f"i-{version}-macos-arm64-developer-id.dmg"),
        "windows": ("Windows x86-64", "x86_64-pc-windows-msvc", f"i-{version}-x86_64-pc-windows-msvc-min-size.zip"),
        "linux": ("Linux x86-64", "x86_64-unknown-linux-gnu", f"i-{version}-x86_64-unknown-linux-gnu-min-size.tar.gz"),
    }
    clients = release["clients"]
    if len(clients) != len(formats) or {client["platform"] for client in clients} != formats.keys():
        raise ValueError("Invalid client release platform list")
    rows = []
    for client in clients:
        label, target, filename = formats[client["platform"]]
        sha = client["sha256"]
        if client["target"] != target or client["file"] != filename or not re.fullmatch(r"[0-9a-f]{64}", sha):
            raise ValueError("Invalid client release asset")
        url = f"{REPOSITORY}/releases/download/v{version}/{filename}"
        rows.append(f'<li><a href="{url}" dir="ltr">{label}</a><p dir="ltr"><code>{filename}</code></p><p dir="ltr">SHA-256: <code>{sha}</code></p></li>')
    template = ('<article class="client-downloads"><h1>{{downloads.title}}</h1><p>{{VERSION}}</p>'
                '<p><a href="/app/">{{site.app}}</a></p><ul>{{ROWS}}</ul><p>{{downloads.note}}</p>'
                '<p><a href="{{RELEASE}}">{{downloads.release}}</a> · '
                '<a href="/docs/deployment/">{{home.install}}</a></p></article>')
    return render(template, copy, VERSION=html.escape(copy["downloads.version"].format(version=f"v{version}")),
                  ROWS="".join(rows), RELEASE=f"{REPOSITORY}/releases/tag/v{version}")


def main():
    parser = argparse.ArgumentParser(); parser.add_argument("--origin", default=PUBLIC_ORIGIN); args = parser.parse_args()
    origin = args.origin.rstrip("/")
    if not origin.startswith("https://"):
        raise SystemExit("Public origin must use HTTPS")
    documents = sorted(path for path in (ROOT / "docs").glob("*.md") if path.name not in EXCLUDED)
    documents += [ROOT / "README.md", ROOT / "README.zh-CN.md", ROOT / "CONTRIBUTING.md", ROOT / "SECURITY.md", ROOT / "LICENSE"]
    languages = json.loads((ROOT / "locales/languages.json").read_text())
    names = {language["code"]: language for language in languages}
    catalogs = read_site_copy(languages)
    pages = {}
    for path in documents:
        text = path.read_text(); title = next((line.lstrip("# ") for line in text.splitlines() if line.startswith("# ")), path.stem)
        code = "en" if path.name in ENGLISH_DOCS or path in (ROOT / "README.md", ROOT / "CONTRIBUTING.md", ROOT / "SECURITY.md", ROOT / "LICENSE") else DEFAULT_LOCALE
        pages[route(path)] = {"source": path, "title": title, "text": text, "lang": code}
    translated_docs = {base: {pages[base]["lang"]: pages[base]} for base in [LOGIN_URL, *GUIDES]}
    for language in languages:
        code = language["code"]
        if code == DEFAULT_LOCALE:
            continue
        for base, variants in translated_docs.items():
            source = ROOT / "docs/translations" / code / pages[base]["source"].name
            if base != LOGIN_URL and not source.is_file():
                continue
            text = source.read_text()
            title = next(line.removeprefix("# ") for line in text.splitlines() if line.startswith("# "))
            variants[code] = {"source": source, "title": title, "text": text, "lang": code}
    by_slug = {page["source"].stem.lower(): url for url, page in pages.items()}
    featured = [by_slug[key] for key in FEATURED]
    routes = pages.keys() | LANDINGS
    template = (ROOT / "site/template.html").read_text()
    home_template = (ROOT / "site/home.html").read_text()
    plugins_template = (ROOT / "site/plugins.html").read_text()
    releases = json.loads((ROOT / "site/releases.json").read_text())
    output = ROOT / "dist/site"
    output.parent.mkdir(exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix="site-", dir=output.parent))
    extension_urls = copy_downloads(staging / "downloads")
    urls = ["/app/"]
    rendered_docs = {}
    for language in languages:
        code, direction = language["code"], language["dir"]
        copy = catalogs[code]
        selected_pages = {**pages, **{base: variants[code] for base, variants in translated_docs.items() if code in variants}}
        index_url = localized_url("/search-index.json", code)
        locale_template = localize_links(template, routes, code, origin)

        def language_menu(base):
            links = []
            for other in languages:
                locale = other["code"]
                current = ' aria-current="true"' if locale == code else ""
                links.append(f'<a href="{localized_url(base, locale)}" hreflang="{locale}" '
                             f'lang="{locale}" dir="{other["dir"]}"{current}>{html.escape(other["name"])}</a>')
            return (f'<details class="language-menu"><summary>{html.escape(copy["site.language"])}</summary>'
                    f'<nav aria-label="{html.escape(copy["site.language"])}">{"".join(links)}</nav></details>')

        def emit(base, title, body, sidebar="", toc=""):
            url = localized_url(base, code)
            locales = names if base in LANDINGS or base == "/docs/" else translated_docs.get(base, {})
            translated = code in locales
            canonical = url if translated else base
            alternates = ""
            if translated:
                alternates = "".join(
                    f'<link rel="alternate" hreflang="{locale}" href="{html.escape(origin + localized_url(base, locale))}">'
                    for locale in locales
                ) + f'<link rel="alternate" hreflang="x-default" href="{html.escape(origin + base)}">'
            if translated or code == DEFAULT_LOCALE:
                urls.append(url)
            destination = staging / url.lstrip("/") / "index.html"
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_text(render(
                locale_template, copy, TITLE=html.escape(title), CANONICAL=html.escape(origin + canonical),
                ALTERNATES=alternates, BODY=localize_links(body, routes, code, origin), SIDEBAR=sidebar, TOC=toc,
                LAYOUT="documentation" if sidebar else "landing",
                CATALOG_CONNECT=" https://qinains.github.io" if base == "/plugins/" else "",
                LANGUAGE=code, DIRECTION=direction, LANGUAGE_MENU=language_menu(base), SEARCH_INDEX=index_url,
            ))

        def sidebar_link(base):
            page = selected_pages[base]
            if code != DEFAULT_LOCALE and (base == "/docs/" or base in GUIDES and page["lang"] != code):
                locale, title = code, copy[GUIDES[base][0]] if base in GUIDES else copy["site.docs"]
            else:
                locale, title = page["lang"], page["title"]
            return (f'<a href="{localized_url(base, code)}" lang="{locale}" dir="{names[locale]["dir"]}">'
                    f'{html.escape(title)}</a>')

        sidebar = (f'<details class="docs-menu" open><summary>{html.escape(copy["site.contents"])}</summary>'
                   f'<nav aria-label="{html.escape(copy["site.docs"])}">'
                   + "".join(map(sidebar_link, featured))
                   + f'<details><summary>{html.escape(copy["site.all_docs"])}</summary>'
                   + "".join(sidebar_link(base) for base in selected_pages if base not in featured)
                   + "</details></nav></details>")
        helper_brand = '<bdi class="helper-brand" dir="ltr">ln<span>i</span>nl helper</bdi>'
        helper_guide = html.escape(copy["home.cors"]).replace("lninl helper", helper_brand)
        emit("/", "i · lninl — " + copy["home.hero"], render(home_template, copy, HELPER_GUIDE=helper_guide, **extension_urls))
        emit("/plugins/", copy["plugins.title"] + " · i", render(plugins_template, copy))
        emit("/downloads/", copy["downloads.title"] + " · i", client_downloads(releases, copy))
        for base, page in selected_pages.items():
            if base == "/docs/" and code != DEFAULT_LOCALE:
                emit(base, copy["site.docs"] + " · i", docs_hub(copy, selected_pages[LOGIN_URL]["title"]), sidebar)
                continue
            locale = page["lang"]
            source = page["source"]
            if source not in rendered_docs:
                rendered_docs[source] = markdown(page["text"], source, catalogs[locale])
            body, sections = rendered_docs[source]
            toc = (f'<nav aria-label="{html.escape(copy["site.on_page"])}"><strong>{html.escape(copy["site.on_page"])}</strong>'
                   + "".join(f'<a class="level-{level}" href="#{html.escape(identifier)}" lang="{locale}" '
                             f'dir="{names[locale]["dir"]}">{html.escape(title)}</a>' for level, title, identifier in sections)
                   + "</nav>")
            note = (f'<p class="translation-note">{html.escape(copy["site.original"])} '
                    f'<bdi lang="{locale}">{html.escape(names[locale]["name"])}</bdi></p>') if locale != code else ""
            edit_url = f'{REPOSITORY}/edit/main/{quote(str(source.relative_to(ROOT)))}'
            summary = starter(base, copy) if base in GUIDES and locale != code else ""
            title = copy[GUIDES[base][0]] if summary else page["title"]
            emit(base, title + " · i", summary + note + f'<article id="main-source" lang="{locale}" dir="{names[locale]["dir"]}">{body}</article>'
                 + f'<p class="source-link"><a href="{edit_url}">{html.escape(copy["site.edit"])}</a></p>', sidebar, toc)
        index = [
            {"title": page["title"], "text": page["text"], "url": localized_url(base, code),
             "lang": page["lang"], "dir": names[page["lang"]]["dir"]}
            for base, page in selected_pages.items()
        ]
        if code != DEFAULT_LOCALE:
            for entry, base in zip(index, selected_pages):
                if base == "/docs/":
                    entry.update(title=copy["site.docs"], text=" ".join(copy[f"quickstart.{g[1]}"] for g in GUIDES.values()),
                                 lang=code, dir=direction)
                elif base in GUIDES and entry["lang"] != code:
                    title, key, _ = GUIDES[base]
                    entry.update(title=copy[title], text=f'{copy[f"quickstart.{key}"]}\n{entry["text"]}', lang=code, dir=direction)
        index.sort(key=lambda page: page["lang"] != code)
        (staging / index_url.lstrip("/")).write_text(json.dumps(index, ensure_ascii=False))
    shutil.copytree(ROOT / "site/assets", staging / "assets")
    shutil.copyfile(ROOT / "THIRD_PARTY_LICENSES.txt", staging / "third-party-licenses.txt")
    (staging / "sitemap.xml").write_text('<?xml version="1.0" encoding="UTF-8"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">' + "".join("<url><loc>" + html.escape(origin + url) + "</loc></url>" for url in urls) + "</urlset>")
    (staging / "robots.txt").write_text("User-agent: *\nAllow: /\nSitemap: " + origin + "/sitemap.xml\n")
    (staging / "CNAME").write_text(urlsplit(origin).hostname + "\n"); (staging / ".nojekyll").write_text("")
    manifest = json.loads((ROOT / "clients/web/app/assets.json").read_text())
    expected = {item["url"]: item["sha256"] for item in manifest["precache"] + manifest["lazy"]}
    for name in manifest["assets"] + ["assets.json"]:
        source = (ROOT / "clients/web/app" / name).resolve()
        if not source.is_relative_to(ROOT / "clients/web/app") or not source.is_file():
            raise SystemExit("Invalid public asset: " + name)
        if name in expected and hashlib.sha256(source.read_bytes()).hexdigest() != expected[name]:
            raise SystemExit("Stale application build; rebuild before publishing: " + name)
        target = staging / "app" / name; target.parent.mkdir(parents=True, exist_ok=True); shutil.copyfile(source, target)
    shutil.copyfile(staging / "app/icons/wordmark.svg", staging / "assets/wordmark.svg")
    (staging / ".harness-site-build").write_text("generated\n")
    if output.exists():
        if not (output / ".harness-site-build").is_file():
            raise SystemExit("Refusing to replace an unrecognized output directory")
        shutil.rmtree(output)
    staging.rename(output)
    print(f"Built site in {len(languages)} languages and verified /app/ assets into {output}")


if __name__ == "__main__":
    main()
