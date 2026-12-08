// Compares the URL glob matcher of this package (`page.waitForURL()` with a string) with the
// matcher of a Playwright installation, for each glob and each URL of the tables below.
// It starts no browser and needs no build of the addon.
//
// Usage: node scripts/url-glob-parity.cjs <directory of an installed playwright-core package>
//
// The exit code is 0 when the two matchers agree in each comparison, 1 when they differ, and 2
// when the arguments or the Playwright installation cannot be used. The glob rules of this
// package follow Playwright 1.62.1. Another version can have other rules; the first line of the
// output names the version that was compared.
const { readFileSync } = require('node:fs');
const path = require('node:path');

function fail(message) {
  console.error(message);
  process.exit(2);
}

const playwrightDirectory = process.argv[2];
if (!playwrightDirectory) {
  fail('Usage: node scripts/url-glob-parity.cjs <directory of an installed playwright-core package>');
}
const playwrightRoot = path.resolve(playwrightDirectory);
let playwrightVersion;
let reference;
try {
  playwrightVersion = JSON.parse(readFileSync(path.join(playwrightRoot, 'package.json'), 'utf8')).version;
  const bundle = require(path.join(playwrightRoot, 'lib', 'coreBundle.js'));
  reference = bundle.iso && bundle.iso.urlMatches;
} catch (error) {
  fail(`Cannot load playwright-core from ${playwrightRoot}: ${error.message}`);
}
if (typeof reference !== 'function') {
  fail(`playwright-core ${playwrightVersion} has no iso.urlMatches in lib/coreBundle.js. This script knows the layout of 1.62.1.`);
}

// The matcher is plain JavaScript. A stand-in for the addon lets this script run without a build.
const nativePath = require.resolve('../native.cjs');
require.cache[nativePath] = { id: nativePath, filename: nativePath, loaded: true, exports: {} };
const { _urlMatcher: urlMatcher } = require('../index.cjs');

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
let compared = 0;
const differences = new Map();
for (const glob of globs) {
  let matcher;
  let globError = false;
  try {
    matcher = urlMatcher(glob);
  } catch {
    globError = true;
  }
  for (const url of urls) {
    let expected;
    let actual;
    try {
      expected = Boolean(reference(undefined, url, glob));
    } catch {
      expected = 'throws';
    }
    try {
      actual = globError ? 'throws' : Boolean(matcher(url));
    } catch {
      actual = 'throws';
    }
    compared += 1;
    if (expected !== actual) {
      if (!differences.has(glob)) differences.set(glob, []);
      differences.get(glob).push(`${url} playwright=${expected} rustwright=${actual}`);
    }
  }
}
let different = 0;
for (const rows of differences.values()) different += rows.length;
console.log(`playwright-core ${playwrightVersion}: ${globs.length} globs, ${urls.length} URLs, ${compared} comparisons, ${different} differences`);
for (const [glob, rows] of differences) {
  console.log(`glob ${JSON.stringify(glob)}: ${rows.length} differences`);
  for (const row of rows) console.log(`  ${row}`);
}
process.exit(different === 0 ? 0 : 1);
