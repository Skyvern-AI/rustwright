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
  if (hasOwn(options, 'ignoreHTTPSErrors')) out.ignore_https_errors = Boolean(options.ignoreHTTPSErrors);
  for (const [name, key] of Object.entries({
    userAgent: 'user_agent', locale: 'locale', timezoneId: 'timezone_id', viewport: 'viewport', screen: 'screen',
    deviceScaleFactor: 'device_scale_factor', isMobile: 'is_mobile', hasTouch: 'has_touch',
    colorScheme: 'color_scheme', reducedMotion: 'reduced_motion', forcedColors: 'forced_colors', contrast: 'contrast',
    geolocation: 'geolocation', javaScriptEnabled: 'java_script_enabled', bypassCSP: 'bypass_csp',
    extraHTTPHeaders: 'extra_http_headers'
  })) {
    if (options[name] != null) out[key] = options[name];
  }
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

const TARGET_CLOSED_MESSAGE = 'Target page, context or browser has been closed';

// A test from the start of the text, also for a global or a sticky expression.
function regExpMatches(regExp, text) {
  regExp.lastIndex = 0;
  return regExp.test(text);
}

class TimeoutError extends Error {
  constructor(message) {
    super(message);
    this.name = 'TimeoutError';
  }
}

// The message of Playwright for a call that runs out of time. `detail` is what the engine
// reports about the wait, for example the state that still blocked an element. It goes into
// the call log, where Playwright puts its own report.
function timeoutError(apiName, milliseconds, detail) {
  if (detail && detail.startsWith(`Timeout ${milliseconds}ms exceeded.\nCall log:\n`))
    return new TimeoutError(`${apiName}: ${detail}`);
  const callLog = detail ? `\nCall log:\n  - ${detail}` : '';
  return new TimeoutError(`${apiName}: Timeout ${milliseconds}ms exceeded.${callLog}`);
}

// The addon puts the kind of each of its errors in front of the message: the kind, U+0001,
// the message. The kind `timeout:<milliseconds>` becomes a `TimeoutError`, as in Playwright,
// and the message after it is the detail of the timeout, which can be empty. The kind `error`
// becomes an `Error`. An error from somewhere else has no kind and stays as it is.
function fromAddon(error, apiName) {
  const tagged = error instanceof Error && typeof error.message === 'string' ? error.message : '';
  const split = tagged.indexOf('\u0001');
  if (split === -1) return error;
  const kind = tagged.slice(0, split);
  const message = tagged.slice(split + 1);
  if (kind === 'navigation_timeout') return new TimeoutError(`${apiName}: ${message}`);
  if (kind === 'navigation') return new Error(`${apiName}: ${message}`);
  const timeout = /^timeout:(\d+)$/.exec(kind);
  if (timeout) return timeoutError(apiName, timeout[1], message);
  // Another text in front of U+0001 is not a kind of the addon.
  return kind === 'error' ? new Error(message) : error;
}

// Waits for a call of the addon and gives its error the form that this package documents.
async function addonCall(apiName, operation) {
  try {
    return await operation;
  } catch (error) {
    throw fromAddon(error, apiName);
  }
}

function timeoutOption(options) {
  return options.timeout == null ? undefined : Number(options.timeout);
}

function waitUntilOption(options) {
  return options.waitUntil == null ? undefined : String(options.waitUntil);
}

const LOAD_STATES = new Set(['load', 'domcontentloaded', 'networkidle', 'commit']);

const REGEX_SPECIAL = new Set(['$', '^', '+', '.', '*', '(', ')', '|', '\\', '?', '{', '}', '[', ']']);

// The URL glob of Playwright. `*` matches inside one path segment and `**` matches across
// segments. `{a,b}` matches one of its parts, and a group cannot contain a group. A backslash
// makes the next character literal. Each other character is literal, also `?`.
function globToRegExp(glob) {
  const invalid = (reason) => new Error(`Invalid glob pattern ${JSON.stringify(glob)}: ${reason}`);
  let source = '^';
  let inGroup = false;
  for (let index = 0; index < glob.length; index += 1) {
    const char = glob[index];
    if (char === '\\' && index + 1 < glob.length) {
      index += 1;
      source += REGEX_SPECIAL.has(glob[index]) ? `\\${glob[index]}` : glob[index];
    } else if (char === '*') {
      const before = glob[index - 1];
      let stars = 1;
      while (glob[index + 1] === '*') {
        stars += 1;
        index += 1;
      }
      if (stars === 1) {
        source += '([^/]*)';
      } else if (glob[index + 1] !== '/') {
        source += '(.*)';
      } else {
        // `/**/` also matches one slash.
        source += before === '/' ? '((.+/)|)' : '(.*/)';
        index += 1;
      }
    } else if (char === '{') {
      if (inGroup) throw invalid("nested '{' is not supported");
      inGroup = true;
      source += '(';
    } else if (char === '}') {
      if (!inGroup) throw invalid("unmatched '}'");
      inGroup = false;
      source += ')';
    } else if (char === ',' && inGroup) {
      source += '|';
    } else {
      source += REGEX_SPECIAL.has(char) || char === ',' ? `\\${char}` : char;
    }
  }
  if (inGroup) throw invalid("unmatched '{'");
  return new RegExp(`${source}$`);
}

// A glob that does not start with `*` gets the form that the browser reports for a URL: a
// scheme and a host in lower case, no default port, and `/` for an empty path. A part between
// two slashes that has a glob character goes through the URL parser as a placeholder, so the
// parser does not change that character.
function normalizeUrlGlob(glob) {
  if (glob.startsWith('*')) return glob;
  glob = glob.replaceAll('\\\\?', '?');
  if (/^(about|data|chrome|edge|file):/.test(glob)) return glob;
  const originals = new Map();
  const placeholder = (original, replacement) => {
    if (original.length === 0) return '';
    originals.set(replacement, original);
    return replacement;
  };
  const relative = glob
    .split('/')
    .map((part, index) => {
      if (part === '.' || part === '..' || part === '') return part;
      // A scheme with a glob, such as `http*:`, must stay a web scheme for the parser.
      if (index === 0 && part.endsWith(':')) return /[*{]/.test(part) ? placeholder(part, 'http:') : part;
      if (!/[*?{}\\]/.test(part)) return part;
      const question = part.indexOf('?');
      if (question === -1) return placeholder(part, `$_${index}_$`);
      return (
        placeholder(part.slice(0, question), `$_${index}_$`) +
        placeholder(part.slice(question), `?$_${index}_$`)
      );
    })
    .join('/');
  let url;
  try {
    url = new URL(relative);
  } catch {
    return glob;
  }
  let resolved = url.toString();
  for (const [replacement, original] of originals) {
    const value = url.origin.includes(replacement) ? original.toLowerCase() : original;
    resolved = resolved.replace(replacement, () => value);
  }
  return resolved;
}

// The URL argument of `waitForURL()`: a glob, a regular expression, a URLPattern, or a
// function that gets a URL object.
function urlMatcher(match) {
  if (match === undefined || match === '') return () => true;
  if (typeof match === 'string') match = globToRegExp(normalizeUrlGlob(match));
  if (match instanceof RegExp) return (url) => regExpMatches(match, url);
  if (typeof globalThis.URLPattern === 'function' && match instanceof globalThis.URLPattern) {
    return (url) => match.test(url);
  }
  if (typeof match !== 'function') {
    throw new Error('url parameter should be string, RegExp, URLPattern or function');
  }
  return (url) => {
    let parsed;
    try {
      parsed = new URL(url);
    } catch {
      return false;
    }
    // An error of the function goes to the caller of `waitForURL()`, as in Playwright.
    return Boolean(match(parsed));
  };
}

function optionalBoolean(options, name) {
  const value = options[name];
  if (value === undefined || typeof value === 'boolean') return value;
  if (value instanceof Boolean) return value.valueOf();
  throw new Error(`${name}: expected boolean, got ${typeof value}`);
}

function normalizeScreenshotOptions(options = {}) {
  if (options == null) return {};
  const out = {};
  if (hasOwn(options, 'path')) out.path = String(options.path);
  if (hasOwn(options, 'fullPage')) out.fullPage = Boolean(options.fullPage);
  if (hasOwn(options, 'clip')) out.clip = options.clip;
  for (const name of ['scale', 'style', 'animations', 'caret', 'maskColor']) {
    if (hasOwn(options, name)) out[name] = options[name];
  }
  if (options.mask !== undefined) {
    if (!Array.isArray(options.mask)) throw new TypeError('mask must be an array of selectors');
    out.mask = options.mask.map(item => typeof item === 'string' ? { selector: item } : item);
  }
  if (hasOwn(options, 'timeout')) out.timeout = Number(options.timeout);
  if (hasOwn(options, 'type')) out.type = String(options.type);
  if (options.quality !== undefined) {
    const value = options.quality instanceof Number ? options.quality.valueOf() : options.quality;
    if (typeof value !== 'number') throw new Error(`quality: expected integer, got ${typeof value}`);
    // Preserve non-finite numbers through JSON for the core's integer check.
    out.quality = String(value);
  }
  out.omitBackground = optionalBoolean(options, 'omitBackground');
  return out;
}

function encodeEvaluateArg(arg) {
  if (arguments.length === 0 || typeof arg === 'undefined') return undefined;
  return JSON.stringify(arg);
}

function decodeWireValue(wireJson) {
  try {
    return native.decodeWire(wireJson);
  } catch (error) {
    // The decoder makes no timeout, so the error needs no name of a call.
    throw fromAddon(error);
  }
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
    const nativeOptions = JSON.stringify(normalized);
    const inner = await addonCall('browser.newContext', this._inner.newContext(nativeOptions));
    const context = new BrowserContext(this, inner, normalized);
    this._contexts.push(context);
    return context;
  }

  contexts() {
    return this._contexts.slice();
  }

  isConnected() {
    return this._inner.isConnected();
  }

  version() {
    try {
      return this._inner.version();
    } catch (error) {
      throw fromAddon(error, 'browser.version');
    }
  }

  on(event, handler) {
    (this._events ??= new (require('node:events').EventEmitter)()).on(event, handler);
    return this;
  }

  once(event, handler) {
    (this._events ??= new (require('node:events').EventEmitter)()).once(event, handler);
    return this;
  }

  off(event, handler) {
    this._events?.off(event, handler);
    return this;
  }

  _disconnected() {
    if (this._ended) return;
    this._ended = true;
    for (const context of this._contexts.splice(0)) context._markClosed();
    this._events?.emit('disconnected', this);
  }

  async close() {
    await addonCall('browser.close', this._inner.close());
    this._disconnected();
  }

  wsEndpoint() {
    return this._inner.wsEndpoint();
  }
}

function normalizeCookieUrls(urls) {
  if (urls == null) return [];
  return (Array.isArray(urls) ? urls : [urls]).map(String);
}

// The filter rule of `clearCookies()` of Playwright 1.65: a string must be equal, and a
// regular expression must match. An empty string is a filter too. In Playwright 1.59, an
// empty string was no filter.
function cookieFieldMatches(value, filter) {
  if (filter == null) return true;
  if (filter instanceof RegExp) return regExpMatches(filter, value);
  return value === filter;
}

class Clock {
  constructor(inner) {
    this._inner = inner;
  }

  async _apply(method, value) {
    if (value instanceof Date) {
      if (!Number.isFinite(value.getTime())) throw new Error('Invalid date: ' + value);
      value = value.getTime();
    }
    const number = typeof value === 'number' ? String(value) : undefined;
    const text = typeof value === 'string' ? value : undefined;
    await addonCall('clock.' + method, this._inner.clockApply(method, number, text));
  }

  install({ time } = {}) { return this._apply('install', time); }
  setFixedTime(time) { return this._apply('setFixedTime', time); }
  setSystemTime(time) { return this._apply('setSystemTime', time); }
  pauseAt(time) { return this._apply('pauseAt', time); }
  resume() { return this._apply('resume'); }
  fastForward(ticks) { return this._apply('fastForward', ticks); }
  runFor(ticks) { return this._apply('runFor', ticks); }
}

class BrowserContext {
  constructor(browser, inner, options = {}, isDefault = false) {
    this._browser = browser;
    this._inner = inner;
    this._isDefault = isDefault;
    this._closed = false;
    this._closing = null;
    this._ownerPage = null;
    this._pages = [];
    this._defaultTimeout = options.timeout;
    this._defaultNavigationTimeout = options.navigationTimeout;
  }

  get clock() {
    return (this._clock ??= new Clock(this._inner));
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

  async newPage(options = {}) {
    if (this._ownerPage) throw new Error('Please use browser.newContext()');
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    const inner = await addonCall('browserContext.newPage', this._inner.newPage(optionalBoolean(options, 'background')));
    // A `close()` that ran during the creation also closed this page.
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    return this._adoptPage(inner);
  }

  // Returns the cookies of this context. With URLs, returns only the cookies that a request
  // to one of the URLs sends.
  async cookies(urls) {
    const cookies = this._inner.cookies(normalizeCookieUrls(urls));
    return JSON.parse(await addonCall('browserContext.cookies', cookies));
  }

  async addCookies(cookies) {
    const added = this._inner.addCookies(JSON.stringify(cookies === undefined ? null : cookies));
    await addonCall('browserContext.addCookies', added);
  }

  // Removes the cookies of this context. With `name`, `domain` or `path` (a string or a
  // regular expression each), removes only the cookies that match each given filter.
  async clearCookies(options = {}) {
    if (options == null) options = {};
    const apiName = 'browserContext.clearCookies';
    if (options.name == null && options.domain == null && options.path == null) {
      await addonCall(apiName, this._inner.clearCookies());
      return;
    }
    const matching = JSON.parse(await addonCall(apiName, this._inner.cookiesForClear())).filter(
      (cookie) =>
        cookieFieldMatches(cookie.name, options.name) &&
        cookieFieldMatches(cookie.domain, options.domain) &&
        cookieFieldMatches(cookie.path, options.path)
    );
    if (matching.length === 0) return;
    await addonCall(apiName, this._inner.addCookies(JSON.stringify(matching)));
  }

  // Applies to the open pages of this context and to each page that it opens later.
  async setOffline(offline) {
    await addonCall('browserContext.setOffline', this._inner.setOffline(Boolean(offline)));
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
    for (const page of this._pages.splice(0)) page._markClosed();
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
      this._closing = addonCall('browserContext.close', this._inner.close(timeout)).then(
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

class WebMCP {
  constructor(page, frameId) {
    this._page = page;
    this._frameId = frameId;
  }

  async tools(options = {}) {
    const raw = await addonCall(
      'webmcp.tools',
      this._page._inner.webmcp(this._frameId, undefined, undefined, timeoutOption(options))
    );
    return JSON.parse(raw);
  }

  async callTool(name, input, options = {}) {
    if (typeof name !== 'string') throw new Error('webmcp.callTool: name must be a string');
    const raw = await addonCall(
      'webmcp.callTool',
      this._page._inner.webmcp(this._frameId, name, JSON.stringify(input), timeoutOption(options))
    );
    return JSON.parse(raw);
  }
}

class Frame {
  constructor(page, id) {
    this._page = page;
    this._id = id;
    this._name = '';
    this._url = '';
    this.webmcp = new WebMCP(page, id);
  }

  page() {
    return this._page;
  }

  name() {
    return this._name;
  }

  url() {
    return this._id === undefined ? this._page.url() : this._url;
  }
}

class Page {
  constructor(inner, context) {
    this._inner = inner;
    this._context = context || null;
    this._closed = false;
    // One function for each `waitForTimeout()` in progress. The function ends that wait.
    this._timeoutWaits = new Set();
  }

  get clock() {
    return this._context.clock;
  }

  mainFrame() {
    return (this._mainFrame ??= new Frame(this));
  }

  get webmcp() {
    return this.mainFrame().webmcp;
  }

  frames() {
    const main = this.mainFrame();
    const current = new Map();
    const frames = [];
    for (const { id, parentId, name, url, detached } of JSON.parse(this._inner.cachedFrameTree())) {
      if (detached) continue;
      const frame = parentId === null ? main : this._frames?.get(id) ?? new Frame(this, id);
      frame._name = name;
      frame._url = url;
      frames.push(frame);
      if (frame !== main) current.set(id, frame);
    }
    this._frames = current;
    return frames.length ? frames : [main];
  }

  frame(options) {
    const { name, url } = typeof options === 'string' ? { name: options } : options;
    const matches = url === undefined ? undefined : urlMatcher(url);
    return this.frames().find((frame) =>
      (name === undefined || frame.name() === name) && (!matches || matches(frame.url()))
    ) ?? null;
  }

  // This package closed the page, its context, or its browser.
  _markClosed() {
    this._closed = true;
    for (const end of this._timeoutWaits) end();
    this._timeoutWaits.clear();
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

  // The URL of the main frame.
  url() {
    return this._inner.url();
  }

  // A navigation: the engine call, the wait of `slowMo`, and the response of the main
  // document, or null when the navigation has none.
  async _navigate(apiName, operation) {
    const response = await paced(this._browser, addonCall(apiName, operation));
    return response === 'null' ? null : parseRustJson(response);
  }

  async goto(url, options = {}) {
    return this._navigate(
      'page.goto',
      this._inner.goto(
        String(url),
        waitUntilOption(options),
        timeoutOption(options),
        options.referer == null ? undefined : String(options.referer)
      )
    );
  }

  async reload(options = {}) {
    return this._navigate('page.reload', this._inner.reload(waitUntilOption(options), timeoutOption(options)));
  }

  // Returns null when the history has no entry in that direction.
  async goBack(options = {}) {
    return this._navigate('page.goBack', this._inner.goBack(waitUntilOption(options), timeoutOption(options)));
  }

  async goForward(options = {}) {
    return this._navigate(
      'page.goForward',
      this._inner.goForward(waitUntilOption(options), timeoutOption(options))
    );
  }

  // Waits until the document has the load state: `load` (the default), `domcontentloaded`,
  // `networkidle` or `commit`.
  async waitForLoadState(state, options = {}) {
    await addonCall(
      'page.waitForLoadState',
      this._inner.waitForLoadState(state == null ? undefined : String(state), timeoutOption(options))
    );
  }

  // Waits until the main frame has a URL that matches, and then for the load state. As in
  // Playwright, the URL of each navigation counts, also of one in the same document.
  async waitForURL(url, options = {}) {
    const apiName = 'page.waitForURL';
    const waitUntil = waitUntilOption(options);
    // A wrong state fails here, and not after the wait for the URL. The message is that of
    // Playwright.
    if (waitUntil !== undefined && !LOAD_STATES.has(waitUntil)) {
      throw new Error('waitUntil: expected one of (load|domcontentloaded|networkidle|commit)');
    }
    const matches = urlMatcher(url);
    const limit = this._inner.navigationTimeout(timeoutOption(options));
    let watcher;
    try {
      watcher = this._inner.watchNavigations(limit, waitUntil, typeof url === 'string' ? url : undefined);
      let current = watcher.current();
      while (!matches(current)) {
        current = await watcher.next();
      }
      await watcher.waitForState(waitUntil);
    } catch (error) {
      throw fromAddon(error, apiName);
    } finally {
      if (watcher) watcher.close();
    }
  }

  // Waits for `timeout` milliseconds. As in Playwright, a close of the page ends the wait
  // with an error. So a long wait does not keep the process alive after the close.
  waitForTimeout(timeout) {
    return new Promise((resolve, reject) => {
      if (this._closed) {
        reject(new Error(TARGET_CLOSED_MESSAGE));
        return;
      }
      const end = () => {
        clearTimeout(timer);
        reject(new Error(TARGET_CLOSED_MESSAGE));
      };
      const timer = setTimeout(() => {
        this._timeoutWaits.delete(end);
        resolve();
      }, Number(timeout));
      this._timeoutWaits.add(end);
    });
  }

  async click(selector, options = {}) {
    await paced(
      this._browser,
      addonCall('page.click', this._inner.click(String(selector), timeoutOption(options)))
    );
  }

  async fill(selector, value, options = {}) {
    await paced(
      this._browser,
      addonCall('page.fill', this._inner.fill(String(selector), String(value), timeoutOption(options)))
    );
  }

  async content(options = {}) {
    return addonCall('page.content', this._inner.content(optionalBoolean(options, 'includeShadow')));
  }

  async title(options = {}) {
    return addonCall('page.title', this._inner.title(timeoutOption(options)));
  }

  async textContent(selector, options = {}) {
    return addonCall(
      'page.textContent',
      this._inner.textContent(String(selector), timeoutOption(options))
    );
  }

  async evaluate(expression, arg, options = {}) {
    const source = typeof expression === 'function' ? expression.toString() : String(expression);
    const evaluated = this._inner.evaluate(source, encodeEvaluateArg(arg), timeoutOption(options));
    return parseRustJson(await addonCall('page.evaluate', evaluated));
  }

  async screenshot(options = {}) {
    const normalized = normalizeScreenshotOptions(options);
    const bytes = await addonCall('page.screenshot', this._inner.screenshot(JSON.stringify(normalized)));
    return Buffer.from(bytes);
  }

  async close(options = {}) {
    const context = this._context;
    const timeout = timeoutOption(options);
    // A page from `browser.newPage()` owns its context. As in Playwright, its `close()` closes
    // that context, and the context closes the page. Playwright does not apply
    // `runBeforeUnload` to such a page either.
    if (context && context._ownerPage === this) {
      await context._close(timeout);
      return;
    }
    const runBeforeUnload = options.runBeforeUnload == null ? undefined : Boolean(options.runBeforeUnload);
    await addonCall('page.close', this._inner.close(timeout, runBeforeUnload));
    // With `runBeforeUnload`, the page can stay open.
    if (!runBeforeUnload) this._markClosed();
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
    const launched = native.launchChromium(JSON.stringify(normalizeLaunchOptions(options)));
    const inner = await addonCall('chromium.launch', launched);
    const browser = new Browser(inner, options);
    if (options != null && hasOwn(options, 'userDataDir')) {
      const context = new BrowserContext(browser, inner.defaultContext(), {}, true);
      browser._contexts.push(context);
      browser._profileContext = context;
    }
    return browser;
  },
  async connect(endpoint, options = {}) {
    if (endpoint != null && typeof endpoint === 'object') {
      options = endpoint;
      endpoint = options.wsEndpoint ?? options.endpoint;
    }
    const { headers, timeout, slowMo, exposeNetwork, launchOptions, signal } = options;
    const args = JSON.stringify({
      headers: headers == null ? undefined : stringValues(headers),
      timeout, slowMo, exposeNetwork, launchOptions
    });
    const operation = new native.RemoteConnect();
    const cancel = () => operation.cancel();
    if (signal?.aborted) throw signal.reason;
    signal?.addEventListener('abort', cancel, { once: true });
    try {
      const inner = await addonCall('chromium.connect', operation.connect(String(endpoint), args));
      const browser = new Browser(inner, options);
      const owner = new WeakRef(browser);
      inner.disconnectSignal().wait().then(() => owner.deref()?._disconnected());
      return browser;
    } finally {
      signal?.removeEventListener('abort', cancel);
    }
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
    const apiName = 'chromium.connectOverCDP';
    const inner = await addonCall(apiName, native.connectOverCdp(String(endpointURL), timeout, headers));
    const browser = new Browser(inner, options);
    try {
      const context = new BrowserContext(browser, inner.defaultContext(), {}, true);
      browser._contexts.push(context);
      const remaining = timeout > 0 ? Math.max(1, timeout - (Date.now() - started)) : timeout;
      const open = await addonCall(apiName, context._inner.pages(remaining));
      for (const page of open) context._adoptPage(page);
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
  errors: { TimeoutError },
  Browser,
  BrowserContext,
  Page,
  Frame,
  WebMCP,
  _decodeWireValue: decodeWireValue,
  _urlMatcher: urlMatcher,
  _native: native
};
