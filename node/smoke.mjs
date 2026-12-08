import { mkdtemp, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { chromium } from './index.mjs';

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
async function listen(prefix) {
  const server = createServer((request, response) => {
    response.setHeader('content-type', 'text/html');
    response.end(`<title>${prefix} ${request.url}</title>`);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { server, origin: `http://127.0.0.1:${server.address().port}` };
}

function messageOfFailure(promise) {
  return promise.then(
    () => '',
    (error) => error.message
  );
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
  await checkProfile();
  console.log(JSON.stringify({
    title,
    before,
    after,
    value,
    contextPages,
    contexts: 'ok',
    screenshotBytes: screenshot.length,
    screenshotPath
  }, null, 2));
} finally {
  await browser.close();
}
