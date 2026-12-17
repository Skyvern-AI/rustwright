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

// A route URL is a glob, a regular expression, a URLPattern, or a function. The engine matches a
// glob, and the engine continues a request that matches no glob, so a page with only globs
// needs no call into JavaScript for such a request. A route of another kind is matched here.
function routeTarget(match) {
  if (match === undefined || match === '') return { glob: '**', test: null };
  if (typeof match === 'string') {
    const glob = normalizeUrlGlob(match);
    try {
      // A glob that does not compile is an error of the call that adds the route.
      native.urlGlobMatches(glob, '');
    } catch (error) {
      throw fromAddon(error);
    }
    return { glob, test: null };
  }
  return { glob: null, test: urlMatcher(match) };
}

// Two route URLs are the same when they are equal strings, or regular expressions with the same
// source and flags. This is `urlMatchesEqual()` of Playwright.
function sameRouteUrl(first, second) {
  if (first instanceof RegExp && second instanceof RegExp) {
    return first.source === second.source && first.flags === second.flags;
  }
  return first === second;
}

// What a failed call about a request that is already gone must not report.
const GONE_PATTERN = /closed|disconnected|Invalid InterceptionId|No resource with given|Session with given id/i;

// Awaits a call about a paused request. A request that is gone with its page or browser is not
// an error. Any other failure is reported as a warning, because nobody can handle it.
async function ignoreGone(promise, what) {
  try {
    await promise;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    if (!GONE_PATTERN.test(message)) process.emitWarning(`${what}: ${message}`, 'RustwrightRouteWarning');
  }
}

function deferred() {
  const result = {};
  result.promise = new Promise((resolve) => {
    result.resolve = resolve;
  });
  return result;
}

const ABORT_REASONS = {
  aborted: 'Aborted',
  accessdenied: 'AccessDenied',
  addressunreachable: 'AddressUnreachable',
  blockedbyclient: 'BlockedByClient',
  blockedbyresponse: 'BlockedByResponse',
  connectionaborted: 'ConnectionAborted',
  connectionclosed: 'ConnectionClosed',
  connectionfailed: 'ConnectionFailed',
  connectionrefused: 'ConnectionRefused',
  connectionreset: 'ConnectionReset',
  failed: 'Failed',
  internetdisconnected: 'InternetDisconnected',
  namenotresolved: 'NameNotResolved',
  timedout: 'TimedOut'
};

// The types of the files that `route.fulfill({ path })` serves, by extension.
const MIME_TYPES = {
  '.html': 'text/html',
  '.htm': 'text/html',
  '.css': 'text/css',
  '.js': 'text/javascript',
  '.mjs': 'text/javascript',
  '.json': 'application/json',
  '.map': 'application/json',
  '.txt': 'text/plain',
  '.csv': 'text/csv',
  '.xml': 'application/xml',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.webp': 'image/webp',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.pdf': 'application/pdf',
  '.wasm': 'application/wasm',
  '.mp4': 'video/mp4',
  '.webm': 'video/webm',
  '.mp3': 'audio/mpeg'
};

function routeHeaderEntries(headers, apiName) {
  if (headers == null) return undefined;
  return Object.entries(headers).map(([name, value], index) => {
    if (typeof value !== 'string') {
      throw new Error(`${apiName}: headers[${index}].value: expected string, got ${typeof value}`);
    }
    return { name, value };
  });
}

// The body of an override of `route.continue()` or `route.fallback()`: a string, a buffer, or a
// value that becomes JSON.
function routePostData(postData) {
  if (typeof postData === 'string') return Buffer.from(postData, 'utf8');
  if (Buffer.isBuffer(postData)) return postData;
  if (postData instanceof Uint8Array) return Buffer.from(postData);
  return Buffer.from(JSON.stringify(postData), 'utf8');
}

// A request that a route handler gets. It reads the fields that the addon sent, and a
// `route.fallback()` or `route.continue()` with overrides changes what it reports.
class Request {
  constructor(paused) {
    this._resourceType = paused.resourceType.toLowerCase();
    this._url = paused.url;
    this._method = paused.method;
    this._entries = paused.headers;
    this._headers = null;
    this._postData = paused.postData == null ? null : paused.postData;
    // What `route.fallback()` set. `route.continue()` sends it.
    this._overrides = {};
  }

  url() {
    return this._url;
  }

  method() {
    return this._method;
  }

  resourceType() {
    return this._resourceType;
  }

  // The names in lower case, as in Playwright. A name that comes twice has its values joined.
  headers() {
    if (this._headers === null) {
      const headers = {};
      for (const { name, value } of this._entries) {
        const key = name.toLowerCase();
        headers[key] = hasOwn(headers, key) ? `${headers[key]}, ${value}` : value;
      }
      this._headers = headers;
    }
    return { ...this._headers };
  }

  // The browser reports the headers once, so this is the same as `headers()`.
  async allHeaders() {
    return this.headers();
  }

  async headersArray() {
    return this._entries.map(({ name, value }) => ({ name, value }));
  }

  async headerValue(name) {
    const headers = this.headers();
    const key = String(name).toLowerCase();
    return hasOwn(headers, key) ? headers[key] : null;
  }

  postData() {
    return this._postData === null ? null : this._postData.toString('utf8');
  }

  postDataBuffer() {
    return this._postData;
  }

  postDataJSON() {
    const text = this.postData();
    if (text === null) return null;
    if ((this.headers()['content-type'] || '').includes('application/x-www-form-urlencoded')) {
      return Object.fromEntries(new URLSearchParams(text));
    }
    try {
      return JSON.parse(text);
    } catch {
      throw new Error(`POST data is not a valid JSON object: ${text}`);
    }
  }

  _applyOverrides(overrides) {
    if (overrides.url !== undefined) {
      this._overrides.url = overrides.url;
      this._url = overrides.url;
    }
    if (overrides.method !== undefined) {
      this._overrides.method = overrides.method;
      this._method = overrides.method;
    }
    if (overrides.headers !== undefined) {
      this._overrides.headers = overrides.headers;
      this._entries = overrides.headers;
      this._headers = null;
    }
    if (overrides.postData !== undefined) {
      this._overrides.postData = overrides.postData;
      this._postData = overrides.postData;
    }
  }
}

// The overrides of `route.continue()` and `route.fallback()`, checked and in the form of the
// addon.
function routeOverrides(apiName, options, request) {
  const overrides = {};
  if (options == null) return overrides;
  if (options.url != null) {
    const url = String(options.url);
    let parsed;
    try {
      parsed = new URL(url);
    } catch {
      throw new Error(`${apiName}: Invalid URL`);
    }
    let original = null;
    try {
      original = new URL(request.url());
    } catch {
      // A request URL that does not parse has no scheme to compare.
    }
    if (original !== null && original.protocol !== parsed.protocol) {
      throw new Error(`${apiName}: New URL must have same protocol as overridden URL`);
    }
    overrides.url = url;
  }
  if (options.method != null) overrides.method = String(options.method);
  if (options.headers != null) overrides.headers = routeHeaderEntries(options.headers, apiName);
  if (options.postData != null) overrides.postData = routePostData(options.postData);
  return overrides;
}

// The answer to one paused request. A handler answers with `fulfill()`, `continue()` or
// `abort()`, or passes the request on with `fallback()`.
class Route {
  constructor(session, paused, request) {
    this._session = session;
    this._id = paused.id;
    this._request = request;
    // Set while a handler can still answer.
    this._handling = null;
    // An answer was tried, and it reached the browser.
    this._attempted = false;
    this._done = false;
  }

  request() {
    return this._request;
  }

  _startHandling() {
    this._handling = deferred();
    return this._handling.promise;
  }

  _checkNotHandled() {
    if (this._handling === null) throw new Error('Route is already handled!');
  }

  // Takes the right to answer, runs the answer, and tells the chain of handlers that the
  // request is handled, also when the answer failed.
  async _answer(send) {
    const handling = this._handling;
    this._handling = null;
    this._attempted = true;
    try {
      await send();
      this._done = true;
    } finally {
      handling.resolve(true);
    }
  }

  _sendContinue() {
    const { url, method, headers, postData } = this._request._overrides;
    const options = url === undefined && method === undefined && headers === undefined && postData === undefined
      ? undefined
      : { url, method, headers, postData };
    return addonCall('route.continue', this._session.continueRequest(this._id, options));
  }

  async fulfill(options = {}) {
    this._checkNotHandled();
    if (options == null) options = {};
    if (options.response !== undefined) {
      throw new Error('route.fulfill: the `response` option is not supported yet');
    }
    if (options.json !== undefined && options.body !== undefined) {
      throw new Error('Can specify either body or json parameters');
    }
    let body = options.body;
    if (options.json !== undefined) body = JSON.stringify(options.json);
    if (body !== undefined && typeof body !== 'string' && !Buffer.isBuffer(body) && !(body instanceof Uint8Array)) {
      throw new Error(`route.fulfill: body: expected string, got ${typeof body}`);
    }
    let bytes = null;
    if (options.path != null) {
      bytes = await require('node:fs/promises').readFile(String(options.path));
      // Another call can have answered while the file was read.
      this._checkNotHandled();
    } else if (typeof body === 'string') {
      bytes = Buffer.from(body, 'utf8');
    } else if (body !== undefined) {
      bytes = Buffer.from(body);
    }
    const headers = {};
    for (const key of Object.keys(options.headers || {})) {
      headers[key.toLowerCase()] = String(options.headers[key]);
    }
    if (options.contentType) {
      headers['content-type'] = String(options.contentType);
    } else if (options.json !== undefined) {
      headers['content-type'] = 'application/json';
    } else if (options.path != null) {
      const extension = require('node:path').extname(String(options.path)).toLowerCase();
      headers['content-type'] = MIME_TYPES[extension] || 'application/octet-stream';
    }
    if (bytes !== null && bytes.length > 0 && !hasOwn(headers, 'content-length')) {
      headers['content-length'] = String(bytes.length);
    }
    const status = options.status ? Number(options.status) : 200;
    if (!Number.isInteger(status)) {
      throw new Error(`route.fulfill: status: expected integer, got ${typeof options.status}`);
    }
    const phrase = require('node:http').STATUS_CODES[status] || '';
    const entries = Object.entries(headers).map(([name, value]) => ({ name, value }));
    await this._answer(() =>
      addonCall('route.fulfill', this._session.fulfill(this._id, status, entries, bytes === null ? undefined : bytes, phrase))
    );
  }

  // Sends the request on, with the overrides of this call and of an earlier `fallback()`.
  async continue(options = {}) {
    this._checkNotHandled();
    this._request._applyOverrides(routeOverrides('route.continue', options, this._request));
    await this._answer(() => this._sendContinue());
  }

  // Passes the request to the next handler. The overrides stay for that handler and for the
  // continue at the end of the chain.
  async fallback(options = {}) {
    this._checkNotHandled();
    this._request._applyOverrides(routeOverrides('route.fallback', options, this._request));
    const handling = this._handling;
    this._handling = null;
    handling.resolve(false);
  }

  async abort(errorCode = 'failed') {
    this._checkNotHandled();
    const key = errorCode == null ? 'failed' : String(errorCode);
    const reason = hasOwn(ABORT_REASONS, key) ? ABORT_REASONS[key] : undefined;
    if (reason === undefined) throw new Error(`route.abort: Unknown error code: ${errorCode}`);
    await this._answer(() => addonCall('route.abort', this._session.fail(this._id, reason)));
  }

  // No handler answered. The page gets the request as it is, with the overrides of a fallback.
  async _continueUnhandled() {
    this._handling = null;
    this._done = true;
    await ignoreGone(this._sendContinue(), 'route.continue');
  }

  // The request must not stay paused when a handler threw, or when its answer did not reach the
  // browser. The request fails once, and a request that is gone is not an error.
  async _failUnhandled() {
    if (this._done) return;
    this._handling = null;
    this._done = true;
    await ignoreGone(this._session.fail(this._id, 'Failed'), 'route.abort');
  }
}

// Where the error of a route handler goes. As in Playwright, it is an unhandled rejection. A test
// can replace it.
let routeErrorSink = (error) => {
  Promise.reject(error);
};

function warnRouteSync(error) {
  const message = error instanceof Error ? error.message : String(error);
  if (!GONE_PATTERN.test(message)) process.emitWarning(`routing update: ${message}`, 'RustwrightRouteWarning');
}

// One call of `page.route()` or `context.route()`.
class RouteRegistration {
  constructor(owner, match, handler, times) {
    const target = routeTarget(match);
    this.id = nextRouteId;
    nextRouteId = (nextRouteId + 1) % 0x100000000;
    this.owner = owner;
    this.match = match;
    this.glob = target.glob;
    this.test = target.test;
    this.handler = handler;
    // As in Playwright: no limit without the option. `times: 0` and `times: null` expire the
    // route at its first use, and a fraction rounds up.
    this.times = times === undefined ? Number.MAX_SAFE_INTEGER : times;
    this.handled = 0;
    this.removed = false;
    this.ignoreErrors = false;
    this.urlTest = null;
    // The invocations of the handler that are still running.
    this.active = new Set();
  }

  // Matches the URL that the request has now: after `route.fallback({ url })` it is the new one.
  // The engine already matched the glob against the URL of the paused request.
  matches(paused, url) {
    if (url === paused.url) return this.glob !== null ? paused.matched.includes(this.id) : this.test(url);
    if (this.test !== null) return this.test(url);
    if (this.urlTest === null) {
      this.urlTest = this.match === undefined || this.match === '' ? () => true : urlMatcher(this.match);
    }
    return this.urlTest(url);
  }

  // Counts one use, and removes the route when it is its last one.
  take() {
    const expires = this.handled + 1 >= this.times;
    this.handled += 1;
    if (expires) this.owner._expireRoute(this);
  }

  // Runs the handler. True when the request is handled, and false for a `fallback()`. A handler
  // that throws fails the request and then rejects, as an event handler of Playwright does.
  async invoke(route) {
    const invocation = deferred();
    this.active.add(invocation.promise);
    const answered = route._startHandling();
    try {
      await this.handler(route, route.request());
      const handled = await answered;
      // The handler caught the error of an answer that did not reach the browser.
      if (route._attempted && !route._done) await route._failUnhandled();
      return handled;
    } catch (error) {
      if (this.ignoreErrors) return false;
      await route._failUnhandled();
      throw error;
    } finally {
      this.active.delete(invocation.promise);
      invocation.resolve();
    }
  }
}

let nextRouteId = 1;

// What `unroute()` and `unrouteAll()` do with the routes that they removed. 'wait' waits for the
// handlers that are running. 'ignoreErrors' makes the errors that they throw after this call
// disappear. The default does neither, and no behavior throws what a handler threw.
async function finishUnroute(removed, behavior) {
  if (behavior === 'ignoreErrors') {
    for (const registration of removed) registration.ignoreErrors = true;
  } else if (behavior === 'wait') {
    await Promise.all(removed.flatMap((registration) => [...registration.active]));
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
    const nativeOptions = JSON.stringify({ offline: normalized.offline, proxy: normalized.proxy });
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

  async close() {
    await addonCall('browser.close', this._inner.close());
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
  if (filter instanceof RegExp) return regExpMatches(filter, value);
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
    // The routes of `context.route()`. Each page of the context handles them.
    this._routes = [];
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
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    const inner = await addonCall('browserContext.newPage', this._inner.newPage());
    // A `close()` that ran during the creation also closed this page.
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    const page = this._adoptPage(inner);
    // The first request of the page already goes through the routes of the context.
    if (this._routes.length > 0) await page._syncRoutes();
    return page;
  }

  _expireRoute(registration) {
    this._routes = this._routes.filter((item) => item !== registration);
    registration.removed = true;
    this._syncPages().catch(warnRouteSync);
  }

  _syncPages() {
    return Promise.all(this._pages.map((page) => page._syncRoutes()));
  }

  // As `page.route()`, for each page of this context and for each page that it opens later. A
  // route of a page runs before a route of its context.
  async route(url, handler, options = {}) {
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    const registration = new RouteRegistration(this, url, handler, options == null ? undefined : options.times);
    this._routes.push(registration);
    try {
      await this._syncPages();
    } catch (error) {
      this._routes = this._routes.filter((item) => item !== registration);
      await this._syncPages().catch(() => {});
      throw error;
    }
  }

  async unroute(url, handler) {
    const removed = this._routes.filter(
      (registration) => sameRouteUrl(registration.match, url) && (!handler || registration.handler === handler)
    );
    if (removed.length === 0) return;
    // A request that is being handled right now skips a route that is removed.
    for (const registration of removed) registration.removed = true;
    this._routes = this._routes.filter((registration) => !removed.includes(registration));
    await this._syncPages();
    await finishUnroute(removed, undefined);
  }

  async unrouteAll(options = {}) {
    const behavior = options == null ? undefined : options.behavior;
    const removed = this._routes;
    for (const registration of removed) registration.removed = true;
    this._routes = [];
    await this._syncPages();
    await finishUnroute(removed, behavior);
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
    const matching = JSON.parse(await addonCall(apiName, this._inner.cookies([]))).filter(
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
    const expired = JSON.stringify(matching.map((cookie) => ({ ...cookie, expires: 0 })));
    await addonCall(apiName, this._inner.addCookies(expired));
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

class Page {
  constructor(inner, context) {
    this._inner = inner;
    this._context = context || null;
    this._closed = false;
    // One function for each `waitForTimeout()` in progress. The function ends that wait.
    this._timeoutWaits = new Set();
    // The routes of `page.route()`, the routing of the engine (made on the first route), the
    // handlers in the order that they run, and the last update of the routing in progress.
    this._routes = [];
    this._routeSession = null;
    this._routeChain = null;
    this._routeUpdate = Promise.resolve();
    // The requests whose handlers have not settled.
    this._dispatching = new Set();
  }

  // This package closed the page, its context, or its browser.
  _markClosed() {
    this._closed = true;
    for (const end of this._timeoutWaits) end();
    this._timeoutWaits.clear();
    const session = this._routeSession;
    this._routeSession = null;
    if (session) ignoreGone(session.close(), 'routing close');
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
    const deadline = Date.now() + limit;
    if (!matches(this.url())) {
      const watcher = this._inner.watchNavigations();
      try {
        // The second check is after the start of the watcher, so no navigation is lost:
        // `url()` has each navigation from before the watcher, and the watcher gives each
        // later one.
        let current = this.url();
        while (!matches(current)) {
          const left = deadline - Date.now();
          // `next()` fails when no further navigation can come, and gives null after `left`.
          current = left > 0 ? await addonCall(apiName, watcher.next(left)) : null;
          if (current === null) throw timeoutError(apiName, limit);
        }
      } finally {
        // The watcher costs work for each event of the browser, so it ends before the wait
        // for the load state.
        watcher.close();
      }
    }
    // A page always has a committed document.
    if (waitUntil === 'commit') return;
    const left = Math.max(1, deadline - Date.now());
    await this._inner.waitForLoadState(waitUntil, left).catch((error) => {
      const failure = fromAddon(error, apiName);
      // The engine names the time that was left. The caller gave the whole limit.
      throw failure instanceof TimeoutError ? timeoutError(apiName, limit) : failure;
    });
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

  // The handlers of this page, then those of its context. In each, the last one added runs first.
  _routeHandlers() {
    if (this._routeChain === null) {
      const chain = [...this._routes].reverse();
      if (this._context) chain.push(...[...this._context._routes].reverse());
      this._routeChain = chain;
    }
    return this._routeChain;
  }

  _routeRegistrations() {
    return this._context ? [...this._routes, ...this._context._routes] : [...this._routes];
  }

  // Makes the engine pause the requests that a route can match, and only those pages that have a
  // route pay for it. The calls run one after the other.
  _syncRoutes() {
    this._routeChain = null;
    const update = this._routeUpdate.then(() => this._applyRoutes());
    this._routeUpdate = update.catch(() => {});
    return update;
  }

  async _applyRoutes() {
    if (this._closed) return;
    const registrations = this._routeRegistrations();
    if (registrations.length === 0) {
      const session = this._routeSession;
      if (session === null) return;
      if (this._dispatching.size > 0) {
        // A handler that runs can still answer its request, so the browser keeps pausing
        // requests until the handlers settle. The engine continues the new requests meanwhile.
        await addonCall('page.route', session.setRoutes([]));
        return;
      }
      this._routeSession = null;
      await session.close().catch(warnRouteSync);
      return;
    }
    // napi reads a missing optional field as `undefined` and rejects `null`.
    const specs = registrations.map((registration) =>
      registration.glob === null
        ? { id: registration.id }
        : { id: registration.id, glob: registration.glob }
    );
    if (this._routeSession) {
      await addonCall('page.route', this._routeSession.setRoutes(specs));
      return;
    }
    const session = this._inner.routeSession();
    await addonCall('page.route', session.setRoutes(specs));
    this._routeSession = session;
    this._pumpRoutes(session);
  }

  // Reads the paused requests until the routing ends, and runs the handlers of each one without
  // waiting for the one before. An error of a handler is not caught here: as in Playwright, it
  // is an unhandled rejection, unless `unrouteAll({ behavior: 'ignoreErrors' })` removed it.
  _pumpRoutes(session) {
    (async () => {
      for (;;) {
        let paused;
        try {
          paused = await session.next();
        } catch {
          return;
        }
        if (paused === null) return;
        const dispatch = this._dispatchRoute(session, paused);
        this._dispatching.add(dispatch);
        const finish = () => {
          this._dispatching.delete(dispatch);
          // The last route went while this handler ran: the routing can end now.
          if (this._dispatching.size === 0 && this._routeSession === session && this._routeRegistrations().length === 0) {
            this._syncRoutes().catch(warnRouteSync);
          }
        };
        dispatch.then(finish, (error) => {
          finish();
          routeErrorSink(error);
        });
      }
    })();
  }

  async _dispatchRoute(session, paused) {
    const request = new Request(paused);
    const route = new Route(session, paused, request);
    for (const registration of this._routeHandlers()) {
      if (registration.removed || !registration.matches(paused, request.url())) continue;
      registration.take();
      if (await registration.invoke(route)) return;
    }
    await route._continueUnhandled();
  }

  _expireRoute(registration) {
    this._routes = this._routes.filter((item) => item !== registration);
    registration.removed = true;
    this._syncRoutes().catch(warnRouteSync);
  }

  // Calls `handler(route, request)` for each request that matches `url`: a glob, a regular
  // expression, a URLPattern, or a function of a URL. A handler must answer with
  // `route.fulfill()`, `route.continue()` or `route.abort()`, or pass the request on with
  // `route.fallback()`. The last handler that was added runs first. The page pays for routing
  // only while it has a route.
  async route(url, handler, options = {}) {
    if (this._closed) throw new Error(TARGET_CLOSED_MESSAGE);
    const registration = new RouteRegistration(this, url, handler, options == null ? undefined : options.times);
    this._routes.push(registration);
    try {
      await this._syncRoutes();
    } catch (error) {
      this._routes = this._routes.filter((item) => item !== registration);
      await this._syncRoutes().catch(() => {});
      throw error;
    }
  }

  // Removes the routes with this `url` (the same string or object) and, with `handler`, that
  // handler. When no route is left, the page stops pausing requests.
  async unroute(url, handler) {
    const removed = this._routes.filter(
      (registration) => sameRouteUrl(registration.match, url) && (!handler || registration.handler === handler)
    );
    if (removed.length === 0) return;
    // A request that is being handled right now skips a route that is removed.
    for (const registration of removed) registration.removed = true;
    this._routes = this._routes.filter((registration) => !removed.includes(registration));
    await this._syncRoutes();
    await finishUnroute(removed, undefined);
  }

  // `behavior` 'wait' waits for the handlers that are running and throws what they threw.
  // 'ignoreErrors' ignores their errors, and 'default' does not wait.
  async unrouteAll(options = {}) {
    const behavior = options == null ? undefined : options.behavior;
    const removed = this._routes;
    for (const registration of removed) registration.removed = true;
    this._routes = [];
    await this._syncRoutes();
    await finishUnroute(removed, behavior);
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
  _decodeWireValue: decodeWireValue,
  _urlMatcher: urlMatcher,
  _routeGlob: (glob) => normalizeUrlGlob(glob),
  _setRouteErrorSink: (sink) => {
    routeErrorSink = sink;
  },
  _native: native
};
