import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import test from 'node:test';

const require = createRequire(import.meta.url);

// The engine matches the glob of a route, and `waitForURL()` matches a glob with a regular
// expression. This test checks that the two agree, with the glob and URL tables of
// `scripts/url-glob-parity.cjs`. It needs the built addon.
let rustwright;
try {
  rustwright = require('../index.cjs');
} catch {
  rustwright = null;
}

const globs = [
  '', '*', '**', '**/*', '**/one', '**/one/', '*/one', '**/*.html', '**/*.{html,htm}', '**/a/**/b',
  'http://example.com', 'http://example.com/', 'http://example.com/*', 'http://example.com/**',
  'HTTP://EXAMPLE.COM/Path', 'http://Example.com/Path', 'https://example.com:443/a', 'http://example.com:80/a',
  'http://example.com:8080/a', 'http*://example.com/a', 'http{s,}://example.com/a', '*://example.com/a',
  'http://*.example.com/a', 'http://**.example.com/a', 'http://example.com/a?b=1', 'http://example.com/a\\?b=1',
  'http://example.com/a?*', 'http://example.com/a*', 'http://example.com/a#frag', 'http://example.com/a#*',
  '**/a?b=1', '**/a\\?b=1', '**?b=1', '**/*?*', '**/a b', '**/a%20b', '**/é', '**/%C3%A9',
  'http://user:pass@example.com/a', 'http://[::1]/a', 'http://[::1]:8080/**', 'http://127.0.0.1:*/a',
  'http://example.com/a/../b', 'http://example.com/./a', 'http://example.com//a', '/a', './a', 'a', 'a/b',
  '**/a.b', '**/a+b', '**/a(b)', '**/a[b]', '**/a$b', '**/a^b', '**/a|b', '**/{a,b}/c', '**/{a,b/c}', '**/a,b',
  '**/\\{a\\}', '**/a\\*b', 'about:blank', 'data:*', 'data:text/html,*', 'file:///tmp/*', 'file:///**/a.html',
  'http://example.com/**/', 'http://example.com/*/b', 'http://example.com/a/**/', '**/', 'http://example.com/a/*/',
  'https://example.com/path/**/*.js', 'http://example.com/{a,b}?x={1,2}', 'http://example.com?x=1', 'http://example.com#h',
  '**/{a,{b}}', '**/a}', '**/{a', 'http://example.com/{a,{b}}', 'http://example.com/a}', 'http://example.com/{a', 'http://example.com/a b', 'http://example.com/é',
  'http://EXAMPLE.COM:80/A', 'http://example.com/a/../a', 'http://example.com:080/a', 'http://exa mple.com/a', 'http://example.com/a?b=1&c={2,3}',
  'http://EXAMPLE.com/{A,b}', 'http://exa*.com/a', '**example.com/a', '*example.com/a', 'ws://example.com/a', 'chrome://version',
];

const urls = [
  'http://example.com/', 'http://example.com', 'http://example.com/one', 'http://example.com/one/', 'http://example.com/a',
  'http://example.com/a/', 'http://example.com/a/b', 'http://example.com/a/x/b', 'http://example.com/a/x/y/b', 'http://example.com/b',
  'https://example.com/a', 'http://example.com:8080/a', 'http://sub.example.com/a', 'http://a.b.example.com/a',
  'http://example.com/a?b=1', 'http://example.com/a?b=2', 'http://example.com/a#frag', 'http://example.com/a?b=1#frag',
  'http://example.com/index.html', 'http://example.com/dir/index.htm', 'http://example.com/Path', 'http://example.com/path',
  'http://example.com/a%20b', 'http://example.com/%C3%A9', 'http://user:pass@example.com/a', 'http://[::1]/a',
  'http://[::1]:8080/a/b', 'http://127.0.0.1:3000/a', 'http://example.com//a', 'http://example.com/a.b', 'http://example.com/axb',
  'http://example.com/a+b', 'http://example.com/a(b)', 'http://example.com/a[b]', 'http://example.com/a$b', 'http://example.com/a^b',
  'http://example.com/a|b', 'http://example.com/a/c', 'http://example.com/b/c', 'http://example.com/a,b', 'http://example.com/{a}',
  'http://example.com/a*b', 'about:blank', 'data:text/html,hello', 'file:///tmp/a.html', 'file:///tmp/dir/a.html',
  'https://example.com/path/x/y/app.js', 'https://example.com/path/app.js', 'http://example.com/a?x=1', 'http://example.com/b?x=2',
  'http://example.com/a?b=1&c=2', 'http://example.com/a?b=1&c=3',
  'http://example.com/?x=1', 'http://example.com/#h', 'http://example.com/A', 'ws://example.com/a', 'chrome://version/', 'http://example.com/a/b/',
];

test('the glob matcher of the engine agrees with the one of waitForURL()', { skip: rustwright === null }, () => {
  const { _native: native, _urlMatcher: urlMatcher, _routeGlob: routeGlob } = rustwright;
  let compared = 0;
  const differences = [];
  // An empty glob matches every URL in both, and a route turns it into `**`.
  for (const glob of globs.filter((glob) => glob !== '')) {
    let expectedMatcher = null;
    let expectedFails = false;
    try {
      expectedMatcher = urlMatcher(glob);
    } catch {
      expectedFails = true;
    }
    for (const url of urls) {
      let actual;
      try {
        actual = native.urlGlobMatches(routeGlob(glob), url);
      } catch {
        actual = 'throws';
      }
      const expected = expectedFails ? 'throws' : expectedMatcher(url);
      compared += 1;
      if (expected !== actual) differences.push(`${JSON.stringify(glob)} ${url}: waitForURL=${expected} engine=${actual}`);
    }
  }
  assert.ok(compared > 1000, `compared ${compared} pairs`);
  assert.deepEqual(differences, []);
});
