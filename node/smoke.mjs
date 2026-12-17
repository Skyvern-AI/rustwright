import { mkdtemp, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { chromium, errors } from './index.mjs';

const screenshotPath = join(tmpdir(), `rustwright-node-smoke-${process.pid}.png`);
const html = `<!doctype html>
<html>
  <head><title>Rustwright Node Smoke</title></head>
  <body>
    <h1 id="message">ready</h1>
    <input id="name" />
    <button id="go" onclick="document.querySelector('#message').textContent = document.querySelector('#name').value">Go</button>
  </body>
</html>`;

function check(condition, message) {
  if (!condition) throw new Error(`Node smoke: ${message}`);
}

// A server that answers each request with a page whose title is the prefix and the request URL.
// It never answers a URL that starts with /hang, and the page /stuck has an image from there,
// so its load event does not come.
async function listen(prefix) {
  const server = createServer((request, response) => {
    if (request.url.startsWith('/hang')) return;
    response.setHeader('content-type', 'text/html');
    const image = request.url === '/stuck' ? '<img src="/hang.png">' : '';
    response.end(`<title>${prefix} ${request.url}</title>${image}`);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { server, origin: `http://127.0.0.1:${server.address().port}` };
}

function failureOf(promise) {
  return promise.then(
    () => null,
    (error) => error
  );
}

function messageOfFailure(promise) {
  return failureOf(promise).then((error) => (error ? error.message : ''));
}

function isTimeout(error, message) {
  return error instanceof errors.TimeoutError && error.name === 'TimeoutError' && error.message === message;
}

// Navigation calls, waiters, and the TimeoutError of each call that runs out of time.
async function checkNavigation(browser) {
  const site = await listen('site');
  const page = await browser.newPage();
  try {
    check(page.url() === 'about:blank', `a new page must be at about:blank, got ${page.url()}`);
    check((await page.goBack()) === null, 'goBack() with no history entry must give null');

    await page.goto(`${site.origin}/one`);
    await page.goto(`${site.origin}/two`);
    check(page.url() === `${site.origin}/two`, 'url() must give the URL of the last navigation');
    const reloaded = await page.reload();
    check(reloaded && reloaded.status === 200 && reloaded.url === `${site.origin}/two`, 'reload() must give the response of the document');
    const back = await page.goBack();
    check(back && back.url === `${site.origin}/one` && page.url() === `${site.origin}/one`, 'goBack() must go to the entry before');
    check((await page.title()) === 'site /one', 'goBack() must show the document of the entry before');
    await page.goForward({ waitUntil: 'domcontentloaded' });
    check(page.url() === `${site.origin}/two`, 'goForward() must go to the next entry');

    await page.waitForLoadState();
    await page.waitForLoadState('domcontentloaded');
    await page.waitForLoadState('networkidle');
    await page.waitForLoadState('commit');
    // The quiet time of `networkidle` is part of the wait, so the limit applies to it.
    const noQuiet = await failureOf(page.waitForLoadState('networkidle', { timeout: 100 }));
    check(isTimeout(noQuiet, 'page.waitForLoadState: Timeout 100ms exceeded.'), `the timeout must limit the quiet time of networkidle, got ${noQuiet && noQuiet.message}`);
    const badState = await failureOf(page.waitForLoadState('later'));
    check(badState && !(badState instanceof errors.TimeoutError) && badState.message.includes('load state must be'), 'an unknown load state must fail with a clear message');

    // A URL that matches now, and the three forms of the URL argument.
    await page.waitForURL('**/two');
    await page.waitForURL(`${site.origin}/two`);
    await page.evaluate(() => { setTimeout(() => { location.href = '/three?x=1'; }, 100); });
    await page.waitForURL('**/three?x=1');
    check(page.url() === `${site.origin}/three?x=1` && (await page.title()) === 'site /three?x=1', 'waitForURL() must wait for the navigation and for its load');
    await page.evaluate(() => { setTimeout(() => history.pushState({}, '', '/pushed'), 50); });
    await page.waitForURL(/\/pushed$/);
    check(page.url() === `${site.origin}/pushed`, 'waitForURL() must see a navigation in the same document');
    await page.evaluate(() => { setTimeout(() => { location.hash = 'part'; }, 50); });
    await page.waitForURL((url) => url.hash === '#part', { waitUntil: 'commit' });
    await page.waitForURL('**/pushed#part');
    const oneStar = await failureOf(page.waitForURL('*/pushed#part', { timeout: 200 }));
    check(oneStar instanceof errors.TimeoutError, 'one star must not match across a slash');
    const thrown = await failureOf(page.waitForURL(() => { throw new Error('from the function'); }));
    check(thrown && thrown.message === 'from the function', `an error of the URL function must go to the caller, got ${thrown && thrown.message}`);
    const badMatch = await failureOf(page.waitForURL(42));
    check(badMatch && badMatch.message === 'url parameter should be string, RegExp, URLPattern or function', 'a wrong URL argument must fail with the Playwright message');
    // A glob that does not start with a star gets the form that the browser reports for a URL.
    await page.evaluate(() => history.pushState({}, '', '/with space'));
    await page.waitForURL(`${site.origin}/with space`, { waitUntil: 'commit' });
    await page.evaluate(() => history.pushState({}, '', '/#top'));
    await page.waitForURL(`${site.origin}#top`, { waitUntil: 'commit' });
    const badGlob = await failureOf(page.waitForURL('**/{a,{b}}'));
    check(badGlob && badGlob.message.includes("nested '{' is not supported"), `a glob with a group in a group must fail with a clear message, got ${badGlob && badGlob.message}`);

    // Each call that runs out of time fails with TimeoutError and the Playwright message.
    const noUrl = await failureOf(page.waitForURL('**/never', { timeout: 300 }));
    check(isTimeout(noUrl, 'page.waitForURL: Timeout 300ms exceeded.'), `waitForURL() must fail with TimeoutError, got ${noUrl && noUrl.message}`);
    const hung = await failureOf(page.goto(`${site.origin}/hang`, { timeout: 300 }));
    check(isTimeout(hung, 'page.goto: Timeout 300ms exceeded.'), `goto() must fail with TimeoutError, got ${hung && hung.message}`);
    await page.goto(`${site.origin}/stuck`, { waitUntil: 'domcontentloaded' });
    page.setDefaultNavigationTimeout(250);
    const noLoad = await failureOf(page.waitForLoadState('load'));
    check(isTimeout(noLoad, 'page.waitForLoadState: Timeout 250ms exceeded.'), `waitForLoadState() must use the default navigation timeout, got ${noLoad && noLoad.message}`);
    const noReload = await failureOf(page.reload());
    check(isTimeout(noReload, 'page.reload: Timeout 250ms exceeded.'), `reload() must use the default navigation timeout, got ${noReload && noReload.message}`);
    const stuckUrl = await failureOf(page.waitForURL('**/stuck'));
    check(isTimeout(stuckUrl, 'page.waitForURL: Timeout 250ms exceeded.'), `waitForURL() must name its whole limit when the load does not come, got ${stuckUrl && stuckUrl.message}`);
    page.setDefaultNavigationTimeout(30_000);
    // An action that waits for its element reports the timeout and, in the call log, the
    // state that still blocked the element. The default timeout of the page applies.
    const noElement = await failureOf(page.click('#missing', { timeout: 300 }));
    check(noElement instanceof errors.TimeoutError && noElement.message.startsWith('page.click: Timeout 300ms exceeded.\nCall log:\n  - '), `a click with no element must fail with TimeoutError, got ${noElement && noElement.message}`);
    page.setDefaultTimeout(250);
    const noElementByDefault = await failureOf(page.click('#missing'));
    check(noElementByDefault instanceof errors.TimeoutError && noElementByDefault.message.startsWith('page.click: Timeout 250ms exceeded.'), `click() must use the default timeout, got ${noElementByDefault && noElementByDefault.message}`);
    const noField = await failureOf(page.fill('#missing', 'text'));
    check(noField instanceof errors.TimeoutError && noField.message.startsWith('page.fill: Timeout 250ms exceeded.\nCall log:\n  - '), `fill() must fail with TimeoutError, got ${noField && noField.message}`);
    page.setDefaultTimeout(30_000);

    // Another failure is a plain Error with the message of the engine.
    const gone = await listen('gone');
    await new Promise((resolve) => gone.server.close(resolve));
    const refused = await failureOf(page.goto(`${gone.origin}/`));
    check(refused && !(refused instanceof errors.TimeoutError) && refused.message.includes('ERR_CONNECTION_REFUSED') && !refused.message.includes('\u0001'), `a refused connection must fail with a plain error, got ${refused && refused.message}`);

    const started = Date.now();
    await page.waitForTimeout(60);
    check(Date.now() - started >= 50, 'waitForTimeout() must wait');

    // A close of the page ends its waits at once, with the error of a closed page.
    const leaving = await browser.newPage();
    await leaving.goto(`${site.origin}/one`);
    const closeStarted = Date.now();
    const urlWait = failureOf(leaving.waitForURL('**/never'));
    const timeWait = failureOf(leaving.waitForTimeout(60_000));
    await leaving.close();
    const [urlEnded, timeEnded] = await Promise.all([urlWait, timeWait]);
    for (const [name, ended] of [['waitForURL()', urlEnded], ['waitForTimeout()', timeEnded]]) {
      check(ended && !(ended instanceof errors.TimeoutError) && ended.message.includes('has been closed'), `${name} must fail when the page closes, got ${ended && ended.message}`);
    }
    check(Date.now() - closeStarted < 5_000, 'a close of the page must end its waits at once');
    const afterClose = await failureOf(leaving.waitForURL('**/never'));
    check(afterClose && afterClose.message.includes('has been closed'), `waitForURL() on a closed page must fail at once, got ${afterClose && afterClose.message}`);
  } finally {
    await page.close();
    if (site.server.closeAllConnections) site.server.closeAllConnections();
    site.server.close();
  }
}

function cookieNames(cookies) {
  return cookies.map((cookie) => cookie.name).sort().join(',');
}

// Two contexts of one browser: cookies, offline mode, a proxy for one context, and a second
// connection to the same browser with connectOverCDP.
async function checkContexts(browser) {
  const site = await listen('site');
  const proxy = await listen('proxy saw');
  try {
    const first = await browser.newContext();
    const second = await browser.newContext();
    const expires = Math.floor(Date.now() / 1000) + 3600;
    await first.addCookies([
      { name: 'session', value: 'one', url: `${site.origin}/app/index.html` },
      { name: 'theme', value: 'dark', domain: '127.0.0.1', path: '/', expires, sameSite: 'Strict' },
      { name: 'elsewhere', value: 'x', domain: 'example.test', path: '/', secure: true, httpOnly: true }
    ]);
    const page = await first.newPage();
    await page.goto(`${site.origin}/app/page.html`);
    check(page.context() === first, 'page.context() must return the context of the page');
    const visible = await page.evaluate(() => document.cookie.split('; ').sort().join(','));
    check(visible === 'session=one,theme=dark', `the page of the first context sees "${visible}"`);
    check(cookieNames(await first.cookies()) === 'elsewhere,session,theme', 'cookies() must return all three cookies');
    check(
      cookieNames(await first.cookies(`${site.origin}/other/`)) === 'theme',
      'cookies(url) must return only the cookies that a request to the URL sends'
    );
    const theme = (await first.cookies(site.origin)).find((cookie) => cookie.name === 'theme');
    check(
      theme.expires === expires && theme.sameSite === 'Strict' && theme.path === '/' && !theme.httpOnly,
      `the theme cookie reads back as ${JSON.stringify(theme)}`
    );

    const session = (await first.cookies(`${site.origin}/app/page.html`)).find((cookie) => cookie.name === 'session');
    check(
      session.path === '/app/' && session.secure === false && session.domain === '127.0.0.1',
      `the cookie from a URL reads back as ${JSON.stringify(session)}`
    );

    const other = await second.newPage();
    await other.goto(`${site.origin}/app/page.html`);
    check((await other.evaluate(() => document.cookie)) === '', 'the second context must not see the cookies of the first');
    await other.evaluate(() => {
      document.cookie = 'mine=two; path=/';
    });
    check(cookieNames(await second.cookies()) === 'mine', 'a cookie that a page sets must be in cookies() of its context');
    check(cookieNames(await first.cookies()) === 'elsewhere,session,theme', 'the first context must not get the cookie of the second');

    await first.clearCookies({ name: /^s/ });
    check(cookieNames(await first.cookies()) === 'elsewhere,theme', 'clearCookies({ name }) must remove only the matching cookie');
    await first.clearCookies();
    check((await first.cookies()).length === 0, 'clearCookies() must remove all cookies');
    const rejected = await messageOfFailure(first.addCookies([{ name: 'bad', value: 'x' }]));
    check(rejected.includes('Cookie should have a url or a domain/path pair'), `addCookies without a target says "${rejected}"`);
    await first.addCookies([
      { name: 'host', value: '1', domain: 'example.test', path: '/app' },
      { name: 'wide', value: '2', domain: '.example.test', path: '/' },
      { name: '', value: 'unnamed', domain: 'example.test', path: '/' }
    ]);
    check(
      cookieNames(await first.cookies('http://sub.example.test/app/page')) === 'wide',
      'a cookie with no leading dot in its domain must not match a subdomain'
    );
    check(
      cookieNames(await first.cookies('http://example.test/apple')) === ',wide',
      'a cookie path must match whole path segments'
    );
    await first.clearCookies({ name: 'no such cookie' });
    check((await first.cookies()).length === 3, 'clearCookies with no match must change nothing');
    await first.clearCookies({ name: '' });
    check(cookieNames(await first.cookies()) === 'host,wide', 'clearCookies({ name: "" }) must remove only the cookie with no name');
    await first.clearCookies({ domain: /example\.test$/ });
    check((await first.cookies()).length === 0, 'clearCookies({ domain }) must remove the matching cookies');

    await first.setOffline(true);
    check((await page.evaluate(() => navigator.onLine)) === false, 'an offline context must report navigator.onLine false');
    const late = await first.newPage();
    const offlineError = await messageOfFailure(late.goto(`${site.origin}/late.html`));
    check(offlineError.includes('ERR_INTERNET_DISCONNECTED'), `a new page of an offline context navigates with "${offlineError}"`);
    check((await other.evaluate(() => navigator.onLine)) === true, 'offline mode must not reach another context');
    await first.setOffline(false);
    await late.goto(`${site.origin}/late.html`);
    check((await late.title()) === 'site /late.html', 'the context must navigate again after setOffline(false)');

    const proxied = await browser.newContext({ proxy: { server: proxy.origin }, offline: true });
    const viaProxy = await proxied.newPage();
    const startsOffline = await messageOfFailure(viaProxy.goto('http://proxied.test/through'));
    check(startsOffline.includes('ERR_INTERNET_DISCONNECTED'), `a context with offline: true navigates with "${startsOffline}"`);
    await proxied.setOffline(false);
    await viaProxy.goto('http://proxied.test/through');
    check(
      (await viaProxy.title()) === 'proxy saw http://proxied.test/through',
      `the context proxy must get the request, the title is "${await viaProxy.title()}"`
    );
    const [closing, pageDuringClose] = [proxied.close(), messageOfFailure(proxied.newPage())];
    await closing;
    check((await pageDuringClose) !== '', 'newPage() during close() must fail');
    check(proxied.pages().length === 0, 'a closed context must have no pages');
    const withCredentials = await messageOfFailure(
      browser.newContext({ proxy: { server: proxy.origin, username: 'user', password: 'secret' } })
    );
    check(
      withCredentials.includes('not supported') && !withCredentials.includes('secret'),
      `a context proxy with credentials must fail with a clear message, it says "${withCredentials}"`
    );

    const own = await browser.newPage();
    check(browser.contexts().includes(own.context()), 'browser.newPage() must open the page in a context of its own');
    await own.goto(`${site.origin}/own.html`);
    check((await own.evaluate(() => document.cookie)) === '', 'a page of browser.newPage() must not share cookies');
    const ownContext = own.context();
    // The options go to the close of the context.
    await own.close({ timeout: 10_000, runBeforeUnload: true });
    check(!browser.contexts().includes(ownContext), 'page.close() must close the context that browser.newPage() made');

    // A second connection to the same browser. Its close() must leave the browser running.
    const attached = await chromium.connectOverCDP(browser.wsEndpoint());
    check(attached.isConnected() && attached.contexts().length === 1, 'connectOverCDP must give one default context');
    const shared = await attached.contexts()[0].newPage();
    await shared.goto(`${site.origin}/shared.html`);
    const again = await chromium.connectOverCDP({ endpointURL: browser.wsEndpoint(), timeout: 10_000, slowMo: 40 });
    // A browser with a startup window has one more page in its default context.
    const adopted = again.contexts()[0].pages();
    const titles = [];
    for (const adoptedPage of adopted) titles.push(await adoptedPage.title());
    const sharedIndex = titles.indexOf('site /shared.html');
    check(sharedIndex !== -1, `connectOverCDP must adopt the open page of the default context, it found ${JSON.stringify(titles)}`);
    const started = performance.now();
    await adopted[sharedIndex].goto(`${site.origin}/slow.html`);
    check(performance.now() - started >= 35, 'slowMo must wait after a navigation');
    await again.close();
    check(!again.isConnected() && again.contexts().length === 0, 'close() must end the second connection');
    await shared.close();
    await attached.close();
    check(browser.isConnected(), 'the browser must stay connected after another connection closes');
    check((await other.title()) === 'site /app/page.html', 'the browser must still work after another connection closes');

    await first.close();
    await second.close();
    check(first.pages().length === 0 && browser.contexts().length === 0, 'close() must remove the context and its pages');
    await page.close();
  } finally {
    site.server.close();
    proxy.server.close();
  }
}

// Routing: a page that has no route pays nothing, and the routes answer, change and block
// requests.
async function checkRouting(browser) {
  const hits = [];
  const server = createServer((request, response) => {
    let body = '';
    request.on('data', (chunk) => {
      body += chunk;
    });
    request.on('end', () => {
      hits.push(`${request.method} ${request.url}`);
      if (request.url === '/app.js') {
        response.setHeader('content-type', 'text/javascript');
        response.end("window.script = 'server';");
        return;
      }
      if (request.url === '/echo') {
        response.setHeader('content-type', 'application/json');
        response.end(JSON.stringify({ source: 'server', method: request.method, test: request.headers['x-test'] || null, body }));
        return;
      }
      response.setHeader('content-type', 'text/html');
      response.end('<title>routing</title><script src="/app.js"></script>');
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const context = await browser.newContext();
  const page = await context.newPage();
  const echo = (init) => page.evaluate(async (init) => {
    try {
      const response = await fetch('/echo', init);
      return await response.json();
    } catch (error) {
      return { failed: String(error) };
    }
  }, init);
  try {
    await page.goto(`${origin}/page`);
    check(page._routeSession === null, 'a page with no route must have no routing session');
    check((await echo()).source === 'server', 'a request with no route must reach the server');

    // fulfill
    const seen = [];
    await page.route('**/echo', async (route, request) => {
      seen.push([request.url(), request.method(), request.resourceType(), request.headers()['x-test'], request.postData()]);
      await route.fulfill({ status: 202, headers: { 'x-mocked': '1' }, json: { source: 'mock' } });
    });
    hits.length = 0;
    const mocked = await echo({ method: 'POST', body: '{"a":1}', headers: { 'x-test': 'orig', 'content-type': 'application/json' } });
    check(mocked.source === 'mock' && hits.length === 0, `fulfill must answer without the server, got ${JSON.stringify(mocked)} ${hits}`);
    check(
      JSON.stringify(seen[0]) === JSON.stringify([`${origin}/echo`, 'POST', 'xhr', 'orig', '{"a":1}']),
      `the request fields were ${JSON.stringify(seen[0])}`
    );

    // The last route runs first. continue() with overrides and a fallback chain.
    await page.route('**/echo', async (route) => {
      await route.fallback({ headers: { 'x-test': 'from-fallback' } });
    });
    await page.route('**/echo', (route) => route.continue({ method: 'PUT', postData: 'changed' }));
    hits.length = 0;
    const changed = await echo({ method: 'POST', body: 'original' });
    check(
      changed.source === 'server' && changed.method === 'PUT' && changed.body === 'changed' && hits.length === 1,
      `continue must send the overrides, got ${JSON.stringify(changed)}`
    );
    await page.unrouteAll();

    // fallback goes down the chain to the handler of the first route, with its override.
    await page.route('**/echo', (route) => route.continue());
    await page.route('**/echo', (route) => route.fallback({ headers: { 'x-test': 'fallback' } }));
    check((await echo()).test === 'fallback', 'a fallback override must reach the next handler');
    await page.unrouteAll();

    // abort
    await page.route('**/echo', (route) => route.abort('connectionrefused'));
    const aborted = await echo();
    check(typeof aborted.failed === 'string', `abort must fail the request, got ${JSON.stringify(aborted)}`);
    await page.unrouteAll();

    // times: the route answers one request, and the next one reaches the server.
    await page.route('**/echo', (route) => route.fulfill({ json: { source: 'once' } }), { times: 1 });
    const once = await echo();
    const after = await echo();
    check(once.source === 'once' && after.source === 'server', `times: 1 gave ${once.source} then ${after.source}`);
    check(page._routeSession === null, 'a route that ran out of uses must end the routing of the page');

    // A route that matches nothing here: the engine continues each request itself.
    await page.route('**/never-matches', () => {
      throw new Error('this handler must not run');
    });
    await page.goto(`${origin}/page`);
    check((await page.evaluate(() => window.script)) === 'server', 'a request that no route matches must reach the server');

    // A glob for scripts.
    await page.route('**/*.js', (route) => route.fulfill({ body: "window.script = 'mock';", contentType: 'text/javascript' }));
    await page.goto(`${origin}/page`);
    check((await page.evaluate(() => window.script)) === 'mock', 'a route for **/*.js must replace the script');
    await page.unrouteAll();

    // A route of the context reaches a page that opens later, and unroute stops it.
    const handler = (route) => route.fulfill({ json: { source: 'context' } });
    await context.route('**/echo', handler);
    const later = await context.newPage();
    await later.goto(`${origin}/page`);
    const fromLater = await later.evaluate(async () => (await (await fetch('/echo')).json()).source);
    check(fromLater === 'context', `a context route must reach a page that opens later, got ${fromLater}`);
    await context.unroute('**/echo', handler);
    check(later._routeSession === null, 'the last unroute must end the routing of the page');
    const fromServer = await later.evaluate(async () => (await (await fetch('/echo')).json()).source);
    check(fromServer === 'server', `the page must reach the server after unroute, got ${fromServer}`);
    // The use of a route with `times: 1` ends the routing, and an async handler still answers.
    await later.route('**/echo', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 150));
      await route.fulfill({ json: { source: 'async' } });
    }, { times: 1 });
    const fromAsync = await later.evaluate(async () => (await (await fetch('/echo')).json()).source);
    check(fromAsync === 'async', `an async handler of a times:1 route must answer, got ${fromAsync}`);
    for (let turn = 0; turn < 50 && later._routeSession !== null; turn += 1) {
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    check(later._routeSession === null, 'the routing must end after the handler of the last route settled');
    const afterTimes = await later.evaluate(async () => (await (await fetch('/echo')).json()).source);
    check(afterTimes === 'server', `a route with times:1 must not answer twice, got ${afterTimes}`);
    // A RegExp route has no glob, so the engine passes it every request.
    await later.route(/\/echo$/, (route) => route.fulfill({ json: { source: 'regexp' } }));
    const fromRegexp = await later.evaluate(async () => (await (await fetch('/echo')).json()).source);
    check(fromRegexp === 'regexp', `a RegExp route must answer, got ${fromRegexp}`);
    await later.unrouteAll();
  } finally {
    await context.close();
    server.close();
  }
}

// A browser from `launch({ userDataDir })`: the profile of that folder is the default context.
async function checkProfile() {
  const site = await listen('profile');
  const userDataDir = await mkdtemp(join(tmpdir(), 'rustwright-node-profile-'));
  const browser = await chromium.launch({ headless: true, userDataDir });
  try {
    const context = browser.contexts()[0];
    check(context !== undefined && browser.contexts().length === 1, 'launch({ userDataDir }) must expose the default context');
    await context.addCookies([{ name: 'profile', value: 'kept', url: site.origin }]);
    const page = await browser.newPage();
    check(page.context() === context, 'browser.newPage() must open the page in the default context');
    await page.goto(`${site.origin}/profile.html`);
    const visible = await page.evaluate(() => document.cookie);
    check(visible === 'profile=kept', `the page of the profile sees "${visible}"`);
    await page.close();
    check(browser.isConnected() && browser.contexts()[0] === context, 'page.close() must close only the page');
    const rejected = await messageOfFailure(browser.newPage({ offline: true }));
    check(rejected.includes('userDataDir'), `newPage({ offline }) for a profile browser says "${rejected}"`);
    const isolated = await browser.newContext();
    check((await isolated.cookies()).length === 0, 'a new context must not have the cookies of the profile');
    await isolated.close();
  } finally {
    await browser.close();
    site.server.close();
    await rm(userDataDir, { recursive: true, force: true });
  }
}

const browser = await chromium.launch({ headless: true });
try {
  // Exercise a browser context and page-level default timeouts alongside
  // the core page methods.
  const context = await browser.newContext();
  context.setDefaultTimeout(30_000);
  const page = await context.newPage();
  page.setDefaultNavigationTimeout(30_000);
  await page.goto(`data:text/html,${encodeURIComponent(html)}`);
  const title = await page.title();
  const before = await page.textContent('#message');
  await page.fill('#name', 'Rustwright for Node');
  await page.click('#go');
  const after = await page.textContent('#message');
  const value = await page.evaluate(() => document.querySelector('#name').value);
  const screenshot = await page.screenshot({ path: screenshotPath });
  const contextPages = context.pages().length;
  await context.close();
  await checkContexts(browser);
  await checkNavigation(browser);
  await checkRouting(browser);
  await checkProfile();
  console.log(JSON.stringify({
    title,
    before,
    after,
    value,
    contextPages,
    contexts: 'ok',
    navigation: 'ok',
    routing: 'ok',
    screenshotBytes: screenshot.length,
    screenshotPath
  }, null, 2));
} finally {
  await browser.close();
}
