// The controller is the value of a private global lexical binding, never a window property.
pub(super) const SCHEDULER: &str = r#"(() => {
  'use strict';
  const root = globalThis;
  const NativeDate = Date;
  const epoch = Date.now;
  const monotonic = performance.now.bind(performance);
  const schedule = setTimeout.bind(root);
  const cancel = clearTimeout.bind(root);
  const Channel = MessageChannel;
  const apply = Reflect.apply;
  const construct = Reflect.construct;
  const indirectEval = eval;
  const timers = new Map();
  let nextId = 1e12;
  let wall = 0, tick = 0, origin, revision = 0;
  let running = true, fixed = false, busy = false, inCallback = false;
  let anchor = Math.ceil(monotonic());
  let wake, draining, channel, manual = false;

  function move(to) {
    if (to <= tick) return;
    if (!fixed) wall += to - tick;
    tick = to;
  }
  function sync() {
    if (!running || manual) return;
    const now = Math.ceil(monotonic());
    move(tick + now - anchor);
    anchor = now;
  }
  function dateNow() { sync(); return Math.trunc(wall); }
  function ticks() { sync(); return tick; }

  function first() {
    let head;
    for (const timer of timers.values()) {
      if (!head || timer.at < head.at || (timer.at === head.at &&
          (timer.created < head.created || (timer.created === head.created && timer.id < head.id))))
        head = timer;
    }
    return head;
  }

  function arm() {
    if (wake !== undefined) cancel(wake);
    wake = undefined;
    if (!running || busy || !timers.size) return;
    const ms = first().at - tick - (Math.ceil(monotonic()) - anchor);
    wake = schedule(() => {
      wake = undefined;
      sync();
      draining = advance(tick, false, false).catch(error => console.error(error));
    }, Math.min(2147483647, Math.max(0, ms)));
  }

  function add(kind, callback, delay, args = []) {
    if (!callback && (kind.startsWith('request') || delay === undefined))
      throw new Error('Callback must be provided to ' + (kind.startsWith('request') ? kind : 'timer') + ' calls');
    sync();
    delay = Number(delay);
    if (!Number.isFinite(delay) || delay < 0) delay = 0;
    if (delay > 2147483647) delay = 1;
    const id = nextId++;
    const at = tick + (delay || (inCallback ? 1 : 0));
    timers.set(id, {id, kind, at, created: tick, delay, callback, args});
    arm();
    return id;
  }

  function task() {
    if (!channel) channel = new Channel();
    return new Promise(resolve => {
      channel.port1.onmessage = resolve;
      channel.port2.postMessage(null);
    });
  }

  async function advance(end, skip, step = true) {
    manual = step;
    busy = true;
    arm();
    let failed = false, failure;
    try {
      if (skip) {
        for (const timer of timers.values()) timer.at = Math.max(timer.at, end);
      }
      for (;;) {
        const timer = first();
        if (!timer || timer.at > end) break;
        move(timer.at);
        const {id, kind, callback, args} = timer;
        if (kind === 'setInterval') timer.at += timer.delay || 1;
        else timers.delete(id);
        inCallback = true;
        try {
          if (kind === 'requestAnimationFrame') apply(callback, null, [tick]);
          else if (kind === 'requestIdleCallback')
            apply(callback, null, [{didTimeout: false, timeRemaining: () => 0}]);
          else if (typeof callback === 'function') apply(callback, null, args);
          else indirectEval(callback);
        } catch (error) {
          if (!failed) failure = error;
          failed = true;
        }
        // Include microtasks in the current callback's nested timer clamp.
        await task();
        inCallback = false;
      }
      move(end);
      if (failed) throw failure;
    } finally {
      inCallback = busy = manual = false;
      if (step) anchor = Math.ceil(monotonic());
      arm();
    }
  }

  // Keep the native callable as the target, including its prototype and static properties.
  function wrap(native, call, make) {
    let stringify;
    const proxy = new Proxy(native, {
      apply: call,
      construct: make,
      get(target, key, receiver) {
        const value = Reflect.get(target, key, receiver);
        if (key !== 'toString' || value !== Function.prototype.toString) return value;
        return stringify ??= new Proxy(value, {
          apply(fn, self, args) { return apply(fn, self === proxy ? target : self, args); }
        });
      }
    });
    return proxy;
  }

  function replace(object, key, call, make) {
    while (object) {
      const desc = Object.getOwnPropertyDescriptor(object, key);
      if (desc) {
        const slot = desc.get ? 'get' : 'value';
        if (typeof desc[slot] === 'function') {
          desc[slot] = wrap(desc[slot], call, make);
          Object.defineProperty(object, key, desc);
        }
        return;
      }
      object = Object.getPrototypeOf(object);
    }
  }

  replace(root, 'Date', () => new NativeDate(dateNow()).toString(),
    (target, args, ctor) => construct(target, args.length ? args : [dateNow()], ctor));
  Object.defineProperty(NativeDate.prototype, 'constructor', {value: root.Date});
  replace(NativeDate, 'now', dateNow);

  for (const key of ['setTimeout', 'setInterval']) {
    replace(root, key, (_, self, [fn, ms, ...args]) => add(key, fn, ms, args));
  }
  replace(root, 'requestAnimationFrame', (_, self, [fn]) =>
    add('requestAnimationFrame', fn, 16 - ticks() % 16));
  replace(root, 'requestIdleCallback', (_, self, [fn, options]) => {
    const delay = timers.size ? 50 : 0;
    return add('requestIdleCallback', fn, options?.timeout ? Math.min(delay, options.timeout) : delay);
  });
  for (const key of ['clearTimeout', 'clearInterval', 'cancelAnimationFrame', 'cancelIdleCallback']) {
    replace(root, key, (native, self, args) => {
      const id = Number(args[0]);
      if (!(id >= 1e12)) return apply(native, self, args);
      const timer = timers.get(id);
      if (!timer) return;
      const match = key.startsWith('clear') ? timer.kind.startsWith('set') :
        timer.kind === key.replace('cancel', 'request');
      if (!match) throw new Error('Cannot clear timer: timer created with ' + timer.kind + '() but cleared with ' + key + '()');
      timers.delete(id);
      arm();
    });
  }

  replace(performance, 'now', ticks);
  replace(performance, 'timeOrigin', () => origin ?? 0);
  for (const key of ['getEntries', 'getEntriesByType', 'getEntriesByName'])
    replace(performance, key, () => []);
  for (const entryType of ['mark', 'measure']) {
    replace(performance, entryType, (_, self, [name]) => ({
      name, entryType, startTime: 0, duration: entryType === 'measure' ? 50 : 0,
      toJSON() {
        const {name, entryType, startTime, duration} = this;
        return JSON.stringify({name, entryType, startTime, duration});
      }
    }));
  }
  const stamps = new WeakMap();
  replace(Event.prototype, 'timeStamp', (native, event) => {
    if (!stamps.has(event)) {
      apply(native, event, []);
      stamps.set(event, ticks());
    }
    return stamps.get(event);
  });

  const formats = new WeakMap();
  const format = (native, self, [value]) => apply(native, self, [value === undefined ? dateNow() : value]);
  replace(Intl.DateTimeFormat.prototype, 'format', (native, self) => {
    const bound = apply(native, self, []);
    if (!formats.has(bound)) formats.set(bound, wrap(bound, format));
    return formats.get(bound);
  });
  replace(Intl.DateTimeFormat.prototype, 'formatToParts', format);
  if (root.Temporal) {
    const {Now, Instant} = root.Temporal;
    const instant = () => Instant.fromEpochMilliseconds(dateNow());
    const zoned = zone => instant().toZonedDateTimeISO(zone ?? Now.timeZoneId());
    replace(Now, 'instant', instant);
    replace(Now, 'zonedDateTimeISO', (_, self, [zone]) => zoned(zone));
    for (const part of ['DateTime', 'Date', 'Time'])
      replace(Now, 'plain' + part + 'ISO', (_, self, [zone]) => zoned(zone)['toPlain' + part]());
  }
  if (root.AbortSignal) {
    replace(root.AbortSignal, 'timeout', (_, self, [ms]) => {
      const controller = new AbortController();
      add('setTimeout', () => controller.abort(new DOMException('signal timed out', 'TimeoutError')), ms);
      return controller.signal;
    });
  }

  function restore(state) {
    if (state.revision <= revision) return;
    revision = state.revision;
    ({wall, origin, running, fixed} = state);
    // Historical commands do not move this document's timers or performance clock.
    if (running && !fixed) wall += Math.max(0, epoch() - state.anchor);
    anchor = Math.ceil(monotonic());
    arm();
  }

  async function command(state, method, value) {
    if (draining) await draining;
    if (revision >= state.revision) return;
    if (!revision && state.revision > 1) return restore(state);
    revision = state.revision;
    if (method !== 'pauseAt') sync();
    if (method === 'pauseAt' || method === 'runFor' || method === 'fastForward') {
      if (method === 'pauseAt') {
        if (value < wall) throw new Error('Cannot fast-forward to the past');
        running = false;
        value -= wall;
      }
      return advance(tick + value, method !== 'runFor');
    }
    if (method === 'resume') running = true;
    else {
      if (origin == null && method === 'install') tick = 0;
      origin ??= value;
      wall = value;
      fixed = method === 'setFixedTime';
    }
    anchor = Math.ceil(monotonic());
    arm();
  }
  return {restore, command};
})()"#;
