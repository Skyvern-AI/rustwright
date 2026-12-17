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
    this.queue = [];
    this.waiting = [];
  }

  async setRoutes(specs) {
    this.setCalls += 1;
    this.specs = specs;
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
    this.sent.push({ kind: 'fulfill', id, status, headers, body, phrase });
  }

  async continueRequest(id, options) {
    this.sent.push({ kind: 'continue', id, options });
  }

  async fail(id, reason) {
    this.sent.push({ kind: 'fail', id, reason });
  }

  async close() {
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
try {
  ({ chromium, _routeGlob: routeGlob } = require('../index.cjs'));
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

  await page.unroute(/css$/);
  // A regular expression is another object, so it was not removed.
  assert.equal(session.closed, false);
  await page.unrouteAll();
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

test('the times option follows the Python package', async () => {
  const { page } = await setup();
  const count = async (times) => {
    let calls = 0;
    await page.route('**/*', (route) => {
      calls += 1;
      return route.fallback();
    }, { times });
    const current = sessions[sessions.length - 1];
    const ids = current.specs.map((spec) => spec.id);
    for (let index = 0; index < 3; index += 1) {
      current.push(paused(`r${index}`, 'http://a.test/', ids));
    }
    await until(() => current.sent.length === 3);
    await page.unrouteAll();
    return calls;
  };
  assert.equal(await count(1.2), 2);
  assert.equal(await count(-4), 1);
  assert.equal(await count(0), 3);
  assert.equal(await count(undefined), 3);
  await assert.rejects(page.route('**/*', () => {}, { times: 'x' }), /route times must be a positive integer/);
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

test('a handler that throws fails the request and the error reaches unroute', async () => {
  const { page } = await setup();
  const handler = () => {
    throw new Error('handler broke');
  };
  await page.route('**/*', handler);
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.sent.length === 1);
  assert.deepEqual(session.sent[0], { kind: 'fail', id: 'r1', reason: 'Failed' });
  await assert.rejects(page.unroute('**/*', handler), /handler broke/);

  // The last unroute closed that session, so a new route makes another one.
  await page.route('**/*', handler);
  const next = sessions[sessions.length - 1];
  assert.notEqual(next, session);
  next.push(paused('r2', 'http://a.test/', next.specs.map((spec) => spec.id)));
  await until(() => next.sent.length === 1);
  await page.unrouteAll({ behavior: 'ignoreErrors' });
});

test('unrouteAll with wait lets the running handler finish and throws what it threw', async () => {
  const { page } = await setup();
  let release;
  const gate = new Promise((resolve) => {
    release = resolve;
  });
  await page.route('**/*', async (route) => {
    await gate;
    await route.fulfill({ body: 'late' });
    throw new Error('after the answer');
  });
  const [session] = sessions;
  session.push(paused('r1', 'http://a.test/', session.specs.map((spec) => spec.id)));
  await until(() => session.waiting.length === 0 && session.queue.length === 0);
  let finished = false;
  const unrouted = page.unrouteAll({ behavior: 'wait' }).then(
    () => {
      finished = true;
    },
    (error) => {
      finished = true;
      return error;
    }
  );
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(finished, false, 'unrouteAll waits for the handler');
  release();
  const error = await unrouted;
  assert.equal(error.message, 'after the answer');
  assert.equal(session.sent[0].kind, 'fulfill');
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
