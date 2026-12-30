<div align="center">

<img src="https://raw.githubusercontent.com/Skyvern-AI/rustwright/main/docs/assets/banner.png" alt="Rustwright — a drop-in replacement for Playwright" width="840" />

**A Rust rewrite of Playwright**, a popular browser automation library. Rustwright is interoperable with Playwright but runs on an in-process Rust CDP engine — **[2.6× faster](#benchmarks)** and **[70% less memory](https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#client-memory-form-fill-diagnostic)** (no Node driver), with no Playwright automation fingerprint. Alpha; Chromium-only.

[![status: alpha](https://img.shields.io/badge/status-alpha-orange)](#project-status)
[![tests](https://img.shields.io/github/actions/workflow/status/Skyvern-AI/rustwright/test.yml?label=tests)](https://github.com/Skyvern-AI/rustwright/actions/workflows/test.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue)](https://github.com/Skyvern-AI/rustwright/blob/main/LICENSE)
[![Python 3.9–3.14 + 3.15 pre-release](https://img.shields.io/badge/python-3.9%E2%80%933.14%20%2B%203.15%20pre--release-3776AB?logo=python&logoColor=white)](https://github.com/Skyvern-AI/rustwright/blob/main/pyproject.toml)
[![npm](https://img.shields.io/npm/v/rustwright?logo=npm&label=npm)](https://www.npmjs.com/package/rustwright)
[![Chromium only](https://img.shields.io/badge/browser-Chromium-4285F4?logo=googlechrome&logoColor=white)](#limitations)
[![Discord](https://img.shields.io/badge/Discord-join-5865F2?logo=discord&logoColor=white)](https://discord.gg/fG2XXEuQX3)
[![PyPI downloads](https://img.shields.io/pypi/dw/rustwright?logo=pypi&logoColor=white&label=pypi%20downloads)](https://pypi.org/project/rustwright/)
[![npm downloads](https://img.shields.io/npm/dw/rustwright?logo=npm&label=npm%20downloads)](https://www.npmjs.com/package/rustwright)
[![crates.io downloads](https://img.shields.io/crates/dr/rustwright?logo=rust&label=crates.io%20recent%20downloads)](https://crates.io/crates/rustwright)
[![rustwright-core downloads](https://img.shields.io/crates/dr/rustwright-core?logo=rust&label=rustwright-core%20recent%20downloads)](https://crates.io/crates/rustwright-core)
[![gem downloads](https://img.shields.io/gem/dt/rustwright?logo=rubygems&logoColor=white&label=gem%20downloads)](https://rubygems.org/gems/rustwright)
[![NuGet downloads](https://img.shields.io/nuget/dt/Rustwright?logo=nuget&label=nuget%20downloads)](https://www.nuget.org/packages/Rustwright/)
[![Maven Central](https://img.shields.io/maven-central/v/io.github.skyvern-ai/rustwright?logo=apachemaven&label=maven%20central)](https://central.sonatype.com/artifact/io.github.skyvern-ai/rustwright)
<!-- The MCP npm package (rustwright-mcp) publishes on the separate mcp-npm-v* tag family, not the v* release tag — only add its npm/dw badge once that tag has shipped. -->

</div>

---

## What is Rustwright?

Rustwright is a browser automation library for Python and Node.js that keeps the Playwright API you already know but drives Chromium from a **native Rust engine** speaking raw [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/) — no driver subprocess in the path.

```text
playwright-python:  your code ──pipe──► Node driver ──CDP──► Chromium
rustwright:         your code ────────── raw CDP ──────────► Chromium
```

## Quickstart

Rustwright is interoperable with Playwright — install it, change one import, and your existing code runs on the Rust engine.

**Python**

```bash
pip install rustwright
python -m rustwright install chromium
```

```diff
- from playwright.sync_api import sync_playwright
+ from rustwright.sync_api import sync_playwright

  with sync_playwright() as p:
      browser = p.chromium.launch(headless=True)
      page = browser.new_page()
      page.goto("https://example.com")
      print(page.title())
      browser.close()
```

**Node.js** (experimental)

Install from npm:

```bash
npm install rustwright
```

The Node binding drives an existing Chromium/Chrome — point Rustwright at it with `RUSTWRIGHT_CHROMIUM`, `CHROME`, or `CHROMIUM`. Prefer to build from source? `git clone` the repo and run `npm install && npm run build` in `node/`.

```diff
- import { chromium } from 'playwright';
+ import { chromium } from 'rustwright';

  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.goto('https://example.com');
  console.log(await page.title());
  await browser.close();
```

See the network-independent [`examples/quickstart.js`](https://github.com/Skyvern-AI/rustwright/blob/main/examples/quickstart.js) example. After building the Node binding from source, run it from the repository root with `node examples/quickstart.js`.

Only a subset of the API surface is bridged — see [Limitations](#limitations).

**Rust, Ruby, C#/.NET, Java, Go, and PHP** (alpha)

These bindings run the same engine. They expose a small API: launch Chromium, open a page, then `goto`, `click`, `fill`, `title`, `textContent`, `evaluate`, `screenshot`, and `close`. Each guide has a complete example.

| Language | Install | Requires | Guide |
| --- | --- | --- | --- |
| Rust | `cargo add rustwright` | Rust 1.85+ | [`rust-native/`](https://github.com/Skyvern-AI/rustwright/blob/main/rust-native/README.md) |
| Ruby | `gem install rustwright` | Ruby 2.6+ | [`ruby/`](https://github.com/Skyvern-AI/rustwright/blob/main/ruby/README.md) |
| C# / .NET | `dotnet add package Rustwright` | .NET 8+ | [`csharp/`](https://github.com/Skyvern-AI/rustwright/blob/main/csharp/README.md) |
| Java | Add `io.github.skyvern-ai:rustwright` from Maven Central | JDK 23+ | [`java/`](https://github.com/Skyvern-AI/rustwright/blob/main/java/README.md) |
| Go | `go get github.com/Skyvern-AI/rustwright/go` | Go 1.23+ and the C library | [`go/`](https://github.com/Skyvern-AI/rustwright/blob/main/go/README.md) |
| PHP | Use the [`php/`](https://github.com/Skyvern-AI/rustwright/tree/main/php) directory of this repository | PHP 8.1+ with `ext-ffi`, and the C library | [`php/`](https://github.com/Skyvern-AI/rustwright/blob/main/php/README.md) |

The Ruby, .NET, and Java packages include the native library, so they need no Rust toolchain. The Go module has no tagged release yet, so `go get` resolves to the latest commit. Go and PHP load the C library from a path. Build it first:

```bash
git clone https://github.com/Skyvern-AI/rustwright.git
cd rustwright
cargo build -p rustwright-capi --release --locked
# Linux: target/release/librustwright_capi.so
# macOS: target/release/librustwright_capi.dylib
```

These bindings do not download a browser. They use the path in `RUSTWRIGHT_CHROMIUM`, then a Playwright browser cache, then an installed Chrome or Chromium.

**CLI** (agent-focused)

Install the native `rustwright-cli` with one command:

```bash
curl -fsSL https://raw.githubusercontent.com/Skyvern-AI/rustwright/main/install.sh | sh
```

Then drive a persistent Chromium session from your shell or an agent loop:

```bash
rustwright-cli open https://example.com
rustwright-cli snapshot          # compact page tree with @eN refs
rustwright-cli click @e1
rustwright-cli close
```

See [`cli/README.md`](https://github.com/Skyvern-AI/rustwright/blob/main/cli/README.md) for the full command surface. For a Model Context Protocol
server, use the standalone [`rustwright-mcp`](https://github.com/Skyvern-AI/rustwright/tree/main/mcp) package.

## Why Rustwright?

<div align="center">

<img src="https://raw.githubusercontent.com/Skyvern-AI/rustwright/main/docs/assets/rustwright_vs_playwright_memory.gif" alt="70% less memory: library memory while both tools fill the same form. Rustwright peaks at 24 MiB, Playwright at 158 MiB." width="560" />

<img src="https://raw.githubusercontent.com/Skyvern-AI/rustwright/main/docs/assets/rustwright_vs_playwright_timing.gif" alt="2.6× faster: Rustwright and Playwright fill the same form side by side. Rustwright finishes in 0.87 s, Playwright in 2.22 s." width="560" />

<sub>Recorded on 21 December 2026 with Rustwright 0.3.3 and playwright-python 1.66.0. Both GIFs play at quarter speed; the clock shows real seconds. The end cards show one recorded pair; 2.6× is the <a href="https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#form-fill-speed">five-machine median</a>. The chart counts the library's own processes (Python and the Playwright driver), not the browser: this pair measured 85% less, and 70% is an <a href="https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#client-memory-form-fill-diagnostic">earlier measurement</a>.</sub>

</div>

- **No Node driver subprocess.** `playwright-python` launches and pipes to a bundled Node driver. Rustwright's engine is native — the browser-control code runs in-process.
- **Raw CDP, in Rust.** A from-scratch async CDP client — not a wrapper around another automation library.
- **No Playwright automation fingerprint.** The driver never loads, so its signatures never appear. See [Automation detection](#automation-detection).
- **Trusted input.** Clicks and typing always use real CDP input events (`Input.dispatchMouseEvent`), not synthetic `element.click()` DOM calls.
- **Cross-origin iframes (OOPIF).** Auto-attaches out-of-process iframe targets with flattened CDP sessions and routes `frame_locator()` across origins.
- **One engine, many languages.** The same Rust core backs the Python and Node bindings, and the alpha Rust, Ruby, C#/.NET, Java, Go, and PHP bindings.

## How it works

One Rust core — an async CDP client built on Tokio (WebSocket, with opt-in Unix-pipe transport) — talks to Chromium directly, and thin [PyO3](https://pyo3.rs) (Python) and [napi-rs](https://napi.rs) (Node) bindings expose it in-process. The two-line diagram above is the entire architecture.

Already have a Chromium/Chrome binary? Point Rustwright at it with `RUSTWRIGHT_CHROMIUM`, `CHROME`, or `CHROMIUM`.

## Browser automation for AI agents

Give an agent or shell script a browser through compact accessibility snapshots with element refs (`e1`, `e2`, …), instead of raw HTML or screenshots. Refs are session-scoped, never reused, and best-effort rather than a security boundary; snapshots include page values but mask password fields.

### MCP server — give your agent a browser

`rustwright-mcp` is a native Rust MCP server (no Python or Node runtime in the
serving path) that gives any MCP client `browser_*` tools over stdio, with
compact accessibility snapshots and inline PNG screenshots. It lives in
[`mcp/`](https://github.com/Skyvern-AI/rustwright/tree/main/mcp) and is the canonical Rustwright MCP server.

#### Install

From source (needs a Rust toolchain):

```bash
cargo install --git https://github.com/Skyvern-AI/rustwright rustwright-mcp
```

This installs the server binary as `rustwright-mcp`. An npm package (`rustwright-mcp`,
prebuilt binaries via `npx rustwright-mcp`) is on the way.

If Chrome or Chromium is already installed, point Rustwright at it with
`RUSTWRIGHT_CHROMIUM` (or `CHROME` / `CHROMIUM`). Otherwise download one with
`pip install rustwright && python -m rustwright install chromium`.

#### Fastest path

##### Claude Code

```bash
claude mcp add rustwright -- rustwright-mcp
```

##### Claude Desktop

Open `~/Library/Application Support/Claude/claude_desktop_config.json` on macOS or `%APPDATA%\Claude\claude_desktop_config.json` on Windows, then use:

```json
{
  "mcpServers": {
    "rustwright": {
      "command": "rustwright-mcp"
    }
  }
}
```

##### Any MCP client

```json
{
  "mcpServers": {
    "rustwright": {
      "command": "rustwright-mcp"
    }
  }
}
```

| If... | Do this |
|---|---|
| You already have Chrome/Chromium | Set `RUSTWRIGHT_CHROMIUM` (or `CHROME` / `CHROMIUM`) to its executable in the server's `env`. |
| You do not have a browser installed | `pip install rustwright && python -m rustwright install chromium` — the server finds the downloaded browser automatically. |
| Screenshots are too large to inline | Tune `RUSTWRIGHT_MCP_SCREENSHOT_MAX_BYTES`; oversized captures fall back to a temp-file path instead of inline image content. |

See [`mcp/README.md`](https://github.com/Skyvern-AI/rustwright/blob/main/mcp/README.md) for the full tool list and
configuration. Setting up via an AI agent? Tell it to fetch
`https://raw.githubusercontent.com/Skyvern-AI/rustwright/HEAD/mcp/README.md`
and follow it.

> The earlier Python MCP server is deprecated: it stays in place until the
> native server reaches full tool parity, but new capabilities land in
> `mcp/` only.

### CLI — drive a browser from your shell

Drive one persistent Chromium session straight from the `rustwright` command, with no application code.

#### Try it in 60 seconds

```bash
pip install rustwright
python -m rustwright install chromium

rustwright open example.com
rustwright snapshot
rustwright click e1001
rustwright close
```

- `snapshot` shows refs; act by ref, then use the fresh snapshot returned after the action.
- Add `--json` for one JSON object per command when scripting.
- Use `--session NAME` for named browser sessions.

See [the agent interface guide](https://github.com/Skyvern-AI/rustwright/blob/main/docs/agent-interfaces.md) for every verb, flag, and security detail.

## Remote browsers (Skyvern)

Rustwright drives browsers — but you still need somewhere to run them. Skyvern (the team behind Rustwright) offers hosted **[Browser Sessions](https://www.skyvern.com/docs/developers/features/browser-sessions)** as a paid service that funds this project.

**Features:**

- **Persistent cloud browsers** — logins, cookies, and tab state carry across runs
- **Configurable timeouts** — 5 minutes to 24 hours (60 min default)
- **Proxies in 21 countries**
- **Live view** — watch and interact with the session in the Skyvern Cloud UI

Each session returns a `browser_address` CDP endpoint that Rustwright connects to like any remote Chromium (sessions bill while open).

Use `chromium.connect_over_cdp()` for every remote Chromium connection.
`BrowserType.connect()` is not a CDP alias and does not support Playwright
`run-server` endpoints. See the [remote-browser guide](https://github.com/Skyvern-AI/rustwright/blob/main/docs/REMOTE_BROWSERS.md)
for migration steps, endpoint diagnostics, security guidance, and the pinned
Open WebUI compose recipe.

**Get started:**

1. Make an account at [app.skyvern.com](https://app.skyvern.com)
2. Grab your API key from **Settings**
3. `pip install skyvern`

```python
import asyncio
from rustwright.async_api import async_playwright
from skyvern import Skyvern

async def main():
    session = await Skyvern(api_key="<SKYVERN_API_KEY>").create_browser_session()

    async with async_playwright() as p:
        browser = await p.chromium.connect_over_cdp(session.browser_address)
        page = await browser.new_page()
        await page.goto("https://example.com")

asyncio.run(main())
```

> The Node binding has the same call: `await chromium.connectOverCDP(endpointURL)`.

## Automation detection

Because Rustwright never loads Playwright's Node driver, it never emits the automation signatures that ship with it:

- **No Playwright driver signatures** — no `__playwright__binding__` / utility-world globals, no driver bootstrap. The backend reports `playwright_driver: "none"`.
- **No `Runtime.enable` on the default path** — a normal launch + navigate never enables the CDP Runtime domain, closing the `Runtime.enable` console-serialization leak behind `isAutomatedWithCDP`. (Console/page-error/binding opt-ins still enable it lazily — detectable by design.)
- **Headless identity normalized by default** — launches with `--disable-blink-features=AutomationControlled`, rewrites `HeadlessChrome/` → `Chrome/` in the UA and client hints, and installs a `navigator.webdriver` cleanup init script.

Local fingerprint runs — default Playwright failed webdriver/headless checks that Rustwright passed; these are local diagnostics, not a guarantee:

| Probe | Result |
|---|---|
| SannySoft | ✅ Clean |
| BrowserScan | ✅ Clean |
| DeviceAndBrowserInfo | ✅ Clean (after the Runtime-domain cleanup) |
| CreepJS | ⚠️ Detects headless |

> [!IMPORTANT]
> **Rustwright is not "undetectable."** It is not a CAPTCHA or Cloudflare bypass, and it is not fully CDP-invisible — it still uses CDP primitives (`Target.setAutoAttach`, init scripts, and lazy `Runtime.enable` for console event/pageerror event/binding opt-ins). The claim is narrow: **no Playwright-specific automation fingerprint**, plus baseline signal hygiene.

## Benchmarks

On 21 December 2026, we compared Rustwright 0.3.3 and playwright-python 1.66.0 from PyPI on five CI machines (four AMD EPYC, one Intel Xeon). Both tools used Chrome for Testing 160.0.8195.19. Each machine ran 40 measured pairs per mode on a form with 22 fields including two file selections.

Cold timing covers the whole process from start to exit, including browser startup. Warm timing covers one job in an open browser.

| Mode | Rustwright | playwright-python | Median speedup | Range across machines | Pairs Rustwright won |
|---|---:|---:|---:|---:|---:|
| Cold | 844.8 ms | 2166.3 ms | **[2.564×](https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#form-fill-speed)** | 2.537× to 2.627× | 200 of 200 |
| Warm | 885.0 ms | 1833.2 ms | 2.071× | 2.068× to 2.144× | 200 of 200 |

On each machine, we divided Playwright's median time by Rustwright's. Each row shows the median and range of those five ratios. Both times are medians from a machine with the median ratio for that mode. No jobs failed.

We ran this [single-form test](https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#form-fill-method) directly on five fresh CI machines, without containers or memory limits.

In the same run on the same machines, Rustwright 0.3.2 had a median speedup of 1.830× cold and 1.757× warm.

Of 200 cold Rustwright jobs, 56 took more than 12% longer than the fastest Rustwright job on their machine. The smallest cold speedup per machine ranged from 2.056× to 2.079×.

Rustwright is not faster at everything. In a simulated-network test (20 fields without file selections, a local relay that adds a 55 ms round trip), starting the library, connecting and opening the first page took a median of 2001 ms with Rustwright and 614 ms with Playwright. Playwright was faster at this step in all 30 pairs. Rustwright finished the whole job faster in all 30 pairs (43.27 s against 76.38 s). We did not measure shorter jobs or a real remote browser. See [`BENCHMARK.md`](https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#form-fill-speed) for the method, all results and the tasks where Rustwright was slower.

On memory, a [form-fill diagnostic](https://github.com/Skyvern-AI/rustwright/blob/main/BENCHMARK.md#client-memory-form-fill-diagnostic) recorded the client library's footprint at **133.5 MiB for playwright-python (Python + Node driver) versus 40.6 MiB for Rustwright (no driver) — about 70% less**; a separate [async-concurrency diagnostic](https://github.com/Skyvern-AI/rustwright/blob/main/docs/async-design.md#update-high-concurrency-fixes-2026-07) measured ~66% less on the same client-stack basis. Both cover the part the library controls — Chromium-dominated whole-process memory is roughly equal — and both are demo-grade diagnostics, not capped-CI evidence.

## Alternatives

| | Rustwright | playwright-python | Puppeteer | Patchright |
|---|---|---|---|---|
| **API** | Playwright-shaped (Py + Node) | Official Python Playwright | JS/TS Puppeteer | Playwright drop-in fork |
| **Engine / transport** | Rust core, raw CDP | Python → Node driver | Node over CDP | Patched PW driver |
| **In-process engine (no driver subprocess)** | ✅ | ❌ bundled Node driver | ✅ Node is the runtime | ❌ Playwright-style driver |
| **Browsers** | Chromium only | Chromium, Firefox, WebKit | Chrome, Firefox | Chromium-based |
| **Default input** | Trusted CDP events | Browser-level | Browser / CDP | Playwright + stealth |
| **Cross-origin iframes** | OOPIF (alpha) | Mature | Frame APIs | Inherits Playwright |
| **Playwright fingerprint** | No | Yes | n/a | Patched |
| **Maturity** | 🟠 Alpha | 🟢 Mature | 🟢 Mature | 🟡 Focused fork |

Rustwright's lane: **a Rust CDP engine under the Playwright API, for Chromium.**

## Limitations

See [`LIMITATIONS.md`](https://github.com/Skyvern-AI/rustwright/blob/main/LIMITATIONS.md) for detail.

- **Alpha** — API shape covered; full **behavioral** parity not yet proven.
- **API coverage** — ~96% of Playwright's Python sync API (**515 of 536** methods; **411** exercised by the shared parity registry); the async API provides **488 of 536**. Full report: [`docs/PARITY.md`](https://github.com/Skyvern-AI/rustwright/blob/main/docs/PARITY.md).
- **Chromium only** — Firefox and WebKit error explicitly.
- **Node bindings are early** — a subset of the surface is bridged (`launch`, `connectOverCDP`, `version`, browser contexts with cookies and offline mode, `newPage`, `goto`, `reload`, `goBack`, `goForward`, `waitForLoadState`, `waitForURL`, `errors.TimeoutError`, `click`, `fill`, `title`, `content`, `textContent`, `evaluate`, `screenshot`, `close`); routing, tracing, and locators are Python-only for now.
- **Async concurrency (Python)** — the async API wraps the sync engine via threads; recommended for **≈≤25 concurrent workflows/process**, not high fan-out.
- **OOPIF** — residual gaps in non-main-frame `JSHandle` follow-ups and drag/screenshot/bounding-box.
- **Automation detection is partial** — 3 of 4 public fingerprint targets clean in local runs (CreepJS still detects headless). **No undetectability promise.**

## Roadmap

- [ ] **Kotlin binding** — idiomatic Kotlin wrapper (Kotlin/JVM can already consume the Java FFM binding)
- [ ] Grow the new language bindings beyond the alpha subset (contexts, routing, locators)
- [x] **Rustwright MCP server** — expose browser automation as tools for MCP-compatible AI agents ([mcp/](https://github.com/Skyvern-AI/rustwright/tree/main/mcp))
- [ ] CI / Testbox-backed benchmark evidence
- [ ] Broaden the Node.js surface (routing, locators, more context options)
- [ ] Close remaining OOPIF gaps

Recently shipped:

- [x] **Language bindings (alpha)** — Go, Java, C#/.NET, Ruby, and PHP over a shared C ABI, plus a native Rust API ([`bindings/CONTRACT.md`](https://github.com/Skyvern-AI/rustwright/blob/main/bindings/CONTRACT.md)); cross-language equivalence gated in CI
- [x] Python package published to PyPI
- [x] Node.js binding published to npm
- [x] Native async engine over the Tokio CDP core
- [x] OOPIF auto-attach with flattened CDP sessions
- [x] 515/515 shared parity suite green against real Playwright
- [x] `Runtime.enable` console-serialization leak closed on the default path

Firefox and WebKit are **not planned** — Rustwright is deliberately Chromium-only.

## Contributing

Rustwright is Rust + Python + Node. `cargo` builds the engine; `maturin develop --release` installs the Python package; `cd node && npm run build` builds the Node addon; the Python suite exercises the engine against real Chromium. Full Docker gate: **1,046 tests pass** (6 skipped), plus **515/515** shared parity cases run against real Playwright; CI (`test.yml`) runs a fast representative subset on every PR.

See [`CONTRIBUTING.md`](https://github.com/Skyvern-AI/rustwright/blob/main/CONTRIBUTING.md) for build details and the code-layout reality.

## Project status

Rustwright is an early alpha from [Skyvern](https://github.com/Skyvern-AI), developed in the open. If the architecture resonates, [give it a ⭐](https://github.com/Skyvern-AI/rustwright).

Questions, ideas, or want to help? Join the Skyvern community on [**Discord**](https://discord.gg/fG2XXEuQX3).

## Telemetry

Rustwright sends one `engine_launched` event per process to PostHog with the Rustwright version, operating system, and CPU architecture. It sends no URLs or page content.

Events carry a random installation ID, generated without using the hostname, username, or MAC address, stored at `~/.cache/rustwright/telemetry_id` (or the `$XDG_CACHE_HOME`/`%LOCALAPPDATA%` equivalent) so events from the same installation can be counted together. Delete the file to reset it. Events are marked personless, and GeoIP enrichment is disabled at the event level. The request, like any HTTPS request, exposes the sender's IP address to PostHog, but Rustwright does not store the IP address in the event payload.

To opt out:

```bash
export DISABLE_TELEMETRY=1   # or DO_NOT_TRACK=1
```

A Rust program can also build without the code that sends the event:

```bash
cargo add rustwright --no-default-features --features tls
```

## License

[MIT](https://github.com/Skyvern-AI/rustwright/blob/main/LICENSE) © 2026 Ikonomos Inc (dba Skyvern)

<div align="center">
<sub>Built with 🦀🐉 and a lot of CDP frames · <a href="https://github.com/Skyvern-AI/rustwright">Skyvern-AI/rustwright</a></sub>
</div>
