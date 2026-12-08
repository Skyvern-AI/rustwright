import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import test from 'node:test';

const require = createRequire(import.meta.url);
const nativePath = require.resolve('../native.cjs');
const cachedNative = require.cache[nativePath];

// These tests run only the JavaScript layer. The addon is a recorder.
const calls = [];

class FakePage {
  constructor(context) {
    this.context = context;
    this.failNextGoto = false;
  }

  setDefaultTimeout(timeout) {
    calls.push(['page.setDefaultTimeout', timeout]);
  }

  setDefaultNavigationTimeout(timeout) {
    calls.push(['page.setDefaultNavigationTimeout', timeout]);
  }

  async goto() {
    if (this.failNextGoto) throw new Error('net::ERR_FAILED');
    return 'null';
  }

  async close() {
    calls.push(['page.close', this.context.name]);
  }
}

class FakeContext {
  constructor(name) {
    this.name = name;
  }

  async newPage() {
    calls.push(['context.newPage', this.name]);
    return new FakePage(this);
  }

  async close() {
    calls.push(['context.close', this.name]);
  }
}

class FakeBrowser {
  defaultContext() {
    calls.push(['browser.defaultContext']);
    return new FakeContext('default');
  }

  async newContext(options) {
    calls.push(['browser.newContext', options]);
    return new FakeContext('isolated');
  }

  async close() {
    calls.push(['browser.close']);
  }
}

require.cache[nativePath] = {
  id: nativePath,
  filename: nativePath,
  loaded: true,
  exports: {
    decodeWire: JSON.parse,
    launchChromium: async (options) => {
      calls.push(['launchChromium', JSON.parse(options)]);
      return new FakeBrowser();
    }
  }
};

let chromium;
try {
  ({ chromium } = require('../index.cjs'));
} finally {
  if (cachedNative) require.cache[nativePath] = cachedNative;
  else delete require.cache[nativePath];
}

function names() {
  return calls.map((call) => call[0]);
}

test('launch({ userDataDir }) gives the profile as the default context', async () => {
  calls.length = 0;
  const browser = await chromium.launch({ userDataDir: '/profiles/a' });
  assert.deepEqual(calls[0], ['launchChromium', { userDataDir: '/profiles/a' }]);
  assert.equal(browser.contexts().length, 1);
  const profile = browser.contexts()[0];

  const page = await browser.newPage({ timeout: 1234, navigationTimeout: 5678 });
  assert.equal(page.context(), profile);
  assert.deepEqual(profile.pages(), [page]);
  // The page is in the default context, and no isolated context exists.
  assert.deepEqual(calls.slice(-3), [
    ['context.newPage', 'default'],
    ['page.setDefaultTimeout', 1234],
    ['page.setDefaultNavigationTimeout', 5678]
  ]);
  assert.ok(!names().includes('browser.newContext'));

  // `page.close()` closes only the page. The profile context stays open.
  await page.close();
  assert.deepEqual(calls.at(-1), ['page.close', 'default']);
  assert.deepEqual(profile.pages(), []);
  assert.equal(browser.contexts().length, 1);

  // An isolated context is still available, and it is a different context.
  const isolated = await browser.newContext();
  assert.notEqual(isolated, profile);
  assert.equal(browser.contexts().length, 2);

  // The close of the profile context is the close of the browser.
  await profile.close();
  assert.ok(names().includes('browser.close'));
  assert.equal(browser.contexts().length, 0);
});

test('launch({ userDataDir }): newPage() rejects the options of an isolated context', async () => {
  calls.length = 0;
  const browser = await chromium.launch({ userDataDir: '/profiles/b' });
  await assert.rejects(browser.newPage({ offline: true }), /launch\(\{ userDataDir \}\)/);
  await assert.rejects(
    browser.newPage({ proxy: { server: 'http://127.0.0.1:1' } }),
    /launch\(\{ userDataDir \}\)/
  );
  assert.ok(!names().includes('context.newPage'));
  // `offline: false` is the default, so it is not an error.
  await browser.newPage({ offline: false });
  assert.deepEqual(calls.at(-1), ['context.newPage', 'default']);
});

test('launch() without userDataDir has no default context', async () => {
  calls.length = 0;
  const browser = await chromium.launch();
  assert.equal(browser.contexts().length, 0);
  assert.ok(!names().includes('browser.defaultContext'));

  const page = await browser.newPage();
  assert.deepEqual(names().slice(-2), ['browser.newContext', 'context.newPage']);
  assert.equal(browser.contexts().length, 1);
  // The page owns its context, so its close closes that context.
  await page.close();
  assert.deepEqual(calls.at(-1), ['context.close', 'isolated']);
  assert.equal(browser.contexts().length, 0);
});

test('context.newPage() after close() fails before the addon call', async () => {
  calls.length = 0;
  const browser = await chromium.launch();
  const context = await browser.newContext();
  await context.close();
  calls.length = 0;
  await assert.rejects(context.newPage(), /has been closed/);
  assert.deepEqual(calls, []);
});

test('slowMo also waits after an action that failed', async () => {
  const browser = await chromium.launch({ slowMo: 60 });
  const page = await browser.newPage();
  page._inner.failNextGoto = true;
  const started = Date.now();
  await assert.rejects(page.goto('http://example.test/'), /ERR_FAILED/);
  assert.ok(Date.now() - started >= 50, 'the wait of slowMo must follow the failed goto');
});
