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
`page.goto()`, `page.reload()`, `page.goBack()`, `page.goForward()`,
`page.url()`, `page.waitForLoadState()`, `page.waitForURL()`,
`page.waitForTimeout()`, `page.route()`, `page.unroute()`,
`page.unrouteAll()`, `context.route()`, `context.unroute()`,
`context.unrouteAll()`, `page.click()`, `page.fill()`, `page.title()`,
`page.textContent()`, `page.evaluate()`, `page.screenshot()`,
`page.context()`, `page.close()`, and `errors.TimeoutError`.
Not yet bridged: most context options, API requests in routes, downloads, tracing,
workers, event waiters, JS handles, locators as first-class objects, Firefox,
and WebKit.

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

`waitForLoadState('networkidle')` waits for the load and then 500 ms. It does
not look at the requests that are open. `goto()` with
`waitUntil: 'networkidle'` does.

`connectOverCDP()` takes the options `headers`, `timeout`, and `slowMo`.
`launch()` also takes `slowMo`: Rustwright then waits that number of
milliseconds after each navigation and each input action, as Playwright does.

## Routing

`page.route()` and `context.route()` call a handler for each request whose URL
matches a glob, a regular expression, a `URLPattern`, or a function that gets a
`URL`. The handler answers with `route.fulfill()`, `route.continue()` or
`route.abort()`, or passes the request on with `route.fallback()`:

```js
await page.route('**/api/user', (route) =>
  route.fulfill({ status: 200, json: { name: 'Ada' } })
);
await page.route('**/*.png', (route) => route.abort());
await page.route('**/api/**', (route, request) =>
  route.continue({ headers: { ...request.headers(), 'x-trace': '1' } })
);
```

- `route.fulfill()` takes `status`, `headers`, `body`, `json`, `contentType` and
  `path`. `route.continue()` and `route.fallback()` take `url`, `method`,
  `headers` and `postData`. `route.abort()` takes the error codes of Playwright.
- The last handler that was added runs first. A route of a page runs before a route of
  its context. `route.fallback()` passes the request to the next handler, with the
  overrides that it set, and the next handler is matched against the URL that the request
  has then. A request that every handler passed on is continued with those overrides.
- A handler must answer, or call `route.fallback()`. A request stays paused until then.
  When a handler throws, the request fails with `Failed`, and the error is an unhandled
  rejection, as in Playwright. `unroute()` and `unrouteAll()` do not throw it.
  `unrouteAll({ behavior: 'wait' })` waits for the handlers that run, and `'ignoreErrors'`
  drops the errors that they throw later. If the browser refuses an answer, the error
  reaches the handler, and the request fails with `Failed`.
- `{ times: n }` removes the route when its n-th request starts. As in Playwright,
  `times: 0`, a negative number and `null` allow one use, and a fraction rounds up.
  `unroute(url, handler)` removes the routes with that `url` and, with `handler`, that
  handler. Two regular expressions with the same source and flags are the same `url`.
  The routing of a page ends after the handlers that run have settled, so an async handler
  of a route with `times: 1` can still answer.
- A page pays for routing only while it has a route: with no route it pauses no
  request and keeps no listener. When every route is a glob, the engine
  continues a request that matches none of them, with one command to the
  browser and no call into JavaScript. `context.route()` also applies to the
  pages that the context opens later.
- `request.url()`, `method()`, `headers()`, `postData()`, `postDataBuffer()`,
  `postDataJSON()`, `headerValue()` and `resourceType()` are bridged. The
  resource type of a `fetch()` call is `'xhr'`, as in the Python package.
  `route.fetch()`, `fulfill({ response })`, `request.frame()`,
  `request.response()` and `request.redirectedFrom()` are not bridged yet.

Differences from Playwright and from the Python package:

- Handler order and `unroute()`: this package follows Playwright (page routes before
  context routes, the options of `times`, `unroute()` that never throws). The Python package
  merges page and context routes by the time they were added, reads `times: 0` as no limit,
  and throws the first handler error from `unroute()`.
- `request.resourceType()` is `'xhr'` for `fetch()` calls (Playwright says `'fetch'`), because
  the browser reports it so. The Python package says the same.
- `route.fetch()`, `fulfill({ response })`, `request.frame()`, `request.response()`,
  `request.redirectedFrom()`, `request.failure()`, `request.timing()`, `routeFromHAR()`,
  `routeWebSocket()` and `baseURL` matching are not bridged. `request.allHeaders()` and
  `headersArray()` read the same headers as `headers()`. A request body above 64 KB is not
  read. Authentication challenges and out-of-process iframes are not intercepted.
- A paused request can be lost when the browser sends more than 4096 events while the
  routing is behind. The engine then prints a warning to stderr. The Python package has the
  same limit.
- `node --test` and `smoke.mjs` do not run in the CI of this repository.
