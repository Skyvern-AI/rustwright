# Changelog

All notable user-facing changes to Rustwright are documented in this file.

## [Unreleased]

### Added

- In Python, use `locator.drop()` to drop files, text, or both at a specific
  position on an element.
- In Python and Node.js, all pages, popups and frames in a browser context
  now share one clock. New documents inherit the time and pause state.
  Use `page.clock` or `context.clock` to control time, including `Temporal.Now`.
- In Python, use `page.frame_locator().get_by_text("Save")` to find text in
  the main frame or any nested frame. Use `frame.frame_locator()` to start
  from a specific frame. If more than one frame matches, the locator raises
  an error.
- Launch Chromium with `--enable-features=WebMCP` to list and call the tools
  that Chrome reports for a page or frame. Use `page.webmcp` for the main frame
  and `frame.webmcp` for a child frame. Call `tools()` to list tools and
  `call_tool()` in Python or `callTool()` in Node.js to run one.
- HAR recordings now include redirects, failed requests and traffic from pages
  that have closed. Use `context.tracing.start_har()` and `stop_har()` to record
  part of a session. HAR replay now matches POST bodies and request headers
  and preserves repeated cookies.
- API requests now support SOCKS5 proxies and Brotli responses. Use
  `APIResponse.timing`, `server_addr()` and `security_details()` to inspect
  request timing, the server address and the TLS certificate.
- `chromium.connect_over_cdp()` can attach to a running browser by channel
  name, including `chrome`, `msedge`, `chromium` and the Beta, Dev and Canary
  channels of Chrome and Edge. You can also specify a user data directory with
  `remote-debugging://chromium?userDataDir=...`.
- AI accessibility snapshots now show focused elements, clickable targets and
  child frames. Use `page.get_by_ref()` to locate an element from its snapshot reference.
- Failed Python assertions now show the actual value, a call log and an ARIA
  snapshot when available. Use `expect.soft()` to collect failures until the
  end of a pytest test. `to_be_ok()` now requires an `APIResponse` and shows
  request headers and up to 1,000 characters of response text on failure.
- Python page and locator assertions now match ARIA snapshot templates with
  regular expressions, state filters and exact or partial child lists.
  A failed match shows the expected template and the received snapshot.
- Python pages and locators now return structured accessibility snapshots with
  `aria_snapshot_json()`. Pass `boxes=True` to either snapshot method to include
  each element's position and size.
- Python API request contexts now support `cookies()`, `add_cookies()`, and
  `clear_cookies()`. Standalone contexts preserve imported origin data when
  you export storage state. Use `indexed_db=True` or `opfs=True` to include
  those records.
- Use `FormData` to send repeated fields in Python forms and multipart
  requests. Multipart requests also accept files as `pathlib.Path` values.
- The remote-browser guide (`docs/REMOTE_BROWSERS.md`) now has an example for a
  hosted browser endpoint: a complete `wss://` URL with a path and a query goes
  to `connect_over_cdp()` unchanged, and the token stays in an environment
  variable. Thanks to @laotoutou
- Python pages now expose `local_storage` and `session_storage`. Browser contexts
  support `new_page(background=True)`. Use
  `content(include_shadow=True)` on pages and frames to include open shadow
  roots. Both calls now return the doctype and the root element's HTML,
  excluding comments outside the root. Screenshots support WebP on pages,
  locators, and element handles.
  WebSocket routes expose `protocols`, and web errors expose `location`.
  Node also supports `browser.version()`, background pages, `page.content()`,
  and WebP screenshots.

### Changed

- In Python, returning from a route handler now leaves the request paused.
  Previously, the request continued automatically. You can save the route and
  call `continue_()`, `fulfill()`, `abort()` or `fallback()` later.
- Typing or pressing a character such as `A` or `!` no longer sends an extra
  Shift key press.
- `clock.run_for()` accepts seconds such as `"08"` and runs all due timers
  before reporting the first callback error. Advancing timers preserves fixed
  dates, and zero-delay intervals repeat once per millisecond.
- Navigation and load wait errors now show a call log.
- CDP connections use the proxy settings from the environment when Playwright
  starts. Connection errors now show the HTTP status, network failure or
  browser close reason when available. Discovery requests use `/json/version/`.
- API requests and CDP connections now send the same default User-Agent.
  You can override it with a `User-Agent` header.
- Clicks, double-clicks, hovers, taps and checkbox actions use the visible
  part of the target and account for borders and frame offsets. They check
  which element receives input, and checkbox actions verify the change even
  if a label's control was replaced. Pass `scroll="none"` to keep the current
  scroll position. Timeout errors include a call log that names the blocking
  element or the state the action waited for. Locator handlers can dismiss
  overlays that appear while an action waits.
- Cross-site frames now receive the page's user agent, extra headers, offline
  mode and media settings.
- Cancelling an async ARIA snapshot now stops its wait. Snapshots shorten
  data URLs and report an error if the output exceeds 64 MiB.
- Agent snapshots mask repeated password values and reserve references for
  parent elements before their children.
- ARIA snapshots now keep nested controls and visible text that differs from
  the accessible name. They join inline text, quote YAML values such as
  numbers, and support framesets and standalone SVG documents.
- `expect(page).to_have_url()` now compares strings literally after resolving the
  base URL. Use a compiled regular expression for patterns. Page and locator
  assertions retry across navigation and can pass on the first check even
  with a one-millisecond timeout.
- Async page and locator assertions now let other calls run even with a single
  executor worker. Negated assertions reject invalid regular expressions,
  unavailable inner text and errors while reading JavaScript properties.
- Python response events now arrive as soon as Chrome reports the response.
  Header methods wait for full headers, including cookies, while `headers`
  stays available immediately.
- Python request timing now includes the end of the transfer, and
  `request.sizes()` reports transferred bytes even after you read a compressed body.
- Role selectors and ARIA snapshots now agree on mixed-case roles, labels,
  table headers, and control states. Python's `get_by_role()` also accepts
  `description=` to filter by accessible description. When password masking is
  on, agent snapshots also hide passwords in names and stored references.
- Python: `page.console_messages()` returns up to the last 200 messages and
  `page.page_errors()` returns up to the last 200 errors. Without a listener,
  Chrome keeps at most 1,000 messages and errors combined per document.
  `console.clear()` clears Chrome's copy. Register a listener before navigation
  to receive every message.
- The default `filter="since-navigation"` shows messages and errors from the
  current main document. It resets when the page loads a new document, even
  when a script starts the navigation. A navigation that leaves the current
  document in place keeps its history.
- `context.cookies()` and `context.storage_state()` no longer include `size`,
  `session`, `priority`, `sourceScheme`, or `sourcePort`. Missing `sameSite`
  values default to `"Lax"`.
- When you add a cookie with `url`, its default path is the directory without
  the final slash. For example, `/app/index.html` gives `/app`. The root
  directory stays `/`.
- In both Python APIs, `video.path()` now returns an absolute `pathlib.Path`.
  It previously returned a `str`.
- Python: As in Playwright, a route handler now runs only for the first
  request in a redirect chain. Header overrides from `route.continue_()`
  apply to later requests in the chain, even when the handler used its last turn.
  If your handler used to match the redirect target, update it to match
  the first URL in the chain.
- `connect_over_cdp()` saves one browser round trip when it connects to the
  first open page. This reduces startup time on slow connections.
- New pages and popups use the context's user agent and headers on their first
  request and apply its settings and init scripts before the first page script.
  You can now handle a dialog that opens immediately in a popup.
- Python: `to_be_attached()` and single-element text assertions now fail
  immediately if the locator matches several elements, even when negated.
  Narrow the locator or use `.first` if you want the first match. Checks such
  as `not_to_have_text("Loading")` and `to_have_text("")` now wait for an
  element. Use `to_have_count(0)` to check that there are no matches.

### Fixed

- API requests now accept X.509 version 1 client certificates. Browser contexts
  report invalid client certificates and incorrect passphrases when you create them.
- Typing into a newly focused input starts at the beginning, and a target
  that cannot take focus leaves the previous element focused.
- Mouse drags preserve custom data, follow the requested steps, and cancel
  when you press Escape.
- Local file uploads support folders and large files and preserve modification
  times. Uploading files from memory now sends an input event across shadow roots.
- Screenshots hide blinking carets by default and wait for web fonts to load.
  Screenshot styles and animation settings also apply inside frames and open
  shadow roots. Infinite animations resume after capture.
- Concurrent screenshots of the same page keep their masks separate. A frame
  that starts navigating during capture no longer causes a protocol error.
- With `screenshots=True`, `browser.stop_tracing()` now returns a trace with
  screenshots even when you omit the output path.
- Locator handlers now run during assertions, selector waits and element
  screenshots. Actions and waits let pending navigation finish before running
  handlers and check for navigation again afterward. Timeout logs show which
  handler blocked the call. Closing the page reports the supplied reason.
  Cancelling an action lets a running handler finish.
- `ElementHandle.wait_for_element_state("visible")` now reports when the
  original element leaves the DOM, even if another element takes its place.
- Selector waits on a frame now report when the frame is removed, including
  while a locator handler is running.
- Context listeners now receive the first request and response of a popup.
  Page event waits report the reason supplied when closing the page, its
  context or its browser. A crash reports `Page crashed`.
- Python calls such as `page.goto()` now wait for earlier network events.
  Context listeners run before page listeners and receive the same request
  or response. Registering a listener twice calls it twice. The next call on
  the connection reports any listener error.
- Timeouts from `expect_request()` and `expect_response()` now show the URL
  or pattern in the call log.
- Frame locators no longer time out when a frame returns to the page's site
  after visiting another site.
- Engines registered with `selectors.register()` can now read page variables
  during assertions, accessibility snapshots and actions by default.
  With `content_script=True`, queries normally run in isolation. List callbacks
  and JavaScript property comparisons still run in the page's own world.
- In Python, `dialog.dismiss()` no longer raises an error if the tab has
  already closed.
- Python HAR export no longer retries until timeout when Chrome cannot
  return the body of a cached response.
- In Python, response listeners can read the body supplied to `route.fulfill()`
  even if the response arrives before the call returns.
- Python pages now handle HTTP and proxy authentication challenges that
  arrive as request interception starts.
- In async Python, a failed `page.evaluate()` no longer keeps the caller's
  local variables alive until the next garbage collection.
- A frame keeps its identity when the page inserts or reorders iframes. Reads,
  actions and screenshot masks stay with the original frame. After removal,
  calls on that frame or its elements report that the frame was detached.
- Async Python requests in the same context can now run in parallel.
  The timeout includes the wait for a worker, DNS lookup, connection and
  response. Closing a context or losing the browser connection stops pending
  requests and releases response bodies. The first disposal reason is kept.
  Closing a page created with `browser.new_page()` also stops its pending
  API requests, even with a single executor worker.
- Python API requests make one attempt by default. With a positive
  `max_retries`, any method, including POST, can retry if the connection
  drops before all response headers arrive or while reading a compressed
  body. Incomplete uncompressed bodies, malformed chunks and damaged
  compressed data fail without a retry.
- Python API requests keep credentials after a Basic challenge and use
  URL credentials when no authorization header is set.
- Python API requests use only the configured proxy and check bypass domains
  at each hop. They use CONNECT, return proxy responses such as 407 and
  connect to HTTPS proxies over TLS. An HTTPS request through an HTTPS
  proxy raises an error before connecting.
- Python API requests preserve leading double slashes in paths and accept
  cookie expiry dates without seconds or with a numeric time zone.
- Python's `select_option()` now waits for a disabled option or its group to
  become enabled. If the wait times out, the error explains why.
  Python also accepts `timedelta` for timeouts and delays, and Chromium proxies
  local requests unless the bypass list excludes them.
- In Python, a routed request exposes its headers immediately and reports the
  browser's final headers once they arrive. Repeated `Cookie` fields now use
  a semicolon and a space between cookie pairs.
- Python API requests decode gzip and deflate responses, including gzip
  responses with multiple members. Errors from `fail_on_status_code=True`
  include up to 1,000 characters of response text.
- Python API requests use lowercase host names, escape paths, append query parameters
  and encode query and form values like Playwright (omitting `None` and writing
  `True`, `False` and `1.0` as `true`, `false` and `1`).
  They keep empty bodies, send compact UTF-8 JSON and raise `Error` before
  sending for invalid header names or values, conflicting arguments or
  unsupported data such as `bytearray`.
  Passing `headers` to `route.fetch()` replaces all original request headers,
  even with an empty dictionary.
- In Python, `headers_array()` preserves the order, spelling and repeated
  values the browser reports for requests and responses. `response.http_version()`
  returns `HTTP/1.1` for a missing version or `http/1.1`, `HTTP/2.0` for `h2`,
  and the browser's value for other protocols, including `h3`.
- In Python, closing a persistent context no longer clears the cookies, storage
  or permissions saved in your user data folder. Closing the default context
  of a browser connected over CDP disconnects Rustwright and leaves the
  browser's tabs and data intact. A pending `context.expect_event("dialog")`
  reports the reason you pass to `close()`.
- Python locators now preserve `nth=` and captures when you chain selectors.
  Filters inside nested frames now use the selected frame, including its index.
- ARIA snapshots now work in frames that loaded before the first snapshot
  and leave no global variable on the page.
- In Python, timeout errors from `is_enabled()` and `is_disabled()` now show
  the method you called and the timeout you set, even when the first check
  times out.
- Frame navigation, reload and history traversal return `None` for a
  `data:` URL in Python. Timeout messages identify the method that timed out.
- `networkidle` waits for pending child frame requests until they finish or
  the frame is removed.
- In async Python, `wait_for_event("framenavigated")` and `expect_event()`
  await asynchronous predicates and propagate errors raised by the predicate.
- In async Python, you can check `info.is_done()` and await `info.value`
  inside an `expect_navigation()` block.
- URL waits follow the document that matched, even if the page navigates
  again. Changing the URL fragment with `goto()` waits for the requested
  load state.
- Async Python waits for a URL, a navigation or a load state leave worker
  threads free. Cancelling a wait releases its resources.
- The `set_content()` timeout covers both writing the document and waiting
  for it to load, including in a child frame.
- Frame navigation waits follow frames across processes and end when the
  frame is removed. Failed navigations report the browser error.
- Reload and history traversal return the final response after redirects.
  In Python, `response.all_headers()` can read headers that arrive after
  the navigation completes.
- Restoring a page from the browser cache completes the load wait.
- Python: The local address behind `expose_function()`, `expose_binding()` and
  `route_web_socket()` now contains a random secret for each page.
- Python API requests and `route.fetch()` follow redirects with Playwright's
  rules. An `Authorization` header and a client certificate are used only for
  their own origin, each address gets its own cookies, proxy and TLS settings,
  and `307` and `308` keep the method and the body. The default limit is 20
  redirects, and one timeout covers the whole request. If you omit `timeout`,
  API requests use the context's time limit or 30 seconds by default.
- Pages of a persistent context with a proxy use the proxy of the browser
  directly. `page.url` and the response are correct after a redirect.
- Python URL patterns now support alternatives such as `**/*.{png,jpg}` and
  addresses without a trailing slash such as `https://example.com`.
  An unmatched `{` or `}` raises an error, and `\{` matches a literal `{`.
  `?` and `[...]` are literal, and an empty pattern matches every address.
  Since `*` no longer crosses `/`, use `https://example.com/**` instead of
  `https://example.com/*` for nested paths. `page.frame(url=...)`, WebSocket
  routes and `record_har_url_filter` now use the context's `base_url`.
- Python: `frame.goto()` no longer times out when the address redirects or
  contains `#` or `[...]`.
- Page and frame URLs now keep the fragment (such as `#/login`) after
  navigation and reload. URL waits and assertions can match the full address.
  After `goto()` changes the fragment, the next navigation wait no longer
  ends on that change.
- In Python, `expect_navigation()` now ignores navigations in other frames.
  It also finishes when a document such as `about:blank` has no response.
- If the browser reports no response for an empty error page, Python's
  `goto()` now raises the navigation error. It used to report `401 Unauthorized`.
- In Python, waits for the load state no longer time out on an offscreen
  lazy-loaded image or a stylesheet link without an address. `set_content()`
  now waits for slow frames to load.
- Page scripts can no longer detect Rustwright's console and error history
  through a replaced `console.log` or extra property names on `window`.
- `browser.version` now returns just the version number, such as
  `160.0.8195.19`, without the browser name.
- `context.cookies(url)` now excludes host-only cookies from subdomains.
  It includes secure cookies for HTTP requests to localhost and loopback addresses.
- Partitioned cookies now keep their partition when you save and restore
  them. Each cookie includes the top-level site as a string in `partitionKey`
  and a boolean in `_crHasCrossSiteAncestor`. Older storage state files still load.
- With a filter, `context.clear_cookies()` now removes only matching cookies
  and leaves the others unchanged.
- Rustwright now creates missing parent folders when you save a screenshot,
  PDF, download, or storage state file.
- Both Python APIs now support `playwright["chromium"]`, `playwright["firefox"]`,
  and `playwright["webkit"]`. Other names raise `ValueError`.
- Popups now open without an error when the browser context has a `locale`
  or `timezone_id`.
- An unknown time zone now raises `Invalid timezone ID: <id>`.
- Python: Routes now see requests for resources that the browser has already
  cached. As in Playwright, the browser cache is off while a page has a route.
- Python: `route.continue_()` and `route.fallback()` now ignore attempts to
  override protected headers such as `Host`, as Playwright does. These
  overrides no longer block the request.
- Python: `route.fulfill()` now adds the CORS headers that let a page read a
  response from another origin, unless the response already specifies
  `Access-Control-Allow-Origin`.
- Python: Cross-origin routes now work when the browser sends a preflight
  request. While a page has a route, Rustwright answers the preflight
  itself, as Playwright does. The handler gets the request that follows.
- Typing text now presses the Enter key for each `\n` or `\r`, as Playwright
  does. The page's Enter key handlers run at each newline. Before, Rustwright
  inserted the newline as text and the page saw no key events.
  A chat box that sends a message on Enter now sends one at each newline.
  To insert a line break without pressing Enter, use `fill()` or
  `keyboard.insert_text()`.
- `Locator.type()`, `Page.type()`, `Frame.type()` and `ElementHandle.type()`
  now apply the keys and modifiers you hold with `keyboard.down()`, as
  `press_sequentially()` does.
- Page scripts can no longer see or call the internal function
  `window.__rustwright_dispatch__`. It was visible in a document after `fill()`
  or `select_option()`, in the first document of a page (for example after
  `set_content()`), and in a page that Rustwright attached to. A page could
  detect Rustwright by this name.
- Starting with Python 3.13.12 and 3.14.3, an awaited call in the async API
  could return before handlers ran for an event it had emitted. For example,
  a `pausedstatechanged` handler could read the state after the next
  `resume()` call. When a worker queues handlers on the caller's event loop,
  they now run in the same order as on earlier Python versions.
- Running `page.wait_for_selector()` and `page.evaluate()` together just after
  `page.goto()` no longer causes a false "Execution context was destroyed" error.
- `go_back()` and `go_forward()` now wait for the page to load by default.
  They also respect the load state you request.
- `networkidle` counts requests from attached dedicated workers and ignores
  open EventSource connections and requests from earlier documents. Each call
  to `set_content()` starts a new 500 ms quiet period.
- After `set_content()` returns at `commit` or `domcontentloaded`,
  `wait_for_load_state("load")` now waits for images to finish loading.
- `wait_for_load_state()` can return while a script is running if the
  document has already reached the requested state.
- In Python, `reload()` returns the response for the reloaded document, including
  its status. It returns `None` when the document made no request.
- In Rust and Node.js, `networkidle` now tracks pending requests in the
  page and its frames. A second wait on an idle document returns immediately.
- Python: Title and URL assertions now check for page closure, crashes and
  lost connections before each read. Negated assertions no longer pass when
  a read fails. Once the locator finds an element, `to_be_checked()` reports
  an error if you pass both `indeterminate=True` and a `checked` value.
- In Python, invalid role names produce a single `InvalidSelectorError` prefix.
  If no element matches, `to_have_js_property()` reports the missing element
  even when negated.
- `or_()` and CSS lists follow document order across open shadow roots. `and_()`
  follows its right operand. Custom selectors return each element once.
- Visibility checks handle closed details, list boxes, `content-visibility` and
  `display: contents`. `include_hidden=True` affects role matching only.
- Text matches include body text, reset values and original textarea text.
  They skip scripts and preserve spacing between children. Python accepts
  quoted text selectors. Spaces after `text=` and whitespace-only filters matter.
- Regular expressions restart for each value. Invalid patterns raise errors
  when used. `ignore_case=False` overrides a case-insensitive pattern.
- Roles use current labels, option text and shadow content. Labels prefer `aria-labelledby`.
  A `<button>` gets its name from its label or contents, never its submission value.
- Selectors support nested `:has()` and escaped CSS function names.
- `inner_text()` preserves empty text and requires HTML. Assertions with
  `use_inner_text=True` read rendered text even for inputs.
- Layout selectors use gaps between boxes. XPath starting with `/` is relative to the search element.
- `set_test_id_attribute()` accepts comma-separated names such as `data-pw,data-ti`.
- Browser replies up to 256 MiB, including large screenshots and PDFs, no
  longer close the WebSocket connection.
- Python's `page.bring_to_front()` now activates the tab even if the page overrides `window.focus()`.
- Blocking service workers no longer causes a page error in sandboxed frames that deny access to the service worker API.
- Python: On slow machines and remote browsers, Rustwright no longer misses
  popups, `context.on("page")` events, background pages or service workers
  when setup takes longer than a single poll.
- Python: Each browser CDP session can discover existing targets independently.
  CDP sessions on the same connection deliver events and replies in order.
  When a sync handler waits inside Rustwright, the next handler can run.
  The first handler continues as soon as its wait ends, even if the next
  handler is still running. The async API starts
  coroutine handlers without waiting for them to finish. Registering a handler
  twice calls it twice. Removing it removes the last registration. If a handler
  raises, the next CDP send or detach raises that error. You can listen for all
  protocol events with `on("event", handler)` and set a timeout on `send()`.
  Frame sessions now attach to the frame's own target.
  Dropping a browser with an idle CDP listener no longer hangs Python.
- Selector chains keep each step in scope, including lists and relative selectors.
  Use `*css=div >> "Save"` to keep matching divs, `>> visible=true` to filter results,
  `css:light=` to skip shadow roots and `>> internal:control=enter-frame >>` to enter frames.
- Python adds `locator.visible` and `locator.within(parent)`. Use `xpath=.//a` for relative XPath.
- Single-element actions reject ambiguous frame selectors. If the frame is missing,
  `evaluate_all()` passes an empty list to the callback. Both `all_text_contents()`
  and `all_inner_texts()` return an empty list.
- CSS filters apply to their own part of a selector. For example, `div :visible`
  finds visible descendants and `#h, button:visible` keeps `#h` even when hidden.
  Nested selectors keep their original scope. Layout filters inside `:light()`
  preserve distance order, and those inside `:has()` leave the outer order unchanged.
- Element screenshots include the whole element after scrolling. Page clips
  follow the viewport and report errors for empty or invalid areas.
- Filtered and combined locators keep their frame for actions and screenshot
  masks, including frames from another site.
- Locators from console handles and navigation events target the original
  frame, even when the page has several frames with matching elements.
- When a request or response predicate raises an exception,
  `context.expect_event()` reports it immediately.
- You can evaluate arguments from `page.console_messages()` without a console
  listener until the page loads a new document.
- Opening a CDP session while the browser disconnects a console history
  reader no longer causes later reads to miss messages.
- Screenshot masks now cover elements in open dialogs and stay inside their
  frames when you scroll.
- Python: `bounding_box()` measures from the main viewport and returns `None`
  for elements without a layout box. Element handles keep their frame when
  you locate them inside nested frames.
- Screenshot timeouts include preparation, waiting for other captures and retries.
  If the element has no layout box, the call log explains that it is not visible.
- Node and C: Screenshots accept `scale`. With `css`, one CSS pixel gives one pixel
  of the picture on a high-density screen.
- Python: Frame and locator evaluations run in the document that owns the
  element. They can use the page's JavaScript globals and pass element handles
  between accessible frames.
- Python: `evaluate()` preserves key order, dates, URLs, special numbers and
  circular references. An omitted argument arrives in JavaScript as `null`.
  It returns compatible regular expressions as `re.Pattern` and reports the
  position of unsupported arguments.
- Evaluation errors show line and column numbers in your JavaScript source.
  Python reports exceptions thrown by page code as `Error`, even when the
  message mentions a timeout or a closed session.
- Python: An exception that page code throws during `evaluate()` no longer
  stays in the memory of the page.
- Page and frame reads and `wait_for_function()` retry when navigation replaces
  the document.
- Python: You can press Ctrl+C to interrupt synchronous `evaluate()` and
  `wait_for_function()` calls.
- Python: Locator evaluation timeouts apply to finding the element. A callback
  can finish after that timeout. Cancelling an async evaluation stops the wait.
- Python: Primitive handles keep their original document. A property that
  contains a promise returns a handle without waiting for the promise.
- Python: `dispatch_event()` accepts handles such as `DataTransfer` and
  creates touch, pointer, focus, drag, wheel and device events. Its timeout
  covers both finding the element and dispatching the event.

## [0.3.3] - 2026-12-20

### Changed

- Python: `import rustwright` now waits until first use to load the sync API.
  Both APIs import faster because they load modules for HTTP requests and
  trace archives only when needed. Playwright now loads the device table
  when you first read `playwright.devices`.
- Python: The local server for `route_web_socket()`, `expose_function()`
  and `expose_binding()` no longer uses Python's HTTP server modules.
  Loading those modules takes about 40 ms. Rustwright skips that work
  at import and when a page first uses these bindings. The server also
  skips the reverse name lookup at startup.
- When typing a character with a key definition, the Rust core now sends one
  `keyDown` with the text and one `keyUp`, as Playwright does. This saves one
  browser round trip per character in `type()` and `press_sequentially()`.
- `new_page()` now needs fewer round trips to Chromium. Rustwright sends
  independent setup commands in order before waiting for their replies.
- Locator reads and actions such as `count()`, `is_visible()`, and `fill()`
  send smaller scripts to the browser. Each JavaScript execution context
  loads only the helpers a call needs and reuses them on later calls.

### Fixed

- Python: `page.close()`, `context.close()` and `browser.close()` no longer
  wait up to 0.5 s for each page that uses `route_web_socket()`,
  `expose_function()` or `expose_binding()`.
- In the sync and async Python APIs, `context.close()` now writes the HAR file
  when `context.route_from_har(..., update=True)` starts recording after
  context creation.

## [0.3.2] - 2026-12-15

### Added

- Node: `browser.newContext()` now returns a real browser context with its own
  cookies and storage. The context has `cookies()`, `addCookies()`,
  `clearCookies()`, and `setOffline()`, and `newContext()` takes the `offline`
  and `proxy` options. A proxy with a username or a password is not supported
  for a context yet, and `newContext()` rejects it. `page.context()` returns
  the context of a page. Before this change, the contexts of one browser
  shared their cookies and storage.
- Node: `chromium.connectOverCDP(endpointURL)` attaches to a Chromium that runs
  with a debugging port. It takes the `headers`, `timeout`, and `slowMo`
  options. `browser.contexts()[0]` is the default context of that browser with
  its open pages, and `browser.close()` closes only the connection.
- Node: `chromium.launch()` takes the `slowMo` option, and
  `browser.isConnected()` reports if the connection to the browser is open.
- Rust core: `RustwrightBrowser::new_context()` and `default_context()` return
  a `RustwrightBrowserContext` with `new_page()`, `pages()`, `cookies()`,
  `add_cookies()`, `clear_cookies()`, `set_offline()`, and `close()`. A page of
  `RustwrightBrowser::new_page()` is in the default context and gets its
  offline mode. `rustwright_connect_over_cdp_json()` attaches with a timeout in
  milliseconds and the headers as JSON.
- Node: `page.reload()`, `page.goBack()`, `page.goForward()`, `page.url()`,
  `page.waitForLoadState()`, `page.waitForURL()` and `page.waitForTimeout()`.
  `waitForURL()` takes a Playwright glob, a regular expression, or a function,
  and it also sees a navigation in the same document. These calls use the
  navigation timeout of the page and of its context. `waitForURL()` stops with
  an error when the page closes or crashes before a URL matches.
  `waitForTimeout()` stops with an error when this package closes the page.
  `waitForLoadState('networkidle')` waits for the load and then 500 ms; it does
  not look at the requests that are open.
- Node: `errors.TimeoutError`. Each call that runs out of time now fails with
  it, with the message form of Playwright, for example
  `page.goto: Timeout 30000ms exceeded.`.
- Rust core: `RustwrightPage::navigation_timeout()` and `action_timeout()`
  give the time limit of a call from its option and the defaults of the page
  and of its context.
- Rust core and Rust facade: `is_closed()` on the receiver of
  `navigation_details()`.

### Changed

- `click()`, `dblclick()`, `hover()` and the other pointer actions of the sync
  Python API need fewer round trips to the browser. For example, a `click()`
  needs 5 round trips, not 9, after the first action in a document, and a
  `hover()` needs 6, not 8. The bindings that use the shared page API, for
  example the Node package, use the same code. Over a remote connection, for
  example `connect_over_cdp()` to a cloud browser, each saved round trip saves
  one round-trip time of the connection.
- A click with no `delay` now sends its last mouse move, each press and each
  release together. The async Python API already sent these events together.
  Before, the sync Python API and the shared page API sent the press only
  after the answer to the mouse move, and Chrome gives that answer at the next
  frame. So a sync `click()` on a local browser no longer waits for the next
  frame. The page gets the same events in the same order. If the browser does
  not answer the mouse move before the timeout, the press and the release can
  still reach the page later. A click with a `delay` sends its press and
  release one at a time, as before.
- `fill()` needs fewer round trips to the browser. A `fill()` of text into an
  input, a textarea or an editable element saves 3 round trips. For example, a
  fill of non-empty text needs 5 round trips, not 8, after the first action in
  a document. A `fill()` of an input with a value type, for example `date`,
  `color` or `range`, saves 2 round trips. On a local browser the gain is too
  small to measure. Over a remote connection, for example `connect_over_cdp()`
  to a cloud browser, each saved round trip saves one round-trip time of the
  connection.
- `page.goto()` to a URL that makes no request for a document, for example `about:blank`, now returns when the document commits and the requested load state arrives, for the load states `commit`, `domcontentloaded` and `load`. Before, Rustwright waited 250 ms more for a response that such a navigation never has.
- Node: `browser.newPage()` now opens the page in a new context of its own, and `page.close()` closes that context, as in Playwright. Before this change, the pages of `browser.newPage()` shared the cookies and the storage of the default context. A browser from `chromium.launch({ userDataDir })` is the exception: `browser.contexts()[0]` is its default context with the profile of that folder, `browser.newPage()` opens the page there, and `page.close()` closes only the page. For such a browser, `browser.newPage()` rejects the `offline` and `proxy` options.
- Rust core and Node: `page.close()` now succeeds for a page that the browser already closed, for example with its context or on `window.close()`. Before this change, it returned the error of the close command. The Python package already ignored that error.
- `set_offline()` now sends the same network command as Playwright, with no throughput limit. Before this change, the command of `set_offline(False)` had a download limit and an upload limit of 10,000,000 bytes per second.
- Node: a call that runs out of time now fails with `errors.TimeoutError` and a message such as `page.goto: Timeout 30000ms exceeded.`. Before this change, it failed with an `Error` and the message `timed out after 30000 ms`. The message names the limit of the call, also when a step of the engine ran out of its own time first. A click or a fill that runs out of time also gives the state that still blocked its element, in a `Call log:` part of the message.
- Rust core: `RustwrightPage::wait_for_load_state()` now returns at once for the state `commit`, and its timeout limits the whole wait. Before this change, `commit` was an invalid input, the check of the ready state and the wait for the event each had the full time, and the 500 ms of `networkidle` had no limit. The limit now also applies to the 500 ms of `networkidle` in `reload()`. A `reload()` of the Rust core with `networkidle` now waits for the idle network one time. Before this change, it then waited 500 ms more.
- Rust core: the receiver of `RustwrightPage::navigation_details()` now closes when the page closes or crashes, and when the connection to the browser ends. Before this change, `recv_timeout()` waited for its whole time in these cases.
- On Windows, a launch now finds the debugging port of the browser up to about
  50 ms sooner. A connect to a closed local port does not fail at once there.
  In 0.3.1, a check that started before the browser opened the port ended only
  at its limit of 50 ms. A launch now starts a new check at a short interval
  and does not wait for the result of an earlier check. The interval is 2 ms,
  or the tick of the system timer when that is longer. On Linux and macOS a
  closed port refuses the connect at once, so a launch has one check open at a
  time, as before.

### Fixed

- Fixed `click`, `dblclick`, `hover`, `check`, `uncheck`, `scroll_into_view` and `drag_and_drop` of the shared Rust page API to use the default timeout of the page and of its context. Before this change, a call without a timeout waited 30 seconds, also after `setDefaultTimeout()`. This affects the Node package and the bindings that use the C API.
- Fixed a delay of 1 s before `page.goto()` raised `net::ERR_ABORTED` for a response with no content (status 204 or 205). Rustwright waited for a download event to tell such a response from a download. The browser gives that fact in its answer to the navigation, and Rustwright now reads it there.
- Fixed `frame.goto()` in a child frame (an iframe) for a URL that starts a download. It raised `net::ERR_ABORTED`. It now raises `Download is starting`, as in Playwright.
- The `goto` of the Node package, of the Rust crate and of the C API now raises `Page.goto: Download is starting` for a URL that starts a download, as the Python API does. Before, it raised `Page.goto: net::ERR_ABORTED at <url>`. Code that looks for `ERR_ABORTED` to find a download must look for the new message.
- Fixed the error of an action whose timeout ends while the engine registers its action binding, for example `page.fill()` on an input that stays read-only. In a few of 1,000 runs with a short timeout, the call failed with `Rustwright action dispatch binding registration failed: timed out after 0 ms`. It now fails with its normal timeout error, which names the last state of the element. If the connection to the browser drops at that moment, the call now fails with the error of a closed browser.
- Fixed `page.screenshot()` right after a navigation. For a moment after a navigation, the browser has no frame of the new page to copy, and it answers `Unable to capture screenshot`. Rustwright returned that answer as an error. So a new page, `goto()` and then `screenshot()` failed intermittently. Rustwright now sends the capture again, up to 5 times with short pauses. A new try counts only while the page shows the document that the screenshot started with: if the page navigates during the call, the call returns the error, as before.
- A `fill()` of an input with a value type (for example `date`, `color` or
  `range`) now checks for its action binding before it sets the value. Before,
  a fill that failed because the binding was missing could leave the new value
  in the input with no `input` or `change` event.
- Fixed `page.goto(url, wait_until="commit")`, which returned before the document committed. Rustwright ended the wait when the response arrived, so `page.url` was still the old URL right after the call, and a call that came at once could run in the old document. The wait now ends when the browser reports the commit of the new document, as in Playwright.
- Fixed `page.goto()` that started while the page before it was still loading. The `load` or `DOMContentLoaded` event of that page could end the wait of the new navigation, so the call returned before the new page reached the requested load state. For example, `document.readyState` was `interactive` after a `goto()` with the default `wait_until="load"`. The wait now ignores these events until the new document commits.
- Fixed `page.goto("about:blank", wait_until="networkidle")`, which raised a timeout error after 500 ms. The document has no response, and the wait took the end of its idle time for the deadline of the navigation. The call now returns `None` when the network was idle for 500 ms, as in Playwright.

## [0.3.1] - 2026-11-24

### Added

- Each release tag now publishes the `rustwright-core` and `rustwright` Rust
  crates to crates.io. The `rustwright-core` package now contains only the
  engine sources.
- `page.pause()` now stops the script in a browser that Rustwright launched
  with `headless=False`. To continue, run `playwright.resume()` in the DevTools
  console of the page, call `context.debugger.resume()`, or close the page.
  Rustwright has no Inspector window; it prints one line on stderr when the
  pause starts. In a headless browser, and in a browser that Rustwright
  attached to with `connect_over_cdp()`, the call returns at once, as in
  Playwright. Before this change, `page.pause()` returned at once in each case.

### Breaking

- Removed `disable_playwright_compat()`. Compatibility aliases are now a one-way
  process opt-in.
- Removed `RUSTWRIGHT_UNSAFE_DOM_FASTPATH`. Click, fill, check, and select
  actions always use the trusted native action path.
- Promoted one MCP behavior profile for every client. Snapshot distillation,
  page headers, console deduplication, network notes, compact descriptions, and
  9 KiB/200-line response limits are now the defaults.
- The Rust `Error` enum (`rustwright_core::RwError`) has a new
  `ExecutionContextDestroyed` variant. An evaluation whose JavaScript realm was
  destroyed around the call, usually by a navigation, now returns this variant
  and no longer returns `Error::Message`. The message text is unchanged.
- The Rust `Error` enum is now `#[non_exhaustive]`. Rust code outside the crate
  that matches on it must add a wildcard arm. Later typed variants will then
  not break a build.

### Changed

- Stealth no longer replaces the page `Worker` constructor. The replacement started each dedicated worker from a `blob:` URL, so relative URLs inside the worker failed, a `worker-src` policy blocked the worker, and a page could detect the replaced constructor. A dedicated worker inherits the user agent and the client hints of its page without the replacement. With a context `locale`, `navigator.language` in a dedicated worker now keeps the browser language, as in Playwright.
- `Browser.new_page()` now creates a native ephemeral browser context for each
  page. Closing the page disposes its context, matching Playwright isolation.
- Navigation internals now retain response bodies and drain console and
  page-error history before each navigation.
- Navigation response retention now bounds page-owned navigation-response
  entries to 20 and all page-owned response-body storage, including staged
  fulfilled-route bodies, to 8 MiB. Evicted responses release page-owned
  request, response, and fulfilled-body links, while a
  caller-retained `Response` keeps its cached body readable after eviction
  and later renderer-changing navigation.
- Process-tree benchmark memory summaries report RSS on every platform and
  include Linux PSS fields (`pss_tree_kb`, `pss_by_role_kb`, `pss_available`,
  and `pss_required`) when PSS is available. Role medians are independent
  marginal medians.
- Chromium launches now include a broader resource-safe default switch set.
- A Chromium launch now starts with no window (`--no-startup-window`), as in
  Playwright. The browser does not open an unused `about:blank` page at
  startup, so the launch is faster and the page list of the Rust API is empty
  until the first `new_page()`. `launch_persistent_context()` keeps its
  `about:blank` page. To get the startup page back, pass
  `--no-startup-window` in `ignore_default_args`.
- A launch checks for the debugging port of the browser every 2 ms, and
  `Browser.close()` checks for the exit of the browser process every 2 ms.
  Both waits polled every 50 ms before. On Windows the port check keeps a
  cadence of about 50 ms, because a connect to a closed local port does not
  fail at once there.
- User-provided feature-list launch arguments now merge with defaults into one
  switch per feature flag.

- Network request filters now accept the standard Rust `regex` syntax.

- Console and page-error event waiters now block in Rust and apply exact or
  substring text filters without Python polling. Console and page-error
  listeners use the persistent event pump. Once/remove cleanup detaches worker
  console forwarding and page close reaps worker listener threads.

### Fixed

- Fixed `Locator.wait_for()` and `wait_for_selector()` to wait through a navigation again. Since 0.3.0, a navigation during the wait raised `Execution context was destroyed, most likely because of a navigation.` The same repair applies to actionability probes and to the checks that follow a committed `fill()`. Thanks to [@adhami3310](https://github.com/adhami3310) for the report with the exact cause ([#286](https://github.com/Skyvern-AI/rustwright/issues/286)) and to [@zaydmulani09](https://github.com/zaydmulani09) for a pull request with the same diagnosis ([#293](https://github.com/Skyvern-AI/rustwright/pull/293)).
- Fixed a locator in an iframe that is inside a cross-origin iframe, for example `page.frame_locator("#outer").frame_locator("#inner")`. In about 1 to 2 of 100 runs, the call waited for its whole timeout and failed, because the outer iframe lost its ready state when the browser attached the inner iframe.
- Fixed native drag-and-drop to stop dispatching trailing pointer and mouse release events after a completed drop.
- Fixed `page.expect_download()` and the `download` event to receive a download that `window.open()` or a `target="_blank"` link starts. Chromium reports such a download on the popup, which never commits a navigation. Rustwright now gives it to the page that opened the popup, as Playwright does. A popup that has committed a navigation keeps its own downloads. Thanks to [@adhami3310](https://github.com/adhami3310) for the report ([#194](https://github.com/Skyvern-AI/rustwright/issues/194)) and to [@alectimison-maker](https://github.com/alectimison-maker) for the diagnosis and the tests in [#203](https://github.com/Skyvern-AI/rustwright/pull/203).
- Fixed a page that stopped running script after it called `window.open()`. Chromium holds each popup until a debugger resumes it, and Rustwright resumed a popup only when a popup listener or a recent `page.evaluate()` call happened to attach to it. A popup opened by a click, or a second popup opened soon after the first, was never resumed, and every later call on the opener timed out. The engine now resumes every new page itself. Reported in [#295](https://github.com/Skyvern-AI/rustwright/issues/295).
- Hardened sync and async context creation rollback and close disposal retries.
- Fixed async `Page.wait_for_function()` and `Frame.wait_for_function()` to run the wait once. The async wrapper restarted the wait every 50 ms, so a predicate that returned a promise slower than 50 ms never resolved and the wait timed out. A cancelled wait now stops waiting for its pending evaluation at once and frees its worker thread; the page code itself keeps running. In the sync API, a wait that times out on a pending promise now reports `Timeout <n>ms exceeded.` with the caller's timeout. Thanks to [@adhami3310](https://github.com/adhami3310) for the report ([#287](https://github.com/Skyvern-AI/rustwright/issues/287)) and to [@zaydmulani09](https://github.com/zaydmulani09) for a pull request with the same approach ([#294](https://github.com/Skyvern-AI/rustwright/pull/294)).
- Fixed async actions that change the page, such as `click()`, to dispatch once. The async wrapper ran the whole action again every 50 ms until the timeout. So a page that blocked a click for more than 50 ms got the click many times, and the call then raised `TimeoutError`. Thanks to [@adhami3310](https://github.com/adhami3310) for the report ([#197](https://github.com/Skyvern-AI/rustwright/issues/197)).
- Fixed `show-trace` and `trace` to decode percent-encoded `file:` URLs and to accept Windows drive-letter paths such as `C:\traces\run.zip` instead of rejecting them as remote URLs. Thanks to [@RaphaelFakhri](https://github.com/RaphaelFakhri) for the fix ([#270](https://github.com/Skyvern-AI/rustwright/pull/270)).
- Fixed `page.url` and the `url` of the main frame to include a navigation as soon as a listener receives its event. Inside a `framenavigated` handler, the URL could still be the one from before the navigation.
- Fixed `page.frames` and `page.frame()` to return a usable frame after an iframe is removed and a new iframe takes its position. The new frame got the `Frame` object of the removed iframe and reported detached.
- Fixed the default stealth identity to keep the browser's own `Accept-Language` header and `navigator.languages`. Rustwright replaced both with `en-US,en` on every page, which switched users of another locale to English pages, also in a browser attached with `connect_over_cdp()`. A browser configured with `--lang` or `--accept-lang` now keeps its languages. The context `locale` option still sets them explicitly. Thanks to [@yzbtdiy](https://github.com/yzbtdiy) for the report ([#277](https://github.com/Skyvern-AI/rustwright/issues/277)).

## [0.3.0] - 2026-08-16

### Added

- Added opt-in MCP response budgets, bounded snapshot distillation, page-state
  digests, console-message deduplication, and static-network notes.
- Added client-aware lean MCP tool descriptions. They default to on for
  recognized Codex clients and off for other clients, and remain configurable
  through `RUSTWRIGHT_MCP_LEAN_DESCRIPTIONS`.

### Breaking

- `BrowserType.connect()` no longer forwards raw-CDP
  endpoints to `connect_over_cdp()`. It now rejects every endpoint before
  network I/O because Rustwright does not implement Playwright wire. Migrate
  sync code from `chromium.connect(endpoint)` to
  `chromium.connect_over_cdp(endpoint)`. Migrate async code from
  `await chromium.connect(endpoint)` to
  `await chromium.connect_over_cdp(endpoint)`. Services that use
  `playwright run-server` or `BrowserType.launchServer()` must change to a raw
  Chromium CDP service. See
  [`docs/REMOTE_BROWSERS.md`](docs/REMOTE_BROWSERS.md).

### Changed

- Added public browser-action failure and retry details for Rust, Python, and
  MCP callers. Python errors expose `kind`, `phase`, `target_kind`,
  `command_written`, and `retryable`. Python raises `UnknownOutcomeError` when
  an input command's delivery is unknown. Callers must not retry that error
  blindly because replay can duplicate the action.

- Made frame-tree caching event-maintained: the main page session populates at attachment, OOPIF sessions populate on first locator use and after invalidation, steady-state locators issue no `Page.getFrameTree` calls, and context-bound frame actions retry once during iframe process changes.
- Reduced steady-state object-valued `evaluate()` results to one browser-protocol command after per-realm serializer setup; the first call in a new or recreated realm re-establishes that setup.
- Passive page-error history now records page-authored errors without enabling Chromium's `Runtime` domain; `LIMITATIONS.md` documents the full-detail limitation for evaluate-created asynchronous callbacks.
- Verified support for standard CPython 3.9 through 3.14 and CPython 3.15.0rc1. Python 3.15 support remains pre-release, and CI tracks 3.15-dev until GA.
- Browser launch and persistent-context launch now add Chromium's `--use-mock-keychain` and `--password-store=basic` defaults unless callers provide those switches or disable default arguments.

### Fixed

- Fixed `get_by_role()` accessible-name matching over nested content and `get_by_label()` zero-width normalization to match upstream Playwright.
- Fixed sync and async `Page` objects to support Playwright-compatible context managers that close the page on exit.
- Fixed `enable_playwright_compat()` on installations without the optional pytest development dependency. `enable_playwright_compat()` now returns a `PlaywrightCompatEnableResult` describing what was registered instead of `None`.
- Fixed `type()`, `press()`, and ASCII `fill()` to dispatch trusted CDP key
  events so page listeners receive real keyboard input.
- Fixed navigation completion to use one deadline, reconcile state when a load
  event is missed, and ignore navigation events from unrelated iframes.

## [0.2.0] - 2026-08-03

### Added

- Added anonymous, opt-out launch telemetry; set `DISABLE_TELEMETRY=1` or `RUSTWRIGHT_DISABLE_TELEMETRY=1` to disable it.
- Added shadow-piercing CSS selectors backed by a real selector lexer and DOM-tree ancestry.
- Added a persistent `rustwright` CLI for browser sessions, accessibility snapshots, and element-reference actions.
- Added `rustwright-mcp`, an MCP stdio server that exposes browser automation tools to MCP clients.
- Added native console-message capture and the mirror-profile `browser_console_messages` MCP tool.
- Added native network-record capture and the mirror-profile `browser_network_requests` and `browser_network_request` MCP tools.
- Added native pending-file-chooser events and mirror-profile MCP file upload and cancellation with workspace-confined paths.
- Added native physical element dragging and the mirror-profile `browser_drag` MCP tool.
- Added alpha bindings for Go, Java, C#/.NET, Ruby, and PHP, plus a native Rust API, backed by the shared Rust engine.

### Changed

- Moved actionability waits for supported, optionless `AsyncPage.click()` and `AsyncPage.fill()` calls into the Rust core while preserving trusted browser input and a single action deadline.
- Centralized evaluation value decoding in the Rust core for the Go/C-ABI and native Rust surfaces, and added structured timeout, closed, crashed, and disconnected errors for the Python API.
- Promoted the native Rust MCP server (`mcp/`) into the open-source tree as the canonical `rustwright-mcp` implementation; documentation now targets it, the `rustwright mcp` CLI verb launches it, and its cargo package and binary are named `rustwright-mcp` to match the npm distribution.

### Deprecated

- Deprecated the Python MCP server; it remains available until the native server reaches full tool parity, after which it will be removed.

### Fixed

- Fixed `evaluate()` string handling by restoring the statement-forms runtime probe an internal refactor had reverted: IIFEs, declaration-plus-invocation programs, and other program-form strings evaluate correctly again in every binding, and arguments apply only when the evaluated value is invoked as a function.
- Fixed `fill()` on React-controlled inputs so the native engine's writes survive controlled-component re-renders.
- Fixed `evaluate()` arguments and comparisons to use JavaScript number semantics across the language bindings.
- Fixed locator waits so they re-arm after mid-wait navigation against the original timeout instead of surfacing execution-context errors.
- Fixed remote-CDP actionability probes so they receive the full remaining action budget rather than a short per-probe cap.
- Fixed Node.js evaluation decoding for special numeric values, BigInt, and regular expressions; Go/C-ABI and native Rust now use the core's canonical wire decoder.
- Fixed select-option locator helpers so they wait on the caller's timeout instead of falling back to the 30s default and then reporting an error naming the caller's budget.
- Fixed non-finite timeouts, which failed after a single millisecond with a misleading `Timeout(1)` instead of falling back to the default budget.
- Fixed MCP cancellation, which stopped taking effect for the rest of a request once any physical action had committed: cancelling a `browser_fill_form` after an early checkbox or radio click kept typing every remaining field into the page. A cancelled request now stops at the next field and reports which fields were written before it stopped.
- Fixed MCP requests that exceed their deadline, which reported a bare cancellation, leaving callers unable to tell an operator cancel from a budget overrun. They now report a timeout naming the budget.
- Fixed an interrupted `browser_fill_form` losing the detail of what it had written: the per-field report was replaced at completion by the bare cancellation or timeout error, so the caller was told the request stopped but not where. The detail now survives — including when the budget expires before the deadline is announced, which previously reported the expiry as a field-specific failure — is emitted even when no field completed, and the form's final snapshot is still returned after the deadline so the caller can see the state it must reconcile.
- Fixed a fully written `browser_fill_form` being reported as cancelled. A form of text, combobox, and slider fields commits no physical action, so a cancellation or deadline arriving while the closing snapshot was in flight discarded the successful result and returned a bare cancellation — sending the caller to reconcile a form that had been written completely and correctly.
- Fixed key presses and typed text reporting a failure when the browser had already executed the input and only its reply was lost or late, which made a retry press the key twice.
- Fixed MCP password masking, which covered only the password field itself: a site that echoed the typed secret elsewhere on the page — into a heading, a button label, or another input — leaked it through the automatic post-action snapshot. Snapshot-visible content that gained the secret during the write is now masked wherever it is reachable from a node the snapshot renders, and the secret is never stored in the page.
- Fixed MCP write tools so a password write that fails or times out after the keystrokes were dispatched reports whether the value actually landed, and returns the masked page state, instead of a bare failure that hid a committed secret.
- Fixed MCP password writes that raise a dialog: the dialog blocks the page, so the write previously returned a bare snapshot-capture failure and rendered the alert text — which may be the secret itself — unmasked. Such a write now returns the pending-modal notice with the secret masked, and the masking is applied to the stored dialog text rather than to that one reply, so a tool called before `browser_handle_dialog` — a plain `browser_snapshot`, say — cannot echo back what the write had just masked.

## [0.1.1] - 2026-07-15

### Added

- Published the experimental Node.js binding to npm.
- Added native async execution for Chromium launch, context and page creation, and common page operations, with an executor fallback for unsupported cases.

### Changed

- Aligned Chromium launch defaults with Playwright while retaining Rustwright's automation-signal suppression and CDP transport choices.

### Fixed

- Fixed `Locator.fill()` for React-controlled inputs by using the browser input path for ordinary editable text.
- Fixed trusted pointer actions and frame remapping during navigation in nested cross-origin iframes.

## [0.1.0] - 2026-07-14

### Added

- Published the Python package on PyPI for installation with `pip install rustwright`.
- Added a documented parity map for the Python sync and async Playwright API surfaces.

## [0.1.0-alpha.4] - 2026-07-13

### Fixed

- Fixed the npm release command so the assembled package tarball is treated as a local file.

## [0.1.0-alpha.3] - 2026-07-13

### Added

- Released the initial Chromium-only alpha with an in-process Rust CDP core and Playwright-shaped Python sync and async APIs.
- Added trusted CDP input, cross-origin iframe support, and opt-in Python compatibility imports for existing Playwright code.
- Added an experimental Node.js binding for launching Chromium and performing core page navigation, interaction, evaluation, screenshot, and lifecycle operations.

[Unreleased]: https://github.com/Skyvern-AI/rustwright/commits/main
[0.3.3]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.3.3
[0.3.2]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.3.2
[0.3.1]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.3.1
[0.3.0]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.3.0
[0.2.0]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.2.0
[0.1.1]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.1.1
[0.1.0]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.1.0
[0.1.0-alpha.4]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.1.0-alpha.4
[0.1.0-alpha.3]: https://github.com/Skyvern-AI/rustwright/releases/tag/v0.1.0-alpha.3
