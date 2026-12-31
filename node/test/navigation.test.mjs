import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import test from 'node:test';

const require = createRequire(import.meta.url);
const nativePath = require.resolve('../native.cjs');
const cachedNative = require.cache[nativePath];

// These tests run only the JavaScript layer. The addon is a script of answers.
const calls = [];

// The error of the addon: the kind, U+0001, the message.
function addonError(kind, message) {
  return new Error(`${kind}\u0001${message}`);
}

class FakeWatcher {
  constructor(page) {
    this.page = page;
  }

  current() {
    return this.page.url();
  }

  async next() {
    calls.push(['watcher.next']);
    const step = this.page.navigations.shift();
    if (step instanceof Error) throw step;
    if (step === undefined) throw addonError('navigation_timeout', this.page.waitFailure);
    return step;
  }

  async waitForState(state) {
    calls.push(['watcher.waitForState', state]);
    if (this.page.loadStateFailure) throw this.page.loadStateFailure;
  }

  close() {
    calls.push(['watcher.close']);
  }
}

class FakePage {
  constructor() {
    // The answers of `url()`, one for each call. The last one stays.
    this.urls = ['about:blank'];
    this.navigations = [];
    this.loadStateFailure = null;
    this.titleFailure = null;
  }

  url() {
    return this.urls.length > 1 ? this.urls.shift() : this.urls[0];
  }

  navigationTimeout(timeout) {
    return timeout == null ? 30_000 : timeout;
  }

  watchNavigations(timeout, state = 'load', pattern) {
    assert.ok(timeout > 0);
    this.waitFailure = `Timeout ${timeout}ms exceeded.\nCall log:\n  - waiting for navigation to "${pattern}" until "${state}"`;
    calls.push(['page.watchNavigations']);
    return new FakeWatcher(this);
  }

  async waitForLoadState(state, timeout) {
    calls.push(['page.waitForLoadState', state, timeout > 0]);
    if (this.loadStateFailure) throw this.loadStateFailure;
  }

  async title() {
    if (this.titleFailure) throw this.titleFailure;
    return 'title';
  }
}

class FakeContext {
  async newPage() {
    return new FakePage();
  }
}

class FakeBrowser {
  async newContext() {
    return new FakeContext();
  }
}

require.cache[nativePath] = {
  id: nativePath,
  filename: nativePath,
  loaded: true,
  exports: {
    decodeWire: JSON.parse,
    launchChromium: async () => new FakeBrowser()
  }
};

let chromium;
let errors;
let urlMatcher;
try {
  ({ chromium, errors, _urlMatcher: urlMatcher } = require('../index.cjs'));
} finally {
  if (cachedNative) require.cache[nativePath] = cachedNative;
  else delete require.cache[nativePath];
}

async function newPage() {
  const browser = await chromium.launch();
  const context = await browser.newContext();
  const page = await context.newPage();
  calls.length = 0;
  return page;
}

function names() {
  return calls.map((call) => call[0]);
}

test('an addon error gets its kind from the tag in front of the message', async () => {
  const page = await newPage();

  page._inner.titleFailure = addonError('timeout:1500', 'waiting for the document');
  await assert.rejects(page.title(), (error) => {
    assert.ok(error instanceof errors.TimeoutError);
    assert.equal(error.name, 'TimeoutError');
    assert.equal(error.message, 'page.title: Timeout 1500ms exceeded.\nCall log:\n  - waiting for the document');
    return true;
  });

  // A timeout with no detail has no call log.
  page._inner.titleFailure = addonError('timeout:30000', '');
  await assert.rejects(page.title(), (error) => {
    assert.ok(error instanceof errors.TimeoutError);
    assert.equal(error.message, 'page.title: Timeout 30000ms exceeded.');
    return true;
  });

  page._inner.titleFailure = addonError('error', 'Target page, context or browser has been closed');
  await assert.rejects(page.title(), (error) => {
    assert.ok(!(error instanceof errors.TimeoutError));
    assert.equal(error.message, 'Target page, context or browser has been closed');
    return true;
  });

  // An error with no tag, or with another text in front of U+0001, stays as it is.
  for (const untouched of [new Error('plain'), addonError('warning', 'text'), new TypeError('wrong type')]) {
    page._inner.titleFailure = untouched;
    await assert.rejects(page.title(), (error) => error === untouched);
  }
});

test('the URL matcher takes a glob, a regular expression, or a function', () => {
  const rows = [
    // No pattern and an empty pattern match each URL.
    [undefined, 'https://example.test/any', true],
    ['', 'https://example.test/any', true],
    // `**` matches across path segments, and `*` matches inside one segment.
    ['**/login', 'https://example.test/app/login', true],
    ['**/login', 'https://example.test/login/next', false],
    ['https://example.test/*.html', 'https://example.test/a.html', true],
    ['https://example.test/*.html', 'https://example.test/a/b.html', false],
    // A group matches one of its parts.
    ['https://example.test/{a,b}', 'https://example.test/b', true],
    ['https://example.test/{a,b}', 'https://example.test/c', false],
    // A dot is literal.
    ['https://example.test/a.html', 'https://example.test/a-html', false],
    [/\/done$/, 'https://example.test/done', true],
    [/\/done$/, 'https://example.test/done/more', false],
    [(url) => url.searchParams.get('step') === '2', 'https://example.test/?step=2', true],
    [(url) => url.searchParams.get('step') === '2', 'https://example.test/?step=1', false],
    // A function gets a URL object, so a text that is no URL does not match.
    [() => true, 'not a url', false]
  ];
  for (const [pattern, url, expected] of rows) {
    assert.equal(urlMatcher(pattern)(url), expected, `${String(pattern)} for ${url}`);
  }

  // A global expression matches from the start of the text in each call.
  const global = urlMatcher(/done/g);
  assert.equal(global('https://example.test/done'), true);
  assert.equal(global('https://example.test/done'), true);

  assert.throws(() => urlMatcher(5), /url parameter should be string, RegExp, URLPattern or function/);
});

test('waitForURL uses the registration snapshot when the URL already matches', async () => {
  const page = await newPage();
  page._inner.urls = ['https://example.test/done'];
  await page.waitForURL('**/done');
  assert.deepEqual(calls, [['page.watchNavigations'], ['watcher.waitForState', undefined], ['watcher.close']]);

  calls.length = 0;
  await page.waitForURL('**/done', { waitUntil: 'commit' });
  assert.deepEqual(calls, [['page.watchNavigations'], ['watcher.waitForState', 'commit'], ['watcher.close']]);
});

test('waitForURL takes each navigation of the watcher until one matches', async () => {
  const page = await newPage();
  page._inner.navigations = ['https://example.test/step', 'https://example.test/done', 'https://example.test/later'];
  await page.waitForURL('**/done', { waitUntil: 'domcontentloaded', timeout: 5_000 });
  assert.deepEqual(calls, [
    ['page.watchNavigations'],
    ['watcher.next'],
    ['watcher.next'],
    ['watcher.waitForState', 'domcontentloaded'],
    ['watcher.close']
  ]);
  assert.deepEqual(page._inner.navigations, ['https://example.test/later']);
});

test('waitForURL keeps the match when the predicate changes the URL', async () => {
  const page = await newPage();
  page._inner.urls = ['https://example.test/done'];
  await page.waitForURL(url => {
    page._inner.urls = ['https://example.test/later'];
    return url.pathname === '/done';
  });
  assert.deepEqual(names(), ['page.watchNavigations', 'watcher.waitForState', 'watcher.close']);
});

test('waitForURL reports a timeout with the whole limit', async () => {
  const page = await newPage();
  await assert.rejects(page.waitForURL('**/done', { timeout: 250 }), (error) => {
    assert.ok(error instanceof errors.TimeoutError);
    assert.equal(error.message, 'page.waitForURL: Timeout 250ms exceeded.\nCall log:\n  - waiting for navigation to "**/done" until "load"');
    return true;
  });
  assert.deepEqual(names(), ['page.watchNavigations', 'watcher.next', 'watcher.close']);

  // A timeout in the state wait uses the same limit as the URL wait.
  calls.length = 0;
  page._inner.urls = ['https://example.test/done'];
  page._inner.loadStateFailure = addonError('navigation_timeout', 'Timeout 250ms exceeded.');
  await assert.rejects(page.waitForURL('**/done', { timeout: 250 }), (error) => {
    assert.ok(error instanceof errors.TimeoutError);
    assert.equal(error.message, 'page.waitForURL: Timeout 250ms exceeded.');
    return true;
  });
});

test('waitForURL ends its watcher when no further navigation can come', async () => {
  const page = await newPage();
  const message = 'Target page, context or browser has been closed\nCall log:\n  - waiting for navigation to "**/done" until "load"';
  page._inner.navigations = [addonError('navigation', message)];
  await assert.rejects(page.waitForURL('**/done'), (error) => {
    assert.ok(!(error instanceof errors.TimeoutError));
    assert.equal(error.message, `page.waitForURL: ${message}`);
    return true;
  });
  assert.deepEqual(names(), ['page.watchNavigations', 'watcher.next', 'watcher.close']);
});

test('waitForURL rejects an unknown waitUntil before it waits', async () => {
  const page = await newPage();
  await assert.rejects(
    page.waitForURL('**/done', { waitUntil: 'loaded' }),
    /waitUntil: expected one of \(load\|domcontentloaded\|networkidle\|commit\)/
  );
  assert.deepEqual(calls, []);
});
