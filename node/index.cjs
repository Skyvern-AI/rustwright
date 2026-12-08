'use strict';

const native = require('./native.cjs');

function hasOwn(value, key) {
  return Object.prototype.hasOwnProperty.call(value, key);
}

function normalizeLaunchOptions(options = {}) {
  if (options == null) options = {};
  const out = {};
  if (hasOwn(options, 'headless')) out.headless = Boolean(options.headless);
  if (hasOwn(options, 'executablePath')) out.executablePath = String(options.executablePath);
  if (hasOwn(options, 'channel')) out.channel = String(options.channel);
  if (hasOwn(options, 'args')) out.args = Array.from(options.args || [], String);
  if (hasOwn(options, 'ignoreAllDefaultArgs')) {
    out.ignoreAllDefaultArgs = Boolean(options.ignoreAllDefaultArgs);
  }
  if (hasOwn(options, 'ignoreDefaultArgs')) {
    out.ignoreDefaultArgs = Array.from(options.ignoreDefaultArgs || [], String);
  }
  if (hasOwn(options, 'timeout')) out.timeout = Number(options.timeout);
  if (hasOwn(options, 'userDataDir')) out.userDataDir = String(options.userDataDir);
  if (hasOwn(options, 'env')) out.env = stringValues(options.env);
  if (hasOwn(options, 'chromiumSandbox')) out.chromiumSandbox = Boolean(options.chromiumSandbox);
  if (options.proxy) out.proxy = normalizeProxy(options.proxy);
  return out;
}

function stringValues(object) {
  return Object.fromEntries(Object.entries(object || {}).map(([key, value]) => [key, String(value)]));
}

function normalizeProxy(proxy) {
  return {
    server: String(proxy.server || ''),
    bypass: proxy.bypass == null ? undefined : String(proxy.bypass),
    username: proxy.username == null ? undefined : String(proxy.username),
    password: proxy.password == null ? undefined : String(proxy.password)
  };
}

function normalizeContextOptions(options = {}) {
  if (options == null) options = {};
  const out = {};
  if (hasOwn(options, 'ignoreHTTPSErrors')) out.ignoreHTTPSErrors = Boolean(options.ignoreHTTPSErrors);
  if (hasOwn(options, 'timeout')) out.timeout = Number(options.timeout);
  if (hasOwn(options, 'navigationTimeout')) out.navigationTimeout = Number(options.navigationTimeout);
  if (hasOwn(options, 'offline')) out.offline = Boolean(options.offline);
  if (options.proxy) out.proxy = normalizeProxy(options.proxy);
  return out;
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// The `slowMo` option of `launch()` and `connectOverCDP()`. As Playwright does, wait after each
// navigation and each input action, and not after a read such as `title()`. The wait also
// follows an action that failed.
async function paced(browser, operation) {
  try {
    return await operation;
  } finally {
    if (browser && browser._slowMo > 0) await delay(browser._slowMo);
  }
}

function normalizeScreenshotOptions(options = {}) {
  if (options == null) return {};
  const out = {};
  if (hasOwn(options, 'path')) out.path = String(options.path);
  if (hasOwn(options, 'fullPage')) out.fullPage = Boolean(options.fullPage);
  if (hasOwn(options, 'clip')) out.clip = options.clip;
  if (hasOwn(options, 'timeout')) out.timeout = Number(options.timeout);
  if (hasOwn(options, 'type')) out.type = String(options.type);
  if (hasOwn(options, 'quality')) out.quality = Number(options.quality);
  if (hasOwn(options, 'omitBackground')) out.omitBackground = Boolean(options.omitBackground);
  return out;
}

function encodeEvaluateArg(arg) {
  if (arguments.length === 0 || typeof arg === 'undefined') return undefined;
  return JSON.stringify(arg);
}

function decodeWireValue(wireJson) {
  return native.decodeWire(wireJson);
}

function parseRustJson(json) {
  return decodeWireValue(json);
}

class Browser {
  constructor(inner, options = {}) {
    this._inner = inner;
    this._contexts = [];
    // The default context of a browser from `launch({ userDataDir })`. It has the profile of
    // that folder.
    this._profileContext = null;
    const slowMo = Number(options == null ? undefined : options.slowMo);
    this._slowMo = slowMo > 0 ? slowMo : 0;
  }

  // As in Playwright, the page gets a context of its own, and `page.close()` closes that
  // context. A browser from `launch({ userDataDir })` is the exception: its pages open in
  // the profile of that folder, and `page.close()` closes only the page.
  async newPage(options = {}) {
    if (this._profileContext) return this._newProfilePage(options);
    const context = await this.newContext(options);
    try {
      const page = await context.newPage();
      context._ownerPage = page;
      return page;
    } catch (error) {
      await context.close().catch(() => {});
      throw error;
    }
  }

  async _newProfilePage(options) {
    const normalized = normalizeContextOptions(options);
    if (normalized.offline || normalized.proxy) {
      throw new Error(
        'browser.newPage(): the options `offline` and `proxy` are not available for a browser ' +
          'from launch({ userDataDir }), because its pages share the profile context. Use ' +
          'browser.contexts()[0].setOffline(), or browser.newContext() for an isolated context.'
      );
    }
    const page = await this._profileContext.newPage();
    if (normalized.timeout != null) page.setDefaultTimeout(normalized.timeout);
    if (normalized.navigationTimeout != null) {
      page.setDefaultNavigationTimeout(normalized.navigationTimeout);
    }
    return page;
  }

  // The context has its own cookies and storage. The engine applies `offline` and `proxy`.
  async newContext(options = {}) {
    const normalized = normalizeContextOptions(options);
    const nativeOptions = JSON.stringify({ offline: normalized.offline, proxy: normalized.proxy });
    const context = new BrowserContext(this, await this._inner.newContext(nativeOptions), normalized);
    this._contexts.push(context);
    return context;
  }

  contexts() {
    return this._contexts.slice();
  }

  isConnected() {
    return this._inner.isConnected();
  }

  async close() {
    await this._inner.close();
    for (const context of this._contexts.splice(0)) context._markClosed();
  }

  wsEndpoint() {
    return this._inner.wsEndpoint();
  }
}

let warnedIgnoreHttpsErrors = false;

function normalizeCookieUrls(urls) {
  if (urls == null) return [];
  return (Array.isArray(urls) ? urls : [urls]).map(String);
}

// The filter rule of `clearCookies()` of Playwright 1.65: a string must be equal, and a
// regular expression must match. An empty string is a filter too. In Playwright 1.59, an
// empty string was no filter.
function cookieFieldMatches(value, filter) {
  if (filter == null) return true;
  if (filter instanceof RegExp) {
    filter.lastIndex = 0;
    return filter.test(value);
  }
  return value === filter;
}

class BrowserContext {
  constructor(browser, inner, options = {}, isDefault = false) {
    this._browser = browser;
    this._inner = inner;
    this._options = options;
    this._isDefault = isDefault;
    this._closed = false;
    this._closing = null;
    this._ownerPage = null;
    this._pages = [];
    this._defaultTimeout = options.timeout;
    this._defaultNavigationTimeout = options.navigationTimeout;

    if (options.ignoreHTTPSErrors && !warnedIgnoreHttpsErrors) {
      warnedIgnoreHttpsErrors = true;
      // Certificate handling is a launch-time concern for the current engine and
      // cannot be toggled per-context after the browser is running. Warn rather
      // than silently pretend a security-relevant flag took effect.
      console.warn(
        'rustwright: newContext({ ignoreHTTPSErrors: true }) is accepted for API ' +
          'compatibility but not yet enforced by the Node engine. Launch Chromium with ' +
          "args: ['--ignore-certificate-errors'] if you need to bypass TLS errors."
      );
    }
  }

  browser() {
    return this._browser;
  }

  pages() {
    return this._pages.slice();
  }

  _adoptPage(inner) {
    const page = new Page(inner, this);
    if (this._defaultTimeout != null) {
      page._inner.setContextDefaultTimeout(this._defaultTimeout);
    }
    if (this._defaultNavigationTimeout != null) {
      page._inner.setContextDefaultNavigationTimeout(this._defaultNavigationTimeout);
    }
    this._pages.push(page);
    return page;
  }

  async newPage() {
    if (this._ownerPage) throw new Error('Please use browser.newContext()');
    if (this._closed) throw new Error('Target page, context or browser has been closed');
    const inner = await this._inner.newPage();
    // A `close()` that ran during the creation also closed this page.
    if (this._closed) throw new Error('Target page, context or browser has been closed');
    return this._adoptPage(inner);
  }

  // Returns the cookies of this context. With URLs, returns only the cookies that a request
  // to one of the URLs sends.
  async cookies(urls) {
    return JSON.parse(await this._inner.cookies(normalizeCookieUrls(urls)));
  }

  async addCookies(cookies) {
    await this._inner.addCookies(JSON.stringify(cookies === undefined ? null : cookies));
  }

  // Removes the cookies of this context. With `name`, `domain` or `path` (a string or a
  // regular expression each), removes only the cookies that match each given filter.
  async clearCookies(options = {}) {
    if (options == null) options = {};
    if (options.name == null && options.domain == null && options.path == null) {
      await this._inner.clearCookies();
      return;
    }
    const matching = JSON.parse(await this._inner.cookies([])).filter(
      (cookie) =>
        cookieFieldMatches(cookie.name, options.name) &&
        cookieFieldMatches(cookie.domain, options.domain) &&
        cookieFieldMatches(cookie.path, options.path)
    );
    if (matching.length === 0) return;
    // As Playwright 1.65 does, set each matching cookie again with an expiry time in the past.
    // The browser then removes it. Playwright 1.59 removed all cookies and added the others
    // again. The value stays, because a browser can reject a cookie with an
    // empty name and an empty value.
    await this._inner.addCookies(JSON.stringify(matching.map((cookie) => ({ ...cookie, expires: 0 }))));
  }

  // Applies to the open pages of this context and to each page that it opens later.
  async setOffline(offline) {
    await this._inner.setOffline(Boolean(offline));
  }

  setDefaultTimeout(timeout) {
    this._defaultTimeout = Number(timeout);
    for (const page of this._pages) {
      page._inner.setContextDefaultTimeout(this._defaultTimeout);
    }
  }

  setDefaultNavigationTimeout(timeout) {
    this._defaultNavigationTimeout = Number(timeout);
    for (const page of this._pages) {
      page._inner.setContextDefaultNavigationTimeout(this._defaultNavigationTimeout);
    }
  }

  _markClosed() {
    this._closed = true;
    this._pages.length = 0;
    const index = this._browser._contexts.indexOf(this);
    if (index !== -1) this._browser._contexts.splice(index, 1);
  }

  // Closes the pages of this context and removes its cookies and storage. The default
  // context of a browser from `connectOverCDP()` belongs to that browser, so its `close()`
  // closes the connection, as in Playwright.
  close() {
    return this._close();
  }

  // `timeout` limits the disposal of the context in the browser. `page.close({ timeout })`
  // gives it for a page from `browser.newPage()`. Callers that join a close in progress get
  // the result of that close.
  _close(timeout) {
    if (this._isDefault) return this._browser.close();
    if (!this._closing) {
      // The browser closed this context.
      if (this._closed) return Promise.resolve();
      // From here, `newPage()` fails.
      this._closed = true;
      this._closing = this._inner.close(timeout).then(
        () => this._markClosed(),
        (error) => {
          this._closed = false;
          this._closing = null;
          throw error;
        }
      );
    }
    return this._closing;
  }
}

class Page {
  constructor(inner, context) {
    this._inner = inner;
    this._context = context || null;
  }

  context() {
    return this._context;
  }

  get _browser() {
    return this._context ? this._context._browser : null;
  }

  setDefaultTimeout(timeout) {
    this._inner.setDefaultTimeout(Number(timeout));
  }

  setDefaultNavigationTimeout(timeout) {
    this._inner.setDefaultNavigationTimeout(Number(timeout));
  }

  async goto(url, options = {}) {
    const response = await paced(
      this._browser,
      this._inner.goto(
        String(url),
        options.waitUntil == null ? undefined : String(options.waitUntil),
        options.timeout == null ? undefined : Number(options.timeout),
        options.referer == null ? undefined : String(options.referer)
      )
    );
    return response === 'null' ? null : parseRustJson(response);
  }

  async click(selector, options = {}) {
    await paced(
      this._browser,
      this._inner.click(String(selector), options.timeout == null ? undefined : Number(options.timeout))
    );
  }

  async fill(selector, value, options = {}) {
    await paced(
      this._browser,
      this._inner.fill(
        String(selector),
        String(value),
        options.timeout == null ? undefined : Number(options.timeout)
      )
    );
  }

  async title(options = {}) {
    return this._inner.title(options.timeout == null ? undefined : Number(options.timeout));
  }

  async textContent(selector, options = {}) {
    return this._inner.textContent(
      String(selector),
      options.timeout == null ? undefined : Number(options.timeout)
    );
  }

  async evaluate(expression, arg, options = {}) {
    const source = typeof expression === 'function' ? expression.toString() : String(expression);
    const timeout = options.timeout == null ? undefined : Number(options.timeout);
    const json = await this._inner.evaluate(source, encodeEvaluateArg(arg), timeout);
    return parseRustJson(json);
  }

  async screenshot(options = {}) {
    const normalized = normalizeScreenshotOptions(options);
    const bytes = await this._inner.screenshot(JSON.stringify(normalized));
    return Buffer.from(bytes);
  }

  async close(options = {}) {
    const context = this._context;
    const timeout = options.timeout == null ? undefined : Number(options.timeout);
    // A page from `browser.newPage()` owns its context. As in Playwright, its `close()` closes
    // that context, and the context closes the page. Playwright does not apply
    // `runBeforeUnload` to such a page either.
    if (context && context._ownerPage === this) {
      await context._close(timeout);
      return;
    }
    await this._inner.close(
      timeout,
      options.runBeforeUnload == null ? undefined : Boolean(options.runBeforeUnload)
    );
    if (!context) return;
    const index = context._pages.indexOf(this);
    if (index !== -1) context._pages.splice(index, 1);
  }
}

const chromium = {
  // With `userDataDir`, the profile of that folder is the default context of the browser,
  // and an isolated context of `newContext()` does not have it. So `browser.contexts()[0]` is
  // that default context, and `browser.newPage()` opens its pages there. Its `close()` closes
  // the browser.
  async launch(options = {}) {
    const inner = await native.launchChromium(JSON.stringify(normalizeLaunchOptions(options)));
    const browser = new Browser(inner, options);
    if (options != null && hasOwn(options, 'userDataDir')) {
      const context = new BrowserContext(browser, inner.defaultContext(), {}, true);
      browser._contexts.push(context);
      browser._profileContext = context;
    }
    return browser;
  },
  // Attaches to a Chromium that exposes a debugging port. `browser.close()` closes the
  // connection and leaves that browser running. `browser.contexts()[0]` is the default
  // context of that browser, with the pages that were open at the time of the call.
  async connectOverCDP(endpointURL, options = {}) {
    if (endpointURL != null && typeof endpointURL === 'object') {
      options = endpointURL;
      endpointURL = options.endpointURL;
    }
    if (options == null) options = {};
    const headers = options.headers == null ? undefined : JSON.stringify(stringValues(options.headers));
    // One limit for the connection and for the pages that are open: 30 s, or no limit for 0.
    const timeout = options.timeout == null ? 30000 : Number(options.timeout);
    const started = Date.now();
    const inner = await native.connectOverCdp(String(endpointURL), timeout, headers);
    const browser = new Browser(inner, options);
    try {
      const context = new BrowserContext(browser, inner.defaultContext(), {}, true);
      browser._contexts.push(context);
      const remaining = timeout > 0 ? Math.max(1, timeout - (Date.now() - started)) : timeout;
      for (const page of await context._inner.pages(remaining)) context._adoptPage(page);
    } catch (error) {
      await inner.close().catch(() => {});
      throw error;
    }
    return browser;
  },
  async executablePath() {
    return (await native.chromiumExecutablePath()) || '';
  }
};

module.exports = {
  chromium,
  Browser,
  BrowserContext,
  Page,
  _decodeWireValue: decodeWireValue,
  _native: native
};
