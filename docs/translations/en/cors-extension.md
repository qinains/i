# lninl helper: installation, build, and limits

lninl helper is an optional browser extension that currently assists with CORS, not an agent `.hplugin.zip`.
It starts disabled. Manifest V3 declarativeNetRequest rules change response
headers for one tab, one exact API URL, and the request page's origin. The
extension does not read, record, or forward keys, request bodies, or replies.

## Download and install

In the workbench, open **Settings → Model connection → Desktop browser CORS
extension**. The popup follows the browser's preferred languages, not
workbench settings. Unsupported languages fall back to English; the
extension manager uses the browser's own locale matching.

- **Chrome / Edge:** extract the Chromium ZIP, enable developer mode in the
  extension manager, and load the unpacked folder.
- **Firefox 142+:** select the Firefox package under **This Firefox → Load
  Temporary Add-on** in `about:debugging`. An unsigned development package
  lasts for the current browser session; permanent distribution needs
  Mozilla signing.
- **Safari:** the source ZIP is not a direct installer. Convert it into a
  container app in Xcode and enable the extension in Safari. The repository
  script also produces a macOS Xcode project ZIP. An iPhone requires a signed
  container app.

On the Harness tab, open the popup and paste the **full Request URL** shown in
settings, not just the API base URL. Grant site permissions for the workbench
and API, explicitly enable the tab, and retry manually. Keep the workbench in
**Direct** mode. Disable the rule when finished. Browser restarts leave the
extension disabled and do not replay requests.

## Build

```sh
python3 scripts/build_cors_extension.py
python3 scripts/build_cors_safari.py --build
npm ci --prefix clients/web/app
(cd clients/web/app && npx playwright install chromium firefox)
node extensions/cors-helper/test-browser.mjs
node extensions/cors-helper/test-firefox.mjs
```

The first command uses the standard library to create three reproducible
source ZIPs and SHA-256 metadata under `clients/web/app/downloads/`. The Safari command
needs macOS and Xcode; it generates a project ZIP and compiles an unsigned
container. Project identifiers and compiled results are not promised to be
byte-for-byte reproducible.

For unsigned development, Safari may require **Allow Unsigned Extensions**,
which resets on exit. Follow Apple's signing and distribution process for
production; the workbench does not install extensions. If the browser denies
a rule or permission, the extension reports failure rather than falling back
to a global rule.

## What this extension cannot fix

The server must already return a successful OPTIONS status. The extension
does not convert 401, 403, or 404 to 200; it does not change Authorization,
Origin, cookies, redirects, or TLS checks. Invalid credentials, quota, network
and certificate errors, and provider denials are not CORS header issues.
`file://` is not a supported workbench origin.

## Verification

- Chromium tests cover preflight, exact tab and URL isolation, unchanged 401
  responses, rejected OPTIONS, incremental SSE, and disabling the rule.
- A temporary installation in an isolated Firefox Nightly profile verifies
  Arabic text and RTL, native description resolution, and no pre-granted
  website access. It does not exercise the native permission dialog or CORS.
- The unsigned Xcode Release container builds for Safari. This does not
  verify the extension inside Safari, distribution signing, or iPhone
  installation. Chromium coverage likewise does not verify an Edge profile.

Manual Safari check: enable the extension in a test environment, check the
popup translation, Arabic RTL layout and permission-denied message, then disable it.

See the [Chrome DNR API](https://developer.chrome.com/docs/extensions/reference/api/declarativeNetRequest),
[Firefox temporary installation](https://extensionworkshop.com/documentation/develop/temporary-installation-in-firefox/),
and [Safari extension packaging](https://developer.apple.com/documentation/safariservices/packaging-a-web-extension-for-safari).
