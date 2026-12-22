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
`browser.isConnected()`, `browser.version()`, `browser.close()`, `context.newPage()`,
`context.pages()`, `context.cookies()`, `context.addCookies()`,
`context.clearCookies()`, `context.setOffline()`, `context.close()`,
`page.goto()`, `page.reload()`, `page.goBack()`, `page.goForward()`,
`page.url()`, `page.waitForLoadState()`, `page.waitForURL()`,
`page.waitForTimeout()`, `page.click()`, `page.fill()`, `page.title()`,
`page.content()`, `page.textContent()`, `page.evaluate()`, `page.screenshot()`,
`page.context()`, `page.close()`, and `errors.TimeoutError`.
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
Playwright. The cookie methods follow Playwright 1.66.0. For example, a cookie
set with a URL ending in `/app/index.html` gets the path `/app`.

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

A call that runs out of time fails with `errors.TimeoutError`, as in Playwright:

```js
import { chromium, errors } from 'rustwright';

try {
  await page.waitForURL('**/dashboard', { timeout: 5000 });
} catch (error) {
  if (error instanceof errors.TimeoutError) console.log(error.message);
  // page.waitForURL: Timeout 5000ms exceeded.
}
```

When `click()` or `fill()` runs out of time, the message also has a `Call log:`
part with the state that still blocked the element, for example
`element is not visible`.

`reload()`, `goBack()`, `goForward()`, `waitForLoadState()` and `waitForURL()`
use the navigation timeout of the page: the `timeout` option, else
`page.setDefaultNavigationTimeout()`, else the default of the context, else
30 seconds. `waitForURL()` takes a glob (`*` inside one path segment, `**`
across segments, `{a,b}` for alternatives), a regular expression, or a function
that gets a `URL`. `waitForURL()` stops with an error when the page closes or
crashes before a URL matches. `waitForTimeout()` stops with an error when this
package closes the page, its context, or its browser.

`waitForLoadState('networkidle')` waits until the page and its frames have
had no pending requests for 500 ms. Open EventSource connections do not
delay the wait. A second wait on the same idle document returns immediately.

`connectOverCDP()` takes the options `headers`, `timeout`, and `slowMo`.
`launch()` also takes `slowMo`: Rustwright then waits that number of
milliseconds after each navigation and each input action, as Playwright does.
