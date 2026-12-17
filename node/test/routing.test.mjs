import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

const require = createRequire(import.meta.url);
const nativePath = require.resolve('../native.cjs');
const cachedNative = require.cache[nativePath];

// These tests run only the JavaScript layer. The addon is a script of answers, and a test
// plays the browser: it pushes the paused requests and reads what the handlers answered.
const sessions = [];

function addonError(kind, message) {
  return new Error(`${kind}\u0001${message}`);
}

class FakeSession {
  constructor() {
    this.specs = [];
    this.setCalls = 0;
    this.closed = false;
    this.sent = [];
    this.events = [];
    this.failNext = null;
    this.queue = [];
    this.waiting = [];
  }

  async setRoutes(specs) {
    this.setCalls += 1;
    this.specs = specs;
    this.events.push(`set:${specs.length}`);
  }

  next() {
    if (this.queue.length > 0) return Promise.resolve(this.queue.shift());
    if (this.closed) return Promise.resolve(null);
    return new Promise((resolve) => this.waiting.push(resolve));
  }

  push(paused) {
    const waiting = this.waiting.shift();
    if (waiting) waiting(paused);
    else this.queue.push(paused);
  }

  async fulfill(id, status, headers, body, phrase) {
    this.events.push('fulfill');
    if (this.failNext === 'fulfill') {
      this.failNext = null;
      throw new Error('the browser refused the answer');
    }
    this.sent.push({ kind: 'fulfill', id, status, headers, body, phrase });
  }

  async continueRequest(id, options) {
    this.sent.push({ kind: 'continue', id, options });
  }

  async fail(id, reason) {
    this.events.push('fail');
    this.sent.push({ kind: 'fail', id, reason });
  }

  async close() {
    this.events.push('close');
    this.closed = true;
    for (const waiting of this.waiting.splice(0)) waiting(null);
  }

  idOf(glob) {
    return this.specs.find((spec) => spec.glob === glob).id;
  }
}

class FakePage {
  routeSession() {
    const session = new FakeSession();
    sessions.push(session);
    return session;
  }

  async close() {}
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
    launchChromium: async () => new FakeBrowser(),
    urlGlobMatches(glob) {
      if (glob.endsWith('{a')) throw addonError('error', `Invalid glob pattern ${JSON.stringify(glob)}: unmatched '{'`);
      return true;
    }
  }
};

let chromium;
let routeGlob;
let setRouteErrorSink;
try {
  ({ chromium, _routeGlob: routeGlob, _setRouteErrorSink: setRouteErrorSink } = require('../index.cjs'));
} finally {
  if (cachedNative) require.cache[nativePath] = cachedNative;
  else delete require.cache[nativePath];
}

async function setup() {
  sessions.length = 0;
  const browser = await chromium.launch();
  const context = await browser.newContext();
  const page = await context.newPage();
  return { browser, context, page };
}

// A paused request as the addon gives it.
function paused(id, url, matched, extra = {}) {
  return {
    id,
    url,
    matched,
    method: 'GET',
    resourceType: 'Fetch',
    headers: [],
    postData: null,
    networkId: null,
    frameId: null,
    ...extra
  };
}

// Waits until the condition holds. The handlers run on later turns of the event loop.
async function until(condition) {
  for (let turn = 0; turn < 200; turn += 1) {
    if (condition()) return;
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.fail('the condition did not hold');
}

test('a page that has no route makes no routing session', async () => {
  const { page } = await setup();
  assert.equal(sessions.length, 0);
  await page.unroute('**/*.js');
  await page.unrouteAll();
  assert.equal(sessions.length, 0);
});

test('the first route starts the session, and the last unroute closes it', async () => {
  const { page } = await setup();
  const first = () => {};
  const second = () => {};
  await page.route('**/*.js', first);
  assert.equal(sessions.length, 1);
  const [session] = sessions;
  assert.deepEqual(session.specs.map((spec) => spec.glob ?? null), ['**/*.js']);

  await page.route(/css$/, second);
  assert.deepEqual(session.specs.map((spec) => spec.glob ?? null), ['**/*.js', null]);

  await page.unroute('**/*.js', first);
  assert.deepEqual(session.specs.map((spec) => spec.glob ?? null), [null]);
  assert.equal(session.closed, false);

  // Another RegExp object with the same source and flags is the same route, as in Playwright.
  await page.unroute(/css$/);
  assert.equal(session.closed, true);
});

test('a glob goes to the engine in the form of the browser URL', async () => {
  const { page } = await setup();
  await page.route('http://Example.com:80/a/**', () => {});
  assert.equal(sessions[0].specs[0].glob, 'http://example.com/a/**');
  assert.equal(routeGlob('http://Example.com:80/a/**'), 'http://example.com/a/**');
});

test('a glob that does not compile fails the call and leaves no route', async () => {
  const { page } = await setup();
  await assert.rejects(page.route('**/{a', () => {}), /Invalid glob pattern "\*\*\/\{a": unmatched '\{'/);
  assert.equal(sessions.length, 0);
  await assert.rejects(page.route({}, () => {}), /url parameter should be string, RegExp, URLPattern or function/);
});

test('the last route that was added runs first, and a fallback goes on to the next', async () => {
  const { page } = await setup();
  const order = [];
  await page.route('**/*', async (route) => {
    order.push('first');
    await route.continue();
  });
  await page.route('**/*', async (route) => {
    order.push('second');
    await route.fallback();
  });
  await page.route('**/*', async (route) => {
    order.push('third');
    await route.fallback();
  });
  const [session] = sessions;
  const ids = session.specs.map((spec) => spec.id);
  session.push(paused('r1', 'http://a.test/x', ids));
  await until(() => session.sent.length === 1);
  assert.deepEqual(order, ['third', 'second', 'first']);
  assert.equal(session.sent[0].kind, 'continue');
});

test('a request that no route matches is continued as it is', async () => {
  const { page } = await setup();
  let called = false;
  await page.route(/never/, () => {
    called = true;
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/x', []));
  await until(() => session.sent.length === 1);
  assert.equal(called, false);
  assert.deepEqual(session.sent[0], { kind: 'continue', id: 'r1', options: undefined });
});

test('a function and a regular expression match in JavaScript', async () => {
  const { page } = await setup();
  const seen = [];
  await page.route((url) => url.pathname === '/fn', (route) => {
    seen.push('function');
    return route.abort();
  });
  await page.route(/\/re$/, (route) => {
    seen.push('regexp');
    return route.abort();
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/fn', []));
  session.push(paused('r2', 'http://a.test/re', []));
  session.push(paused('r3', 'http://a.test/none', []));
  await until(() => session.sent.length === 3);
  assert.deepEqual(seen.sort(), ['function', 'regexp']);
  assert.equal(session.sent.filter((sent) => sent.kind === 'fail').length, 2);
  assert.equal(session.sent.filter((sent) => sent.kind === 'continue').length, 1);
});

test('the routes of a page run before the routes of its context', async () => {
  const { context, page } = await setup();
  const order = [];
  await page.route('**/*', async (route) => {
    order.push('page');
    await route.fallback();
  });
  await context.route('**/*', async (route) => {
    order.push('context');
    await route.fallback();
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/x', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(order, ['page', 'context']);
});

test('a context route reaches the open pages and the pages that open later', async () => {
  const { context, page } = await setup();
  await context.route('**/*.png', () => {});
  assert.equal(sessions.length, 1);
  const later = await context.newPage();
  assert.equal(sessions.length, 2, 'the new page has its routing before newPage() resolves');
  assert.deepEqual(sessions[1].specs.map((spec) => spec.glob), ['**/*.png']);
  await context.unrouteAll();
  assert.ok(sessions.every((session) => session.closed));
  assert.ok(page && later);
});

test('times removes the route after its last use', async () => {
  const { page } = await setup();
  let calls = 0;
  await page.route('**/*', (route) => {
    calls += 1;
    return route.fulfill({ body: 'x' });
  }, { times: 2 });
  const [session] = sessions;
  const ids = session.specs.map((spec) => spec.id);
  session.push(paused('r1', 'http://a.test/1', ids));
  session.push(paused('r2', 'http://a.test/2', ids));
  await until(() => session.closed);
  session.closed = false;
  assert.equal(calls, 2);
  assert.deepEqual(session.sent.map((sent) => sent.kind), ['fulfill', 'fulfill']);
});

test('the times option follows Playwright', async () => {
  const { page } = await setup();
  const count = async (options) => {
    let calls = 0;
    await page.route('**/*', (route) => {
      calls += 1;
      return route.fallback();
    }, options);
    const current = sessions[sessions.length - 1];
    const ids = current.specs.map((spec) => spec.id);
    const before = current.sent.length;
    for (let index = 0; index < 3; index += 1) {
      current.push(paused(`r${index}`, 'http://a.test/', ids));
    }
    await until(() => current.sent.length === before + 3);
    await page.unrouteAll();
    return calls;
  };
  assert.equal(await count({ times: 1.2 }), 2);
  assert.equal(await count({ times: -4 }), 1);
  // Playwright expires the route at its first use for 0 and for null.
  assert.equal(await count({ times: 0 }), 1);
  assert.equal(await count({ times: null }), 1);
  assert.equal(await count({ times: 2 }), 2);
  assert.equal(await count({}), 3);
  assert.equal(await count(undefined), 3);
});

test('fulfill sends the status, the headers and the body', async () => {
  const { page } = await setup();
  await page.route('**/*', (route) => route.fulfill({
    status: 201,
    headers: { 'X-Custom': 'yes', 'Content-Length': '99' },
    body: 'hello',
    contentType: 'text/plain'
  }));
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  const [sent] = session.sent;
  assert.equal(sent.status, 201);
  assert.equal(sent.phrase, 'Created');
  assert.equal(sent.body.toString(), 'hello');
  assert.deepEqual(Object.fromEntries(sent.headers.map((entry) => [entry.name, entry.value])), {
    'x-custom': 'yes',
    'content-length': '99',
    'content-type': 'text/plain'
  });
});

test('fulfill with json, a buffer and a file', async () => {
  const { page } = await setup();
  const folder = await mkdtemp(join(tmpdir(), 'rustwright-route-'));
  try {
    const file = join(folder, 'data.json');
    await writeFile(file, '{"from":"file"}');
    const answers = [
      { json: { a: 1 } },
      { body: Buffer.from([1, 2, 3]) },
      { path: file },
      {}
    ];
    await page.route('**/*', (route) => route.fulfill(answers.shift()));
    const [session] = sessions;
    const ids = session.specs.map((spec) => spec.id);
    for (let index = 0; index < 4; index += 1) {
      session.push(paused(`r${index}`, 'http://a.test/', ids));
      await until(() => session.sent.length === index + 1);
    }
    const header = (sent, name) => sent.headers.find((entry) => entry.name === name)?.value;
    const [json, buffer, path, empty] = session.sent;
    assert.equal(json.body.toString(), '{"a":1}');
    assert.equal(header(json, 'content-type'), 'application/json');
    assert.equal(header(json, 'content-length'), '7');
    assert.deepEqual([...buffer.body], [1, 2, 3]);
    assert.equal(header(buffer, 'content-type'), undefined);
    assert.equal(path.body.toString(), '{"from":"file"}');
    assert.equal(header(path, 'content-type'), 'application/json');
    assert.equal(empty.status, 200);
    assert.equal(empty.body, undefined);
    assert.equal(header(empty, 'content-length'), undefined);
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
});

test('fulfill checks its options before it answers', async () => {
  const { page } = await setup();
  const failures = [];
  await page.route('**/*', async (route) => {
    for (const options of [
      { body: 'a', json: {} },
      { body: 5 },
      { status: 'ok' },
      { response: {} }
    ]) {
      failures.push(await route.fulfill(options).then(() => null, (error) => error.message));
    }
    await route.abort();
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(failures, [
    'Can specify either body or json parameters',
    'route.fulfill: body: expected string, got number',
    'route.fulfill: status: expected integer, got string',
    'route.fulfill: the `response` option is not supported yet'
  ]);
  assert.equal(session.sent[0].kind, 'fail', 'a failed check leaves the route open');
});

test('continue sends the overrides, and a fallback sets them for the next handler', async () => {
  const { page } = await setup();
  await page.route('**/*', async (route) => {
    assert.equal(route.request().method(), 'PUT');
    assert.equal(route.request().headers()['x-a'], '1');
    assert.equal(route.request().postData(), '{"k":true}');
    await route.continue({ headers: { 'x-b': '2' } });
  });
  await page.route('**/*', (route) => route.fallback({
    method: 'PUT',
    headers: { 'X-A': '1' },
    postData: { k: true },
    url: 'http://b.test/y'
  }));
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/x', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  const [sent] = session.sent;
  assert.equal(sent.kind, 'continue');
  assert.equal(sent.options.url, 'http://b.test/y');
  assert.equal(sent.options.method, 'PUT');
  assert.deepEqual(sent.options.headers, [{ name: 'x-b', value: '2' }]);
  assert.equal(sent.options.postData.toString(), '{"k":true}');
});

test('a request that every handler passed on is continued with the overrides', async () => {
  const { page } = await setup();
  await page.route('**/*', (route) => route.fallback({ method: 'POST' }));
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/x', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(session.sent[0], {
    kind: 'continue',
    id: 'r1',
    options: { url: undefined, method: 'POST', headers: undefined, postData: undefined }
  });
});

test('continue refuses a URL with another scheme and a URL that does not parse', async () => {
  const { page } = await setup();
  const failures = [];
  await page.route('**/*', async (route) => {
    for (const url of ['https://a.test/x', 'not a url']) {
      failures.push(await route.continue({ url }).then(() => null, (error) => error.message));
    }
    await route.continue();
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/x', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(failures, [
    'route.continue: New URL must have same protocol as overridden URL',
    'route.continue: Invalid URL'
  ]);
});

test('abort maps the error codes, and an unknown code fails', async () => {
  const { page } = await setup();
  const codes = ['blockedbyclient', undefined, 'timedout', 'nope'];
  const failures = [];
  await page.route('**/*', async (route) => {
    const code = codes.shift();
    try {
      await route.abort(code);
    } catch (error) {
      failures.push(error.message);
      await route.abort();
    }
  });
  const [session] = sessions;
  const ids = session.specs.map((spec) => spec.id);
  for (let index = 0; index < 4; index += 1) {
    session.push(paused(`r${index}`, 'http://a.test/', ids));
    await until(() => session.sent.length === index + 1);
  }
  assert.deepEqual(session.sent.map((sent) => sent.reason), ['BlockedByClient', 'Failed', 'TimedOut', 'Failed']);
  assert.deepEqual(failures, ['route.abort: Unknown error code: nope']);
});

test('a route that was answered cannot be answered again', async () => {
  const { page } = await setup();
  let second;
  await page.route('**/*', async (route) => {
    await route.fulfill({ body: 'x' });
    second = await route.continue().then(() => null, (error) => error.message);
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => second !== undefined);
  assert.equal(second, 'Route is already handled!');
  assert.equal(session.sent.length, 1);
});

// Runs `body` and returns the errors of the handlers that nobody caught. In production they are
// unhandled rejections, and the test runner would fail on those.
async function collectRejections(body) {
  const seen = [];
  setRouteErrorSink((error) => seen.push(error));
  try {
    await body();
    await new Promise((resolve) => setTimeout(resolve, 20));
  } finally {
    setRouteErrorSink((error) => {
      Promise.reject(error);
    });
  }
  return seen;
}

test('a handler that throws fails the request, and unroute does not throw', async () => {
  const { page } = await setup();
  const handler = () => {
    throw new Error('handler broke');
  };
  await page.route('**/*', handler);
  const [session] = sessions;
  const seen = await collectRejections(async () => {
    session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
    await until(() => session.sent.length === 1);
    await page.unroute('**/*', handler);
  });
  assert.deepEqual(session.sent[0], { kind: 'fail', id: 'r1', reason: 'Failed' });
  // As in Playwright, the error is an unhandled rejection, and unroute() does not throw it.
  assert.deepEqual(seen.map((error) => error.message), ['handler broke']);
});

test('ignoreErrors drops the error of a handler that throws after unroute', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  await page.route('**/*', async () => {
    await gate;
    throw new Error('late failure');
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  const seen = await collectRejections(async () => {
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    release();
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
  assert.deepEqual(seen, []);
});

test('unrouteAll with wait lets the running handler finish', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  await page.route('**/*', async (route) => {
    await gate;
    await route.fulfill({ body: 'late' });
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  let finished = false;
  const unrouted = page.unrouteAll({ behavior: 'wait' }).then(() => {
    finished = true;
  });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(finished, false, 'unrouteAll waits for the handler');
  release();
  await unrouted;
  assert.equal(session.sent[0].kind, 'fulfill');
  assert.equal(session.events.at(-1), 'close');
});

test('a route with times 1 still answers after its use ended the routing', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  await page.route('**/*', async (route) => {
    await gate;
    await route.fulfill({ body: 'mock' });
  }, { times: 1 });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  await until(() => session.events.includes('set:0'));
  assert.equal(session.closed, false, 'the browser keeps pausing requests while the handler runs');
  release();
  await until(() => session.closed);
  assert.deepEqual(session.events.filter((event) => event === 'fulfill' || event === 'close'), ['fulfill', 'close']);
});

test('the last unroute waits for a handler that runs before it ends the routing', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  const handler = async (route) => {
    await gate;
    await route.fulfill({ body: 'mock' });
  };
  await page.route('**/*', handler);
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  await page.unroute('**/*', handler);
  assert.equal(session.closed, false);
  // A request that arrives now has no route left, and the engine can continue it.
  assert.equal(session.specs.length, 0);
  release();
  await until(() => session.closed);
  assert.deepEqual(session.events.filter((event) => event === 'fulfill' || event === 'close'), ['fulfill', 'close']);
  // A new route after that makes a new session.
  await page.route('**/*', () => {});
  assert.equal(sessions.length, 2);
});

test('a route added while the last handler runs keeps the session', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  const handler = async (route) => {
    await gate;
    await route.fulfill({ body: 'mock' });
  };
  await page.route('**/*', handler);
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  await page.unroute('**/*', handler);
  await page.route('**/*.js', () => {});
  release();
  await until(() => session.sent.length === 1);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sessions.length, 1);
  assert.equal(session.closed, false);
});

test('an answer that the browser refused fails the request once', async () => {
  const { page } = await setup();
  await page.route('**/*', (route) => route.fulfill({ body: 'x' }));
  const [session] = sessions;
  session.failNext = 'fulfill';
  const seen = await collectRejections(async () => {
    session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
    await until(() => session.sent.length === 1);
  });
  assert.deepEqual(session.sent, [{ kind: 'fail', id: 'r1', reason: 'Failed' }]);
  assert.deepEqual(seen.map((error) => error.message), ['the browser refused the answer']);
});

test('a handler that catches the error of a refused answer still frees the request', async () => {
  const { page } = await setup();
  await page.route('**/*', async (route) => {
    try {
      await route.fulfill({ body: 'x' });
    } catch {
      // The handler gives up.
    }
  });
  const [session] = sessions;
  session.failNext = 'fulfill';
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(session.sent, [{ kind: 'fail', id: 'r1', reason: 'Failed' }]);
});

test('later handlers are matched against the URL that a fallback set', async () => {
  const { page } = await setup();
  const seen = [];
  await page.route('**/b', (route) => {
    seen.push('b');
    return route.fulfill({ body: 'b' });
  });
  await page.route(/a$/, (route) => {
    seen.push('a');
    return route.fallback({ url: 'http://a.test/b' });
  });
  const [session] = sessions;
  const ids = session.specs.map((spec) => spec.id);
  // The engine matched the glob against the original URL, and it did not match.
  session.push(paused('r1', 'http://a.test/a', []));
  await until(() => session.sent.length === 1);
  assert.deepEqual(seen, ['a', 'b']);
  assert.equal(session.sent[0].kind, 'fulfill');
  assert.ok(ids.length === 2);
});

test('a route function sees the URL after a fallback too', async () => {
  const { page } = await setup();
  const seen = [];
  await page.route((url) => url.pathname === '/b', (route) => {
    seen.push('fn');
    return route.fulfill({ body: 'b' });
  });
  await page.route('**/a', (route) => route.fallback({ url: 'http://a.test/b' }));
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/a', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(seen, ['fn']);
});

test('an abort code that is an inherited property of an object is unknown', async () => {
  const { page } = await setup();
  const outcomes = [];
  await page.route('**/*', async (route) => {
    for (const code of ['constructor', 'toString', '__proto__']) {
      outcomes.push(await route.abort(code).then(() => 'sent', (error) => error.message));
    }
    await route.abort();
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(outcomes.map((outcome) => outcome.startsWith('route.abort: Unknown error code')), [true, true, true]);
});

test('the request reports what the page sent', async () => {
  const { page } = await setup();
  const seen = [];
  await page.route('**/*', async (route, request) => {
    seen.push({
      same: route.request() === request,
      url: request.url(),
      method: request.method(),
      type: request.resourceType(),
      headers: request.headers(),
      all: await request.allHeaders(),
      value: await request.headerValue('CONTENT-TYPE'),
      missing: await request.headerValue('x-none'),
      array: await request.headersArray(),
      text: request.postData(),
      buffer: request.postDataBuffer(),
      json: request.postDataJSON()
    });
    await route.continue();
  });
  const [session] = sessions;
  const ids = session.specs.map((spec) => spec.id);
  session.push(paused('r1', 'http://a.test/api', ids, {
    method: 'POST',
    resourceType: 'XHR',
    headers: [
      { name: 'Content-Type', value: 'application/json' },
      { name: 'Accept', value: 'a' },
      { name: 'accept', value: 'b' }
    ],
    postData: Buffer.from('{"a":1}')
  }));
  session.push(paused('r2', 'http://a.test/form', ids, {
    method: 'POST',
    headers: [{ name: 'Content-Type', value: 'application/x-www-form-urlencoded' }],
    postData: Buffer.from('a=1&b=two')
  }));
  session.push(paused('r3', 'http://a.test/get', ids));
  await until(() => seen.length === 3);
  const [json, form, get] = seen;
  assert.equal(json.same, true);
  assert.equal(json.url, 'http://a.test/api');
  assert.equal(json.method, 'POST');
  assert.equal(json.type, 'xhr');
  assert.deepEqual(json.headers, { 'content-type': 'application/json', accept: 'a, b' });
  assert.deepEqual(json.all, json.headers);
  assert.equal(json.value, 'application/json');
  assert.equal(json.missing, null);
  assert.equal(json.array.length, 3);
  assert.equal(json.text, '{"a":1}');
  assert.deepEqual(json.json, { a: 1 });
  assert.deepEqual(form.json, { a: '1', b: 'two' });
  assert.equal(get.text, null);
  assert.equal(get.buffer, null);
  assert.equal(get.json, null);
});

test('closing the page closes its routing session', async () => {
  const { page } = await setup();
  await page.route('**/*', () => {});
  const [session] = sessions;
  await page.close();
  assert.equal(session.closed, true);
  await assert.rejects(page.route('**/*', () => {}), /Target page, context or browser has been closed/);
});
