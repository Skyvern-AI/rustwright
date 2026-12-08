# Rustwright for Node

This package exposes Rustwright's Rust CDP core to Node.js through napi-rs.

Install from npm:

```bash
npm install rustwright
```

To build from source instead, from this directory:

```bash
npm install
npm run build
```

Use it as a Playwright-shaped Chromium entrypoint:

```js
const { chromium } = require('rustwright');

const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.goto('https://example.com');
console.log(await page.title());
await browser.close();
```

For existing Playwright code that only needs the bridged surface, the opt-in
swap is a one-line import change:

```diff
- const { chromium } = require('playwright');
+ const { chromium } = require('rustwright');
```

Currently bridged: `chromium.launch()`, `chromium.connectOverCDP()`,
`browser.newContext()`, `browser.newPage()`, `browser.contexts()`,
`browser.isConnected()`, `browser.close()`, `context.newPage()`,
`context.pages()`, `context.cookies()`, `context.addCookies()`,
`context.clearCookies()`, `context.setOffline()`, `context.close()`,
`page.goto()`, `page.click()`, `page.fill()`, `page.title()`,
`page.textContent()`, `page.evaluate()`, `page.screenshot()`,
`page.context()`, and `page.close()`.
Not yet bridged: most context options, routes, downloads, tracing, workers,
event waiters, JS handles, locators as first-class objects, Firefox, and WebKit.

A browser context has its own cookies and storage:

```js
const context = await browser.newContext();
await context.addCookies([{ name: 'session', value: 'abc', url: 'https://example.com' }]);
const page = await context.newPage();
await page.goto('https://example.com');
console.log(await context.cookies('https://example.com'));
await context.setOffline(true);
await context.close();
```

`newContext()` takes the options `offline`, `proxy`, `timeout`, and
`navigationTimeout`. The `proxy` of a context has a `server` and an optional
`bypass`; a username or a password is not supported yet. A context also has
`setDefaultTimeout()` and `setDefaultNavigationTimeout()`. `browser.newPage()`
opens the page in a new context, and `page.close()` closes that context, as in
Playwright. The cookie methods have the rules of Playwright 1.65.

`launch({ userDataDir })` starts the browser with the profile of that folder.
The profile is the default context of the browser, `browser.contexts()[0]`.
For such a browser, `browser.newPage()` opens the page in that context, and
`page.close()` closes only the page. A context of `browser.newContext()` is
isolated and does not have the profile.

To use a Chromium that already runs with a debugging port:

```js
const browser = await chromium.connectOverCDP('http://127.0.0.1:9222');
const context = browser.contexts()[0];
const page = context.pages()[0] ?? (await context.newPage());
console.log(await page.title());
await browser.close(); // closes the connection and leaves that browser running
```

`connectOverCDP()` takes the options `headers`, `timeout`, and `slowMo`.
`launch()` also takes `slowMo`: Rustwright then waits that number of
milliseconds after each navigation and each input action, as Playwright does.
