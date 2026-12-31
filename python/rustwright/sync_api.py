from __future__ import annotations

import base64
import contextvars
import collections.abc
import copy
import functools
import inspect
import json
import math
import os
import re
import shutil
import sys
import tempfile
import threading
import time
import warnings
import weakref
from contextlib import contextmanager as _contextmanager
from datetime import datetime, timedelta, timezone
from dataclasses import InitVar, dataclass, field
from http import HTTPStatus
from importlib import import_module as _import_module
from pathlib import Path
from types import TracebackType
from typing import Any, Callable, Dict, Iterable, List, Literal, Optional, Pattern, Type, TypedDict, Union, get_type_hints
from urllib import parse as url_parse

from . import _bind_exports, _rustwright
from ._backend import BackendMarker, backend_marker
from ._assertions import _record_soft_or_raise, assertion_error, response_error
from ._delivery import HandlerError, hand_over, locator_dispatch
from ._events import Emitter, internal_context

_Milliseconds = Union[float, timedelta]

# Read deferred imports through the module so callers can still patch them.
_api = sys.modules[__name__]
_LAZY_IMPORTS = {
    "hashlib": ("hashlib", None),
    "_Future": ("concurrent.futures", "Future"),
    "http_client": ("http.client", None),
    "mimetypes": ("mimetypes", None),
    "socket": ("socket", None),
    "ssl": ("ssl", None),
    "subprocess": ("subprocess", None),
    "zipfile": ("zipfile", None),
    "escape": ("html", "escape"),
    "_BindingServer": ("._binding_server", "_BindingServer"),
    "_DEVICE_DESCRIPTORS": ("._devices", "DEVICE_DESCRIPTORS"),
}
_LAZY_LOADED: dict[str, Any] = {}

# These writers can run after Python has disabled imports.
_FEATURE_IMPORTS = {
    "har": ("zipfile", "hashlib", "mimetypes"),
    "trace": ("zipfile", "hashlib"),
    "video": ("subprocess",),
}


def _load_feature(name: str) -> None:
    for module in _FEATURE_IMPORTS[name]:
        getattr(_api, module)


def __getattr__(name: str) -> Any:
    if name in _LAZY_LOADED:
        return _LAZY_LOADED[name]
    if name not in _LAZY_IMPORTS:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    module_name, attribute = _LAZY_IMPORTS[name]
    module = _import_module(module_name, __package__)
    value = getattr(module, attribute) if attribute else module
    return _LAZY_LOADED.setdefault(name, value)


def __dir__() -> list[str]:
    return sorted(globals().keys() | _LAZY_IMPORTS.keys())


_TEST_ID_ATTRIBUTE = "data-testid"
_DOWNLOADS_NOT_ACCEPTED = "Pass 'accept_downloads=True' when you are creating your browser context."
_MISSING = object()
_UNSET = object()
_ACTION_CANCELLATION: contextvars.ContextVar[Any] = contextvars.ContextVar(
    "rustwright_action_cancellation", default=None,
)
_SYNC_CLOSE_OPEN = "open"
_SYNC_CLOSE_CLOSING = "closing"
_SYNC_CLOSE_CLOSED = "closed"
_HISTORY_EVENT_DRAIN_TIMEOUT_SECONDS = 0.02
_NAVIGATION_RESPONSE_RETENTION_COUNT = 20
_NAVIGATION_RESPONSE_RETENTION_BYTES = 8 * 1024 * 1024
_PICK_LOCATOR_INSTALL_SCRIPT = r"""(key) => {
  __ANCESTORS__
  const existing = window[key];
  if (existing && existing.active) return true;
  let previous = null;
  let previousOutline = "";
  let previousCursor = "";
  const cssEscape = (value) => {
    if (window.CSS && typeof window.CSS.escape === "function") return window.CSS.escape(String(value));
    return String(value).replace(/([ !"#$%&'()*+,./:;<=>?@[\\\]^`{|}~])/g, "\\$1");
  };
  const localName = (element) => String(element.localName || element.tagName || "element").toLowerCase();
  const attributeSelector = (name, value) => `[${name}=${JSON.stringify(String(value))}]`;
  const selectorFor = (node) => {
    let element = node && typeOf(node) === 1 ? node : node && parentOf(node);
    if (!element) return "body";
    const id = element.getAttribute("id");
    if (id) return `#${cssEscape(id)}`;
    for (const attr of ["data-testid", "data-test-id", "data-test"]) {
      const value = element.getAttribute(attr);
      if (value) return attributeSelector(attr, value);
    }
    const parts = [];
    while (element && element !== document.documentElement) {
      let part = localName(element);
      const partId = element.getAttribute("id");
      if (partId) {
        parts.unshift(`#${cssEscape(partId)}`);
        break;
      }
      const testId = element.getAttribute("data-testid");
      if (testId) {
        parts.unshift(attributeSelector("data-testid", testId));
        break;
      }
      const parent = parentOf(element);
      if (parent) {
        const sameTagSiblings = Array.from(parent.children).filter((child) => localName(child) === localName(element));
        if (sameTagSiblings.length > 1) part += `:nth-of-type(${sameTagSiblings.indexOf(element) + 1})`;
      }
      parts.unshift(part);
      element = parent;
    }
    return parts.join(" > ") || "body";
  };
  const restorePrevious = () => {
    if (!previous || !previous.style) return;
    previous.style.outline = previousOutline;
    previous.style.cursor = previousCursor;
    previous = null;
  };
  const hover = (event) => {
    const target = event.target && event.target.nodeType === Node.ELEMENT_NODE ? event.target : null;
    if (!target || target === previous) return;
    restorePrevious();
    previous = target;
    previousOutline = target.style.outline || "";
    previousCursor = target.style.cursor || "";
    target.style.outline = "2px solid #0b84ff";
    target.style.cursor = "crosshair";
  };
  const state = {
    active: true,
    cancelled: false,
    selector: null,
    cancel: null,
  };
  const cleanup = () => {
    document.removeEventListener("mouseover", hover, true);
    document.removeEventListener("click", click, true);
    restorePrevious();
  };
  const click = (event) => {
    state.selector = selectorFor(event.target);
    state.active = false;
    cleanup();
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation();
  };
  state.cancel = () => {
    state.cancelled = true;
    state.active = false;
    cleanup();
  };
  window[key] = state;
  document.addEventListener("mouseover", hover, true);
  document.addEventListener("click", click, true);
  return true;
}"""
_PICK_LOCATOR_STATE_SCRIPT = """(key) => {
  const state = window[key];
  if (!state) return { active: false, cancelled: false, selector: null };
  return {
    active: !!state.active,
    cancelled: !!state.cancelled,
    selector: state.selector || null,
  };
}"""
_PICK_LOCATOR_CANCEL_SCRIPT = """(key) => {
  const state = window[key];
  if (state && typeof state.cancel === "function") state.cancel();
  try { delete window[key]; } catch (_) { window[key] = undefined; }
  return true;
}"""


def _page_internal_global(prefix: str) -> str:
    return f"__cdp_{prefix}_{os.urandom(16).hex()}"


class BrowserBindResult(TypedDict):
    endpoint: str


class ViewportSize(TypedDict):
    width: int
    height: int


class ProxySettings(TypedDict, total=False):
    server: str
    bypass: Optional[str]
    username: Optional[str]
    password: Optional[str]


class HttpCredentials(TypedDict, total=False):
    username: str
    password: str
    origin: Optional[str]
    send: Optional[Literal["always", "unauthorized"]]


class Cookie(TypedDict, total=False):
    name: str
    value: str
    domain: str
    path: str
    expires: float
    httpOnly: bool
    secure: bool
    sameSite: Literal["Lax", "None", "Strict"]
    partitionKey: Optional[str]


class StorageStateCookie(TypedDict, total=False):
    name: str
    value: str
    domain: str
    path: str
    expires: float
    httpOnly: bool
    secure: bool
    sameSite: Literal["Lax", "None", "Strict"]
    partitionKey: Optional[str]


class StorageState(TypedDict, total=False):
    cookies: List[StorageStateCookie]
    origins: List[dict[str, Any]]


class FilePayload(TypedDict):
    name: str
    mimeType: str
    buffer: bytes


class FormData:
    def __init__(self) -> None:
        self._fields: list[tuple[str, Any]] = []

    def append(self, name: str, value: Union[str, float, bool, Path, FilePayload]) -> "FormData":
        self._fields.append((name, value))
        return self

    def set(self, name: str, value: Union[str, float, bool, Path, FilePayload]) -> "FormData":
        self._fields = [pair for pair in self._fields if pair[0] != name]
        return self.append(name, value)


class FloatRect(TypedDict):
    x: float
    y: float
    width: float
    height: float


class Position(TypedDict):
    x: float
    y: float


class Geolocation(TypedDict, total=False):
    latitude: float
    longitude: float
    accuracy: Optional[float]


class PdfMargins(TypedDict, total=False):
    top: Optional[Union[str, float]]
    right: Optional[Union[str, float]]
    bottom: Optional[Union[str, float]]
    left: Optional[Union[str, float]]


class ResourceTiming(TypedDict):
    startTime: float
    domainLookupStart: float
    domainLookupEnd: float
    connectStart: float
    secureConnectionStart: float
    connectEnd: float
    requestStart: float
    responseStart: float
    responseEnd: float


class SourceLocation(TypedDict):
    url: str
    line: int
    column: int
    lineNumber: int
    columnNumber: int


class WebStorageItem(TypedDict):
    name: str
    value: str


class WebErrorLocation(TypedDict):
    url: str
    line: int
    column: int


class DebuggerLocation(TypedDict, total=False):
    file: str
    line: Optional[int]
    column: Optional[int]


class DebuggerPausedDetails(TypedDict):
    location: DebuggerLocation
    title: str


for _typed_dict in (
    BrowserBindResult,
    ViewportSize,
    ProxySettings,
    HttpCredentials,
    Cookie,
    StorageStateCookie,
    StorageState,
    FilePayload,
    FloatRect,
    Position,
    Geolocation,
    PdfMargins,
    ResourceTiming,
    SourceLocation,
    WebStorageItem,
    WebErrorLocation,
    DebuggerLocation,
    DebuggerPausedDetails,
):
    _typed_dict.__annotations__ = get_type_hints(_typed_dict)


_SERVICE_WORKERS_BLOCK_SCRIPT = """
void function() {
  let container;
  try {
    container = navigator.serviceWorker;
  } catch {
    return;
  }
  if (!container) return;
  const pending = function() { return new Promise(() => {}); };
  const noRegistrations = function() { return Promise.resolve([]); };
  const noRegistration = function() { return Promise.resolve(undefined); };
  const define = function(target, name, descriptor) {
    if (!target) return;
    try {
      Object.defineProperty(target, name, Object.assign({ configurable: true }, descriptor));
    } catch (error) {
      if ('value' in descriptor) {
        try { target[name] = descriptor.value; } catch (ignored) {}
      }
    }
  };
  const patch = function(target) {
    define(target, 'register', { enumerable: false, writable: true, value: pending });
    define(target, 'getRegistrations', { enumerable: false, writable: true, value: noRegistrations });
    define(target, 'getRegistration', { enumerable: false, writable: true, value: noRegistration });
    define(target, 'ready', { enumerable: false, get: pending });
    define(target, 'controller', { enumerable: false, get: () => null });
  };
  patch(container);
  patch(Object.getPrototypeOf(container));
}();
"""
_CLOCK_SHIM_SCRIPT_TEMPLATE = r"""
void function() {
  const controlName = __RW_CLOCK_CONTROL_NAME__;
  if (Object.prototype.hasOwnProperty.call(window, controlName)) return;
  const OriginalDate = Date;
  const OriginalIntl = window.Intl;
  const originalSetTimeout = setTimeout.bind(window);
  const originalClearTimeout = clearTimeout.bind(window);
  const originalSetInterval = setInterval.bind(window);
  const originalClearInterval = clearInterval.bind(window);
  const originalPerformanceNow = window.performance && typeof window.performance.now === 'function'
    ? window.performance.now.bind(window.performance)
    : () => 0;
  const state = {
    installed: false,
    paused: false,
    offset: 0,
    virtualNow: OriginalDate.now(),
    fixedTime: null,
    performanceOrigin: OriginalDate.now() - originalPerformanceNow(),
    performanceNowValue: originalPerformanceNow(),
    performanceRealBase: OriginalDate.now(),
    nextId: 1000000000000,
    timers: new Map(),
  };
  const now = () => {
    if (state.fixedTime != null) return state.fixedTime;
    if (state.paused) return state.virtualNow;
    return OriginalDate.now() + state.offset;
  };
  const performanceNow = () => {
    const value = state.paused
      ? state.performanceNowValue
      : state.performanceNowValue + (OriginalDate.now() - state.performanceRealBase);
    return Math.max(0, value);
  };
  const performanceTimeOrigin = () => state.performanceOrigin;
  const anchorPerformance = () => {
    state.performanceNowValue = performanceNow();
    state.performanceRealBase = OriginalDate.now();
  };
  const setPerformanceNow = value => {
    state.performanceNowValue = Math.max(0, Number(value) || 0);
    state.performanceRealBase = OriginalDate.now();
  };
  const moveVirtualNow = value => {
    const target = Number(value);
    const delta = target - state.virtualNow;
    state.virtualNow = target;
    if (state.paused && Number.isFinite(delta)) {
      state.performanceNowValue = Math.max(0, state.performanceNowValue + delta);
    }
  };
  const eventTimestamps = new WeakMap();
  const stampEvent = event => {
    if (event && typeof event === 'object' && !eventTimestamps.has(event)) {
      eventTimestamps.set(event, performanceNow());
    }
    return event;
  };
  const clearNative = timer => {
    if (!timer || timer.nativeId == null) return;
    if (timer.interval) originalClearInterval(timer.nativeId);
    else originalClearTimeout(timer.nativeId);
    timer.nativeId = null;
  };
  const clearScheduled = id => {
    const timer = state.timers.get(Number(id));
    if (timer) clearNative(timer);
    state.timers.delete(Number(id));
  };
  const fireTimer = timer => {
    if (!state.timers.has(timer.id)) return;
    if (!timer.interval) state.timers.delete(timer.id);
    try {
      if (typeof timer.callback === 'function' && timer.kind === 'raf') timer.callback(performanceNow());
      else if (typeof timer.callback === 'function' && timer.kind === 'idle') {
        timer.callback({ didTimeout: false, timeRemaining: () => 0 });
      } else if (typeof timer.callback === 'function') timer.callback(...timer.args);
      else Function(String(timer.callback))();
    } finally {
      if (timer.interval && state.timers.has(timer.id)) {
        timer.due = now() + timer.delay;
        armTimer(timer);
      }
    }
  };
  const armTimer = timer => {
    clearNative(timer);
    if (state.paused) return;
    const delay = Math.max(0, timer.due - now());
    timer.nativeId = timer.interval
      ? originalSetInterval(() => fireTimer(timer), Math.max(timer.delay, 0))
      : originalSetTimeout(() => fireTimer(timer), delay);
  };
  const schedule = (callback, delay, args, interval, kind) => {
    const id = state.nextId++;
    const timer = {
      id,
      callback,
      args,
      interval,
      kind,
      delay: Math.max(Number(delay) || 0, 0),
      due: now() + Math.max(Number(delay) || 0, 0),
      nativeId: null,
    };
    state.timers.set(id, timer);
    armTimer(timer);
    return id;
  };
  const NativeDate = function(...args) {
    if (!(this instanceof NativeDate)) return new OriginalDate(now()).toString();
    if (args.length === 0) return new OriginalDate(now());
    return new OriginalDate(...args);
  };
  Object.setPrototypeOf(NativeDate, OriginalDate);
  NativeDate.prototype = OriginalDate.prototype;
  try { Object.defineProperty(NativeDate, 'name', { configurable: true, value: 'ClockDate' }); } catch (_) {}
  try { Object.defineProperty(NativeDate, 'length', { configurable: true, value: 7 }); } catch (_) {}
  NativeDate.now = () => Math.floor(now());
  NativeDate.parse = OriginalDate.parse;
  NativeDate.UTC = OriginalDate.UTC;
  Object.defineProperty(NativeDate, 'isFake', {
    configurable: true,
    enumerable: true,
    writable: true,
    value: true,
  });
  Object.defineProperty(NativeDate, 'toString', {
    configurable: true,
    enumerable: true,
    writable: true,
    value: (0, function() { return 'function Date() { [native code] }'; }),
  });
  Object.defineProperty(window, 'Date', { configurable: true, writable: true, value: NativeDate });
  const createClockIntl = () => {
    if (!OriginalIntl || !OriginalIntl.DateTimeFormat) return OriginalIntl;
    const ClockIntl = {};
    for (const key of Object.getOwnPropertyNames(OriginalIntl)) {
      try { ClockIntl[key] = OriginalIntl[key]; } catch (_) {}
    }
    ClockIntl.DateTimeFormat = function(...args) {
      const formatter = new OriginalIntl.DateTimeFormat(...args);
      const dateArg = date => date || now();
      const patched = {
        resolvedOptions: formatter.resolvedOptions.bind(formatter),
        format: date => formatter.format(dateArg(date)),
        formatToParts: date => formatter.formatToParts(dateArg(date)),
      };
      if (typeof formatter.formatRange === 'function') {
        patched.formatRange = formatter.formatRange.bind(formatter);
      }
      if (typeof formatter.formatRangeToParts === 'function') {
        patched.formatRangeToParts = formatter.formatRangeToParts.bind(formatter);
      }
      return patched;
    };
    ClockIntl.DateTimeFormat.prototype = Object.create(OriginalIntl.DateTimeFormat.prototype);
    ClockIntl.DateTimeFormat.supportedLocalesOf = OriginalIntl.DateTimeFormat.supportedLocalesOf;
    return ClockIntl;
  };
  if (OriginalIntl) {
    try {
      Object.defineProperty(window, 'Intl', { configurable: true, writable: true, value: createClockIntl() });
    } catch (_) {
      try { window.Intl = createClockIntl(); } catch (ignored) {}
    }
  }
  if (window.AbortSignal && window.AbortController) {
    try {
      Object.defineProperty(window.AbortSignal, 'timeout', {
        configurable: true,
        writable: true,
        value: ms => {
          const controller = new AbortController();
          schedule(() => {
            controller.abort(new DOMException('signal timed out', 'TimeoutError'));
          }, Number(ms) || 0, [], false);
          return controller.signal;
        },
      });
    } catch (_) {}
  }
  window.setTimeout = (callback, delay, ...args) => schedule(callback, delay, args, false);
  window.clearTimeout = id => clearScheduled(id);
  window.setInterval = (callback, delay, ...args) => schedule(callback, delay, args, true);
  window.clearInterval = id => clearScheduled(id);
  window.requestAnimationFrame = callback => schedule(callback, 16, [], false, 'raf');
  window.cancelAnimationFrame = id => clearScheduled(id);
  window.requestIdleCallback = (callback, options = {}) => {
    const timeout = options && options.timeout != null ? Number(options.timeout) : 0;
    return schedule(callback, timeout, [], false, 'idle');
  };
  window.cancelIdleCallback = id => clearScheduled(id);
  if (window.performance) {
    try {
      const originalGetEntriesByName = typeof window.performance.getEntriesByName === 'function'
        ? window.performance.getEntriesByName.bind(window.performance)
        : null;
      const originalGetEntriesByType = typeof window.performance.getEntriesByType === 'function'
        ? window.performance.getEntriesByType.bind(window.performance)
        : null;
      const originalClearMarks = typeof window.performance.clearMarks === 'function'
        ? window.performance.clearMarks.bind(window.performance)
        : null;
      const makeEntry = (name, type, duration) => ({
        name: String(name),
        entryType: type,
        startTime: 0,
        duration,
        detail: null,
        toJSON() {
          return JSON.stringify({
            name: this.name,
            entryType: this.entryType,
            startTime: this.startTime,
            duration: this.duration,
          });
        },
      });
      const makeMark = name => makeEntry(name, 'mark', 0);
      const makeMeasure = name => makeEntry(name, 'measure', 50);
      Object.defineProperty(window.performance, 'now', {
        configurable: true,
        value: () => performanceNow(),
      });
      Object.defineProperty(window.performance, 'timeOrigin', {
        configurable: true,
        get: () => performanceTimeOrigin(),
      });
      Object.defineProperty(window.performance, 'mark', {
        configurable: true,
        value: name => makeMark(name),
      });
      Object.defineProperty(window.performance, 'measure', {
        configurable: true,
        value: name => makeMeasure(name),
      });
      if (originalGetEntriesByName) {
        Object.defineProperty(window.performance, 'getEntriesByName', {
          configurable: true,
          value: (name, type) => {
            if (type === 'mark' || type === 'measure') return [];
            const entries = originalGetEntriesByName(name, type);
            return type == null ? entries.filter(entry => entry.entryType !== 'mark' && entry.entryType !== 'measure') : entries;
          },
        });
      }
      if (originalGetEntriesByType) {
        Object.defineProperty(window.performance, 'getEntriesByType', {
          configurable: true,
          value: type => type === 'mark' || type === 'measure' ? [] : originalGetEntriesByType(type),
        });
      }
      if (originalClearMarks) {
        Object.defineProperty(window.performance, 'clearMarks', {
          configurable: true,
          value: name => originalClearMarks(name),
        });
      }
    } catch (_) {}
  }
  const patchEventConstructor = name => {
    const OriginalConstructor = window[name];
    if (typeof OriginalConstructor !== 'function') return;
    const ClockEventConstructor = function(...args) {
      if (!new.target) return Reflect.apply(OriginalConstructor, this, args);
      return stampEvent(Reflect.construct(OriginalConstructor, args, new.target));
    };
    try { Object.defineProperty(ClockEventConstructor, 'name', { configurable: true, value: OriginalConstructor.name }); } catch (_) {}
    try { Object.setPrototypeOf(ClockEventConstructor, OriginalConstructor); } catch (_) {}
    ClockEventConstructor.prototype = OriginalConstructor.prototype;
    try {
      Object.defineProperty(window, name, {
        configurable: true,
        writable: true,
        value: ClockEventConstructor,
      });
    } catch (_) {}
  };
  if (window.Event && window.Event.prototype) {
    try {
      Object.defineProperty(window.Event.prototype, 'timeStamp', {
        configurable: true,
        get() {
          return stampEvent(this) && eventTimestamps.get(this);
        },
      });
    } catch (_) {}
  }
  [
    'Event',
    'CustomEvent',
    'UIEvent',
    'MouseEvent',
    'PointerEvent',
    'KeyboardEvent',
    'InputEvent',
    'FocusEvent',
    'DragEvent',
    'WheelEvent',
    'CompositionEvent',
    'ClipboardEvent',
    'SubmitEvent',
    'ProgressEvent',
    'ErrorEvent',
    'MessageEvent',
    'HashChangeEvent',
    'PopStateEvent',
    'StorageEvent',
    'AnimationEvent',
    'TransitionEvent',
    'BeforeUnloadEvent',
  ].forEach(patchEventConstructor);
  const pauseAt = value => {
    state.fixedTime = null;
    state.virtualNow = Number(value);
    setPerformanceNow(state.virtualNow - state.performanceOrigin);
    state.paused = true;
    for (const timer of state.timers.values()) clearNative(timer);
  };
  const resume = () => {
    if (!state.paused) return;
    state.paused = false;
    state.offset = state.virtualNow - OriginalDate.now();
    state.performanceRealBase = OriginalDate.now();
    for (const timer of state.timers.values()) armTimer(timer);
  };
  const prepareManualAdvance = () => {
    const wasPaused = state.paused;
    anchorPerformance();
    state.virtualNow = now();
    state.fixedTime = null;
    state.paused = true;
    for (const timer of state.timers.values()) clearNative(timer);
    return wasPaused;
  };
  const finishManualAdvance = (wasPaused, target) => {
    moveVirtualNow(target);
    if (!wasPaused) resume();
  };
  const runTo = target => {
    let guard = 0;
    while (guard++ < 10000) {
      let next = null;
      for (const timer of state.timers.values()) {
      if (timer.due <= target && (!next || timer.due < next.due)) next = timer;
      }
      if (!next) break;
      moveVirtualNow(next.due);
      fireTimer(next);
    }
  };
  const advance = ticks => {
    const wasPaused = prepareManualAdvance();
    const target = state.virtualNow + Math.max(Number(ticks) || 0, 0);
    runTo(target);
    finishManualAdvance(wasPaused, target);
  };
  const fastForward = ticks => {
    const wasPaused = prepareManualAdvance();
    const target = state.virtualNow + Math.max(Number(ticks) || 0, 0);
    for (const timer of state.timers.values()) {
      if (target > timer.due) timer.due = target;
    }
    runTo(target);
    finishManualAdvance(wasPaused, target);
  };
  const control = (method, value) => {
    if (method === 'install') {
      state.installed = true;
      state.fixedTime = null;
      state.paused = false;
      if (value == null) {
        state.offset = 0;
        state.virtualNow = OriginalDate.now();
      } else {
        state.virtualNow = Number(value);
        state.offset = state.virtualNow - OriginalDate.now();
      }
      state.performanceOrigin = state.virtualNow;
      setPerformanceNow(0);
      return true;
    }
    if (method === 'setSystemTime') {
      state.installed = true;
      state.fixedTime = null;
      anchorPerformance();
      state.virtualNow = Number(value);
      if (state.paused) return true;
      state.offset = state.virtualNow - OriginalDate.now();
      return true;
    }
    if (method === 'setFixedTime') {
      state.installed = true;
      anchorPerformance();
      state.fixedTime = Number(value);
      return true;
    }
    if (method === 'pauseAt') {
      state.installed = true;
      pauseAt(value);
      return true;
    }
    if (method === 'resume') {
      resume();
      return true;
    }
    if (method === 'advance') {
      advance(value);
      return true;
    }
    if (method === 'fastForward') {
      fastForward(value);
      return true;
    }
    return false;
  };
  Object.defineProperty(window, controlName, {
    configurable: true,
    enumerable: false,
    writable: true,
    value: control,
  });
}();
"""


def _clock_shim_script(control_name: str) -> str:
    return _CLOCK_SHIM_SCRIPT_TEMPLATE.replace("__RW_CLOCK_CONTROL_NAME__", json.dumps(control_name))


class Error(RuntimeError):
    """Base Rustwright error, matching Playwright's public exception shape."""

    @property
    def message(self) -> str:
        return str(getattr(self, "_message", str(self)))

    @message.setter
    def message(self, value: Any) -> None:
        self._message = str(value)

    @property
    def name(self) -> str:
        return str(getattr(self, "_name", "Error"))

    @name.setter
    def name(self, value: Any) -> None:
        self._name = str(value)

    @property
    def stack(self) -> str:
        return str(getattr(self, "_stack", ""))

    @stack.setter
    def stack(self, value: Any) -> None:
        self._stack = str(value)

    @property
    def kind(self) -> Optional[str]:
        return getattr(self, "_rustwright_failure_kind", None)

    @property
    def phase(self) -> Optional[str]:
        return getattr(self, "_rustwright_failure_phase", None)

    @property
    def target_kind(self) -> Optional[str]:
        return getattr(self, "_rustwright_failure_target_kind", None)

    @property
    def command_written(self) -> Optional[str]:
        return getattr(self, "_rustwright_failure_command_written", None)

    @property
    def retryable(self) -> Optional[bool]:
        return getattr(self, "_rustwright_failure_retryable", None)


class TimeoutError(Error):
    """Raised when a browser operation exceeds its timeout."""

    _name = "TimeoutError"


class TargetClosedError(Error):
    """Raised when an operation targets a closed page, context, or browser."""


class _PopupClosedDuringSetup(TargetClosedError):
    """The popup disappeared before its context could publish it."""


class UnknownOutcomeError(Error):
    """Raised when an input command outcome is unknown and replay may duplicate it."""


_TARGET_CLOSED_MESSAGE = "Target page, context or browser has been closed"
_PAGE_CRASHED_MESSAGE = "Page crashed"
_DISCONNECTED_MESSAGE = "target or browser is closed"
_JAVASCRIPT_WIRE_MARKER = "__rustwright_javascript__:"
_FAILURE_WIRE_MARKER = "__rustwright_failure__:"
_ACTION_TIMEOUT_WIRE_MARKER = "__rustwright_action_timeout__:"
_TIMEOUT_WIRE_MARKER = "__rustwright_timeout__:"
_TARGET_CLOSED_WIRE_MARKER = "__rustwright_target_closed__:"
_PAGE_CRASHED_WIRE_MARKER = "__rustwright_page_crashed__:"
_DISCONNECTED_WIRE_MARKER = "__rustwright_disconnected__:"
_WIRE_ERROR_KIND_ATTRIBUTE = "_rustwright_error_kind"
_WIRE_ERROR_PAYLOAD_ATTRIBUTE = "_rustwright_error_payload"
_TARGET_CLOSED_KINDS = frozenset({"page", "context", "browser", "target"})
_FAILURE_PHASES = frozenset({"resolve", "dispatch", "settle"})
_FAILURE_TARGET_KINDS = frozenset({"element", "frame", "page", "context", "browser", "target"})
_COMMAND_WRITTEN_VALUES = frozenset({"no", "yes", "indeterminate"})
_COMMON_FAILURE_KEYS = frozenset({"phase", "target_kind", "command_written", "retryable"})
_UNKNOWN_OUTCOME_MESSAGE = (
    "input command may have reached the browser, but its outcome is unknown; "
    "retrying may repeat the action"
)


def _annotate_wire_error(error: Error, marker_kind: str, payload: dict[str, Any]) -> Error:
    setattr(error, _WIRE_ERROR_KIND_ATTRIBUTE, marker_kind)
    setattr(error, _WIRE_ERROR_PAYLOAD_ATTRIBUTE, dict(payload))
    failure_kind = payload.get("kind") if marker_kind == "failure" else marker_kind
    setattr(error, "_rustwright_failure_kind", failure_kind)
    setattr(error, "_rustwright_failure_phase", payload.get("phase"))
    setattr(error, "_rustwright_failure_target_kind", payload.get("target_kind"))
    setattr(error, "_rustwright_failure_command_written", payload.get("command_written"))
    setattr(error, "_rustwright_failure_retryable", payload.get("retryable"))
    return error


def _copy_wire_error_metadata(source: Error, target: Error) -> Error:
    if log := getattr(source, "_rustwright_wait_log", None):
        target._rustwright_wait_log = log
    kind = getattr(source, _WIRE_ERROR_KIND_ATTRIBUTE, None)
    payload = getattr(source, _WIRE_ERROR_PAYLOAD_ATTRIBUTE, None)
    if isinstance(kind, str) and isinstance(payload, dict):
        return _annotate_wire_error(target, kind, payload)
    return target


def _valid_common_failure_fields(payload: dict[str, Any]) -> bool:
    phase = payload["phase"]
    target_kind = payload["target_kind"]
    command_written = payload["command_written"]
    retryable = payload["retryable"]
    return (
        (phase is None or (type(phase) is str and phase in _FAILURE_PHASES))
        and (
            target_kind is None
            or (type(target_kind) is str and target_kind in _FAILURE_TARGET_KINDS)
        )
        and (
            command_written is None
            or (
                type(command_written) is str
                and command_written in _COMMAND_WRITTEN_VALUES
            )
        )
        and (type(retryable) is bool or retryable is None)
        and not (command_written == "indeterminate" and retryable is not False)
    )


def _common_profile(payload: dict[str, Any]) -> tuple[Any, Any, Any, Any]:
    return (
        payload["phase"],
        payload["target_kind"],
        payload["command_written"],
        payload["retryable"],
    )


def _decode_wire_error(message: str) -> Optional[Error]:
    if message.startswith("__rustwright_navigation__:"):
        marker = "__rustwright_navigation__:"
        marker_kind = "navigation"
    elif message.startswith(_JAVASCRIPT_WIRE_MARKER):
        marker = _JAVASCRIPT_WIRE_MARKER
        marker_kind = "javascript"
    elif message.startswith("__rustwright_selector__:"):
        marker = "__rustwright_selector__:"
        marker_kind = "selector"
    elif message.startswith("__rustwright_strict__:"):
        marker = "__rustwright_strict__:"
        marker_kind = "strict"
    elif message.startswith(_FAILURE_WIRE_MARKER):
        marker = _FAILURE_WIRE_MARKER
        marker_kind = "failure"
    elif message.startswith(_ACTION_TIMEOUT_WIRE_MARKER):
        marker = _ACTION_TIMEOUT_WIRE_MARKER
        marker_kind = "action_timeout"
    elif message.startswith(_TIMEOUT_WIRE_MARKER):
        marker = _TIMEOUT_WIRE_MARKER
        marker_kind = "timeout"
    elif message.startswith(_TARGET_CLOSED_WIRE_MARKER):
        marker = _TARGET_CLOSED_WIRE_MARKER
        marker_kind = "target_closed"
    elif message.startswith(_PAGE_CRASHED_WIRE_MARKER):
        marker = _PAGE_CRASHED_WIRE_MARKER
        marker_kind = "page_crashed"
    elif message.startswith(_DISCONNECTED_WIRE_MARKER):
        marker = _DISCONNECTED_WIRE_MARKER
        marker_kind = "disconnected"
    else:
        return None

    try:
        payload = json.loads(message[len(marker) :])
    except (TypeError, ValueError, json.JSONDecodeError):
        return None
    if not isinstance(payload, dict):
        return None

    if marker_kind == "navigation":
        kind = payload.get("kind")
        keys = _COMMON_FAILURE_KEYS | ({"kind", "message", "ms"} if kind == "timeout" else {"kind", "message"})
        if kind == "timeout" and (type(payload.get("ms")) is not int or payload["ms"] < 0):
            return None
        if set(payload) != keys or not _valid_common_failure_fields(payload) or type(payload["message"]) is not str:
            return None
        if kind == "target_closed":
            if payload["target_kind"] not in _TARGET_CLOSED_KINDS or _common_profile(payload) != (None, payload["target_kind"], None, False):
                return None
            return _annotate_wire_error(TargetClosedError(payload["message"]), kind, payload)
        if kind not in (None, "timeout") or _common_profile(payload) != (None, None, None, None):
            return None
        cls = TimeoutError if kind == "timeout" else Error
        return _annotate_wire_error(cls(payload["message"]), kind or "failure", payload)
    if marker_kind in {"javascript", "selector", "strict"}:
        if set(payload) != {"message"} or type(payload["message"]) is not str:
            return None
        message = payload["message"]
        return _annotate_wire_error(Error(message), marker_kind, payload)
    if marker_kind == "failure":
        if set(payload) != _COMMON_FAILURE_KEYS | {"kind", "message"}:
            return None
        kind = payload["kind"]
        if (
            (kind is not None and (type(kind) is not str or kind not in {"actionability", "unknown_outcome"}))
            or type(payload["message"]) is not str
            or not _valid_common_failure_fields(payload)
        ):
            return None
        profile = _common_profile(payload)
        if payload["kind"] == "actionability":
            if profile != ("resolve", "element", "no", True) or payload["message"] not in {
                "actionability check failed: element is not visible",
                "actionability check failed: element did not become stable",
                "actionability check failed: element is not receiving pointer events",
                "actionability check failed: element is disabled",
                "actionability check failed: element was detached while waiting for actionability",
            }:
                return None
            error: Error = Error(payload["message"])
        elif payload["kind"] == "unknown_outcome":
            if profile != ("dispatch", "page", "indeterminate", False):
                return None
            if payload["message"] != _UNKNOWN_OUTCOME_MESSAGE:
                return None
            error = UnknownOutcomeError(payload["message"])
        else:
            if profile not in {
                ("dispatch", "page", "no", True),
                ("dispatch", "page", "no", False),
                ("dispatch", "page", "no", None),
                ("settle", "page", "yes", True),
                ("settle", "page", "yes", False),
                ("settle", "page", "yes", None),
            }:
                return None
            error = (
                TargetClosedError(payload["message"])
                if _is_target_closed_message(payload["message"])
                else Error(payload["message"])
            )
    elif marker_kind == "action_timeout":
        if set(payload) != _COMMON_FAILURE_KEYS | {
            "state",
            "action",
            "last_info_json",
            "last_info_key",
        }:
            return None
        if (
            type(payload["state"]) is not str
            or type(payload["action"]) is not str
            or type(payload["last_info_json"]) is not str
            or (payload["last_info_key"] is not None and type(payload["last_info_key"]) is not str)
            or not _valid_common_failure_fields(payload)
            or _common_profile(payload)
            not in {
                ("resolve", "element", "no", True),
                ("dispatch", "element", "no", True),
                ("dispatch", "element", None, None),
                ("settle", "element", "yes", False),
            }
        ):
            return None
        try:
            info = _decode_json_result_json(payload["last_info_json"])
        except (TypeError, ValueError, json.JSONDecodeError):
            return None
        info_key = payload["last_info_key"]
        if info_key is not None:
            if not isinstance(info, dict) or info_key not in info:
                return None
            info = info[info_key]
        if payload["state"] in {"pointer", "screenshot"}:
            if not isinstance(info, dict) or set(info) != {"message"} or not isinstance(info["message"], str):
                return None
            return _annotate_wire_error(TimeoutError(info["message"]), marker_kind, payload)
        raw_count = info.get("count") if isinstance(info, dict) else None
        count = raw_count if type(raw_count) is int and raw_count >= 0 else 0
        detail = "no element matched" if count == 0 else f"last state was {dict(sorted(info.items()))}"
        error = TimeoutError(
            f"timed out waiting for locator to be {payload['state']} "
            f"while trying to {payload['action']}; {detail}"
        )
    elif marker_kind == "timeout":
        if set(payload) != _COMMON_FAILURE_KEYS | {"ms"}:
            return None
        if (
            type(payload["ms"]) is not int
            or payload["ms"] < 0
            or not _valid_common_failure_fields(payload)
            or _common_profile(payload)
            not in {
                (None, None, None, None),
                ("dispatch", "page", "no", True),
            }
        ):
            return None
        error = TimeoutError(f"timed out after {payload['ms']} ms")
    elif marker_kind == "target_closed":
        if set(payload) != _COMMON_FAILURE_KEYS | {"kind"}:
            return None
        target = payload.get("kind")
        if (
            type(target) is not str
            or target not in _TARGET_CLOSED_KINDS
            or not _valid_common_failure_fields(payload)
            or _common_profile(payload)
            not in {
                (None, target, None, False),
                ("dispatch", "page", "no", False),
                ("settle", "page", "yes", False),
            }
        ):
            return None
        error = TargetClosedError(_TARGET_CLOSED_MESSAGE)
    else:
        if set(payload) != _COMMON_FAILURE_KEYS or not _valid_common_failure_fields(payload):
            return None
        static_target = "page" if marker_kind == "page_crashed" else "browser"
        if _common_profile(payload) not in {
            (None, static_target, None, False),
            ("dispatch", "page", "no", False),
            ("settle", "page", "yes", False),
        }:
            return None
        error = Error(_PAGE_CRASHED_MESSAGE if marker_kind == "page_crashed" else _DISCONNECTED_MESSAGE)
    return _annotate_wire_error(error, marker_kind, payload)


def _is_target_closed_message(message: str) -> bool:
    # Legacy prose fallback for native and shim paths that do not emit a wire marker yet.
    return _TARGET_CLOSED_MESSAGE in message or any(
        fragment in message
        for fragment in (
            "Target closed",
            "Session closed",
            "Session with given id not found",
            "Browser has been closed",
            "No target found for targetId",
            "No target with given id found",
        )
    )


def _translate_error(exc: Exception) -> Error:
    message = str(exc)
    wire_error = _decode_wire_error(message)
    if wire_error is not None:
        if isinstance(wire_error, TargetClosedError) and (reason := getattr(exc, "_rustwright_close_reason", None)):
            return _copy_wire_error_metadata(wire_error, TargetClosedError(f"{wire_error}: {reason}"))
        if isinstance(wire_error, TimeoutError) and (log := getattr(exc, "_rustwright_wait_log", None)):
            ms = wire_error._rustwright_error_payload["ms"]
            wire_error = _copy_wire_error_metadata(wire_error, TimeoutError(f"Timeout {ms}ms exceeded.{log}"))
            wire_error._rustwright_wait_log = log
        return wire_error
    if _is_target_closed_message(message):
        return TargetClosedError(message)
    # Legacy prose fallback for unconverted timeout producers.
    if "timed out" in message:
        return TimeoutError(message)
    return Error(message)


def _check_action_cancelled() -> None:
    cancellation = _ACTION_CANCELLATION.get()
    if cancellation is not None and cancellation.is_cancelled():
        raise Error("Action was cancelled")


def _action_cancel_kwargs() -> dict[str, Any]:
    cancellation = _ACTION_CANCELLATION.get()
    return {} if cancellation is None else {"cancel": cancellation}


def _call_action(fn, *args, **kwargs):
    """Commit a Python-managed dispatch and let its required cleanup finish."""
    cancellation = _ACTION_CANCELLATION.get()
    if cancellation is None:
        return fn(*args, **kwargs)
    # The Rust gate arbitrates cancellation atomically. Nested calls and cleanup
    # must not observe cancellation after that gate has admitted the dispatch.
    context = _ACTION_CANCELLATION.set(None)
    try:
        return _call(cancellation.run_committed, fn, args, kwargs)
    finally:
        _ACTION_CANCELLATION.reset(context)


def _internal_calls(method):
    @functools.wraps(method)
    def run(*args, **kwargs):
        previous = _rustwright._internal_calls(True)
        try:
            return method(*args, **kwargs)
        finally:
            _rustwright._internal_calls(previous)
    return run


def _call(fn, *args, **kwargs):
    _check_action_cancelled()
    try:
        return fn(*args, **kwargs)
    except HandlerError as exc:
        raise exc.error from None
    except (RuntimeError, ValueError) as exc:
        if getattr(exc, "_rustwright_listener_error", False):
            raise
        raise _translate_error(exc) from None


def _call_native_key(method: str, key: str, fn, *args, **kwargs):
    try:
        return _call_with_method_prefix(method, fn, *args, **kwargs)
    except Error as exc:
        message = str(exc).removeprefix(f"{method}: ")
        unsupported = re.fullmatch(r"unsupported key(?: modifier)?: (.*)", message)
        if unsupported is not None or message == "key must not be empty":
            unknown = unsupported.group(1) if unsupported is not None else key
            raise Error(
                f"{method}: Unknown key: {json.dumps(unknown, ensure_ascii=False)}"
            ) from None
        raise


def _call_with_method_prefix(method: Optional[str], fn, *args, **kwargs):
    if not method:
        return _call(fn, *args, **kwargs)
    try:
        return _call(fn, *args, **kwargs)
    except Error as exc:
        message = str(exc)
        javascript = getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None) == "javascript"
        if not javascript and message.startswith(f"{method}:"):
            raise
        if not javascript and method.startswith(("Page.", "Frame.", "ElementHandle.")):
            message = message.removeprefix(f"Locator.{method.split('.')[-1]}: ")
        if javascript:
            error_type = Error
        elif isinstance(exc, TargetClosedError):
            error_type = TargetClosedError
        elif isinstance(exc, UnknownOutcomeError):
            error_type = UnknownOutcomeError
        else:
            error_type = TimeoutError if isinstance(exc, TimeoutError) else Error
        raise _copy_wire_error_metadata(exc, error_type(f"{method}: {message}")) from None


def _call_wait_with_playwright_timeout(method: str, fn, *args, **kwargs):
    try:
        return _call(fn, *args, **kwargs)
    except TimeoutError as exc:
        message = str(exc)
        kind = getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None)
        payload = getattr(exc, _WIRE_ERROR_PAYLOAD_ATTRIBUTE, None)
        if kind == "timeout" and getattr(exc, "_rustwright_wait_log", None):
            raise _copy_wire_error_metadata(exc, TimeoutError(f"{method}: {message}")) from None
        if kind == "timeout" and isinstance(payload, dict) and type(payload.get("ms")) is int:
            error = TimeoutError(f"{method}: Timeout {payload['ms']}ms exceeded.")
            raise _copy_wire_error_metadata(exc, error) from None
        if message.startswith(f"{method}:"):
            raise
        raise TimeoutError(f"{method}: {message}") from None
    except Error as exc:
        if (
            method.endswith((".wait_for_selector", ".wait_for", ".wait_for_element_state"))
            and not str(exc).startswith(f"{method}:")
        ):
            raise _copy_wire_error_metadata(exc, type(exc)(f"{method}: {exc}")) from None
        raise


def _cdp_cleanup(errors: list[BaseException], operation: Callable[..., Any], *args: Any, **kwargs: Any) -> None:
    try:
        operation(*args, **kwargs)
    except BaseException as exc:
        errors.append(exc)


def _abort_owned_requests(owner: "BrowserContext | Page", reason: Optional[str]) -> Optional[str]:
    # A request can occupy the only worker available for HAR export or cleanup.
    with owner._rustwright_sync_close_condition:
        if owner._closed_reason is None:
            owner._closed_reason = reason
        reason = owner._closed_reason
    owner.request._abort_requests(reason)
    return reason


def _is_ignorable_close_error(error: Error) -> bool:
    # Structured wire kinds first: a close racing owner or transport loss is
    # benign, while a genuine close timeout must still surface.
    if getattr(error, _WIRE_ERROR_KIND_ATTRIBUTE, None) in (
        "disconnected",
        "target_closed",
        "page_crashed",
    ):
        return True
    # Legacy cleanup-only prose emitted by unconverted CDP/session close paths.
    message = str(error)
    return any(
        fragment in message
        for fragment in (
            "CDP websocket is closed",
            "Target closed",
            "Session closed",
            "Browser has been closed",
            "No target found for targetId",
            "No target with given id found",
        )
    )

@dataclass(frozen=True)
class _CloseErrorSnapshot:
    """Immutable close failure data used to construct caller-local errors."""

    error_type: Type[BaseException]
    message: str
    wire_kind: Optional[str] = None
    wire_payload_json: Optional[str] = None
    failure_kind: Optional[str] = None
    failure_phase: Optional[str] = None
    failure_target_kind: Optional[str] = None
    failure_command_written: Optional[str] = None
    failure_retryable: Optional[bool] = None
    cause: Optional["_CloseErrorSnapshot"] = None

    @classmethod
    def from_exception(
        cls,
        error: BaseException,
        *,
        _depth: int = 0,
    ) -> "_CloseErrorSnapshot":
        wire_kind = getattr(error, _WIRE_ERROR_KIND_ATTRIBUTE, None)
        wire_payload = getattr(error, _WIRE_ERROR_PAYLOAD_ATTRIBUTE, None)
        try:
            wire_payload_json = (
                json.dumps(wire_payload, sort_keys=True, separators=(",", ":"))
                if isinstance(wire_kind, str) and isinstance(wire_payload, dict)
                else None
            )
        except (TypeError, ValueError):
            wire_payload_json = None
        cause = None
        if _depth < 4 and isinstance(error.__cause__, BaseException) and error.__cause__ is not error:
            cause = cls.from_exception(error.__cause__, _depth=_depth + 1)
        return cls(
            error_type=type(error),
            message=str(error),
            wire_kind=wire_kind if isinstance(wire_kind, str) else None,
            wire_payload_json=wire_payload_json,
            failure_kind=getattr(error, "_rustwright_failure_kind", None),
            failure_phase=getattr(error, "_rustwright_failure_phase", None),
            failure_target_kind=getattr(error, "_rustwright_failure_target_kind", None),
            failure_command_written=getattr(error, "_rustwright_failure_command_written", None),
            failure_retryable=getattr(error, "_rustwright_failure_retryable", None),
            cause=cause,
        )

    def instantiate(self) -> BaseException:
        try:
            error = self.error_type(self.message)
        except Exception:
            error = Error(self.message)
        if isinstance(error, Error):
            if self.wire_kind is not None and self.wire_payload_json is not None:
                try:
                    _annotate_wire_error(error, self.wire_kind, json.loads(self.wire_payload_json))
                except (TypeError, ValueError):
                    pass
            for name, value in (
                ("_rustwright_failure_kind", self.failure_kind),
                ("_rustwright_failure_phase", self.failure_phase),
                ("_rustwright_failure_target_kind", self.failure_target_kind),
                ("_rustwright_failure_command_written", self.failure_command_written),
                ("_rustwright_failure_retryable", self.failure_retryable),
            ):
                if value is not None:
                    setattr(error, name, value)
        return error


@dataclass(frozen=True)
class _CloseAttemptOutcome:
    generation: int
    error: Optional[_CloseErrorSnapshot] = None


def _raise_close_error(snapshot: _CloseErrorSnapshot) -> None:
    error = snapshot.instantiate()
    cause = snapshot.cause.instantiate() if snapshot.cause is not None else snapshot.instantiate()
    raise error from cause


def _is_context_cleanup_complete(context: Any) -> bool:
    return all(
        bool(getattr(context, name, False))
        for name in (
            "_rustwright_sync_close_har_written",
            "_rustwright_sync_close_default_context_cleaned",
            "_rustwright_sync_close_pages_closed",
            "_rustwright_sync_close_request_disposed",
        )
    )


def _update_sync_cleanup_complete(context: Any) -> None:
    context._rustwright_sync_close_cleanup_complete = _is_context_cleanup_complete(context)


def _is_page_cleanup_complete(page: Any) -> bool:
    return all(
        bool(getattr(page, name, False))
        for name in (
            "_rustwright_sync_close_sessions_closed",
            "_rustwright_sync_close_default_context_cleaned",
            "_rustwright_sync_close_context_removed",
            "_rustwright_sync_close_close_event_emitted",
            "_rustwright_sync_close_memory_released",
            "_rustwright_sync_close_owned_context_closed",
        )
    )

def _update_page_cleanup_complete(page: Any) -> None:
    page._rustwright_sync_close_cleanup_complete = _is_page_cleanup_complete(page)

_CLOSE_WAIT_FALLBACK_MS = 30_000.0


def _sync_close_wait_deadline() -> float:
    return time.monotonic() + _CLOSE_WAIT_FALLBACK_MS / 1000


def _raise_close_wait_timeout(method: str) -> None:
    raise TimeoutError(f"{method}: timed out waiting for concurrent close to finish")


def _clean_options(options: Dict[str, Any]) -> Dict[str, Any]:
    return {key: value for key, value in options.items() if value is not None}


def _normalize_proxy_option(proxy: Any, *, method: str) -> Optional[dict[str, str]]:
    if isinstance(proxy, list):
        raise Error(f"{method}: proxy.server: expected string, got undefined")
    normalized = _normalize_api_proxy_option(proxy, method=method)
    if normalized is None:
        return None
    scheme, host, port, user, password = _call_with_method_prefix(method, _rustwright._proxy_parts, normalized["server"])
    normalized["server"] = f"{scheme}://{host}" + (f":{port}" if port is not None else "")
    if user is not None and "username" not in normalized:
        normalized.update(username=user, password=password or "")
    if normalized["server"].startswith("socks4://") and (
        "username" in normalized or "password" in normalized
    ):
        raise Error(f"{method}: Socks4 proxy protocol does not support authentication")
    if normalized["server"].startswith("socks5://") and (
        "username" in normalized or "password" in normalized
    ):
        raise Error(f"{method}: Browser does not support socks5 proxy authentication")
    if "bypass" in normalized:
        normalized["bypass"] = ",".join(part.strip() for part in normalized["bypass"].split(","))
    return normalized


def _normalize_ignore_default_args_option(value: Any, *, method: str) -> tuple[bool, Optional[list[str]]]:
    if value is None:
        return False, None
    if isinstance(value, bool):
        return value, None
    return False, _normalize_string_array_option(
        value,
        method=method,
        name="ignore_default_args",
        item_name="ignoreDefaultArgs",
    )


def _normalize_string_array_option(value: Any, *, method: str, name: str, item_name: Optional[str] = None) -> list[str]:
    if isinstance(value, (str, bytes)) or isinstance(value, collections.abc.Mapping):
        raise Error(
            f"{method}: {name}: expected array, got {_playwright_type_name(value)}"
        )
    try:
        items = list(value)
    except TypeError as exc:
        raise Error(
            f"{method}: {name}: expected array, got {_playwright_type_name(value)}"
        ) from exc
    item_name = item_name or name
    normalized: list[str] = []
    for index, item in enumerate(items):
        if not isinstance(item, str):
            raise Error(
                f"{method}: {item_name}[{index}]: expected string, got {_playwright_type_name(item)}"
            )
        normalized.append(item)
    return normalized


def _validate_chromium_control_launch_args(args: list[str], *, method: str) -> None:
    for arg in args:
        if arg.partition("=")[0] in ("--user-data-dir", "-user-data-dir"):
            raise Error(
                f"{method}: Pass user_data_dir parameter to "
                "'browser_type.launch_persistent_context(user_data_dir, **kwargs)' "
                "instead of specifying '--user-data-dir' argument"
            )
        if arg == "--remote-debugging-pipe" or arg.startswith("--remote-debugging-pipe="):
            raise Error(f"{method}: Playwright manages remote debugging connection itself.")
        if not arg.startswith("-"):
            raise Error(f"{method}: Arguments can not specify page to be opened")


def _normalize_api_proxy_option(proxy: Any, *, method: str) -> Optional[dict[str, str]]:
    if proxy is None:
        return None
    if not isinstance(proxy, dict):
        raise Error(f"{method}: proxy: expected object, got {_playwright_type_name(proxy)}")
    return {
        key: _normalize_string_option(proxy.get(key), method=method, name=f"proxy.{key}")
        for key in ("server", "bypass", "username", "password")
        if key == "server" or proxy.get(key) is not None
    }


def _browser_proxy_bypasses(proxy: dict[str, str], parsed: url_parse.ParseResult) -> bool:
    # Browser navigation also accepts Chromium's special bypass tokens.
    host = parsed.hostname
    if not host or not proxy.get("bypass"):
        return False
    address = f"[{host}]" if ":" in host else host
    for entry in re.split(r"[,;\s]+", proxy["bypass"].lower()):
        if not entry or entry == "<-loopback>":
            continue
        if entry == "*" or (entry == "<local>" and "." not in host and ":" not in host):
            return True
        if entry in (address, f"{address}:{parsed.port}"):
            return True
        suffix = entry[2:] if entry.startswith("*.") else entry.removeprefix(".")
        if host == suffix or host.endswith(f".{suffix}"):
            return True
    return False


def _browser_context_core_options(options: Dict[str, Any]) -> Dict[str, Any]:
    _normalize_service_workers_policy(options)
    keys = (
        "screen", "device_scale_factor", "is_mobile", "has_touch", "user_agent", "locale", "timezone_id",
        "extra_http_headers", "http_credentials", "offline", "geolocation", "java_script_enabled",
        "bypass_csp", "ignore_https_errors", "color_scheme", "reduced_motion", "forced_colors", "contrast",
    )
    native = {key: options[key] for key in keys if options.get(key) is not None}
    if not _no_viewport(options):
        native["viewport"] = options.get("viewport", {"width": 1280, "height": 720})
    if options.get("proxy"):
        native["proxy"] = options["proxy"]
    return native


def _normalize_service_workers_policy(options: Dict[str, Any]) -> str:
    policy = _option_value(options, "service_workers", "serviceWorkers")
    if policy is None:
        return "allow"
    normalized = str(policy)
    if normalized not in {"allow", "block"}:
        raise Error("service_workers must be either 'allow' or 'block'")
    return normalized


def _normalize_record_video_size(options: Dict[str, Any]) -> Optional[dict[str, int]]:
    record_video = options.get("recordVideo")
    has_record_video_dir = (
        _option_value(options, "record_video_dir", "recordVideoDir") is not None
        or (isinstance(record_video, dict) and record_video.get("dir") is not None)
    )
    if not has_record_video_dir:
        return None

    size = _option_value(options, "record_video_size", "recordVideoSize")
    if size is None and isinstance(record_video, dict):
        size = record_video.get("size")
    if size is None:
        return None
    return _normalize_size_option(size, method="Browser.new_context", name="recordVideo.size")


def _normalize_route_times(times: Optional[int]) -> Optional[int]:
    if times is None:
        return None
    if isinstance(times, bool):
        return 1 if times else None
    if isinstance(times, (int, float)):
        if times == 0:
            return None
        if times < 0:
            return 1
        return max(1, math.ceil(times))
    try:
        return int(times)
    except (TypeError, ValueError):
        raise Error("route times must be a positive integer") from None


def _unroute_all_should_wait(behavior: Any) -> bool:
    return behavior is not None and behavior != "default" and behavior != "ignoreErrors"


def _is_ignorable_route_error(exc: Error) -> bool:
    message = str(exc)
    return (
        _is_target_closed_message(message)
        or "Invalid InterceptionId" in message
        or "Fetch domain is not enabled" in message
    )


def _raise_route_handler_error(method: str, exc: BaseException) -> None:
    message = f"{method}: {exc}"
    exc_type = type(exc)
    try:
        wrapped = exc_type(message)
    except TypeError:
        raise Error(message)
    raise wrapped


def _raise_first_route_handler_error(method: str, registrations: Iterable["_RouteRegistration"]) -> None:
    for registration in registrations:
        exc = registration.pop_handler_error()
        if exc is not None:
            _raise_route_handler_error(method, exc)


def _build_selector(operation: str, base: str = "", **arguments: Any) -> str:
    return _rustwright._selector_build(operation, base, _json(arguments))


def _frame_at(index: int) -> str:
    return _build_selector("nth", "iframe,frame", value=str(index))


@dataclass(frozen=True)
class _Lookup:
    method: Optional[str] = None
    strict: bool = True


_LOCATOR_CALL = _Lookup()
_COLLECTION_CALL = _Lookup(strict=False)


def _json(value: Dict[str, Any]) -> str:
    return json.dumps(value, separators=(",", ":"))


def _decode_wire_leaf(tag: str, payload: Any) -> Any:
    if tag == "unserializable":
        if payload == "NaN":
            return float("nan")
        if payload == "Infinity":
            return float("inf")
        if payload == "-Infinity":
            return float("-inf")
        if payload == "-0":
            return -0.0
        return {"__rustwright_cdp_unserializable_value__": payload}
    if tag == "bigint":
        try:
            return int(payload)
        except (TypeError, ValueError):
            return {"__rustwright_cdp_bigint__": payload}
    if tag == "date":
        try:
            return datetime.fromisoformat(str(payload).replace("Z", "+00:00"))
        except ValueError:
            raise Error(f"Cannot deserialize Date: {payload}. Python datetime only supports years 1-9999.") from None
    if tag == "regexp":
        if isinstance(payload, dict):
            pattern = payload.get("pattern", payload.get("p"))
            flags = payload.get("flags", payload.get("f"))
            bits = (re.I if "i" in flags else 0) | (re.S if "s" in flags else 0) | (re.M if "m" in flags else 0)
            try:
                return re.compile(pattern, bits)
            except re.error:
                return {"r": {"p": pattern, "f": flags}}
        return {"__rustwright_cdp_regexp__": payload}
    if tag == "url":
        return url_parse.urlparse(str(payload))
    if tag == "error":
        if isinstance(payload, dict):
            message = str(payload.get("message") or "")
            error = Error(message)
            error._message = message
            error._name = str(payload.get("name") or "Error")
            stack = str(payload.get("stack") or "")
            error._stack = _rustwright._clean_evaluation_stack(stack) if "    at Object.run (" in stack else stack
            return error
        return {"__rustwright_cdp_error__": payload}
    if tag in {"undefined", "symbol", "function"}:
        return None
    raise ValueError(f"unknown wire leaf tag: {tag}")


def _decode_json_result_json(wire_json: str) -> Any:
    return _rustwright._decode_wire_value(wire_json, _decode_wire_leaf)


def _decode_json_result(value: Any) -> Any:
    return _decode_json_result_json(json.dumps(value, separators=(",", ":")))


def _selector_strict(page: "Page", options: Optional[dict[str, Any]] = None) -> bool:
    if options and options.get("strict") is not None:
        strict = options["strict"]
        if not isinstance(strict, bool):
            method = str(options.get("strict_method") or "Locator")
            raise Error(f"{method}: strict: expected boolean, got {_playwright_type_name(strict)}")
        return strict
    return bool(getattr(page, "_strict_selectors", False))


def _apply_locator_options(locator: "Locator", options: Dict[str, Any]) -> "Locator":
    has = options.get("has")
    has_not = options.get("has_not")
    has_text = options.get("has_text")
    has_not_text = options.get("has_not_text")
    if has is None and has_not is None and has_text is None and has_not_text is None:
        return locator
    return locator.filter(has=has, has_not=has_not, has_text=has_text, has_not_text=has_not_text)


def _regex_source_flags(value: Pattern[str]) -> tuple[str, str]:
    if not isinstance(value.pattern, str):
        raise Error("Only str patterns are supported.")
    if value.flags & ~int(re.I | re.M | re.S | re.U):
        raise Error("Unexpected re.Pattern flag, only MULTILINE, IGNORECASE and DOTALL are supported.")
    for token in re.finditer(r"\\.|\[\^?\]?(?:\\.|[^\]\\])*\]|\(\?P[<=]|\(\?#|\(\?[aiLmsux]+\)|\{,[0-9]*\}", value.pattern):
        syntax = token.group()
        if syntax.startswith(("(", "{")) or syntax in (r"\A", r"\Z", r"\z"):
            raise Error(f"Unsupported re.Pattern syntax {syntax!r}: Playwright uses JavaScript regular expressions.")
    flags = "".join(letter for flag, letter in ((re.I, "i"), (re.S, "s"), (re.M, "m")) if value.flags & flag)
    return value.pattern, flags


def _text_matcher(value: Any) -> Any:
    if isinstance(value, re.Pattern):
        source, flags = _regex_source_flags(value)
        return {"kind": "regex", "pattern": source, "flags": flags}
    if not isinstance(value, str):
        return {"kind": "regex", "pattern": "(?!)", "flags": ""}
    return str(value)


def _attribute_text_matcher(value: Any) -> Any:
    if not isinstance(value, (str, re.Pattern)):
        getattr(value, "replace")
    return _text_matcher(value)


def _read_script(
    *,
    script: Optional[str] = None,
    path: Optional[str] = None,
    missing_message: str = "script or path is required",
) -> str:
    if path:
        with open(path, "r", encoding="utf-8") as handle:
            return handle.read()
    if not isinstance(script, str):
        raise Error(missing_message)
    return script


def _read_script_tag_source(
    *,
    content: Optional[str],
    path: Optional[Union[str, Path]],
    url: Optional[str],
    method: str,
) -> Optional[str]:
    if url is not None:
        _normalize_string_option(url, method=method, name="url")
        return None
    if path is not None:
        with open(path, "r", encoding="utf-8") as handle:
            return f"{handle.read()}\n//# sourceURL={path}"
    if content is not None:
        return _normalize_string_option(content, method=method, name="content")
    raise Error(f"{method}: Provide an object with a `url`, `path` or `content` property")


def _read_style_tag_source(
    *,
    content: Optional[str],
    path: Optional[Union[str, Path]],
    url: Optional[str],
    method: str,
) -> Optional[str]:
    if url is not None:
        _normalize_string_option(url, method=method, name="url")
        return None
    if path is not None:
        with open(path, "r", encoding="utf-8") as handle:
            return f"{handle.read()}\n/*# sourceURL={path}*/"
    if content is not None:
        return _normalize_string_option(content, method=method, name="content")
    raise Error(f"{method}: Provide an object with a `url`, `path` or `content` property")


def _file_payloads(files: Any) -> list[dict[str, str]]:
    if files is None:
        raise Error("files is required")
    if isinstance(files, (str, Path, bytes, bytearray, dict)):
        items = [files]
    else:
        items = list(files)
    payloads = []
    for item in items:
        if isinstance(item, (str, Path)):
            path = Path(item)
            data = path.read_bytes()
            payloads.append(
                {
                    "name": path.name,
                    "mime_type": _api.mimetypes.guess_type(path.name)[0] or "application/octet-stream",
                    "buffer": base64.b64encode(data).decode("ascii"),
                }
            )
            continue
        if isinstance(item, dict):
            name = str(item.get("name") or item.get("filename") or "file")
            buffer = item.get("buffer", b"")
            if isinstance(buffer, str):
                data = buffer.encode("utf-8")
            else:
                data = bytes(buffer)
            payloads.append(
                {
                    "name": name,
                    "mime_type": str(item.get("mime_type") or item.get("mimeType") or "application/octet-stream"),
                    "buffer": base64.b64encode(data).decode("ascii"),
                }
            )
            continue
        data = bytes(item)
        payloads.append(
            {
                "name": "file",
                "mime_type": "application/octet-stream",
                "buffer": base64.b64encode(data).decode("ascii"),
            }
        )
    return payloads


def _file_chooser_upload_paths(files: Any, temporary_directories: list[tempfile.TemporaryDirectory[str]]) -> list[str]:
    if files is None:
        getattr(files, "get")
    if isinstance(files, (str, Path)):
        return [str(Path(files).resolve())]
    if isinstance(files, (bytes, bytearray, dict)):
        items = [files]
    else:
        try:
            items = list(files)
        except TypeError:
            getattr(files, "get")
            raise

    paths: list[str] = []
    for index, item in enumerate(items):
        if isinstance(item, (str, Path)):
            paths.append(str(Path(item).resolve()))
            continue
        if isinstance(item, dict):
            item["mimeType"]
            item["buffer"]
        payload = _file_payloads(item)[0]
        directory = tempfile.TemporaryDirectory(prefix="rustwright-upload-")
        temporary_directories.append(directory)
        name = Path(payload.get("name") or "file").name or "file"
        target = Path(directory.name) / name
        if target.exists():
            target = Path(directory.name) / f"{index}-{name}"
        target.write_bytes(base64.b64decode(payload.get("buffer") or ""))
        paths.append(str(target))
    return paths


def _contains_file_payload(files: Any) -> bool:
    if isinstance(files, (dict, bytes, bytearray)):
        return True
    if files is None or isinstance(files, (str, Path)):
        return False
    try:
        return any(isinstance(item, (dict, bytes, bytearray)) for item in files)
    except TypeError:
        return False


def _normalize_select_options(value: Any, *, method: str, field: str) -> list[Any]:
    if value is None:
        return []
    items = list(value) if isinstance(value, (list, tuple)) else [value]
    expected, kind = (int, "integer") if field == "index" else (str, "string")
    for index, item in enumerate(items):
        if item is None:
            raise Error(f"{method}: options[{index}]: expected object, got null")
        if isinstance(item, bool) or not isinstance(item, expected):
            raise Error(f"{method}: options[{index}].{field}: expected {kind}, got {_playwright_type_name(item)}")
    return items


_LOCATOR_ACTION_METHODS = {
    "blur": "Locator.blur",
    "check": "Locator.check",
    "click": "Locator.click",
    "dispatch event": "Locator.dispatch_event",
    "drag": "Locator.drag_to",
    "drag target": "Locator.drag_to",
    "evaluate": "Locator.evaluate",
    "fill": "Locator.fill",
    "focus": "Locator.focus",
    "get attribute": "Locator.get_attribute",
    "hover": "Locator.hover",
    "press": "Locator.press",
    "press sequentially": "Locator.press_sequentially",
    "read bounding box": "Locator.bounding_box",
    "read inner HTML": "Locator.inner_html",
    "read inner text": "Locator.inner_text",
    "read text content": "Locator.text_content",
    "read input value": "Locator.input_value",
    "check visibility": "Locator.is_visible",
    "check enabled state": "Locator.is_enabled",
    "check checked state": "Locator.is_checked",
    "check editable state": "Locator.is_editable",
    "resolve element handle": "Locator.element_handle",
    "scroll into view": "Locator.scroll_into_view_if_needed",
    "select option": "Locator.select_option",
    "select text": "Locator.select_text",
    "tap": "Locator.tap",
    "type": "Locator.type",
    "uncheck": "Locator.uncheck",
    "wait for element state": "ElementHandle.wait_for_element_state",
}


def _locator_method_for_action(action: str) -> str:
    return _LOCATOR_ACTION_METHODS.get(action, f"Locator.{action.replace(' ', '_')}")


def _normalize_path_arg(path: Any) -> Optional[str]:
    if path is None:
        return None
    try:
        normalized = os.fspath(path)
    except TypeError:
        raise TypeError(f"expected str, bytes or os.PathLike object, not {type(path).__name__}") from None
    if isinstance(normalized, bytes):
        return os.fsdecode(normalized)
    return normalized


def _ensure_parent_directory(path: str | bytes | Path) -> None:
    parent = os.path.dirname(path)
    if parent:
        try:
            os.makedirs(parent, exist_ok=True)
        except OSError:
            # Let the write report the error for the requested file.
            pass


def _normalize_screenshot_options(
    *,
    method: str,
    path: Optional[str | Path],
    image_type: Optional[str],
    quality: Any,
) -> tuple[str, Optional[int]]:
    if quality is not None:
        if isinstance(quality, bool) or not isinstance(quality, (int, float)):
            raise Error(f"quality: expected integer, got {_playwright_type_name(quality)}")
        try:
            quality = str(quality)
        except ValueError:
            # Python can limit the number of digits in an integer converted to decimal.
            quality = "integer too large to display"
    result = _call(_rustwright._screenshot_options, method, path, str(image_type) if image_type else None, quality)
    if result is None:
        mime = _api.mimetypes.guess_type(str(path))[0]
        raise Error(f'path: unsupported mime type "{mime or "null"}"')
    return result


_PDF_PAPER_FORMATS = {
    "letter": {"width": 8.5, "height": 11},
    "legal": {"width": 8.5, "height": 14},
    "tabloid": {"width": 11, "height": 17},
    "ledger": {"width": 17, "height": 11},
    "a0": {"width": 33.1, "height": 46.8},
    "a1": {"width": 23.4, "height": 33.1},
    "a2": {"width": 16.54, "height": 23.4},
    "a3": {"width": 11.7, "height": 16.54},
    "a4": {"width": 8.27, "height": 11.7},
    "a5": {"width": 5.83, "height": 8.27},
    "a6": {"width": 4.13, "height": 5.83},
}
_PDF_UNIT_TO_PIXELS = {"px": 1, "in": 96, "cm": 37.8, "mm": 3.78}


def _convert_print_parameter_to_inches(value: Any, *, name: str) -> Optional[float]:
    if value is None:
        return None
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return value / 96
    if not isinstance(value, str):
        raise Error(f"Page.pdf: {name}: expected string, got {_playwright_type_name(value)}")
    text = str(value)
    unit = text[-2:].lower()
    if unit in _PDF_UNIT_TO_PIXELS:
        value_text = text[:-2]
    else:
        unit = "px"
        value_text = text
    try:
        numeric = float(value_text)
    except ValueError:
        raise Error(f"Failed to parse parameter value: {text}") from None
    return numeric * _PDF_UNIT_TO_PIXELS[unit] / 96


def _normalize_pdf_options(
    options: Dict[str, Any],
    *,
    print_background: Optional[bool] = None,
    landscape: Optional[bool] = None,
    display_header_footer: Optional[bool] = None,
    header_template: Optional[str] = None,
    footer_template: Optional[str] = None,
    page_ranges: Optional[str] = None,
    format: Optional[str] = None,
    width: Any = None,
    height: Any = None,
    prefer_css_page_size: Optional[bool] = None,
    margin: Optional[dict[str, Any]] = None,
    scale: Any = None,
    tagged: Optional[bool] = None,
    outline: Optional[bool] = None,
) -> dict[str, Any]:
    def pdf_option(snake_name: str, camel_name: str, explicit: Any) -> Any:
        values = {snake_name: explicit, camel_name: explicit, **options}
        return _option_value(values, snake_name, camel_name)

    display_header_footer_value = pdf_option("display_header_footer", "displayHeaderFooter", display_header_footer)
    print_background_value = pdf_option("print_background", "printBackground", print_background)
    prefer_css_page_size_value = pdf_option("prefer_css_page_size", "preferCSSPageSize", prefer_css_page_size)
    header_template_value = pdf_option("header_template", "headerTemplate", header_template)
    footer_template_value = pdf_option("footer_template", "footerTemplate", footer_template)
    page_ranges_value = pdf_option("page_ranges", "pageRanges", page_ranges)
    landscape_value = pdf_option("landscape", "landscape", landscape)
    tagged_value = pdf_option("tagged", "tagged", tagged)
    outline_value = pdf_option("outline", "outline", outline)

    pdf_options = {
        "scale": 1,
        "displayHeaderFooter": (
            _normalize_boolean_option(display_header_footer_value, method="Page.pdf", name="display_header_footer")
            if display_header_footer_value is not None
            else False
        ),
        "headerTemplate": (
            _normalize_string_option(header_template_value, method="Page.pdf", name="header_template")
            if header_template_value is not None
            else ""
        ),
        "footerTemplate": (
            _normalize_string_option(footer_template_value, method="Page.pdf", name="footer_template")
            if footer_template_value is not None
            else ""
        ),
        "printBackground": (
            _normalize_boolean_option(print_background_value, method="Page.pdf", name="print_background")
            if print_background_value is not None
            else False
        ),
        "landscape": (
            _normalize_boolean_option(landscape_value, method="Page.pdf", name="landscape")
            if landscape_value is not None
            else False
        ),
        "pageRanges": (
            _normalize_string_option(page_ranges_value, method="Page.pdf", name="page_ranges")
            if page_ranges_value is not None
            else ""
        ),
        "preferCSSPageSize": (
            _normalize_boolean_option(prefer_css_page_size_value, method="Page.pdf", name="prefer_css_page_size")
            if prefer_css_page_size_value is not None
            else False
        ),
        "generateTaggedPDF": (
            _normalize_boolean_option(tagged_value, method="Page.pdf", name="tagged")
            if tagged_value is not None
            else False
        ),
        "generateDocumentOutline": (
            _normalize_boolean_option(outline_value, method="Page.pdf", name="outline")
            if outline_value is not None
            else False
        ),
    }
    raw_scale = _option_value({"scale": scale, **options}, "scale", "scale")
    if raw_scale is not None:
        pdf_options["scale"] = _normalize_float_option(raw_scale, method="Page.pdf", name="scale")
    raw_format = _option_value({"format": format, **options}, "format", "format")
    raw_width = _option_value({"width": width, **options}, "width", "width")
    raw_height = _option_value({"height": height, **options}, "height", "height")
    if raw_format:
        raw_format = _normalize_string_option(raw_format, method="Page.pdf", name="format")
        paper_format = _PDF_PAPER_FORMATS.get(str(raw_format).lower())
        if paper_format is None:
            raise Error(f"Unknown paper format: {raw_format}")
        pdf_options["paperWidth"] = paper_format["width"]
        pdf_options["paperHeight"] = paper_format["height"]
    else:
        pdf_options["paperWidth"] = _convert_print_parameter_to_inches(raw_width, name="width") or 8.5
        pdf_options["paperHeight"] = _convert_print_parameter_to_inches(raw_height, name="height") or 11
    raw_margin = _option_value({"margin": margin, **options}, "margin", "margin") or {}
    if not isinstance(raw_margin, dict):
        raise Error(f"Page.pdf: margin: expected object, got {_playwright_type_name(raw_margin)}")
    pdf_options["marginTop"] = _convert_print_parameter_to_inches(raw_margin.get("top"), name="margin.top") or 0
    pdf_options["marginBottom"] = _convert_print_parameter_to_inches(raw_margin.get("bottom"), name="margin.bottom") or 0
    pdf_options["marginLeft"] = _convert_print_parameter_to_inches(raw_margin.get("left"), name="margin.left") or 0
    pdf_options["marginRight"] = _convert_print_parameter_to_inches(raw_margin.get("right"), name="margin.right") or 0
    return pdf_options


@functools.lru_cache(maxsize=256)
def _compile_url_glob(base_url: Optional[str], pattern: str, web_socket: bool) -> Any:
    try:
        return _rustwright._UrlGlob(pattern, base_url, web_socket)
    except ValueError as exc:
        raise Error(str(exc)) from None


def _validate_url_glob(
    base_url: Optional[str], matcher: Any, *, method: Optional[str] = None, web_socket: bool = False,
) -> None:
    if callable(matcher) or matcher is None or hasattr(matcher, "search"):
        return
    pattern = str(matcher)
    if not pattern:
        return
    try:
        _compile_url_glob(base_url, pattern, web_socket)
    except Error as exc:
        if method is None:
            raise
        raise Error(f"{method}: {exc}") from None


def _url_matches(
    base_url: Optional[str], matcher: Any, url: str, *, web_socket: bool = False, event: Any = None,
) -> bool:
    if callable(matcher):
        return bool(matcher(url if event is None else event))
    if matcher is None:
        return True
    if hasattr(matcher, "search"):
        return bool(matcher.search(url))
    pattern = str(matcher)
    return not pattern or _compile_url_glob(base_url, pattern, web_socket).matches(url)


def _validate_wait_for_url_matcher(expected: Any, *, allow_none: bool = False) -> None:
    if expected is None:
        if allow_none:
            return
        raise TypeError("Frame.wait_for_url() missing 1 required positional argument: 'url'")
    if isinstance(expected, str) or callable(expected) or hasattr(expected, "search"):
        return
    expected("")




def _method_timeout_error(method: str, timeout_ms: float) -> TimeoutError:
    return TimeoutError(f"{method}: Timeout {_format_timeout_value(timeout_ms)}ms exceeded.")

def _file_chooser_deadline(timeout_ms: float) -> float:
    return float("inf") if timeout_ms == 0 else time.monotonic() + timeout_ms / 1000


def _file_chooser_remaining_ms(deadline: float, timeout_ms: float) -> float:
    if math.isinf(deadline):
        return 0.0
    remaining_ms = (deadline - time.monotonic()) * 1000
    if remaining_ms <= 0:
        raise _method_timeout_error("FileChooser.set_files", timeout_ms)
    return max(remaining_ms, 1.0)


def _file_chooser_cleanup_timeout_ms(deadline: float) -> Optional[float]:
    if math.isinf(deadline):
        return 1_000.0
    remaining_ms = (deadline - time.monotonic()) * 1000
    # Rust floors positive sub-millisecond command timeouts to 1 ms. Skip the
    # release instead of exceeding the operation deadline; teardown reclaims it.
    if remaining_ms < 1.0:
        return None
    return min(remaining_ms, 1_000.0)


def _file_chooser_directory_inventory(
    directories: list[Path],
    *,
    deadline: float,
    timeout_ms: float,
) -> list[str]:
    expected_files: list[str] = []
    for directory in directories:
        _file_chooser_remaining_ms(deadline, timeout_ms)
        for child in directory.rglob("*"):
            _file_chooser_remaining_ms(deadline, timeout_ms)
            is_file = child.is_file()
            _file_chooser_remaining_ms(deadline, timeout_ms)
            if is_file:
                expected_files.append(f"{directory.name}/{child.relative_to(directory).as_posix()}")
    _file_chooser_remaining_ms(deadline, timeout_ms)
    return expected_files


def _url_origin(value: str) -> str:
    parsed = url_parse.urlsplit(str(value))
    if not parsed.scheme or not parsed.netloc:
        return str(value).rstrip("/")
    return f"{parsed.scheme.lower()}://{parsed.netloc.lower()}"


def _string_headers(headers: Any) -> dict[str, str]:
    if not isinstance(headers, dict):
        return {}
    return {str(key): str(value) for key, value in headers.items()}


def _normalize_env_option(env: Any, *, method: str) -> dict[str, str]:
    normalized: dict[str, str] = {}
    for index, (name, value) in enumerate(env.items()):
        if not isinstance(name, str):
            raise Error(f"{method}: env[{index}].name: expected string, got {_playwright_type_name(name)}")
        normalized[name] = str(value)
    return normalized


def _normalize_path_like_option(value: Any) -> str:
    return str(Path(value))


def _normalize_executable_path_option(value: Any, *, method: str) -> str:
    path = _normalize_path_like_option(value)
    candidate = Path(path)
    if not candidate.exists():
        raise Error(f"{method}: Failed to launch chromium because executable doesn't exist at {path}")
    if os.name != "nt" and (candidate.is_dir() or not os.access(path, os.X_OK)):
        raise Error(f"{method}: Failed to launch: Error: spawn {path} EACCES")
    return path


_SUPPORTED_CHROMIUM_CHANNELS = {
    "chromium",
    "chrome",
    "chrome-beta",
    "chrome-dev",
    "chrome-canary",
    "msedge",
    "msedge-beta",
    "msedge-dev",
    "msedge-canary",
}


def _normalize_chromium_channel_option(value: Any, *, method: str) -> Optional[str]:
    channel = _normalize_string_option(value, method=method, name="channel")
    if channel not in _SUPPORTED_CHROMIUM_CHANNELS:
        raise Error(f'{method}: Unsupported chromium channel "{channel}"')
    return None if channel == "chromium" else channel


def _headers_array(headers: Optional[dict[str, str]]) -> list[dict[str, str]]:
    return [{"name": str(key), "value": str(value)} for key, value in (headers or {}).items()]


def _drop_header_entries(headers: list[dict[str, str]], name: str) -> None:
    wanted = str(name).lower()
    headers[:] = [header for header in headers if str(header.get("name") or "").lower() != wanted]


def _set_header_entries(headers: list[dict[str, str]], name: str, value: str) -> None:
    _drop_header_entries(headers, name)
    headers.append({"name": str(name), "value": str(value)})


def _has_header_entry(headers: list[dict[str, str]], name: str) -> bool:
    wanted = str(name).lower()
    return any(str(header.get("name") or "").lower() == wanted for header in headers)


def _headers_map_from_array(headers_array: list[dict[str, str]], *, response: bool = True) -> dict[str, str]:
    pairs = [
        (str(header["name"]), str(header.get("value") or ""))
        for header in headers_array if header.get("name")
    ]
    return _rustwright._fold_headers(pairs, response)


def _lowercase_headers(headers: Optional[dict[str, str]]) -> dict[str, str]:
    return {str(key).lower(): str(value) for key, value in (headers or {}).items()}


def _headers_array_from_http_message(headers: Any) -> list[dict[str, str]]:
    if headers is None:
        return []
    raw_items = getattr(headers, "raw_items", None)
    if callable(raw_items):
        items = raw_items()
    else:
        items = getattr(headers, "items", lambda: [])()
    return [{"name": str(name), "value": str(value)} for name, value in items]


def _stored_property(name: str, default: Any = None) -> property:
    storage_name = f"_{name}"

    def getter(self: Any) -> Any:
        return getattr(self, storage_name, default)

    def setter(self: Any, value: Any) -> None:
        setattr(self, storage_name, value)

    return property(getter, setter)


def _option_value(options: Dict[str, Any], snake_name: str, camel_name: str) -> Any:
    return options.get(snake_name) if snake_name in options else options.get(camel_name)


def _clock_time_ms(value: Any, *, method: str) -> int:
    if value is None:
        raise AttributeError("'NoneType' object has no attribute 'timestamp'")
    if isinstance(value, datetime):
        moment = value
        return int(moment.timestamp() * 1000)
    if isinstance(value, (int, float)):
        return int(float(value) * 1000)
    text = str(value)
    normalized = text[:-1] + "+00:00" if text.endswith("Z") else text
    try:
        moment = datetime.fromisoformat(normalized)
        return int(moment.timestamp() * 1000)
    except ValueError:
        try:
            parsed = datetime.strptime(text, "%Y-%m-%d %H:%M:%S")
            return int(parsed.timestamp() * 1000)
        except ValueError as exc:
            raise Error(f"{method}: Invalid date: {value}") from exc


def _clock_ticks_ms(value: Any, *, method: str) -> int:
    if isinstance(value, timedelta):
        return int(_to_milliseconds(value))
    if value is None:
        return 0
    if isinstance(value, bool):
        raise Error(f"{method}: ticks_number: expected float, got boolean")
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        raise Error(f"{method}: ticks_string: expected string, got number")
    if not isinstance(value, str):
        raise Error(f"{method}: ticks_string: expected string, got {_playwright_type_name(value)}")
    text = str(value).strip()
    parts = text.split(":")
    if 1 < len(parts) <= 3 and all(part.isdigit() for part in parts):
        values = [int(part) for part in parts]
        while len(values) < 3:
            values.insert(0, 0)
        hours, minutes, seconds = values
        return ((hours * 60 + minutes) * 60 + seconds) * 1000
    raise Error(f"{method}: Clock only understands numbers, 'mm:ss' and 'hh:mm:ss'")


_NETWORK_EVENTS = ("request", "response", "requestfinished", "requestfailed")
_NETWORK_DEADLINE: contextvars.ContextVar[Any] = contextvars.ContextVar("network_deadline", default=None)
_ROUTE_DISPATCH_PAGE: contextvars.ContextVar[Any] = contextvars.ContextVar("route_dispatch_page", default=None)

_EVENT_DISPATCH_SEQUENCE: contextvars.ContextVar[
    Optional[tuple[Any, Any]]
] = contextvars.ContextVar(
    "rustwright_event_dispatch_sequence",
    default=None,
)

def _running_asyncio_loop_and_task() -> tuple[Any, Any]:
    # Listener removal can run under the dispatch lock or during shutdown.
    asyncio = sys.modules.get("asyncio")
    if asyncio is None or not hasattr(asyncio, "get_running_loop") or not hasattr(asyncio, "current_task"):
        return None, None
    try:
        loop = asyncio.get_running_loop()
        return loop, asyncio.current_task(loop=loop)
    except RuntimeError:
        return None, None

_EVENT_DISPATCH_OWNER: contextvars.ContextVar[Any] = contextvars.ContextVar(
    "rustwright_event_dispatch_owner",
    default=None,
)
_EVENT_DISPATCH_REGISTRATION: contextvars.ContextVar[Any] = contextvars.ContextVar(
    "rustwright_event_dispatch_registration",
    default=None,
)
_EVENT_DISPATCH_DEFERRED: contextvars.ContextVar[bool] = contextvars.ContextVar(
    "rustwright_event_dispatch_deferred",
    default=False,
)


class _EventHandlerRegistration:
    __slots__ = ("event", "handler", "pending", "executing", "cancelled", "claimed")

    def __init__(self, event: str, handler: Callable[..., Any]) -> None:
        self.event = event
        self.handler = handler
        self.pending = 0
        self.executing: dict[Any, int] = {}
        self.cancelled = False
        self.claimed = False


class _EventEmitter:
    def _event_handlers_for_emitter(self) -> dict[str, list[Callable[..., Any]]]:
        handlers = getattr(self, "_event_handlers", None)
        if isinstance(handlers, dict):
            return handlers
        handlers = {}
        setattr(self, "_event_handlers", handlers)
        return handlers


    def on(self, event: str, f: Callable[..., Any]) -> None:
        _add_listener_to_handlers(self, event, f, self._event_handlers_for_emitter())

    def once(self, event: str, f: Callable[..., Any]) -> None:
        _register_once_listener(self, event, f)

    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        _remove_listener_from_handlers(self, event, f, self._event_handlers_for_emitter())

    def _emit_local_event(self, event: str, *args: Any) -> None:
        _emit_event(self._event_handlers_for_emitter(), event, *args)
_EVENT_DIALOG_DISPATCH: contextvars.ContextVar[Any] = contextvars.ContextVar(
    "rustwright_event_dialog_dispatch",
    default=None,
)
_EVENT_DIALOG_CLAIM: contextvars.ContextVar[Any] = contextvars.ContextVar(
    "rustwright_event_dialog_claim",
    default=None,
)


class _DialogDispatch:
    __slots__ = (
        "page",
        "dialog",
        "remaining",
        "finished",
        "captured",
        "handler_claims",
        "next_claim",
        "handled",
        "fallback_started",
        "lock",
    )

    def __init__(self, page: Any, dialog: Any, remaining: int) -> None:
        self.page = page
        self.dialog = dialog
        self.remaining = remaining
        self.finished = False
        self.captured = False
        self.handler_claims: set[int] = set()
        self.next_claim = 0
        self.handled = False
        self.fallback_started = False
        self.lock = threading.Lock()

    def capture(self) -> None:
        with self.lock:
            self.captured = True

    def release_capture(self) -> None:
        with self.lock:
            self.captured = False

    def claim_handler(self) -> int:
        with self.lock:
            self.next_claim += 1
            claim = self.next_claim
            self.handler_claims.add(claim)
            return claim

    def release_handler_claim(self, claim: Optional[int]) -> None:
        if claim is None:
            return
        with self.lock:
            self.handler_claims.discard(claim)
            finished = self.finished
        if finished:
            self.maybe_fallback()

    def mark_handled(self) -> None:
        with self.lock:
            self.handled = True
        self.page._forget_dialog_dispatch(self)

    def settle(self) -> None:
        finished = False
        with self.lock:
            if self.finished:
                return
            self.remaining = max(self.remaining - 1, 0)
            if self.remaining == 0:
                self.finished = True
                finished = True
        if finished:
            self.page._dialog_dispatch_finished(self)

    def finish_if_idle(self) -> None:
        finished = False
        with self.lock:
            if self.remaining == 0 and not self.finished:
                self.finished = True
                finished = True
        if finished:
            self.page._dialog_dispatch_finished(self)

    def maybe_fallback(self) -> None:
        with self.lock:
            if (
                not self.finished
                or self.captured
                or self.handler_claims
                or self.handled
                or self.fallback_started
            ):
                return
            if self.page._dialog_fallback_suppressed(self.dialog):
                return
            self.fallback_started = True
        self.page._dismiss_dialog_if_unhandled(self.dialog)

def _register_once_listener(owner: Any, event: str, f: Callable[..., Any]) -> None:
    owner.remove_listener(event, f)

    def wrapper(*args: Any, **kwargs: Any) -> Any:
        owner.remove_listener(event, wrapper)
        return f(*args, **kwargs)

    wrapper._rustwright_once = True
    if isinstance(owner, Page):
        owner._on(event, wrapper, original=f)
        return
    owner.on(event, wrapper)
    wrappers = getattr(owner, "_once_event_wrappers", None)
    if not isinstance(wrappers, list):
        wrappers = []
        setattr(owner, "_once_event_wrappers", wrappers)
    wrappers.append((event, f, wrapper))


def _pop_once_listener_wrapper(owner: Any, event: str, f: Callable[..., Any]) -> Optional[Callable[..., Any]]:
    wrappers = getattr(owner, "_once_event_wrappers", None)
    if not isinstance(wrappers, list):
        return None
    for index, (stored_event, original, wrapper) in enumerate(list(wrappers)):
        if stored_event == event and (original is f or wrapper is f):
            del wrappers[index]
            return wrapper
    return None


def _remove_listener_from_handlers(
    owner: Any,
    event: str,
    f: Callable[..., Any],
    handlers_by_event: dict[str, list[Callable[..., Any]]],
) -> Callable[..., Any]:
    wrapper = _pop_once_listener_wrapper(owner, event, f)
    handlers = handlers_by_event.get(event, [])
    handlers_by_event[event] = [
        item for item in handlers
        if item is not f and (wrapper is None or item is not wrapper)
    ]
    return wrapper or f


def _add_listener_to_handlers(
    owner: Any,
    event: str,
    f: Callable[..., Any],
    handlers_by_event: dict[str, list[Callable[..., Any]]],
) -> None:
    _remove_listener_from_handlers(owner, event, f, handlers_by_event)
    handlers_by_event.setdefault(event, []).append(f)


_PACKAGE_DIRECTORY = os.path.dirname(os.path.abspath(__file__)) + os.sep
# The async API sets this variable before it runs `Page.pause()` on a worker
# thread, because that thread does not have the frames of the script.
_PAUSE_CALL_LOCATION: contextvars.ContextVar[Optional[DebuggerLocation]] = contextvars.ContextVar(
    "rustwright_pause_call_location",
    default=None,
)


internal_context.update((
    _NETWORK_DEADLINE, _ROUTE_DISPATCH_PAGE,
    _ACTION_CANCELLATION, _EVENT_DISPATCH_SEQUENCE, _EVENT_DISPATCH_OWNER,
    _EVENT_DISPATCH_REGISTRATION, _EVENT_DISPATCH_DEFERRED, _EVENT_DIALOG_DISPATCH,
    _EVENT_DIALOG_CLAIM, _PAUSE_CALL_LOCATION,
))


def _pause_call_location() -> DebuggerLocation:
    """Returns the line of the script that called `pause()`.

    That is the nearest frame that is not in this package.
    """
    asyncio_file = getattr(sys.modules.get("asyncio"), "__file__", None)
    asyncio_directory = os.path.dirname(os.path.abspath(asyncio_file)) + os.sep if asyncio_file else None
    frame = sys._getframe(1)
    while frame is not None:
        filename = frame.f_code.co_filename
        path = os.path.abspath(filename)
        if not path.startswith(_PACKAGE_DIRECTORY):
            # A pause that runs as a task of its own, for example below
            # `asyncio.wait_for()`, has no frame of the script.
            if asyncio_directory is not None and path.startswith(asyncio_directory):
                return {}
            return {"file": filename, "line": frame.f_lineno}
        frame = frame.f_back
    return {}


def _print_pause_hint(location: DebuggerLocation) -> None:
    # There is no Inspector window. Without this line, a paused script looks
    # the same as a script that stopped for an unknown reason.
    where = f" ({location['file']}:{location['line']})" if location.get("file") else ""
    print(
        f"Rustwright: the script is paused at page.pause(){where}. "
        "To continue, run playwright.resume() in the DevTools console of the page, or close the page.",
        file=sys.stderr,
        flush=True,
    )


class _DebuggerEvents:
    PausedStateChanged = "pausedstatechanged"


class Debugger(_EventEmitter):
    Events = _DebuggerEvents()

    def __init__(self, context: "BrowserContext"):
        self._context = context
        self._paused_details: Optional[DebuggerPausedDetails] = None
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        # The token of the `page.pause()` call that waits now. The core ends
        # that wait when the token is cancelled.
        self._pause_resume_token: Any = None
        self._pause_lock = threading.Lock()
        self._pause_gate = None

    @property
    def paused_details(self) -> Optional[DebuggerPausedDetails]:
        return copy.deepcopy(self._paused_details)

    def request_pause(self) -> None:
        with self._pause_lock:
            if self._paused_details is not None:
                raise Error("debugger is already paused")
            self._paused_details = {
                "location": {},
                "title": "Paused",
            }
        self._emit_local_event(self.Events.PausedStateChanged)

    def resume(self) -> None:
        with self._pause_lock:
            if self._paused_details is None:
                return
            self._paused_details = None
            token, self._pause_resume_token = self._pause_resume_token, None
        if token is not None:
            token.cancel()
        self._emit_local_event(self.Events.PausedStateChanged)

    def _begin_page_pause(self, location: DebuggerLocation) -> Any:
        """Records the pause of a `page.pause()` call and returns its token.

        The caller then emits the event, and it must call `_end_page_pause`
        also when a handler of that event raises.

        Returns None when another `page.pause()` call of the context waits
        already. Playwright does not pause a second call.
        """
        with self._pause_lock:
            if self._pause_resume_token is not None:
                return None
            # After `request_pause()`, the debugger reports a pause that has
            # no location. The details of this call replace that report, and
            # the reported pause ends with this call: when this call returns,
            # the debugger is not paused.
            self._paused_details = {"location": location, "title": "Pause"}
            if self._pause_gate is None:
                self._pause_gate = _rustwright._PauseGate()
            token = self._pause_resume_token = _rustwright._RustCancelToken()
        return token

    def _end_page_pause(self, token: Any) -> None:
        with self._pause_lock:
            if self._pause_resume_token is not token:
                # `resume()` ended this pause and reported the change.
                return
            self._pause_resume_token = None
            self._paused_details = None
        self._emit_local_event(self.Events.PausedStateChanged)

    def next(self) -> None:
        self.resume()

    def run_to(self, location: DebuggerLocation) -> None:
        self.resume()


class WebStorage:
    """Access the current main document's local or session storage."""

    def __init__(self, page: "Page", *, session: bool):
        self._page = page
        self._session = session

    def _call(self, operation: str, name: str = "", value: str = "") -> Any:
        method = f"WebStorage.{operation}"
        name = _normalize_string_option(name, method=method, name="name")
        value = _normalize_string_option(value, method=method, name="value")
        result = _call_with_method_prefix(
            method, self._page._core.web_storage, self._session, operation, name, value
        )
        return json.loads(result)

    def items(self) -> list[WebStorageItem]:
        """Return all stored name and value pairs."""
        return self._call("items")

    def get_item(self, name: str) -> Optional[str]:
        """Return the stored value, or None if the name is absent."""
        return self._call("get_item", name)

    def set_item(self, name: str, value: str) -> None:
        """Set or replace a stored value."""
        self._call("set_item", name, value)

    def remove_item(self, name: str) -> None:
        """Remove the item if it exists."""
        self._call("remove_item", name)

    def clear(self) -> None:
        """Remove all items."""
        self._call("clear")


class WebError(_EventEmitter):
    def __init__(self, error: Error, page: Optional["Page"] = None):
        self._error = error
        self._page = page

    @property
    def error(self) -> Error:
        return self._error

    @property
    def location(self) -> WebErrorLocation:
        """Return the URL and zero-based line and column of the error."""
        return self._error._location.copy()

    @property
    def page(self) -> Optional["Page"]:
        return self._page


def _binding_install_script(
    name: str,
    endpoint: str,
    dispatch_name: str,
    *,
    seq_name: str,
    callbacks_name: str,
    resolve_name: str,
    handle_store_name: str,
    handle_marker_name: str,
    handle: bool,
) -> str:
    binding_name = json.dumps(str(name))
    endpoint_json = json.dumps(str(endpoint))
    dispatch_name_json = json.dumps(str(dispatch_name))
    seq_name_json = json.dumps(str(seq_name))
    callbacks_name_json = json.dumps(str(callbacks_name))
    resolve_name_json = json.dumps(str(resolve_name))
    handle_store_name_json = json.dumps(str(handle_store_name))
    handle_marker_name_json = json.dumps(str(handle_marker_name))
    handle_json = "true" if handle else "false"
    return f"""
(() => {{
  const name = {binding_name};
  const endpoint = {endpoint_json};
  const dispatchName = {dispatch_name_json};
  const seqName = {seq_name_json};
  const callbacksName = {callbacks_name_json};
  const resolveName = {resolve_name_json};
  const handleStoreName = {handle_store_name_json};
  const handleMarkerName = {handle_marker_name_json};
  const wantsHandle = {handle_json};
  const frameMessageType = `${{dispatchName}}:frame`;
  const frameMessageQueueName = `${{dispatchName}}:frameQueue`;
  const frameMessageInstalledName = `${{dispatchName}}:frameInstalled:${{name}}`;
  const frameBridgeName = `${{dispatchName}}:frameBridge:${{name}}`;
  const root = globalThis;
  const defineHidden = (property, value) => {{
    if (Object.prototype.hasOwnProperty.call(root, property)) return;
    Object.defineProperty(root, property, {{
      configurable: true,
      enumerable: false,
      writable: true,
      value,
    }});
  }};
  defineHidden(seqName, 0);
  defineHidden(callbacksName, new Map());
  defineHidden(handleStoreName, new Map());
  defineHidden(frameMessageQueueName, Promise.resolve());
  defineHidden(resolveName, (id, response) => {{
    const callbacks = root[callbacksName];
    const callback = callbacks.get(id);
    if (!callback) return false;
    callbacks.delete(id);
    if (response && response.ok) {{
      callback.resolve(response.value);
    }} else {{
      callback.reject(new Error(String((response && response.error) || `binding ${{name}} failed`)));
    }}
    return true;
  }});
  const parseResponse = (status, text) => {{
    if (status < 200 || status >= 300) {{
      throw new Error(text || `binding ${{name}} failed`);
    }}
    const response = JSON.parse(text || '{{}}');
    if (!response.ok) throw new Error(String(response.error || `binding ${{name}} failed`));
    return response.value;
  }};
  const sourceInfo = () => {{
    let url = '';
    let frameName = '';
    let isMainFrame = false;
    let frameIndex = -1;
    try {{ url = String(globalThis.location && globalThis.location.href || ''); }} catch (_) {{}}
    try {{ frameName = String(globalThis.name || ''); }} catch (_) {{}}
    try {{ isMainFrame = globalThis === globalThis.top; }} catch (_) {{}}
    try {{
      const frameElement = globalThis.frameElement;
      if (frameElement && frameElement.ownerDocument) {{
        const frames = Array.from(frameElement.ownerDocument.querySelectorAll('iframe,frame'));
        frameIndex = frames.indexOf(frameElement);
        frameName = frameElement.getAttribute('name') || frameElement.id || frameName;
      }}
    }} catch (_) {{}}
    return {{ url, name: frameName, isMainFrame, frameIndex }};
  }};
  const invokeAsync = (payloadArgs, source = sourceInfo()) => new Promise((resolve, reject) => {{
    const dispatch = root[dispatchName];
    if (typeof dispatch !== 'function') {{
      reject(new Error(`binding ${{name}} async dispatch is not available`));
      return;
    }}
    const id = `${{Date.now()}}:${{++root[seqName]}}`;
    root[callbacksName].set(id, {{ resolve, reject }});
    try {{
      dispatch(JSON.stringify({{ id, name, args: payloadArgs, source, callbackSource: sourceInfo() }}));
    }} catch (dispatchError) {{
      root[callbacksName].delete(id);
      reject(dispatchError);
    }}
  }});
  const invokeHttpSync = (payloadArgs, source) => {{
    const body = JSON.stringify({{ name, args: payloadArgs, source }});
    const request = new XMLHttpRequest();
    request.open('POST', endpoint, false);
    request.setRequestHeader('Content-Type', 'text/plain;charset=utf-8');
    request.send(body);
    return parseResponse(request.status, request.responseText);
  }};
  const invokeHttpAsync = (payloadArgs, source) => {{
    const body = JSON.stringify({{ name, args: payloadArgs, source }});
    return fetch(endpoint, {{
      method: 'POST',
      headers: {{ 'Content-Type': 'text/plain;charset=utf-8' }},
      body,
    }}).then(async response => parseResponse(response.status, await response.text()));
  }};
  defineHidden(frameBridgeName, payload => invokeHttpAsync((payload && payload.args) || [], (payload && payload.source) || sourceInfo()));
  if (!root[frameMessageInstalledName]) {{
    defineHidden(frameMessageInstalledName, true);
    root.addEventListener('message', event => {{
      const data = event.data;
      if (!data || data.type !== frameMessageType || data.direction !== 'request' || data.name !== name) return;
      const responseTarget = event.source;
      const respond = () => invokeHttpAsync(data.args || [], data.source || {{}}).then(value => {{
        responseTarget && responseTarget.postMessage({{
          type: frameMessageType,
          direction: 'response',
          id: data.id,
          response: {{ ok: true, value }},
        }}, '*');
      }}, error => {{
        try {{
          responseTarget && responseTarget.postMessage({{
            type: frameMessageType,
            direction: 'response',
            id: data.id,
            response: {{ ok: false, error: String(error && error.message || error) }},
          }}, '*');
        }} catch (_) {{}}
      }});
      root[frameMessageQueueName] = Promise.resolve(root[frameMessageQueueName]).then(respond, respond);
    }});
  }}
  const invokeParentFrame = (payloadArgs, source) => new Promise((resolve, reject) => {{
    const id = `${{Date.now()}}:${{++root[seqName]}}`;
    const listener = event => {{
      const data = event.data;
      if (!data || data.type !== frameMessageType || data.direction !== 'response' || data.id !== id) return;
      root.removeEventListener('message', listener);
      const response = data.response || {{}};
      if (response.ok) resolve(response.value);
      else reject(new Error(String(response.error || `binding ${{name}} failed`)));
    }};
    root.addEventListener('message', listener);
    try {{
      root.parent.postMessage({{
        type: frameMessageType,
        direction: 'request',
        id,
        name,
        args: payloadArgs,
        source,
      }}, '*');
    }} catch (error) {{
      root.removeEventListener('message', listener);
      reject(error);
    }}
  }});
  root[name] = (...args) => {{
    const source = sourceInfo();
    let payloadArgs = args;
    if (wantsHandle) {{
      if (args.length !== 1) throw new Error(`exposeBinding handle mode supports exactly one argument`);
      const handleId = `${{Date.now()}}:${{++root[seqName]}}`;
      root[handleStoreName].set(handleId, args[0]);
      payloadArgs = [{{ [handleMarkerName]: handleId }}];
      return source.isMainFrame ? invokeAsync(payloadArgs, source) : invokeParentFrame(payloadArgs, source);
    }}
    if (!source.isMainFrame) {{
      return invokeParentFrame(payloadArgs, source);
    }}
    try {{
      return invokeHttpSync(payloadArgs, source);
    }} catch (error) {{
      return invokeAsync(payloadArgs, source);
    }}
  }};
  return true;
}})()
"""


def _popup_console_forward_script(binding_name: str, install_name: str, target_marker_name: str) -> str:
    binding_name_json = json.dumps(str(binding_name))
    install_name_json = json.dumps(str(install_name))
    target_marker_json = json.dumps(str(target_marker_name))
    return f"""
(() => {{
  const bindingName = {binding_name_json};
  const installName = {install_name_json};
  const targetMarker = {target_marker_json};
  if (globalThis[installName]) return true;
  const nativeOpen = window.open;
  if (typeof nativeOpen !== 'function') return false;
  Object.defineProperty(globalThis, installName, {{
    configurable: true,
    enumerable: false,
    writable: false,
    value: true,
  }});
  const stringify = value => {{
    try {{
      if (typeof value === 'string') return value;
      if (value === undefined) return 'undefined';
      if (value === null) return 'null';
      return String(value);
    }} catch (_) {{
      return '[object Object]';
    }}
  }};
  const send = (target, type, args) => {{
    const binding = globalThis[bindingName];
    if (typeof binding !== 'function') return;
    let url = '';
    try {{ url = String(target.location && target.location.href || ''); }} catch (_) {{}}
    try {{
      binding({{
        type,
        text: Array.from(args).map(stringify).join(' '),
        location: {{ url, lineNumber: 0, columnNumber: 0 }},
      }});
    }} catch (_) {{}}
  }};
  const installOnTarget = target => {{
    if (!target || target.closed || target[targetMarker]) return;
    Object.defineProperty(target, targetMarker, {{
      configurable: true,
      enumerable: false,
      writable: false,
      value: true,
    }});
    const consoleObject = target.console;
    if (!consoleObject) return;
    for (const [method, type] of [
      ['debug', 'debug'],
      ['error', 'error'],
      ['info', 'info'],
      ['log', 'log'],
      ['warn', 'warning'],
    ]) {{
      const original = consoleObject[method];
      if (typeof original !== 'function') continue;
      Object.defineProperty(consoleObject, method, {{
        configurable: true,
        enumerable: false,
        writable: true,
        value: function(...args) {{
          send(target, type, args);
          return Reflect.apply(original, this, args);
        }},
      }});
    }}
  }};
  Object.defineProperty(window, 'open', {{
    configurable: true,
    enumerable: false,
    writable: true,
    value: function(...args) {{
      const target = Reflect.apply(nativeOpen, this, args);
      try {{ installOnTarget(target); }} catch (_) {{}}
      return target;
    }},
  }});
  return true;
}})()
"""


def _websocket_route_install_script(binding_name: str, *, installed_name: str, deliver_name: str) -> str:
    binding_name_json = json.dumps(str(binding_name))
    installed_name_json = json.dumps(str(installed_name))
    deliver_name_json = json.dumps(str(deliver_name))
    return f"""
(() => {{
  const root = globalThis;
  const installedName = {installed_name_json};
  const deliverName = {deliver_name_json};
  if (root[installedName]) return true;
  const NativeWebSocket = root.WebSocket;
  const bindingName = {binding_name_json};
  if (!NativeWebSocket) return false;
  const sockets = new Map();

  const callBinding = (payload) => {{
    const binding = root[bindingName];
    if (typeof binding !== 'function') return {{ routed: false }};
    return binding(payload) || {{ routed: false }};
  }};

  const makeEvent = (type, props) => {{
    try {{
      if (type === 'message') return new MessageEvent('message', props || {{}});
      if (type === 'close') return new CloseEvent('close', props || {{}});
      return new Event(type);
    }} catch (_) {{
      const event = {{ type }};
      Object.assign(event, props || {{}});
      return event;
    }}
  }};

  const dispatch = (socket, event) => {{
    event.target = event.target || socket;
    event.currentTarget = event.currentTarget || socket;
    const listeners = Array.from(socket.__rwListeners[event.type] || []);
    const propertyHandler = socket[`on${{event.type}}`];
    if (typeof propertyHandler === 'function') propertyHandler.call(socket, event);
    for (const listener of listeners) {{
      if (typeof listener === 'function') listener.call(socket, event);
      else if (listener && typeof listener.handleEvent === 'function') listener.handleEvent(event);
    }}
  }};

  const decodeData = (command) => {{
    if (!command || !command.base64) return command ? command.data : undefined;
    const binary = atob(String(command.data || ''));
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
    if (command.socket && command.socket.binaryType === 'arraybuffer') return bytes.buffer;
    if (typeof Blob === 'function') return new Blob([bytes.buffer]);
    return bytes.buffer;
  }};

  const finishClose = (socket, code, reason) => {{
    if (socket.readyState === RoutedWebSocket.CLOSED) return;
    socket.readyState = RoutedWebSocket.CLOSED;
    sockets.delete(socket.__rwId);
    dispatch(socket, makeEvent('close', {{
      code: code == null ? 1000 : Number(code),
      reason: reason == null ? '' : String(reason),
      wasClean: true,
    }}));
  }};

  const applyCommand = (socket, command) => {{
    if (!socket || !command) return;
    if (command.type === 'protocol') {{
      socket.protocol = command.protocol == null ? '' : String(command.protocol);
      return;
    }}
    if (command.type === 'message') {{
      if (socket.readyState !== RoutedWebSocket.OPEN) return;
      dispatch(socket, makeEvent('message', {{ data: decodeData({{ ...command, socket }}) }}));
      return;
    }}
    if (command.type === 'close') {{
      finishClose(socket, command.code, command.reason);
    }}
  }};

  const applyCommands = (socket, commands) => {{
    for (const command of Array.isArray(commands) ? commands : []) applyCommand(socket, command);
  }};

  const encodeBinaryMessage = (bytes) => {{
    let binary = '';
    for (const byte of bytes) binary += String.fromCharCode(byte);
    return {{ base64: btoa(binary) }};
  }};

  const normalizeProtocols = (protocols) => {{
    if (protocols === undefined) return [];
    if (typeof protocols === 'string') return [protocols];
    try {{
      return Array.from(protocols, item => String(item));
    }} catch (_) {{
      return [];
    }}
  }};

  const validateCloseArguments = (code, reason) => {{
    let closeCode = code == null ? 1000 : Number(code);
    if (code != null && (!Number.isInteger(closeCode) || (closeCode !== 1000 && (closeCode < 3000 || closeCode > 4999)))) {{
      throw new Error(`Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. ${{closeCode}} is neither.`);
    }}
    const closeReason = reason == null ? '' : String(reason);
    return {{ code: closeCode, reason: closeReason }};
  }};

  const blobToArrayBuffer = (blob) => {{
    if (blob && typeof blob.arrayBuffer === 'function') return blob.arrayBuffer();
    return new Promise((resolve, reject) => {{
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.onerror = () => reject(reader.error || new Error('Could not read Blob'));
      reader.readAsArrayBuffer(blob);
    }});
  }};

  function RoutedWebSocket(url, protocols) {{
    const base = root.document?.baseURI || root.location?.href;
    const absoluteUrl = new URL(String(url), base).href.replace(/^http/, 'ws');
    const protocolList = normalizeProtocols(protocols);
    const response = callBinding({{ type: 'create', url: absoluteUrl, protocols: protocolList }});
    if (!response || !response.routed) {{
      return protocols === undefined ? new NativeWebSocket(url) : new NativeWebSocket(url, protocols);
    }}
    const socket = Object.create(RoutedWebSocket.prototype);
    socket.__rwId = String(response.id);
    socket.__rwListeners = Object.create(null);
    socket.url = absoluteUrl;
    socket.readyState = RoutedWebSocket.CONNECTING;
    socket.bufferedAmount = 0;
    socket.extensions = '';
    socket.protocol = response.protocol == null ? '' : String(response.protocol);
    socket.binaryType = 'blob';
    socket.onopen = null;
    socket.onmessage = null;
    socket.onerror = null;
    socket.onclose = null;
    sockets.set(socket.__rwId, socket);
    setTimeout(() => {{
      if (socket.readyState !== RoutedWebSocket.CONNECTING) return;
      socket.readyState = RoutedWebSocket.OPEN;
      applyCommands(socket, response.commands);
      if (socket.readyState === RoutedWebSocket.OPEN) dispatch(socket, makeEvent('open'));
    }}, 0);
    return socket;
  }}

  Object.defineProperties(RoutedWebSocket, {{
    CONNECTING: {{ value: 0 }},
    OPEN: {{ value: 1 }},
    CLOSING: {{ value: 2 }},
    CLOSED: {{ value: 3 }},
  }});
  Object.defineProperties(RoutedWebSocket.prototype, {{
    CONNECTING: {{ value: 0 }},
    OPEN: {{ value: 1 }},
    CLOSING: {{ value: 2 }},
    CLOSED: {{ value: 3 }},
  }});

  RoutedWebSocket.prototype.addEventListener = function(type, listener) {{
    (this.__rwListeners[String(type)] ||= []).push(listener);
  }};
  RoutedWebSocket.prototype.removeEventListener = function(type, listener) {{
    const listeners = this.__rwListeners[String(type)] || [];
    this.__rwListeners[String(type)] = listeners.filter((item) => item !== listener);
  }};
  RoutedWebSocket.prototype.dispatchEvent = function(event) {{
    dispatch(this, event);
    return true;
  }};
  RoutedWebSocket.prototype.send = function(data) {{
    if (this.readyState !== RoutedWebSocket.OPEN) throw new Error('WebSocket is not open');
    const sendMessage = (message) => {{
      const response = callBinding({{ type: 'message', id: this.__rwId, message }});
      applyCommands(this, response && response.commands);
    }};
    if (typeof Blob === 'function' && data instanceof Blob) {{
      const socket = this;
      const size = Number(data.size) || 0;
      socket.bufferedAmount += size;
      blobToArrayBuffer(data).then((buffer) => {{
        socket.bufferedAmount = Math.max(0, socket.bufferedAmount - size);
        if (socket.readyState !== RoutedWebSocket.OPEN) return;
        sendMessage(encodeBinaryMessage(new Uint8Array(buffer)));
      }}).catch(() => {{
        socket.bufferedAmount = Math.max(0, socket.bufferedAmount - size);
        if (socket.readyState === RoutedWebSocket.OPEN) dispatch(socket, makeEvent('error'));
      }});
      return;
    }}
    let message = data;
    if (message instanceof ArrayBuffer) {{
      message = encodeBinaryMessage(new Uint8Array(message));
    }} else if (ArrayBuffer.isView(message)) {{
      message = encodeBinaryMessage(new Uint8Array(message.buffer, message.byteOffset, message.byteLength));
    }} else {{
      message = String(message);
    }}
    sendMessage(message);
  }};
  RoutedWebSocket.prototype.close = function(code, reason) {{
    if (this.readyState === RoutedWebSocket.CLOSING || this.readyState === RoutedWebSocket.CLOSED) return;
    const close = validateCloseArguments(code, reason);
    this.readyState = RoutedWebSocket.CLOSING;
    const response = callBinding({{
      type: 'close',
      id: this.__rwId,
      code: close.code,
      reason: close.reason,
    }});
    applyCommands(this, response && response.commands);
    finishClose(this, close.code, close.reason);
  }};

  Object.defineProperty(root, deliverName, {{
    configurable: true,
    enumerable: false,
    writable: true,
    value: (id, commands) => {{
    applyCommands(sockets.get(String(id)), commands);
    }},
  }});
  root.WebSocket = RoutedWebSocket;
  Object.defineProperty(root, installedName, {{
    configurable: true,
    enumerable: false,
    writable: true,
    value: true,
  }});
  return true;
}})()
"""


def _load_har_entries(path: Any, *, method: str = "route_from_har") -> dict[tuple[str, str], dict[str, Any]]:
    har_path = Path(str(path))
    if not har_path.exists():
        raise Error(f"{method}: ENOENT: no such file or directory, open '{har_path}'")
    attachments: dict[str, bytes] = {}
    zipfile = _api.zipfile
    try:
        if zipfile.is_zipfile(har_path):
            with zipfile.ZipFile(har_path) as archive:
                names = archive.namelist()
                har_names = [name for name in names if name.endswith(".har")]
                if not har_names:
                    raise Error("HAR archive does not contain a .har file")
                har_name = "har.har" if "har.har" in har_names else har_names[0]
                har = json.loads(archive.read(har_name).decode("utf-8"))
                attachments = {
                    name: archive.read(name)
                    for name in names
                    if name != har_name and not name.endswith("/")
                }
        else:
            har = json.loads(har_path.read_text(encoding="utf-8"))
            for sidecar in har_path.parent.iterdir():
                if sidecar.is_file() and sidecar.name != har_path.name:
                    try:
                        attachments[sidecar.name] = sidecar.read_bytes()
                    except OSError:
                        continue
    except json.JSONDecodeError as exc:
        raise Error(f"invalid HAR file: {exc}") from exc
    except zipfile.BadZipFile as exc:
        raise Error(f"invalid HAR archive: {exc}") from exc
    entries = har.get("log", {}).get("entries", [])
    if not isinstance(entries, list):
        raise Error("HAR file does not contain log.entries")
    by_request: dict[tuple[str, str], dict[str, Any]] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        request = entry.get("request")
        response = entry.get("response")
        if not isinstance(request, dict) or not isinstance(response, dict):
            continue
        method = str(request.get("method") or "GET").upper()
        url = str(request.get("url") or "")
        if url:
            if attachments:
                entry = copy.deepcopy(entry)
                entry["_rustwright_har_attachments"] = attachments
            by_request[(method, url)] = entry
    return by_request


def _har_response_parts(entry: dict[str, Any]) -> tuple[int, dict[str, str], bytes, Optional[str]]:
    response = entry.get("response") if isinstance(entry, dict) else {}
    if not isinstance(response, dict):
        response = {}
    status = int(response.get("status") or 200)
    headers: dict[str, str] = {}
    for header in response.get("headers") or []:
        if not isinstance(header, dict):
            continue
        name = str(header.get("name") or "")
        if not name:
            continue
        if name.lower() in {"content-length", "content-encoding", "transfer-encoding"}:
            continue
        headers[name] = str(header.get("value") or "")
    content = response.get("content") if isinstance(response.get("content"), dict) else {}
    text = content.get("text") if isinstance(content, dict) else None
    encoding = str(content.get("encoding") or "").lower() if isinstance(content, dict) else ""
    mime_type = str(content.get("mimeType") or "") if isinstance(content, dict) else ""
    attachment_name = str(content.get("_file") or "") if isinstance(content, dict) else ""
    attachments = entry.get("_rustwright_har_attachments") if isinstance(entry, dict) else None
    if attachment_name and isinstance(attachments, dict) and attachment_name in attachments:
        body = attachments[attachment_name]
    elif text is None:
        body = b""
    elif encoding == "base64":
        body = base64.b64decode(str(text))
    else:
        body = str(text).encode("utf-8")
    return status, headers, body, mime_type or None


def _make_har_route_handler(
    har: Any,
    *,
    not_found: Optional[str] = None,
    update: bool = False,
    method: str = "route_from_har",
) -> Callable[["Route", Request], None]:
    if update:
        def update_handler(route: "Route", request: Request) -> None:
            route.continue_()

        return update_handler
    not_found_mode = "abort" if not_found is None or str(not_found).replace("-", "_").lower() == "abort" else "fallback"
    entries = _load_har_entries(har, method=method)

    def handler(route: "Route", request: Request) -> None:
        entry = entries.get(((request.method or "GET").upper(), request.url))
        if entry is None:
            if not_found_mode == "fallback":
                route.continue_()
            else:
                route.abort("failed")
            return
        status, headers, body, content_type = _har_response_parts(entry)
        route.fulfill(status=status, headers=headers, body=body, content_type=content_type)

    return handler


def _har_header_array(headers: Optional[dict[str, str]]) -> list[dict[str, str]]:
    return [{"name": str(name), "value": str(value)} for name, value in (headers or {}).items()]


def _har_query_array(url: str) -> list[dict[str, str]]:
    parsed = url_parse.urlsplit(url)
    return [{"name": name, "value": value} for name, value in url_parse.parse_qsl(parsed.query, keep_blank_values=True)]


def _har_post_data(request: Request) -> Optional[dict[str, Any]]:
    post_data = request.post_data_buffer
    if post_data is None:
        return None
    mime_type = ""
    for name, value in request.headers.items():
        if name.lower() == "content-type":
            mime_type = value
            break
    try:
        text = post_data.decode("utf-8")
        return {"mimeType": mime_type, "text": text}
    except UnicodeDecodeError:
        return {"mimeType": mime_type, "text": base64.b64encode(post_data).decode("ascii"), "encoding": "base64"}


def _default_har_content_mode(path: str | Path) -> str:
    return "attach" if Path(path).suffix.lower() == ".zip" else "embed"


def _normalize_har_content_mode(value: Any, *, path: str | Path, allow_omit: bool, label: str) -> str:
    if value is None:
        return _default_har_content_mode(path)
    normalized = str(value).replace("-", "_").lower()
    allowed = {"attach", "embed"}
    if allow_omit:
        allowed.add("omit")
    if normalized not in allowed:
        expected = "embed|attach|omit" if allow_omit else "embed|attach"
        raise Error(f"{label}: expected one of ({expected})")
    return normalized


def _normalize_har_mode(value: Any, *, label: str) -> str:
    if value is None:
        return "full"
    normalized = str(value).replace("-", "_").lower()
    if normalized not in {"full", "minimal"}:
        raise Error(f"{label}: expected one of (full|minimal)")
    return normalized


def _normalize_wait_for_selector_state(value: Any, *, method: str) -> str:
    if value is None:
        return "visible"
    normalized = str(value)
    if normalized not in {"attached", "detached", "visible", "hidden"}:
        raise Error(f"{method}: state: expected one of (attached|detached|visible|hidden)")
    return normalized


def _normalize_element_handle_wait_state(value: Any) -> str:
    normalized = str(value)
    if normalized not in {"visible", "hidden", "stable", "enabled", "disabled", "editable"}:
        raise Error(
            "ElementHandle.wait_for_element_state: state: expected one of "
            "(visible|hidden|stable|enabled|disabled|editable)"
        )
    return normalized


def _normalize_lifecycle_state(
    value: Any,
    *,
    label: str,
    method: Optional[str] = None,
    empty_means_load: bool = False,
) -> str:
    if value is None or (empty_means_load and value == ""):
        return "load"
    normalized = str(value)
    if normalized not in {"load", "domcontentloaded", "networkidle", "commit"}:
        prefix = f"{method}: " if method else ""
        raise Error(f"{prefix}{label}: expected one of (load|domcontentloaded|networkidle|commit)")
    return normalized


def _playwright_type_name(value: Any) -> str:
    if value is None:
        return "undefined"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, str):
        return "string"
    if isinstance(value, (int, float)):
        return "number"
    return "object"


def _to_milliseconds(value: Any) -> Any:
    return value / timedelta(milliseconds=1) if isinstance(value, timedelta) else value


def _normalize_wait_timeout(value: Any, *, method: str) -> float:
    timeout = _normalize_float_option(value, method=method, name="wait_timeout")
    return 1.0 if timeout < 0 else timeout


def _format_timeout_value(value: float) -> str:
    return str(int(value)) if float(value).is_integer() else str(value)


def _normalize_timeout_option(value: Any, *, default: float, method: str) -> tuple[float, str]:
    if value is None:
        timeout = _validate_timeout_value(default, method=method)
    else:
        timeout = _validate_timeout_value(value, method=method)
    effective_timeout = 1.0 if timeout < 0 else timeout
    return effective_timeout, _format_timeout_value(timeout)


def _validate_timeout_value(value: Any, *, method: str) -> float:
    return _normalize_float_option(value, method=method, name="timeout")


def _page_is_paused(page: "Page") -> bool:
    debugger = getattr(getattr(page, "_context", None), "_debugger", None)
    return getattr(debugger, "_pause_resume_token", None) is not None


def _effective_default_timeout_value(page: "Page") -> Any:
    if _page_is_paused(page):
        return 0
    value = getattr(page, "_default_timeout", 30_000.0)
    if value is not None:
        return value
    context = getattr(page, "_context", None)
    context_value = getattr(context, "_default_timeout", None) if context is not None else None
    if context_value is not None:
        return context_value
    return 30_000.0


def _effective_navigation_timeout_value(page: "Page", timeout: Any) -> Any:
    if timeout is not None:
        return timeout
    if _page_is_paused(page):
        return 0
    value = getattr(page, "_default_navigation_timeout", None)
    if value is not None:
        return value
    context = getattr(page, "_context", None)
    context_value = getattr(context, "_default_navigation_timeout", None) if context is not None else None
    if context_value is not None:
        return context_value
    return _effective_default_timeout_value(page)


def _navigation_timeout_for_method(page: "Page", timeout: Any, *, method: str) -> float:
    return _validate_timeout_value(_effective_navigation_timeout_value(page, timeout), method=method)


def _default_timeout_for_method(page: "Page", timeout: Any, *, method: str) -> float:
    return _validate_timeout_value(
        _effective_default_timeout_value(page) if timeout is None else timeout,
        method=method,
    )


def _event_timeout_for_target(target: Any, timeout: Any, *, method: str) -> tuple[Optional[float], str]:
    if timeout is None:
        page = target if target.__class__.__name__ == "Page" else getattr(target, "_page", None)
        if page is not None:
            raw_timeout = _effective_default_timeout_value(page)
        else:
            raw_timeout = getattr(target, "_default_timeout", 30_000.0)
    else:
        raw_timeout = timeout
    timeout_ms = _validate_timeout_value(raw_timeout, method=method)
    return (None if timeout_ms == 0 else max(timeout_ms, 1.0)), _format_timeout_value(timeout_ms)


def _event_timeout_message(event: str, timeout_display: str) -> str:
    return f'Timeout {timeout_display}ms exceeded while waiting for event "{event}"'


def _event_deadline_for_target(target: Any, timeout: Any, *, method: str) -> tuple[Optional[float], str]:
    timeout_ms, timeout_display = _event_timeout_for_target(target, timeout, method=method)
    return (None if timeout_ms is None else time.monotonic() + (timeout_ms / 1000)), timeout_display


def _owner_is_closed(owner: Any) -> bool:
    try:
        is_closed = getattr(owner, "is_closed", None)
        if callable(is_closed):
            return bool(is_closed())
    except Exception:
        return False
    return bool(getattr(owner, "_closed", False))


def _event_close_error(owner: Any) -> Error:
    if isinstance(owner, Page) or getattr(owner, "_disconnecting_over_cdp", False):
        return Error(owner._closed_reason or _TARGET_CLOSED_MESSAGE)
    return Error(_TARGET_CLOSED_MESSAGE)


def _raise_if_owner_closed(owner: Any, *, use_close_reason: bool = False, method: Optional[str] = None) -> None:
    if _owner_is_closed(owner):
        if use_close_reason and method is None:
            raise _event_close_error(owner)
        close_reason = getattr(owner, "_closed_reason", None)
        if use_close_reason and close_reason:
            raise Error(str(close_reason))
        message = _TARGET_CLOSED_MESSAGE if method is None else f"{method}: {_TARGET_CLOSED_MESSAGE}"
        raise TargetClosedError(message)


def _raise_if_owner_unavailable(
    owner: Any,
    *,
    reject_on_crash: bool = True,
    use_close_reason: bool = False,
    method: Optional[str] = None,
) -> None:
    if reject_on_crash and getattr(owner, "__class__", None).__name__ == "Page" and bool(getattr(owner, "_crashed", False)):
        raise Error("Page crashed")
    _raise_if_owner_closed(owner, use_close_reason=use_close_reason, method=method)


def _check_event_owner(owner: Any, timeout: Optional[_Milliseconds]) -> bool:
    if not isinstance(owner, (Page, BrowserContext, Browser)):
        return True
    context = getattr(owner, "_context", owner)
    for target in (owner, context, getattr(context, "_browser", None)):
        if _owner_is_closed(target) or getattr(target, "_disconnected_emitted", False):
            limit, _ = _event_timeout_for_target(owner, timeout, method=f"{type(owner).__name__}.wait_for_event")
            if limit is None:
                raise TargetClosedError(getattr(target, "_closed_reason", None) or _TARGET_CLOSED_MESSAGE)
            return False
    return True


def _prepare_owner_event_rejection(owner: Any) -> None:
    if getattr(owner, "__class__", None).__name__ != "Page":
        return
    ensure_crash_thread = getattr(owner, "_ensure_crash_thread", None)
    if callable(ensure_crash_thread):
        ensure_crash_thread()


def _event_wait_step(remaining: float, owner: Any = None) -> float:
    if owner is None:
        return remaining
    # The waiter may already hold an event from before the close.
    if not _owner_is_closed(owner):
        _prepare_owner_event_rejection(owner)
    return min(remaining, 50.0)


def _join_thread(thread: threading.Thread, timeout: Optional[float] = None) -> None:
    if thread.is_alive():
        hand_over()
        thread.join(timeout)


def _sleep(seconds: float) -> None:
    hand_over()
    time.sleep(seconds)


def _sleep_until_next_poll(deadline: float, interval: float = 0.02) -> None:
    _check_action_cancelled()
    remaining = deadline - time.monotonic()
    if remaining > 0:
        _sleep(min(interval, remaining))
    _check_action_cancelled()


def _actionability_probe_timeout(remaining_ms: float, timeout_disabled: bool = False) -> float:
    # Budget a single actionability/state probe with the full remaining action time rather
    # than a small fixed cap. A cap shorter than one remote-CDP round trip made every probe
    # time out and abort the action while the outer deadline was still far away (observed on
    # click/select_option over connect_over_cdp attach). Polling cadence is driven by
    # _sleep_until_next_poll, not this bound, so widening it does not busy-loop. For an
    # infinite wait (timeout<=0) keep a bounded cadence so owner-availability and locator
    # handlers are still re-checked periodically.
    if timeout_disabled:
        return min(remaining_ms, 1_000.0)
    return max(remaining_ms, 1.0)


def _owner_event_pump_threads(owner: Any) -> "set[threading.Thread]":
    pumps: set[threading.Thread] = set()
    pump = getattr(owner, "_event_pump_thread", None)
    if pump is not None:
        pumps.add(pump)
    try:
        pages = getattr(owner, "pages", None)
    except Exception:
        pages = None
    if isinstance(pages, (list, tuple)):
        for page in pages:
            page_pump = getattr(page, "_event_pump_thread", None)
            if page_pump is not None:
                pumps.add(page_pump)
    return pumps


def _wait_for_ready_event_or_owner_close(
    ready: threading.Event,
    owner: Any,
    event: str,
    timeout_ms: Optional[float],
    timeout_display: str,
    *,
    deadline: Any = _UNSET,
) -> None:
    if owner is not None and threading.current_thread() in _owner_event_pump_threads(owner):
        # This wait's event is delivered by one of the owner's event pump
        # threads: the page's own pump, or — for a BrowserContext owner — the
        # pump of any of its pages. Blocking that same thread here means the
        # event can never be dispatched: fail fast instead of deadlocking
        # until timeout. Waits issued from an unrelated page's pump thread
        # stay allowed — their events arrive on the owner's own pumps and do
        # complete.
        raise Error(
            f"cannot wait for event {event!r} from inside one of the owner's "
            "event handlers: the handler runs on an event pump thread that "
            "delivers the event, so the wait would deadlock; capture the "
            "event inside the handler instead"
        )
    if owner is not None:
        _prepare_owner_event_rejection(owner)
    if deadline is _UNSET:
        deadline = None if timeout_ms is None else time.monotonic() + (timeout_ms / 1000)
    while True:
        if owner is not None:
            _raise_if_owner_unavailable(owner, use_close_reason=True)
        if deadline is None:
            wait_timeout = 0.05
        else:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(_event_timeout_message(event, timeout_display))
            wait_timeout = min(remaining, 0.05)
        if ready.is_set():
            return
        hand_over()
        if ready.wait(wait_timeout):
            return


_WAIT_FOR_FUNCTION_RAF_POLL_INTERVAL = 0.01
_FRAME_DETACH_CHECK_TIMEOUT_MS = 1000.0


def _normalize_wait_for_function_polling(value: Any, *, method: str) -> float:
    if value is None or value == "raf":
        return _WAIT_FOR_FUNCTION_RAF_POLL_INTERVAL
    if isinstance(value, str):
        raise Error(f"Unknown polling option: {value}")
    interval = _normalize_float_option(value, method=method, name="polling_interval")
    if interval <= 0:
        raise Error(f"{method}: Cannot poll with non-positive interval: {value}")
    return interval / 1000


def _normalize_geolocation_option(value: Any, *, method: str) -> dict[str, float]:
    if not isinstance(value, dict):
        raise Error(f"{method}: geolocation: expected object, got {_playwright_type_name(value)}")

    def read_number(name: str) -> float:
        raw = value.get(name)
        if isinstance(raw, bool) or not isinstance(raw, (int, float)):
            raise Error(f"{method}: geolocation.{name}: expected float, got {_playwright_type_name(raw)}")
        return float(raw)

    longitude = read_number("longitude")
    latitude = read_number("latitude")
    if not -180 <= longitude <= 180:
        raise Error(f"{method}: geolocation.longitude: precondition -180 <= LONGITUDE <= 180 failed.")
    if not -90 <= latitude <= 90:
        raise Error(f"{method}: geolocation.latitude: precondition -90 <= LATITUDE <= 90 failed.")

    normalized: dict[str, float] = {"latitude": latitude, "longitude": longitude}
    if "accuracy" in value:
        accuracy = read_number("accuracy")
        if accuracy < 0:
            raise Error(f"{method}: geolocation.accuracy: precondition 0 <= ACCURACY failed.")
        normalized["accuracy"] = accuracy
    return normalized


def _playwright_integer_type_name(value: Any) -> str:
    if isinstance(value, float) and not value.is_integer():
        return f"float {value}"
    return _playwright_type_name(value)


def _normalize_size_option(value: Any, *, method: str, name: str, field_prefix: Optional[str] = None) -> dict[str, int]:
    if not isinstance(value, dict):
        raise Error(f"{method}: {name}: expected object, got {_playwright_type_name(value)}")
    prefix = field_prefix or name

    def read_integer(field: str) -> int:
        raw = value.get(field)
        if isinstance(raw, bool) or not isinstance(raw, (int, float)) or (isinstance(raw, float) and not raw.is_integer()):
            raise Error(
                f"{method}: {prefix}.{field}: expected integer, got {_playwright_integer_type_name(raw)}"
            )
        return int(raw)

    return {"width": read_integer("width"), "height": read_integer("height")}


def _normalize_float_option(value: Any, *, method: str, name: str) -> float:
    if name in {"timeout", "wait_timeout", "delay", "slow_mo", "polling_interval"}:
        value = _to_milliseconds(value)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise Error(f"{method}: {name}: expected float, got {_playwright_type_name(value)}")
    return float(value)


def _normalize_integer_option(value: Any, *, method: str, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or (isinstance(value, float) and not value.is_integer()):
        raise Error(f"{method}: {name}: expected integer, got {_playwright_integer_type_name(value)}")
    return int(value)


def _capture_aria(page, locator, method, boxes, depth, mode, timeout, as_json, *, asynchronous=False):
    if mode not in (None, "ai", "default"):
        raise Error(f"{method}: mode: expected one of (ai|default)")
    if depth is not None:
        depth = _normalize_integer_option(depth, method=method, name="depth")
    if boxes is not None:
        boxes = _normalize_boolean_option(boxes, method=method, name="boxes")
    timeout_ms = _default_timeout_for_method(page, timeout, method=method)
    if locator is not None:
        locator._check_selector_input(method)
    try:
        result = _call_with_method_prefix(
            method, page._core.aria_snapshot, locator._selector if locator is not None else None,
            boxes or False, depth, mode == "ai", timeout_ms, as_json,
            **(locator._frame_args() if locator is not None else {}), **_action_cancel_kwargs(),
            asynchronous=asynchronous,
        )
    except TimeoutError as exc:
        if getattr(exc, "_rustwright_wait_log", None):
            raise
        log = locator._waiting_log() if locator is not None else ""
        raise _copy_wire_error_metadata(exc, TimeoutError(f"{_method_timeout_error(method, timeout_ms)}{log}")) from None
    if asynchronous:
        return result, timeout_ms
    return json.loads(result) if as_json else result


_ACTION_MODIFIERS = {"Alt", "Control", "ControlOrMeta", "Meta", "Shift"}


def _normalize_action_delay(value: Any, *, method: str) -> Optional[float]:
    if value is None:
        return None
    return _normalize_float_option(value, method=method, name="delay")


def _normalize_action_click_count(value: Any, *, method: str) -> Optional[int]:
    if value is None:
        return None
    return _normalize_integer_option(value, method=method, name="click_count")


def _normalize_action_steps(value: Any, *, method: str) -> Optional[int]:
    if value is None:
        return None
    return _normalize_integer_option(value, method=method, name="steps")


def _normalize_action_boolean(value: Any, *, method: str, name: str) -> Optional[bool]:
    if value is None:
        return None
    return _normalize_boolean_option(value, method=method, name=name)


def _normalize_action_button(value: Any, *, method: str) -> Optional[str]:
    if value is None:
        return None
    normalized = str(value)
    if normalized not in {"left", "right", "middle"}:
        raise Error(f"{method}: button: expected one of (left|right|middle)")
    return normalized


def _normalize_action_position(value: Any, *, method: str, prefix: str = "position") -> Optional[dict[str, float]]:
    if value is None:
        return None
    if not isinstance(value, dict):
        raise Error(f"{method}: {prefix}: expected object, got {_playwright_type_name(value)}")
    return {
        "x": _normalize_float_option(value.get("x", 0), method=method, name=f"{prefix}.x"),
        "y": _normalize_float_option(value.get("y", 0), method=method, name=f"{prefix}.y"),
    }


def _normalize_action_modifiers(value: Any, *, method: str) -> Optional[list[str]]:
    if value is None:
        return None
    if isinstance(value, (str, bytes)) or not isinstance(value, collections.abc.Iterable):
        raise Error(f"{method}: modifiers: expected array, got {_playwright_type_name(value)}")
    normalized: list[str] = []
    for index, modifier in enumerate(value):
        if not isinstance(modifier, str) or modifier not in _ACTION_MODIFIERS:
            raise Error(f"{method}: modifiers[{index}]: expected one of (Alt|Control|ControlOrMeta|Meta|Shift)")
        normalized.append(modifier)
    return normalized


def _normalize_boolean_option(value: Any, *, method: str, name: str) -> bool:
    if not isinstance(value, bool):
        raise Error(f"{method}: {name}: expected boolean, got {_playwright_type_name(value)}")
    return value


def _normalize_string_option(value: Any, *, method: str, name: str) -> str:
    if not isinstance(value, str):
        raise Error(f"{method}: {name}: expected string, got {_playwright_type_name(value)}")
    return value


def _normalize_selector_option(value: Any, *, method: str, missing_type_error: Optional[str] = None) -> str:
    if value is None and missing_type_error is not None:
        raise TypeError(missing_type_error)
    return _normalize_string_option(value, method=method, name="selector")


def _normalize_required_string_argument(
    value: Any,
    *,
    method: str,
    name: str,
    missing_type_error: Optional[str] = None,
) -> str:
    if value is None and missing_type_error is not None:
        raise TypeError(missing_type_error)
    return _normalize_string_option(value, method=method, name=name)


def _normalize_choice_option(
    value: Any,
    *,
    method: str,
    name: str,
    allowed: set[str],
    choices: str,
    no_override: bool = False,
) -> Optional[str]:
    normalized = str(value)
    if no_override and normalized in {"null", "no-override"}:
        return None
    if normalized not in allowed:
        raise Error(f"{method}: {name}: expected one of ({choices})")
    return normalized


def _normalize_page_emulation_options(options: Dict[str, Any], *, method: str) -> None:
    if "viewport" in options and options["viewport"] is not None:
        options["viewport"] = _normalize_size_option(options["viewport"], method=method, name="viewport")
    if "screen" in options and options["screen"] is not None:
        options["screen"] = _normalize_size_option(options["screen"], method=method, name="screen")
    if "device_scale_factor" in options and options["device_scale_factor"] is not None:
        options["device_scale_factor"] = _normalize_float_option(
            options["device_scale_factor"],
            method=method,
            name="device_scale_factor",
        )


def _no_viewport(options: Dict[str, Any]) -> bool:
    value = _option_value(options, "no_viewport", "noViewport")
    return bool(options.get("noDefaultViewport") if value is None else value)


def _validate_no_viewport_device_options(options: Dict[str, Any], *, method: str) -> None:
    if not _no_viewport(options):
        return
    if _option_value(options, "device_scale_factor", "deviceScaleFactor") is not None:
        raise Error(f'{method}: "deviceScaleFactor" option is not supported with null "viewport"')
    if _option_value(options, "is_mobile", "isMobile"):
        raise Error(f'{method}: "isMobile" option is not supported with null "viewport"')


def _normalize_context_environment_options(options: Dict[str, Any], *, method: str) -> None:
    string_options = (
        ("base_url", "baseURL", "base_url"),
        ("user_agent", "userAgent", "user_agent"),
        ("locale", None, "locale"),
        ("timezone_id", "timezoneId", "timezone_id"),
    )
    for snake_name, camel_name, public_name in string_options:
        for key in (snake_name, camel_name):
            if key is not None and key in options and options[key] is not None:
                options[key] = _normalize_string_option(options[key], method=method, name=public_name)

    boolean_options = (
        ("ignore_https_errors", "ignoreHTTPSErrors", "ignore_https_errors"),
        ("bypass_csp", "bypassCSP", "bypass_csp"),
        ("java_script_enabled", "javaScriptEnabled", "java_script_enabled"),
        ("offline", None, "offline"),
        ("is_mobile", "isMobile", "is_mobile"),
        ("has_touch", "hasTouch", "has_touch"),
        ("strict_selectors", "strictSelectors", "strict_selectors"),
    )
    for snake_name, camel_name, public_name in boolean_options:
        for key in (snake_name, camel_name):
            if key is not None and key in options and options[key] is not None:
                options[key] = _normalize_boolean_option(options[key], method=method, name=public_name)

    media_options = (
        (
            "color_scheme",
            "colorScheme",
            "color_scheme",
            {"dark", "light", "no-preference"},
            "dark|light|no-preference|no-override",
        ),
        (
            "reduced_motion",
            "reducedMotion",
            "reduced_motion",
            {"reduce", "no-preference"},
            "reduce|no-preference|no-override",
        ),
        (
            "forced_colors",
            "forcedColors",
            "forced_colors",
            {"active", "none"},
            "active|none|no-override",
        ),
        (
            "contrast",
            None,
            "contrast",
            {"no-preference", "more"},
            "no-preference|more|no-override",
        ),
    )
    for snake_name, camel_name, public_name, allowed, choices in media_options:
        for key in (snake_name, camel_name):
            if key is not None and key in options and options[key] is not None:
                options[key] = _normalize_choice_option(
                    options[key],
                    method=method,
                    name=public_name,
                    allowed=allowed,
                    choices=choices,
                    no_override=True,
                )

    for key in ("service_workers", "serviceWorkers"):
        if key in options and options[key] is not None:
            options[key] = _normalize_choice_option(
                options[key],
                method=method,
                name="service_workers",
                allowed={"allow", "block"},
                choices="allow|block",
            )
    _validate_no_viewport_device_options(options, method=method)


def _check_extra_header(name: str, value: Any, method: str) -> None:
    if not isinstance(value, str):
        actual = "object" if value is None else _playwright_type_name(value)
        raise Error(f'{method}: Expected value of header "{name}" to be String, but "{actual}" is found.')


def _normalize_extra_http_headers_options(options: Dict[str, Any], *, method: str) -> None:
    headers_key: Optional[str] = None
    if "extra_http_headers" in options:
        headers_key = "extra_http_headers"
    elif "extraHTTPHeaders" in options:
        headers_key = "extraHTTPHeaders"
    if headers_key is None or options[headers_key] is None:
        return
    headers = options[headers_key]
    normalized: dict[str, Any] = {}
    try:
        items = headers.items()
    except AttributeError as exc:
        if method == "Browser.new_page":
            raise AttributeError(f"{method}: {exc}") from None
        raise
    for index, (name, value) in enumerate(items):
        if not isinstance(name, str):
            raise Error(
                f"{method}: extraHTTPHeaders[{index}].name: expected string, got {_playwright_type_name(name)}"
            )
        if method != "APIRequest.new_context":
            _check_extra_header(name, value, method)
        elif value is not None and not isinstance(value, str):
            raise Error(
                f"{method}: extraHTTPHeaders[{index}].value: expected string, got {_playwright_type_name(value)}"
            )
        if value is not None:
            normalized[name] = value
    options[headers_key] = normalized


def _normalize_set_extra_http_headers(headers: Any, *, method: str) -> dict[str, str]:
    items = headers.items()
    normalized: dict[str, str] = {}
    for index, (name, value) in enumerate(items):
        if not isinstance(name, str):
            actual = "object" if name is None else _playwright_type_name(name)
            raise Error(f"{method}: headers[{index}].name: expected string, got {actual}")
        if method.endswith(".set_extra_http_headers"):
            _check_extra_header(name, value, method)
        elif value is not None and not isinstance(value, str):
            raise Error(f"{method}: headers[{index}].value: expected string, got {_playwright_type_name(value)}")
        if value is not None:
            normalized[name] = value
    return normalized


def _normalize_connect_headers(headers: Any, *, method: str) -> dict[str, str]:
    items = headers.items()
    normalized: dict[str, str] = {}
    for index, (name, value) in enumerate(items):
        if not isinstance(name, str):
            raise Error(f"{method}: headers[{index}].name: expected string, got {_playwright_type_name(name)}")
        if value is not None and not isinstance(value, str):
            raise Error(f"{method}: headers[{index}].value: expected string, got {_playwright_type_name(value)}")
        if value is not None:
            normalized[name] = value
    return normalized


def _normalize_http_credentials_options(options: Dict[str, Any], *, method: str) -> None:
    credentials_key: Optional[str] = None
    if "http_credentials" in options:
        credentials_key = "http_credentials"
    elif "httpCredentials" in options:
        credentials_key = "httpCredentials"
    if credentials_key is None or options[credentials_key] is None:
        return
    credentials = options[credentials_key]
    if not isinstance(credentials, dict):
        raise Error(f"{method}: http_credentials: expected object, got {_playwright_type_name(credentials)}")
    normalized = dict(credentials)
    for field in ("username", "password"):
        normalized[field] = _normalize_string_option(
            normalized.get(field),
            method=method,
            name=f"httpCredentials.{field}",
        )
    if normalized.get("origin") is not None:
        normalized["origin"] = _normalize_string_option(
            normalized.get("origin"),
            method=method,
            name="httpCredentials.origin",
        )
    if normalized.get("send") is not None:
        normalized["send"] = _normalize_choice_option(
            normalized.get("send"),
            method=method,
            name="httpCredentials.send",
            allowed={"always", "unauthorized"},
            choices="always|unauthorized",
        )
    options[credentials_key] = normalized


def _normalize_client_certificate_bytes(value: Any, *, method: str, name: str) -> bytes:
    if isinstance(value, bytearray):
        return bytes(value)
    if isinstance(value, bytes):
        return value
    raise Error(f"{method}: {name}: expected buffer, got {_playwright_type_name(value)}")


def _normalize_client_certificate_path(value: Any, *, method: str, name: str) -> str:
    if isinstance(value, Path):
        return str(value)
    if isinstance(value, str):
        return value
    raise Error(f"{method}: {name}: expected string, got {_playwright_type_name(value)}")


def _normalize_client_certificate_entry(entry: Any, *, index: int, method: str) -> dict[str, Any]:
    if not isinstance(entry, dict):
        raise Error(f"{method}: client_certificates[{index}]: expected object, got {_playwright_type_name(entry)}")
    origin = entry.get("origin")
    if not origin:
        raise Error(f"{method}: clientCertificates.origin is required")
    normalized: dict[str, Any] = {
        "origin": _url_origin(_normalize_string_option(origin, method=method, name=f"clientCertificates[{index}].origin"))
    }
    passphrase = entry.get("passphrase")
    if passphrase is not None:
        normalized["passphrase"] = _normalize_string_option(
            passphrase,
            method=method,
            name=f"clientCertificates[{index}].passphrase",
        )

    cert = entry.get("cert")
    key = entry.get("key")
    pfx = entry.get("pfx")
    cert_path = entry.get("certPath", entry.get("cert_path"))
    key_path = entry.get("keyPath", entry.get("key_path"))
    pfx_path = entry.get("pfxPath", entry.get("pfx_path"))
    has_cert = cert is not None or cert_path is not None
    has_key = key is not None or key_path is not None
    has_pfx = pfx is not None or pfx_path is not None
    if not has_cert and not has_key and not has_pfx:
        raise Error(f"{method}: None of cert, key, passphrase or pfx is specified")
    if has_pfx and (has_cert or has_key):
        raise Error(f"{method}: pfx is specified together with cert, key or passphrase")
    if has_cert and not has_key:
        raise Error(f"{method}: cert is specified without key")
    if has_key and not has_cert:
        raise Error(f"{method}: key is specified without cert")
    if pfx is not None:
        normalized["pfx"] = _normalize_client_certificate_bytes(
            pfx,
            method=method,
            name=f"clientCertificates[{index}].pfx",
        )
    if cert is not None:
        normalized["cert"] = _normalize_client_certificate_bytes(
            cert,
            method=method,
            name=f"clientCertificates[{index}].cert",
        )
    if key is not None:
        normalized["key"] = _normalize_client_certificate_bytes(
            key,
            method=method,
            name=f"clientCertificates[{index}].key",
        )
    if cert_path is not None:
        normalized["certPath"] = _normalize_client_certificate_path(
            cert_path,
            method=method,
            name=f"clientCertificates[{index}].certPath",
        )
    if key_path is not None:
        normalized["keyPath"] = _normalize_client_certificate_path(
            key_path,
            method=method,
            name=f"clientCertificates[{index}].keyPath",
        )
    if pfx_path is not None:
        normalized["pfxPath"] = _normalize_client_certificate_path(
            pfx_path,
            method=method,
            name=f"clientCertificates[{index}].pfxPath",
        )
    return normalized


def _normalize_client_certificates_options(
    options: Dict[str, Any],
    *,
    method: str,
    allow_non_empty: bool = False,
) -> None:
    certificates_key: Optional[str] = None
    if "client_certificates" in options:
        certificates_key = "client_certificates"
    elif "clientCertificates" in options:
        certificates_key = "clientCertificates"
    if certificates_key is None or options[certificates_key] is None:
        return
    certificates = options[certificates_key]
    if isinstance(certificates, (str, bytes)) or not isinstance(certificates, collections.abc.Iterable):
        raise Error(f"{method}: client_certificates: expected array, got {_playwright_type_name(certificates)}")
    normalized = list(certificates)
    if normalized:
        if allow_non_empty:
            options[certificates_key] = [
                _normalize_client_certificate_entry(certificate, index=index, method=method)
                for index, certificate in enumerate(normalized)
            ]
            return
        raise Error(f"{method}: client_certificates is not supported by Rustwright yet")
    options[certificates_key] = normalized


def _normalize_add_cookies_payload(cookies: Any, *, method: str, label: str = "cookies") -> list[dict[str, Any]]:
    if not isinstance(cookies, (list, tuple)):
        raise Error(f"{method}: {label}: expected array, got {_playwright_type_name(cookies)}")
    result = []
    for index, cookie in enumerate(cookies):
        prefix = f"{label}[{index}]"
        if not isinstance(cookie, dict):
            raise Error(f"{method}: {prefix}: expected object, got {_playwright_type_name(cookie)}")
        item = {k: v for k, v in cookie.items() if v is not None and k in (
            "name", "value", "domain", "path", "url", "partitionKey", "expires", "httpOnly",
            "secure", "_crHasCrossSiteAncestor", "sameSite",
        )}
        if label == "storageState.cookies":
            # Older state files used Chromium's partition key object.
            key = item.get("partitionKey")
            if isinstance(key, dict) and "topLevelSite" in key:
                item["partitionKey"] = key["topLevelSite"]
                if "hasCrossSiteAncestor" in key:
                    item["_crHasCrossSiteAncestor"] = key["hasCrossSiteAncestor"]
            if method == "APIRequest.new_context":
                item.pop("url", None)
            else:
                # Report missing fields against the original browser call before creating a context.
                for field in ("name", "value"):
                    _normalize_string_option(item.get(field), method=method, name=f"{prefix}.{field}")
        if "expires" in item:
            item["expires"] = _normalize_float_option(item["expires"], method=method, name=f"{prefix}.expires")
        result.append(item)
    return result


def _write_storage_state(state: dict[str, Any], path: Optional[Union[str, Path]]) -> dict[str, Any]:
    if path:
        _ensure_parent_directory(path)
        with open(path, "w", encoding="utf-8", newline="\n") as handle:
            json.dump(state, handle, indent=2, ensure_ascii=False)
    return state


def _normalize_storage_state_payload(
    storage_state: Any,
    *,
    method: str,
    read_path: bool = True,
    read_path_only_when_truthy: bool = False,
    allow_empty_sequence: bool = False,
) -> Any:
    if not isinstance(storage_state, dict) and read_path:
        should_read_path = bool(storage_state) or not read_path_only_when_truthy
        if should_read_path:
            path = os.fspath(storage_state)
            try:
                with open(path, "rb") as handle:
                    errors = "strict" if method == "APIRequest.new_context" else "replace"
                    storage_state = json.loads(handle.read().decode("utf-8", errors=errors))
            except (OSError, ValueError) as exc:
                raise Error(f"{method}: Error reading storage state from {path}:\n{exc}") from exc
        elif allow_empty_sequence and isinstance(storage_state, (list, tuple)):
            return {}
    if not isinstance(storage_state, dict):
        raise Error(f"{method}: storage_state: expected object, got {_playwright_type_name(storage_state)}")

    normalized = dict(storage_state)
    if "cookies" in normalized and normalized["cookies"] is not None:
        normalized["cookies"] = _normalize_add_cookies_payload(
            normalized["cookies"], method=method, label="storageState.cookies",
        )

    if "origins" in normalized and normalized["origins"] is not None:
        origins = normalized["origins"]
        if isinstance(origins, (str, bytes, bytearray)) or not isinstance(origins, (list, tuple)):
            raise Error(f"{method}: storageState.origins: expected array, got {_playwright_type_name(origins)}")
        normalized_origins = []
        for origin_index, origin_state in enumerate(origins):
            if not isinstance(origin_state, dict):
                raise Error(
                    f"{method}: storageState.origins[{origin_index}]: expected object, got "
                    f"{_playwright_type_name(origin_state)}"
                )
            origin_payload = dict(origin_state)
            origin_payload["origin"] = _normalize_string_option(
                origin_payload.get("origin"),
                method=method,
                name=f"storageState.origins[{origin_index}].origin",
            )
            origin = origin_payload["origin"]
            try:
                parsed = url_parse.urlsplit(origin)
                valid = bool(parsed.scheme and parsed.hostname and not any(c.isspace() for c in parsed.netloc))
                _ = parsed.port
            except ValueError:
                valid = False
            if not valid:
                raise Error(f"{method}: Error setting storage state: Invalid URL: {origin}")
            if "localStorage" in origin_payload and origin_payload["localStorage"] is not None:
                local_storage = origin_payload["localStorage"]
                if isinstance(local_storage, (str, bytes, bytearray)) or not isinstance(local_storage, (list, tuple)):
                    raise Error(
                        f"{method}: storageState.origins[{origin_index}].localStorage: "
                        f"expected array, got {_playwright_type_name(local_storage)}"
                    )
                normalized_local_storage = []
                for item_index, item in enumerate(local_storage):
                    if not isinstance(item, dict):
                        raise Error(
                            f"{method}: storageState.origins[{origin_index}].localStorage[{item_index}]: "
                            f"expected object, got {_playwright_type_name(item)}"
                        )
                    normalized_item = dict(item)
                    normalized_item["name"] = _normalize_string_option(
                        normalized_item.get("name"),
                        method=method,
                        name=f"storageState.origins[{origin_index}].localStorage[{item_index}].name",
                    )
                    normalized_item["value"] = _normalize_string_option(
                        normalized_item.get("value"),
                        method=method,
                        name=f"storageState.origins[{origin_index}].localStorage[{item_index}].value",
                    )
                    normalized_local_storage.append(normalized_item)
                origin_payload["localStorage"] = normalized_local_storage
            normalized_origins.append(origin_payload)
        normalized["origins"] = normalized_origins

    return normalized


def _normalize_storage_state_options(options: Dict[str, Any], *, method: str) -> None:
    for key in ("storage_state", "storageState"):
        if key in options and options[key] is not None:
            options[key] = _normalize_storage_state_payload(options[key], method=method)


_KNOWN_PERMISSIONS = {
    "geolocation",
    "midi",
    "notifications",
    "camera",
    "microphone",
    "background-sync",
    "ambient-light-sensor",
    "accelerometer",
    "gyroscope",
    "magnetometer",
    "clipboard-read",
    "clipboard-write",
    "payment-handler",
    "midi-sysex",
    "storage-access",
    "local-fonts",
    "local-network-access",
    "screen-wake-lock",
}


def _normalize_permissions_option(permissions: Any, *, method: str) -> list[str]:
    if isinstance(permissions, (str, bytes, bytearray)) or not isinstance(permissions, (list, tuple)):
        raise Error(f"{method}: permissions: expected array, got {_playwright_type_name(permissions)}")
    normalized = []
    for index, permission in enumerate(permissions):
        if not isinstance(permission, str):
            raise Error(f"{method}: permissions[{index}]: expected string, got {_playwright_type_name(permission)}")
        if permission not in _KNOWN_PERMISSIONS:
            raise Error(f"{method}: Unknown permission: {permission}")
        normalized.append(permission)
    return normalized


def _normalize_permissions_options(options: Dict[str, Any], *, method: str) -> None:
    if "permissions" in options and options["permissions"] is not None:
        options["permissions"] = _normalize_permissions_option(options["permissions"], method=method)


def _normalize_record_video_size_options(options: Dict[str, Any], *, method: str) -> None:
    for dir_key in ("record_video_dir", "recordVideoDir"):
        if dir_key in options and options[dir_key] is not None:
            try:
                options[dir_key] = _normalize_path_like_option(options[dir_key])
            except TypeError as exc:
                if method == "Browser.new_page":
                    raise TypeError(f"{method}: {exc}") from None
                raise

    record_video = options.get("recordVideo")
    if isinstance(record_video, dict) and record_video.get("dir") is not None:
        normalized_record_video = dict(record_video)
        try:
            normalized_record_video["dir"] = _normalize_path_like_option(record_video.get("dir"))
        except TypeError as exc:
            if method == "Browser.new_page":
                raise TypeError(f"{method}: {exc}") from None
            raise
        options["recordVideo"] = normalized_record_video
        record_video = normalized_record_video

    has_record_video_dir = (
        _option_value(options, "record_video_dir", "recordVideoDir") is not None
        or (isinstance(record_video, dict) and record_video.get("dir") is not None)
    )
    if not has_record_video_dir:
        return
    fps = options.get("record_video_fps")
    if fps is not None:
        fps = _normalize_float_option(fps, method=method, name="recordVideo.fps")
        if fps <= 0 or not math.isfinite(fps):
            raise Error(f'{method}: "recordVideo.fps" must be a positive number, got {fps:g}')

    size_key: Optional[str] = None
    if "record_video_size" in options:
        size_key = "record_video_size"
    elif "recordVideoSize" in options:
        size_key = "recordVideoSize"

    if size_key is not None and options[size_key] is not None:
        options[size_key] = _normalize_size_option(options[size_key], method=method, name="recordVideo.size")
        return

    if isinstance(record_video, dict) and record_video.get("size") is not None:
        normalized_record_video = dict(record_video)
        normalized_record_video["size"] = _normalize_size_option(
            record_video.get("size"),
            method=method,
            name="recordVideo.size",
        )
        options["recordVideo"] = normalized_record_video


def _normalize_record_har_options(options: Dict[str, Any], *, method: str) -> None:
    record_har_path = _option_value(options, "record_har_path", "recordHarPath")
    if not record_har_path:
        return
    _validate_url_glob(
        _option_value(options, "base_url", "baseURL") or None,
        _option_value(options, "record_har_url_filter", "recordHarUrlFilter"),
        method=method,
    )
    normalized_record_har_path = str(record_har_path)
    if "record_har_path" in options:
        options["record_har_path"] = normalized_record_har_path
    else:
        options["recordHarPath"] = normalized_record_har_path
    record_har_content = _option_value(options, "record_har_content", "recordHarContent")
    record_har_omit_content = _option_value(options, "record_har_omit_content", "recordHarOmitContent")
    if record_har_content is None and record_har_omit_content:
        record_har_content = "omit"
    options["record_har_content"] = _normalize_har_content_mode(
        record_har_content,
        path=normalized_record_har_path,
        allow_omit=True,
        label=f"{method}: options.content",
    )
    options["record_har_mode"] = _normalize_har_mode(
        _option_value(options, "record_har_mode", "recordHarMode"),
        label=f"{method}: options.mode",
    )


def _har_attachment_extension(mime_type: str) -> str:
    normalized = mime_type.split(";", 1)[0].strip().lower()
    if normalized == "application/javascript":
        return ".js"
    if normalized == "application/json":
        return ".json"
    extension = _api.mimetypes.guess_extension(normalized or "application/octet-stream") or ".bin"
    return ".jpg" if extension == ".jpe" else extension


def _har_attachment_name(body: bytes, mime_type: str) -> str:
    return f"{_api.hashlib.sha1(body).hexdigest()}{_har_attachment_extension(mime_type)}"


def _har_content(
    response: Response,
    *,
    content_mode: str = "embed",
    har_mode: str = "full",
    attachments: Optional[dict[str, bytes]] = None,
) -> dict[str, Any]:
    headers = response.headers or {}
    mime_type = ""
    for name, value in headers.items():
        if name.lower() == "content-type":
            mime_type = value.split(";", 1)[0].strip()
            break
    try:
        body = response._cache_body(_CLOSE_WAIT_FALLBACK_MS, one_attempt=True)
    except Error:
        body = b""
    content: dict[str, Any] = {"size": -1 if har_mode == "minimal" else len(body), "mimeType": mime_type}
    if body and har_mode != "minimal":
        content["compression"] = 0
    if content_mode == "omit":
        return content
    if content_mode == "attach" and body:
        name = _har_attachment_name(body, mime_type)
        if attachments is not None:
            attachments[name] = body
        content["_file"] = name
        return content
    if body:
        try:
            content["text"] = body.decode("utf-8")
        except UnicodeDecodeError:
            content["text"] = base64.b64encode(body).decode("ascii")
            content["encoding"] = "base64"
    else:
        content["text"] = ""
    return content


def _har_entry_from_response(
    response: Response,
    *,
    content_mode: str = "embed",
    har_mode: str = "full",
    attachments: Optional[dict[str, bytes]] = None,
) -> dict[str, Any]:
    request = response.request or Request(url=response.url, method="GET")
    request_body = request.post_data_buffer
    request_body_size = 0 if request_body is None else len(request_body)
    content = _har_content(response, content_mode=content_mode, har_mode=har_mode, attachments=attachments)
    entry_request: dict[str, Any] = {
        "method": request.method or "GET",
        "url": request.url or response.url,
        "httpVersion": "HTTP/1.1",
        "cookies": [],
        "headers": _har_header_array(request.headers),
        "queryString": _har_query_array(request.url or response.url),
        "headersSize": -1,
        "bodySize": request_body_size,
    }
    post_data = _har_post_data(request)
    if post_data is not None:
        entry_request["postData"] = post_data
    return {
        "startedDateTime": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "time": -1,
        "request": entry_request,
        "response": {
            "status": response.status or 0,
            "statusText": response.status_text,
            "httpVersion": response.http_version(),
            "cookies": [],
            "headers": _har_header_array(response.headers),
            "content": content,
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": -1 if har_mode == "minimal" else content.get("size", -1),
        },
        "cache": {},
        "timings": {"send": -1, "wait": -1, "receive": -1},
    }


def _write_har(
    path: str | Path,
    pages: list["Page"],
    url_filter: Any = None,
    *,
    content_mode: Optional[str] = None,
    har_mode: Optional[str] = None,
) -> None:
    output = Path(path)
    resolved_content_mode = _normalize_har_content_mode(
        content_mode,
        path=output,
        allow_omit=True,
        label="record_har_content",
    )
    resolved_har_mode = _normalize_har_mode(har_mode, label="record_har_mode")
    entries: list[dict[str, Any]] = []
    attachments: dict[str, bytes] = {}
    seen: set[tuple[Optional[str], str, Optional[int]]] = set()
    for page in pages:
        for response in page._response_log:
            if not _url_matches(page._base_url, url_filter, response.url):
                continue
            key = (response._request_id, response.url, response.status)
            if key in seen:
                continue
            seen.add(key)
            entries.append(
                _har_entry_from_response(
                    response,
                    content_mode=resolved_content_mode,
                    har_mode=resolved_har_mode,
                    attachments=attachments,
                )
            )
    log: dict[str, Any] = {
        "version": "1.2",
        "creator": {"name": "Rustwright", "version": "0.3.3"},
        "entries": entries,
    }
    if resolved_har_mode != "minimal":
        log["pages"] = []
    har = {
        "log": log
    }
    _ensure_parent_directory(output)
    if output.suffix.lower() == ".zip":
        with _api.zipfile.ZipFile(output, "w", compression=_api.zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("har.har", json.dumps(har, indent=2))
            if resolved_content_mode == "attach":
                for name, body in attachments.items():
                    archive.writestr(name, body)
        return
    output.write_text(json.dumps(har, indent=2), encoding="utf-8")
    if resolved_content_mode == "attach":
        for name, body in attachments.items():
            (output.parent / name).write_bytes(body)


def _json_safe(value: Any, active=None) -> Any:
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if not isinstance(value, (dict, list, tuple, set)):
        return str(value)
    if active is None:
        active = set()
    if id(value) in active:
        return "[Circular]"
    active.add(id(value))
    try:
        if isinstance(value, dict):
            return {str(key): _json_safe(item, active) for key, item in value.items()}
        return [_json_safe(item, active) for item in value]
    finally:
        active.remove(id(value))


def _trace_option_payload(context: "BrowserContext") -> dict[str, Any]:
    options = _json_safe(context._options)
    if not isinstance(options, dict):
        options = {}
    if "selectorEngines" not in options:
        options["selectorEngines"] = []
    if "acceptDownloads" not in options and "accept_downloads" in options:
        options["acceptDownloads"] = "accept" if options.get("accept_downloads") else "deny"
    if "viewport" not in options:
        options["viewport"] = {"width": 1280, "height": 720}
    return options


def _content_type(headers: Optional[dict[str, str]]) -> str:
    for name, value in (headers or {}).items():
        if name.lower() == "content-type":
            return str(value).split(";", 1)[0].strip()
    return ""


def _trace_network_entry_from_response(
    response: Response,
    *,
    monotonic_time: float,
    resources: dict[str, bytes],
) -> dict[str, Any]:
    request = response.request or Request(url=response.url, method="GET")
    request_payload: dict[str, Any] = {
        "url": request.url or response.url,
        "method": request.method or "GET",
        "headers": request.headers_array(),
    }
    post_data = request.post_data_buffer
    if post_data:
        post_sha1 = _api.hashlib.sha1(post_data).hexdigest()
        resources[post_sha1] = post_data
        request_payload["postData"] = {
            "mimeType": _content_type(request.headers),
            "_sha1": post_sha1,
        }
    try:
        body = response.body()
    except Error:
        body = b""
    content: dict[str, Any] = {"mimeType": _content_type(response.headers)}
    if body:
        body_sha1 = _api.hashlib.sha1(body).hexdigest()
        resources[body_sha1] = body
        content["_sha1"] = body_sha1
    return {
        "type": "resource-snapshot",
        "snapshot": {
            "_frameref": request._frame_id or "",
            "request": request_payload,
            "response": {
                "status": int(response.status or 0),
                "statusText": response.status_text,
                "headers": response.headers_array(),
                "content": content,
            },
            "_monotonicTime": monotonic_time,
        },
    }


def _png_dimensions(data: bytes) -> tuple[int, int]:
    if len(data) >= 24 and data.startswith(b"\x89PNG\r\n\x1a\n"):
        return int.from_bytes(data[16:20], "big"), int.from_bytes(data[20:24], "big")
    return 0, 0


_TRACE_DOM_SNAPSHOT_JS = """() => {
const doctype = document.doctype ? `<!DOCTYPE ${document.doctype.name}>` : '';
const html = document.documentElement ? document.documentElement.outerHTML : '';
return {
  url: String(location.href),
  title: String(document.title || ''),
  html: doctype + html,
  viewport: { width: window.innerWidth, height: window.innerHeight },
};
}"""


def _coerce_post_data_value_to_bytes(value: Any) -> Optional[bytes]:
    if value is None:
        return None
    if isinstance(value, (bytes, bytearray)):
        return bytes(value)
    return str(value).encode("utf-8")


def _post_data_bytes_from_payload(payload: dict[str, Any]) -> Optional[bytes]:
    entries = payload.get("post_data_entries")
    if isinstance(entries, list):
        chunks: list[bytes] = []
        saw_bytes = False
        for entry in entries:
            if not isinstance(entry, dict) or not isinstance(entry.get("bytes"), str):
                continue
            saw_bytes = True
            chunks.append(base64.b64decode(entry["bytes"]))
        if saw_bytes:
            return b"".join(chunks)
    return _coerce_post_data_value_to_bytes(payload.get("post_data"))


@_contextmanager
def _network_predicate(deadline: Optional[float]):
    # Copied contexts share this lifetime, including tasks created by a predicate.
    scope = [deadline, _running_asyncio_loop_and_task()[1]]
    token = _NETWORK_DEADLINE.set(scope)
    try:
        yield
    finally:
        scope.clear()
        _NETWORK_DEADLINE.reset(token)


def _network_timeout_ms() -> Optional[float]:
    scope = _NETWORK_DEADLINE.get()
    if not scope or scope[0] is None or scope[1] is not _running_asyncio_loop_and_task()[1]:
        return None
    deadline = scope[0]
    remaining = (deadline - time.monotonic()) * 1000
    if remaining <= 0:
        raise TimeoutError("Timeout exceeded while waiting for network event")
    return remaining


def _network_wait(owner: "Request | Response", field_name: str) -> dict[str, Any]:
    raw = _call(
        owner._page._core.network_wait,
        owner._handle,
        field_name,
        timeout_ms=_network_timeout_ms(),
        **_action_cancel_kwargs(),
    )
    return json.loads(raw)


@dataclass
class Request(_EventEmitter):
    url: str
    method: str = ""
    headers: Optional[dict[str, str]] = None
    post_data: Optional[str] = field(default=None, repr=False)
    resource_type: str = ""
    request_id: InitVar[Optional[str]] = None
    frame_id: InitVar[Optional[str]] = None
    failure_text: InitVar[Optional[str]] = None
    _request_id: Optional[str] = field(default=None, init=False, repr=False)
    _frame_id: Optional[str] = field(default=None, init=False, repr=False)
    _failure_text: Optional[str] = field(default=None, init=False, repr=False)
    _handle: Any = field(default=None, repr=False, compare=False)
    _hop_id: Optional[int] = field(default=None, repr=False)
    _pause_id: Optional[int] = field(default=None, repr=False)
    _route_pin: Any = field(default=None, repr=False, compare=False)
    _route_overrides: bool = field(default=False, repr=False)
    _revision: int = field(default=0, repr=False)
    _response: Any = field(default=None, repr=False)
    _redirected_from: Any = field(default=None, repr=False)
    _redirected_to: Any = field(default=None, repr=False)
    _page: Optional["Page"] = field(default=None, repr=False)
    _headers_array_cache: list[dict[str, str]] = field(default_factory=list, repr=False)
    _all_headers_cache: Optional[dict[str, str]] = field(default=None, repr=False)
    _headers_access_error: Optional[str] = field(default=None, init=False, repr=False)
    _headers_array_access_error: Optional[str] = field(default=None, init=False, repr=False)
    _post_data_buffer_cache: Optional[bytes] = field(default=None, init=False, repr=False)

    def __repr__(self) -> str:
        return f"<Request url={self.url!r} method={self.method!r}>"

    def __setattr__(self, name: str, value: Any) -> None:
        object.__setattr__(self, name, value)
        if name == "post_data" and "_post_data_buffer_cache" in self.__dict__:
            object.__setattr__(self, "_post_data_buffer_cache", _coerce_post_data_value_to_bytes(value))

    def __getattribute__(self, name: str) -> Any:
        if name in ("headers", "post_data"):
            state = object.__getattribute__(self, "__dict__")
            handle = self._field_handle() if "_handle" in state else None
            if handle is not None:
                if name == "headers":
                    return json.loads(handle.headers(self._visible_revision()))
                data = self.post_data_buffer
                return data.decode("utf-8") if data is not None else None
        if name == "post_data":
            cache = state.get("_post_data_buffer_cache", _MISSING)
            if cache is _MISSING:
                return object.__getattribute__(self, name)
            if cache is None:
                return None
            return cache.decode("utf-8")
        if name == "headers":
            access_error = object.__getattribute__(self, "__dict__").get("_headers_access_error")
            if access_error is not None:
                if "object has no attribute" in access_error:
                    raise AttributeError(access_error)
                raise TypeError(access_error)
        return object.__getattribute__(self, name)

    def __post_init__(
        self,
        request_id: Optional[str],
        frame_id: Optional[str],
        failure_text: Optional[str],
    ) -> None:
        object.__setattr__(self, "_request_id", request_id)
        object.__setattr__(self, "_frame_id", frame_id)
        object.__setattr__(self, "_failure_text", failure_text)
        raw_post_data = object.__getattribute__(self, "post_data")
        self._post_data_buffer_cache = _coerce_post_data_value_to_bytes(raw_post_data)
        if self._handle is None and not self._headers_array_cache:
            self._headers_array_cache = _headers_array(_string_headers(self.headers))
            self.headers = _headers_map_from_array(self._headers_array_cache, response=False)

    def _set_fallback_headers(self, headers: Any) -> None:
        self._route_overrides = True
        self._all_headers_cache = None
        object.__setattr__(self, "_headers_access_error", None)
        object.__setattr__(self, "_headers_array_access_error", None)
        if not hasattr(headers, "items"):
            access_error = f"'{type(headers).__name__}' object has no attribute 'items'"
            object.__setattr__(self, "_headers_access_error", access_error)
            object.__setattr__(self, "_headers_array_access_error", access_error)
            self._headers_array_cache = []
            self.headers = {}
            return
        raw_headers = [
            {"name": name, "value": value}
            for name, value in headers.items()
            if value is not None
        ]
        self._headers_array_cache = raw_headers
        normalized: dict[str, str] = {}
        for header in raw_headers:
            name = header["name"]
            value = header["value"]
            if not isinstance(name, str):
                access_error = f"'{type(name).__name__}' object has no attribute 'lower'"
                object.__setattr__(self, "_headers_access_error", access_error)
                object.__setattr__(self, "_headers_array_access_error", access_error)
                continue
            if not isinstance(value, str):
                object.__setattr__(
                    self,
                    "_headers_access_error",
                    f"sequence item 0: expected str instance, {type(value).__name__} found",
                )
                continue
            normalized[name.lower()] = value
        self.headers = normalized

    def all_headers(self) -> dict[str, str]:
        if self._field_handle(raw=True) is not None:
            return _network_wait(self, "request")["all_headers"]
        return dict(self._all_headers_cache if self._all_headers_cache is not None else self.headers or {})

    def header_value(self, name: str) -> Optional[str]:
        return self.all_headers().get(name.lower())

    def header_values(self, name: str) -> list[str]:
        wanted = name.lower()
        return [h["value"] for h in self.headers_array() if h["name"].lower() == wanted]

    def headers_array(self) -> list[dict[str, str]]:
        if self._field_handle(raw=True) is not None:
            return _network_wait(self, "request")["headers_array"]
        access_error = self._headers_array_access_error
        if access_error is not None:
            raise AttributeError(access_error)
        return [header.copy() for header in self._headers_array_cache]

    @property
    def post_data_buffer(self) -> Optional[bytes]:
        if self._field_handle() is not None:
            return self._handle.post(self._visible_revision())
        if self._post_data_buffer_cache is None:
            return None
        return bytes(self._post_data_buffer_cache)

    @property
    def post_data_json(self) -> Any:
        if not self.post_data:
            return None
        content_type = ((self.headers or {}).get("content-type") or "").lower()
        if "application/x-www-form-urlencoded" in content_type:
            return dict(url_parse.parse_qsl(self.post_data, keep_blank_values=True))
        try:
            return json.loads(self.post_data)
        except json.JSONDecodeError:
            raise Error(f"POST data is not a valid JSON object: {self.post_data}") from None

    @property
    def failure(self) -> Optional[str]:
        handle = self._transfer_handle()
        return handle.failure(self._visible_revision()) if handle is not None else self._failure_text

    @property
    def frame(self) -> Optional["Frame"]:
        if self._page is None:
            return None
        if isinstance(self._page, _UnreportedNetwork) or getattr(self._page, "_preparing_network", False):
            raise Error("Frame for this navigation request is not available, because the request was issued before the frame was created.")
        if self._frame_id:
            return self._page._frame_for_id(self._frame_id)
        frame = self._page._frame_for_request_url(self.url)
        if frame is not None:
            return frame
        return self._page.main_frame

    def is_navigation_request(self) -> bool:
        return self.resource_type.lower() == "document"

    @property
    def redirected_from(self) -> Optional["Request"]:
        return self._redirected_from

    @property
    def redirected_to(self) -> Optional["Request"]:
        return self._redirected_to

    def _visible_revision(self) -> Optional[int]:
        dispatch = _EVENT_DISPATCH_SEQUENCE.get()
        if not dispatch or dispatch[0] is not self._page:
            return None
        owner = _EVENT_DISPATCH_OWNER.get()
        state = _EVENT_DISPATCH_REGISTRATION.get()
        _, task = _running_asyncio_loop_and_task()
        # A new task inherits context variables but does not own the callback.
        if (task is not None and owner is not task) or (state is not None and owner not in state.executing):
            return None
        return dispatch[1]

    def response(self) -> Optional["Response"]:
        if self._transfer_handle() is not None:
            revision = self._visible_revision()
            if revision is not None and not self._handle.response_visible(revision):
                return None
            if self._response is None:
                snapshot = self._handle.snapshot(revision, "response")
                if snapshot is not None:
                    payload = _network_payload((snapshot, self._handle))
                    return _response_from_payload(self._page, payload, request=self)
        return self._response

    @property
    def service_worker(self) -> None:
        return None

    def _transfer_handle(self) -> Any:
        # Fetch may pause before the corresponding Network start.
        if self._handle is None and self._route_pin is not None:
            self._handle = self._route_pin.handle()
            if self._handle is not None:
                self._route_pin = None
        return self._handle

    def _field_handle(self, *, raw: bool = False) -> Any:
        if self._pause_id is not None and (
            _ROUTE_DISPATCH_PAGE.get() is self._page or (self._route_overrides and not raw)
        ):
            return None
        return self._transfer_handle()

    def sizes(self) -> dict[str, int]:
        if self._transfer_handle() is None:
            raise Error("Unable to fetch sizes for failed request")
        return _network_wait(self, "sizes")

    @property
    def timing(self) -> dict[str, float]:
        handle = self._transfer_handle()
        if handle is not None:
            return json.loads(handle.timing(self._visible_revision()))
        return {
            "startTime": 0,
            "domainLookupStart": -1,
            "domainLookupEnd": -1,
            "connectStart": -1,
            "secureConnectionStart": -1,
            "connectEnd": -1,
            "requestStart": -1,
            "responseStart": -1,
            "responseEnd": -1,
        }

    @property
    def existing_response(self) -> Optional["Response"]:
        return self.response()


@dataclass
class Response(_EventEmitter):
    url: str
    status: Optional[int] = None
    status_text: str = ""
    headers: Optional[dict[str, str]] = None
    request_id: InitVar[Optional[str]] = None
    request: Optional[Request] = None
    from_disk_cache: InitVar[bool] = False
    from_service_worker: bool = False
    protocol: InitVar[Optional[str]] = None
    remote_ip_address: InitVar[Optional[str]] = None
    remote_port: InitVar[Optional[int]] = None
    _request_id: Optional[str] = field(default=None, init=False, repr=False)
    _handle: Any = field(default=None, repr=False, compare=False)
    _pause_id: Optional[int] = field(default=None, repr=False, compare=False)
    _from_disk_cache: bool = field(default=False, init=False, repr=False)
    _protocol: Optional[str] = field(default=None, init=False, repr=False)
    _remote_ip_address: Optional[str] = field(default=None, init=False, repr=False)
    _remote_port: Optional[int] = field(default=None, init=False, repr=False)
    _security_details: Optional[dict[str, Any]] = None
    _page: Optional["Page"] = None
    _body_cache: Optional[bytes] = None
    _all_headers_cache: Optional[dict[str, str]] = field(default=None, repr=False)
    _headers_array_cache: list[dict[str, str]] = field(default_factory=list, repr=False)

    def __repr__(self) -> str:
        return f"<Response url={self.url!r} request={self.request}>"

    def __post_init__(
        self,
        request_id: Optional[str],
        from_disk_cache: bool,
        protocol: Optional[str],
        remote_ip_address: Optional[str],
        remote_port: Optional[int],
    ) -> None:
        self._request_id = request_id
        self._from_disk_cache = bool(from_disk_cache)
        self._protocol = protocol
        self._remote_ip_address = remote_ip_address
        self._remote_port = remote_port
        if self._handle is None and self._all_headers_cache is None:
            if not self._headers_array_cache:
                self._headers_array_cache = _headers_array(_string_headers(self.headers))
                self.headers = _headers_map_from_array(self._headers_array_cache)
            self._all_headers_cache = dict(self.headers or {})

    @property
    def ok(self) -> bool:
        return self.status is None or 200 <= self.status <= 299

    def all_headers(self) -> dict[str, str]:
        if self._handle is not None:
            return _network_wait(self, "response")["all_headers"]
        return dict(self._all_headers_cache or {})

    def header_value(self, name: str) -> Optional[str]:
        return self.all_headers().get(name.lower())

    def header_values(self, name: str) -> list[str]:
        wanted = name.lower()
        return [h["value"] for h in self.headers_array() if h["name"].lower() == wanted]

    def headers_array(self) -> list[dict[str, str]]:
        if self._handle is not None:
            return _network_wait(self, "response")["headers_array"]
        return [header.copy() for header in self._headers_array_cache]

    def _body_cache_was_populated(self) -> None:
        if self._page is not None:
            self._page._prune_navigation_responses()

    def _set_body_from_payload(self, payload: Any) -> None:
        if not isinstance(payload, dict):
            return
        body = payload.get("body", "")
        if payload.get("base64Encoded"):
            decoded_body = base64.b64decode(body)
        else:
            decoded_body = str(body).encode("utf-8")
        page = self._page
        if page is None:
            self._body_cache = decoded_body
        else:
            with page._network_history_lock_for():
                self._body_cache = decoded_body
        self._body_cache_was_populated()

    def _cache_body(self, timeout_ms: Optional[float] = None, *, one_attempt: bool = False) -> bytes:
        page = self._page
        if page is None:
            if self._body_cache is None:
                self._body_cache = b""
            return self._body_cache
        with page._network_history_lock_for():
            if self._body_cache is not None:
                return self._body_cache
            if not self._request_id:
                self._body_cache = b""
            else:
                page._transfer_fulfilled_route_body_locked(self)
        if self._body_cache is not None:
            self._body_cache_was_populated()
            return self._body_cache
        if getattr(self, "_redirect", False):
            raise Error("Response body is unavailable for redirect responses")
        options = _action_cancel_kwargs()
        if one_attempt:
            options["one_attempt"] = True
        payload = json.loads(
            _call(
                page._core.response_body,
                self._request_id,
                page._default_timeout if timeout_ms is None else timeout_ms,
                **options,
            )
        )
        self._set_body_from_payload(payload)
        return self._body_cache

    def body(self) -> bytes:
        return self._cache_body()

    def text(self) -> str:
        return self.body().decode("utf-8")

    def json(self) -> Any:
        return json.loads(self.text())

    def finished(self) -> None:
        if not getattr(self, "_redirect", False):
            self.body()
        return None

    @property
    def frame(self) -> Optional["Frame"]:
        if self.request is not None:
            return self.request.frame
        return None if self._page is None else self._page.main_frame

    def http_version(self) -> str:
        protocol = self._protocol or "http/1.1"
        return {"http/1.1": "HTTP/1.1", "h2": "HTTP/2.0"}.get(protocol, protocol)

    def security_details(self) -> Optional[dict[str, Any]]:
        if self._security_details is None:
            return None
        details = self._security_details
        return {
            "issuer": str(details.get("issuer") or ""),
            "protocol": str(details.get("protocol") or ""),
            "subjectName": str(details.get("subjectName") or ""),
            "validFrom": int(details.get("validFrom") or 0),
            "validTo": int(details.get("validTo") or 0),
        }

    def server_addr(self) -> Optional[dict[str, Any]]:
        if self._remote_ip_address is None or self._remote_port is None:
            return None
        return {"ipAddress": self._remote_ip_address, "port": self._remote_port}


for _network_cls, _network_metadata_fields in (
    (Request, ("request_id", "frame_id", "failure_text")),
    (Response, ("request_id", "from_disk_cache", "protocol", "remote_ip_address", "remote_port")),
):
    for _network_metadata_field in _network_metadata_fields:
        if hasattr(_network_cls, _network_metadata_field):
            delattr(_network_cls, _network_metadata_field)
del _network_cls, _network_metadata_fields, _network_metadata_field


def _api_error(method: str, message: str, *, closed: bool = False) -> Error:
    error = TargetClosedError if closed else Error
    return error(message if message.startswith(f"{method}:") else f"{method}: {message}")


@dataclass
class APIResponse(_EventEmitter):
    url: str
    status: int
    status_text: str = ""
    headers: Optional[dict[str, str]] = None
    _body: Optional[bytes] = b""
    _headers_array_raw: Optional[list[dict[str, str]]] = field(default=None, repr=False)
    _headers_array_cache: list[dict[str, str]] = field(default_factory=list, repr=False)
    _fetch_log: tuple[str, ...] = field(default=(), repr=False, compare=False)

    def __repr__(self) -> str:
        return f"<APIResponse url={self.url!r} status={self.status!r} status_text={self.status_text!r}>"

    def __post_init__(self) -> None:
        original_headers = _string_headers(self.headers)
        if self._headers_array_raw is not None:
            self._headers_array_cache = [
                {"name": str(header.get("name") or ""), "value": str(header.get("value") or "")}
                for header in self._headers_array_raw
                if isinstance(header, dict) and header.get("name")
            ]
            self.headers = _headers_map_from_array(self._headers_array_cache)
        else:
            self._headers_array_cache = _headers_array(original_headers)
            self.headers = _lowercase_headers(original_headers)

    @property
    def ok(self) -> bool:
        return 200 <= self.status <= 299

    @property
    def headers_array(self) -> list[dict[str, str]]:
        return list(self._headers_array_cache)

    def _read_body(self, method: str) -> bytes:
        body = self._body
        if body is None:
            raise _api_error(f"APIResponse.{method}", "Response has been disposed")
        return body

    def body(self) -> bytes:
        return self._read_body("body")

    def _text(self, method: str) -> str:
        return self._read_body(method).decode("utf-8", errors="replace")

    def text(self) -> str:
        return self._text("text")

    def json(self) -> Any:
        return json.loads(self._text("json"))

    def dispose(self) -> None:
        self._body = None


for _cls, _properties in (
    (
        Request,
        {
            "url": "",
            "method": "",
            "headers": None,
            "post_data": None,
            "resource_type": "",
        },
    ),
    (
        Response,
        {
            "url": "",
            "status": None,
            "status_text": "",
            "headers": None,
            "request": None,
            "from_service_worker": False,
        },
    ),
    (
        APIResponse,
        {
            "url": "",
            "status": 0,
            "status_text": "",
            "headers": None,
        },
    ),
):
    for _property_name, _default in _properties.items():
        setattr(_cls, _property_name, _stored_property(_property_name, _default))
del _cls, _properties, _property_name, _default


class _RequestProgress:
    def __init__(self, context: "APIRequestContext", method: str, timeout: float):
        self.context = context
        self.method = method
        self.timeout = timeout
        self.deadline = time.monotonic() + timeout / 1000 if timeout else None
        self.stopped = threading.Event()
        self.token = _rustwright._RustCancelToken() if context._browser_context is not None else None
        self.sock = self.wake = self.resolving = None
        self.address = ""
        self.fetch_log: list[str] = []

    def closed_error(self) -> Error:
        return _api_error(self.method, self.context._closed_reason or "Request context disposed.", closed=True)

    def remaining(self) -> Optional[float]:
        if self.context._closed:
            raise self.closed_error()
        seconds = self.deadline - time.monotonic() if self.deadline is not None else None
        if seconds is not None and seconds <= 0:
            raise _method_timeout_error(self.method, self.timeout)
        if self.stopped.is_set():
            raise self.closed_error()
        return seconds

    def expire(self) -> None:
        with self.context._active_lock:
            if self in self.context._active:
                self.cancel()

    def cancel(self) -> None:
        self.stopped.set()
        if self.token is not None:
            self.token.cancel()
        if self.resolving is not None:
            self.resolving.set()
        if self.sock is not None:
            try:
                self.sock.shutdown(_api.socket.SHUT_RDWR)
            except OSError:
                pass
        if self.wake:
            try:
                self.wake()
            except RuntimeError:
                pass  # The owning event loop has already closed.

    def _addresses(self, address):
        socket = _api.socket
        host, port = address
        for family in (socket.AF_INET, socket.AF_INET6):
            try:
                socket.inet_pton(family, host)
            except OSError:
                continue
            return [(family, socket.SOCK_STREAM, 0, "", address)]

        # The system resolver cannot be interrupted. Only the lookup can outlive the request.
        done = self.resolving = threading.Event()
        result = _api._Future()

        def lookup():
            try:
                result.set_result(socket.getaddrinfo(host, port, type=socket.SOCK_STREAM))
            except BaseException as exc:
                result.set_exception(exc)
            finally:
                done.set()

        threading.Thread(target=lookup, daemon=True, name="rustwright-resolve").start()
        done.wait(self.remaining())
        self.remaining()
        return result.result()

    def connect(self, address, _timeout, _source_address):
        import errno
        import select

        socket = _api.socket
        last_error = None
        for family, kind, proto, _, peer in self._addresses(address):
            self.address = f"{peer[0]}:{peer[1]}"
            try:
                with self.context._active_lock:
                    self.remaining()
                    self.sock = sock = socket.socket(family, kind, proto)
                    sock.setblocking(False)
                    error = sock.connect_ex(peer)
                if error in (errno.EINPROGRESS, errno.EWOULDBLOCK, errno.EINTR):
                    while True:
                        remaining = self.remaining()
                        _, ready, failed = select.select([], [sock], [sock], min(remaining or 0.05, 0.05))
                        if ready or failed:
                            error = sock.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR)
                            break
                if error:
                    raise OSError(error, os.strerror(error))
                sock.settimeout(self.remaining())
                # Keep a shutdown handle even if TLS takes ownership of the descriptor.
                return sock.dup()
            except OSError as exc:
                last_error = exc
                with self.context._active_lock:
                    self.close_socket()
                self.remaining()
        raise last_error or OSError("No address found")

    def close_socket(self) -> None:
        if self.sock is not None:
            self.sock.close()
            self.sock = None


class APIRequestContext(_EventEmitter):
    def __init__(
        self,
        *,
        base_url: Optional[str] = None,
        extra_http_headers: Optional[dict[str, str]] = None,
        user_agent: Optional[str] = None,
        http_credentials: Optional[dict[str, Any]] = None,
        ignore_https_errors: bool = False,
        proxy: Optional[dict[str, str]] = None,
        timeout: Any = None,
        fail_on_status_code: bool = False,
        max_redirects: Optional[int] = None,
        storage_state: Any = None,
        client_certificates: Optional[list[dict[str, Any]]] = None,
        browser_context: Optional["BrowserContext"] = None,
    ):
        self._base_url = base_url
        self._extra_http_headers = dict(extra_http_headers or {})
        self._user_agent = user_agent
        self._http_credentials = dict(http_credentials or {})
        self._ignore_https_errors = bool(ignore_https_errors)
        self._proxy = dict(proxy or {})
        self._timeout = timeout
        self._fail_on_status_code = bool(fail_on_status_code)
        self._max_redirects = max_redirects
        self._client_certificates = list(client_certificates or [])
        self._browser_context = browser_context
        self._closed = False
        self._closed_reason: Optional[str] = None
        self._active: set[_RequestProgress] = set()
        self._responses: weakref.WeakValueDictionary[int, APIResponse] = weakref.WeakValueDictionary()
        self._active_lock = threading.Lock()
        if browser_context is None:
            method = "APIRequest.new_context"
            state = None
            if storage_state is not None:
                state = json.dumps(_normalize_storage_state_payload(
                    storage_state, method=method, read_path_only_when_truthy=True, allow_empty_sequence=True,
                ))
            self._jar = _call_with_method_prefix(method, _rustwright._CookieJar, state)

    def _client_certificate_for_url(self, url: str) -> Optional[dict[str, Any]]:
        for certificate in self._client_certificates:
            if _rustwright._api_same_origin(certificate["origin"], url):
                return certificate
        return None

    def _load_client_certificate(self, context: _api.ssl.SSLContext, certificate: dict[str, Any]) -> None:
        temp_paths: list[str] = []

        def material_path(path_key: str, bytes_key: str) -> str:
            path = certificate.get(path_key)
            if path is not None:
                return str(path)
            data = certificate.get(bytes_key)
            handle = tempfile.NamedTemporaryFile(delete=False)
            try:
                handle.write(bytes(data))
                return handle.name
            finally:
                handle.close()
                temp_paths.append(handle.name)

        try:
            if certificate.get("pfxPath") is not None or certificate.get("pfx") is not None:
                openssl = shutil.which("openssl")
                if not openssl:
                    raise Error("openssl is required to use client_certificates.pfx")
                pfx_path = material_path("pfxPath", "pfx")
                pem_handle = tempfile.NamedTemporaryFile(delete=False)
                pem_path = pem_handle.name
                pem_handle.close()
                temp_paths.append(pem_path)
                passphrase = "" if certificate.get("passphrase") is None else str(certificate.get("passphrase"))
                hand_over()
                proc = _api.subprocess.run(
                    [
                        openssl,
                        "pkcs12",
                        "-in",
                        pfx_path,
                        "-nodes",
                        "-passin",
                        f"pass:{passphrase}",
                        "-out",
                        pem_path,
                    ],
                    text=True,
                    capture_output=True,
                    timeout=10,
                )
                if proc.returncode != 0:
                    raise Error((proc.stderr or proc.stdout or "openssl pkcs12 failed").strip())
                context.load_cert_chain(certfile=pem_path)
            else:
                context.load_cert_chain(
                    certfile=material_path("certPath", "cert"),
                    keyfile=material_path("keyPath", "key"),
                    password=certificate.get("passphrase"),
                )
        finally:
            for path in temp_paths:
                try:
                    os.unlink(path)
                except OSError:
                    pass

    def _check_open(self, method: str) -> None:
        if self._closed:
            raise _api_error(method, _TARGET_CLOSED_MESSAGE, closed=True)

    @_contextmanager
    def _operation(self, method: str, timeout: Any, *, queued: bool = False) -> collections.abc.Iterator[_RequestProgress]:
        # Async calls register before submission, including time spent waiting for a worker.
        if isinstance(timeout, _RequestProgress):
            yield timeout
            return
        if timeout is None:
            timeout = self._timeout
        if timeout is None:
            timeout = getattr(self._browser_context, "_default_timeout", 30_000)
        progress = _RequestProgress(self, method, _validate_timeout_value(timeout, method=method))
        with self._active_lock:
            if self._closed and self._closed_reason:
                raise Error(self._closed_reason)
            self._check_open(method)
            self._active.add(progress)
        timer = None
        try:
            # Async requests already have a deadline on the event loop.
            if not queued and progress.deadline is not None:
                timer = threading.Timer(progress.remaining(), progress.expire)
                timer.daemon = True
                timer.start()
            yield progress
        except Exception:
            progress.remaining()
            raise
        finally:
            if timer is not None:
                timer.cancel()
            with self._active_lock:
                self._active.discard(progress)

    def _request_cookies(self, progress: _RequestProgress, url: str, *headers: list[str]) -> Optional[str]:
        if self._browser_context is None:
            with self._active_lock:
                progress.remaining()
                command = self._jar.store_cookies if headers else self._jar.cookie_header
                return _call(command, url, *headers)
        core = self._browser_context._cookie_context()
        command = core.store_cookies if headers else core.cookie_header
        try:
            return _call(command, url, *headers, (progress.remaining() or 0) * 1000, progress.token)
        except TimeoutError:
            raise _method_timeout_error(progress.method, progress.timeout) from None
        finally:
            progress.remaining()

    @_contextmanager
    def _send_one(
        self, progress: _RequestProgress, method: str, url: str, headers: dict[str, str],
        body: Optional[bytes], ignore_https_errors: bool,
    ) -> collections.abc.Iterator[Any]:
        hand_over()
        parsed = url_parse.urlsplit(url)
        target = (parsed.path or "/") + ("?" + parsed.query if parsed.query else "")
        tls = parsed.scheme == "https"
        target_port = parsed.port if parsed.port is not None else (443 if tls else 80)
        host, port = parsed.hostname, target_port
        if "authorization" not in headers and parsed.username is not None:
            headers["authorization"] = _basic_auth_header(
                url_parse.unquote(parsed.username), url_parse.unquote(parsed.password or ""),
            )
        proxy = self._proxy and _call_with_method_prefix(
            progress.method, _rustwright._proxy_parts, self._proxy["server"], url, self._proxy.get("bypass", ""),
        )
        proxy_tls = False
        if proxy:
            scheme, proxy_host, proxy_port, username, password = proxy
            if scheme not in ("http", "https"):
                raise Error(f"{progress.method}: {scheme.upper()} proxies are not supported for API requests")
            proxy_tls = scheme == "https"
            if proxy_tls and tls:
                raise Error(f"{progress.method}: HTTPS requests through an HTTPS proxy are not supported")
            host = proxy_host.strip("[]")
            port = proxy_port if proxy_port is not None else (443 if proxy_tls else 80)
        if tls or proxy:
            headers.setdefault("host", parsed.netloc.rsplit("@", 1)[-1])

        client = _api.http_client
        connection = client.HTTPConnection(host, port, timeout=progress.remaining())
        connection._create_connection = progress.connect
        try:
            progress.fetch_log.append(f"→ {method} {url}")
            progress.fetch_log.extend(f"  {name}: {value}" for name, value in headers.items())
            if tls or proxy_tls:
                context = _api.ssl._create_unverified_context() if ignore_https_errors else _api.ssl.create_default_context()
                context.set_alpn_protocols(["http/1.1"])
                certificate = self._client_certificate_for_url(url) if tls else None
                if certificate is not None:
                    try:
                        self._load_client_certificate(context, certificate)
                    except Exception as exc:
                        raise Error(f"{progress.method}: {exc}") from exc
            connection.connect()
            if proxy_tls:
                connection.sock = context.wrap_socket(connection.sock, server_hostname=host)
            if proxy:
                authority = f"[{parsed.hostname}]:{target_port}" if ":" in parsed.hostname else f"{parsed.hostname}:{target_port}"
                connect = f"CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n"
                if "username" in self._proxy:
                    username, password = self._proxy["username"], self._proxy.get("password", "")
                if username is not None:
                    connect += f"Proxy-Authorization: {_basic_auth_header(username, password or '')}\r\n"
                connection.send((connect + "\r\n").encode("ascii"))
                with _api_response(connection.sock, "CONNECT", tunnel=True) as reply:
                    if reply.status != 200:
                        yield reply, True
                        return
            if tls:
                connection.sock = context.wrap_socket(connection.sock, server_hostname=parsed.hostname)
            connection.sock.settimeout(progress.remaining())
            connection.request(method, target, body, headers)
            connection.sock.settimeout(progress.remaining())
            with _api_response(connection.sock, method) as response:
                yield response, False
        finally:
            connection.close()
            with self._active_lock:
                progress.close_socket()

    @functools.cached_property
    def _browser_user_agent(self) -> Optional[str]:
        if self._browser_context is None:
            return None
        return self._browser_context._send_default_context_browser_command("Browser.getVersion").get("userAgent")

    def _request(
        self,
        method: str,
        url: str,
        *,
        api_name: str,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        params: Any = None,
        timeout: Optional[float] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        api_method = api_name if api_name == "Route.fetch" else f"APIRequestContext.{api_name}"
        if self._closed:
            if isinstance(timeout, _RequestProgress):
                timeout.remaining()
            if self._closed_reason:
                raise Error(self._closed_reason)
            self._check_open(api_method)
        if not isinstance(method, str):
            raise Error(f"{api_method}: method: expected string, got {_playwright_type_name(method)}")
        if not isinstance(url, str):
            raise Error(f"{api_method}: First argument must be either URL string or Request")
        if sum(value is not None for value in (data, form, multipart)) > 1:
            raise Error(f"{api_method}: Only one of 'data', 'form' or 'multipart' can be specified")
        if max_redirects is None:
            max_redirects = 20 if self._max_redirects is None else max(0, self._max_redirects)
        else:
            max_redirects = _normalize_integer_option(max_redirects, method=api_method, name="max_redirects")
            if max_redirects < 0:
                raise Error(f"{api_method}: 'max_redirects' must be greater than or equal to '0'")
        retries = 0 if max_retries is None else _normalize_integer_option(
            max_retries, method=api_method, name="max_retries"
        )
        if retries < 0:
            raise Error(f"{api_method}: 'max_retries' must be greater than or equal to '0'")
        if fail_on_status_code is None:
            fail_on_status_code = self._fail_on_status_code
        else:
            fail_on_status_code = _normalize_boolean_option(
                fail_on_status_code,
                method=api_method,
                name="fail_on_status_code",
            )
        if ignore_https_errors is None:
            ignore_https_errors = self._ignore_https_errors
        else:
            ignore_https_errors = _normalize_boolean_option(
                ignore_https_errors,
                method=api_method,
                name="ignore_https_errors",
            )
        credentials = self._http_credentials
        auth_header = _basic_auth_header(credentials["username"], credentials["password"]) if credentials else None
        authorization = (credentials.get("origin"), auth_header) if credentials.get("send") == "always" else None
        target_url, request_headers, body = _prepare_api_request(
            api_method, self._base_url, url, headers, data, params=params, form=form, multipart=multipart,
            extra_headers=self._extra_http_headers, authorization=authorization,
        )
        if "user-agent" not in request_headers:
            user_agent = self._user_agent
            if not user_agent and api_method == "Route.fetch":
                user_agent = self._browser_user_agent
            request_headers["user-agent"] = user_agent or _rustwright._DEFAULT_USER_AGENT
        with self._operation(api_method, timeout) as progress:
            response = self._send(
                progress, method.upper(), target_url, request_headers, body,
                max_redirects, retries, auth_header, ignore_https_errors, fail_on_status_code,
            )
            with self._active_lock:
                progress.remaining()
                self._responses[id(response)] = response
            return response

    def _send(
        self, progress: _RequestProgress, method: str, url: str, headers: dict[str, str], body: Optional[bytes],
        max_redirects: int, retries: int, auth_header: Optional[str], ignore_https_errors: bool, fail_on_status_code: bool,
    ) -> APIResponse:
        api_method = progress.method
        auth_origin = self._http_credentials.get("origin")
        original_url, original_headers = url, headers

        def send_attempt(method: str, url: str, headers: dict[str, str], body: Optional[bytes]) -> APIResponse:
            redirects = 0
            while True:
                progress.remaining()
                outgoing = headers.copy()
                if "cookie" not in outgoing:
                    cookie = self._request_cookies(progress, url)
                    if cookie is not None:
                        outgoing["cookie"] = cookie
                with self._send_one(progress, method, url, outgoing, body, ignore_https_errors) as (response, proxy_error):
                    progress.remaining()
                    progress.fetch_log.append(f"← {response.status} {response.reason or ''}")
                    raw = _headers_array_from_http_message(response.headers)
                    for name in dict.fromkeys(header["name"].lower() for header in raw):
                        separator = "," if name == "set-cookie" else "; " if name == "cookie" else ", "
                        progress.fetch_log.append(f"  {name}: {separator.join(response.headers.get_all(name))}")
                    if not proxy_error and (cookies := response.headers.get_all("Set-Cookie")):
                        self._request_cookies(progress, url, cookies)
                    status = response.status
                    if (
                        not proxy_error and status == 401
                        and auth_header is not None
                        and "authorization" not in outgoing
                        and (auth_origin is None or _rustwright._api_same_origin(auth_origin, url))
                        and any(
                            re.match(r"Basic(?:\s|$)", value, re.I)
                            for value in response.headers.get_all("WWW-Authenticate", [])
                        )
                    ):
                        headers["authorization"] = auth_header
                        if _rustwright._api_same_origin(url, original_url):
                            original_headers["authorization"] = auth_header
                        continue
                    location = None if proxy_error else response.headers.get("Location")
                    if not max_redirects or status not in {301, 302, 303, 307, 308} or not location:
                        response_body = b""
                        if method != "HEAD" and status not in (204, 304):
                            response_body = _read_api_body(response, api_method)
                        if fail_on_status_code and not 200 <= status < 400:
                            message = f"{api_method}: {status} {response.reason or ''}".rstrip()
                            if response_body:
                                # JavaScript counts UTF-16 units. Decode only enough bytes for the excerpt.
                                text = response_body[:4004].decode("utf-8", errors="replace")
                                units = text.encode("utf-16-le")
                                if len(units) > 2000:
                                    text = units[:1994].decode("utf-16-le", "surrogatepass") + "..."
                                message += f"\nResponse text:\n{text}"
                            raise Error(message)
                        return APIResponse(
                            url=url,
                            status=status,
                            status_text=response.reason or "",
                            _body=response_body,
                            _headers_array_raw=raw,
                            _fetch_log=tuple(progress.fetch_log),
                        )

                if redirects >= max_redirects:
                    name = "route.fetch" if api_method == "Route.fetch" else api_method
                    raise Error(f"{name}: Max redirect count exceeded")
                redirects += 1
                if (status in {301, 302} and method == "POST") or (status == 303 and method not in {"GET", "HEAD"}):
                    method, body = "GET", None
                    for name in ("content-encoding", "content-language", "content-length", "content-location", "content-type"):
                        headers.pop(name, None)
                progress.remaining()
                location = location.encode("latin-1").decode("utf-8", "replace")
                next_url = _call_with_method_prefix(api_method, _rustwright._api_redirect_url, url, location)
                headers.pop("cookie", None)
                headers.pop("host", None)
                if not _rustwright._api_same_origin(url, next_url):
                    headers.pop("authorization", None)
                url = next_url

        attempt, delay = 1, 0.25
        while True:
            try:
                return send_attempt(method, url, headers.copy() if retries else headers, body)
            except (_api.http_client.HTTPException, OSError) as exc:
                remaining = progress.remaining()
                if progress.deadline is not None and isinstance(exc, _api.socket.timeout):
                    raise _method_timeout_error(api_method, progress.timeout) from None
                if attempt > retries or not isinstance(exc, ConnectionResetError):
                    message = _network_error(exc, progress.address)
                    if retries and attempt > retries:
                        message = f"Failed after {attempt} attempt(s): {message}"
                    if api_method == "Route.fetch":
                        raise Error(f"route.fetch() failed: {message}") from None
                    raise _api_error(api_method, message) from exc
                progress.fetch_log.append(f"  Received ECONNRESET, will retry after {int(delay * 1000)}ms.")
                progress.stopped.wait(delay if remaining is None else min(delay, remaining))
                delay *= 2
                attempt += 1

    def fetch(
        self,
        url_or_request: Any,
        *,
        params: Any = None,
        method: Optional[str] = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        source_request = url_or_request if isinstance(url_or_request, Request) else None
        url = source_request.url if source_request is not None else url_or_request
        if method is None or method == "":
            method = (source_request.method if source_request is not None else None) or "GET"
        resolved_headers = headers if headers is not None else (source_request.headers if source_request is not None else None)
        if (
            source_request is not None
            and data is None
            and form is None
            and multipart is None
        ):
            data = source_request.post_data_buffer
        return self._request(
            method,
            url,
            api_name="fetch",
            headers=resolved_headers,
            data=data,
            form=form,
            multipart=multipart,
            params=params,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def get(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "GET",
            url,
            params=params,
            api_name="get",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def post(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "POST",
            url,
            params=params,
            api_name="post",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def put(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "PUT",
            url,
            params=params,
            api_name="put",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def patch(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "PATCH",
            url,
            params=params,
            api_name="patch",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def delete(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "DELETE",
            url,
            params=params,
            api_name="delete",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def head(
        self,
        url: str,
        *,
        params: Any = None,
        headers: Optional[dict[str, str]] = None,
        data: Any = None,
        form: Optional[Union[dict[str, Any], FormData]] = None,
        multipart: Optional[Union[dict[str, Any], FormData]] = None,
        timeout: Optional[_Milliseconds] = None,
        fail_on_status_code: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
    ) -> APIResponse:
        return self._request(
            "HEAD",
            url,
            params=params,
            api_name="head",
            headers=headers,
            data=data,
            form=form,
            multipart=multipart,
            timeout=timeout,
            fail_on_status_code=fail_on_status_code,
            ignore_https_errors=ignore_https_errors,
            max_redirects=max_redirects,
            max_retries=max_retries,
        )

    def cookies(self, urls: Any = None) -> list[dict[str, Any]]:
        method = "APIRequestContext.cookies"
        self._check_open(method)
        if self._browser_context is not None:
            return self._browser_context.cookies(urls)
        urls = _normalize_cookie_urls(urls, method=method)
        return json.loads(_call_with_method_prefix(method, self._jar.cookies, urls))

    def add_cookies(self, cookies: list[dict[str, Any]]) -> None:
        method = "APIRequestContext.add_cookies"
        self._check_open(method)
        if self._browser_context is not None:
            self._browser_context.add_cookies(cookies)
            return
        normalized = _normalize_add_cookies_payload(cookies, method=method)
        _call_with_method_prefix(method, self._jar.add_cookies, json.dumps(normalized))

    def clear_cookies(self, *, name: Any = None, domain: Any = None, path: Any = None) -> None:
        self._check_open("APIRequestContext.clear_cookies")
        if self._browser_context is not None:
            self._browser_context.clear_cookies(name=name, domain=domain, path=path)
            return
        keys = None
        if name is not None or domain is not None or path is not None:
            keys = {
                (c["name"], c["domain"], c["path"]) for c in self.cookies()
                if _cookie_matches_clear_filters(c, name=name, domain=domain, path=path)
            }
        _call(self._jar.remove, keys)

    def storage_state(
        self,
        *,
        path: Optional[Union[str, Path]] = None,
        indexed_db: Optional[bool] = None,
        opfs: Optional[bool] = None,
    ) -> dict[str, Any]:
        method = "APIRequestContext.storage_state"
        self._check_open(method)
        if self._browser_context is not None:
            return self._browser_context.storage_state(path=path, indexed_db=indexed_db, opfs=opfs)
        for key, value in (("indexed_db", indexed_db), ("opfs", opfs)):
            if value is not None:
                _normalize_boolean_option(value, method=method, name=key)
        state = json.loads(_call(self._jar.storage_state, bool(indexed_db), bool(opfs)))
        return _write_storage_state(state, path)

    def _abort_requests(self, reason: Optional[str]) -> None:
        with self._active_lock:
            if self._closed:
                return
            if reason is not None:
                self._closed_reason = reason
            self._closed = True
            for progress in self._active:
                progress.cancel()
            for response in self._responses.values():
                response.dispose()
            self._responses.clear()

    def dispose(self, *, reason: Optional[str] = None) -> None:
        # A truthy reason closes the context even when its type fails validation.
        if reason is None or isinstance(reason, str) or reason:
            self._abort_requests(str(reason) if reason is not None else None)
        if reason is not None:
            _normalize_string_option(reason, method="APIRequestContext.dispose", name="reason")


def _request_value(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, float):
        if math.isnan(value):
            return "NaN"
        if math.isinf(value):
            return "Infinity" if value > 0 else "-Infinity"
        if value.is_integer() and abs(value) < 1e21:
            return str(int(value))
    return str(value)


def _request_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def _reject_json_constant(value: str) -> None:
    raise json.JSONDecodeError("Invalid JSON constant", value, 0)


def _request_text(text: str) -> str:
    if not text.isascii():
        try:
            text.encode("utf-8")
        except UnicodeEncodeError:
            # Combine UTF-16 pairs and replace only unpaired surrogates.
            return text.encode("utf-16", "surrogatepass").decode("utf-16", "replace")
    return text


def _request_pairs(items: Iterable[tuple[Any, Any]]) -> list[tuple[str, str]]:
    return [(_request_text(str(k)), _request_text(_request_value(v))) for k, v in items if v is not None]


def _prepare_api_request(
    api_method: str, base_url: Optional[str], url: str, headers: Optional[dict[str, str]], data: Any,
    *, params: Any, form: Any, multipart: Any, extra_headers: dict[str, str],
    authorization: Optional[tuple[Optional[str], str]],
) -> tuple[str, dict[str, str], Optional[bytes]]:
    headers = {} if headers is None else _normalize_set_extra_http_headers(headers, method=api_method)
    fields = [*extra_headers.items(), *headers.items()]
    if isinstance(params, bytes):
        params = params.decode("utf-8")
    elif isinstance(params, str):
        params = _request_text(params)
    elif params is not None:
        params = _request_pairs(params.items() if isinstance(params, dict) else params)

    # Python retains binary buffers. The core only needs their length.
    binary = None
    if isinstance(data, bytes):
        binary = data
    elif isinstance(data, str):
        content_type = _request_header_value(headers, "content-type") or ""
        if content_type.partition(";")[0].strip().lower() == "application/json":
            try:
                json.loads(data, parse_constant=_reject_json_constant)
            except json.JSONDecodeError:
                data = _request_json(data)
            data = _request_text(data)
        else:
            data = data.encode("utf-8")
    elif isinstance(data, (dict, list, int, float, bool)):
        try:
            data = _request_text(_request_json(data))
        except ValueError as exc:
            raise Error(f"{api_method}: {exc}") from None
    elif data is not None:
        raise Error(f"{api_method}: Unexpected 'data' type")
    elif form is not None:
        if isinstance(form, FormData):
            for name, value in form._fields:
                if not isinstance(value, (str, int, float)):
                    raise Error(f'Expected string for options.form["{name}"], found File. Please use options.multipart instead.')
        data = _request_pairs(form._fields if isinstance(form, FormData) else form.items())
    elif multipart is not None:
        mime, binary = _multipart_body(multipart)
        fields.insert(0, ("content-type", mime))
    target, prepared, body = _call_with_method_prefix(
        api_method, _rustwright._prepare_api_request, base_url, url, params, fields,
        len(binary) if binary is not None else data, authorization,
    )
    return target, {name.lower(): value for name, value in prepared}, binary if binary is not None else body


def _multipart_body(multipart: Union[dict[str, Any], FormData]) -> tuple[str, bytes]:
    fields = []
    buffers = []
    items = multipart._fields if isinstance(multipart, FormData) else multipart.items()
    for name, value in items:
        name = _request_text(str(name))
        if isinstance(value, (str, int, float)):
            fields.append((name, _request_text(_request_value(value)), None))
            continue
        if isinstance(value, Path):
            filename, mime, buffer = value.name, None, value.read_bytes()
        elif (
            isinstance(value, dict) and isinstance(value.get("name"), str)
            and isinstance(value.get("mimeType"), str) and "buffer" in value
        ):
            filename, mime, buffer = value["name"], value["mimeType"], value["buffer"]
            if not isinstance(buffer, bytes):
                raise Error(f"Unexpected buffer type of 'data.{name}'")
        else:
            raise Error(f"Unexpected value type of 'multipart.{name}'")
        mime = mime or _api.mimetypes.guess_type(filename)[0] or "application/octet-stream"
        fields.append((name, _request_text(filename), mime))
        buffers.append(buffer)
    mime, parts = _call(_rustwright._multipart_parts, fields)
    buffers.append(b"")
    return mime, b"".join(chunk for pair in zip(parts, buffers) for chunk in pair)


class _ResponseHead:
    # http.client accepts EOF instead of the blank line at the end of headers.
    def __init__(self, fp: Any):
        self.fp, self.close = fp, fp.close

    def readline(self, limit: int = -1) -> bytes:
        line = self.fp.readline(limit)
        if len(line) != limit and not line.endswith(b"\n"):
            raise _api.http_client.RemoteDisconnected()
        return line


class _ResponseReset(ConnectionResetError):
    """A retryable reset after the response started."""


@_contextmanager
def _api_response(sock: Any, method: str, *, tunnel: bool = False) -> collections.abc.Iterator[Any]:
    client = _api.http_client
    with client.HTTPResponse(sock, method=method) as response:
        fp = response.fp
        # Preserve the distinct socket errors for a connection that never replied.
        if not tunnel and not fp.peek(1):
            raise client.RemoteDisconnected()
        try:
            if tunnel:
                fp.peek(1)
            response.fp = _ResponseHead(fp)
            try:
                response.begin()
            finally:
                if response.fp is not None:
                    response.fp = fp
            yield response
        except ConnectionResetError as exc:
            if response.headers is None:
                if not tunnel:
                    raise _ResponseReset() from exc
                raise client.HTTPException(_rustwright._api_network_error("proxy_eof", "")) from exc
            if tunnel:
                raise client.IncompleteRead(b"") from exc
            raise


def _read_chunks(fp: Any) -> bytes:
    # http.client skips two bytes after a chunk without checking for CRLF.
    chunks = []
    while True:
        line = fp.readline(65537)
        # EOF immediately after the headers interrupts the stream before its first chunk.
        if not line and not chunks:
            raise ConnectionResetError()
        if len(line) > 65536 or not line.endswith(b"\r\n"):
            raise _api.http_client.IncompleteRead(b"")
        size = line[:-2].partition(b";")[0]
        if not re.fullmatch(rb"[0-9a-fA-F]+", size):
            raise _api.http_client.IncompleteRead(b"")
        remaining = int(size, 16)
        if not remaining:
            while True:
                trailer = fp.readline(65537)
                if trailer == b"\r\n":
                    return b"".join(chunks)
                if len(trailer) > 65536 or not trailer.endswith(b"\r\n") or b":" not in trailer:
                    raise _api.http_client.IncompleteRead(b"")
        while remaining:
            chunk = fp.read(min(remaining, 65536))
            if not chunk:
                raise _api.http_client.IncompleteRead(b"")
            chunks.append(chunk)
            remaining -= len(chunk)
        if fp.read(2) != b"\r\n":
            raise _api.http_client.IncompleteRead(b"")


def _read_api_body(response: Any, api_method: str) -> bytes:
    encoding = ",".join(response.headers.get_all("Content-Encoding", [])).strip().lower()
    try:
        if response.chunked:
            body = _read_chunks(response.fp)
        else:
            body = b"".join(iter(lambda: response.read1(65536), b""))
            if response.length:
                raise ConnectionResetError()
    except ConnectionResetError as exc:
        if encoding in ("gzip", "x-gzip", "br", "deflate"):
            raise _ResponseReset() from exc
        raise _api.http_client.IncompleteRead(b"") from exc
    if body and encoding in ("gzip", "x-gzip", "deflate"):
        import gzip
        import zlib

        try:
            return zlib.decompress(body) if encoding == "deflate" else gzip.decompress(body)
        except (OSError, EOFError, zlib.error) as exc:
            raise _api_error(api_method, f"failed to decompress '{encoding}' encoding: {exc}") from exc
    return body


def _network_error(error: Exception, address: str) -> str:
    if isinstance(error, _api.http_client.RemoteDisconnected):
        kind = "hangup"
    elif isinstance(error, _ResponseReset):
        kind = "response_reset"
    elif isinstance(error, ConnectionResetError):
        kind = "reset"
    elif isinstance(error, _api.http_client.IncompleteRead):
        kind = "incomplete"
    elif isinstance(error, ConnectionRefusedError):
        kind = "refused"
    else:
        return str(error)
    return _rustwright._api_network_error(kind, address)


def _basic_auth_header(username: str, password: str) -> str:
    token = base64.b64encode(f"{username}:{password}".encode("utf-8")).decode("ascii")
    return f"Basic {token}"


def _request_header_value(headers: dict[str, str], name: str) -> Optional[str]:
    wanted = name.lower()
    for key, value in headers.items():
        if key.lower() == wanted:
            return str(value)
    return None


def _encode_route_override_post_data(value: Any) -> Optional[bytes]:
    if isinstance(value, str):
        return value.encode("utf-8")
    if isinstance(value, bytes):
        return value
    if value or isinstance(value, (list, tuple, dict)):
        return _request_json(value).encode("utf-8")
    return None


_OPFS_SNAPSHOT_SCRIPT = """async () => {
  const entries = [];
  async function collect(directory, prefix) {
    for await (const [name, handle] of directory) {
      const path = prefix + name;
      const entry = { path, type: handle.kind };
      entries.push(entry);
      if (handle.kind === 'directory') {
        await collect(handle, path + '/');
      } else {
        const file = await handle.getFile();
        const reader = new FileReader();
        entry.base64 = await new Promise((resolve, reject) => {
          reader.onload = () => resolve(reader.result.split(',')[1]);
          reader.onerror = () => reject(reader.error);
          reader.readAsDataURL(file);
        });
      }
    }
  }
  if (navigator.storage?.getDirectory) await collect(await navigator.storage.getDirectory(), '');
  return entries.sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0);
}"""


def _normalize_cookie_urls(urls: Any, *, method: str = "BrowserContext.cookies") -> list[str]:
    if urls is None:
        return []
    if isinstance(urls, str):
        return [urls]
    if isinstance(urls, (bytes, bytearray)) or not isinstance(urls, (list, tuple)):
        raise Error(f"{method}: urls: expected array, got {_playwright_type_name(urls)}")
    normalized = []
    for index, url in enumerate(urls):
        if not isinstance(url, str):
            raise Error(f"{method}: urls[{index}]: expected string, got {_playwright_type_name(url)}")
        normalized.append(url)
    return normalized


def _matches_cookie_filter(value: str, expected: Any) -> bool:
    if expected is None:
        return True
    if isinstance(expected, str):
        return value == expected
    search = getattr(expected, "search", None)
    if callable(search):
        return search(value) is not None
    return value == str(expected)


def _cookie_matches_clear_filters(
    cookie: dict[str, Any],
    *,
    name: Any = None,
    domain: Any = None,
    path: Any = None,
) -> bool:
    return (
        _matches_cookie_filter(str(cookie.get("name") or ""), name)
        and _matches_cookie_filter(cookie["domain"], domain)
        and _matches_cookie_filter(str(cookie.get("path") or "/"), path)
    )


class APIRequest(_EventEmitter):
    def __init__(self):
        self._contexts: weakref.WeakSet[APIRequestContext] = weakref.WeakSet()

    def new_context(
        self,
        *,
        base_url: Optional[str] = None,
        extra_http_headers: Optional[dict[str, str]] = None,
        http_credentials: Optional[dict[str, Any]] = None,
        ignore_https_errors: Optional[bool] = None,
        proxy: Optional[dict[str, Any]] = None,
        user_agent: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        storage_state: Any = None,
        client_certificates: Optional[list[Any]] = None,
        fail_on_status_code: Optional[bool] = None,
        max_redirects: Optional[int] = None,
    ) -> APIRequestContext:
        method = "APIRequest.new_context"
        if base_url is not None:
            base_url = _normalize_string_option(base_url, method=method, name="base_url")
        if user_agent is not None:
            user_agent = _normalize_string_option(user_agent, method=method, name="user_agent")
        proxy = _normalize_api_proxy_option(proxy, method=method)
        request_options: dict[str, Any] = {
            "extra_http_headers": extra_http_headers,
            "http_credentials": http_credentials,
            "client_certificates": client_certificates,
        }
        _normalize_extra_http_headers_options(request_options, method=method)
        _normalize_http_credentials_options(request_options, method=method)
        _normalize_client_certificates_options(request_options, method=method, allow_non_empty=True)
        extra_http_headers = request_options.get("extra_http_headers")
        http_credentials = request_options.get("http_credentials")
        client_certificates = request_options.get("client_certificates")
        if ignore_https_errors is not None:
            ignore_https_errors = _normalize_boolean_option(
                ignore_https_errors,
                method=method,
                name="ignore_https_errors",
            )
        if fail_on_status_code is not None:
            fail_on_status_code = _normalize_boolean_option(
                fail_on_status_code,
                method=method,
                name="fail_on_status_code",
            )
        if max_redirects is not None:
            max_redirects = _normalize_integer_option(max_redirects, method=method, name="max_redirects")
        context = APIRequestContext(
            base_url=base_url,
            extra_http_headers=extra_http_headers,
            user_agent=user_agent,
            http_credentials=http_credentials,
            ignore_https_errors=bool(ignore_https_errors),
            proxy=proxy,
            timeout=timeout,
            fail_on_status_code=bool(fail_on_status_code),
            max_redirects=max_redirects,
            storage_state=storage_state,
            client_certificates=client_certificates,
            browser_context=None,
        )
        self._contexts.add(context)
        return context


def _normalize_resource_type(value: Any) -> str:
    if value is None:
        return ""
    return str(value).lower()


def _request_from_payload(payload: Optional[dict[str, Any]], page: Optional["Page"] = None) -> Optional[Request]:
    if not isinstance(payload, dict):
        return None
    hop_id = payload.get("hop_id")
    handle = payload.get("_handle")
    if handle is None and page is not None and hop_id is not None:
        handle = page._core.network_handle(hop_id)
    post_data = _post_data_bytes_from_payload(payload) if handle is None else None
    previous = payload.get("redirected_from")
    if previous is not None and handle is not None:
        previous["_handle"] = handle.previous()
    redirected_from = _request_from_payload(previous, page)
    request = Request(
        url=str(payload.get("url") or ""),
        method=str(payload.get("method") or ""),
        headers=None if handle is not None else payload.get("headers") or {},
        _headers_array_cache=[] if handle is not None else payload.get("headers_array") or [],
        post_data=post_data,
        resource_type=_normalize_resource_type(payload.get("resource_type")),
        request_id=payload.get("request_id"),
        frame_id=None if payload.get("frame_id") is None else str(payload.get("frame_id")),
        failure_text=None if payload.get("failure_text") is None else str(payload.get("failure_text")),
        _handle=handle,
        _hop_id=hop_id,
        _revision=payload.get("revision", 0),
        _redirected_from=redirected_from,
        _page=page,
    )
    if page is not None and hop_id is not None:
        with page._network_history_lock_for():
            request = page._adopt_request(request)
            if redirected_from is not None:
                redirected_from._redirected_to = request
    elif redirected_from is not None:
        redirected_from._redirected_to = request
    return request


def _request_from_route_payload(payload: dict[str, Any], page: Optional["Page"] = None) -> Request:
    post_data = _post_data_bytes_from_payload(payload)
    request = Request(
        url=str(payload.get("url") or ""),
        method=str(payload.get("method") or ""),
        headers=payload.get("headers") or {},
        _headers_array_cache=payload.get("headers_array") or [],
        _all_headers_cache=payload.get("all_headers"),
        post_data=post_data,
        resource_type=_normalize_resource_type(payload.get("resource_type")),
        request_id=payload.get("network_id"),
        _pause_id=payload.get("pause_id"),
        frame_id=None if payload.get("frame_id") is None else str(payload.get("frame_id")),
        failure_text=None if payload.get("failure_text") is None else str(payload.get("failure_text")),
        _page=page,
    )
    if page is not None and request._pause_id is not None and request._request_id:
        handle = _call(page._core.route_handle, request._pause_id)
        if handle is not None and (snapshot := handle.snapshot(None, "request")) is not None:
            record = _request_from_payload(_network_payload((snapshot, handle)), page)
            with page._network_history_lock_for():
                record._pause_id = request._pause_id
                record.headers = request.headers
                record._headers_array_cache = request._headers_array_cache
                record._all_headers_cache = request._all_headers_cache
                record._post_data_buffer_cache = post_data
            return record
    return request


def _response_from_payload(
    page: "Page", payload: dict[str, Any], fallback_url: str = "", *, request: Optional[Request] = None,
) -> Response:
    if request is None:
        request = _request_from_payload(payload.get("request"), page)
        if request is not None and hasattr(page, "_adopt_request"):
            request = page._adopt_request(request)
    handle = request._handle if request is not None else payload.get("_handle")
    if handle is None and payload.get("hop_id") is not None:
        handle = page._core.network_handle(payload["hop_id"])
    headers = payload.get("headers") or {}
    status = payload.get("status")
    response = Response(
        url=str(payload.get("url") or fallback_url),
        status=int(status) if isinstance(status, (int, float)) else None,
        status_text=str(payload.get("status_text") or ""),
        headers=headers,
        request_id=payload.get("request_id"),
        request=request,
        _pause_id=payload.get("pause_id"),
        from_disk_cache=bool(payload.get("from_disk_cache")),
        from_service_worker=bool(payload.get("from_service_worker")),
        protocol=None if payload.get("protocol") is None else str(payload.get("protocol")),
        remote_ip_address=None if payload.get("remote_ip_address") is None else str(payload.get("remote_ip_address")),
        remote_port=int(payload.get("remote_port")) if isinstance(payload.get("remote_port"), (int, float)) else None,
        _security_details=payload.get("security_details") if isinstance(payload.get("security_details"), dict) else None,
        _page=page,
        _handle=handle,
        _all_headers_cache=None if handle is not None else payload.get("all_headers"),
        _headers_array_cache=[] if handle is not None else payload.get("headers_array") or [],
    )
    response._redirect = bool(payload.get("is_redirect"))
    if request is not None:
        with page._network_history_lock_for():
            if request._response is not None:
                return request._response
            request._response = response
    return response


def _url_event_matches(target: "Page | BrowserContext", matcher: Any, event: "Request | Response | Worker") -> bool:
    return _url_matches(target._base_url, matcher, event.url, event=event)


def _console_event_matches(matcher: Any, event: "ConsoleMessage") -> bool:
    if matcher is None:
        return True
    if callable(matcher):
        return bool(matcher(event))
    if isinstance(matcher, dict):
        native_matcher = _native_event_matcher("console", matcher)
        if native_matcher is not None:
            event_type = native_matcher["event_type"]
            text = native_matcher["text"]
            if event_type is not None and event.type != event_type:
                return False
            if text is None:
                return True
            return event.text == text if native_matcher["exact_text"] else text in event.text
    return str(matcher) in event.text


def _dialog_event_matches(matcher: Any, event: "Dialog") -> bool:
    if matcher is None:
        return True
    if callable(matcher):
        return bool(matcher(event))
    return str(matcher) in event.message


def _page_error_message_from_description(description: Any) -> str:
    text = str(description).splitlines()[0]
    if ":" in text:
        prefix, rest = text.split(":", 1)
        if prefix.endswith("Error") or prefix in {"Error", "TypeError", "ReferenceError", "SyntaxError", "RangeError"}:
            text = rest.strip() or text
    return text or "Page error"


def _page_error_from_payload(payload: dict[str, Any]) -> Error:
    details = payload.get("exceptionDetails") if isinstance(payload.get("exceptionDetails"), dict) else payload
    exception = details.get("exception") if isinstance(details.get("exception"), dict) else {}
    description = exception.get("description") or exception.get("value") or details.get("text") or "Page error"
    text = _page_error_message_from_description(description)
    error = Error(text)
    setattr(error, "_location", payload["location"])
    setattr(error, "stack", str(description))
    setattr(error, "name", str(exception.get("className") or "Error"))
    return error


def _page_error_event_matches(matcher: Any, event: Error) -> bool:
    if matcher is None:
        return True
    if callable(matcher):
        return bool(matcher(event))
    if isinstance(matcher, dict):
        native_matcher = _native_event_matcher("pageerror", matcher)
        if native_matcher is not None:
            event_type = native_matcher["event_type"]
            text = native_matcher["text"]
            if event_type is not None and getattr(event, "name", "Error") != event_type:
                return False
            if text is None:
                return True
            return str(event) == text if native_matcher["exact_text"] else text in str(event)
    return str(matcher) in str(event)


def _websocket_event_matches(page: "Page", matcher: Any, event: "WebSocket") -> bool:
    return _url_matches(page._base_url, matcher, event.url, web_socket=True, event=event)


def _websocket_from_payload(page: "Page", payload: dict[str, Any]) -> "WebSocket":
    return WebSocket(
        url=str(payload.get("url") or ""),
        page=page,
        request_id=None if payload.get("request_id") is None else str(payload.get("request_id")),
        closed=bool(payload.get("closed")),
    )


def _websocket_frame_value(payload: dict[str, Any]) -> str | bytes:
    data = "" if payload.get("data") is None else str(payload.get("data"))
    try:
        opcode = int(payload.get("opcode"))
    except (TypeError, ValueError):
        opcode = 1
    if opcode == 2:
        return base64.b64decode(data)
    return data


def _event_handler_positional_args(handler: Callable[..., Any], args: tuple[Any, ...]) -> tuple[Any, ...]:
    try:
        signature = inspect.signature(handler)
    except (TypeError, ValueError):
        return args
    parameters = list(signature.parameters.values())
    if any(parameter.kind == parameter.VAR_POSITIONAL for parameter in parameters):
        return args
    positional = [
        parameter
        for parameter in parameters
        if parameter.kind in (parameter.POSITIONAL_ONLY, parameter.POSITIONAL_OR_KEYWORD)
    ]
    if len(positional) < len(args):
        return args[: len(positional)]
    return args


def _emit_event(
    handlers: dict[str, list[Callable[..., Any]]],
    event: str,
    *args: Any,
    isolate_exceptions: bool = False,
) -> None:
    first_error: Optional[BaseException] = None
    for handler in list(handlers.get(event, [])):
        try:
            handler(*_event_handler_positional_args(handler, args))
        except BaseException as exc:
            if not isolate_exceptions:
                raise
            if first_error is None:
                first_error = exc
    if first_error is not None:
        raise first_error


_DEFAULT_EVENT_TIMEOUT_MESSAGE = 'Timeout {timeout}ms exceeded while waiting for event "{event}"'


def _identity_event_payload(payload: Any) -> Any:
    return payload


def _json_event_payload(payload: Any) -> Any:
    if isinstance(payload, (str, bytes, bytearray)):
        return json.loads(payload)
    return payload


def _callable_event_matches(_target: Any, matcher: Any, value: Any) -> bool:
    return matcher is None or bool(matcher(value))


def _event_matcher_kind(kind: str) -> str:
    return kind.rsplit(".", 1)[-1]


def _validate_event_matcher(kind: str, matcher: Any, *, method: str, target: Any = None) -> None:
    if target is not None and kind in {
        "request", "response", "requestfinished", "requestfailed", "websocket", "worker", "serviceworker",
    }:
        _validate_url_glob(target._base_url, matcher, method=method, web_socket=kind == "websocket")
        return
    if (
        _event_matcher_kind(kind) not in {"console", "pageerror"}
        or matcher is None
        or callable(matcher)
        or isinstance(matcher, str)
    ):
        return
    if not isinstance(matcher, dict):
        return
    allowed = {"text", "event_type", "type", "contains", "exact"}
    for key in matcher:
        if key not in allowed:
            raise Error(f"{method}: predicate: unexpected key {key!r}")
    for key in ("text", "event_type", "type"):
        if key in matcher and not isinstance(matcher[key], str):
            raise Error(
                f"{method}: predicate.{key}: expected string, got {_playwright_type_name(matcher[key])}"
            )
    for key in ("contains", "exact"):
        if key in matcher and not isinstance(matcher[key], bool):
            raise Error(
                f"{method}: predicate.{key}: expected boolean, got {_playwright_type_name(matcher[key])}"
            )
    if not any(key in matcher for key in ("text", "event_type", "type")):
        raise Error(f"{method}: predicate: expected text or event_type")


def _native_event_matcher(kind: str, matcher: Any) -> Optional[dict[str, Any]]:
    """Return the lossless matcher subset that the Rust waiter can evaluate."""
    if _event_matcher_kind(kind) not in {"console", "pageerror"} or matcher is None or callable(matcher):
        return None
    if isinstance(matcher, str):
        return {"text": matcher, "exact_text": False}
    if not isinstance(matcher, dict):
        return None
    _validate_event_matcher(kind, matcher, method="event matcher")
    text = matcher.get("text")
    event_type = matcher.get("event_type", matcher.get("type"))
    contains = matcher.get("contains", False)
    exact = matcher.get("exact", False)
    if "contains" in matcher:
        exact = not contains
    return {
        "event_type": event_type,
        "text": text,
        "exact_text": exact,
    }


def _network_payload(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, tuple):
        return _json_event_payload(raw)
    snapshot, handle = raw
    payload = json.loads(snapshot)
    if handle is not None and isinstance(payload, dict):
        payload.get("request", payload)["_handle"] = handle
    return payload


def _network_event_from_payload(page: "Page", payload: dict[str, Any], kind: str) -> Request | Response:
    event: Request | Response
    if kind == "request":
        event = _request_from_payload(payload, page) or Request(url="", _page=page)
        event = page._record_request(event)
    elif kind == "response":
        event = _response_from_payload(page, payload)
        page._record_response(event)
    elif kind in {"requestfinished", "requestfailed"}:
        event = _request_from_payload(payload, page) or Request(url="", _page=page)
        event = page._adopt_request(event)
    else:
        raise Error(f"unsupported network event kind: {kind}")
    return event


_network_owners = threading.RLock()


def _network_connection(target):
    context = target._context if isinstance(target, Page) else target
    return getattr(context, "_browser", None) or context or target


def _bind_network(page):
    context = page._context
    if context is not None and not hasattr(context, "_network_key"):
        context._network_key = _call(page._core.network_key)
    if not hasattr(page, "_network_key"):
        page._network_key = page._core.bind_network(
            context._network_key if context is not None else 0, page._preparing_network,
        )
        if context is not None:
            previous = context._network_pages.get(page._network_key)
            if isinstance(previous, _UnreportedNetwork):
                previous.bind(page)
            context._network_pages[page._network_key] = page


def _network_emitter(target):
    from ._delivery import for_owner

    with _network_owners:
        if (emitter := getattr(target, "_network_emitter", None)) is not None:
            return emitter
        connection = _network_connection(target)
        delivery = for_owner(connection, getattr(connection, "_delivery_loop", None))
        if isinstance(target, Page):
            _bind_network(target)
            core = target._core
        else:
            core = target._cookie_context()
            if not hasattr(target, "_network_key"):
                target._network_key = _call(core.network_key)
            for page in _context_pages(target):
                _bind_network(page)
        emitter = target._network_emitter = _NetworkEmitter(delivery, target, core)
        return emitter


def _listen_network(target, event, handler, once=False, mapper=None):
    emitter = _network_emitter(target)
    emitter.add(event, handler, once, mapper=mapper)
    if isinstance(target, BrowserContext) and not target._closed:
        for page in _context_pages(target):
            target._ensure_page_popup_bridge(page)


class _NetworkEmitter(Emitter):
    per_event = True

    def __init__(self, owner, target, core):
        self.target = target
        self.core = core
        self.waits = set()
        self.end_reason = None
        super().__init__(owner, target._network_key, self.update, self.messages, _event_handler_positional_args)

    def disconnect(self, reason=None):
        with self.lock:
            self.end_reason = self.end_reason or reason or "closed"
            waits = tuple(self.waits)
        for wait in waits:
            wait.closed(self.end_reason)

    def close(self):
        self.disconnect()
        with self.lock:
            self.interest(False)
            with self.owner.condition:
                self.owner.objects.pop(self.key, None)

    def listening(self):
        with self.lock:
            return bool(self.listeners)

    def update(self, enabled):
        if enabled and self.target._closed:
            return False
        mask = sum(1 << i for i, event in enumerate(_NETWORK_EVENTS) if event in self.listeners) if enabled else 0
        if enabled and "_route" in self.listeners:
            mask |= 16
        port = self.core.network_interest(self.key, mask)
        if enabled and port is False:
            self.disconnect()
        return port

    def messages(self, kind, data):
        if kind == "end":
            self.disconnect(data)
        else:
            yield kind, data

    def network_units(self, kind, key, context, revision, handle, audience):
        snapshot = handle.snapshot(revision, kind)
        if snapshot is None:
            return
        payload = _network_payload((snapshot, handle))
        with _network_owners:
            page = self.target if self.key == key else self.target._network_pages.get(key)
            if page is None:
                # A context can see traffic even if the popup never finishes setup.
                page = _UnreportedNetwork(self.core, handle, self.target._default_timeout)
                self.target._network_pages[key] = page
            if isinstance(page, _UnreportedNetwork):
                value = _network_event_from_payload(page, payload, kind)
            else:
                value = None
        if value is None:
            value = _network_event_from_payload(page, payload, kind)
        destinations = (context, key)
        if audience == "context":
            destinations = (context,)
        elif audience == "page":
            destinations = (key,)
        for destination in destinations:
            emitter = self.owner.lookup(kind, destination)
            if emitter is not None:
                yield from emitter.sync_units(kind, (value, page, revision))

    def _invoke(self, registration, payload):
        value, page, revision = payload
        context = registration.context.copy()
        context.run(_EVENT_DISPATCH_SEQUENCE.set, (page, revision))
        context.run(_EVENT_DISPATCH_OWNER.set, _running_asyncio_loop_and_task()[1])
        fn = registration.original
        if registration.mapper is not None:
            value = registration.mapper(value)
        result = context.run(fn, *self.trim(fn, (value,)))
        if not inspect.isawaitable(result):
            return False

        async def run():
            _EVENT_DISPATCH_OWNER.set(_running_asyncio_loop_and_task()[1])
            await result

        context.run(self.owner.schedule, run())
        return True


def _network_wait_message(kind, display, matcher):
    message = _event_timeout_message(kind, display)
    if kind not in ("request", "response") or not isinstance(matcher, (str, re.Pattern)):
        return message
    address = matcher if isinstance(matcher, str) else matcher.pattern
    if len(address) > 50:
        address = address[:49] + "…"
    if isinstance(matcher, str):
        address = f'"{address}"'
    else:
        flags = "".join(flag for flag, bit in (("i", re.I), ("m", re.M), ("s", re.S)) if matcher.flags & bit)
        address = f"/{address}/{flags}"
    return f"{message}\nCall log:\n  - waiting for {kind} {address}"


class _NetworkWait:
    def __init__(self, target, event, matcher, timeout, method=None):
        method = method or f"{type(target).__name__}.wait_for_event"
        _validate_event_matcher(event, matcher, method=method, target=target)
        available = _check_event_owner(target, timeout)
        self.target = target
        self.event = event
        self.matcher = matcher
        self.deadline, display = _event_deadline_for_target(target, timeout, method=method)
        self.message = _network_wait_message(event, display, matcher)
        self.result = _api._Future()
        self.lock = threading.Lock()
        self.tasks = set()
        self.handler = self.observe
        self.emitter = None
        if not available:
            return
        if getattr(target, "_crashed", False):
            self.closed("crashed")
            return
        try:
            self.emitter = _network_emitter(target)
            with self.emitter.lock:
                if self.emitter.end_reason is not None:
                    self.closed(self.emitter.end_reason)
                    return
                self.emitter.waits.add(self)
            _listen_network(target, event, self.handler)
            if not self.result.done() and (self.emitter.owner.closed or not _check_event_owner(target, timeout)):
                self.closed()
        except TargetClosedError:
            self.closed()
        except BaseException:
            self.dispose()
            raise

    def closed(self, reason=None):
        if reason == "crashed" or getattr(self.target, "_crashed", False):
            self.settle(error=Error("Page crashed"))
            return
        self.settle(error=_event_close_error(self.target))

    def settle(self, value=None, error=None):
        with self.lock:
            if self.result.done():
                return
            if error is None:
                self.result.set_result(value)
            else:
                self.result.set_exception(error)

    def observe(self, value):
        if self.result.done():
            return
        if self.deadline is not None and time.monotonic() >= self.deadline:
            self.expire()
            return
        try:
            with _network_predicate(self.deadline):
                if callable(self.matcher):
                    match = self.matcher(value)
                else:
                    match = _url_event_matches(self.target, self.matcher, value)
            if inspect.isawaitable(match):
                return self.check_async(match, value)
            if match:
                self.settle(value)
        except BaseException as error:
            self.settle(error=error)

    async def check_async(self, match, value):
        import asyncio

        task = asyncio.current_task()
        with self.lock:
            if self.result.done():
                if inspect.iscoroutine(match):
                    match.close()
                return
            self.tasks.add(task)
        try:
            with _network_predicate(self.deadline):
                if await match:
                    if self.deadline is not None and time.monotonic() >= self.deadline:
                        self.expire()
                    else:
                        self.settle(value)
        except BaseException as error:
            self.settle(error=error)
        finally:
            with self.lock:
                self.tasks.discard(task)

    def expire(self):
        self.settle(error=TimeoutError(self.message))

    def dispose(self):
        if self.emitter is not None:
            with self.emitter.lock:
                self.emitter.waits.discard(self)
            self.target.remove_listener(self.event, self.handler)
        with self.lock:
            if not self.result.done():
                self.result.cancel()
            tasks = tuple(self.tasks)
        for task in tasks:
            loop = task.get_loop()
            if not loop.is_closed():
                loop.call_soon_threadsafe(task.cancel)

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        try:
            if exc_type is None:
                self.value
        finally:
            self.dispose()

    def is_done(self):
        return self.result.done()

    @property
    def value(self):
        if not self.result.done():
            import concurrent.futures
            hand_over()
            remaining = None if self.deadline is None else max(0, self.deadline - time.monotonic())
            if not concurrent.futures.wait([self.result], timeout=remaining).done:
                self.expire()
        return self.result.result()


def _page_console_waiter(page: "Page", timeout_ms: Optional[float] = None) -> Any:
    return _call(page._core.console_event_waiter, timeout_ms)


def _page_console_from_payload(page: "Page", payload: dict[str, Any]) -> ConsoleMessage:
    session_id = payload.get("session_id")
    with page._worker_state_lock:
        worker = page._closed_workers_by_session.get(session_id)
        if worker is None:
            worker = next(
                (item for item in page._workers.values() if session_id and item._session_id == session_id),
                None,
            )
    return ConsoleMessage(page, payload, worker=worker)


def _page_download_payload_matches(page: "Page", payload: Any) -> bool:
    return isinstance(payload, dict) and page._download_payload_belongs_to_page(payload)


def _page_popup_from_core(page: "Page", core: Any) -> "Page":
    if page._context is not None:
        return page._context._adopt_popup(core, opener=page)
    popup = Page(core)
    popup._opener = page
    return popup


def _listen_for_targets(owner: Any, kind: str, waiter: Any, wait: Callable[..., Any]) -> None:
    def active() -> bool:
        return owner._event_listeners_active() if kind == "popup" else not owner._closed

    try:
        while active() and not waiter.closed:
            try:
                event = wait(timeout=500.0, waiter=waiter)
            except TimeoutError:
                continue
            except Exception as exc:
                if not active() or (isinstance(exc, Error) and exc.kind == "disconnected"):
                    break
                import logging

                logging.getLogger("rustwright").warning("Could not deliver %s: %s", kind, exc)
                if kind == "popup" and owner._context is not None:
                    _emit_event(owner._context._event_handlers, "_popup_error", exc)
                continue
            if kind == "popup":
                owner._dispatch_event_handlers("popup", event)
        if active() and kind == "popup" and owner._context is not None:
            _emit_event(owner._context._event_handlers, "_popup_error", Error("CDP event stream closed"))
    finally:
        waiter.close()


def _context_background_page_from_core(context: "BrowserContext", core: Any) -> "Page":
    return context._background_page_from_core(core)


def _context_service_worker_from_core(context: "BrowserContext", core: Any) -> "Worker":
    return context._service_worker_from_core(core)


def _emit_background_page(context: "BrowserContext", page: "Page") -> None:
    _emit_event(context._event_handlers, "backgroundpage", page)


def _emit_service_worker(context: "BrowserContext", worker: "Worker") -> None:
    context._emit_service_worker_event(worker)


def _mark_websocket_closed(websocket: "WebSocket") -> None:
    if websocket._closed:
        return
    websocket._closed = True
    websocket._emit_local_event("close", websocket)


def _emit_websocket_value(websocket: "WebSocket", event: str, value: Any) -> None:
    if event == "close":
        websocket._closed = True
    websocket._emit_local_event(event, value)


def _mark_worker_closed(worker: "Worker") -> None:
    _emit_worker_value(worker, "close", worker)



def _emit_worker_value(worker: "Worker", event: str, value: Any) -> None:
    if event == "close":
        with worker._event_thread_lock:
            if getattr(worker, "_close_event_fired", False) or worker._closed:
                return
            worker._close_event_fired = True
            worker._closed = True
            handlers = list(worker._event_handlers_for_emitter().get(event, []))
        _emit_event({event: handlers}, event, value, isolate_exceptions=True)
        return
    worker._emit_local_event(event, value)



def _enter_page_cdp_event_context(page: "Page") -> None:
    page._active_page_cdp_event_contexts = getattr(page, "_active_page_cdp_event_contexts", 0) + 1


def _exit_page_cdp_event_context(page: "Page") -> None:
    page._active_page_cdp_event_contexts = max(
        getattr(page, "_active_page_cdp_event_contexts", 1) - 1,
        0,
    )


@dataclass(frozen=True)
class _EventWaiterDescriptor:
    """Declarative Python boundary behavior for one typed native event stream."""

    event: str
    timeout_method: str
    waiter_factory: Callable[[Any], Any]
    payload_to_value: Callable[[Any, Any], Any]
    matches: Callable[[Any, Any, Any], bool] = _callable_event_matches
    decode_payload: Callable[[Any], Any] = _json_event_payload
    payload_filter: Optional[Callable[[Any, Any], bool]] = None
    on_match: Optional[Callable[[Any, Any], None]] = None
    competing_waiter_factory: Optional[Callable[[Any], Any]] = None
    competing_error: Optional[str] = None
    on_competing_event: Optional[Callable[[Any], None]] = None
    recreate_waiter_on_timeout: bool = False
    recreate_waiter_on_rejection: bool = False
    max_wait_ms: Optional[float] = None
    apply_predicate: bool = True
    check_owner_unavailability: bool = True
    value_unavailable_returns_none: bool = False
    local_context_if_owner_closed: bool = False
    timeout_message: str = _DEFAULT_EVENT_TIMEOUT_MESSAGE
    context_manager: str = "native"
    on_context_enter: Optional[Callable[[Any], None]] = None
    on_context_exit: Optional[Callable[[Any], None]] = None


_EVENT_WAITER_DESCRIPTORS: dict[str, _EventWaiterDescriptor] = {
    "console": _EventWaiterDescriptor(
        event="console",
        timeout_method="Page.wait_for_event",
        waiter_factory=_page_console_waiter,
        payload_to_value=_page_console_from_payload,
        matches=lambda _page, matcher, event: _console_event_matches(matcher, event),
        context_manager="native",
    ),
    "dialog": _EventWaiterDescriptor(
        event="dialog",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._core.dialog_event_waiter(),
        payload_to_value=lambda page, payload: Dialog(page, payload),
        matches=lambda _page, matcher, event: _dialog_event_matches(matcher, event),
        context_manager="listener",
    ),
    "pageerror": _EventWaiterDescriptor(
        event="pageerror",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._page_error_event_waiter(),
        payload_to_value=lambda _page, payload: _page_error_from_payload(payload),
        matches=lambda _page, matcher, event: _page_error_event_matches(matcher, event),
    ),
    "download": _EventWaiterDescriptor(
        event="download",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._download_event_waiter(),
        payload_to_value=lambda page, payload: Download(page, payload, accepted=page._accept_downloads),
        payload_filter=_page_download_payload_matches,
    ),
    "filechooser": _EventWaiterDescriptor(
        event="filechooser",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._file_chooser_event_waiter(),
        payload_to_value=lambda page, payload: FileChooser(page, payload),
    ),
    "popup": _EventWaiterDescriptor(
        event="popup",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._popup_event_waiter(),
        payload_to_value=_page_popup_from_core,
        decode_payload=_identity_event_payload,
        context_manager="threaded",
    ),
    "websocket": _EventWaiterDescriptor(
        event="websocket",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._core.websocket_event_waiter("created"),
        payload_to_value=lambda page, payload: _websocket_from_payload(page, payload),
        matches=_websocket_event_matches,
        recreate_waiter_on_rejection=True,
    ),
    "worker": _EventWaiterDescriptor(
        event="worker",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: page._worker_event_waiter(),
        payload_to_value=lambda page, core: page._worker_from_core(core),
        matches=_url_event_matches,
        decode_payload=_identity_event_payload,
    ),
    "load": _EventWaiterDescriptor(
        event="load",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: _call(page._core.cdp_session).event_waiter("Page.loadEventFired"),
        payload_to_value=lambda page, _payload: page,
        decode_payload=_identity_event_payload,
        on_context_enter=_enter_page_cdp_event_context,
        on_context_exit=_exit_page_cdp_event_context,
    ),
    "domcontentloaded": _EventWaiterDescriptor(
        event="domcontentloaded",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: _call(page._core.cdp_session).event_waiter("Page.domContentEventFired"),
        payload_to_value=lambda page, _payload: page,
        decode_payload=_identity_event_payload,
        on_context_enter=_enter_page_cdp_event_context,
        on_context_exit=_exit_page_cdp_event_context,
    ),
    "frameattached": _EventWaiterDescriptor(
        event="frameattached",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: _call(page._core.cdp_session).event_waiter("Page.frameAttached"),
        payload_to_value=lambda page, payload: page._frame_from_attached_payload(payload),
    ),
    "framedetached": _EventWaiterDescriptor(
        event="framedetached",
        timeout_method="Page.wait_for_event",
        waiter_factory=lambda page: _call(page._core.cdp_session).event_waiter("Page.frameDetached"),
        payload_to_value=lambda page, payload: page._frame_from_detached_payload(payload),
    ),
    "backgroundpage": _EventWaiterDescriptor(
        event="backgroundpage",
        timeout_method="BrowserContext.wait_for_event",
        waiter_factory=lambda context: context._background_page_event_waiter(),
        payload_to_value=_context_background_page_from_core,
        decode_payload=_identity_event_payload,
        on_match=_emit_background_page,
    ),
    "serviceworker": _EventWaiterDescriptor(
        event="serviceworker",
        timeout_method="BrowserContext.wait_for_event",
        waiter_factory=lambda context: context._service_worker_event_waiter(),
        payload_to_value=_context_service_worker_from_core,
        matches=_url_event_matches,
        decode_payload=_identity_event_payload,
        on_match=_emit_service_worker,
    ),
    "websocket.close": _EventWaiterDescriptor(
        event="close",
        timeout_method="WebSocket.wait_for_event",
        waiter_factory=lambda websocket: websocket._event_waiter("close"),
        payload_to_value=lambda websocket, _payload: websocket,
        decode_payload=_identity_event_payload,
        on_match=lambda websocket, value: _emit_websocket_value(websocket, "close", value),
        check_owner_unavailability=False,
        value_unavailable_returns_none=True,
    ),
    "websocket.framesent": _EventWaiterDescriptor(
        event="framesent",
        timeout_method="WebSocket.wait_for_event",
        waiter_factory=lambda websocket: websocket._event_waiter("framesent"),
        payload_to_value=lambda _websocket, payload: _websocket_frame_value(payload),
        competing_waiter_factory=lambda websocket: websocket._event_waiter("close"),
        competing_error="Socket closed",
        on_competing_event=_mark_websocket_closed,
        recreate_waiter_on_timeout=True,
        recreate_waiter_on_rejection=True,
        max_wait_ms=50.0,
        value_unavailable_returns_none=True,
    ),
    "websocket.framereceived": _EventWaiterDescriptor(
        event="framereceived",
        timeout_method="WebSocket.wait_for_event",
        waiter_factory=lambda websocket: websocket._event_waiter("framereceived"),
        payload_to_value=lambda _websocket, payload: _websocket_frame_value(payload),
        competing_waiter_factory=lambda websocket: websocket._event_waiter("close"),
        competing_error="Socket closed",
        on_competing_event=_mark_websocket_closed,
        recreate_waiter_on_timeout=True,
        recreate_waiter_on_rejection=True,
        max_wait_ms=50.0,
        value_unavailable_returns_none=True,
    ),
    "websocket.socketerror": _EventWaiterDescriptor(
        event="socketerror",
        timeout_method="WebSocket.wait_for_event",
        waiter_factory=lambda websocket: websocket._event_waiter("socketerror"),
        payload_to_value=lambda _websocket, payload: "" if payload.get("error") is None else str(payload.get("error")),
        competing_waiter_factory=lambda websocket: websocket._event_waiter("close"),
        competing_error="Socket closed",
        on_competing_event=_mark_websocket_closed,
        recreate_waiter_on_timeout=True,
        recreate_waiter_on_rejection=True,
        max_wait_ms=50.0,
        value_unavailable_returns_none=True,
    ),
    "worker.console": _EventWaiterDescriptor(
        event="console",
        timeout_method="Worker.wait_for_event",
        waiter_factory=lambda worker: worker._event_waiter("console"),
        payload_to_value=lambda worker, payload: ConsoleMessage(worker._page, payload, worker=worker),
        matches=lambda _worker, matcher, event: _console_event_matches(matcher, event),
        competing_waiter_factory=lambda worker: worker._event_waiter("close"),
        competing_error=_TARGET_CLOSED_MESSAGE,
        on_competing_event=_mark_worker_closed,
        recreate_waiter_on_rejection=True,
        max_wait_ms=50.0,
        on_match=lambda worker, value: _emit_worker_value(worker, "console", value),
        value_unavailable_returns_none=True,
    ),
    "worker.close": _EventWaiterDescriptor(
        event="close",
        timeout_method="Worker.wait_for_event",
        waiter_factory=lambda worker: worker._event_waiter("close"),
        payload_to_value=lambda worker, _payload: worker,
        decode_payload=_identity_event_payload,
        apply_predicate=False,
        on_match=lambda worker, value: _emit_worker_value(worker, "close", value),
        check_owner_unavailability=False,
        value_unavailable_returns_none=True,
        local_context_if_owner_closed=True,
    ),
}


def _event_waiter_descriptor(kind: str) -> _EventWaiterDescriptor:
    try:
        return _EVENT_WAITER_DESCRIPTORS[kind]
    except KeyError:
        raise Error(f"unsupported event waiter kind: {kind}") from None


def _descriptor_timeout_message(descriptor: _EventWaiterDescriptor, timeout_display: str) -> str:
    return descriptor.timeout_message.format(timeout=timeout_display, event=descriptor.event)


def _descriptor_remaining_ms(
    descriptor: _EventWaiterDescriptor,
    timeout_display: str,
    deadline: Optional[float],
) -> float:
    if deadline is None:
        return 1000.0
    remaining = (deadline - time.monotonic()) * 1000
    if remaining <= 0:
        raise TimeoutError(_descriptor_timeout_message(descriptor, timeout_display))
    return remaining

def _create_descriptor_waiter(
    target: Any,
    descriptor: _EventWaiterDescriptor,
    deadline: Optional[float],
    timeout_display: str,
) -> Any:
    def setup_timeout() -> Optional[float]:
        if deadline is None:
            return None
        return _descriptor_remaining_ms(descriptor, timeout_display, deadline)

    def setup_call(factory: Callable[[Optional[float]], Any]) -> Any:
        try:
            return factory(setup_timeout())
        except TimeoutError:
            raise TimeoutError(_descriptor_timeout_message(descriptor, timeout_display)) from None

    if descriptor.event == "console" and target.__class__.__name__ == "Page":
        return setup_call(lambda remaining: _page_console_waiter(target, remaining))
    if descriptor.event == "pageerror" and target.__class__.__name__ == "Page":
        return setup_call(lambda remaining: target._page_error_event_waiter(remaining))
    return descriptor.waiter_factory(target)


def _wait_for_descriptor_event(
    target: Any,
    kind: str,
    matcher: Any = None,
    *,
    timeout: Optional[float] = None,
    waiter: Any = None,
    competing_waiter: Any = None,
    reject_on_close: bool = True,
    method: Optional[str] = None,
    deadline: Any = _UNSET,
    timeout_display: Optional[str] = None,
) -> Any:
    _validate_event_matcher(kind, matcher, method=method or _event_waiter_descriptor(kind).timeout_method, target=target)
    release = None
    dialog_release = None
    if (
        waiter is None
        and target.__class__.__name__ == "Page"
        and kind == "dialog"
    ):
        acquire = getattr(target, "_acquire_dialog_waiter", None)
        if callable(acquire):
            dialog_release = acquire()
    if (
        waiter is None
        and target.__class__.__name__ == "Page"
        and kind in {"console", "worker"}
    ):
        acquire = getattr(target, "_acquire_worker_waiter_interest", None)
        if callable(acquire):
            release = acquire()
    try:
        if waiter is None and kind in {"popup", "backgroundpage", "serviceworker"}:
            descriptor = _event_waiter_descriptor(kind)
            if deadline is _UNSET:
                deadline, timeout_display = _event_deadline_for_target(
                    target, timeout, method=method or descriptor.timeout_method,
                )
            waiter = descriptor.waiter_factory(target)
            release = waiter.close
        value = _wait_for_descriptor_event_impl(
            target,
            kind,
            matcher,
            timeout=timeout,
            waiter=waiter,
            competing_waiter=competing_waiter,
            reject_on_close=reject_on_close,
            method=method,
            deadline=deadline,
            timeout_display=timeout_display,
        )
        if dialog_release is not None and isinstance(value, Dialog):
            target._capture_dialog(value, dialog_release)
            dialog_release = None
        return value
    finally:
        if release is not None:
            release()
        if dialog_release is not None:
            dialog_release()

def _wait_for_descriptor_event_impl(
    target: Any,
    kind: str,
    matcher: Any = None,
    *,
    timeout: Optional[float] = None,
    waiter: Any = None,
    competing_waiter: Any = None,
    reject_on_close: bool = True,
    method: Optional[str] = None,
    deadline: Any = _UNSET,
    timeout_display: Optional[str] = None,
) -> Any:
    """Drive a typed native waiter without duplicating deadline or predicate policy."""

    descriptor = _event_waiter_descriptor(kind)
    if deadline is _UNSET:
        deadline, timeout_display = _event_deadline_for_target(
            target,
            timeout,
            method=method or descriptor.timeout_method,
        )
    elif timeout_display is None:
        _, timeout_display = _event_timeout_for_target(
            target,
            timeout,
            method=method or descriptor.timeout_method,
        )
    if waiter is None:
        waiter = _create_descriptor_waiter(target, descriptor, deadline, timeout_display)
    if descriptor.competing_waiter_factory is not None:
        competing_waiter = competing_waiter or descriptor.competing_waiter_factory(target)
    owner = (
        target
        if reject_on_close
        and descriptor.check_owner_unavailability
        and descriptor.competing_waiter_factory is None
        else None
    )
    native_wait_matching = getattr(waiter, "wait_matching", None)
    native_wait = kind in {"console", "pageerror"} and callable(native_wait_matching)
    native_matcher = _native_event_matcher(kind, matcher) if native_wait else None

    def matches(candidate: Any) -> bool:
        if not descriptor.apply_predicate:
            return True
        return descriptor.matches(target, matcher, candidate)

    while True:
        remaining = _descriptor_remaining_ms(descriptor, timeout_display, deadline)
        if native_wait:
            # A disabled Python timeout is represented by a long native wait. The
            # native waiter still wakes on its owner and broadcast notifications.
            step = remaining if deadline is not None else 24 * 60 * 60 * 1000.0
        else:
            step = _event_wait_step(remaining, owner)
            if descriptor.max_wait_ms is not None:
                step = min(step, descriptor.max_wait_ms)
        poll_started = time.monotonic()
        try:
            if native_matcher is not None:
                raw_payload = _call(native_wait_matching, step, **native_matcher)
            else:
                raw_payload = _call(waiter.wait, step)
        except TimeoutError:
            if competing_waiter is not None:
                try:
                    _call(competing_waiter.wait, 1.0)
                except TimeoutError:
                    if descriptor.recreate_waiter_on_timeout:
                        waiter = _create_descriptor_waiter(target, descriptor, deadline, timeout_display)
                        competing_waiter = descriptor.competing_waiter_factory(target)
                else:
                    if descriptor.on_competing_event is not None:
                        descriptor.on_competing_event(target)
                    raise Error(descriptor.competing_error or _TARGET_CLOSED_MESSAGE) from None
            if owner is not None:
                _raise_if_owner_unavailable(owner, use_close_reason=True)
            if deadline is not None and (deadline - time.monotonic()) <= 0:
                raise TimeoutError(_descriptor_timeout_message(descriptor, timeout_display)) from None
            if native_wait:
                continue
            poll_deadline = poll_started + 0.02
            if deadline is not None:
                poll_deadline = min(poll_deadline, deadline)
            _sleep_until_next_poll(poll_deadline)
            continue
        except Error as exc:
            if owner is not None:
                try:
                    _raise_if_owner_unavailable(owner, use_close_reason=True)
                except Error:
                    raise
                if getattr(owner, "_closing", False) or getattr(owner, "_disconnecting_over_cdp", False):
                    close_reason = getattr(owner, "_closed_reason", None)
                    if close_reason:
                        raise Error(str(close_reason))
            if kind in {"popup", "backgroundpage", "serviceworker"} and exc.kind == "disconnected":
                raise _copy_wire_error_metadata(exc, Error("CDP event stream closed")) from None
            raise
        if kind == "popup" and isinstance(raw_payload, tuple):
            raw_payload, report = raw_payload
            if not report:
                if target._context is not None:
                    try:
                        target._context._adopt_popup(raw_payload, opener=target, report=False)
                    except _PopupClosedDuringSetup:
                        pass
                continue
        payload = descriptor.decode_payload(raw_payload)
        if descriptor.payload_filter is not None and not descriptor.payload_filter(target, payload):
            continue
        try:
            value = descriptor.payload_to_value(target, payload)
        except TimeoutError as exc:
            if kind not in {"popup", "backgroundpage", "serviceworker"}:
                raise
            raise Error(f"{kind} setup exceeded its time limit") from exc
        except _PopupClosedDuringSetup:
            if owner is not None:
                _raise_if_owner_unavailable(owner, use_close_reason=True)
            continue
        if matches(value):
            if descriptor.on_match is not None:
                descriptor.on_match(target, value)
            return value
        # Python callables intentionally keep the Python predicate path. The
        # same waiter is reused, so a rejected event only costs one next wait.
        if descriptor.recreate_waiter_on_rejection:
            waiter = _create_descriptor_waiter(target, descriptor, deadline, timeout_display)


class _NativeEventContextManager:
    def __init__(self, target: Any, kind: str, matcher: Any, timeout: Optional[float]):
        self._target = target
        self._kind = kind
        self._matcher = matcher
        self._timeout = timeout
        self._waiter: Any = None
        self._competing_waiter: Any = None
        self._defer_to_local_context = False
        self._value: Any = None
        self._complete = False
        self._deadline: Optional[float] = None
        self._release_dialog_interest: Optional[Callable[[], None]] = None
        self._timeout_display = ""
        self._release_worker_interest: Optional[Callable[[], None]] = None

    def _release_worker_interest_lease(self) -> None:
        release = self._release_worker_interest
        self._release_worker_interest = None
        if release is not None:
            release()

    def _release_dialog_interest_lease(self) -> None:
        release = self._release_dialog_interest
        self._release_dialog_interest = None
        if release is not None:
            release()

    def __enter__(self) -> "_NativeEventContextManager":
        _check_event_owner(self._target, self._timeout)
        descriptor = _event_waiter_descriptor(self._kind)
        _validate_event_matcher(self._kind, self._matcher, method=descriptor.timeout_method)
        self._deadline, self._timeout_display = _event_deadline_for_target(
            self._target,
            self._timeout,
            method=descriptor.timeout_method,
        )
        if descriptor.local_context_if_owner_closed and _owner_is_closed(self._target):
            self._defer_to_local_context = True
            return self
        if descriptor.on_context_enter is not None:
            descriptor.on_context_enter(self._target)
        if self._kind == "dialog" and self._target.__class__.__name__ == "Page":
            self._release_dialog_interest = self._target._acquire_dialog_waiter()
        if (
            self._target.__class__.__name__ == "Page"
            and descriptor.event in {"console", "worker"}
        ):
            acquire = getattr(self._target, "_acquire_worker_waiter_interest", None)
            if callable(acquire):
                self._release_worker_interest = acquire()
        try:
            self._waiter = _create_descriptor_waiter(
                self._target,
                descriptor,
                self._deadline,
                self._timeout_display,
            )
            if descriptor.competing_waiter_factory is not None:
                self._competing_waiter = descriptor.competing_waiter_factory(self._target)
        except BaseException:
            self._release_worker_interest_lease()
            self._release_dialog_interest_lease()
            raise
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        descriptor = _event_waiter_descriptor(self._kind)
        if self._defer_to_local_context:
            try:
                if exc_type is None:
                    local_context = _LocalEventContextManager(
                        self._target,
                        descriptor.event,
                        self._matcher,
                        self._timeout,
                    )
                    local_context.__enter__()
                    local_context.__exit__(exc_type, exc, tb)
                    self._value = local_context.value
                    self._complete = True
            finally:
                self._defer_to_local_context = False
                self._release_worker_interest_lease()
                self._release_dialog_interest_lease()
            return
        try:
            if descriptor.on_context_exit is not None:
                descriptor.on_context_exit(self._target)
            if exc_type is None:
                self._value = _wait_for_descriptor_event(
                    self._target,
                    self._kind,
                    self._matcher,
                    timeout=self._timeout,
                    waiter=self._waiter,
                    competing_waiter=self._competing_waiter,
                    deadline=self._deadline,
                    timeout_display=self._timeout_display,
                )
                if self._release_dialog_interest is not None:
                    if isinstance(self._value, Dialog):
                        self._target._capture_dialog(
                            self._value,
                            self._release_dialog_interest,
                        )
                        self._release_dialog_interest = None
                    else:
                        self._release_dialog_interest_lease()
                self._complete = True
        finally:
            if self._kind in {"backgroundpage", "serviceworker"} and self._waiter is not None:
                self._waiter.close()
            self._waiter = None
            self._competing_waiter = None
            self._release_worker_interest_lease()
            self._release_dialog_interest_lease()

    @property
    def value(self) -> Any:
        if not self._complete:
            if _event_waiter_descriptor(self._kind).value_unavailable_returns_none:
                return None
            raise Error("event value is not available until the context manager exits")
        return self._value


# Preserve the existing private return-annotation names while all of these
# structurally identical context managers share one implementation.
_EventContextManager = _NativeEventContextManager
_PageCdpEventContextManager = _NativeEventContextManager
_FrameLifecycleEventContextManager = _NativeEventContextManager
_DownloadEventContextManager = _NativeEventContextManager
_FileChooserEventContextManager = _NativeEventContextManager
_PageErrorEventContextManager = _NativeEventContextManager
_WebSocketEventContextManager = _NativeEventContextManager
_WorkerEventContextManager = _NativeEventContextManager
_ServiceWorkerEventContextManager = _NativeEventContextManager
_BackgroundPageEventContextManager = _NativeEventContextManager
_WebSocketObjectEventContextManager = _NativeEventContextManager
_WorkerObjectEventContextManager = _NativeEventContextManager


class _DocumentWait:
    def __init__(self, owner, mode, state, timeout, url=None):
        self.page = owner if isinstance(owner, Page) else owner._page
        self.mode = mode
        if mode == "event":
            duration, self.display = _event_timeout_for_target(owner, timeout, method="Page.wait_for_event")
            self.deadline = time.monotonic() + duration / 1000 if duration else None
            self.watch = _call(owner._core.navigation_waiter, None, duration or 0, True)
            self.state, self.expected = "commit", url
            return
        name = {"url": "wait_for_url", "state": "wait_for_load_state", "navigation": "expect_navigation"}[mode]
        method = ("Page." if owner is self.page else "Frame.") + name
        if mode == "url":
            _validate_wait_for_url_matcher(url, allow_none=owner is not self.page)
        self.state = _normalize_lifecycle_state(state, label="state", empty_means_load=True)
        timeout = self.page._navigation_timeout(timeout)
        if mode == "url":
            _validate_url_glob(self.page._base_url, url)
        self.expected = url
        try:
            frame_id = None if owner is self.page else owner._navigation_frame_id()
            self.watch = _call(
                self.page._core.navigation_waiter, frame_id, timeout, False, method, self.state,
                url if isinstance(url, str) else None,
            )
        except Error as exc:
            self.raise_error(exc)

    def raise_error(self, exc):
        if self.page._disconnecting_over_cdp and (isinstance(exc, TargetClosedError) or exc.kind == "disconnected"):
            if self.page._closed_reason:
                raise Error(self.page._closed_reason) from None
            if not isinstance(exc, TargetClosedError):
                raise TargetClosedError(_TARGET_CLOSED_MESSAGE) from None
        if self.mode == "event" and isinstance(exc, TimeoutError):
            raise TimeoutError(_event_timeout_message("framenavigated", self.display)) from None
        raise exc

    def steps(self):
        try:
            if self.mode == "event":
                while True:
                    frame = self.page._frame_from_watched_navigation(json.loads((yield "event")))
                    match = self.expected is None or self.expected(frame)
                    if inspect.isawaitable(match):
                        match = yield match
                    if match:
                        return frame
            if self.mode == "navigation":
                current = yield "next"
            elif self.mode == "url":
                current = self.watch.url or (yield "current")
            else:
                current = None
            if self.mode != "state":
                while not _url_matches(self.page._base_url, self.expected, current):
                    current = yield "next"
            if self.mode == "navigation":
                payload = _network_payload((yield "response"))
                return None if payload is None else _response_from_payload(self.page, payload)
            yield "state"
        finally:
            self.watch.close()

    def run(self):
        steps = self.steps()
        try:
            op = next(steps)
            while True:
                op = steps.send(_call(self.watch.step, op, self.state, **_action_cancel_kwargs()))
        except StopIteration as end:
            return end.value
        except Error as exc:
            self.raise_error(exc)
        finally:
            steps.close()


class _NavigationContextManager:
    def __init__(self, frame, url, wait_until, timeout):
        self._args = frame, "navigation", wait_until, timeout, url
        self._value = _UNSET

    def __enter__(self):
        self._wait = _DocumentWait(*self._args)
        return self

    def __exit__(self, exc_type, exc, tb):
        if exc_type is None:
            self._value = self._wait.run()
        else:
            self._wait.watch.close()

    @property
    def value(self) -> Any:
        if self._value is _UNSET:
            raise Error("event value is not available until the context manager exits")
        return self._value


def _remaining_navigation_ms(deadline, timeout_ms, method):
    remaining = (deadline - time.monotonic()) * 1000
    if remaining <= 0:
        raise _method_timeout_error(method, timeout_ms)
    return remaining


class _FrameNavigationEvent(_NavigationContextManager):
    def __init__(self, page, predicate, timeout):
        self._args = page, "event", None, timeout, predicate
        self._value = _UNSET


class _ListenerEventContextManager:
    def __init__(
        self,
        page: "Page",
        kind: str,
        matcher: Any,
        timeout: Optional[float],
    ):
        self._page = page
        self._kind = kind
        self._matcher = matcher
        self._timeout = timeout
        self._value: Any = None
        self._ready = threading.Event()
        self._handler: Optional[Callable[..., Any]] = None
        self._deadline: Optional[float] = None
        self._timeout_display = ""
        self._dialog_owner_release: Optional[Callable[[], None]] = None
        self._state_lock = threading.Lock()
        self._error: Optional[BaseException] = None
        self._deadline_expired = False

    def __enter__(self) -> "_ListenerEventContextManager":
        _check_event_owner(self._page, self._timeout)
        descriptor = _event_waiter_descriptor(self._kind)
        _validate_event_matcher(self._kind, self._matcher, method=descriptor.timeout_method)
        self._deadline, self._timeout_display = _event_deadline_for_target(
            self._page,
            self._timeout,
            method=descriptor.timeout_method,
        )
        if self._kind == "dialog":
            self._dialog_owner_release = self._page._acquire_dialog_waiter()

        def handler(value: Any) -> None:
            try:
                matched = descriptor.matches(self._page, self._matcher, value)
            except BaseException as exc:
                with self._state_lock:
                    if self._error is None and self._value is None and not self._deadline_expired:
                        self._error = exc
                        self._ready.set()
                        release = self._dialog_owner_release
                        self._dialog_owner_release = None
                    else:
                        release = self._dialog_owner_release
                        self._dialog_owner_release = None
                if release is not None:
                    release()
                return
            if not matched:
                return
            with self._state_lock:
                if self._value is not None or self._error is not None or self._deadline_expired:
                    release = self._dialog_owner_release
                    self._dialog_owner_release = None
                    capture = False
                else:
                    self._value = value
                    release = self._dialog_owner_release
                    self._dialog_owner_release = None
                    capture = True
                    if self._kind == "dialog" and isinstance(value, Dialog):
                        self._page._capture_dialog(value, release)
                        release = None
                    self._ready.set()
            if not capture and release is not None:
                release()
            elif capture and release is not None:
                release()
        if self._kind == "dialog":
            setattr(handler, "_rustwright_dialog_predicate_waiter", True)
        self._handler = handler
        try:
            self._page.on(descriptor.event, handler)
        except BaseException:
            if self._dialog_owner_release is not None:
                self._dialog_owner_release()
                self._dialog_owner_release = None
            raise
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        descriptor = _event_waiter_descriptor(self._kind)
        try:
            if exc_type is None:
                timeout_ms = (
                    None
                    if self._deadline is None
                    else max((self._deadline - time.monotonic()) * 1000, 0)
                )
                try:
                    _wait_for_ready_event_or_owner_close(
                        self._ready,
                        self._page,
                        descriptor.event,
                        timeout_ms,
                        self._timeout_display,
                        deadline=self._deadline,
                    )
                except BaseException:
                    with self._state_lock:
                        won = self._value is not None or self._error is not None
                        if not won:
                            self._deadline_expired = True
                    if not won:
                        raise
                with self._state_lock:
                    error = self._error
                if error is not None:
                    raise error
        finally:
            if self._handler is not None:
                self._page.remove_listener(descriptor.event, self._handler)
            self._handler = None
            with self._state_lock:
                release = self._dialog_owner_release
                self._dialog_owner_release = None
            if release is not None:
                release()

    @property
    def value(self) -> Any:
        if self._value is None:
            raise Error("event value is not available until the context manager exits")
        return self._value


_ConsoleEventContextManager = _ListenerEventContextManager
_DialogEventContextManager = _ListenerEventContextManager


class _PopupEventContextManager:
    def __init__(self, page: "Page", matcher: Any, timeout: Optional[float]):
        self._page = page
        self._matcher = matcher
        self._timeout = timeout
        self._waiter: Any = None
        self._value: Page | None = None
        self._thread: Optional[threading.Thread] = None
        self._error: Optional[BaseException] = None

    def __enter__(self) -> "_PopupEventContextManager":
        self._page._active_page_cdp_event_contexts = getattr(self._page, "_active_page_cdp_event_contexts", 0) + 1
        self._waiter = _event_waiter_descriptor("popup").waiter_factory(self._page)
        self._thread = threading.Thread(
            target=self._wait_for_popup, args=(self._waiter,), daemon=True, name="rustwright-expect-popup",
        )
        self._thread.start()
        return self

    def _wait_for_popup(self, waiter: Any) -> None:
        try:
            self._value = self._page._wait_for_popup_event(
                self._matcher,
                timeout=self._timeout,
                waiter=waiter,
                reject_on_close=True,
            )
        except BaseException as exc:
            self._error = exc
        finally:
            waiter.close()

    def __exit__(self, exc_type, exc, tb) -> None:
        self._page._active_page_cdp_event_contexts = max(
            getattr(self._page, "_active_page_cdp_event_contexts", 1) - 1,
            0,
        )
        if exc_type is None and self._thread is not None:
            _join_thread(self._thread)
        elif self._waiter is not None:
            self._waiter.close()
        self._waiter = None
        if exc_type is None and self._error is not None:
            raise self._error

    @property
    def value(self) -> "Page":
        if self._value is None:
            raise Error("event value is not available until the context manager exits")
        return self._value


def _event_context_manager(
    target: Any,
    kind: str,
    matcher: Any,
    timeout: Optional[float],
    *,
    prefer_native: bool = True,
    method: Optional[str] = None,
) -> Any:
    if kind in _NETWORK_EVENTS:
        return _NetworkWait(target, kind, matcher, timeout, method)
    descriptor = _event_waiter_descriptor(kind)
    _validate_event_matcher(kind, matcher, method=method or descriptor.timeout_method, target=target)
    strategy = descriptor.context_manager
    if strategy == "native":
        # A page-level console waiter observes the persistent Rust stream directly.
        # Keep the listener bridge only when an existing page listener owns dispatch.
        if (
            kind == "console"
            and (
                not prefer_native
                or (
                    target.__class__.__name__ == "Page"
                    and target._event_handlers.get("console")
                )
            )
        ):
            return _ListenerEventContextManager(target, kind, matcher, timeout)
        return _NativeEventContextManager(target, kind, matcher, timeout)
    if strategy == "listener":
        return _ListenerEventContextManager(target, kind, matcher, timeout)
    if strategy == "threaded" and kind == "popup":
        return _PopupEventContextManager(target, matcher, timeout)
    raise Error(f"unsupported event context manager strategy: {strategy}")


def _context_pages(context: Any) -> list["Page"]:
    # Publication adds a page to _pages before dropping it from the private table.
    preparing = list(getattr(context, "_preparing_popups", {}).values())
    return list(dict.fromkeys([*getattr(context, "_pages", ()), *preparing]))


class _ContextConsoleEventContextManager:
    def __init__(self, context: "BrowserContext", predicate: Any, timeout: Optional[float]):
        self._context = context
        self._predicate = predicate
        self._timeout = timeout
        self._ready = threading.Event()
        self._value: Optional[ConsoleMessage] = None
        self._context_handler: Optional[Callable[..., Any]] = None
        self._page_handler: Optional[Callable[..., Any]] = None
        self._binding_name = _page_internal_global("contextConsole")
        self._install_name = _page_internal_global("contextConsoleOpen")
        self._target_marker_name = _page_internal_global("contextConsoleTarget")
        self._known_pages: set[Page] = set()
        self._installed_pages: set[Page] = set()
        self._pending_popup_messages: list[dict[str, Any]] = []
        self._lock = threading.Lock()

    def __enter__(self) -> "_ContextConsoleEventContextManager":
        _check_event_owner(self._context, self._timeout)
        self._known_pages = set(_context_pages(self._context))

        def accept_message(message: ConsoleMessage) -> None:
            if self._ready.is_set():
                return
            if self._predicate is None or self._predicate(message):
                self._value = message
                self._ready.set()

        def console_handler(message: ConsoleMessage) -> None:
            accept_message(message)

        def pending_page() -> Optional[Page]:
            for candidate in self._context.pages:
                if candidate not in self._known_pages:
                    self._known_pages.add(candidate)
                    return candidate
            return None

        def accept_popup_payload(payload: dict[str, Any], page: Optional[Page]) -> None:
            message = ConsoleMessage(page, payload)
            accept_message(message)

        def popup_console_handler(payload: Any) -> None:
            if not isinstance(payload, dict):
                return None
            with self._lock:
                page = pending_page()
                if page is None:
                    self._pending_popup_messages.append(dict(payload))
                    return None
            accept_popup_payload(dict(payload), page)
            return None

        def install_popup_forwarder(page: "Page") -> None:
            if page in self._installed_pages or page.is_closed():
                return
            try:
                page.expose_function(self._binding_name, popup_console_handler)
                page._add_init_script_source(
                    _popup_console_forward_script(
                        self._binding_name,
                        self._install_name,
                        self._target_marker_name,
                    ),
                    run_immediately=True,
                )
                self._installed_pages.add(page)
            except Error:
                return

        def page_handler(page: "Page") -> None:
            payload: Optional[dict[str, Any]] = None
            with self._lock:
                self._known_pages.add(page)
                if self._pending_popup_messages:
                    payload = self._pending_popup_messages.pop(0)
            install_popup_forwarder(page)
            if payload is not None:
                accept_popup_payload(payload, page)

        self._context_handler = console_handler
        self._page_handler = page_handler
        self._context.on("console", console_handler)
        self._context.on("page", page_handler)
        for page in self._context.pages:
            self._context._ensure_page_popup_bridge(page)
            install_popup_forwarder(page)
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        try:
            if exc_type is None:
                timeout_ms, timeout_display = _event_timeout_for_target(
                    self._context,
                    self._timeout,
                    method="BrowserContext.wait_for_event",
                )
                _wait_for_ready_event_or_owner_close(
                    self._ready,
                    self._context,
                    "console",
                    timeout_ms,
                    timeout_display,
                )
        finally:
            if self._context_handler is not None:
                self._context.remove_listener("console", self._context_handler)
                self._context_handler = None
            if self._page_handler is not None:
                self._context.remove_listener("page", self._page_handler)
                self._page_handler = None
            for page in list(self._installed_pages):
                try:
                    page._bindings.pop(self._binding_name, None)
                except Exception:
                    pass
            self._installed_pages.clear()

    @property
    def value(self) -> ConsoleMessage:
        if self._value is None:
            raise Error("event value is not available until the context manager exits")
        return self._value


class _LocalEventContextManager:
    def __init__(self, target: Any, event: str, predicate: Any, timeout: Optional[float]):
        self._target = target
        self._event = event
        self._predicate = predicate
        self._timeout = timeout
        self._ready = threading.Event()
        self._value: Any = None
        self._error: Optional[BaseException] = None
        self._handler: Optional[Callable[..., Any]] = None
        self._reject_popup_handler: Optional[Callable[..., Any]] = None
        self._reject_close_handler: Optional[Callable[..., Any]] = None
        self._reject_crash_handler: Optional[Callable[..., Any]] = None
        self._close_event = "disconnected" if isinstance(target, Browser) else "close"
        self._settle_lock = threading.Lock()

    def _predicate_accepts(self, value: Any) -> bool:
        if self._event == "dialog":
            return _dialog_event_matches(self._predicate, value)
        return self._predicate is None or bool(self._predicate(value))

    def _settle(self, value: Any = None, *, error: Optional[BaseException] = None) -> None:
        with self._settle_lock:
            if not self._ready.is_set():
                if self._event == "dialog" and isinstance(value, Dialog):
                    value._capture()
                self._value = value
                self._error = error
                self._ready.set()

    def __enter__(self) -> "_LocalEventContextManager":
        try:
            return self._register()
        except BaseException as exc:
            self.__exit__(type(exc), exc, exc.__traceback__)
            raise

    def _register(self) -> "_LocalEventContextManager":
        if not _check_event_owner(self._target, self._timeout):
            return self

        def handler(*args: Any) -> None:
            value: Any
            if len(args) == 0:
                value = None
            elif len(args) == 1:
                value = args[0]
            else:
                value = args
            if not self._ready.is_set() and self._predicate_accepts(value):
                self._settle(value)

        if self._event == "dialog":
            setattr(handler, "_rustwright_dialog_predicate_waiter", True)
        self._handler = handler
        if self._event == "page":
            def reject_popup(error: BaseException) -> None:
                self._settle(error=error)

            self._reject_popup_handler = reject_popup
            self._target.on("_popup_error", reject_popup)
        self._target.on(self._event, handler)
        if self._event != self._close_event and hasattr(self._target, "on"):
            def reject_on_close(*_: Any) -> None:
                self._settle(error=_event_close_error(self._target))

            self._reject_close_handler = reject_on_close
            self._target.on(self._close_event, reject_on_close)
        if isinstance(self._target, Page) and self._event != "crash":
            def reject_on_crash(*_: Any) -> None:
                self._settle(error=Error("Page crashed"))

            self._reject_crash_handler = reject_on_crash
            self._target.on("crash", reject_on_crash)
            if self._target._crashed:
                reject_on_crash()
        if not self._ready.is_set():
            try:
                available = _check_event_owner(self._target, self._timeout)
            except TargetClosedError:
                available = False
            if not available and self._reject_close_handler is not None:
                self._reject_close_handler()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        try:
            if exc_type is None:
                deadline, timeout_display = _event_deadline_for_target(
                    self._target, self._timeout, method=f"{self._target.__class__.__name__}.wait_for_event",
                )
                if not self._ready.is_set():
                    hand_over()
                    self._ready.wait(None if deadline is None else max(0, deadline - time.monotonic()))
                if not self._ready.is_set():
                    self._settle(error=TimeoutError(_event_timeout_message(self._event, timeout_display)))
                if self._error is not None:
                    raise self._error
        finally:
            if self._reject_popup_handler is not None:
                self._target.remove_listener("_popup_error", self._reject_popup_handler)
                self._reject_popup_handler = None
            if self._handler is not None:
                self._target.remove_listener(self._event, self._handler)
                self._handler = None
            if self._reject_close_handler is not None:
                self._target.remove_listener(self._close_event, self._reject_close_handler)
                self._reject_close_handler = None
            if self._reject_crash_handler is not None:
                self._target.remove_listener("crash", self._reject_crash_handler)
                self._reject_crash_handler = None

    @property
    def value(self) -> Any:
        if not self._ready.is_set():
            raise Error("event value is not available until the context manager exits")
        return self._value


def _http_status_phrase(status: int) -> str:
    try:
        return HTTPStatus(status).phrase
    except ValueError:
        return "Unknown"


class Route(_EventEmitter):
    def __repr__(self) -> str:
        return f"<Route request={self._request}>"

    def __init__(
        self,
        page: "Page",
        route_request_id: str,
        request: Request,
        *,
        original_headers: Optional[dict[str, str]] = None,
        redirected_request_id: Optional[str] = None,
    ):
        self._page = page
        self._route_request_id = route_request_id
        self._request = request
        # Fallback can change the request that later handlers see.
        self._original_url = request.url
        self._original_headers = original_headers if original_headers is not None else {}
        self._redirected_request_id = redirected_request_id
        self._redirect_headers_json: Optional[str] = None
        self._internal = False
        self._handled = False
        self._handler_action_taken = False
        self._fallback_requested = False
        self._fallback_options: dict[str, Any] = {}

    @property
    def request(self) -> Request:
        return self._request

    def _raise_if_handled(self) -> None:
        if self._handled or self._handler_action_taken:
            raise Error("Route is already handled!")

    def _send_continue(
        self,
        *,
        url: Optional[str] = None,
        method: Optional[str] = None,
        headers: Optional[dict[str, str]] = None,
        post_data: Optional[bytes] = None,
    ) -> None:
        if self._redirected_request_id is not None:
            url = method = post_data = None
        headers_json = self._redirect_headers_json
        if headers is not None:
            headers_json = json_module_dumps([
                {"name": key, "value": value}
                for key, value in headers.items()
            ])
        encoded_post_data = None if post_data is None else base64.b64encode(post_data).decode("ascii")
        # The next hop can pause before Chrome replies to continueRequest.
        if headers_json is not None:
            self._page._remember_redirect_headers(self._route_request_id, headers_json)
        try:
            _call(
                self._page._core.fetch_continue,
                self._route_request_id,
                url,
                method,
                headers_json,
                encoded_post_data,
                self._page._default_timeout,
                None if headers_json is None else list(self._original_headers.items()),
            )
        except BaseException:
            if headers_json is not None:
                with self._page._active_route_condition:
                    if self._page._redirect_headers.get(self._route_request_id) is headers_json:
                        self._page._redirect_headers.pop(self._route_request_id, None)
            raise
        self._handled = True
        self._handler_action_taken = True

    def continue_(
        self,
        *,
        url: Optional[str] = None,
        method: Optional[str] = None,
        headers: Optional[dict[str, str]] = None,
        post_data: Any = None,
    ) -> None:
        self._raise_if_handled()
        if url is None:
            url = self._fallback_options.get("url")
        if method is None:
            method = self._fallback_options.get("method")
        if headers is None:
            headers = self._fallback_options.get("headers")
        post_data = _encode_route_override_post_data(post_data)
        if post_data is None:
            post_data = self._fallback_options.get("post_data")
        if url is not None:
            url = _normalize_string_option(url, method="Route.continue_", name="url")
            original_scheme = url_parse.urlsplit(self._request.url).scheme
            override_parts = url_parse.urlsplit(url)
            override_scheme = override_parts.scheme
            if not override_scheme or not override_parts.netloc:
                self._handled = True
                self._handler_action_taken = True
                raise Error("Route.continue_: Invalid URL")
            if original_scheme and override_scheme and original_scheme != override_scheme:
                self._handled = True
                self._handler_action_taken = True
                raise Error("Route.continue_: New URL must have same protocol as overridden URL")
        if method is not None:
            method = _normalize_string_option(method, method="Route.continue_", name="method")
        if headers is not None:
            headers = _normalize_set_extra_http_headers(headers, method="Route.continue_")
        self._send_continue(url=url, method=method, headers=headers, post_data=post_data)

    def fallback(
        self,
        *,
        url: Optional[str] = None,
        method: Optional[str] = None,
        headers: Optional[dict[str, str]] = None,
        post_data: Any = None,
    ) -> None:
        self._raise_if_handled()
        normalized: dict[str, Any] = {}
        if url is not None:
            normalized["url"] = str(url)
            self._request.url = str(url)
        if method is not None:
            normalized["method"] = method
            self._request.method = method
        if headers is not None:
            normalized["headers"] = headers
            self._request._set_fallback_headers(headers)
        encoded_post_data = _encode_route_override_post_data(post_data)
        if encoded_post_data is not None:
            normalized["post_data"] = encoded_post_data
            self._request._post_data_buffer_cache = encoded_post_data
            self._request._route_overrides = True
        self._fallback_options.update(normalized)
        self._fallback_requested = True
        self._handler_action_taken = True

    def _prepare_for_handler(self, *, internal: bool) -> None:
        self._internal = internal
        self._fallback_requested = False
        self._handler_action_taken = False

    @_internal_calls
    def _continue_after_fallback(self) -> None:
        self._handler_action_taken = False
        url = self._fallback_options.get("url")
        method = self._fallback_options.get("method")
        headers = self._fallback_options.get("headers")
        post_data = self._fallback_options.get("post_data")
        if url is not None:
            url = _normalize_string_option(url, method="Route.continue_", name="url")
        if method is not None:
            method = _normalize_string_option(method, method="Route.continue_", name="method")
        if headers is not None:
            headers = _normalize_set_extra_http_headers(headers, method="Route.continue_")
        self._send_continue(
            url=url,
            method=method,
            headers=headers,
            post_data=post_data,
        )

    def fetch(
        self,
        *,
        url: Optional[str] = None,
        method: Optional[str] = None,
        headers: Optional[dict[str, str]] = None,
        post_data: Any = None,
        max_redirects: Optional[int] = None,
        max_retries: Optional[int] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> APIResponse:
        self._raise_if_handled()
        if url is not None:
            target_url = _normalize_string_option(url, method="Route.fetch", name="url")
        else:
            target_url = self._request.url
        context = self._page.context.request if self._page.context is not None else APIRequestContext()
        if method is not None:
            method = _normalize_string_option(method, method="Route.fetch", name="method")
        if headers is None:
            headers = {
                name: value for name, value in (self._request.headers or {}).items()
                if name.lower() not in {"host", "content-length"}
            }
        return context._request(
            method or self._request.method or "GET", target_url, api_name="Route.fetch", headers=headers,
            data=self._request.post_data_buffer if post_data is None else post_data,
            timeout=self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
            max_retries=max_retries, max_redirects=max_redirects, fail_on_status_code=False,
        )

    def abort(self, error_code: Optional[str] = "failed") -> None:
        self._raise_if_handled()
        if error_code is None:
            error_code = "failed"
        error_code = _normalize_string_option(error_code, method="Route.abort", name="error_code")
        reasons = {
            "aborted": "Aborted",
            "accessdenied": "AccessDenied",
            "addressunreachable": "AddressUnreachable",
            "blockedbyclient": "BlockedByClient",
            "blockedbyresponse": "BlockedByResponse",
            "connectionaborted": "ConnectionAborted",
            "connectionclosed": "ConnectionClosed",
            "connectionfailed": "ConnectionFailed",
            "connectionrefused": "ConnectionRefused",
            "connectionreset": "ConnectionReset",
            "failed": "Failed",
            "internetdisconnected": "InternetDisconnected",
            "namenotresolved": "NameNotResolved",
            "timedout": "TimedOut",
        }
        reason = reasons.get(error_code)
        if reason is None:
            raise Error(f"Route.abort: Unknown error code: {error_code}")
        _call(self._page._core.fetch_fail, self._route_request_id, reason, self._page._default_timeout)
        self._handled = True
        self._handler_action_taken = True

    def fulfill(
        self,
        *,
        status: Optional[int] = None,
        headers: Optional[dict[str, str]] = None,
        body: Any = None,
        json: Any = None,
        content_type: Optional[str] = None,
        path: Optional[str] = None,
        response: Optional[APIResponse] = None,
    ) -> None:
        self._raise_if_handled()
        if json is not None:
            if body is not None:
                raise Error("Can specify either body or json parameters")
            body = _request_json(json)
        if isinstance(response, APIResponse):
            if status is None:
                status = response.status
            if body is None and path is None:
                body = response.body()
        if path:
            payload = Path(path).read_bytes()
        elif isinstance(body, str):
            payload = body.encode("utf-8")
        elif body is None or isinstance(body, bytes):
            payload = body or b""
        else:
            raise Error(f"Route.fulfill: body: expected string, got {_playwright_type_name(body)}")

        if headers is None and isinstance(response, APIResponse):
            # Chromium needs a separate entry for each Set-Cookie field.
            response_headers = response.headers_array
        else:
            response_headers = _headers_array({
                key.lower(): _request_value(value) for key, value in (headers or {}).items()
            })
        if content_type:
            _set_header_entries(response_headers, "content-type", _request_value(content_type))
        elif json is not None:
            if not _has_header_entry(response_headers, "content-type"):
                _set_header_entries(response_headers, "content-type", "application/json")
        elif path:
            mime = _api.mimetypes.guess_type(str(path))[0] or "application/octet-stream"
            _set_header_entries(response_headers, "content-type", mime)
        if payload and not _has_header_entry(response_headers, "content-length"):
            _set_header_entries(response_headers, "content-length", str(len(payload)))
        response_status = _normalize_integer_option(status or 200, method="Route.fulfill", name="status")
        response_phrase = _http_status_phrase(response_status)
        request_id = self._request._pause_id or str(self._request._request_id or "")
        if request_id:
            self._page._remember_fulfilled_route_body(request_id, payload)
        try:
            # Internal handlers relay a server response and must preserve its CORS policy.
            _call(
                self._page._core.fetch_fulfill,
                self._route_request_id,
                response_status,
                json_module_dumps(response_headers),
                base64.b64encode(payload).decode("ascii"),
                response_phrase,
                self._page._default_timeout,
                None if self._internal else self._original_url,
                None if self._internal else _request_header_value(self._original_headers, "origin"),
            )
        except BaseException:
            if request_id:
                with self._page._network_history_lock_for():
                    if self._page._fulfilled_route_bodies.get(request_id) is payload:
                        del self._page._fulfilled_route_bodies[request_id]
            raise
        self._handled = True
        self._handler_action_taken = True


@dataclass
class _RouteRegistration:
    matcher: Any
    handler: Callable[..., Any]
    times: Optional[int] = None
    base_url: Optional[str] = None
    scope: str = "page"
    internal: bool = False
    sees_redirect_hops: bool = False
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)
    _handler_errors: list[BaseException] = field(default_factory=list, repr=False)

    def matches(self, request: Request) -> bool:
        if not _url_matches(self.base_url, self.matcher, request.url):
            return False
        with self._lock:
            return self.times is None or self.times > 0

    def consume(self) -> bool:
        with self._lock:
            if self.times is None:
                return True
            if self.times <= 0:
                return False
            self.times -= 1
            return True

    @property
    def active(self) -> bool:
        with self._lock:
            return self.times is None or self.times > 0

    def record_handler_error(self, exc: BaseException) -> None:
        with self._lock:
            self._handler_errors.append(exc)

    def pop_handler_error(self) -> Optional[BaseException]:
        with self._lock:
            if not self._handler_errors:
                return None
            return self._handler_errors.pop(0)


class Dialog(_EventEmitter):
    def __repr__(self) -> str:
        return f"<Dialog type={self.type} message={self.message} default_value={self.default_value}>"

    def __init__(self, page: "Page", payload: dict[str, Any]):
        self._page = page
        self._before_commit = bool(payload.get("before_commit"))
        self.type = str(payload.get("type") or "")
        self.message = str(payload.get("message") or "")
        default_value = payload.get("default_value")
        self.default_value = "" if default_value is None else str(default_value)
        self._handled = False
        self._fallback_lock = threading.Lock()
        self._handling = False
        self._fallback_attempted = False
        self._captured = False
        self._dispatch: Optional[_DialogDispatch] = None
        self._owner_releases: list[Callable[[], None]] = []

    @property
    def page(self) -> Optional["Page"]:
        return None if self._before_commit else self._page

    def _attach_dispatch(self, dispatch: _DialogDispatch) -> None:
        self._dispatch = dispatch
        if self._captured:
            dispatch.capture()

    def _capture(self, owner_release: Optional[Callable[[], None]] = None) -> None:
        release_now = False
        with self._fallback_lock:
            self._captured = True
            if owner_release is not None:
                if self._handled:
                    release_now = True
                else:
                    self._owner_releases.append(owner_release)
        dispatch = self._dispatch
        if dispatch is not None:
            dispatch.capture()
        if release_now:
            owner_release()
    def _claim_handler(self) -> Optional[int]:
        dispatch = self._dispatch
        return dispatch.claim_handler() if dispatch is not None else None

    def _release_handler_claim(self, claim: Optional[int]) -> None:
        dispatch = self._dispatch
        if dispatch is not None:
            dispatch.release_handler_claim(claim)

    def _release_capture(self) -> None:
        with self._fallback_lock:
            self._captured = False
        dispatch = self._dispatch
        if dispatch is not None:
            dispatch.release_capture()

    def _release_capture_if_unowned(self) -> None:
        with self._fallback_lock:
            if self._handled or self._owner_releases or not self._captured:
                return
            self._captured = False
        dispatch = self._dispatch
        if dispatch is not None:
            dispatch.release_capture()

    def _mark_handled(self) -> None:
        with self._fallback_lock:
            if self._handled:
                return
            self._handled = True
            releases = self._owner_releases
            self._owner_releases = []
        dispatch = self._dispatch
        if dispatch is not None:
            dispatch.mark_handled()
        self._page._dialog_was_handled(self)
        for release in releases:
            release()

    def _handle(self, action: str, prompt_text: Optional[str]) -> None:
        with self._fallback_lock:
            if self._handled or self._handling:
                raise Error(f"Dialog.{action}: Cannot {action} dialog which is already handled!")
            self._handling = True
        try:
            if prompt_text is not None and not isinstance(prompt_text, str):
                raise Error(f"Dialog.accept: prompt_text: expected string, got {_playwright_type_name(prompt_text)}")
            closing = (
                getattr(self._page, "_rustwright_sync_close_state", None) == _SYNC_CLOSE_CLOSING
                or getattr(self._page, "_rustwright_async_close_state", None) == "closing"
            )
            timeout = _CLOSE_WAIT_FALLBACK_MS if closing else self._page._default_timeout
            _call(self._page._core.handle_dialog, action == "accept", prompt_text, timeout)
            self._mark_handled()
        finally:
            with self._fallback_lock:
                self._handling = False

    def accept(self, prompt_text: Optional[str] = None) -> None:
        self._handle("accept", self.default_value if prompt_text is None and self.type == "prompt" else prompt_text)

    def dismiss(self) -> None:
        try:
            self._handle("dismiss", None)
        except TargetClosedError:
            self._mark_handled()


def _console_arg_handle_payload(value: Any) -> dict[str, Any]:
    if isinstance(value, dict) and isinstance(value.get("__rustwright_cdp_remote_object__"), dict):
        return value["__rustwright_cdp_remote_object__"]
    if isinstance(value, bool):
        return {"type": "boolean", "value": value}
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if isinstance(value, float) and (math.isnan(value) or math.isinf(value)):
            marker = "NaN" if math.isnan(value) else ("Infinity" if value > 0 else "-Infinity")
            return {"type": "number", "unserializableValue": marker}
        return {"type": "number", "value": value}
    if isinstance(value, str):
        return {"type": "string", "value": value}
    if value is None:
        return {"type": "object", "subtype": "null", "value": None}
    return {"type": "object", "value": value}


class ConsoleMessage(_EventEmitter):
    def __repr__(self) -> str:
        return f"<ConsoleMessage type={self.type} text={self.text}>"

    def __str__(self) -> str:
        return self.text

    def __init__(self, page: Optional["Page"], payload: dict[str, Any], *, worker: Optional["Worker"] = None):
        self.page = page
        self._worker = worker
        event_sequence = payload.get("__rustwright_cdp_event_seq")
        self._event_sequence = (
            event_sequence
            if isinstance(event_sequence, int) and not isinstance(event_sequence, bool)
            else None
        )
        self.type = str(payload.get("type") or "log")
        self.text = str(payload.get("text") or "")
        self.timestamp = float(payload.get("timestamp") or time.time() * 1000)
        self.args = [
            JSHandle(worker or page, _console_arg_handle_payload(arg))
            for arg in payload.get("args") or []
        ]
        if "__rustwright_history_document" in payload:
            for arg in self.args:
                arg._payload["__rustwright_history_document"] = payload["__rustwright_history_document"]
        location = payload.get("location")
        self.location = dict(location) if isinstance(location, dict) else {
            "url": "",
            "lineNumber": 0,
            "columnNumber": 0,
        }
        for key in ("line", "column"):
            self.location[key] = self.location.setdefault(key + "Number", self.location.get(key, 0))

    @property
    def worker(self) -> Optional["Worker"]:
        return self._worker


class Download(_EventEmitter):
    def __repr__(self) -> str:
        return f"<Download url={self.url!r} suggested_filename={self.suggested_filename!r}>"

    def __init__(self, page: "Page", payload: dict[str, Any], *, accepted: bool = True):
        self._page = page
        self.url = str(payload.get("url") or "")
        self.suggested_filename = str(payload.get("suggested_filename") or "")
        self._path = str(payload.get("path") or "")
        self._failure = payload.get("failure")
        self._accepted = accepted
        self._deleted = False

    def _raise_if_deleted(self, method: str) -> None:
        if self._deleted:
            raise TargetClosedError(f"{method}: {_TARGET_CLOSED_MESSAGE}")

    def path(self) -> Path:
        self._raise_if_deleted("Download.path")
        if not self._accepted:
            raise Error(f"Download.path: {_DOWNLOADS_NOT_ACCEPTED}")
        if self._failure:
            raise Error(f"download failed: {self._failure}")
        return Path(self._path)

    @property
    def page(self) -> "Page":
        return self._page

    def save_as(self, path: str) -> None:
        self._raise_if_deleted("Download.save_as")
        destination = os.fspath(path)
        if not self._accepted:
            raise Error(f"Download.save_as: {_DOWNLOADS_NOT_ACCEPTED}")
        source = self.path()
        _ensure_parent_directory(destination)
        try:
            shutil.copyfile(source, destination)
            return
        except FileNotFoundError:
            parsed_url = url_parse.urlparse(self.url)
            if parsed_url.scheme not in {"http", "https"}:
                raise
        response = self._page.context.request.get(self.url)
        try:
            if not response.ok:
                raise Error(
                    f"Download.save_as: failed to fetch download URL: {response.status} {response.status_text}".rstrip()
                )
            with open(destination, "wb") as handle:
                handle.write(response.body())
        finally:
            response.dispose()

    def failure(self) -> Optional[str]:
        self._raise_if_deleted("Download.failure")
        if not self._accepted:
            return _DOWNLOADS_NOT_ACCEPTED
        return None if self._failure is None else str(self._failure)

    def delete(self) -> None:
        self._raise_if_deleted("Download.delete")
        try:
            Path(self._path).unlink()
        except FileNotFoundError:
            pass
        self._deleted = True

    def cancel(self) -> None:
        self._raise_if_deleted("Download.cancel")
        if self._failure is not None:
            return
        if self._path and Path(self._path).exists():
            return
        self._failure = "canceled"


class FileChooser(_EventEmitter):
    def __repr__(self) -> str:
        return f"<FileChooser page={self._page} element={JSHandle._NODE_PREVIEW}>"

    def __init__(self, page: "Page", payload: dict[str, Any]):
        self._page = page
        self._frame_id = str(payload.get("frame_id") or "")
        self._backend_node_id = int(payload.get("backend_node_id") or 0)
        self._mode = str(payload.get("mode") or "")
        self._session_id = str(payload.get("session_id") or "")
        self._temporary_upload_dirs: list[tempfile.TemporaryDirectory[str]] = []

    def is_multiple(self) -> bool:
        return self._mode == "selectMultiple"

    @property
    def page(self) -> "Page":
        return self._page

    def _resolve_backend_node_element(
        self,
        *,
        method: str,
        command_timeout_ms: float,
        mutation: bool,
    ) -> "ElementHandle":
        core_session = (
            _call_with_method_prefix(
                method,
                self._page._core.cdp_session_for_id,
                self._session_id,
            )
            if self._session_id
            else _call_with_method_prefix(method, self._page._core.cdp_session)
        )
        payload = json.loads(
            _call_with_method_prefix(
                method,
                core_session.send,
                "DOM.resolveNode",
                json.dumps({"backendNodeId": self._backend_node_id}),
                command_timeout_ms,
            )
        )
        remote = payload.get("object")
        if not isinstance(remote, dict) or not remote.get("objectId"):
            raise Error(f"{method}: Element is not attached to the DOM")
        class_name = remote.get("className")
        if remote.get("subtype") != "node" and not (
            isinstance(class_name, str) and class_name.endswith("Element")
        ):
            raise Error(f"{method}: JSHandle is not an Element")
        if self._session_id:
            remote["__rustwright_session_id"] = self._session_id
        owner_frame = (
            self._page.main_frame
            if mutation or not self._frame_id
            else self._page._frame_for_id(self._frame_id)
        )
        handle = JSHandle(self._page, remote, owner_frame=owner_frame)
        return ElementHandle(owner_frame.locator("*").nth(0), handle=handle)

    def _mutation_element(self, *, deadline: float, timeout_ms: float) -> "ElementHandle":
        command_timeout_ms = _file_chooser_remaining_ms(deadline, timeout_ms)
        try:
            if self._backend_node_id:
                return self._resolve_backend_node_element(
                    method="FileChooser.set_files",
                    command_timeout_ms=command_timeout_ms,
                    mutation=True,
                )
            locator = self._page.locator("input[type=file]").first
            handle = locator._evaluate_handle_with_method(
                "(element) => element",
                timeout=command_timeout_ms,
                method="FileChooser.set_files",
            )
            return ElementHandle(locator, handle=handle)
        except TimeoutError:
            raise _method_timeout_error("FileChooser.set_files", timeout_ms) from None

    def _dispose_mutation_element(self, element: "ElementHandle", *, deadline: float) -> None:
        cleanup_timeout_ms = _file_chooser_cleanup_timeout_ms(deadline)
        if cleanup_timeout_ms is None:
            return
        try:
            element._dispose_with_timeout(cleanup_timeout_ms)
        except Exception:
            # This release is best-effort and must not replace the set_files result.
            pass

    @property
    def element(self) -> "ElementHandle":
        if self._backend_node_id:
            try:
                return self._resolve_backend_node_element(
                    method="FileChooser.element",
                    command_timeout_ms=30_000.0,
                    mutation=False,
                )
            except Exception:
                pass
        return _element_handle_from_locator(self._page.locator("input[type=file]").first)

    def set_files(self, files: Any, *, timeout: Optional[_Milliseconds] = None, no_wait_after: Optional[bool] = None) -> None:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="FileChooser.set_files")
        deadline = _file_chooser_deadline(timeout_ms)
        upload_files = files
        if files is not None and not isinstance(files, (str, Path, bytes, bytearray, dict)):
            try:
                upload_files = list(files)
            except TypeError:
                upload_files = files
        _file_chooser_remaining_ms(deadline, timeout_ms)
        if _contains_file_payload(upload_files):
            payloads = _file_payloads(upload_files)
            _file_chooser_remaining_ms(deadline, timeout_ms)
            if len(payloads) > 1 and not self.is_multiple():
                raise Error("FileChooser.set_files: Error: Non-multiple file input can only accept single file")
            element = self._mutation_element(deadline=deadline, timeout_ms=timeout_ms)
            try:
                try:
                    element._evaluate_with_timeout(
                        """(input, payloads) => {
                        if (!(input instanceof HTMLInputElement) || input.type !== 'file')
                            throw new Error('Element is not a file input');
                        const transfer = new DataTransfer();
                        for (const payload of payloads) {
                          const binary = atob(payload.buffer || '');
                          const bytes = new Uint8Array(binary.length);
                          for (let index = 0; index < binary.length; index++)
                            bytes[index] = binary.charCodeAt(index);
                          transfer.items.add(new File(
                            [bytes],
                            payload.name || 'file',
                            { type: payload.mime_type || '' },
                          ));
                        }
                        input.files = transfer.files;
                        input.dispatchEvent(new Event('input', { bubbles: true }));
                        input.dispatchEvent(new Event('change', { bubbles: true }));
                        }""",
                        payloads,
                        timeout_ms=_file_chooser_remaining_ms(deadline, timeout_ms),
                        method="FileChooser.set_files",
                        kind="engine_write",
                    )
                except TimeoutError:
                    raise _method_timeout_error("FileChooser.set_files", timeout_ms) from None
            finally:
                self._dispose_mutation_element(element, deadline=deadline)
            return
        paths = _file_chooser_upload_paths(upload_files, self._temporary_upload_dirs)
        _file_chooser_remaining_ms(deadline, timeout_ms)
        if len(paths) > 1 and not self.is_multiple():
            raise Error("FileChooser.set_files: Error: Non-multiple file input can only accept single file")
        if not paths:
            element = self._mutation_element(deadline=deadline, timeout_ms=timeout_ms)
            try:
                try:
                    element._evaluate_with_timeout(
                        """input => {
                        input.files = new DataTransfer().files;
                        input.dispatchEvent(new Event('input', { bubbles: true }));
                        input.dispatchEvent(new Event('change', { bubbles: true }));
                        }""",
                        timeout_ms=_file_chooser_remaining_ms(deadline, timeout_ms),
                        method="FileChooser.set_files",
                        kind="engine_write",
                    )
                except TimeoutError:
                    raise _method_timeout_error("FileChooser.set_files", timeout_ms) from None
            finally:
                self._dispose_mutation_element(element, deadline=deadline)
            return
        try:
            _call_with_method_prefix(
                "FileChooser.set_files",
                self._page._core.set_file_input_files,
                self._backend_node_id,
                json_module_dumps(paths),
                _file_chooser_remaining_ms(deadline, timeout_ms),
                self._session_id or None,
            )
        except TimeoutError:
            raise _method_timeout_error("FileChooser.set_files", timeout_ms) from None
        directories: list[Path] = []
        for path in paths:
            _file_chooser_remaining_ms(deadline, timeout_ms)
            candidate = Path(path)
            is_directory = candidate.is_dir()
            _file_chooser_remaining_ms(deadline, timeout_ms)
            if is_directory:
                directories.append(candidate)
        if directories:
            expected_files = _file_chooser_directory_inventory(
                directories,
                deadline=deadline,
                timeout_ms=timeout_ms,
            )
            ready_expression = """(input, expected) => {
            const actual = new Map();
            for (const file of input.files) {
              const path = file.webkitRelativePath;
              actual.set(path, (actual.get(path) || 0) + 1);
            }
            return input.files.length === expected.length && expected.every(value => {
              const count = actual.get(value) || 0;
              if (!count) return false;
              actual.set(value, count - 1);
              return true;
            });
            }"""
        else:
            expected_files = []
            for path in paths:
                _file_chooser_remaining_ms(deadline, timeout_ms)
                expected_files.append(Path(path).name)
            ready_expression = """(input, expected) => {
            const actual = Array.from(input.files, file => file.name);
            return actual.length === expected.length
              && actual.every((value, index) => value === expected[index]);
            }"""
        element = self._mutation_element(deadline=deadline, timeout_ms=timeout_ms)
        try:
            while True:
                try:
                    ready = element._evaluate_with_timeout(
                        ready_expression,
                        expected_files,
                        timeout_ms=_file_chooser_remaining_ms(deadline, timeout_ms),
                        method="FileChooser.set_files",
                        kind="engine_read",
                    )
                except TimeoutError:
                    raise _method_timeout_error("FileChooser.set_files", timeout_ms) from None
                if ready:
                    return
                _file_chooser_remaining_ms(deadline, timeout_ms)
                _sleep_until_next_poll(deadline)
        finally:
            self._dispose_mutation_element(element, deadline=deadline)


class JSHandle(_EventEmitter):
    _NODE_PREVIEW = "JSHandle@node"

    def __init__(self, page: Any, payload: dict[str, Any], *, owner_frame: Optional[Any] = None):
        self._page = page
        self._payload = payload
        self._object_id = payload.get("objectId")
        self._session_id = payload.get("__rustwright_session_id")
        self._frame_hint = owner_frame
        self._disposed = False

    @property
    def _owner_frame(self) -> Optional["Frame"]:
        frame_id = self._payload.get("__rustwright_frame_id")
        if frame_id and getattr(self._frame_hint, "_frame_id", None) != frame_id:
            self._frame_hint = self._page._known_frame_for_id(frame_id, self._frame_hint)
        return self._frame_hint

    def _session_args(self) -> tuple[str, ...]:
        return () if self._session_id is None or isinstance(self._page, Worker) else (str(self._session_id),)

    def _preview(self) -> str:
        if self._payload.get("subtype") == "node":
            return self._NODE_PREVIEW
        if self._payload.get("type") == "undefined":
            return "undefined"
        if self._payload.get("subtype") == "null":
            return "null"
        unserializable = self._payload.get("unserializableValue")
        if unserializable is not None:
            return "0" if unserializable == "-0" else str(unserializable)
        if "description" in self._payload:
            return str(self._payload["description"])
        if "value" in self._payload:
            value = self._payload["value"]
            if isinstance(value, bool):
                return "true" if value else "false"
            if value is None:
                return "null"
            return str(value)
        return str(self._payload.get("className") or self._payload.get("type") or "undefined")

    def __str__(self) -> str:
        return self._preview()

    def __repr__(self) -> str:
        return f"<JSHandle preview={self._preview()}>"

    def _ensure_not_disposed(self, method: str) -> None:
        if self._disposed:
            raise TargetClosedError(f"JSHandle.{method}: {_TARGET_CLOSED_MESSAGE}")

    def json_value(self) -> Any:
        self._ensure_not_disposed("json_value")
        if self._object_id:
            return _evaluate_value(self._page, self._frame_hint, "", None, "JSHandle.json_value", receiver=self, snapshot=True)
        if self._payload.get("type") == "undefined":
            return None
        if "value" in self._payload:
            return self._payload.get("value")
        if "unserializableValue" in self._payload:
            return _decode_json_result({"__rustwright_cdp_unserializable_value__": self._payload.get("unserializableValue")})
        return None

    def get_property(self, property_name: str) -> "JSHandle":
        self._ensure_not_disposed("get_property")
        method = "JSHandle.get_property"
        name = _normalize_string_option(property_name, method=method, name="name")
        return _evaluate_value(self._page, self._frame_hint, "", name, method, receiver=self,
                               by_value=False, property_read=True, timeout=self._page._default_timeout)

    def get_properties(self) -> dict[str, "JSHandle"]:
        self._ensure_not_disposed("get_properties")
        if self._object_id and hasattr(self._page._core, "js_handle_get_properties"):
            payload = json.loads(
                _call(
                    self._page._core.js_handle_get_properties,
                    self._object_id,
                    None,
                    *self._session_args(),
                    **_action_cancel_kwargs(),
                )
            )
            if isinstance(payload, dict):
                return {
                    str(key): JSHandle(self._page, value, owner_frame=self._owner_frame)
                    for key, value in payload.items()
                    if isinstance(value, dict)
                }
        value = self.json_value()
        if isinstance(value, dict):
            return {str(key): self.get_property(str(key)) for key in value}
        if isinstance(value, list):
            return {str(index): self.get_property(str(index)) for index in range(len(value))}
        return {}

    def as_element(self) -> Optional["ElementHandle"]:
        if not self._object_id or not hasattr(self._page, "locator"):
            return None
        if self._payload.get("subtype") != "node":
            return None
        scope = self._owner_frame if self._owner_frame is not None else self._page
        return ElementHandle(scope.locator("*").nth(0), handle=self)

    def _evaluate_with_method(
        self,
        expression: str,
        arg: Any = None,
        *,
        method: str,
        kind: str = "user",
        timeout_ms: Optional[float] = None,
    ) -> Any:
        expression = _normalize_string_option(expression, method=method, name="expression")
        return _evaluate_value(
            self._page, self._frame_hint, expression, arg, method, receiver=self, by_value=True, timeout=timeout_ms, kind=kind
        )

    def evaluate(self, expression: str, arg: Any = None) -> Any:
        self._ensure_not_disposed("evaluate")
        return self._evaluate_with_method(expression, arg, method="JSHandle.evaluate")

    def _evaluate_handle_with_method(self, expression: str, arg: Any = None, *, method: str) -> "JSHandle":
        expression = _normalize_string_option(expression, method=method, name="expression")
        return _evaluate_value(
            self._page, self._frame_hint, expression, arg, method, receiver=self, by_value=False, timeout=None
        )

    def evaluate_handle(self, expression: str, arg: Any = None) -> "JSHandle":
        self._ensure_not_disposed("evaluate_handle")
        return self._evaluate_handle_with_method(expression, arg, method="JSHandle.evaluate_handle")

    def _dispose_with_timeout(self, timeout_ms: Optional[float]) -> None:
        if self._disposed:
            return
        if self._object_id:
            _call(
                self._page._core.js_handle_dispose,
                self._object_id,
                timeout_ms,
                *self._session_args(),
            )
        self._disposed = True

    def dispose(self) -> None:
        self._dispose_with_timeout(None)


def json_module_dumps(value: Any) -> str:
    return __import__("json").dumps(value, separators=(",", ":"))


class BrowserType(_EventEmitter):
    def __repr__(self) -> str:
        return f"<BrowserType name={self.name} executable_path={self.executable_path}>"

    def __init__(self, name: str):
        self.name = name
        if name == "chromium":
            self._cdp_environment = _rustwright._CdpEnvironment()

    @property
    def executable_path(self) -> str:
        if self.name != "chromium":
            return ""
        return _rustwright.chromium_executable_path() or ""

    def _launch_impl(
        self,
        *,
        headless: Optional[bool],
        executable_path: Optional[Union[str, Path]],
        channel: Optional[str],
        args: Optional[Iterable[str]],
        timeout: Optional[float],
        env: Optional[Dict[str, Any]],
        chromium_sandbox: Optional[bool],
        proxy: Optional[dict[str, Any]],
        user_data_dir: Optional[Union[str, Path]],
        downloads_path: Optional[Union[str, Path]],
        slow_mo: Optional[float],
        ignore_default_args: Optional[Union[bool, Iterable[str]]],
        handle_sigint: Optional[bool],
        handle_sigterm: Optional[bool],
        handle_sighup: Optional[bool],
        method: str,
    ) -> "Browser":
        options, launch_options = self._normalize_launch_options(
            headless=headless,
            executable_path=executable_path,
            channel=channel,
            args=args,
            timeout=timeout,
            env=env,
            chromium_sandbox=chromium_sandbox,
            proxy=proxy,
            user_data_dir=user_data_dir,
            downloads_path=downloads_path,
            slow_mo=slow_mo,
            ignore_default_args=ignore_default_args,
            handle_sigint=handle_sigint,
            handle_sigterm=handle_sigterm,
            handle_sighup=handle_sighup,
            method=method,
        )
        return self._launch_with_normalized_options(options, launch_options)

    def _normalize_launch_options(
        self,
        *,
        headless: Optional[bool],
        executable_path: Optional[Union[str, Path]],
        channel: Optional[str],
        args: Optional[Iterable[str]],
        timeout: Optional[float],
        env: Optional[Dict[str, Any]],
        chromium_sandbox: Optional[bool],
        proxy: Optional[dict[str, Any]],
        user_data_dir: Optional[Union[str, Path]],
        downloads_path: Optional[Union[str, Path]],
        slow_mo: Optional[float],
        ignore_default_args: Optional[Union[bool, Iterable[str]]],
        handle_sigint: Optional[bool],
        handle_sigterm: Optional[bool],
        handle_sighup: Optional[bool],
        method: str,
    ) -> tuple[dict[str, Any], dict[str, Any]]:
        normalized_proxy = _normalize_proxy_option(proxy, method=method)
        if isinstance(proxy, dict) and proxy.get("server") in ("per-context", "http://per-context"):
            normalized_proxy = None
        normalized_executable_path = (
            _normalize_executable_path_option(executable_path, method=method)
            if executable_path is not None
            else None
        )
        normalized_user_data_dir = (
            _normalize_path_like_option(user_data_dir)
            if user_data_dir is not None
            else None
        )
        normalized_downloads_path = (
            _normalize_path_like_option(downloads_path)
            if downloads_path is not None
            else None
        )
        normalized_slow_mo = (
            _normalize_float_option(slow_mo, method=method, name="slow_mo")
            if slow_mo is not None
            else None
        )
        normalized_channel = (
            _normalize_chromium_channel_option(channel, method=method)
            if channel is not None
            else None
        )
        normalized_args = (
            _normalize_string_array_option(args, method=method, name="args")
            if args is not None
            else []
        )
        _validate_chromium_control_launch_args(normalized_args, method=method)
        normalized_env = _normalize_env_option(env, method=method) if env is not None else None
        ignore_all_default_args, ignored_default_args = _normalize_ignore_default_args_option(
            ignore_default_args,
            method=method,
        )
        if handle_sigint is not None:
            _normalize_boolean_option(handle_sigint, method=method, name="handle_sigint")
        if handle_sigterm is not None:
            _normalize_boolean_option(handle_sigterm, method=method, name="handle_sigterm")
        if handle_sighup is not None:
            _normalize_boolean_option(handle_sighup, method=method, name="handle_sighup")
        options = _clean_options(
            {
                "headless": (
                    _normalize_boolean_option(headless, method=method, name="headless")
                    if headless is not None
                    else None
                ),
                "executable_path": normalized_executable_path,
                "args": normalized_args,
                "ignore_all_default_args": ignore_all_default_args,
                "ignore_default_args": ignored_default_args,
                "timeout": (
                    _normalize_float_option(timeout, method=method, name="timeout")
                    if timeout is not None
                    else None
                ),
                "user_data_dir": normalized_user_data_dir,
                "env": normalized_env,
                "chromium_sandbox": (
                    _normalize_boolean_option(chromium_sandbox, method=method, name="chromium_sandbox")
                    if chromium_sandbox is not None
                    else None
                ),
                "channel": normalized_channel,
                "proxy": normalized_proxy,
            }
        )
        launch_options = {
            "proxy": normalized_proxy,
            "downloads_path": normalized_downloads_path,
            "slow_mo": normalized_slow_mo,
            "headed": options.get("headless") is False,
        }
        return options, launch_options

    def _launch_with_normalized_options(self, options: dict[str, Any], launch_options: dict[str, Any]) -> "Browser":
        return Browser(
            _call(_rustwright.launch_chromium, json.dumps(options)),
            browser_type=self,
            launch_options=launch_options,
        )

    def launch(
        self,
        *,
        executable_path: Optional[Union[str, Path]] = None,
        channel: Optional[str] = None,
        args: Optional[Iterable[str]] = None,
        ignore_default_args: Optional[Union[bool, Iterable[str]]] = None,
        handle_sigint: Optional[bool] = None,
        handle_sigterm: Optional[bool] = None,
        handle_sighup: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        env: Optional[Dict[str, Any]] = None,
        headless: Optional[bool] = None,
        proxy: Optional[dict[str, Any]] = None,
        downloads_path: Optional[Union[str, Path]] = None,
        slow_mo: Optional[_Milliseconds] = None,
        traces_dir: Optional[Union[str, Path]] = None,
        artifacts_dir: Optional[Union[str, Path]] = None,
        chromium_sandbox: Optional[bool] = None,
        firefox_user_prefs: Optional[Dict[str, Any]] = None,
    ) -> "Browser":
        if self.name != "chromium":
            raise Error(f"{self.name} is not implemented; Rustwright currently supports Chromium over CDP")
        if traces_dir is not None:
            _normalize_path_like_option(traces_dir)
        if artifacts_dir is not None:
            _normalize_path_like_option(artifacts_dir)
        return self._launch_impl(
            headless=headless,
            executable_path=executable_path,
            channel=channel,
            args=args,
            timeout=timeout,
            env=env,
            chromium_sandbox=chromium_sandbox,
            proxy=proxy,
            user_data_dir=None,
            downloads_path=downloads_path,
            slow_mo=slow_mo,
            ignore_default_args=ignore_default_args,
            handle_sigint=handle_sigint,
            handle_sigterm=handle_sigterm,
            handle_sighup=handle_sighup,
            method="BrowserType.launch",
        )

    def launch_persistent_context(
        self,
        user_data_dir: Union[str, Path],
        *,
        channel: Optional[str] = None,
        executable_path: Optional[Union[str, Path]] = None,
        args: Optional[Iterable[str]] = None,
        ignore_default_args: Optional[Union[bool, Iterable[str]]] = None,
        handle_sigint: Optional[bool] = None,
        handle_sigterm: Optional[bool] = None,
        handle_sighup: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        env: Optional[Dict[str, Any]] = None,
        headless: Optional[bool] = None,
        proxy: Optional[dict[str, Any]] = None,
        downloads_path: Optional[Union[str, Path]] = None,
        slow_mo: Optional[_Milliseconds] = None,
        viewport: Optional[dict[str, Any]] = None,
        screen: Optional[dict[str, Any]] = None,
        no_viewport: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        java_script_enabled: Optional[bool] = None,
        bypass_csp: Optional[bool] = None,
        user_agent: Optional[str] = None,
        locale: Optional[str] = None,
        timezone_id: Optional[str] = None,
        geolocation: Optional[dict[str, Any]] = None,
        permissions: Optional[Iterable[str]] = None,
        extra_http_headers: Optional[Dict[str, str]] = None,
        offline: Optional[bool] = None,
        http_credentials: Optional[dict[str, Any]] = None,
        device_scale_factor: Optional[float] = None,
        is_mobile: Optional[bool] = None,
        has_touch: Optional[bool] = None,
        color_scheme: Optional[str] = None,
        reduced_motion: Optional[str] = None,
        forced_colors: Optional[str] = None,
        contrast: Optional[str] = None,
        accept_downloads: Optional[bool] = None,
        traces_dir: Optional[Union[str, Path]] = None,
        artifacts_dir: Optional[Union[str, Path]] = None,
        chromium_sandbox: Optional[bool] = None,
        firefox_user_prefs: Optional[Dict[str, Any]] = None,
        record_har_path: Optional[Union[str, Path]] = None,
        record_har_omit_content: Optional[bool] = None,
        record_video_dir: Optional[Union[str, Path]] = None,
        record_video_size: Optional[dict[str, Any]] = None,
        record_video_fps: Optional[float] = None,
        base_url: Optional[str] = None,
        strict_selectors: Optional[bool] = None,
        service_workers: Optional[str] = None,
        record_har_url_filter: Optional[Union[str, Pattern[str]]] = None,
        record_har_mode: Optional[str] = None,
        record_har_content: Optional[str] = None,
        client_certificates: Optional[list[Any]] = None,
    ) -> "BrowserContext":
        if self.name != "chromium":
            raise Error(f"{self.name} is not implemented; Rustwright currently supports Chromium over CDP")
        normalized_user_data_dir = _normalize_path_like_option(user_data_dir) if user_data_dir else None
        if traces_dir is not None:
            _normalize_path_like_option(traces_dir)
        if artifacts_dir is not None:
            _normalize_path_like_option(artifacts_dir)
        _normalize_client_certificates_options(
            {"client_certificates": client_certificates},
            method="BrowserType.launch_persistent_context",
            allow_non_empty=True,
        )
        launch_options, browser_launch_options = self._normalize_launch_options(
            headless=headless,
            executable_path=executable_path,
            channel=channel,
            args=args,
            timeout=timeout,
            user_data_dir=normalized_user_data_dir,
            downloads_path=downloads_path,
            slow_mo=slow_mo,
            env=env,
            chromium_sandbox=chromium_sandbox,
            proxy=proxy,
            ignore_default_args=ignore_default_args,
            handle_sigint=handle_sigint,
            handle_sigterm=handle_sigterm,
            handle_sighup=handle_sighup,
            method="BrowserType.launch_persistent_context",
        )
        context_options = _clean_options(
            {
                "viewport": (
                    _normalize_size_option(
                        viewport,
                        method="BrowserType.launch_persistent_context",
                        name="viewport",
                    )
                    if viewport is not None
                    else None
                ),
                "screen": (
                    _normalize_size_option(
                        screen,
                        method="BrowserType.launch_persistent_context",
                        name="screen",
                    )
                    if screen is not None
                    else None
                ),
                "no_viewport": no_viewport,
                "ignore_https_errors": ignore_https_errors,
                "java_script_enabled": java_script_enabled,
                "bypass_csp": bypass_csp,
                "user_agent": user_agent,
                "locale": locale,
                "timezone_id": timezone_id,
                "geolocation": (
                    _normalize_geolocation_option(
                        geolocation,
                        method="BrowserType.launch_persistent_context",
                    )
                    if geolocation is not None
                    else None
                ),
                "permissions": permissions,
                "extra_http_headers": extra_http_headers,
                "offline": offline,
                "http_credentials": http_credentials,
                "device_scale_factor": (
                    _normalize_float_option(
                        device_scale_factor,
                        method="BrowserType.launch_persistent_context",
                        name="device_scale_factor",
                    )
                    if device_scale_factor is not None
                    else None
                ),
                "is_mobile": is_mobile,
                "has_touch": has_touch,
                "color_scheme": color_scheme,
                "reduced_motion": reduced_motion,
                "forced_colors": forced_colors,
                "contrast": contrast,
                "accept_downloads": accept_downloads,
                "downloads_path": _normalize_path_like_option(downloads_path) if downloads_path is not None else None,
                "record_har_path": record_har_path,
                "record_har_omit_content": record_har_omit_content,
                "record_video_dir": _normalize_path_like_option(record_video_dir) if record_video_dir is not None else None,
                "record_video_size": record_video_size,
                "record_video_fps": record_video_fps,
                "base_url": base_url,
                "strict_selectors": strict_selectors,
                "service_workers": service_workers,
                "record_har_url_filter": record_har_url_filter,
                "record_har_mode": record_har_mode,
                "record_har_content": record_har_content,
                "client_certificates": client_certificates,
            }
        )
        _normalize_context_environment_options(context_options, method="BrowserType.launch_persistent_context")
        _normalize_extra_http_headers_options(context_options, method="BrowserType.launch_persistent_context")
        _normalize_http_credentials_options(context_options, method="BrowserType.launch_persistent_context")
        _normalize_client_certificates_options(
            context_options,
            method="BrowserType.launch_persistent_context",
            allow_non_empty=True,
        )
        _normalize_permissions_options(context_options, method="BrowserType.launch_persistent_context")
        _normalize_record_video_size_options(context_options, method="BrowserType.launch_persistent_context")
        _normalize_record_har_options(context_options, method="BrowserType.launch_persistent_context")
        # The browser starts with the `about:blank` page that becomes the initial page of the
        # context. An empty `user_data_dir` does not change that.
        launch_options["persistent"] = True
        browser_launch_options["persistent"] = True
        launch_options["context_options"] = _browser_context_core_options(context_options)
        if launch_options.get("proxy"):
            launch_options["context_options"]["proxy"] = launch_options["proxy"]
        browser = self._launch_with_normalized_options(launch_options, browser_launch_options)
        if browser._launch_proxy is not None:
            context_options["proxy"] = browser._launch_proxy
            context_options["_proxy_from_launch"] = True
        context = BrowserContext(
            browser._core.default_context(), browser=browser, owns_browser=True, options=context_options,
        )
        browser._contexts.append(context)
        try:
            context._adopt_persistent_initial_pages()
        except Exception:
            context.close()
            raise
        return context

    def connect_over_cdp(
        self,
        endpoint_url: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        slow_mo: Optional[_Milliseconds] = None,
        headers: Optional[dict[str, str]] = None,
        is_local: Optional[bool] = None,
    ) -> "Browser":
        if self.name != "chromium":
            raise Error(f"{self.name} does not support CDP")
        method = "BrowserType.connect_over_cdp"
        endpoint = _normalize_string_option(endpoint_url, method=method, name="endpoint_url")
        if not endpoint:
            raise Error(f"{method}: Invalid URL")
        normalized_timeout = (
            _normalize_float_option(timeout, method=method, name="timeout")
            if timeout is not None
            else None
        )
        normalized_slow_mo = (
            _normalize_float_option(slow_mo, method=method, name="slow_mo")
            if slow_mo is not None
            else None
        )
        if is_local is not None:
            _normalize_boolean_option(is_local, method=method, name="is_local")
        headers_json = None
        if headers is not None:
            headers_json = json_module_dumps(_normalize_connect_headers(headers, method=method))
        budget = 30_000.0 if normalized_timeout is None else normalized_timeout
        deadline = time.monotonic() + budget / 1000 if budget > 0 else None
        try:
            core = _call_with_method_prefix(
                method, _rustwright.connect_over_cdp, endpoint, normalized_timeout, headers_json,
                self._cdp_environment, **_action_cancel_kwargs(),
            )
            return Browser(
                core,
                browser_type=self,
                launch_options={
                    "slow_mo": normalized_slow_mo,
                    "_connected_over_cdp": True,
                    "_adopt_cdp_default_context": True,
                    "_inventory_budget": (deadline, budget),
                },
            )
        except TimeoutError as exc:
            if getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None) != "timeout":
                raise
            raise _copy_wire_error_metadata(exc, _method_timeout_error(method, budget)) from None

    def connect(
        self,
        endpoint: str,
        *,
        headers: Optional[dict[str, str]] = None,
        slow_mo: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        expose_network: Optional[str] = None,
    ) -> "Browser":
        method = "BrowserType.connect"
        _normalize_string_option(endpoint, method=method, name="endpoint")
        if slow_mo is not None:
            _normalize_float_option(slow_mo, method=method, name="slow_mo")
        if timeout is not None:
            _normalize_float_option(timeout, method=method, name="timeout")
        if expose_network is not None:
            _normalize_string_option(expose_network, method=method, name="expose_network")
        if headers is not None:
            _normalize_connect_headers(headers, method=method)
        raise Error(
            f"{method}: Rustwright does not support the Playwright wire protocol "
            "(playwright run-server or BrowserType.launchServer). Use "
            "chromium.connect_over_cdp() with a raw Chromium CDP endpoint such as "
            "http://browser:9222. See "
            "https://github.com/Skyvern-AI/rustwright/blob/main/docs/REMOTE_BROWSERS.md"
        )


class Playwright(_EventEmitter):
    def __init__(self):
        self.chromium = BrowserType("chromium")
        self.firefox = BrowserType("firefox")
        self.webkit = BrowserType("webkit")
        self.request = APIRequest()
        self.selectors = Selectors()

    def __getitem__(self, name: str) -> BrowserType:
        if name not in ("chromium", "firefox", "webkit"):
            raise ValueError(f"Invalid browser {name}")
        return getattr(self, name)

    @functools.cached_property
    def _devices(self) -> dict[str, dict[str, Any]]:
        return copy.deepcopy(_api._DEVICE_DESCRIPTORS)

    @property
    def devices(self) -> dict[str, dict[str, Any]]:
        return copy.deepcopy(self._devices)

    def stop(self) -> None:
        from ._delivery import stop_readers

        stop_readers(self.chromium)
        for context in list(self.request._contexts):
            if not context._closed:
                context.dispose(reason=_TARGET_CLOSED_MESSAGE)
        self.request._contexts.clear()


class _SyncPlaywrightContextManager:
    def __init__(self):
        self._playwright: Optional[Playwright] = None

    def __enter__(self) -> Playwright:
        return self.start()

    def __exit__(self, exc_type, exc, tb) -> None:
        self._stop()

    def start(self) -> Playwright:
        self._playwright = Playwright()
        return self._playwright

    def _stop(self) -> None:
        if self._playwright:
            self._playwright.stop()
        self._playwright = None


def sync_playwright() -> _SyncPlaywrightContextManager:
    return _SyncPlaywrightContextManager()


PlaywrightContextManager = _SyncPlaywrightContextManager


class Selectors(_EventEmitter):
    def set_test_id_attribute(self, attribute_name: str) -> None:
        global _TEST_ID_ATTRIBUTE
        _TEST_ID_ATTRIBUTE = str(attribute_name)

    def register(
        self,
        name: str,
        script: Optional[str] = None,
        *,
        path: Optional[Union[str, Path]] = None,
        content_script: Optional[bool] = None,
    ) -> None:
        engine_name = str(name)
        if not re.match(r"^[A-Za-z0-9_-]+$", engine_name):
            raise Error("Selectors.register: Selector engine name may only contain [a-zA-Z0-9_] characters")
        if engine_name in {"css", "xpath", "text", "id", "data-testid", "data-test-id", "data-test", "role", "nth", "visible"}:
            raise Error(f'Selectors.register: "{engine_name}" is a predefined selector engine')
        if script is not None and not isinstance(script, str):
            raise Error(
                "Selectors.register: selectorEngine.source: "
                f"expected string, got {_playwright_type_name(script)}"
            )
        source = _read_script(
            script=script,
            path=str(path) if path is not None else None,
            missing_message="Either source or path should be specified",
        )
        _call(_rustwright._selector_register, engine_name, source, bool(content_script))


_cdp_owners = threading.RLock()


class CDPSession:
    def __init__(self, core: Any, *, browser: Optional["Browser"] = None, owner_page: Optional["Page"] = None, loop: Any = None):
        self._core = core
        self._browser = browser
        self._owner_page = owner_page
        self._owner = owner_page or browser
        self._released = False
        if self._owner is not None:
            from ._delivery import for_owner
            from ._events import Emitter

            context = getattr(owner_page, "_context", None)
            connection = browser or getattr(context, "_browser", None) or context or owner_page
            self._delivery = for_owner(connection, loop)
            self._emitter = Emitter(
                self._delivery, core.delivery_key, core.interest, self._messages, _event_handler_positional_args
            )
            with _cdp_owners:
                self._owner._owned_cdp_sessions.append(self)
            try:
                _call(self._core.claim)
            except Error:
                self._forget()
                raise

    @property
    def _detached(self) -> bool:
        return self._released or (self._owner is not None and self._core.end_reason() is not None)

    def _timeout(self, timeout: Optional[_Milliseconds]) -> float:
        if timeout is None:
            return 0 if self._owner is not None else 30_000.0
        ms = _validate_timeout_value(timeout, method="CDPSession.send")
        if not math.isfinite(ms):
            try:
                json.dumps(ms, allow_nan=False)
            except ValueError as exc:
                raise Error(f"CDPSession.send: {exc}") from None
        if ms < 0:
            raise _method_timeout_error("CDPSession.send", ms)
        return ms

    def _result(self, method: str, params: dict[str, Any], raw: str) -> dict[str, Any]:
        if method == "Browser.setDownloadBehavior" and self._browser is not None:
            self._browser._remember_browser_download_behavior(params)
        payload = json.loads(raw)
        return payload if isinstance(payload, dict) else {}

    def send(
        self, method: str, params: Optional[dict[str, Any]] = None, *,
        timeout: Optional[_Milliseconds] = None,
    ) -> dict[str, Any]:
        if self._owner is not None:
            self._delivery.before_call()
        params = params or {}
        ms = self._timeout(timeout)
        try:
            raw = _call(self._core.send, str(method), json.dumps(params), ms)
        except TimeoutError:
            raise _method_timeout_error("CDPSession.send", ms) from None
        except TargetClosedError as exc:
            if str(exc) != _TARGET_CLOSED_MESSAGE:
                raise Error(str(exc)) from None
            raise TargetClosedError(f"CDPSession.send: {_TARGET_CLOSED_MESSAGE}") from None
        return self._result(method, params, raw)

    def _event_waiter(self, event: str) -> Any:
        return self._core.event_waiter(str(event))

    def _wait_for_event(self, event: str, *, timeout: Optional[float] = None, waiter: Any = None) -> dict[str, Any]:
        waiter = waiter or self._event_waiter(event)
        payload = json.loads(_call(waiter.wait, timeout or 30_000.0))
        return payload if isinstance(payload, dict) else {}

    def detach(self) -> None:
        if self._owner is not None:
            self._delivery.before_call()
            _call_with_method_prefix("CDPSession.detach", self._core.detach)
        self._forget()

    def _forget(self) -> None:
        with _cdp_owners:
            self._released = True
            if self._owner is not None:
                try:
                    self._owner._owned_cdp_sessions.remove(self)
                except ValueError:
                    pass

    def _mark_owner_closed(self) -> None:
        self._core.mark_closed()
        self._forget()

    def on(self, event: str, f: Callable[..., Any]) -> None:
        self._emitter.add(event, f)

    def once(self, event: str, f: Callable[..., Any]) -> None:
        self._emitter.add(event, f, once=True)

    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        self._emitter.remove(event, f)

    def _messages(self, kind: str, payload: str) -> list[tuple[str, Any]]:
        if kind == "end":
            self._forget()
            if payload == "detached" or (payload == "owner_closed" and self._owner_page is not None):
                return [("close", getattr(self, "_rustwright_async_wrapper", self))]
            return []
        event = json.loads(payload)
        return [(event["method"], event["params"]), ("event", event)]


def _ax_value(payload: Any) -> Any:
    if isinstance(payload, dict):
        return payload.get("value")
    return None


def _ax_role(value: Any) -> str:
    role = "" if value is None else str(value)
    return {
        "RootWebArea": "WebArea",
        "StaticText": "text",
        "InlineTextBox": "text",
    }.get(role, role)


def _accessibility_node_to_snapshot(
    node: dict[str, Any],
    nodes_by_id: dict[str, dict[str, Any]],
    *,
    include_ignored: bool,
) -> list[dict[str, Any]]:
    children: list[dict[str, Any]] = []
    for child_id in node.get("childIds") or []:
        child = nodes_by_id.get(str(child_id))
        if child is None:
            continue
        children.extend(_accessibility_node_to_snapshot(child, nodes_by_id, include_ignored=include_ignored))

    if node.get("ignored") and not include_ignored:
        return children

    snapshot: dict[str, Any] = {
        "role": _ax_role(_ax_value(node.get("role"))),
    }
    for field in ("name", "value", "description", "keyshortcuts", "roledescription", "valuetext"):
        value = _ax_value(node.get(field))
        if value is not None:
            snapshot[field] = value

    for prop in node.get("properties") or []:
        if not isinstance(prop, dict):
            continue
        name = prop.get("name")
        if not isinstance(name, str):
            continue
        value = _ax_value(prop.get("value"))
        if value in (None, False, "false"):
            continue
        snapshot[name] = value

    if children:
        snapshot["children"] = children
    return [snapshot]


def _build_accessibility_snapshot(
    nodes: list[dict[str, Any]],
    *,
    root_node_id: Optional[str] = None,
    include_ignored: bool = False,
) -> Optional[dict[str, Any]]:
    nodes_by_id = {
        str(node.get("nodeId")): node
        for node in nodes
        if isinstance(node, dict) and node.get("nodeId") is not None
    }
    if not nodes_by_id:
        return None

    root: Optional[dict[str, Any]] = None
    if root_node_id is not None:
        root = nodes_by_id.get(str(root_node_id))
    if root is None:
        root = next((node for node in nodes if isinstance(node, dict) and node.get("parentId") is None), None)
    if root is None:
        root = nodes[0]

    snapshots = _accessibility_node_to_snapshot(root, nodes_by_id, include_ignored=include_ignored)
    if not snapshots:
        return None
    if len(snapshots) == 1:
        return snapshots[0]
    return {"role": "WebArea", "name": "", "children": snapshots}


class Accessibility:
    """Skyvern compatibility extension for the legacy Playwright accessibility API."""

    def __init__(self, page: "Page"):
        self._page = page

    def snapshot(
        self,
        *,
        interesting_only: Optional[bool] = None,
        root: Optional["ElementHandle"] = None,
    ) -> Optional[dict[str, Any]]:
        session = CDPSession(_call(self._page._core.cdp_session))
        root_node_id: Optional[str] = None
        if root is None:
            payload = session.send("Accessibility.getFullAXTree")
        else:
            if not isinstance(root, ElementHandle):
                raise Error("Accessibility.snapshot: root: expected ElementHandle")
            root._ensure_not_disposed("accessibility.snapshot")
            object_id = root._handle._object_id
            if not object_id:
                raise Error("Accessibility.snapshot: root is not attached to the DOM")
            payload = session.send(
                "Accessibility.getPartialAXTree",
                {"objectId": object_id, "fetchRelatives": True},
            )
            nodes = payload.get("nodes") if isinstance(payload, dict) else None
            if isinstance(nodes, list) and nodes:
                first = nodes[0]
                if isinstance(first, dict) and first.get("nodeId") is not None:
                    root_node_id = str(first["nodeId"])

        nodes = payload.get("nodes") if isinstance(payload, dict) else None
        if not isinstance(nodes, list):
            return None
        return _build_accessibility_snapshot(
            nodes,
            root_node_id=root_node_id,
            include_ignored=interesting_only is False,
        )


def _options_from_explicit_kwargs(values: Dict[str, Any], *, include_none: Iterable[str] = ()) -> Dict[str, Any]:
    include_none_names = set(include_none)
    return {
        key: value
        for key, value in values.items()
        if key not in {"self", "__class__"}
        and value is not _MISSING
        and (value is not None or key in include_none_names)
    }


class _CDPSessionOwner:
    _sessions: list[CDPSession]

    @property
    def _owned_cdp_sessions(self) -> list[CDPSession]:
        with _cdp_owners:
            if self._sessions:
                self._sessions[:] = [session for session in self._sessions if not session._detached]
            return self._sessions

    def _mark_owned_cdp_sessions_closed(self) -> None:
        with _cdp_owners:
            sessions, self._sessions = self._sessions, []
        for session in sessions:
            session._mark_owner_closed()


class Browser(_CDPSessionOwner):
    def __repr__(self) -> str:
        return f"<Browser type={self._browser_type} version={self._version}>"

    def __init__(self, core: Any, *, browser_type: Optional[BrowserType] = None, launch_options: Optional[Dict[str, Any]] = None):
        self._browser_type = browser_type or BrowserType("chromium")
        self._version = core.version() if callable(getattr(core, "version", None)) else ""
        self._core = core
        launch_options = launch_options or {}
        self._launch_proxy = launch_options.get("proxy")
        self._launch_downloads_path = launch_options.get("downloads_path") or launch_options.get("downloadsPath")
        self._browser_download_behavior: Optional[dict[str, Any]] = None
        try:
            self._slow_mo_ms = max(float(launch_options.get("slow_mo") or launch_options.get("slowMo") or 0), 0.0)
        except (TypeError, ValueError):
            self._slow_mo_ms = 0.0
        self._contexts: list[BrowserContext] = []
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        self._bound_endpoint: Optional[str] = None
        self._connected_over_cdp = bool(launch_options.get("_connected_over_cdp"))
        self._temporary_profile = not self._connected_over_cdp and not launch_options.get("persistent")
        # True only for a browser that this library launched with
        # `headless=False`. `page.pause()` stops the script only in such a
        # browser, as in Playwright.
        self._headed = bool(launch_options.get("headed"))
        self._sessions: list[CDPSession] = []
        self._closed = False
        self._rustwright_sync_close_state = _SYNC_CLOSE_OPEN
        self._rustwright_sync_close_condition = threading.Condition()
        self._rustwright_sync_close_owner: Optional[int] = None
        self._rustwright_sync_close_error: Optional[_CloseErrorSnapshot] = None
        self._rustwright_sync_close_generation = 0
        self._rustwright_sync_close_outcomes: dict[int, _CloseAttemptOutcome] = {}
        self._rustwright_sync_close_waiters: dict[int, int] = {}
        self._rustwright_sync_close_context_creation_pending = 0
        self._rustwright_sync_close_context_creation_threads: dict[int, int] = {}
        self._rustwright_async_close_state = "open"
        self._rustwright_async_close_task: Any = None
        self._closed_reason: Optional[str] = None
        self._disconnected_emitted = False
        if launch_options.get("_adopt_cdp_default_context"):
            try:
                self._adopt_cdp_default_context(launch_options.get("_inventory_budget"))
            except BaseException:
                try:
                    self._core.close()
                except (RuntimeError, ValueError):
                    pass
                raise
        if hasattr(core, "on_disconnect"):
            owner = weakref.ref(self)

            def lost():
                browser = owner()
                if browser is not None:
                    browser._transport_lost()

            core.on_disconnect(lost)

    def __enter__(self) -> "Browser":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()

    @property
    def contexts(self) -> list["BrowserContext"]:
        return list(self._contexts)

    @property
    def _ws_endpoint(self) -> str:
        return self._core.ws_endpoint

    def new_page(
        self,
        *,
        viewport: Any = _MISSING,
        screen: Any = None,
        no_viewport: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        java_script_enabled: Optional[bool] = None,
        bypass_csp: Optional[bool] = None,
        user_agent: Optional[str] = None,
        locale: Optional[str] = None,
        timezone_id: Optional[str] = None,
        geolocation: Any = None,
        permissions: Any = None,
        extra_http_headers: Optional[Dict[str, str]] = None,
        offline: Optional[bool] = None,
        http_credentials: Any = None,
        device_scale_factor: Optional[float] = None,
        is_mobile: Optional[bool] = None,
        has_touch: Optional[bool] = None,
        color_scheme: Optional[str] = None,
        forced_colors: Optional[str] = None,
        contrast: Optional[str] = None,
        reduced_motion: Optional[str] = None,
        accept_downloads: Optional[bool] = None,
        default_browser_type: Optional[str] = None,
        proxy: Any = None,
        record_har_path: Any = None,
        record_har_omit_content: Optional[bool] = None,
        record_video_dir: Any = None,
        record_video_size: Any = None,
        record_video_fps: Optional[float] = None,
        storage_state: Any = None,
        base_url: Optional[str] = None,
        strict_selectors: Optional[bool] = None,
        service_workers: Optional[str] = None,
        record_har_url_filter: Any = None,
        record_har_mode: Optional[str] = None,
        record_har_content: Optional[str] = None,
        client_certificates: Any = None,
    ) -> "Page":
        options = _options_from_explicit_kwargs(locals())
        return self._new_page_from_options(options)

    def _new_page_from_options(self, options: Dict[str, Any]) -> "Page":
        context = self._new_context_from_options(options, method="Browser.new_page")
        try:
            page = context._new_page(method="Browser.new_page")
        except Exception:
            context.close()
            raise
        context._owned_by_page = True
        page._owns_context = True
        page._rustwright_sync_close_default_context_cleaned = False
        return page

    def new_context(
        self,
        *,
        viewport: Any = _MISSING,
        screen: Any = None,
        no_viewport: Optional[bool] = None,
        ignore_https_errors: Optional[bool] = None,
        java_script_enabled: Optional[bool] = None,
        bypass_csp: Optional[bool] = None,
        user_agent: Optional[str] = None,
        locale: Optional[str] = None,
        timezone_id: Optional[str] = None,
        geolocation: Any = None,
        permissions: Any = None,
        extra_http_headers: Optional[Dict[str, str]] = None,
        offline: Optional[bool] = None,
        http_credentials: Any = None,
        device_scale_factor: Optional[float] = None,
        is_mobile: Optional[bool] = None,
        has_touch: Optional[bool] = None,
        color_scheme: Optional[str] = None,
        reduced_motion: Optional[str] = None,
        forced_colors: Optional[str] = None,
        contrast: Optional[str] = None,
        accept_downloads: Optional[bool] = None,
        default_browser_type: Optional[str] = None,
        proxy: Any = None,
        record_har_path: Any = None,
        record_har_omit_content: Optional[bool] = None,
        record_video_dir: Any = None,
        record_video_size: Any = None,
        record_video_fps: Optional[float] = None,
        storage_state: Any = None,
        base_url: Optional[str] = None,
        strict_selectors: Optional[bool] = None,
        service_workers: Optional[str] = None,
        record_har_url_filter: Any = None,
        record_har_mode: Optional[str] = None,
        record_har_content: Optional[str] = None,
        client_certificates: Any = None,
    ) -> "BrowserContext":
        options = _options_from_explicit_kwargs(locals())
        return self._new_context_from_options(options)

    def _assert_open_for_context_creation(self, *, method: str) -> None:
        with self._rustwright_sync_close_condition:
            if (
                self._closed
                or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                or self._rustwright_async_close_state == "closing"
            ):
                raise Error(f"{method}: Browser is closed")

    def _begin_context_creation(self, *, method: str) -> None:
        current_thread = threading.get_ident()
        with self._rustwright_sync_close_condition:
            if (
                self._closed
                or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                or self._rustwright_async_close_state == "closing"
            ):
                raise Error(f"{method}: Browser is closed")
            self._rustwright_sync_close_context_creation_pending += 1
            self._rustwright_sync_close_context_creation_threads[current_thread] = (
                self._rustwright_sync_close_context_creation_threads.get(current_thread, 0) + 1
            )

    def _finish_context_creation(self) -> None:
        current_thread = threading.get_ident()
        with self._rustwright_sync_close_condition:
            self._rustwright_sync_close_context_creation_pending = max(
                0,
                self._rustwright_sync_close_context_creation_pending - 1,
            )
            count = self._rustwright_sync_close_context_creation_threads.get(current_thread, 0)
            if count <= 1:
                self._rustwright_sync_close_context_creation_threads.pop(current_thread, None)
            else:
                self._rustwright_sync_close_context_creation_threads[current_thread] = count - 1
            self._rustwright_sync_close_condition.notify_all()

    def _append_context(self, context: "BrowserContext", *, method: str) -> None:
        with self._rustwright_sync_close_condition:
            if (
                self._closed
                or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                or self._rustwright_async_close_state == "closing"
            ):
                raise Error(f"{method}: Browser is closed")
            self._contexts.append(context)
        _emit_event(self._event_handlers, "context", context)

    def _wait_for_context_creations(self) -> None:
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            while self._rustwright_sync_close_context_creation_pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    _raise_close_wait_timeout("Browser.close")
                hand_over()
                self._rustwright_sync_close_condition.wait(timeout=remaining)

    def _begin_browser_close(self) -> bool:
        current_thread = threading.get_ident()
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            while self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING:
                if self._rustwright_sync_close_owner == current_thread:
                    return False
                waited_generation = self._rustwright_sync_close_generation
                self._rustwright_sync_close_waiters[waited_generation] = (
                    self._rustwright_sync_close_waiters.get(waited_generation, 0) + 1
                )
                try:
                    while waited_generation not in self._rustwright_sync_close_outcomes:
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            _raise_close_wait_timeout("Browser.close")
                        hand_over()
                        self._rustwright_sync_close_condition.wait(timeout=remaining)
                    outcome = self._rustwright_sync_close_outcomes[waited_generation]
                finally:
                    waiter_count = self._rustwright_sync_close_waiters.get(waited_generation, 0)
                    if waiter_count <= 1:
                        self._rustwright_sync_close_waiters.pop(waited_generation, None)
                    else:
                        self._rustwright_sync_close_waiters[waited_generation] = waiter_count - 1
                if outcome.error is not None:
                    _raise_close_error(outcome.error)
                return False
            if self._close_complete() or self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return False
            if self._rustwright_sync_close_context_creation_threads.get(current_thread, 0):
                return False
            for generation in tuple(self._rustwright_sync_close_outcomes):
                if not self._rustwright_sync_close_waiters.get(generation, 0):
                    self._rustwright_sync_close_outcomes.pop(generation, None)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSING
            self._rustwright_sync_close_owner = current_thread
            self._rustwright_sync_close_generation += 1
            self._rustwright_sync_close_error = None
            return True

    def _finish_browser_close_success(self) -> None:
        with self._rustwright_sync_close_condition:
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(generation)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_error = None
            self._rustwright_sync_close_condition.notify_all()

    def _finish_browser_close_failure(self, error: BaseException) -> None:
        with self._rustwright_sync_close_condition:
            snapshot = _CloseErrorSnapshot.from_exception(error)
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(generation, snapshot)
            self._closed = self._connected_over_cdp and self._disconnected_emitted
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED if self._closed else _SYNC_CLOSE_OPEN
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_error = snapshot
            self._rustwright_sync_close_condition.notify_all()

    def _context_options(self, options: Dict[str, Any], method: str) -> Dict[str, Any]:
        self._assert_open_for_context_creation(method=method)
        effective_options = dict(options)
        _normalize_page_emulation_options(effective_options, method=method)
        _normalize_context_environment_options(effective_options, method=method)
        _normalize_extra_http_headers_options(effective_options, method=method)
        _normalize_http_credentials_options(effective_options, method=method)
        _normalize_client_certificates_options(
            effective_options,
            method=method,
            allow_non_empty=True,
        )
        _normalize_storage_state_options(effective_options, method=method)
        _normalize_permissions_options(effective_options, method=method)
        _normalize_record_video_size_options(effective_options, method=method)
        _normalize_record_har_options(effective_options, method=method)
        if "geolocation" in effective_options:
            effective_options["geolocation"] = _normalize_geolocation_option(
                effective_options["geolocation"],
                method=method,
            )
        if "proxy" in effective_options and effective_options["proxy"] is not None:
            effective_options["proxy"] = _normalize_proxy_option(effective_options["proxy"], method=method)
        if "proxy" not in effective_options and self._launch_proxy is not None:
            effective_options["proxy"] = self._launch_proxy
            effective_options["_proxy_from_launch"] = True
        if "downloads_path" not in effective_options and "downloadsPath" not in effective_options and self._launch_downloads_path is not None:
            effective_options["downloads_path"] = self._launch_downloads_path
        return effective_options

    def _new_context_from_options(self, options: Dict[str, Any], *, method: str = "Browser.new_context") -> "BrowserContext":
        effective_options = self._context_options(options, method)
        self._begin_context_creation(method=method)
        context: Optional[BrowserContext] = None
        context_core: Any = None
        registered = False
        try:
            native = json_module_dumps(_browser_context_core_options(effective_options))
            fallback = bool(getattr(self._core, "single_process_fallback", lambda: False)())
            if fallback and (self._contexts or self._rustwright_sync_close_context_creation_pending > 1):
                raise Error(f"{method}: single-process Chromium supports only one active browser context")
            context_core = _call(self._core.default_context if fallback else self._core.new_context, native)
            context = BrowserContext(
                context_core, browser=self, options=effective_options,
                clear_default_context_on_close=fallback and self._temporary_profile,
            )
            context._default_context = fallback
            self._append_context(context, method=method)
            registered = True
            self._apply_browser_download_behavior_to_context(context)
            return context
        except BaseException:
            if registered and context is not None:
                with self._rustwright_sync_close_condition:
                    if context in self._contexts:
                        self._contexts.remove(context)
            try:
                if context_core is not None:
                    _call(context_core.close)
            except BaseException:
                pass
            raise
        finally:
            self._finish_context_creation()

    def _close_complete(self) -> bool:
        # A lost CDP connection can still have local contexts to close.
        return self._closed and not (self._connected_over_cdp and self._contexts)

    def close(self, *, reason: Optional[str] = None) -> None:
        with self._rustwright_sync_close_condition:
            if self._close_complete() or self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return
        normalized_reason = None
        if reason is not None:
            normalized_reason = _normalize_string_option(reason, method="Browser.close", name="reason")
        if not self._begin_browser_close():
            return
        try:
            self._prepare_close(normalized_reason)
            self._close_impl(normalized_reason=normalized_reason)
        except BaseException as exc:
            self._finish_browser_close_failure(exc)
            raise
        else:
            self._finish_browser_close_success()

    def _prepare_close(self, reason: Optional[str]) -> None:
        self._closed_reason = reason
        if reason and not self._connected_over_cdp:
            for context in list(self._contexts):
                context._set_page_close_reason(reason)
        self._abort_api_requests()

    def _close_impl(self, *, normalized_reason: Optional[str]) -> None:
        if self._connected_over_cdp:
            self._prepare_cdp_disconnect()
            try:
                _call(self._core.close)
            except Error as exc:
                if not _is_ignorable_close_error(exc):
                    raise
            self._finish_cdp_disconnect()
            return
        self._wait_for_context_creations()
        self._mark_owned_cdp_sessions_closed()
        for context in list(self._contexts):
            try:
                context._close_for_browser_close(reason=normalized_reason)
            except Error as exc:
                if not _is_ignorable_close_error(exc):
                    raise
        try:
            _call(self._core.close)
        except Error as exc:
            if not _is_ignorable_close_error(exc):
                raise
        self._closed = True
        self._contexts.clear()
        self._emit_disconnected()

    def _prepare_cdp_disconnect(self) -> None:
        for context in list(self._contexts):
            for owner in (context, *context.pages):
                owner._closed_reason = self._closed_reason
                owner._disconnecting_over_cdp = True

    @_internal_calls
    def _finish_cdp_disconnect(self) -> None:
        errors: list[BaseException] = []
        _cdp_cleanup(errors, self._mark_owned_cdp_sessions_closed)
        for context in list(self._contexts):
            _cdp_cleanup(errors, context._close_on_disconnect, errors)
        self._closed = True
        self._contexts.clear()
        _cdp_cleanup(errors, self._emit_disconnected)
        if errors:
            raise errors[0]

    def is_connected(self) -> bool:
        return bool(self._core.is_connected())

    def _emit_disconnected(self) -> None:
        if self._disconnected_emitted:
            return
        self._disconnected_emitted = True
        _emit_event(self._event_handlers, "disconnected")

    def _adopt_cdp_default_context(self, budget: Optional[tuple[Optional[float], float]]) -> None:
        core = _call(self._core.default_context)
        context = BrowserContext(core, browser=self, owns_browser=True, options={})
        default_context_id = getattr(self._core, "default_context_id", None)
        if default_context_id:
            context._persistent_browser_context_id = str(default_context_id)
        self._contexts.append(context)
        context._inventory_budget = budget
        try:
            context._adopt_existing_pages()
        finally:
            context._inventory_budget = None

    def _transport_lost(self) -> None:
        with self._rustwright_sync_close_condition:
            # Explicit close owns the order of page, context and browser events.
            if (
                self._closed or self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING
                or self._rustwright_async_close_state == "closing"
            ):
                return
            self._closed = True
        self._abort_api_requests()
        # Keep listener code off the native runtime.
        threading.Thread(target=self._finish_disconnect, daemon=True, name="rustwright-disconnect").start()

    def _abort_api_requests(self) -> None:
        # A waiting request of one context must not hold the worker that another one needs to close.
        for context in list(self._contexts):
            context.request._abort_requests(self._closed_reason)

    def _finish_disconnect(self) -> None:
        self._mark_owned_cdp_sessions_closed()
        for context in list(self._contexts):
            for page in list(context.pages):
                page._stop_event_pump()
        self._emit_disconnected()

    @property
    def version(self) -> str:
        return self._version

    @property
    def browser_type(self) -> BrowserType:
        return self._browser_type

    def _browser_command(self, method: str, params: Optional[dict[str, Any]] = None) -> dict[str, Any]:
        payload = json.loads(_call(self._core.browser_command, method, json.dumps(params or {})))
        return payload if isinstance(payload, dict) else {}

    def new_browser_cdp_session(self) -> CDPSession:
        return CDPSession(_call(self._core.browser_cdp_session), browser=self)

    def _root_session(self) -> CDPSession:
        return CDPSession(_call(self._core.root_cdp_session))

    def _remember_browser_download_behavior(self, params: dict[str, Any]) -> None:
        if "browserContextId" in params:
            return
        behavior = params.get("behavior")
        if behavior == "default":
            self._browser_download_behavior = None
            return
        if behavior in {"allow", "allowAndName", "deny"}:
            self._browser_download_behavior = copy.deepcopy(params)

    def _apply_browser_download_behavior_to_context(self, context: "BrowserContext") -> None:
        if not self._browser_download_behavior or context._default_context:
            return
        context_id = str(getattr(context._core, "context_id", "") or "")
        if not context_id:
            return
        params = copy.deepcopy(self._browser_download_behavior)
        params["browserContextId"] = context_id
        self._browser_command("Browser.setDownloadBehavior", params)

    def start_tracing(
        self,
        *,
        page: Optional["Page"] = None,
        path: Optional[str | Path] = None,
        screenshots: Optional[bool] = None,
        categories: Optional[Iterable[str]] = None,
    ) -> None:
        _call(
            self._core.start_tracing,
            page._core if page is not None else None,
            path,
            bool(screenshots),
            [str(category) for category in categories] if categories is not None else None,
        )

    def stop_tracing(self) -> bytes:
        return _call(self._core.stop_tracing)

    def bind(
        self,
        title: str,
        *,
        workspace_dir: Optional[str] = None,
        host: Optional[str] = None,
        port: Optional[int] = None,
    ) -> BrowserBindResult:
        self._bound_endpoint = self._ws_endpoint
        return {"endpoint": self._bound_endpoint}

    def unbind(self) -> None:
        self._bound_endpoint = None

    def on(self, event: str, f: Callable[..., Any]) -> None:
        _add_listener_to_handlers(self, event, f, self._event_handlers)

    def once(self, event: str, f: Callable[..., Any]) -> None:
        _register_once_listener(self, event, f)

    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        _remove_listener_from_handlers(self, event, f, self._event_handlers)


class Clock(_EventEmitter):
    def __init__(self, *, page: Optional["Page"] = None, context: Optional["BrowserContext"] = None):
        self._page = page
        self._context = context
        self._installed = False
        self._install_time: Optional[int] = None
        self._script_registered = False
        self._id = f"clock-{id(self)}"
        self._control_name = _page_internal_global("clock")
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}

    @functools.cached_property
    def _script_source(self) -> str:
        return _clock_shim_script(self._control_name)

    def _pages(self) -> list["Page"]:
        if self._page is not None:
            return [self._page]
        if self._context is not None:
            return list(self._context.pages)
        return []

    def _install_script_for_future_pages(self) -> None:
        if self._context is not None and not self._script_registered:
            self._context.add_init_script(self._script_source)
            self._script_registered = True

    def _ensure_page(self, page: "Page") -> None:
        installed_names = getattr(page, "_clock_script_names", set())
        if self._control_name not in installed_names:
            if not self._script_registered:
                page.add_init_script(self._script_source)
            try:
                page.evaluate(self._script_source)
            except Error:
                pass
            installed_names.add(self._control_name)
            page._clock_script_names = installed_names
        initialized = getattr(page, "_clock_initialized", set())
        if self._installed and self._id not in initialized:
            page.evaluate(
                "([name, method, value]) => globalThis[name](method, value)",
                [self._control_name, "install", self._install_time],
            )
            initialized.add(self._id)
            page._clock_initialized = initialized

    def _send(self, method: str, value: Any = None) -> None:
        self._install_script_for_future_pages()
        for page in self._pages():
            self._ensure_page(page)
            page.evaluate(
                "([name, method, value]) => globalThis[name](method, value)",
                [self._control_name, method, value],
            )

    def install(self, *, time: Any = None) -> None:
        self._installed = True
        self._install_time = None if time is None else _clock_time_ms(time, method="Clock.install")
        self._send("install", self._install_time)

    def set_fixed_time(self, time: Any) -> None:
        if not self._installed:
            self.install(time=time)
        self._send("setFixedTime", _clock_time_ms(time, method="Clock.set_fixed_time"))

    def set_system_time(self, time: Any) -> None:
        if not self._installed:
            self.install(time=time)
        self._send("setSystemTime", _clock_time_ms(time, method="Clock.set_system_time"))

    def pause_at(self, time: Any) -> None:
        if not self._installed:
            self.install(time=0)
        self._send("pauseAt", _clock_time_ms(time, method="Clock.pause_at"))

    def resume(self) -> None:
        if not self._installed:
            self.install(time=0)
        self._send("resume")

    def fast_forward(self, ticks: Any) -> None:
        if not self._installed:
            self.install(time=0)
        value = _clock_ticks_ms(ticks, method="Clock.fast_forward")
        if value < 0:
            raise Error("Clock.fast_forward: Error: Cannot fast-forward to the past")
        self._send("fastForward", value)

    def run_for(self, ticks: Any) -> None:
        if not self._installed:
            self.install(time=0)
        value = _clock_ticks_ms(ticks, method="Clock.run_for")
        if value < 0:
            raise Error("Clock.run_for: TypeError: Negative ticks are not supported")
        self._send("advance", value)


@dataclass
class ScreencastFrame:
    data: bytes
    metadata: dict[str, Any]
    session_id: int

    @property
    def timestamp(self) -> Optional[float]:
        value = self.metadata.get("timestamp")
        return float(value) if isinstance(value, (int, float)) else None

    @property
    def width(self) -> int:
        return int(self.metadata.get("deviceWidth") or 0)

    @property
    def height(self) -> int:
        return int(self.metadata.get("deviceHeight") or 0)

    def save_as(self, path: str | Path) -> None:
        output = Path(path)
        _ensure_parent_directory(output)
        output.write_bytes(self.data)


class Screencast(_EventEmitter):
    def __init__(self, page: "Page"):
        self._page = page
        self._session: Optional[CDPSession] = None
        self._thread: Optional[threading.Thread] = None
        self._running = False
        self._path: Optional[Path] = None
        self._on_frame: Optional[Callable[[ScreencastFrame], Any]] = None
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}

    def start(
        self,
        *,
        on_frame: Optional[Callable[[ScreencastFrame], Any]] = None,
        path: Optional[str | Path] = None,
        quality: Optional[int] = None,
        max_width: Optional[int] = None,
        max_height: Optional[int] = None,
    ) -> None:
        if self._running:
            raise Error("screencast has already started")
        session = CDPSession(_call(self._page._core.cdp_session))
        waiter = session._event_waiter("Page.screencastFrame")
        params: dict[str, Any] = {"format": "jpeg"}
        if quality is not None:
            params["quality"] = max(0, min(100, int(quality)))
        if max_width is not None:
            params["maxWidth"] = int(max_width)
        if max_height is not None:
            params["maxHeight"] = int(max_height)
        if path is not None:
            self._path = Path(path)
            _ensure_parent_directory(self._path)
        else:
            self._path = None
        self._on_frame = on_frame
        self._session = session
        self._running = True
        session.send("Page.startScreencast", params)
        self._thread = threading.Thread(
            target=self._frame_loop,
            args=(session, waiter),
            daemon=True,
            name="rustwright-screencast",
        )
        self._thread.start()

    def _frame_loop(self, session: CDPSession, waiter: Any) -> None:
        while self._running:
            try:
                payload = session._wait_for_event("Page.screencastFrame", timeout=500.0, waiter=waiter)
            except TimeoutError:
                continue
            except Error:
                break
            session_id = int(payload.get("sessionId") or 0)
            try:
                frame = ScreencastFrame(
                    data=base64.b64decode(str(payload.get("data") or "")),
                    metadata=dict(payload.get("metadata") or {}),
                    session_id=session_id,
                )
                if self._path is not None:
                    frame.save_as(self._path)
                if self._on_frame is not None:
                    self._on_frame(frame)
                _emit_event(self._event_handlers, "frame", frame)
            finally:
                if session_id and not self._page._disconnecting_over_cdp:
                    try:
                        session.send("Page.screencastFrameAck", {"sessionId": session_id})
                    except Error:
                        pass

    def stop(self) -> None:
        if not self._running:
            return
        self._running = False
        session = self._session
        if session is not None and not self._page._disconnecting_over_cdp:
            try:
                session.send("Page.stopScreencast")
            except Error:
                pass
        if self._thread is not None and not (
            self._page._disconnecting_over_cdp and self._thread is threading.current_thread()
        ):
            _join_thread(self._thread, timeout=1.0)
        self._session = None
        self._thread = None

    def show_overlay(self, html: str, *, duration: Optional[_Milliseconds] = None) -> None:
        self._page.evaluate(
            """([html, duration]) => {
            let overlay = document.getElementById('__rustwright_screencast_overlay');
            if (!overlay) {
              overlay = document.createElement('div');
              overlay.id = '__rustwright_screencast_overlay';
              overlay.style.cssText = 'position:fixed;left:0;right:0;bottom:0;z-index:2147483647;pointer-events:none;';
              document.documentElement.appendChild(overlay);
            }
            overlay.innerHTML = String(html || '');
            if (duration) setTimeout(() => overlay.remove(), Number(duration));
            return true;
            }""",
            [html, _to_milliseconds(duration)],
        )

    def hide_overlays(self) -> None:
        try:
            self._page.evaluate("() => document.getElementById('__rustwright_screencast_overlay')?.remove()")
        except Error:
            pass

    def show_overlays(self) -> None:
        return None

    def show_actions(self, **_: Any) -> None:
        return None

    def hide_actions(self) -> None:
        return None

    def show_chapter(self, title: str, *, description: Optional[str] = None, duration: Optional[_Milliseconds] = None) -> None:
        text = f"<strong>{_api.escape(str(title))}</strong>"
        if description:
            text += f"<div>{_api.escape(str(description))}</div>"
        self.show_overlay(text, duration=duration)


class Video(_EventEmitter):
    def __repr__(self) -> str:
        return f"<Video page={self._page}>"

    def __init__(
        self,
        page: "Page",
        directory: str | Path,
        *,
        quality: int = 50,
        size: Optional[dict[str, int]] = None,
    ):
        self._page = page
        _load_feature("video")
        self._ffmpeg_path = shutil.which("ffmpeg")
        stem = os.urandom(16).hex()
        artifact_dir = Path(directory)
        artifact_dir.mkdir(parents=True, exist_ok=True)
        self._path = artifact_dir / f"{stem}.webm" if self._ffmpeg_path else artifact_dir / f"{stem}.jpg"
        self._frame_path = artifact_dir / f"{stem}.jpg"
        self._frames_dir = Path(tempfile.mkdtemp(prefix=f"{stem}-frames-", dir=str(artifact_dir)))
        self._frame_count = 0
        self._frame_extension = ".jpg"
        self._frame_lock = threading.Lock()
        self._quality = int(quality)
        self._fps = page._context._options.get("record_video_fps", 8) if page._context else 8
        self._size = dict(size) if size is not None else None
        self._owns_screencast = False
        self._deleted = False
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        self._finalized = False

    def _start(self) -> None:
        if self._finalized or self._deleted:
            return
        try:
            options: dict[str, Any] = {"path": self._frame_path, "quality": self._quality, "on_frame": self._capture_frame}
            if self._size is not None:
                options["max_width"] = self._size["width"]
                options["max_height"] = self._size["height"]
            self._page.screencast.start(**options)
            with self._frame_lock:
                self._owns_screencast = not self._finalized and not self._deleted
                stop = not self._owns_screencast
            if stop:
                self._page.screencast.stop()
        except Error:
            self._owns_screencast = False

    def _capture_frame(self, frame: ScreencastFrame) -> None:
        if self._deleted:
            return
        extension = ".png" if frame.data.startswith(b"\x89PNG") else ".jpg"
        with self._frame_lock:
            if self._frame_count == 0:
                self._frame_extension = extension
            self._frame_count += 1
            path = self._frames_dir / f"frame-{self._frame_count:06d}{self._frame_extension}"
        try:
            frame.save_as(path)
        except OSError:
            return

    def _ensure_frame_artifact(self) -> None:
        if self._deleted:
            return
        if self._frame_path.exists() and self._frame_path.stat().st_size > 0:
            return
        if self._page._disconnecting_over_cdp:
            self._frame_path.touch()
            return
        try:
            self._page.screenshot(path=str(self._frame_path), timeout=_CLOSE_WAIT_FALLBACK_MS)
        except Error:
            self._frame_path.touch()

    def _ensure_frame_sequence(self) -> int:
        with self._frame_lock:
            frame_count = self._frame_count
        if frame_count > 0:
            return frame_count
        self._ensure_frame_artifact()
        if self._frame_path.exists() and self._frame_path.stat().st_size > 0:
            data = self._frame_path.read_bytes()
            self._frame_extension = ".png" if data.startswith(b"\x89PNG") else ".jpg"
            fallback_frame = self._frames_dir / f"frame-000001{self._frame_extension}"
            try:
                shutil.copyfile(self._frame_path, fallback_frame)
                with self._frame_lock:
                    self._frame_count = 1
                return 1
            except OSError:
                return 0
        return 0

    def _encode_webm(self) -> None:
        if not self._ffmpeg_path or self._path.suffix != ".webm" or self._path.exists():
            return
        frame_count = self._ensure_frame_sequence()
        if frame_count <= 0:
            self._path = self._frame_path
            return
        command = [
            self._ffmpeg_path,
            "-y",
            "-loglevel",
            "error",
            "-framerate",
            str(self._fps),
            "-i",
            str(self._frames_dir / f"frame-%06d{self._frame_extension}"),
            "-an",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p",
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            str(self._path),
        ]
        try:
            hand_over()
            _api.subprocess.run(
                command, stdout=_api.subprocess.DEVNULL, stderr=_api.subprocess.DEVNULL, check=True, timeout=10
            )
            try:
                self._frame_path.unlink()
            except FileNotFoundError:
                pass
            shutil.rmtree(self._frames_dir, ignore_errors=True)
        except Exception:
            self._path = self._frame_path

    def _ensure_artifact(self) -> None:
        if self._deleted or self._path.exists():
            return
        if self._path.suffix == ".webm":
            self._encode_webm()
            return
        self._ensure_frame_artifact()

    def _finalize(self) -> None:
        with self._frame_lock:
            self._finalized = True
            stop = self._owns_screencast
            self._owns_screencast = False
        if stop:
            self._page.screencast.stop()
        self._ensure_artifact()

    def _raise_if_deleted(self, method: str) -> None:
        if self._deleted:
            raise TargetClosedError(f"{method}: {_TARGET_CLOSED_MESSAGE}")

    def _wait_for_page_close(self) -> None:
        while not self._page.is_closed():
            _sleep(0.05)

    def path(self) -> Path:
        if not self._deleted:
            self._ensure_artifact()
        return self._path

    def _save_as(self, path: str | Path, *, allow_before_close: bool) -> None:
        self._raise_if_deleted("Video.save_as")
        if not self._page.is_closed():
            if not allow_before_close:
                raise Error("Page is not yet closed. Close the page prior to calling save_as")
            self._wait_for_page_close()
        self._ensure_artifact()
        output = Path(os.fspath(path))
        _ensure_parent_directory(output)
        shutil.copyfile(self._path, output)

    def save_as(self, path: str | Path) -> None:
        self._save_as(path, allow_before_close=False)

    def _delete(self, *, allow_before_close: bool) -> None:
        self._raise_if_deleted("Video.delete")
        if allow_before_close and not self._page.is_closed():
            self._wait_for_page_close()
        self._finalize()
        for path in {self._path, self._frame_path}:
            try:
                path.unlink()
            except FileNotFoundError:
                pass
        shutil.rmtree(self._frames_dir, ignore_errors=True)
        self._deleted = True

    def delete(self) -> None:
        self._delete(allow_before_close=True)


def _walk_source_stack(
    frame: Any,
    visitor: Callable[[str, Any, str], bool],
) -> None:
    """Walk lightweight frame fields until ``visitor`` asks to stop."""
    next_frame = None
    code = None
    filename = None
    function = None
    lineno = None
    try:
        while frame is not None:
            code = frame.f_code
            filename = code.co_filename
            function = code.co_name
            lineno = frame.f_lineno
            next_frame = frame.f_back
            code = None
            frame = None
            if visitor(filename, lineno, function):
                break
            filename = None
            function = None
            lineno = None
            frame = next_frame
            next_frame = None
    finally:
        code = None
        filename = None
        function = None
        lineno = None
        frame = None
        next_frame = None


class Tracing(_EventEmitter):
    def __init__(self, context: "BrowserContext"):
        self._context = context
        self._started = False
        self._recording = False
        self._title: Optional[str] = None
        self._start_wall_time_ms = 0
        self._start_monotonic_ms = 0.0
        self._context_id = f"browser-context@{os.urandom(16).hex()}"
        self._network_handlers: dict["Page", Callable[..., Any]] = {}
        self._action_events: list[dict[str, Any]] = []
        self._artifact_resources: dict[str, bytes] = {}
        self._action_pages: dict[str, "Page"] = {}
        self._group_stack: list[str] = []
        self._response_log_sequences: dict["Page", int] = {}
        self._call_counter = 0
        self._group_counter = 0
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        self._snapshots = False
        self._screenshots = False
        self._sources = False
        self._source_file_indexes: dict[str, int] = {}
        self._source_files: list[str] = []
        self._source_stacks: list[list[Any]] = []

    def start(
        self,
        *,
        name: Optional[str] = None,
        title: Optional[str] = None,
        snapshots: Optional[bool] = None,
        screenshots: Optional[bool] = None,
        sources: Optional[bool] = None,
        live: Optional[bool] = None,
    ) -> None:
        if self._started:
            raise Error("tracing has already started")
        if self._context._browser is None:
            raise Error("tracing requires an attached browser")
        _load_feature("trace")
        self._title = title or name
        self._snapshots = bool(snapshots)
        self._screenshots = bool(screenshots)
        self._sources = bool(sources)
        self._started = True
        try:
            self._start_chunk_recording(title=title, name=name)
        except BaseException:
            self._started = False
            raise

    def _start_chunk_recording(self, *, title: Optional[str] = None, name: Optional[str] = None) -> None:
        if not self._started:
            raise Error("Must start tracing before starting a new chunk")
        if self._recording:
            self._close_groups()
            self._stop_collect()
        if self._context._browser is None:
            raise Error("tracing requires an attached browser")
        if title is not None or name is not None:
            self._title = title or name
        self._start_wall_time_ms = int(time.time() * 1000)
        self._start_monotonic_ms = time.monotonic() * 1000
        self._action_events.clear()
        self._artifact_resources.clear()
        self._action_pages.clear()
        self._group_stack.clear()
        self._response_log_sequences = {
            page: page._network_log_cursor("response") for page in _context_pages(self._context)
        }
        self._call_counter = 0
        self._group_counter = 0
        self._source_file_indexes.clear()
        self._source_files.clear()
        self._source_stacks.clear()
        _call(
            self._context._browser._core.start_tracing,
            screenshots=self._screenshots,
            context=self._context_id,
        )
        self._recording = True
        try:
            for page in _context_pages(self._context):
                self._attach_page(page)
                self._context._ensure_page_popup_bridge(page)
        except BaseException:
            try:
                self._stop_collect()
            except Error:
                pass
            raise

    def stop(self, *, path: Optional[str | Path] = None) -> None:
        if not self._started:
            raise Error("tracing has not been started")
        if self._recording:
            self._close_groups()
            try:
                data = self._stop_collect()
            finally:
                self._started = False
            if path is not None:
                self._write_trace_zip(path, data)
            return
        if path is not None:
            raise Error("tracing chunk has not been started")
        self._started = False

    def start_chunk(self, *, title: Optional[str] = None, name: Optional[str] = None) -> None:
        self._start_chunk_recording(title=title, name=name)

    def stop_chunk(self, *, path: Optional[str | Path] = None) -> None:
        if not self._started or not self._recording:
            raise Error("tracing chunk has not been started")
        self._close_groups()
        data = self._stop_collect()
        if path is not None:
            self._write_trace_zip(path, data)

    def group(self, name: str, *, location: Optional[dict[str, Any]] = None) -> None:
        if not self._recording:
            return None
        self._group_counter += 1
        call_id = f"group@{self._group_counter}"
        event: dict[str, Any] = {
            "type": "before",
            "callId": call_id,
            "startTime": time.monotonic() * 1000,
            "title": str(name),
            "class": "Tracing",
            "method": "tracingGroup",
            "params": {},
        }
        if location:
            file = location.get("file")
            if file:
                event["stack"] = [
                    {
                        "file": str(file),
                        "line": int(location.get("line") or 0),
                        "column": int(location.get("column") or 0),
                    }
                ]
        parent_id = self._current_group_id()
        if parent_id:
            event["parentId"] = parent_id
        self._group_stack.append(call_id)
        self._action_events.append(event)

    def group_end(self) -> None:
        if not self._recording or not self._group_stack:
            return None
        call_id = self._group_stack.pop()
        self._action_events.append(
            {
                "type": "after",
                "callId": call_id,
                "endTime": time.monotonic() * 1000,
            }
        )

    def _current_group_id(self) -> Optional[str]:
        if not self._group_stack:
            return None
        return self._group_stack[-1]

    def _close_groups(self) -> None:
        while self._recording and self._group_stack:
            self.group_end()

    def _attach_page(self, page: "Page") -> None:
        if not self._recording or page in self._network_handlers:
            return
        self._response_log_sequences.setdefault(page, page._network_log_cursor("response"))

        def response_handler(_: Response) -> None:
            return None

        if self._network_handlers.setdefault(page, response_handler) is response_handler:
            page.on("response", response_handler)

    def _detach_pages(self) -> None:
        for page, handler in list(self._network_handlers.items()):
            page.remove_listener("response", handler)
        self._network_handlers.clear()

    def _begin_action(
        self,
        page: "Page",
        class_name: str,
        method: str,
        params: Optional[dict[str, Any]] = None,
    ) -> Optional[str]:
        if not self._recording:
            return None
        self._call_counter += 1
        call_id = f"call@{self._call_counter}"
        self._action_pages[call_id] = page
        event = {
            "type": "before",
            "callId": call_id,
            "startTime": time.monotonic() * 1000,
            "class": class_name,
            "method": method,
            "params": _json_safe(params or {}),
            "pageId": page._trace_page_id,
        }
        parent_id = self._current_group_id()
        if parent_id:
            event["parentId"] = parent_id
        before_snapshot = f"before@{call_id}"
        if self._snapshots and self._capture_dom_snapshot(page, call_id, before_snapshot):
            event["beforeSnapshot"] = before_snapshot
        self._action_events.append(event)
        self._record_source_stack(call_id)
        return call_id

    def _record_source_stack(self, call_id: str) -> None:
        if not self._sources:
            return
        try:
            stack_id = int(str(call_id).rsplit("@", 1)[1])
        except (IndexError, TypeError, ValueError):
            return
        frame = None
        frames: list[list[Any]] = []
        fallback_frames: list[list[Any]] = []
        current_file = Path(__file__).resolve()

        def append_frame(filename: str, lineno: Any, function: str) -> bool:
            if not filename:
                return False
            try:
                resolved = Path(filename).resolve()
            except OSError:
                resolved = Path(filename)
            file_key = str(resolved)
            file_index = self._source_file_indexes.get(file_key)
            if file_index is None:
                file_index = len(self._source_files)
                self._source_file_indexes[file_key] = file_index
                self._source_files.append(filename)
            entry = [file_index, int(lineno), 0, str(function or "<module>")]
            if len(fallback_frames) < 8:
                fallback_frames.append(entry)
            if resolved != current_file:
                parts = set(resolved.parts)
                if not ({"concurrent", "futures"}.issubset(parts) or resolved.name in {"threading.py", "_base.py"}):
                    frames.append(entry)
                    return len(frames) >= 8
            return False

        try:
            frame = sys._getframe(2)
            _walk_source_stack(frame, append_frame)
            frame = None
            if not frames:
                frames = fallback_frames[:8]
            if frames:
                self._source_stacks.append([stack_id, frames])
        finally:
            frame = None

    def _end_action(
        self,
        call_id: Optional[str],
        *,
        result: Optional[dict[str, Any]] = None,
        error: Optional[BaseException] = None,
    ) -> None:
        if not call_id:
            return
        page = self._action_pages.pop(call_id, None)
        if error is not None and not isinstance(error, Exception):
            # Record the interruption without waiting for a snapshot or screenshot.
            page = None
        event: dict[str, Any] = {
            "type": "after",
            "callId": call_id,
            "endTime": time.monotonic() * 1000,
        }
        if error is None:
            event["result"] = _json_safe(result or {})
        else:
            event["error"] = {
                "name": error.__class__.__name__,
                "message": str(error),
            }
        after_snapshot = f"after@{call_id}"
        if page is not None and self._snapshots and self._capture_dom_snapshot(page, call_id, after_snapshot):
            event["afterSnapshot"] = after_snapshot
        self._action_events.append(event)
        if page is not None and self._screenshots:
            self._capture_screencast_frame(page, call_id)

    def _capture_dom_snapshot(self, page: "Page", call_id: str, snapshot_name: str) -> bool:
        try:
            result = _call(page._core.evaluate, _TRACE_DOM_SNAPSHOT_JS, None, page._default_timeout)
            payload = _decode_json_result_json(result)
        except Exception:
            return False
        if not isinstance(payload, dict):
            return False
        frame_id = page.main_frame._frame_id or page._main_frame_id_from_cdp() or page._trace_page_id
        viewport = payload.get("viewport") if isinstance(payload.get("viewport"), dict) else {}
        self._action_events.append(
            {
                "type": "frame-snapshot",
                "snapshot": {
                    "callId": call_id,
                    "snapshotName": snapshot_name,
                    "pageId": page._trace_page_id,
                    "frameId": frame_id,
                    "frameUrl": str(payload.get("url") or ""),
                    "doctype": "html",
                    "html": str(payload.get("html") or ""),
                    "viewport": {
                        "width": int(viewport.get("width") or 0),
                        "height": int(viewport.get("height") or 0),
                    },
                    "timestamp": time.monotonic() * 1000,
                    "resourceOverrides": [],
                    "isMainFrame": True,
                },
            }
        )
        return True

    def _capture_screencast_frame(self, page: "Page", call_id: str) -> bool:
        try:
            data = _call(page._core.screenshot, _json({"timeout": page._default_timeout}))
        except Exception:
            return False
        if not isinstance(data, bytes):
            try:
                data = base64.b64decode(data)
            except Exception:
                return False
        sha1 = f"{_api.hashlib.sha1(data).hexdigest()}.png"
        self._artifact_resources[sha1] = data
        width, height = _png_dimensions(data)
        self._action_events.append(
            {
                "type": "screencast-frame",
                "callId": call_id,
                "pageId": page._trace_page_id,
                "sha1": sha1,
                "width": width,
                "height": height,
                "timestamp": time.monotonic() * 1000,
            }
        )
        return True

    def _stop_collect(self) -> bytes:
        if not self._recording or self._context._browser is None:
            raise Error("tracing chunk has not been started")
        try:
            return _call(self._context._browser._core.stop_tracing, context=self._context_id)
        finally:
            self._recording = False
            self._detach_pages()
            self._action_pages.clear()
            self._group_stack.clear()

    def _write_trace_zip(self, path: str | Path, data: bytes) -> None:
        output = Path(path)
        _ensure_parent_directory(output)
        raw_cdp_name = "rustwright-cdp-trace.json"
        resources: dict[str, bytes] = {raw_cdp_name: data}
        resources.update(self._artifact_resources)
        trace_events = [
            {
                "version": 8,
                "type": "context-options",
                "origin": "library",
                "browserName": "chromium",
                "playwrightVersion": "rustwright-0.3.3",
                "options": _trace_option_payload(self._context),
                "platform": sys.platform,
                "wallTime": self._start_wall_time_ms,
                "monotonicTime": self._start_monotonic_ms,
                "sdkLanguage": "python",
                "testIdAttributeName": _TEST_ID_ATTRIBUTE,
                "contextId": self._context_id,
                "title": self._title,
            }
        ]
        trace_events.extend(self._action_events)
        network_events = []
        seen: set[tuple[Optional[str], str, Optional[int]]] = set()
        monotonic_time = self._start_monotonic_ms
        for page in _context_pages(self._context):
            sequence = self._response_log_sequences.get(page, 0)
            for response in page._network_log_values_since("response", sequence):
                if url_parse.urlparse(response.url).path == "/favicon.ico":
                    continue
                key = (response._request_id, response.url, response.status)
                if key in seen:
                    continue
                seen.add(key)
                monotonic_time += 1
                network_events.append(
                    _trace_network_entry_from_response(
                        response,
                        monotonic_time=monotonic_time,
                        resources=resources,
                    )
                )
        trace_body = "\n".join(json.dumps(event, separators=(",", ":")) for event in trace_events) + "\n"
        network_body = "\n".join(json.dumps(event, separators=(",", ":")) for event in network_events)
        if network_body:
            network_body += "\n"
        with _api.zipfile.ZipFile(output, "w", compression=_api.zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("trace.trace", trace_body)
            archive.writestr("trace.network", network_body)
            archive.writestr(
                "trace.stacks",
                json.dumps(
                    {
                        "files": self._source_files if self._sources else [],
                        "stacks": self._source_stacks if self._sources else [],
                    },
                    separators=(",", ":"),
                ),
            )
            for name, body in resources.items():
                archive.writestr(f"resources/{name}", body)


class BrowserContext:
    _disconnecting_over_cdp = False

    def __repr__(self) -> str:
        return f"<BrowserContext browser={self._browser}>"

    def __init__(
        self,
        core: Any,
        *,
        browser: Optional[Browser] = None,
        owns_browser: bool = False,
        clear_default_context_on_close: bool = False,
        options: Optional[Dict[str, Any]] = None,
    ):
        self._core = core
        self._browser = browser
        self._owns_browser = owns_browser
        self._default_context = owns_browser or core is None
        if owns_browser and browser is not None and browser._connected_over_cdp:
            self._cdp_har_lock = threading.Lock()
        self._clear_default_context_on_close = clear_default_context_on_close
        self._options = options or {}
        self._base_url = _option_value(self._options, "base_url", "baseURL") or None
        self._slow_mo_ms = browser._slow_mo_ms if browser is not None else 0.0
        self._pages: list[Page] = []
        self._owned_by_page = False
        self._popup_adoptions: dict[str, _api._Future] = {}
        self._preparing_popups: dict[str, Page] = {}
        self._network_pages = weakref.WeakValueDictionary()
        self._inventory_budget: Optional[tuple[Optional[float], float]] = None
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        self._routes: list[_RouteRegistration] = []
        self._har_routes: list[_RouteRegistration] = []
        self._websocket_routes: list[tuple[Any, Callable[..., Any]]] = []
        self._bindings: list[tuple[str, Callable[..., Any], bool, bool]] = []
        self._storage_state_origins: dict[str, dict[str, Any]] = {}
        self._record_har_path = _option_value(self._options, "record_har_path", "recordHarPath")
        self._record_har_url_filter = _option_value(
            self._options,
            "record_har_url_filter",
            "recordHarUrlFilter",
        )
        record_har_content = _option_value(self._options, "record_har_content", "recordHarContent")
        record_har_omit_content = _option_value(self._options, "record_har_omit_content", "recordHarOmitContent")
        if record_har_content is None and record_har_omit_content:
            record_har_content = "omit"
        self._record_har_content = (
            _normalize_har_content_mode(
                record_har_content,
                path=self._record_har_path,
                allow_omit=True,
                label="record_har_content",
            )
            if self._record_har_path
            else None
        )
        self._record_har_mode = (
            _normalize_har_mode(
                _option_value(self._options, "record_har_mode", "recordHarMode"),
                label="record_har_mode",
            )
            if self._record_har_path
            else None
        )
        if self._record_har_path:
            _load_feature("har")
        self._record_video_dir = _option_value(self._options, "record_video_dir", "recordVideoDir")
        record_video = self._options.get("recordVideo")
        if self._record_video_dir is None and isinstance(record_video, dict):
            self._record_video_dir = record_video.get("dir")
        if self._record_video_dir:
            self._record_video_dir = os.path.abspath(self._record_video_dir)
        self._record_video_size = _normalize_record_video_size(self._options)
        self._service_workers_policy = _normalize_service_workers_policy(self._options)
        self._persistent_browser_context_id: Optional[str] = None
        self._background_pages: dict[str, Page] = {}
        self._background_page_thread: Optional[threading.Thread] = None
        self._service_workers: dict[str, Worker] = {}
        self._emitted_service_worker_ids: set[str] = set()
        self._service_worker_thread: Optional[threading.Thread] = None
        self._web_error_bridge_handlers: dict[Page, Callable[..., Any]] = {}
        self._page_load_bridge_handlers: dict[Page, Callable[..., Any]] = {}
        self._page_close_bridge_handlers: dict[Page, Callable[..., Any]] = {}
        self._default_timeout = 30_000.0
        self._default_navigation_timeout: Optional[float] = None
        self._closed = False
        self._rustwright_sync_close_state = _SYNC_CLOSE_OPEN
        self._rustwright_sync_close_condition = threading.Condition()
        self._rustwright_sync_close_error: Optional[_CloseErrorSnapshot] = None
        self._rustwright_sync_close_owner: Optional[int] = None
        self._rustwright_sync_close_generation = 0
        self._rustwright_sync_close_outcomes: dict[int, _CloseAttemptOutcome] = {}
        self._rustwright_sync_close_waiters: dict[int, int] = {}
        self._rustwright_sync_close_page_creation_pending = 0
        self._rustwright_sync_close_page_creation_threads: dict[int, int] = {}
        self._rustwright_sync_close_har_written = not bool(self._record_har_path)
        self._rustwright_sync_close_default_context_cleaned = False
        self._rustwright_sync_close_pages_closed = False
        self._rustwright_sync_close_request_disposed = False
        self._rustwright_sync_close_cleanup_complete = False
        self._rustwright_sync_close_native_disposed = False
        self._rustwright_async_close_state = "open"
        self._rustwright_async_close_task: Any = None
        self._rustwright_async_close_har_written = not bool(self._record_har_path)
        self._rustwright_async_close_default_context_cleaned = False
        self._rustwright_async_close_pages_closed = False
        self._rustwright_async_close_cleanup_complete = False
        self._rustwright_async_close_native_disposed = False
        self._rustwright_async_close_request_disposed = False
        self._closed_reason: Optional[str] = None
        self._clock = Clock(context=self)
        self._debugger = Debugger(self)
        self.request = APIRequestContext(
            base_url=self._base_url,
            extra_http_headers=self._options.get("extra_http_headers"),
            user_agent=self._options.get("user_agent") or self._options.get("userAgent"),
            http_credentials=self._options.get("http_credentials") or self._options.get("httpCredentials"),
            ignore_https_errors=bool(_option_value(self._options, "ignore_https_errors", "ignoreHTTPSErrors")),
            proxy=_normalize_api_proxy_option(self._options.get("proxy"), method="BrowserContext.request"),
            fail_on_status_code=bool(_option_value(self._options, "fail_on_status_code", "failOnStatusCode")),
            max_redirects=_option_value(self._options, "max_redirects", "maxRedirects"),
            client_certificates=_option_value(self._options, "client_certificates", "clientCertificates"),
            browser_context=self,
        )
        self._tracing = Tracing(self)
        initial_storage_state = _option_value(self._options, "storage_state", "storageState")
        if initial_storage_state is not None:
            self.set_storage_state(initial_storage_state)
        permissions = self._options.get("permissions")
        if permissions:
            self.grant_permissions(
                list(permissions),
                origin=self._options.get("permissions_origin") or self._options.get("origin"),
            )

    def _has_binding_name(self, name: str) -> bool:
        return any(binding_name == name for binding_name, _, _, _ in self._bindings)

    def _has_page_owned_binding_name(self, name: str) -> bool:
        return any(page._has_page_owned_binding_name(name) for page in self._pages)

    def __enter__(self) -> "BrowserContext":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()

    @property
    def pages(self) -> list["Page"]:
        return list(self._pages)

    @property
    def browser(self) -> Optional[Browser]:
        return self._browser

    def _remember_persistent_context_id_from_core(self, core: Any) -> None:
        if not self._default_context or self._persistent_browser_context_id:
            return
        context_id = str(_call(getattr, core, "context_id", "") or "")
        if context_id:
            self._persistent_browser_context_id = context_id

    def _inventory_timeout(self) -> float:
        if self._inventory_budget is None:
            return self._default_timeout
        deadline, timeout = self._inventory_budget
        return 0 if deadline is None else _remaining_navigation_ms(deadline, timeout, "BrowserType.connect_over_cdp")

    def _adopt_existing_pages(self) -> None:
        if not self._default_context or self._browser is None:
            return
        if self._persistent_browser_context_id:
            cores = _call(
                self._browser._core.list_pages_for_context_id,
                self._persistent_browser_context_id,
                self._inventory_timeout(),
            )
        else:
            cores = _call(self._browser._core.list_pages, self._inventory_timeout())
        known_target_ids = {page._target_id for page in self._pages if page._target_id}
        for core in cores:
            self._inventory_timeout()
            target_id = str(getattr(core, "target_id", "") or "")
            if target_id and target_id in known_target_ids:
                continue
            try:
                self._remember_persistent_context_id_from_core(core)
                self._adopt_popup(core)
            except Error:
                _check_action_cancelled()
                if not self._browser._connected_over_cdp or not self._browser.is_connected():
                    raise
                continue
            if target_id:
                known_target_ids.add(target_id)
        self._inventory_timeout()

    def _adopt_persistent_initial_pages(self) -> None:
        self._adopt_existing_pages()

    @property
    def background_pages(self) -> list[Any]:
        if not self._default_context:
            cores = _call(self._core.list_background_pages, self._default_timeout)
        elif self._browser is not None and self._persistent_browser_context_id:
            cores = _call(
                self._browser._core.list_background_pages_for_context_id,
                self._persistent_browser_context_id,
                self._default_timeout,
            )
        elif self._browser is not None:
            cores = _call(self._browser._core.list_background_pages, self._default_timeout)
        else:
            cores = []
        for core in cores:
            self._remember_persistent_context_id_from_core(core)
            self._background_page_from_core(core)
        return list(self._background_pages.values())

    @property
    def service_workers(self) -> list[Any]:
        if self._service_workers_policy == "block":
            return []
        if not self._default_context:
            cores = _call(self._core.list_service_workers, self._default_timeout)
        elif self._browser is not None and self._persistent_browser_context_id:
            cores = _call(
                self._browser._core.list_service_workers_for_context_id,
                self._persistent_browser_context_id,
                self._default_timeout,
            )

        elif self._browser is not None:
            cores = _call(self._browser._core.list_service_workers, self._default_timeout)
        else:
            cores = []
        for core in cores:
            self._service_worker_from_core(core)
        return list(self._service_workers.values())

    def _browser_is_closing(self) -> bool:
        browser = self._browser
        return bool(
            browser is not None
            and (
                bool(getattr(browser, "_closed", False))
                or getattr(browser, "_rustwright_sync_close_state", _SYNC_CLOSE_OPEN) != _SYNC_CLOSE_OPEN
                or getattr(browser, "_rustwright_async_close_state", "open") == "closing"
            )
        )

    @property
    def tracing(self) -> Tracing:
        return self._tracing

    @property
    def clock(self) -> Clock:
        return self._clock

    @property
    def debugger(self) -> Debugger:
        return self._debugger

    def new_page(self, *, background: Optional[bool] = None) -> "Page":
        """Open a new page. Set background to True to keep the current tab selected."""
        return self._new_page(method="BrowserContext.new_page", background=background)

    def _begin_page_creation(self, *, method: str) -> None:
        if self._owned_by_page:
            raise Error("Please use browser.new_context()")
        current_thread = threading.get_ident()
        browser_condition = getattr(self._browser, "_rustwright_sync_close_condition", None)
        if browser_condition is not None:
            browser_condition.acquire()
        try:
            with self._rustwright_sync_close_condition:
                if (
                    self._closed
                    or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                    or self._rustwright_async_close_state == "closing"
                    or self._browser_is_closing()
                ):
                    raise Error("BrowserContext is closed")
                self._rustwright_sync_close_page_creation_pending += 1
                self._rustwright_sync_close_page_creation_threads[current_thread] = (
                    self._rustwright_sync_close_page_creation_threads.get(current_thread, 0) + 1
                )
        finally:
            if browser_condition is not None:
                browser_condition.release()

    def _finish_page_creation(self) -> None:
        current_thread = threading.get_ident()
        with self._rustwright_sync_close_condition:
            self._rustwright_sync_close_page_creation_pending = max(
                0,
                self._rustwright_sync_close_page_creation_pending - 1,
            )
            count = self._rustwright_sync_close_page_creation_threads.get(current_thread, 0)
            if count <= 1:
                self._rustwright_sync_close_page_creation_threads.pop(current_thread, None)
            else:
                self._rustwright_sync_close_page_creation_threads[current_thread] = count - 1
            self._rustwright_sync_close_condition.notify_all()

    def _register_page(self, page: "Page", *, method: str) -> None:
        browser_condition = getattr(self._browser, "_rustwright_sync_close_condition", None)
        if browser_condition is not None:
            browser_condition.acquire()
        try:
            with self._rustwright_sync_close_condition:
                if (
                    self._closed
                    or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                    or self._rustwright_async_close_state == "closing"
                    or self._browser_is_closing()
                ):
                    if method == "BrowserContext._adopt_popup":
                        raise TargetClosedError(_TARGET_CLOSED_MESSAGE)
                    raise Error("BrowserContext is closed")
                if method == "BrowserContext._adopt_popup" and (page.is_closed() or _owner_is_closed(page._core)):
                    raise TargetClosedError(_TARGET_CLOSED_MESSAGE)
                with _network_owners:
                    if hasattr(self, "_network_key"):
                        _bind_network(page)
                    self._pages.append(page)
                if method == "BrowserContext._adopt_popup":
                    self._preparing_popups.pop(page._target_id, None)
        finally:
            if browser_condition is not None:
                browser_condition.release()

    def _wait_for_page_creations(self) -> None:
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            while self._rustwright_sync_close_page_creation_pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    _raise_close_wait_timeout("BrowserContext.close")
                hand_over()
                self._rustwright_sync_close_condition.wait(timeout=remaining)

    def _try_begin_async_close(self) -> Optional[bool]:
        current_thread = threading.get_ident()
        with self._rustwright_sync_close_condition:
            if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING:
                if self._rustwright_sync_close_owner == current_thread:
                    return False
                return None
            if self._closed or self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return False
            for generation in tuple(self._rustwright_sync_close_outcomes):
                if not self._rustwright_sync_close_waiters.get(generation, 0):
                    self._rustwright_sync_close_outcomes.pop(generation, None)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSING
            self._rustwright_sync_close_owner = current_thread
            self._rustwright_sync_close_generation += 1
            self._rustwright_sync_close_error = None
            return True

    def _new_page(self, *, method: str, background: Optional[bool] = None) -> "Page":
        self._begin_page_creation(method=method)
        page: Optional[Page] = None
        registered = False
        try:
            options = {"background": True} if _normalize_action_boolean(background, method=method, name="background") else {}
            try:
                core = _call(self._core.new_page, **options)
            except Error as error:
                if str(error).startswith("Protocol error (Emulation.setDeviceMetricsOverride)"):
                    raise Error(f"{method}: {error}") from None
                raise
            page = Page(core, context=self)
            self._prepare_page(page)
            self._register_page(page, method=method)
            registered = True
            if self._clock._installed:
                self._clock._ensure_page(page)
            if self._needs_popup_events():
                self._ensure_page_popup_bridge(page)
            _emit_event(self._event_handlers, "page", page)
            page._core.mark_delivered()
            return page
        except BaseException:
            if page is not None:
                if registered:
                    with self._rustwright_sync_close_condition:
                        if page in self._pages:
                            self._pages.remove(page)
                try:
                    page.close()
                except BaseException:
                    pass
            raise
        finally:
            self._finish_page_creation()

    def _prepare_page(self, page: "Page") -> None:
        self._remember_persistent_context_id_from_core(page._core)
        if self._service_workers_policy == "block":
            page._block_service_workers()
        if self._default_context and self._browser is not None:
            self._install_default_context_proxy_route(page)
        self._install_client_certificate_route(page)
        for registration in self._routes:
            page._add_route_registration(registration)
        for registration in self._har_routes:
            page._add_route_registration(registration)
        for matcher, handler in self._websocket_routes:
            page._add_websocket_route(matcher, handler)
        for name, callback, needs_source, wants_handle in self._bindings:
            page._install_context_binding(
                name,
                callback,
                needs_source=needs_source,
                wants_handle=wants_handle,
            )
        for handler in self._event_handlers.get("console", []):
            page.on("console", handler)
        if self._event_handlers.get("weberror"):
            self._ensure_page_web_error_bridge(page)
        if self._event_handlers.get("pageload"):
            self._ensure_page_load_bridge(page)
        if self._event_handlers.get("pageclose"):
            self._ensure_page_close_bridge(page)
        if self._record_har_path:
            self._enable_har_recording_for_page(page)
        if self._record_video_dir:
            page._start_video_recording(self._record_video_dir, size=self._record_video_size)

    def _install_default_context_proxy_route(self, page: "Page") -> None:
        proxy = self._options.get("proxy")
        if self._options.get("_proxy_from_launch") or not isinstance(proxy, dict):
            return

        def proxy_handler(route: Route, request: Request) -> None:
            parsed = url_parse.urlparse(request.url)
            if parsed.scheme not in {"http", "https"} or _browser_proxy_bypasses(proxy, parsed):
                route.fallback()
                return
            try:
                response = route.fetch()
            except Exception:
                route.abort("failed")
                return
            route.fulfill(response=response)

        page._add_route_registration(
            _RouteRegistration("**/*", proxy_handler, base_url=page._base_url, internal=True, sees_redirect_hops=True)
        )

    def _install_client_certificate_route(self, page: "Page") -> None:
        if not _option_value(self._options, "client_certificates", "clientCertificates"):
            return

        def client_certificate_handler(route: Route, request: Request) -> None:
            parsed = url_parse.urlsplit(request.url)
            if parsed.scheme not in {"http", "https"}:
                route.fallback()
                return
            if self.request._client_certificate_for_url(request.url) is None:
                route.fallback()
                return
            try:
                response = route.fetch()
            except Exception:
                route.abort("failed")
                return
            route.fulfill(response=response)

        registration = _RouteRegistration(
            "**/*",
            client_certificate_handler,
            None,
            self._base_url,
            "internal",
            internal=True,
            sees_redirect_hops=True,
        )
        page._add_route_registration(registration)

    def _adopt_popup(self, core: Any, *, opener: Optional["Page"] = None, report: bool = True) -> "Page":
        target_id = str(getattr(core, "target_id", "") or "")
        while True:
            with self._rustwright_sync_close_condition:
                if self._closed or self._browser_is_closing():
                    raise _PopupClosedDuringSetup(_TARGET_CLOSED_MESSAGE)
                pending = self._popup_adoptions.get(target_id)
                if pending is None:
                    for existing in self._pages:
                        if target_id and existing._target_id == target_id:
                            if opener is not None:
                                existing._opener = opener
                            return existing
                    page = self._preparing_popups.get(target_id)
                    reservation = self._popup_adoptions[target_id] = _api._Future()
                    break
            if self._inventory_budget is not None and opener is None:
                raise _PopupClosedDuringSetup(_TARGET_CLOSED_MESSAGE)
            hand_over()
            pending.result()

        try:
            if page is None:
                page = Page(core, context=self, _start_event_pump=False, _preparing_network=True)
                self._preparing_popups[target_id] = page
                page._opener = opener
                self._prepare_popup(page)
            if report:
                self._tracing._attach_page(page)
                if report_network := getattr(page._core, "report_network", None):
                    _call(report_network)
                self._register_page(page, method="BrowserContext._adopt_popup")
                page._preparing_network = False
        except BaseException as exc:
            if page is not None:
                page._closed = True
            if isinstance(exc, TargetClosedError):
                exc = _PopupClosedDuringSetup(str(exc))
            reservation.set_exception(exc)
            raise exc
        else:
            if report:
                _emit_event(self._event_handlers, "page", page)
        finally:
            with self._rustwright_sync_close_condition:
                del self._popup_adoptions[target_id]
                if not reservation.done():
                    reservation.set_result(page)
            if page is not None and (page._closed or self._closed):
                self._abandon_popup(page)
        return page

    def _abandon_popup(self, page: "Page") -> None:
        with self._rustwright_sync_close_condition:
            if self._preparing_popups.get(page._target_id) is not page:
                return
            page._closed = True
            # Setup may still be starting a server or video. Its finally block will clean up.
            if page._target_id in self._popup_adoptions:
                return
            del self._preparing_popups[page._target_id]
        self._web_error_bridge_handlers.pop(page, None)
        self._page_load_bridge_handlers.pop(page, None)
        self._page_close_bridge_handlers.pop(page, None)
        self._tracing._network_handlers.pop(page, None)
        self._tracing._response_log_sequences.pop(page, None)
        page._disconnecting_over_cdp = True
        page._stop_local_resources([])
        page._finish_sync_close_success()

    @_internal_calls
    def _prepare_popup(self, page: "Page") -> None:
        page._installing_popup_listeners = True
        self._tracing._attach_page(page)
        for handler in self._event_handlers.get("console", []):
            page.on("console", handler)
        if self._event_handlers.get("weberror"):
            self._ensure_page_web_error_bridge(page)
        if self._event_handlers.get("pageload"):
            self._ensure_page_load_bridge(page)
        if self._event_handlers.get("pageclose"):
            self._ensure_page_close_bridge(page)
        if self._record_har_path:
            self._enable_har_recording_for_page(page)
        if self._record_video_dir:
            page._start_video_recording(self._record_video_dir, size=self._record_video_size)
        page._start_page_event_pump()
        self._install_client_certificate_route(page)
        for registration in self._routes:
            page._add_route_registration(registration)
        for registration in self._har_routes:
            page._add_route_registration(registration)
        for matcher, handler in self._websocket_routes:
            page._add_websocket_route(matcher, handler)
        for name, callback, needs_source, wants_handle in self._bindings:
            page._install_context_binding(
                name,
                callback,
                needs_source=needs_source,
                wants_handle=wants_handle,
            )
        if self._needs_popup_events():
            self._ensure_page_popup_bridge(page)
        page._installing_popup_listeners = False
        if (page._event_handlers.get("console") or page._event_handlers.get("pageerror")
                or self._record_video_dir or self._clock._installed or self._service_workers_policy == "block"):
            threading.Thread(target=self._start_popup_observers, args=(page,), daemon=True).start()

    def _start_popup_observers(self, page: "Page") -> None:
        try:
            video = page.video
            if video is not None:
                video._start()
            if page._event_handlers.get("console"):
                page._ensure_console_thread()
                page._set_worker_forwarding_interest(True)
                page._set_worker_event_interest(True)
                page._ensure_worker_thread()
                page._attach_existing_worker_console_propagation()
            elif page._event_handlers.get("pageerror"):
                page._ensure_page_error_thread()
            if self._clock._installed:
                self._clock._ensure_page(page)
            if self._service_workers_policy == "block":
                page._block_service_workers()
        except Error as error:
            if not page.is_closed():
                _emit_event(self._event_handlers, "_popup_error", error)

    def _needs_popup_events(self) -> bool:
        return bool(
            self._record_har_path or self._tracing._started or self._bindings
            or self._clock._installed or self._record_video_dir or self._service_workers_policy == "block"
            or self.request._http_credentials or "username" in (self._options.get("proxy") or {})
            or self._routes or self._har_routes or self._websocket_routes
            or any(self._event_handlers.get(event) for event in ("page", "dialog", "console", "weberror"))
            or (hasattr(self, "_network_emitter") and self._network_emitter.listening())
        )

    def _dialog_handlers(self) -> list[Callable[..., Any]]:
        with self._rustwright_sync_close_condition:
            handlers = list(self._event_handlers.get("dialog", ()))
            for handler in handlers:
                if getattr(handler, "_rustwright_once", False):
                    self.remove_listener("dialog", handler)
            return handlers

    def _ensure_page_popup_bridge(self, page: "Page") -> None:
        # The popup descriptor adopts the page before dispatching the event.
        page._ensure_popup_thread()

    def _ensure_page_web_error_bridge(self, page: "Page") -> None:
        if page in self._web_error_bridge_handlers:
            return

        def page_error_handler(error: Error) -> None:
            _emit_event(self._event_handlers, "weberror", WebError(error, page))

        self._web_error_bridge_handlers[page] = page_error_handler
        page.on("pageerror", page_error_handler)

    def _ensure_page_load_bridge(self, page: "Page") -> None:
        if page in self._page_load_bridge_handlers:
            return

        def page_load_handler(loaded_page: "Page") -> None:
            loaded_page._dispatch_context_pageload_if_pending()

        self._page_load_bridge_handlers[page] = page_load_handler
        page.on("load", page_load_handler)

    def _ensure_page_close_bridge(self, page: "Page") -> None:
        if page in self._page_close_bridge_handlers:
            return

        def page_close_handler(closed_page: "Page") -> None:
            _emit_event(self._event_handlers, "pageclose", closed_page)
            self._page_close_bridge_handlers.pop(closed_page, None)
            self._page_load_bridge_handlers.pop(closed_page, None)

        self._page_close_bridge_handlers[page] = page_close_handler
        page.on("close", page_close_handler)

    def _remove_page_event_bridges(self, event: str) -> None:
        if event == "pageload":
            handlers = self._page_load_bridge_handlers
            page_event = "load"
        elif event == "pageclose":
            handlers = self._page_close_bridge_handlers
            page_event = "close"
        else:
            return
        for page, handler in list(handlers.items()):
            page.remove_listener(page_event, handler)
        handlers.clear()

    def _release_memory_buffers(self) -> None:
        if hasattr(self, "_network_emitter"):
            self._network_emitter.close()
        self._pages.clear()
        for page in list(self._preparing_popups.values()):
            self._abandon_popup(page)
        self._background_pages.clear()
        self._service_workers.clear()
        self._emitted_service_worker_ids.clear()
        self._web_error_bridge_handlers.clear()
        self._page_load_bridge_handlers.clear()
        self._page_close_bridge_handlers.clear()
        self._routes.clear()
        self._har_routes.clear()
        self._websocket_routes.clear()
        self._bindings.clear()
        self._storage_state_origins.clear()

    def _begin_close(self) -> bool:
        current_thread = threading.get_ident()
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            while self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING:
                if self._rustwright_sync_close_owner == current_thread:
                    return False
                waited_generation = self._rustwright_sync_close_generation
                self._rustwright_sync_close_waiters[waited_generation] = (
                    self._rustwright_sync_close_waiters.get(waited_generation, 0) + 1
                )
                try:
                    while waited_generation not in self._rustwright_sync_close_outcomes:
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            _raise_close_wait_timeout("BrowserContext.close")
                        hand_over()
                        self._rustwright_sync_close_condition.wait(timeout=remaining)
                    outcome = self._rustwright_sync_close_outcomes[waited_generation]
                finally:
                    waiter_count = self._rustwright_sync_close_waiters.get(waited_generation, 0)
                    if waiter_count <= 1:
                        self._rustwright_sync_close_waiters.pop(waited_generation, None)
                    else:
                        self._rustwright_sync_close_waiters[waited_generation] = waiter_count - 1
                if outcome.error is not None:
                    _raise_close_error(outcome.error)
                return False
            if self._closed or self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return False
            if self._rustwright_sync_close_page_creation_threads.get(current_thread, 0):
                return False
            for generation in tuple(self._rustwright_sync_close_outcomes):
                if not self._rustwright_sync_close_waiters.get(generation, 0):
                    self._rustwright_sync_close_outcomes.pop(generation, None)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSING
            self._rustwright_sync_close_owner = current_thread
            self._rustwright_sync_close_generation += 1
            self._rustwright_sync_close_error = None
            return True

    def _finish_close_success(self) -> None:
        with self._rustwright_sync_close_condition:
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(generation)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_error = None
            self._rustwright_sync_close_condition.notify_all()

    def _finish_close_failure(self, error: BaseException) -> None:
        with self._rustwright_sync_close_condition:
            snapshot = _CloseErrorSnapshot.from_exception(error)
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(generation, snapshot)
            terminal = (
                self._closed
                and self._rustwright_sync_close_native_disposed
                and _is_context_cleanup_complete(self)
            )
            if terminal:
                self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED
            else:
                self._closed = False
                self._rustwright_sync_close_state = _SYNC_CLOSE_OPEN
            self._rustwright_sync_close_error = snapshot
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_condition.notify_all()

    def _set_page_close_reason(self, reason: str) -> None:
        # Closing the opener can end another page before its own close starts.
        for page in [*_context_pages(self), *self._background_pages.values()]:
            with page._rustwright_sync_close_condition:
                if page._rustwright_sync_close_state == _SYNC_CLOSE_OPEN and page._rustwright_async_close_state == "open":
                    page._closed_reason = reason

    def _close_impl(self, *, normalized_reason: Optional[str], for_browser_close: bool) -> None:
        self._closed_reason = normalized_reason
        if normalized_reason and not for_browser_close:
            self._set_page_close_reason(normalized_reason)
        self.request._abort_requests(normalized_reason)
        self._wait_for_page_creations()
        if not self._rustwright_sync_close_har_written:
            if self._record_har_path:
                _write_har(
                    self._record_har_path,
                    list(self._pages),
                    self._record_har_url_filter,
                    content_mode=self._record_har_content,
                    har_mode=self._record_har_mode,
                )
            self._rustwright_sync_close_har_written = True
            _update_sync_cleanup_complete(self)
        if not self._rustwright_sync_close_default_context_cleaned:
            if not for_browser_close or self._owns_browser:
                self._cleanup_default_context_state()
            self._rustwright_sync_close_default_context_cleaned = True
            _update_sync_cleanup_complete(self)
        if not for_browser_close:
            self._closed = True
        if not self._rustwright_sync_close_pages_closed:
            for page in list(self._pages):
                try:
                    page.close(reason=normalized_reason)
                except Error as exc:
                    if not _is_ignorable_close_error(exc):
                        raise
            self._pages.clear()
            self._rustwright_sync_close_pages_closed = True
            _update_sync_cleanup_complete(self)
        if not self._rustwright_sync_close_request_disposed:
            self.request.dispose()
            self._rustwright_sync_close_request_disposed = True
            _update_sync_cleanup_complete(self)

        if self._core is None:
            self._rustwright_sync_close_native_disposed = True
        elif not self._rustwright_sync_close_native_disposed:
            try:
                _call(self._core.close)
            except Error as exc:
                if not _is_ignorable_close_error(exc):
                    raise
            self._rustwright_sync_close_native_disposed = True

        self._closed = True
        if self._owns_browser and not for_browser_close and self._browser is not None:
            self._browser.close()
        if self._browser is not None and self in self._browser._contexts:
            self._browser._contexts.remove(self)
        _emit_event(self._event_handlers, "close", self)
        self._release_memory_buffers()

    @_internal_calls
    def _export_cdp_hars(self) -> None:
        with self._cdp_har_lock:
            if self._browser is None or not self._browser.is_connected():
                return
            if not self._rustwright_sync_close_har_written:
                _write_har(
                    self._record_har_path, self.pages, self._record_har_url_filter,
                    content_mode=self._record_har_content, har_mode=self._record_har_mode,
                )
                self._rustwright_sync_close_har_written = self._rustwright_async_close_har_written = True
            for page in self.pages:
                while page._har_recordings:
                    path, url_filter, content_mode, har_mode = page._har_recordings[0]
                    _write_har(path, [page], url_filter, content_mode=content_mode, har_mode=har_mode)
                    del page._har_recordings[:1]

    def _close_on_disconnect(self, errors: list[BaseException]) -> None:
        if not self._begin_close():
            return
        for page in list(self._pages):
            _cdp_cleanup(errors, page._close_on_disconnect, errors)
        _cdp_cleanup(errors, self.request.dispose)
        self._closed = True
        if self._browser is not None and self in self._browser._contexts:
            self._browser._contexts.remove(self)
        _cdp_cleanup(errors, _emit_event, self._event_handlers, "close", self, isolate_exceptions=True)
        _cdp_cleanup(errors, self._release_memory_buffers)
        self._finish_close_success()

    def close(self, *, reason: Optional[str] = None) -> None:
        with self._rustwright_sync_close_condition:
            if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return
        normalized_reason = None
        if reason is not None:
            normalized_reason = _normalize_string_option(reason, method="BrowserContext.close", name="reason")
        if self._owns_browser and self._browser is not None and self._browser._connected_over_cdp:
            with self._rustwright_sync_close_condition:
                if self._rustwright_sync_close_page_creation_threads.get(threading.get_ident(), 0):
                    return
            normalized_reason = _abort_owned_requests(self, normalized_reason)
            self._export_cdp_hars()
            self._browser.close(reason=normalized_reason)
            return
        if not self._begin_close():
            return
        try:
            self._close_impl(normalized_reason=normalized_reason, for_browser_close=False)
        except BaseException as exc:
            self._finish_close_failure(exc)
            raise
        else:
            self._finish_close_success()

    @_internal_calls
    def _cleanup_default_context_state(self) -> None:
        if not self._clear_default_context_on_close:
            return
        origins = set(self._storage_state_origins)
        for page in list(self._pages):
            try:
                page.evaluate(
                    """async () => {
                    if (navigator.serviceWorker) {
                        const registrations = await navigator.serviceWorker.getRegistrations();
                        await Promise.all(registrations.map(registration => registration.unregister()));
                    }
                    try { localStorage.clear(); } catch (error) {}
                    try { sessionStorage.clear(); } catch (error) {}
                    }"""
                )
            except Exception:
                pass
            try:
                origin = page.evaluate("location.origin")
            except Exception:
                continue
            if isinstance(origin, str) and origin not in {"", "null"}:
                origins.add(origin)
        for origin in sorted(origins):
            try:
                self._send_default_context_browser_command(
                    "Storage.clearDataForOrigin",
                    {"origin": origin, "storageTypes": "all"},
                )
            except Error:
                pass
        for method in ("Storage.clearCookies", "Browser.resetPermissions"):
            try:
                self._send_default_context_browser_command(method)
            except Error:
                pass

    @_internal_calls
    def _close_for_browser_close(self, *, reason: Optional[str] = None) -> None:
        with self._rustwright_sync_close_condition:
            if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return
        if not self._begin_close():
            return
        try:
            self._close_impl(normalized_reason=reason, for_browser_close=True)
        except BaseException as exc:
            self._finish_close_failure(exc)
            raise
        else:
            self._finish_close_success()

    def _enable_har_recording_for_page(self, page: "Page") -> None:
        page.on("request", lambda _: None)
        page.on("response", lambda _: None)

    def is_closed(self) -> bool:
        return self._closed

    def set_default_timeout(self, timeout: _Milliseconds) -> None:
        self._default_timeout = _to_milliseconds(timeout)
        for page in _context_pages(self):
            page.set_default_timeout(timeout)

    def set_default_navigation_timeout(self, timeout: _Milliseconds) -> None:
        self._default_navigation_timeout = _to_milliseconds(timeout)
        for page in _context_pages(self):
            page.set_default_navigation_timeout(timeout)

    def add_init_script(self, script: Optional[str] = None, *, path: Optional[str] = None) -> None:
        source = _read_script(script=script, path=path, missing_message="Either path or script parameter must be specified")
        _call(self._cookie_context().add_init_script, source, self._default_timeout)

    def expose_function(self, name: str, callback: Callable[..., Any]) -> None:
        binding_name = _normalize_string_option(name, method="BrowserContext.expose_function", name="name")
        if self._has_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered')
        if self._has_page_owned_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered in one of the pages')
        self._bindings.append((binding_name, callback, False, False))
        for page in self._pages:
            page._install_context_binding(
                binding_name,
                callback,
                needs_source=False,
                wants_handle=False,
            )
            self._ensure_page_popup_bridge(page)

    def expose_binding(self, name: str, callback: Callable[..., Any], *, handle: Optional[bool] = None) -> None:
        binding_name = _normalize_string_option(name, method="BrowserContext.expose_binding", name="name")
        if self._has_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered')
        if self._has_page_owned_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered in one of the pages')
        wants_handle = (
            False
            if handle is None
            else _normalize_boolean_option(handle, method="BrowserContext.expose_binding", name="needs_handle")
        )
        self._bindings.append((binding_name, callback, True, wants_handle))
        for page in self._pages:
            page._install_context_binding(
                binding_name,
                callback,
                needs_source=True,
                wants_handle=wants_handle,
            )
            self._ensure_page_popup_bridge(page)

    def set_extra_http_headers(self, headers: Dict[str, str]) -> None:
        normalized = _normalize_set_extra_http_headers(
            headers,
            method="BrowserContext.set_extra_http_headers",
        )
        _call(self._cookie_context().set_extra_http_headers, normalized, self._default_timeout)
        self.request._extra_http_headers = dict(normalized)

    def grant_permissions(self, permissions: list[str], *, origin: Optional[str] = None) -> None:
        normalized_permissions = _normalize_permissions_option(
            permissions,
            method="BrowserContext.grant_permissions",
        )
        if origin is not None:
            origin = _normalize_string_option(
                origin,
                method="BrowserContext.grant_permissions",
                name="origin",
            )
        _call_with_method_prefix(
            "BrowserContext.grant_permissions", self._cookie_context().grant_permissions,
            json_module_dumps(normalized_permissions), _url_origin(origin) if origin and origin != "*" else None, 30_000.0,
        )

    def clear_permissions(self) -> None:
        _call(self._cookie_context().clear_permissions, 30_000.0)

    def set_geolocation(self, geolocation: Optional[Dict[str, Any]] = None) -> None:
        if geolocation is not None:
            geolocation = _normalize_geolocation_option(geolocation, method="BrowserContext.set_geolocation")
        _call(self._cookie_context().set_geolocation, json_module_dumps(geolocation), self._default_timeout)

    def set_offline(self, offline: bool) -> None:
        offline = _normalize_boolean_option(offline, method="BrowserContext.set_offline", name="offline")
        _call(self._cookie_context().set_offline, offline, self._default_timeout)

    def route(
        self,
        url: Any,
        handler: Callable[..., Any],
        *,
        times: Optional[int] = None,
    ) -> None:
        _validate_url_glob(self._base_url, url, method="BrowserContext.route")
        registration = _RouteRegistration(url, handler, _normalize_route_times(times), self._base_url, "context")
        self._routes.append(registration)
        for page in self._pages:
            page._add_route_registration(registration)
            self._ensure_page_popup_bridge(page)

    def route_from_har(
        self,
        har: str | Path,
        *,
        url: Any = None,
        not_found: Optional[str] = None,
        update: Optional[bool] = None,
        update_content: Optional[str] = None,
        update_mode: Optional[str] = None,
    ) -> None:
        route_url = "**/*" if url is None else url
        _validate_url_glob(self._base_url, route_url, method="BrowserContext.route_from_har")
        update_enabled = bool(update)
        if update_enabled:
            har_path = str(har)
            content_mode = _normalize_har_content_mode(
                update_content,
                path=har_path,
                allow_omit=True,
                label="BrowserContext.route_from_har: options.content",
            )
            har_mode = _normalize_har_mode(
                update_mode,
                label="BrowserContext.route_from_har: options.mode",
            )
            _load_feature("har")
            with self._rustwright_sync_close_condition:
                if (
                    self._closed
                    or self._rustwright_sync_close_state != _SYNC_CLOSE_OPEN
                    or self._rustwright_async_close_state != "open"
                ):
                    return
                self._record_har_path = har_path
                self._record_har_url_filter = route_url
                self._record_har_content = content_mode
                self._record_har_mode = har_mode
                self._rustwright_sync_close_har_written = False
                self._rustwright_async_close_har_written = False
            for page in self._pages:
                self._enable_har_recording_for_page(page)
                self._ensure_page_popup_bridge(page)
            return
        handler = _make_har_route_handler(
            har,
            not_found=not_found,
            update=update_enabled,
            method="BrowserContext.route_from_har",
        )
        registration = _RouteRegistration(
            route_url, handler, None, self._base_url, "context", sees_redirect_hops=True
        )
        self._har_routes.append(registration)
        for page in self._pages:
            page._add_route_registration(registration)
            self._ensure_page_popup_bridge(page)

    def unroute(self, url: Any, handler: Optional[Callable[..., Any]] = None) -> None:
        removed: list[_RouteRegistration] = []
        kept_routes = []
        for registration in self._routes:
            if registration.matcher == url and (handler is None or registration.handler == handler):
                removed.append(registration)
            else:
                kept_routes.append(registration)
        self._routes = kept_routes
        kept_har_routes = []
        for registration in self._har_routes:
            if registration.matcher == url and (handler is None or registration.handler == handler):
                removed.append(registration)
            else:
                kept_har_routes.append(registration)
        self._har_routes = kept_har_routes
        for page in self._pages:
            page._remove_route_registrations(removed)
        _raise_first_route_handler_error("BrowserContext.unroute", removed)

    def unroute_all(self, *, behavior: Optional[str] = None) -> None:
        removed = [*self._routes, *self._har_routes]
        self._routes.clear()
        self._har_routes.clear()
        for page in self._pages:
            page._remove_route_registrations(removed, behavior=behavior)
        _raise_first_route_handler_error("BrowserContext.unroute_all", removed)

    def _cookie_context(self) -> Any:
        if self._closed:
            raise TargetClosedError(_TARGET_CLOSED_MESSAGE)
        if self._core is not None:
            return self._core
        if self._browser is None:
            raise TargetClosedError(_TARGET_CLOSED_MESSAGE)
        return self._browser._core.default_context()

    def cookies(self, urls: Any = None) -> list[dict[str, Any]]:
        requested_urls = _normalize_cookie_urls(urls)
        return json.loads(_call(self._cookie_context().cookies, 30_000.0, requested_urls))

    def add_cookies(self, cookies: list[dict[str, Any]]) -> None:
        method = "BrowserContext.add_cookies"
        normalized = _normalize_add_cookies_payload(cookies, method=method)
        _call_with_method_prefix(method, self._cookie_context().add_cookies, json.dumps(normalized), 30_000.0)

    def clear_cookies(self, *, name: Any = None, domain: Any = None, path: Any = None) -> None:
        core = self._cookie_context()
        if name is None and domain is None and path is None:
            _call(core.clear_cookies, 30_000.0)
            return
        matching = [
            cookie for cookie in json.loads(_call(core.cookies_for_clear))
            if _cookie_matches_clear_filters(cookie, name=name, domain=domain, path=path)
        ]
        if matching:
            _call(core.add_cookies, json.dumps(matching), 30_000.0)

    def _send_default_context_browser_command(
        self,
        method: str,
        params: Optional[dict[str, Any]] = None,
    ) -> dict[str, Any]:
        if self._browser is None:
            return {}
        return self._browser._browser_command(method, params)

    def storage_state(
        self,
        *,
        path: Optional[Union[str, Path]] = None,
        indexed_db: Optional[bool] = None,
        opfs: Optional[bool] = None,
    ) -> dict[str, Any]:
        for key, value in (("indexed_db", indexed_db), ("opfs", opfs)):
            if value is not None:
                _normalize_boolean_option(value, method="BrowserContext.storage_state", name=key)
        cookies = self.cookies()
        origins_by_name: dict[str, dict[str, Any]] = {}
        for page in list(self._pages):
            try:
                origin = page.evaluate("location.origin")
                if not isinstance(origin, str) or origin in {"null", ""}:
                    continue
                local_storage = page.evaluate(
                    """() => Array.from({ length: localStorage.length }, (_, index) => {
                    const name = localStorage.key(index);
                    return { name, value: localStorage.getItem(name) };
                    }).filter(item => item.name != null)"""
                )
            except Error:
                continue
            origin_payload: dict[str, Any] = {
                "localStorage": [
                    {"name": str(item.get("name")), "value": "" if item.get("value") is None else str(item.get("value"))}
                    for item in local_storage
                    if isinstance(item, dict)
                ]
            }
            if indexed_db:
                try:
                    origin_payload["indexedDB"] = _evaluate_value(
                        page, None, _rustwright._INDEXED_DB_SNAPSHOT, None, "BrowserContext.storage_state",
                        kind="engine_read", timeout=page._default_timeout,
                    ) or []
                except Error:
                    origin_payload["indexedDB"] = []
            if opfs:
                origin_payload["opfs"] = _evaluate_value(
                    page, None, _OPFS_SNAPSHOT_SCRIPT, None, "BrowserContext.storage_state", kind="engine_read",
                    timeout=page._default_timeout,
                )
            origins_by_name[origin] = origin_payload
        origins = [{"origin": origin, **payload} for origin, payload in sorted(origins_by_name.items())]
        return _write_storage_state({"cookies": cookies, "origins": origins}, path)

    def set_storage_state(self, storage_state: Union[dict[str, Any], str, Path]) -> None:
        method = "BrowserContext.set_storage_state"
        if storage_state is None:
            return
        if isinstance(storage_state, (bytes, bytearray, list, tuple)):
            return
        if isinstance(storage_state, (str, Path)):
            storage_state = _normalize_storage_state_payload(storage_state, method=method)
        elif isinstance(storage_state, dict):
            storage_state = _normalize_storage_state_payload(storage_state, method=method, read_path=False)
        else:
            raise Error(f"{method}: storage_state: expected object, got {_playwright_type_name(storage_state)}")
        cookies = storage_state.get("cookies")
        if isinstance(cookies, list):
            self.add_cookies(cookies)
        for origin_state in storage_state.get("origins") or []:
            if not isinstance(origin_state, dict):
                continue
            origin = origin_state.get("origin")
            if not isinstance(origin, str):
                continue
            local_storage = origin_state.get("localStorage")
            indexed_db = origin_state.get("indexedDB")
            payload: dict[str, Any] = {}
            if isinstance(local_storage, list):
                payload["localStorage"] = [
                    {"name": str(item.get("name")), "value": "" if item.get("value") is None else str(item.get("value"))}
                    for item in local_storage
                    if isinstance(item, dict) and item.get("name") is not None
                ]
            if isinstance(indexed_db, list):
                payload["indexedDB"] = indexed_db
            if payload:
                self._storage_state_origins[origin] = payload
        for page in self._pages:
            self._apply_storage_state_to_page(page)

    def _apply_storage_state_to_page(self, page: "Page") -> None:
        if not self._storage_state_origins:
            return
        try:
            origin = page.evaluate("location.origin")
        except Error:
            return
        payload = self._storage_state_origins.get(str(origin))
        if not payload:
            return
        items = payload.get("localStorage") or []
        if items:
            try:
                page.evaluate(
                    """(items) => {
                    for (const item of items) localStorage.setItem(String(item.name), String(item.value));
                    }""",
                    items,
                )
            except Error:
                return
        indexed_db_payload = payload.get("indexedDB")
        if isinstance(indexed_db_payload, list):
            try:
                _evaluate_value(
                    page, None, _rustwright._INDEXED_DB_RESTORE, indexed_db_payload, "BrowserContext.set_storage_state",
                    kind="engine_write", timeout=page._default_timeout,
                )
            except Error:
                return

    def expect_page(self, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> _LocalEventContextManager:
        return _LocalEventContextManager(self, "page", predicate, timeout)

    def _background_page_event_waiter(self) -> Any:
        if not self._default_context:
            return self._core.background_page_event_waiter(self._default_timeout)
        if self._browser is None:
            raise Error("background page events require an attached browser context")
        if self._persistent_browser_context_id:
            return self._browser._core.background_page_event_waiter_for_context_id(
                self._persistent_browser_context_id,
                self._default_timeout,
            )
        return self._browser._core.background_page_event_waiter(self._default_timeout)

    def _background_page_from_core(self, core: Any) -> "Page":
        target_id = str(getattr(core, "target_id", "") or "")
        existing = self._background_pages.get(target_id)
        if existing is not None:
            return existing
        self._remember_persistent_context_id_from_core(core)
        page = Page(core, context=self)
        if target_id:
            self._background_pages[target_id] = page
        return page

    def _wait_for_background_page_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
    ) -> "Page":
        return _wait_for_descriptor_event(
            self,
            "backgroundpage",
            matcher,
            timeout=timeout,
            waiter=waiter,
        )

    def _service_worker_event_waiter(self) -> Any:
        if not self._default_context:
            return self._core.service_worker_event_waiter(self._default_timeout)
        if self._browser is None:
            raise Error("service worker events require an attached browser context")
        if self._persistent_browser_context_id:
            return self._browser._core.service_worker_event_waiter_for_context_id(
                self._persistent_browser_context_id,
                self._default_timeout,
            )
        return self._browser._core.service_worker_event_waiter(self._default_timeout)

    def _service_worker_from_core(self, core: Any) -> "Worker":
        target_id = str(getattr(core, "target_id", "") or "")
        existing = self._service_workers.get(target_id)
        if existing is not None:
            return existing
        worker = Worker(core=core, page=None)
        if target_id:
            self._service_workers[target_id] = worker
        return worker

    def _wait_for_service_worker_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
    ) -> "Worker":
        return _wait_for_descriptor_event(
            self,
            "serviceworker",
            matcher,
            timeout=timeout,
            waiter=waiter,
        )

    def _emit_service_worker_event(self, worker: "Worker") -> bool:
        key = worker._target_id or worker.url
        if key and key in self._emitted_service_worker_ids:
            return False
        if key:
            self._emitted_service_worker_ids.add(key)
        _emit_event(self._event_handlers, "serviceworker", worker)
        return True

    def wait_for_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> Any:
        with self.expect_event(event, predicate, timeout=timeout) as event_info:
            pass
        return event_info.value

    def expect_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _LocalEventContextManager:
        if event in _NETWORK_EVENTS:
            return _NetworkWait(self, event, predicate, timeout)
        if event in {
            "page",
            "close",
            "dialog",
            "weberror",
            "pageload",
            "pageclose",
        }:
            return _LocalEventContextManager(self, event, predicate, timeout)
        if event == "backgroundpage":
            return _event_context_manager(self, "backgroundpage", predicate, timeout)
        if event == "serviceworker":
            return _event_context_manager(self, "serviceworker", predicate, timeout)
        if event == "console":
            return self.expect_console_message(predicate, timeout=timeout)
        return _LocalEventContextManager(self, event, predicate, timeout)

    def expect_console_message(
        self,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> "_ContextConsoleEventContextManager":
        return _ContextConsoleEventContextManager(self, predicate, timeout)

    def _cdp_target(self, page: Union["Page", "Frame"]) -> tuple["Page", Optional[str]]:
        if isinstance(page, Page):
            return page, None
        if not isinstance(page, Frame):
            raise Error("BrowserContext.new_cdp_session: page: expected Page or Frame")
        if page._detached or (not page._is_main and not page._frame_id):
            raise Error("BrowserContext.new_cdp_session: Frame was detached or has no frame id")
        return page._page, None if page._is_main else page._frame_id

    def new_cdp_session(self, page: Union["Page", "Frame"]) -> CDPSession:
        target, frame = self._cdp_target(page)
        core = _call_with_method_prefix("BrowserContext.new_cdp_session", target._core.new_cdp_session, frame)
        return CDPSession(core, owner_page=target)

    def route_web_socket(self, url: Any, handler: Callable[..., Any]) -> None:
        _validate_url_glob(self._base_url, url, method="BrowserContext.route_web_socket", web_socket=True)
        self._websocket_routes.append((url, handler))
        for page in self._pages:
            page._add_websocket_route(url, handler)
            self._ensure_page_popup_bridge(page)

    def on(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            return _listen_network(self, event, f)
        self.remove_listener(event, f)
        self._event_handlers.setdefault(event, []).append(f)
        if self._closed or self._disconnecting_over_cdp:
            return
        pages = _context_pages(self)
        if event == "console":
            for page in pages:
                page.on(event, f)
        if event == "pageload":
            for page in pages:
                self._ensure_page_load_bridge(page)
        if event == "pageclose":
            for page in pages:
                self._ensure_page_close_bridge(page)
        if event in {"page", "dialog", "console", "weberror"}:
            for page in pages:
                self._ensure_page_popup_bridge(page)
        if event == "dialog":
            self._cookie_context().set_dialog_interest(len(self._event_handlers["dialog"]))
        if event == "weberror":
            for page in pages:
                self._ensure_page_web_error_bridge(page)
        if event == "backgroundpage":
            self._ensure_background_page_thread()
        if event == "serviceworker" and self._service_workers_policy != "block":
            self._ensure_service_worker_thread()

    def once(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            return _listen_network(self, event, f, once=True)
        _register_once_listener(self, event, f)

    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            if hasattr(self, "_network_emitter"):
                self._network_emitter.remove(event, f)
            return
        before = len(self._event_handlers.get(event, ()))
        removed = _remove_listener_from_handlers(self, event, f, self._event_handlers)
        if self._closed or self._disconnecting_over_cdp:
            return
        if event == "dialog" and before != len(self._event_handlers[event]):
            self._cookie_context().set_dialog_interest(len(self._event_handlers[event]))
        if event == "console":
            for page in _context_pages(self):
                page.remove_listener(event, removed)
                if removed is not f:
                    page.remove_listener(event, f)
        handlers = self._event_handlers.get(event, [])
        if event in {"pageload", "pageclose"} and not handlers:
            self._remove_page_event_bridges(event)

    def _ensure_background_page_thread(self) -> None:
        existing = self._background_page_thread
        if existing is not None and existing.is_alive():
            return
        thread = threading.Thread(
            target=self._background_page_loop,
            args=(self._background_page_event_waiter(),),
            daemon=True,
            name="rustwright-context-backgroundpage-listener",
        )
        self._background_page_thread = thread
        thread.start()

    def _background_page_loop(self, waiter: Any) -> None:
        _listen_for_targets(self, "backgroundpage", waiter, self._wait_for_background_page_event)

    def _ensure_service_worker_thread(self) -> None:
        existing = self._service_worker_thread
        if existing is not None and existing.is_alive():
            return
        thread = threading.Thread(
            target=self._service_worker_loop,
            args=(self._service_worker_event_waiter(),),
            daemon=True,
            name="rustwright-context-serviceworker-listener",
        )
        self._service_worker_thread = thread
        thread.start()

    def _service_worker_loop(self, waiter: Any) -> None:
        _listen_for_targets(self, "serviceworker", waiter, self._wait_for_service_worker_event)


class _LocatorGetters:
    def _get_by(self, selector: str) -> "Locator":
        # A getter on an existing frame needs no attachment probe.
        if isinstance(self, Frame):
            return Locator(self, selector)
        return self.locator(selector)

    def get_by_text(self, text: Any, *, exact: bool = False) -> "Locator":
        return self._get_by(_build_selector("text", value=_text_matcher(text), exact=exact))

    def get_by_label(self, text: Any, *, exact: bool = False) -> "Locator":
        return self._get_by(_build_selector("label", value=_text_matcher(text), exact=exact))

    def get_by_test_id(self, test_id: Any) -> "Locator":
        return self._get_by(_build_selector("test_id", value=_attribute_text_matcher(test_id), attribute=_TEST_ID_ATTRIBUTE))

    def get_by_placeholder(self, text: Any, *, exact: bool = False) -> "Locator":
        return self._get_by(_build_selector("placeholder", value=_attribute_text_matcher(text), exact=exact))

    def get_by_alt_text(self, text: Any, *, exact: bool = False) -> "Locator":
        return self._get_by(_build_selector("alt_text", value=_attribute_text_matcher(text), exact=exact))

    def get_by_title(self, text: Any, *, exact: bool = False) -> "Locator":
        return self._get_by(_build_selector("title", value=_attribute_text_matcher(text), exact=exact))

    def get_by_role(
        self,
        role: str,
        *,
        checked: Optional[bool] = None,
        disabled: Optional[bool] = None,
        expanded: Optional[bool] = None,
        include_hidden: Optional[bool] = None,
        level: Optional[int] = None,
        name: Any = None,
        pressed: Optional[bool] = None,
        selected: Optional[bool] = None,
        exact: Optional[bool] = None,
        description: Any = None,
    ) -> "Locator":
        if isinstance(level, float) and not math.isfinite(level):
            level = json.dumps(level)
        return self._get_by(_build_selector(
            "role", value=str(role), checked=checked, disabled=disabled, expanded=expanded,
            include_hidden=include_hidden, level=level, pressed=pressed, selected=selected,
            name=None if name is None else _attribute_text_matcher(name),
            description=None if description is None else _attribute_text_matcher(description),
            exact=bool(exact),
        ))


class Frame(_LocatorGetters, _EventEmitter):
    def __repr__(self) -> str:
        url = self._url
        if self._is_main:
            url = self._page._cached_url() or self._page._last_url
        elif self._frame_id and not self._detached:
            url = self._page._cached_url(self._frame_id) or url
        return f"<Frame name={self._name} url={url!r}>"

    def __init__(
        self,
        page: "Page",
        *,
        path: tuple[str, ...] = (),
        name: str = "",
        url: str = "",
        is_main: bool = False,
        frame_id: Optional[str] = None,
        detached: bool = False,
    ):
        self._page = page
        self._path = path
        self._name = name
        self._url = url
        self._is_main = is_main
        self._frame_id = frame_id
        self._detached = detached
        # The parent of this frame when the page listed the frame last. A
        # detached frame keeps it.
        self._bound_parent: Optional["Frame"] = None
        self._child_frame_cache: list["Frame"] = []

    @property
    def _locator_path(self) -> tuple[str, ...]:
        if self._detached:
            raise Error("Frame was detached")
        if self._is_main or self._path:
            return self._path
        # An attachment event can precede enumeration of the frame's owner.
        if self._frame_id:
            for frame in self._page.frames:
                if frame._frame_id == self._frame_id and frame._path and not frame._detached:
                    self._path = frame._path
                    self._bound_parent = frame._bound_parent
                    return self._path
        self._mark_detached()
        raise Error("Frame was detached")

    def _same_live_frame(self, other: "Frame") -> bool:
        return self is other or (
            self._page is other._page and not self._detached and not other._detached
            and self._frame_id is not None and self._frame_id == other._frame_id
        )

    def _remember_child_frame(self, frame: "Frame") -> None:
        frame._bound_parent = self
        if all(existing is not frame for existing in self._child_frame_cache):
            self._child_frame_cache.append(frame)

    def _mark_detached(self) -> None:
        if self._detached:
            return
        self._detached = True
        for child in list(self._child_frame_cache):
            child._mark_detached()

    @property
    def name(self) -> str:
        return self._name

    @property
    def url(self) -> str:
        if self._is_main:
            return self._page.url
        if self._detached:
            return self._url
        if self._frame_id:
            entry = self._page._cdp_frame_entry_for_id(self._frame_id)
            if entry is not None:
                self._url = str(entry.get("url") or self._url)
                return self._url
        if not self._path:
            try:
                self._url = str(self.evaluate("() => location.href"))
            except Error:
                pass
            return self._url
        if self._url:
            parsed = url_parse.urlsplit(self._url)
            if parsed.scheme and parsed.netloc and _url_origin(self._url) != _url_origin(self._page.url):
                if self._frame_id:
                    entry = self._page._cdp_frame_entry_for_id(self._frame_id)
                    if entry is not None:
                        self._url = str(entry.get("url") or self._url)
                return self._url
        try:
            self._url = str(self.evaluate("() => location.href"))
            return self._url
        except Error:
            if self._frame_id:
                entry = self._page._cdp_frame_entry_for_id(self._frame_id)
                if entry is not None:
                    self._url = str(entry.get("url") or self._url)
            return self._url

    @property
    def page(self) -> "Page":
        return self._page

    @property
    def parent_frame(self) -> Optional["Frame"]:
        if not self._is_main and not self._detached and self._bound_parent is None and self._frame_id:
            entry = self._page._cdp_frame_entry_for_id(self._frame_id)
            if entry and entry.get("parentId"):
                self._bound_parent = self._page._known_frame_for_id(str(entry["parentId"]), None)
        return self._bound_parent

    @property
    def child_frames(self) -> list["Frame"]:
        if self._detached:
            return list(self._child_frame_cache)
        if not self._is_main:
            try:
                if self.is_detached():
                    return list(self._child_frame_cache)
            except Error:
                pass
        children = []
        for entry in self._child_frame_entries():
            frame_index = int(entry.get("frame_index") or 0)
            frame = self._page._frame_from_path((*self._path, _frame_at(frame_index)), live=True)
            frame._name = str(entry.get("name") or "")
            frame._url = str(entry.get("url") or "")
            frame_id = entry.get("id")
            if frame_id:
                frame._frame_id = str(frame_id)
            frame._bound_parent = self
            children.append(frame)
        self._child_frame_cache = children
        return children

    def _child_frame_entries(self) -> list[dict[str, Any]]:
        if self._detached or (not self._is_main and not self._path):
            return []
        parent_frame_id = self._frame_id
        if self._is_main and parent_frame_id is None:
            parent_frame_id = self._page._main_frame_id_from_cdp()
            self._frame_id = parent_frame_id
        cdp_children = self._page._cdp_child_frame_entries(parent_frame_id)
        if not self._is_main and self._url:
            parsed = url_parse.urlsplit(self._url)
            if parsed.scheme and parsed.netloc and _url_origin(self._url) != _url_origin(self._page.url):
                return [
                    {
                        "id": child.get("id"),
                        "name": child.get("name") or "",
                        "url": child.get("url") or "",
                        "frame_index": index,
                    }
                    for index, child in enumerate(cdp_children)
                    if isinstance(child, dict)
                ]
        try:
            entries = self.evaluate(
                """() => Array.from(document.querySelectorAll('iframe,frame')).map((frame, index) => {
                  let url = frame.getAttribute('src') || '';
                  try {
                    if (frame.contentWindow) url = frame.contentWindow.location.href;
                  } catch (error) {}
                  return {
                    name: frame.getAttribute('name') || frame.id || '',
                    url,
                    frame_index: index,
                  };
                })"""
            )
        except Error:
            return [
                {
                    "id": child.get("id"),
                    "name": child.get("name") or "",
                    "url": child.get("url") or "",
                    "frame_index": index,
                }
                for index, child in enumerate(cdp_children)
                if isinstance(child, dict)
            ]
        if isinstance(entries, list):
            for index, entry in enumerate(entries):
                if not isinstance(entry, dict) or index >= len(cdp_children):
                    continue
                cdp_frame = cdp_children[index]
                frame_id = cdp_frame.get("id")
                if frame_id:
                    entry["id"] = str(frame_id)
                if not entry.get("url") and cdp_frame.get("url"):
                    entry["url"] = str(cdp_frame.get("url") or "")
                if not entry.get("name") and cdp_frame.get("name"):
                    entry["name"] = str(cdp_frame.get("name") or "")
        return entries if isinstance(entries, list) else []

    def locator(
        self,
        selector: str,
        *,
        has_text: Any = None,
        has_not_text: Any = None,
        has: Optional["Locator"] = None,
        has_not: Optional["Locator"] = None,
    ) -> "Locator":
        if not self._is_main:
            self.is_detached()
        return _apply_locator_options(
            Locator(self, selector),
            {"has_text": has_text, "has_not_text": has_not_text, "has": has, "has_not": has_not},
        )

    def _selector_locator(self, selector: str, options: Optional[dict[str, Any]] = None) -> tuple[Locator, _Lookup]:
        locator = self.locator(selector)
        return locator._for_lookup("Frame", options)

    def frame_locator(self, selector: str) -> "FrameLocator":
        return FrameLocator(self, selector)

    def query_selector(self, selector: str, *, strict: Optional[bool] = None) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="Frame.query_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._ensure_single("query_selector", lookup=lookup)
        return _element_handle_from_locator(locator, lookup=lookup) if locator.count() > 0 else None

    def query_selector_all(self, selector: str) -> list["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="Frame.query_selector_all")
        locator, _ = self._selector_locator(selector, {"strict": False})
        return locator.element_handles()

    def wait_for_selector(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        state: Optional[str] = None,
    ) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="Frame.wait_for_selector")
        state = _normalize_wait_for_selector_state(state, method="Frame.wait_for_selector")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.wait_for_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._wait_for(state=state, timeout=timeout, lookup=lookup, return_handle=True)

    def evaluate(self, expression: str, arg: Any = None) -> Any:
        if self._is_main:
            return self._page._evaluate_with_method(expression, arg, method="Frame.evaluate")
        return self._evaluate(expression, arg, "Frame.evaluate", True)

    def evaluate_handle(self, expression: str, arg: Any = None) -> JSHandle:
        if self._is_main:
            return self._page._evaluate_handle_with_timeout(expression, arg, method="Frame.evaluate_handle")
        return self._evaluate(expression, arg, "Frame.evaluate_handle", False)

    def _evaluate(self, expression, arg, method, by_value, timeout=None):
        expression = _normalize_string_option(expression, method=method, name="expression")
        return _evaluate_value(self._page, self, expression, arg, method, by_value=by_value, timeout=timeout)

    def eval_on_selector(self, selector: str, expression: str, arg: Any = None, *, strict: Optional[bool] = None) -> Any:
        selector = _normalize_selector_option(selector, method="Frame.eval_on_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._evaluate_with_method(
            expression,
            arg,
            method="Frame.eval_on_selector", lookup_selector=selector,
            lookup=lookup,
        )

    def eval_on_selector_all(self, selector: str, expression: str, arg: Any = None) -> Any:
        selector = _normalize_selector_option(selector, method="Frame.eval_on_selector_all")
        return self.locator(selector)._evaluate_all_with_method(
            expression,
            arg,
            method="Frame.eval_on_selector_all",
        )

    def dispatch_event(
        self,
        selector: str,
        type: str,
        event_init: Optional[dict[str, Any]] = None,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        selector = _normalize_selector_option(selector, method="Frame.dispatch_event")
        type = _normalize_required_string_argument(type, method="Frame.dispatch_event", name="type")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.dispatch_event")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._dispatch_event(type, event_init, timeout=timeout, lookup=lookup)

    def content(self, *, include_shadow: Optional[bool] = None) -> str:
        """Return the frame HTML, optionally including open shadow roots as templates."""
        shadow = _normalize_action_boolean(include_shadow, method="Frame.content", name="include_shadow")
        if self._detached:
            raise Error("Frame.content: Frame was detached")
        path = None if self._is_main or self._frame_id else self._locator_path
        return _call_with_method_prefix(
            "Frame.content", self._page._core.content, bool(shadow),
            None if self._is_main else self._frame_id, path,
        )

    def title(self) -> str:
        return str(_evaluate_value(self._page, self, "() => document.title", None, "Frame.title",
                                   kind="engine_read", timeout=self._page._default_timeout))

    def set_content(
        self,
        html: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> None:
        html = _normalize_required_string_argument(html, method="Frame.set_content", name="html")
        timeout_ms = _navigation_timeout_for_method(self._page, timeout, method="Frame.set_content")
        normalized_state = _normalize_lifecycle_state(wait_until, label="wait_until", method="Frame.set_content")
        if self._is_main:
            return self._page._set_content(html, normalized_state, timeout_ms, "Frame.set_content")
        deadline = time.monotonic() + (timeout_ms or 86_400_000) / 1000
        frame_id = self._navigation_frame_id()
        _call(
            self._page._core.set_content, html, normalized_state, (deadline - time.monotonic()) * 1000,
            frame_id, "Frame.set_content", timeout_ms, **_action_cancel_kwargs(),
        )

    def _navigation_frame_id(self) -> Optional[str]:
        if self._is_main:
            return None
        if self._frame_id is None:
            _ = self._page.frames
        # Only None selects the main frame. Let the native wait report detachment.
        return "" if self._detached else self._frame_id or ""

    def _document_frame_id(self) -> Optional[str]:
        frame_id = self._navigation_frame_id()
        if frame_id == "":
            raise Error("Frame was detached")
        return frame_id

    def goto(
        self,
        url: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
        referer: Optional[str] = None,
    ) -> Optional[Response]:
        url = _normalize_required_string_argument(url, method="Frame.goto", name="url")
        timeout_ms = _navigation_timeout_for_method(self._page, timeout, method="Frame.goto")
        normalized_state = _normalize_lifecycle_state(wait_until, label="wait_until", method="Frame.goto")
        if self._is_main:
            return self._page._goto(url, normalized_state, timeout_ms, referer, "Frame.goto")
        target_url = self._page._resolve_url(url)
        normalized_referer = self._page._navigation_referer(target_url, referer, "Frame.goto", normalized_state)
        deadline = time.monotonic() + (timeout_ms or 86_400_000) / 1000
        self._page._retain_navigation_response_bodies(deadline)
        frame_id = self._navigation_frame_id()
        try:
            target_scheme = url_parse.urlparse(target_url).scheme.lower()
        except ValueError:
            target_scheme = ""
        if target_scheme == "javascript" and frame_id:
            script = url_parse.unquote(target_url[len("javascript:") :])
            reason = "aborted"
            try:
                remaining = _remaining_navigation_ms(deadline, timeout_ms, "Frame.goto")
                completion = self._evaluate(script, None, "Frame.goto", True, remaining) if script else None
                if isinstance(completion, str):
                    self.set_content(completion, timeout=_remaining_navigation_ms(deadline, timeout_ms, "Frame.goto"), wait_until="commit")
            except TimeoutError:
                reason = "timeout"
            _call(self._page._core.goto_error, "Frame.goto", target_url, normalized_state, timeout_ms, reason)
        payload = _network_payload(_call(
            self._page._core.goto_frame, frame_id, target_url, normalized_state,
            (deadline - time.monotonic()) * 1000, normalized_referer, timeout_ms, **_action_cancel_kwargs(),
        ))
        if payload is None or target_scheme in {"about", "data"}:
            return None
        response = _response_from_payload(self._page, payload, fallback_url=target_url)
        self._url = response.url if response else target_url
        return self._page._remember_navigation_response(response)

    def wait_for_url(
        self,
        url: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> None:
        _DocumentWait(self, "url", wait_until, timeout, url).run()

    def wait_for_load_state(self, state: str = "load", *, timeout: Optional[_Milliseconds] = None) -> None:
        _DocumentWait(self, "state", state, timeout).run()

    def wait_for_timeout(self, timeout: _Milliseconds) -> None:
        _sleep(_normalize_wait_timeout(timeout, method="Frame.wait_for_timeout") / 1000)

    def wait_for_function(
        self,
        expression: str,
        *,
        arg: Any = None,
        timeout: Optional[_Milliseconds] = None,
        polling: Any = None,
    ) -> JSHandle:
        return self._wait_for_function(
            expression, arg=arg, timeout=timeout, polling=polling, method="Frame.wait_for_function"
        )

    def _wait_for_function(
        self,
        expression: str,
        *,
        arg: Any,
        timeout: Optional[float],
        polling: Any,
        method: str,
    ) -> JSHandle:
        expression = _normalize_string_option(expression, method=method, name="expression")
        effective_timeout, timeout_display = _normalize_timeout_option(
            timeout, default=_effective_default_timeout_value(self._page), method=method
        )
        interval = _normalize_wait_for_function_polling(polling, method=method)
        if timeout is not None and _to_milliseconds(timeout) < 0:
            raise TimeoutError(f"{method}: Timeout {timeout_display}ms exceeded.")
        try:
            return _evaluate_value(self._page, self, expression, arg, method, by_value=False,
                                   timeout=effective_timeout, polling=interval, kind="engine_read")
        except TimeoutError as exc:
            if getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None) != "timeout":
                raise
            raise TimeoutError(f"{method}: Timeout {timeout_display}ms exceeded.") from None

    def add_script_tag(
        self,
        *,
        url: Optional[str] = None,
        path: Optional[Union[str, Path]] = None,
        content: Optional[str] = None,
        type: Optional[str] = None,
    ) -> ElementHandle:
        if self._is_main:
            return self._page.add_script_tag(url=url, path=path, content=content, type=type)
        source = _read_script_tag_source(content=content, path=path, url=url, method="Frame.add_script_tag")
        script_type = None if type is None else _normalize_string_option(type, method="Frame.add_script_tag", name="type")
        installed = self.evaluate(
            """([source, url, scriptType]) => new Promise((resolve, reject) => {
            const script = document.createElement('script');
            if (scriptType) script.type = scriptType;
            if (url) {
              script.onload = () => resolve(true);
              script.onerror = () => reject(new Error(`Failed to load script ${url}`));
              script.src = url;
            } else {
              script.textContent = source || '';
            }
            document.head.appendChild(script);
            if (!url) {
              const marker = `__rustwrightInlineScriptProbe_${Math.random().toString(36).slice(2)}`;
              const probe = document.createElement('script');
              probe.textContent = `globalThis[${JSON.stringify(marker)}] = true;`;
              document.head.appendChild(probe);
              const installed = globalThis[marker] === true;
              try { delete globalThis[marker]; } catch (_) {}
              try { probe.remove(); } catch (_) {}
              resolve(installed);
            }
            })""",
            [source, url, script_type],
        )
        if url is None and installed is not True:
            raise Error("Frame.add_script_tag: Executing inline script violates the page Content Security Policy")
        return _element_handle_from_locator(self.locator("script").last)

    def add_style_tag(
        self,
        *,
        url: Optional[str] = None,
        path: Optional[Union[str, Path]] = None,
        content: Optional[str] = None,
    ) -> ElementHandle:
        if self._is_main:
            return self._page.add_style_tag(url=url, path=path, content=content)
        source = _read_style_tag_source(content=content, path=path, url=url, method="Frame.add_style_tag")
        self.evaluate(
            """([source, url]) => new Promise((resolve, reject) => {
            const node = document.createElement(url ? 'link' : 'style');
            if (url) {
              node.rel = 'stylesheet';
              node.onload = () => resolve(true);
              node.onerror = () => reject(new Error(`Failed to load stylesheet ${url}`));
              node.href = url;
            } else {
              node.textContent = source || '';
            }
            document.head.appendChild(node);
            if (!url) resolve(true);
            })""",
            [source, url],
        )
        return _element_handle_from_locator(self.locator("link[rel='stylesheet'],style").last)

    def click(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Frame.click", locals()).run()

    def dblclick(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Frame.dblclick", locals()).run()

    def fill(
        self,
        selector: str,
        value: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Frame.fill",
            missing_type_error="Frame._fill() missing 1 required positional argument: 'selector'",
        )
        value = _normalize_required_string_argument(
            value,
            method="Frame.fill",
            name="value",
            missing_type_error="Frame._fill() missing 1 required positional argument: 'value'",
        )
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.fill")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._fill_impl(
            value,
            timeout=timeout,
            no_wait_after=no_wait_after,
            force=force,
            lookup=lookup,
        )

    def type(
        self,
        selector: str,
        text: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(selector, method="Frame.type")
        text = _normalize_required_string_argument(text, method="Frame.type", name="text")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.type")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._type(
            text,
            delay=delay,
            timeout=timeout,
            no_wait_after=no_wait_after,
            lookup=lookup,
        )

    def press(
        self,
        selector: str,
        key: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
    ) -> None:
        method = "Frame.press"
        no_wait_after = _normalize_action_boolean(no_wait_after, method=method, name="no_wait_after")
        selector = _normalize_selector_option(selector, method=method)
        key = _normalize_required_string_argument(key, method=method, name="key")
        timeout = _default_timeout_for_method(self._page, timeout, method=method)
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._press(
            key,
            delay=delay,
            timeout=timeout,
            no_wait_after=no_wait_after,
            lookup=lookup,
        )

    def hover(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Frame.hover", locals()).run()

    def tap(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Frame.tap", locals()).run()

    def focus(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        selector = _normalize_selector_option(selector, method="Frame.focus")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.focus")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._focus_impl(timeout=timeout, lookup=lookup)

    def check(
        self,
        selector: str,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Frame.check", locals()).run()

    def uncheck(
        self,
        selector: str,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Frame.uncheck", locals()).run()

    def set_checked(
        self,
        selector: str,
        checked: bool,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Frame.set_checked", locals()).run()

    def select_option(
        self,
        selector: str,
        value: Any = None,
        *,
        index: Any = None,
        label: Any = None,
        element: Any = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> Any:
        selector = _normalize_selector_option(selector, method="Frame.select_option")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._select_option_impl(
            "Frame.select_option",
            value,
            index=index,
            label=label,
            element=element,
            timeout=timeout,
            no_wait_after=no_wait_after,
            force=force,
            lookup=lookup,
        )

    def set_input_files(
        self,
        selector: str,
        files: Any,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(selector, method="Frame.set_input_files")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.set_input_files")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._set_input_files_impl(
            "Frame.set_input_files",
            files,
            timeout=timeout,
            no_wait_after=no_wait_after,
            lookup=lookup,
        )

    def drag_and_drop(
        self,
        source: str,
        target: str,
        *,
        source_position: Optional[dict[str, Any]] = None,
        target_position: Optional[dict[str, Any]] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
    ) -> None:
        method = "Frame.drag_and_drop"
        source_position = _normalize_action_position(source_position, method=method, prefix="sourcePosition")
        target_position = _normalize_action_position(target_position, method=method, prefix="targetPosition")
        force = _normalize_action_boolean(force, method=method, name="force")
        trial = _normalize_action_boolean(trial, method=method, name="trial")
        steps = _normalize_action_steps(steps, method=method)
        source = _normalize_required_string_argument(source, method=method, name="source")
        target = _normalize_required_string_argument(target, method=method, name="target")
        timeout = _default_timeout_for_method(self._page, timeout, method=method)
        locator_options = {"strict": strict}
        locator, lookup = self._selector_locator(source, locator_options)
        target_locator, _ = self._selector_locator(target, locator_options)
        locator._drag_to_impl(
            "Frame.drag_and_drop",
            target_locator,
            source_position=source_position,
            target_position=target_position,
            force=force,
            no_wait_after=no_wait_after,
            timeout=timeout,
            trial=trial,
            steps=steps,
            lookup=lookup,
        )

    def text_content(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(selector, method="Frame.text_content")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.text_content")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._text_content(timeout=timeout, lookup=lookup)

    def inner_text(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(selector, method="Frame.inner_text")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.inner_text")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._inner_text(timeout=timeout, lookup=lookup)

    def inner_html(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(selector, method="Frame.inner_html")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.inner_html")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._inner_html(timeout=timeout, lookup=lookup)

    def get_attribute(
        self,
        selector: str,
        name: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(selector, method="Frame.get_attribute")
        name = _normalize_required_string_argument(name, method="Frame.get_attribute", name="name")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.get_attribute")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._get_attribute(name, timeout=timeout, lookup=lookup)

    def input_value(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> str:
        selector = _normalize_selector_option(selector, method="Frame.input_value")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.input_value")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._input_value(timeout=timeout, lookup=lookup)

    def is_visible(self, selector: str, *, strict: Optional[bool] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_visible")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_visible(lookup=lookup)

    def is_hidden(self, selector: str, *, strict: Optional[bool] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_hidden")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return not locator._is_visible(lookup=lookup)

    def is_enabled(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_enabled")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.is_enabled")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_enabled_with_method("Frame.is_enabled", timeout=timeout, lookup=lookup)

    def is_disabled(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_disabled")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.is_disabled")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return not locator._is_enabled_with_method("Frame.is_disabled", timeout=timeout, lookup=lookup)

    def is_checked(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_checked")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.is_checked")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_checked_with_method("Frame.is_checked", timeout=timeout, lookup=lookup)

    def is_editable(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Frame.is_editable")
        timeout = _default_timeout_for_method(self._page, timeout, method="Frame.is_editable")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_editable_with_method("Frame.is_editable", timeout=timeout, lookup=lookup)

    def frame_element(self) -> ElementHandle:
        if self._is_main:
            raise Error("main frame does not have a frame element")
        if self.is_detached():
            raise Error("Frame.frame_element: Frame has been detached.")
        selector = self._locator_path[-1]
        parent = self.parent_frame or self._page.main_frame
        return _element_handle_from_locator(parent.locator(selector))

    def is_detached(self) -> bool:
        if self._detached:
            return True
        if self._is_main:
            return False
        if self._frame_id and self._page._cdp_frame_entry_for_id(self._frame_id) is None:
            self._mark_detached()
            return True
        selector = self._locator_path[-1]
        parent = self.parent_frame or self._page.main_frame
        if parent._detached:
            self._mark_detached()
            return True
        locator = Locator(parent, selector)
        try:
            count_timeout = max(float(getattr(parent._page, "_default_timeout", 30_000.0)), _FRAME_DETACH_CHECK_TIMEOUT_MS)
            missing = (
                int(
                    _call_with_method_prefix(
                        "Locator.count",
                        parent._page._core.count,
                        locator._selector, False, count_timeout,
                        **locator._frame_args(),
                    )
                )
                == 0
            )
        except Error as exc:
            if "Frame was detached" in str(exc):
                self._mark_detached()
                return True
            raise
        if missing:
            self._mark_detached()
            return True
        return False

    def expect_navigation(
        self,
        *,
        url: Any = None,
        wait_until: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> _NavigationContextManager:
        _validate_url_glob(self._page._base_url, url, method="Frame.expect_navigation")
        return _NavigationContextManager(self, url, wait_until, timeout)


class FrameLocator(_LocatorGetters, _EventEmitter):
    def __init__(self, frame_or_page: "Frame | Page", frame_selector: str):
        self._frame = getattr(frame_or_page, "_main_frame", frame_or_page)
        self._frame_selector = frame_selector

    @property
    def _impl_obj(self) -> "FrameLocator":
        return self

    def __repr__(self) -> str:
        return f"<FrameLocator frame={self._frame!r} selector={self._frame_selector!r}>"

    def nth(self, index: Any) -> "FrameLocator":
        return FrameLocator(self._frame, _build_selector("nth", self._frame_selector, value=str(index)))

    @property
    def first(self) -> "FrameLocator":
        return self.nth(0)

    @property
    def last(self) -> "FrameLocator":
        return self.nth(-1)

    def locator(
        self,
        selector_or_locator: Any,
        *,
        has_text: Any = None,
        has_not_text: Any = None,
        has: Optional["Locator"] = None,
        has_not: Optional["Locator"] = None,
    ) -> "Locator":
        if isinstance(selector_or_locator, Locator):
            selector = selector_or_locator._relative_to(self._frame)
        else:
            selector = str(selector_or_locator)
        return _apply_locator_options(
            Locator(self._frame, _build_selector("frame", self._frame_selector, value=selector)),
            {"has_text": has_text, "has_not_text": has_not_text, "has": has, "has_not": has_not},
        )

    def frame_locator(self, selector: str) -> "FrameLocator":
        return FrameLocator(self._frame, _build_selector("frame", self._frame_selector, value=selector))

    @property
    def owner(self) -> "Locator":
        return Locator(self._frame, self._frame_selector)


_PAGE_OBSERVATION_EVENTS = {
    "console",
    "pageerror",
    "dialog",
    "load",
    "domcontentloaded",
    "framenavigated",
    "frameattached",
    "framedetached",
}


class Page(_LocatorGetters, _CDPSessionOwner):
    _disconnecting_over_cdp = False
    def _cached_url(self, frame_id: Optional[str] = None) -> str:
        try:
            return self._core.cached_frame_url(frame_id) or ""
        except Exception:
            return ""

    def __repr__(self) -> str:
        return f"<Page url={self._cached_url() or self._last_url!r}>"

    def __init__(
        self,
        core: Any,
        context: Optional[BrowserContext] = None,
        *,
        _start_event_pump: bool = True,
        _preparing_network: bool = False,
    ):
        self._preparing_network = _preparing_network
        self._core = core
        self._context = context
        self._opener: Optional["Page"] = None
        self._target_id = str(getattr(core, "target_id", "") or "")
        self._trace_page_id = f"page@{os.urandom(16).hex()}"
        self._owns_context = False
        self._slow_mo_ms = getattr(context, "_slow_mo_ms", 0.0) if context is not None else 0.0
        options = getattr(context, "_options", {})
        self._default_timeout = getattr(context, "_default_timeout", 30_000.0)
        self._default_navigation_timeout = getattr(context, "_default_navigation_timeout", None)
        self._base_url = getattr(context, "_base_url", None)
        self._last_url = "about:blank"
        self._strict_selectors = bool(options.get("strict_selectors"))
        size, self._has_touch = getattr(core, "emulation", (None, False))
        self._viewport_size = None if size is None else {"width": size[0], "height": size[1]}
        self._device_scale_factor = size[2] if size is not None else 1.0
        self._service_workers_blocked = False
        self._keyboard = Keyboard(self)
        self._mouse = Mouse(self)
        self._touchscreen = Touchscreen(self)
        self._screencast = Screencast(self)
        self.accessibility = Accessibility(self)
        self._video: Optional[Video] = None
        self._request = context.request if context is not None else APIRequestContext()
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}
        self._event_handler_cursors: dict[tuple[str, int], Optional[int]] = {}
        self._context_pageload_lock = threading.Lock()
        self._context_pageload_pending = False
        self._main_frame = Frame(self, name="", url="", is_main=True)
        self._frame_object_cache: dict[tuple[str, ...], Frame] = {}
        self._frame_event_cache: dict[str, Frame] = {}
        self._recent_detachments: dict[str, Frame] = {}
        self._network_history_lock = threading.RLock()
        self._requests_by_key = weakref.WeakValueDictionary()
        self._network_events: dict[str, dict[Any, tuple[int, Any]]] = {"request": {}, "response": {}}
        self._network_sequence = 0
        self._response_log: list[Response] = []
        self._navigation_responses: list[Any] = []
        self._fulfilled_route_bodies: dict[int | str, bytes] = {}
        self._console_dispatch_condition = threading.Condition()
        self._console_dispatch_generation = 0
        self._routes: list[_RouteRegistration] = []
        self._har_recordings: list[tuple[str | Path, Any, Optional[str], Optional[str]]] = []
        self._route_thread: Optional[threading.Thread] = None
        self._route_waiter: Any = None
        self._redirect_headers: dict[str, str] = {}
        self._active_route_handlers = 0
        self._active_route_condition = threading.Condition()
        self._fetch_enabled = False
        self._fetch_auth_enabled = False
        self._fetch_cache_disabled = False
        self._auth_thread: Optional[threading.Thread] = None
        self._auth_waiter: Any = None
        self._proxy_auth_credentials: Optional[tuple[str, str]] = None
        self._http_auth_credentials: Optional[tuple[str, str, Optional[str]]] = None
        self._beforeunload_dispatch_count = 0
        self._dialog_state_lock = threading.Lock()
        self._dialog_waiter_count = 0
        self._dialog_operation_count = 0
        self._pending_dialog_dispatches: set[_DialogDispatch] = set()
        self._page_cdp_event_condition = threading.Condition()
        self._page_cdp_event_generations: dict[str, int] = {}
        self._crash_thread: Optional[threading.Thread] = None
        self._crash_session: Optional[CDPSession] = None
        self._crash_waiter: Any = None
        self._crash_lock = threading.Lock()
        self._crashed = False
        self._sessions: list[CDPSession] = []
        self._download_dir = options.get("downloads_path")
        self._accept_downloads = options.get("accept_downloads", True)
        self._downloads_enabled = False
        self._download_thread: Optional[threading.Thread] = None
        self._download_waiter: Any = None
        self._file_chooser_thread: Optional[threading.Thread] = None
        self._file_chooser_waiter: Any = None
        self._file_chooser_last_dispatch_key: Optional[tuple[str, int, str]] = None
        self._file_chooser_last_dispatch_at = 0.0
        self._popup_thread: Optional[threading.Thread] = None
        self._transient_popup_thread: Optional[threading.Thread] = None
        self._websocket_thread: Optional[threading.Thread] = None
        self._websocket_waiter: Any = None
        self._websocket_routes: list[tuple[Any, Callable[[WebSocketRoute], Any]]] = []
        self._websocket_route_objects: dict[str, WebSocketRoute] = {}
        self._websocket_route_next_id = 0
        self._websocket_route_binding_installed = False
        self._websocket_route_script_installed = False
        self._websocket_route_binding_name = _page_internal_global("routeWebSocket")
        self._websocket_route_installed_name = _page_internal_global("webSocketRoutingInstalled")
        self._websocket_route_deliver_name = _page_internal_global("webSocketRouteDeliver")
        self._locator_callbacks: dict[int, Callable[[], Any]] = {}
        self._pick_locator_state_name = _page_internal_global("pickLocator")
        self._pick_locator_cancelled = threading.Event()
        self._worker_thread: Optional[threading.Thread] = None
        self._worker_thread_stop = threading.Event()
        self._worker_thread_lock = threading.Lock()
        self._worker_waiter: Any = None
        self._workers: dict[str, Worker] = {}
        self._closed_workers_by_session: dict[str, Worker] = {}
        self._worker_console_forwards: dict[str, tuple[Worker, Callable[[ConsoleMessage], None]]] = {}
        self._worker_state_lock = threading.RLock()
        self._worker_console_forward_lock = threading.RLock()
        self._worker_interest_lock = threading.Lock()
        self._worker_listener_interest = False
        self._worker_waiter_interest_count = 0
        self._worker_core_interest = False
        self._bindings: dict[str, tuple[Callable[..., Any], bool, bool]] = {}
        self._context_binding_names: set[str] = set()
        self._binding_server: Optional[_api._BindingServer] = None
        self._binding_endpoint: Optional[str] = None
        self._binding_dispatch_name: Optional[str] = None
        self._binding_seq_name = _page_internal_global("bindingSeq")
        self._binding_callbacks_name = _page_internal_global("bindingCallbacks")
        self._binding_resolve_name = _page_internal_global("bindingResolve")
        self._binding_handles_name = _page_internal_global("bindingHandles")
        self._binding_handle_marker_name = _page_internal_global("bindingHandle")
        self._binding_dispatch_thread: Optional[threading.Thread] = None
        self._binding_dispatch_waiter: Any = None
        self._clock = Clock(page=self)
        self._clock_script_names: set[str] = set()
        self._clock_initialized: set[str] = set()
        self._closing = False
        self._closed = False
        self._rustwright_sync_close_state = _SYNC_CLOSE_OPEN
        self._rustwright_sync_close_condition = threading.Condition()
        self._rustwright_sync_close_owner: Optional[int] = None
        self._rustwright_sync_close_generation = 0
        self._rustwright_sync_close_outcomes: dict[int, _CloseAttemptOutcome] = {}
        self._rustwright_sync_close_waiters: dict[int, int] = {}
        self._rustwright_sync_close_native_disposed = False
        self._rustwright_sync_close_beforeunload_count: Optional[int] = None
        self._rustwright_sync_close_close_event_emitted = False
        self._rustwright_sync_close_default_context_cleaned = True
        self._rustwright_sync_close_owned_context_closed = False
        self._rustwright_sync_close_cleanup_complete = False
        self._rustwright_sync_close_sessions_closed = False
        self._rustwright_sync_close_context_removed = False
        self._rustwright_async_close_state = "open"
        self._rustwright_async_close_sync_owner: Optional[int] = None
        self._rustwright_async_close_task: Any = None
        self._closed_reason: Optional[str] = None
        self._event_pump_stop_lock = threading.Lock()
        self._event_pump_stopped = False
        self._event_dispatch_lock = threading.RLock()
        self._event_dispatch_condition = threading.Condition(self._event_dispatch_lock)
        self._event_handler_registrations: dict[tuple[str, int], _EventHandlerRegistration] = {}
        self._installing_popup_listeners = False
        self._event_stream = self._core.combined_event_stream()
        with _network_owners:
            if context is not None and hasattr(context, "_network_key"):
                _bind_network(self)
        self._event_pump_terminal_consumed = False
        self._last_observation_sequence = -1
        self._event_pump_thread: Optional[threading.Thread] = None
        if context is not None and context._tracing._recording:
            context._tracing._attach_page(self)
        auth = core.take_auth() if hasattr(core, "take_auth") else None
        if auth is not None:
            (http, self._proxy_auth_credentials), self._auth_waiter = auth
            if http is not None:
                username, password, origin = http
                self._http_auth_credentials = (username, password, _url_origin(origin) if origin else None)
            self._fetch_auth_enabled = True
            self._auth_thread = threading.Thread(target=self._auth_loop, daemon=True, name="rustwright-auth-listener")
            self._auth_thread.start()
        if _start_event_pump:
            self._start_page_event_pump()

    def _start_page_event_pump(self) -> None:
        self._event_pump_thread = threading.Thread(
            target=self._event_pump,
            daemon=True,
            name="rustwright-page-events",
        )
        self._event_pump_thread.start()

    def __enter__(self) -> "Page":
        return self

    def __exit__(
        self,
        exc_type: Optional[Type[BaseException]],
        exc_val: Optional[BaseException],
        _traceback: Optional[TracebackType],
    ) -> None:
        self.close()

    def _slow_mo(self) -> None:
        if self._slow_mo_ms > 0:
            _sleep(self._slow_mo_ms / 1000)

    def _trace_begin_action(self, method: str, params: Optional[dict[str, Any]] = None) -> Optional[str]:
        if self._context is None:
            return None
        return self._context.tracing._begin_action(self, "Page", method, params)

    def _trace_end_action(
        self,
        call_id: Optional[str],
        *,
        result: Optional[dict[str, Any]] = None,
        error: Optional[BaseException] = None,
    ) -> None:
        if self._context is not None:
            self._context.tracing._end_action(call_id, result=result, error=error)

    @property
    def url(self) -> str:
        try:
            current_url = _call(self._core.url, self._default_timeout)
        except TargetClosedError:
            return self._last_url
        self._last_url = current_url
        return current_url

    @property
    def context(self) -> Optional[BrowserContext]:
        return self._context

    @property
    def request(self) -> APIRequestContext:
        return self._request

    @property
    def keyboard(self) -> "Keyboard":
        return self._keyboard

    @property
    def mouse(self) -> "Mouse":
        return self._mouse

    @property
    def touchscreen(self) -> "Touchscreen":
        return self._touchscreen

    @property
    def clock(self) -> Clock:
        return self._clock

    @property
    def screencast(self) -> Screencast:
        return self._screencast

    @property
    def video(self) -> Optional[Video]:
        return self._video

    @property
    def viewport_size(self) -> Optional[dict[str, int]]:
        return None if self._viewport_size is None else dict(self._viewport_size)

    @functools.cached_property
    def local_storage(self) -> WebStorage:
        """Access local storage for the current origin."""
        return WebStorage(self, session=False)

    @functools.cached_property
    def session_storage(self) -> WebStorage:
        """Access session storage for the current origin and tab."""
        return WebStorage(self, session=True)

    @property
    def main_frame(self) -> Frame:
        return self._main_frame

    def _frame_from_path(
        self, path: tuple[str, ...], *, live: bool = False, frame_id: Optional[str] = None,
    ) -> Frame:
        if not path:
            return self.main_frame
        frame = self._frame_object_cache.get(path)
        # A detached object stays detached. `live` says that the page has a
        # frame at this position now. That frame is a different frame, so it
        # gets an object of its own.
        if (
            frame is None
            or (live and frame._detached)
            or (frame_id is not None and frame._frame_id not in (None, frame_id))
        ):
            frame = Frame(self, path=path)
            self._frame_object_cache[path] = frame
        if frame_id is not None:
            frame._frame_id = frame_id
        return frame

    def _cdp_frame_tree_root(self) -> Optional[dict[str, Any]]:
        try:
            payload = json.loads(_call(self._core.frame_tree, self._default_timeout))
        except Exception:
            # A cancelled action did not read the tree. "No tree" would tell
            # the caller that every frame of the page is gone.
            _check_action_cancelled()
            return None
        root = payload.get("frameTree") if isinstance(payload, dict) else None
        if not isinstance(root, dict):
            return None
        return root

    def _main_frame_id_from_cdp(self) -> Optional[str]:
        root = self._cdp_frame_tree_root()
        frame = root.get("frame") if isinstance(root, dict) else None
        frame_id = frame.get("id") if isinstance(frame, dict) else None
        return None if frame_id is None else str(frame_id)

    def _cdp_child_frame_entries(self, parent_frame_id: Optional[str]) -> list[dict[str, Any]]:
        root = self._cdp_frame_tree_root()
        if not isinstance(root, dict):
            return []

        parent = None
        pending = [root]
        visited: set[str] = set()
        while pending:
            node = pending.pop()
            frame = node.get("frame")
            frame_id = frame.get("id") if isinstance(frame, dict) else None
            visit_key = str(frame_id or id(node))
            if visit_key in visited:
                continue
            visited.add(visit_key)
            if parent_frame_id is None or str(frame_id or "") == str(parent_frame_id):
                parent = node
                break
            children = node.get("childFrames")
            if isinstance(children, list):
                pending.extend(child for child in reversed(children) if isinstance(child, dict))
        children = parent.get("childFrames") if isinstance(parent, dict) else None
        if not isinstance(children, list):
            return []
        frames: list[dict[str, Any]] = []
        for child in children:
            frame = child.get("frame") if isinstance(child, dict) else None
            if isinstance(frame, dict):
                frames.append(frame)
        return frames

    def _cdp_frame_entries(self) -> list[dict[str, Any]]:
        root = self._cdp_frame_tree_root()
        if not isinstance(root, dict):
            return []
        entries: list[dict[str, Any]] = []
        pending = [root]
        visited: set[str] = set()
        while pending:
            node = pending.pop()
            frame = node.get("frame")
            if isinstance(frame, dict):
                visit_key = str(frame.get("id") or id(node))
                if visit_key in visited:
                    continue
                visited.add(visit_key)
                entries.append(frame)
            children = node.get("childFrames")
            if isinstance(children, list):
                pending.extend(child for child in reversed(children) if isinstance(child, dict))
        return entries

    def _cdp_frame_entry_for_id(self, frame_id: str) -> Optional[dict[str, Any]]:
        wanted = str(frame_id)
        for entry in self._cdp_frame_entries():
            if str(entry.get("id") or "") == wanted:
                return entry
        return None

    def _known_frame_for_id(self, frame_id: str, hint: Optional[Frame]) -> Frame:
        # Enumerating live frames would run script while reading console history.
        # Chrome uses the page's target ID as its main frame ID.
        if frame_id == self._main_frame._frame_id or frame_id == self._target_id:
            return self._main_frame
        for frame in list(self._frame_object_cache.values()):
            if frame._frame_id == frame_id:
                return frame
        # A locator can resolve a nested frame before the page has listed its children.
        if hint is not None and hint._path:
            return self._frame_from_path(hint._path, live=True, frame_id=frame_id)
        return self._frame_event_cache.get(frame_id) or Frame(self, frame_id=frame_id)

    def _frame_for_id(self, frame_id: str) -> Frame:
        wanted = str(frame_id)
        if self._main_frame._frame_id == wanted:
            return self._main_frame
        for frame in self.frames:
            if frame._frame_id == wanted:
                return frame

        entries = self._cdp_frame_entries()
        if not entries:
            return self.main_frame
        if str(entries[0].get("id") or "") == wanted:
            self._main_frame._frame_id = wanted
            return self._main_frame
        if self._main_frame._frame_id is None and entries:
            self._main_frame._frame_id = str(entries[0].get("id") or "") or None

        frames = [frame for frame in self.frames if not frame._is_main]
        used: set[int] = set()
        for entry in entries[1:]:
            entry_id = str(entry.get("id") or "")
            if not entry_id:
                continue
            for index, frame in enumerate(frames):
                if index in used:
                    continue
                if frame._frame_id == entry_id:
                    used.add(index)
                    if entry_id == wanted:
                        return frame
                    break
            else:
                entry_url = str(entry.get("url") or "")
                entry_name = str(entry.get("name") or "")
                matched_index = None
                for index, frame in enumerate(frames):
                    if index in used or frame._frame_id is not None:
                        continue
                    try:
                        frame_url = frame.url
                    except Error:
                        frame_url = frame._url
                    url_matches = not entry_url or frame_url == entry_url
                    name_matches = not entry_name or frame.name == entry_name
                    if url_matches and name_matches:
                        matched_index = index
                        break
                if matched_index is None:
                    for index, frame in enumerate(frames):
                        if index not in used and frame._frame_id is None:
                            matched_index = index
                            break
                if matched_index is None:
                    continue
                frame = frames[matched_index]
                frame._frame_id = entry_id
                used.add(matched_index)
                if entry_id == wanted:
                    return frame
        return self.main_frame

    def _frame_for_request_url(self, request_url: str) -> Optional[Frame]:
        request_origin = _url_origin(request_url)
        if not request_origin or request_origin == _url_origin(self.url):
            return None
        for frame in self.frames:
            if frame._is_main:
                continue
            frame_url = frame._url
            if frame._frame_id:
                entry = self._cdp_frame_entry_for_id(frame._frame_id)
                if entry is not None:
                    frame_url = str(entry.get("url") or frame_url)
                    frame._url = frame_url
            candidate_url = frame_url
            parsed = url_parse.urlsplit(frame_url)
            if not (parsed.scheme and parsed.netloc and _url_origin(frame_url) != _url_origin(self.url)):
                try:
                    candidate_url = frame.url
                except Error:
                    candidate_url = frame_url
            if _url_origin(candidate_url) == request_origin:
                return frame
        return None

    @property
    def frames(self) -> list[Frame]:
        try:
            self._main_frame._url = str(self.url)
        except Error:
            self._main_frame._url = ""
        frames = [self._main_frame]
        pending = list(self._main_frame.child_frames)
        visited = {str(self._main_frame._frame_id or id(self._main_frame))}
        while pending:
            frame = pending.pop(0)
            visit_key = str(frame._frame_id or id(frame))
            if visit_key in visited:
                continue
            visited.add(visit_key)
            frames.append(frame)
            pending.extend(frame.child_frames)
        return frames

    def frame(
        self,
        name: Optional[str] = None,
        *,
        url: Any = None,
    ) -> Optional[Frame]:
        _validate_url_glob(self._base_url, url)
        for frame in self.frames:
            if name is not None and frame.name != name:
                continue
            if url is not None and not _url_matches(self._base_url, url, frame.url):
                continue
            return frame
        return None

    def get_by_ref(self, ref: str) -> Locator:
        return self.locator(f"aria-ref={ref}")

    def frame_locator(self, selector: Optional[str] = None) -> FrameLocator:
        return FrameLocator(self, "internal:control=any-frame" if selector is None else selector)

    def _resolve_url(self, url: str) -> str:
        if self._base_url and not url_parse.urlparse(url).scheme:
            return url_parse.urljoin(self._base_url, url)
        return url

    def set_default_timeout(self, timeout: _Milliseconds) -> None:
        self._default_timeout = _to_milliseconds(timeout)

    def set_default_navigation_timeout(self, timeout: _Milliseconds) -> None:
        self._default_navigation_timeout = _to_milliseconds(timeout)

    def _navigation_timeout(self, timeout: Optional[float]) -> float:
        return _validate_timeout_value(_effective_navigation_timeout_value(self, timeout), method="Page")

    def _console_dispatch_marker_if_listening(self) -> Optional[int]:
        if not self._event_handlers.get("console"):
            return None
        with self._console_dispatch_condition:
            return self._console_dispatch_generation

    def _settle_console_dispatch_after_action(self, marker: Optional[int]) -> None:
        if marker is None or self._closed:
            return
        deadline = time.monotonic() + _HISTORY_EVENT_DRAIN_TIMEOUT_SECONDS
        with self._console_dispatch_condition:
            while self._console_dispatch_generation == marker:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                hand_over()
                self._console_dispatch_condition.wait(timeout=remaining)

    def _network_history_lock_for(self) -> Any:
        lock = getattr(self, "_network_history_lock", None)
        if lock is None:
            lock = self.__dict__.setdefault("_network_history_lock", threading.RLock())
        return lock

    def _network_log_cursor(self, kind: str) -> int:
        with self._network_history_lock_for():
            return self._network_sequence

    def _record_network_event(self, kind: str, value: Request | Response) -> None:
        request = value if isinstance(value, Request) else value.request
        key = self._request_key(request) if request is not None else None
        events = self._network_events[kind]
        if key is not None and key in events:
            seq, previous = events[key]
            if previous() is None:
                events[key] = (seq, weakref.ref(value))
            return
        events[key or self._network_sequence] = (self._network_sequence, weakref.ref(value))
        self._network_sequence += 1
        if len(events) > 100:
            events.pop(next(iter(events)))

    def _network_log_snapshot_since(
        self,
        kind: str,
        sequence: int,
    ) -> tuple[list[Request | Response], int]:
        with self._network_history_lock_for():
            return [
                value for seq, ref in self._network_events.get(kind, {}).values()
                if seq >= sequence and (value := ref()) is not None
            ], self._network_sequence

    def _network_log_values_since(
        self,
        kind: str,
        sequence: int,
    ) -> list[Request | Response]:
        return self._network_log_snapshot_since(kind, sequence)[0]

    def _live_navigations(self) -> list[Response]:
        return [
            response for item in self._navigation_responses
            if (response := item() if isinstance(item, weakref.ReferenceType) else item) is not None
        ]

    def _remember_navigation_response(self, response: Optional[Response]) -> Optional[Response]:
        if response is None:
            return None
        with self._network_history_lock_for():
            self._navigation_responses.append(weakref.ref(response) if response._handle is not None else response)
            if response._request_id:
                self._transfer_fulfilled_route_body_locked(response)
            self._prune_navigation_responses_locked()
        return response

    def _drop_page_owned_response(self, response: Response) -> None:
        with self._network_history_lock_for():
            self._drop_page_owned_response_locked(response)

    def _drop_page_owned_response_locked(self, response: Response) -> None:
        self._navigation_responses = [
            item for item in self._navigation_responses
            if (item() if isinstance(item, weakref.ReferenceType) else item) is not response
        ]
        self._response_log = [item for item in self._response_log if item is not response]
        if response._request_id is not None:
            self._fulfilled_route_bodies.pop(response._pause_id or str(response._request_id), None)

    def _page_owned_bodies_locked(self) -> dict[int, bytes]:
        page_owned: dict[int, bytes] = {}
        for response in self._live_navigations():
            if response._body_cache is not None:
                page_owned.setdefault(id(response._body_cache), response._body_cache)
        for response in self._response_log:
            if response._body_cache is not None:
                page_owned.setdefault(id(response._body_cache), response._body_cache)
        for body in self._fulfilled_route_bodies.values():
            page_owned.setdefault(id(body), body)
        return page_owned

    def _prune_navigation_responses(self) -> None:
        with self._network_history_lock_for():
            self._prune_navigation_responses_locked()

    def _prune_navigation_responses_locked(self) -> None:
        if not hasattr(self, "_navigation_responses"):
            self._navigation_responses = []
        if not hasattr(self, "_response_log"):
            self._response_log = []
        if not hasattr(self, "_fulfilled_route_bodies"):
            self._fulfilled_route_bodies = {}
        if len(self._navigation_responses) > _NAVIGATION_RESPONSE_RETENTION_COUNT:
            overflow = len(self._navigation_responses) - _NAVIGATION_RESPONSE_RETENTION_COUNT
            del self._navigation_responses[:overflow]
        while True:
            page_owned = self._page_owned_bodies_locked()
            total_bytes = sum(len(body) for body in page_owned.values())
            if total_bytes <= _NAVIGATION_RESPONSE_RETENTION_BYTES:
                break
            response = next(
                (
                    candidate
                    for candidate in self._live_navigations()
                    if candidate._body_cache is not None
                ),
                None,
            )
            if response is None:
                response = next(
                    (
                        candidate
                        for candidate in self._response_log
                        if candidate._body_cache is not None
                    ),
                    None,
                )
            if response is not None:
                self._drop_page_owned_response_locked(response)
                continue
            if self._fulfilled_route_bodies:
                old_request_id = next(iter(self._fulfilled_route_bodies))
                self._fulfilled_route_bodies.pop(old_request_id, None)
                continue
            break

    def _transfer_fulfilled_route_body_locked(self, response: Response) -> None:
        body = self._fulfilled_route_bodies.pop(response._pause_id or str(response._request_id), None)
        if body is not None and response._body_cache is None:
            response._body_cache = body

    def _retain_response_body(self, response: Response) -> None:
        # Only explicit recorders need a response after its listener returns.
        self._response_log.append(response)
        del self._response_log[:-100]

    def _record_response(self, response: Response) -> Response:
        with self._network_history_lock_for():
            self._record_network_event("response", response)
            self._transfer_fulfilled_route_body_locked(response)
            context = self._context
            if self._har_recordings or (context is not None and (
                context._record_har_path or self in context._tracing._network_handlers
            )):
                self._retain_response_body(response)
            return response

    @_internal_calls
    def _retain_navigation_response_bodies(self, deadline) -> None:
        with self._network_history_lock_for():
            responses = self._live_navigations()
        for response in responses:
            with self._network_history_lock_for():
                if response._body_cache is not None:
                    continue
            remaining = (deadline - time.monotonic()) * 1000
            if remaining <= 0:
                break
            try:
                response._cache_body(timeout_ms=min(remaining, 250.0))
            except Exception:
                pass
        self._prune_navigation_responses()

    def _release_memory_buffers(self) -> None:
        if hasattr(self, "_network_emitter"):
            self._network_emitter.disconnect()
        release = getattr(self._core, "release_memory_buffers", None)
        if callable(release):
            try:
                release()
            except Exception:
                pass
        with self._network_history_lock_for():
            for events in self._network_events.values():
                events.clear()
            self._requests_by_key.clear()
            self._response_log.clear()
            self._navigation_responses.clear()
            self._fulfilled_route_bodies.clear()
        self._frame_object_cache.clear()
        self._frame_event_cache.clear()
        self._recent_detachments.clear()
        with self._worker_state_lock:
            self._workers.clear()
            self._closed_workers_by_session.clear()
        self._worker_console_forwards.clear()
        with _cdp_owners:
            self._sessions.clear()
        self._routes.clear()
        self._redirect_headers.clear()
        self._websocket_routes.clear()
        self._bindings.clear()
        self._har_recordings.clear()
        self._locator_callbacks.clear()
        self._clock_script_names.clear()
        self._clock_initialized.clear()
        self._video = None

    def _navigation_response_request_ids(self) -> list[str]:
        request_ids: list[str] = []
        with self._network_history_lock_for():
            for response in self._live_navigations():
                if response._body_cache is not None:
                    continue
                if response._request_id:
                    request_ids.append(str(response._request_id))
                else:
                    response._body_cache = b""
        return request_ids

    def _apply_retained_navigation_response_bodies(self, payload: Any) -> None:
        if not isinstance(payload, dict):
            return
        retained = payload.get("response_bodies")
        if not isinstance(retained, dict):
            return
        with self._network_history_lock_for():
            responses = {
                str(response._request_id): response
                for response in self._live_navigations()
                if response._request_id and response._body_cache is None
            }
        for request_id, body_payload in retained.items():
            response = responses.get(str(request_id))
            if response is None:
                continue
            try:
                response._set_body_from_payload(body_payload)
            except (TypeError, ValueError):
                continue

    def _prepare_navigation(self, timeout: float) -> None:
        request_ids = self._navigation_response_request_ids()
        try:
            payload = json.loads(
                _call(self._core.prepare_navigation, json.dumps(request_ids), timeout, **_action_cancel_kwargs())
            )
        except (Error, TypeError, ValueError):
            _check_action_cancelled()
            payload = {}
        self._apply_retained_navigation_response_bodies(payload)

    def _mark_crashed(self) -> None:
        with self._crash_lock:
            if self._crashed:
                return
            self._crashed = True
        if hasattr(self, "_network_emitter"):
            self._network_emitter.disconnect("crashed")
        self._stop_event_pump()
        _emit_event(self._event_handlers, "crash", self)

    def goto(
        self,
        url: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
        referer: Optional[str] = None,
    ) -> Optional[Response]:
        url = _normalize_required_string_argument(
            url,
            method="Page.goto",
            name="url",
            missing_type_error="Frame.goto() missing 1 required positional argument: 'url'",
        )
        navigation_timeout = _navigation_timeout_for_method(self, timeout, method="Page.goto")
        normalized_state = _normalize_lifecycle_state(wait_until, label="wait_until", method="Page.goto")
        return self._goto(url, normalized_state, navigation_timeout, referer, "Page.goto")

    def _goto(self, url, normalized_state, navigation_timeout, referer, method):
        deadline = time.monotonic() + (navigation_timeout or 86_400_000) / 1000
        target_url = self._resolve_url(url)
        normalized_referer = self._navigation_referer(target_url, referer, method, normalized_state)
        self._mark_context_pageload_pending()
        call_id = self._trace_begin_action(
            "goto",
            {
                "url": target_url,
                "timeout": navigation_timeout,
                "waitUntil": normalized_state,
                "referer": normalized_referer,
            },
        )
        try:
            try:
                target_scheme = url_parse.urlparse(target_url).scheme.lower()
            except ValueError:
                target_scheme = ""
            download_waiter = (
                self._download_event_waiter() if target_scheme in {"http", "https"} else None
            )
            lifecycle_event = (
                "domcontentloaded"
                if normalized_state == "domcontentloaded"
                else None
                if normalized_state == "commit"
                else "load"
            )
            lifecycle_generation = (
                self._page_cdp_event_generation(lifecycle_event)
                if lifecycle_event is not None
                else None
            )
            remaining = (deadline - time.monotonic()) * 1000
            if remaining > 0:
                self._prepare_navigation(remaining)
            try:
                payload = _network_payload(_call(
                    self._core.goto, target_url, normalized_state, (deadline - time.monotonic()) * 1000,
                    normalized_referer, navigation_timeout, method, **_action_cancel_kwargs(),
                ))
            except Error as exc:
                message = str(exc).splitlines()[0]
                # A browser that names downloads in its navigate answer already made the
                # core raise "Download is starting". Only for an older browser, the
                # download event tells a download from a response with no content.
                if (
                    download_waiter is not None
                    and message.startswith(f"{method}: net::ERR_ABORTED")
                    and not self._core.navigate_answer_names_download()
                    and time.monotonic() < deadline
                    and self._download_started_for_url(download_waiter, target_url, timeout=min(1_000.0, (deadline - time.monotonic()) * 1000))
                ):
                    _call(self._core.goto_error, method, target_url, normalized_state, navigation_timeout, "download")
                if self._crashed or (
                    target_url.lower().startswith("chrome://crash")
                    and message.startswith(f"{method}: net::ERR_ABORTED")
                ):
                    crash_error = Error("Page crashed")
                    raise crash_error from None
                raise
            if lifecycle_event is not None and lifecycle_generation is not None:
                self._wait_for_page_cdp_event_dispatch(
                    lifecycle_event,
                    lifecycle_generation,
                    max(0.0, (deadline - time.monotonic()) * 1000),
                )
            if payload is None or target_url.lower().startswith(("about:", "data:")):
                self._last_url = target_url
                if self._context is not None:
                    self._context._apply_storage_state_to_page(self)
                self._slow_mo()
                if normalized_state not in {"commit", "domcontentloaded"}:
                    self._dispatch_context_pageload_if_pending()
                self._trace_end_action(call_id, result={"response": None})
                return None
            response = _response_from_payload(self, payload, fallback_url=target_url)
            self._last_url = response.url if response else target_url
            if self._context is not None:
                self._context._apply_storage_state_to_page(self)
            self._slow_mo()
        except Exception as exc:
            self._clear_context_pageload_pending()
            if self._crashed:
                crash_error = Error("Page crashed")
                self._trace_end_action(call_id, error=crash_error)
                raise crash_error from exc
            self._trace_end_action(call_id, error=exc)
            raise
        self._trace_end_action(
            call_id,
            result={
                "response": None
                if response is None
                else {"url": response.url, "status": response.status},
            },
        )
        if normalized_state not in {"commit", "domcontentloaded"}:
            self._dispatch_context_pageload_if_pending()
        return self._remember_navigation_response(response)

    def reload(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> Optional[Response]:
        return self._navigate_document("Page.reload", self._core.reload, wait_until, timeout)

    def go_back(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> Optional[Response]:
        return self._navigate_document("Page.go_back", self._core.go_back, wait_until, timeout)

    def go_forward(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> Optional[Response]:
        return self._navigate_document("Page.go_forward", self._core.go_forward, wait_until, timeout)

    def _navigate_document(self, method, command, wait_until, timeout):
        limit = _navigation_timeout_for_method(self, timeout, method=method)
        state = _normalize_lifecycle_state(wait_until, label="wait_until", method=method)
        deadline = time.monotonic() + (limit or 86_400_000) / 1000
        self._mark_context_pageload_pending()
        try:
            remaining = (deadline - time.monotonic()) * 1000
            if remaining > 0:
                self._prepare_navigation(remaining)
            payload = _network_payload(_call(command, state, (deadline - time.monotonic()) * 1000, limit, **_action_cancel_kwargs()))
        except BaseException:
            self._clear_context_pageload_pending()
            raise
        if payload is None and method != "Page.reload":
            self._clear_context_pageload_pending()
            return None
        self._slow_mo()
        if state not in {"commit", "domcontentloaded"}:
            self._dispatch_context_pageload_if_pending()
        if payload is None:
            return None
        return self._remember_navigation_response(_response_from_payload(self, payload))

    def wait_for_url(
        self,
        url: str | Pattern[str] | Callable[[str], bool],
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> None:
        _DocumentWait(self, "url", wait_until, timeout, url).run()

    def expect_request(
        self,
        url_or_predicate: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _EventContextManager:
        return _event_context_manager(self, "request", url_or_predicate, timeout, method="Page.expect_request")

    def expect_response(
        self,
        url_or_predicate: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _EventContextManager:
        return _event_context_manager(self, "response", url_or_predicate, timeout, method="Page.expect_response")

    def _wait_for_console_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> ConsoleMessage:
        return _wait_for_descriptor_event(
            self,
            "console",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_console_message(
        self,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _ConsoleEventContextManager:
        return _event_context_manager(self, "console", predicate, timeout)

    def _page_error_event_waiter(self, timeout_ms: Optional[float] = None) -> Any:
        return _call(self._core.page_error_event_waiter, timeout_ms)

    def _wait_for_page_error_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> Error:
        return _wait_for_descriptor_event(
            self,
            "pageerror",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def _ensure_downloads(self) -> str:
        if self._download_dir is None:
            self._download_dir = tempfile.mkdtemp(prefix="rustwright-downloads-")
        Path(self._download_dir).mkdir(parents=True, exist_ok=True)
        if not self._downloads_enabled:
            _call(self._core.enable_downloads, self._download_dir, self._default_timeout)
            self._downloads_enabled = True
        return self._download_dir

    def _download_event_waiter(self) -> Any:
        download_dir = self._ensure_downloads()
        return self._core.download_event_waiter(download_dir)

    def _download_started_for_url(self, waiter: Any, url: str, *, timeout: float) -> bool:
        deadline = time.monotonic() + (timeout / 1000)
        while (remaining := (deadline - time.monotonic()) * 1000) > 0:
            try:
                payload = json.loads(_call(waiter.wait, remaining))
            except TimeoutError:
                return False
            if (
                isinstance(payload, dict)
                and payload.get("url") == url
                and self._download_payload_belongs_to_page(payload)
            ):
                return True
        return False

    def _download_payload_belongs_to_page(self, payload: dict[str, Any]) -> bool:
        # The core names the opener when the download started in a popup that
        # never committed a navigation. That page is then the only owner.
        opener_target_id = payload.get("opener_target_id")
        if opener_target_id:
            return str(opener_target_id) == self._target_id
        frame_id = payload.get("frame_id")
        if frame_id is None:
            return True
        frame_id = str(frame_id)
        if not frame_id:
            return True
        if self._main_frame._frame_id is None:
            self._main_frame._frame_id = self._main_frame_id_from_cdp()
        if self._main_frame._frame_id == frame_id:
            return True
        return self._cdp_frame_entry_for_id(frame_id) is not None

    def _wait_for_download_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> Download:
        return _wait_for_descriptor_event(
            self,
            "download",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_download(
        self,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _DownloadEventContextManager:
        return _event_context_manager(self, "download", predicate, timeout)

    def _file_chooser_event_waiter(self) -> Any:
        return self._core.file_chooser_event_waiter()

    def _wait_for_file_chooser_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> FileChooser:
        return _wait_for_descriptor_event(
            self,
            "filechooser",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_file_chooser(
        self,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _FileChooserEventContextManager:
        return _event_context_manager(self, "filechooser", predicate, timeout)

    def _setup_timeout(self) -> float:
        if getattr(self._context, "_inventory_budget", None) is not None:
            return self._context._inventory_timeout()
        return self._default_timeout

    def _popup_event_waiter(self) -> Any:
        if self._installing_popup_listeners:
            return self._core.popup_event_waiter(self._setup_timeout(), discover=False)
        return self._core.popup_event_waiter(self._setup_timeout())

    def _maybe_start_transient_popup_adoption(self, expression: str) -> None:
        if "window.open" not in expression:
            return
        if self._event_handlers.get("popup") or (self._popup_thread is not None and self._popup_thread.is_alive()):
            return
        if getattr(self, "_active_page_cdp_event_contexts", 0) > 0:
            return
        existing = self._transient_popup_thread
        if existing is not None and existing.is_alive():
            return
        try:
            waiter = self._popup_event_waiter()
        except Error:
            return

        def adopt_popup() -> None:
            try:
                self._wait_for_popup_event(timeout=5_000.0, waiter=waiter, reject_on_close=False)
            except Exception:
                return
            finally:
                waiter.close()

        thread = threading.Thread(target=adopt_popup, daemon=True, name="rustwright-evaluate-popup-adoption")
        self._transient_popup_thread = thread
        thread.start()

    def _wait_for_popup_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> "Page":
        return _wait_for_descriptor_event(
            self,
            "popup",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_popup(self, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> _PopupEventContextManager:
        return _event_context_manager(self, "popup", predicate, timeout)

    def _wait_for_websocket_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> "WebSocket":
        return _wait_for_descriptor_event(
            self,
            "websocket",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_websocket(self, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> _WebSocketEventContextManager:
        return _event_context_manager(self, "websocket", predicate, timeout, method="Page.expect_websocket")

    def _sync_worker_event_interest_locked(self) -> None:
        interested = self._worker_listener_interest or self._worker_waiter_interest_count > 0
        if interested == self._worker_core_interest:
            return
        setter = getattr(self._core, "set_worker_event_interest", None)
        if callable(setter):
            _call(setter, interested, self._default_timeout)
        self._worker_core_interest = interested

    def _set_worker_event_interest(self, interested: bool) -> None:
        with self._worker_interest_lock:
            self._worker_listener_interest = interested
            self._sync_worker_event_interest_locked()

    def _set_worker_forwarding_interest(self, interested: bool) -> None:
        setter = getattr(self._core, "set_worker_forwarding_interest", None)
        if not callable(setter):
            return
        _call(setter, bool(interested), self._default_timeout)

    def _acquire_worker_waiter_interest(self) -> Callable[[], None]:
        with self._worker_interest_lock:
            self._worker_waiter_interest_count += 1
            try:
                self._sync_worker_event_interest_locked()
            except BaseException:
                self._worker_waiter_interest_count -= 1
                raise
        released = False
        release_lock = threading.Lock()

        def release() -> None:
            nonlocal released
            with release_lock:
                if released:
                    return
                released = True
            with self._worker_interest_lock:
                self._worker_waiter_interest_count = max(
                    self._worker_waiter_interest_count - 1,
                    0,
                )
                self._sync_worker_event_interest_locked()

        return release

    def _worker_event_waiter(self) -> Any:
        return _call(self._core.worker_event_waiter, self._default_timeout)

    @staticmethod
    def _worker_forward_key(worker: "Worker") -> str:
        return worker._target_id or worker.url or str(id(worker))

    def _prune_closed_workers(self, worker: Optional["Worker"] = None) -> None:
        sessions = getattr(self._core, "console_worker_sessions", None)
        if sessions is None:
            return
        retained = set(sessions())
        if worker is not None and worker._session_id in retained:
            self._closed_workers_by_session[worker._session_id] = worker
        for session_id in self._closed_workers_by_session.keys() - retained:
            del self._closed_workers_by_session[session_id]

    def _remove_worker(self, worker: "Worker") -> None:
        target_id = worker._target_id
        if target_id:
            with self._worker_state_lock:
                if self._workers.get(target_id) is worker:
                    self._workers.pop(target_id, None)
                self._prune_closed_workers(worker)
        key = self._worker_forward_key(worker)
        with self._worker_console_forward_lock:
            forward = self._worker_console_forwards.get(key)
            if forward is None or forward[0] is not worker:
                return
            self._worker_console_forwards.pop(key, None)
            try:
                worker.remove_listener("console", forward[1])
            except Exception:
                pass

    def _drop_worker_close_cleanup(self, worker: "Worker") -> None:
        callback = getattr(worker, "_rustwright_page_close_handler", None)
        if callback is None:
            return
        try:
            worker.remove_listener("close", callback)
        except Exception:
            pass
        try:
            delattr(worker, "_rustwright_page_close_handler")
        except AttributeError:
            pass

    def _cache_worker(self, worker: "Worker") -> "Worker":
        target_id = worker._target_id
        previous: Optional[Worker] = None
        if target_id:
            with self._worker_state_lock:
                previous = self._workers.get(target_id)
                self._workers[target_id] = worker
        if previous is not None and previous is not worker:
            self._remove_worker(previous)
            self._drop_worker_close_cleanup(previous)
        if isinstance(worker, Worker) and getattr(worker, "_rustwright_page_close_handler", None) is None:
            def on_close(_closed_worker: "Worker") -> None:
                self._remove_worker(worker)

            setattr(worker, "_rustwright_page_close_handler", on_close)
            try:
                worker.on("close", on_close)
            except Exception:
                if getattr(worker, "_closed", False):
                    self._remove_worker(worker)
        return worker

    def _worker_from_core(self, core: Any) -> "Worker":
        target_id = str(getattr(core, "target_id", "") or "")
        session_id = str(getattr(core, "session_id", "") or "")
        worker: Optional[Worker] = None
        if target_id:
            with self._worker_state_lock:
                existing = self._workers.get(target_id)
            if (
                existing is not None
                and not existing._closed
                and existing._session_id == session_id
            ):
                worker = existing
        if worker is None:
            worker = Worker(core=core, page=self)
        self._cache_worker(worker)
        try:
            self._attach_worker_console_propagation(worker)
        except Error:
            self._remove_worker(worker)
        finally:
            worker._mark_capture_ready()
        return worker

    def _attach_worker_console_propagation(self, worker: "Worker") -> None:
        key = self._worker_forward_key(worker)

        def forward(message: ConsoleMessage) -> None:
            self._dispatch_event_handlers(
                "console",
                message,
                event_sequence=getattr(message, "_event_sequence", None),
            )

        with self._worker_console_forward_lock:
            with self._event_dispatch_condition:
                if not self._event_handlers.get("console") or key in self._worker_console_forwards:
                    return
                self._worker_console_forwards[key] = (worker, forward)
        try:
            worker.on("console", forward)
        except BaseException:
            with self._worker_console_forward_lock:
                if self._worker_console_forwards.get(key) == (worker, forward):
                    self._worker_console_forwards.pop(key, None)
            worker.remove_listener("console", forward)
            raise
        with self._worker_console_forward_lock:
            removed = self._worker_console_forwards.get(key) != (worker, forward)
        if removed:
            worker.remove_listener("console", forward)

    def _detach_worker_console_propagation(self, *, force: bool = False) -> None:
        with self._worker_console_forward_lock:
            with self._event_dispatch_condition:
                if not force and self._event_handlers.get("console"):
                    return
                forwards = list(self._worker_console_forwards.values())
                self._worker_console_forwards.clear()
                drop_close_cleanup = force or not (
                    self._event_handlers.get("console") or self._event_handlers.get("worker")
                )
            for worker, forward in forwards:
                try:
                    worker.remove_listener("console", forward)
                except Exception:
                    pass
        if drop_close_cleanup:
            with self._worker_state_lock:
                workers = list(self._workers.values())
            for worker in workers:
                self._drop_worker_close_cleanup(worker)

    def _attach_existing_worker_console_propagation(self) -> None:
        try:
            workers = self.workers
        except Exception:
            with self._worker_state_lock:
                workers = list(self._workers.values())
        for worker in workers:
            if getattr(worker, "_closed", False):
                self._remove_worker(worker)
                continue
            try:
                self._attach_worker_console_propagation(worker)
            except Exception:
                self._remove_worker(worker)

    def _wait_for_worker_event(
        self,
        matcher: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> "Worker":
        return _wait_for_descriptor_event(
            self,
            "worker",
            matcher,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def expect_worker(self, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> _WorkerEventContextManager:
        return _event_context_manager(self, "worker", predicate, timeout, method="Page.expect_worker")

    def _wait_for_page_cdp_event(
        self,
        method: str,
        predicate: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> Any:
        event_name = {
            "Page.loadEventFired": "load",
            "Page.domContentEventFired": "domcontentloaded",
        }.get(method, method)
        return _wait_for_descriptor_event(
            self,
            event_name,
            predicate,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def _frame_from_navigated_payload(self, params: dict[str, Any]) -> Frame:
        frame_payload = params.get("frame")
        if frame_payload is None:
            frame_id = params.get("frameId")
            if not frame_id:
                return self.main_frame
            frame = self._known_frame_for_id(str(frame_id), None)
            frame._url = str(params.get("url") or frame._url)
            if frame._is_main:
                self._last_url = frame._url
            return frame
        frame_id = None if frame_payload.get("id") is None else str(frame_payload.get("id"))
        url = str(frame_payload.get("url") or "")
        name = str(frame_payload.get("name") or "")
        if not frame_payload.get("parentId"):
            self._main_frame._frame_id = frame_id or self._main_frame._frame_id
            self._last_url = self._main_frame._url = url
            return self.main_frame
        if frame_id is not None:
            cached = self._frame_event_cache.get(frame_id)
            if cached is not None:
                cached._name = name or cached._name
                cached._url = url or cached._url
                cached._detached = False
                return cached
        for frame in self.frames:
            if not frame._is_main and frame_id and frame._frame_id == frame_id:
                frame._name = name or frame._name
                frame._url = url or frame._url
                snapshot = self._snapshot_frame(frame, frame_id=frame_id)
                self._frame_event_cache[frame_id] = snapshot
                return snapshot
            if not frame_id and not frame._is_main and ((url and frame.url == url) or (name and frame.name == name)):
                frame._name = name or frame._name
                frame._url = url or frame._url
                return self._snapshot_frame(frame)
        frame = Frame(self, name=name, url=url, is_main=False, frame_id=frame_id)
        frame._bound_parent = self._known_frame_for_id(str(frame_payload["parentId"]), None)
        if frame_id is not None:
            self._frame_event_cache[frame_id] = frame
        return frame

    def _snapshot_frame(self, frame: Frame, *, frame_id: Optional[str] = None) -> Frame:
        snapshot = Frame(
            self, path=frame._path, name=frame.name, url=frame._url,
            is_main=frame._is_main, frame_id=frame_id or frame._frame_id,
        )
        snapshot._bound_parent = frame._bound_parent
        return snapshot

    def _frame_from_attached_payload(self, payload: dict[str, Any]) -> Frame:
        params = payload.get("params", payload) if isinstance(payload, dict) else {}
        frame_id = None if not isinstance(params, dict) else params.get("frameId")
        frame_id = None if frame_id is None else str(frame_id)
        cached = self._frame_event_cache.get(frame_id) if frame_id is not None else None
        entry = self._cdp_frame_entry_for_id(frame_id) if frame_id is not None else None
        frame = cached or Frame(
            self,
            name=str((entry or {}).get("name") or ""),
            url=str((entry or {}).get("url") or ""),
            frame_id=frame_id,
        )
        snapshot = self._snapshot_frame(frame, frame_id=frame_id)
        parent_id = params.get("parentFrameId") or (entry or {}).get("parentId")
        if parent_id:
            snapshot._bound_parent = self._known_frame_for_id(str(parent_id), None)
        if frame_id is not None:
            self._recent_detachments.pop(frame_id, None)
            self._frame_event_cache[frame_id] = snapshot
        return snapshot

    def _frame_from_detached_payload(self, payload: dict[str, Any]) -> Frame:
        params = payload.get("params", payload) if isinstance(payload, dict) else {}
        frame_id = None if not isinstance(params, dict) else params.get("frameId")
        frame_id = None if frame_id is None else str(frame_id)
        if frame_id is None:
            return Frame(self, detached=True)
        # The event stream and an explicit waiter can observe the same detach.
        cached = self._frame_event_cache.get(frame_id) or self._recent_detachments.get(frame_id)
        if cached is None:
            cached = self._known_frame_for_id(frame_id, None)
            if cached._is_main:
                return Frame(self, frame_id=frame_id, detached=True)
        cached._mark_detached()
        self._recent_detachments[frame_id] = cached
        self._frame_event_cache.pop(frame_id, None)
        if len(self._recent_detachments) > 128:
            self._recent_detachments.pop(next(iter(self._recent_detachments)), None)
        return cached

    def _wait_for_frame_lifecycle_event(
        self,
        event: str,
        method: str,
        predicate: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        reject_on_close: bool = True,
    ) -> Frame:
        return _wait_for_descriptor_event(
            self,
            event,
            predicate,
            timeout=timeout,
            waiter=waiter,
            reject_on_close=reject_on_close,
        )

    def _frame_from_watched_navigation(self, event):
        info = event["frame"]
        if not info["parentId"]:
            return self._frame_from_navigated_payload(event)
        frame_id = info["id"]
        frame = self._frame_event_cache.get(frame_id)
        if frame is None:
            frame = next((f for f in self._frame_object_cache.values() if f._frame_id == frame_id), None)
        if frame is None:
            frame = Frame(self, frame_id=frame_id)
        frame._name, frame._url = info["name"], info["url"]
        frame._bound_parent = self._known_frame_for_id(str(info["parentId"]), None)
        if event["detached"]:
            frame._mark_detached()
        return frame

    def wait_for_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> Any:
        _check_event_owner(self, timeout)
        if event in _NETWORK_EVENTS:
            with _NetworkWait(self, event, predicate, timeout) as wait:
                pass
            return wait.value
        if event == "console":
            if not self._event_handlers.get("console") and not self._workers:
                return self._wait_for_console_event(predicate, timeout=timeout)
            with _event_context_manager(self, "console", predicate, timeout) as event_info:
                pass
            return event_info.value
        if event == "dialog":
            with _event_context_manager(self, "dialog", predicate, timeout) as event_info:
                pass
            return event_info.value
        if event == "pageerror":
            return self._wait_for_page_error_event(predicate, timeout=timeout)
        if event == "download":
            return self._wait_for_download_event(predicate, timeout=timeout)
        if event == "filechooser":
            return self._wait_for_file_chooser_event(predicate, timeout=timeout)
        if event == "popup":
            return self._wait_for_popup_event(predicate, timeout=timeout)
        if event == "websocket":
            return self._wait_for_websocket_event(predicate, timeout=timeout)
        if event == "worker":
            return self._wait_for_worker_event(predicate, timeout=timeout)
        if event == "load":
            return self._wait_for_page_cdp_event("Page.loadEventFired", predicate, timeout=timeout)
        if event == "domcontentloaded":
            return self._wait_for_page_cdp_event("Page.domContentEventFired", predicate, timeout=timeout)
        if event == "framenavigated":
            return _DocumentWait(self, "event", None, timeout, predicate).run()
        if event == "frameattached":
            return self._wait_for_frame_lifecycle_event("frameattached", "Page.frameAttached", predicate, timeout=timeout)
        if event == "framedetached":
            return self._wait_for_frame_lifecycle_event("framedetached", "Page.frameDetached", predicate, timeout=timeout)
        if event == "close":
            with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
                pass
            return event_info.value
        if event == "crash":
            with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
                pass
            return event_info.value
        with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
            pass
        return event_info.value

    def expect_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> Any:
        if event == "request":
            return self.expect_request(predicate, timeout=timeout)
        if event == "response":
            return self.expect_response(predicate, timeout=timeout)
        if event in {"requestfinished", "requestfailed"}:
            return _event_context_manager(self, event, predicate, timeout)
        if event == "console":
            return _event_context_manager(self, "console", predicate, timeout)
        if event == "dialog":
            return _event_context_manager(self, "dialog", predicate, timeout)
        if event == "pageerror":
            return _event_context_manager(self, "pageerror", predicate, timeout)
        if event == "download":
            return self.expect_download(predicate, timeout=timeout)
        if event == "filechooser":
            return self.expect_file_chooser(predicate, timeout=timeout)
        if event == "popup":
            return self.expect_popup(predicate, timeout=timeout)
        if event == "websocket":
            return self.expect_websocket(predicate, timeout=timeout)
        if event == "worker":
            return self.expect_worker(predicate, timeout=timeout)
        if event == "load":
            return _event_context_manager(self, "load", predicate, timeout)
        if event == "domcontentloaded":
            return _event_context_manager(self, "domcontentloaded", predicate, timeout)
        if event == "framenavigated":
            return _FrameNavigationEvent(self, predicate, timeout)
        if event == "frameattached":
            return _event_context_manager(self, event, predicate, timeout)
        if event == "framedetached":
            return _event_context_manager(self, event, predicate, timeout)
        if event == "close":
            return _LocalEventContextManager(self, event, predicate, timeout)
        if event == "crash":
            return _LocalEventContextManager(self, event, predicate, timeout)
        return _LocalEventContextManager(self, event, predicate, timeout)

    def route(
        self,
        url: Any,
        handler: Callable[..., Any],
        *,
        times: Optional[int] = None,
    ) -> None:
        _validate_url_glob(self._base_url, url, method="Page.route")
        self._add_route_registration(_RouteRegistration(url, handler, _normalize_route_times(times), self._base_url))

    def _add_route_registration(self, registration: _RouteRegistration) -> None:
        # Serialize activation with the listener disabling Fetch after the last route.
        with self._active_route_condition:
            self._routes.append(registration)
            self._update_user_routes()
            self._ensure_route_thread()

    def _remove_route_registrations(
        self,
        registrations: list[_RouteRegistration],
        *,
        behavior: Optional[str] = None,
    ) -> None:
        registration_ids = {id(registration) for registration in registrations}
        if not registration_ids:
            return
        self._routes = [registration for registration in self._routes if id(registration) not in registration_ids]
        self._update_user_routes()
        if _unroute_all_should_wait(behavior):
            self._wait_for_route_handlers()
        self._disable_fetch_if_no_active_routes()

    def _has_active_routes(self) -> bool:
        return any(registration.active for registration in self._routes)

    def _update_user_routes(self) -> None:
        with self._active_route_condition:
            active = any(not r.internal and r.active for r in self._routes)
            self._core.set_network_routes(active)
            if active != getattr(self, "_ordered_routes", False):
                emitter = _network_emitter(self)
                if active:
                    emitter.add("_route", self._route_loop)
                else:
                    emitter.remove("_route", self._route_loop)
                self._ordered_routes = active

    @_internal_calls
    def _enable_fetch_for_current_handlers(self) -> None:
        has_routes = self._has_active_routes()
        if not has_routes and not self._fetch_auth_enabled:
            if self._fetch_enabled or self._fetch_cache_disabled:
                self._disable_fetch()
            return
        cache_disabled = has_routes if has_routes != self._fetch_cache_disabled else None
        cache_ok = _call(
            self._core.enable_fetch,
            json_module_dumps([{"urlPattern": "*"}]),
            self._default_timeout,
            self._fetch_auth_enabled,
            cache_disabled,
            self._installing_popup_listeners,
        )
        self._fetch_enabled = has_routes
        if cache_ok:
            self._fetch_cache_disabled = has_routes
        if not has_routes:
            self._redirect_headers.clear()

    @_internal_calls
    def _disable_fetch(self, *, force_cache_reset: bool = False, timeout_ms: Optional[float] = None) -> None:
        cache_disabled = False if force_cache_reset or self._fetch_cache_disabled else None
        try:
            _call(self._core.disable_fetch, self._default_timeout if timeout_ms is None else timeout_ms, cache_disabled)
            self._fetch_cache_disabled = False
        finally:
            self._fetch_enabled = False
            self._redirect_headers.clear()

    def _disable_fetch_if_no_active_routes(self) -> None:
        if self._has_active_routes():
            return
        with self._active_route_condition:
            if self._active_route_handlers > 0 or self._has_active_routes() or not self._event_listeners_active():
                return
            if self._fetch_enabled or self._fetch_cache_disabled:
                self._enable_fetch_for_current_handlers()

    def _remember_redirect_headers(self, request_id: str, headers_json: str) -> None:
        # Keep the caller's array. Each hop restores its own protected headers.
        with self._active_route_condition:
            if not self._fetch_enabled or not self._event_listeners_active():
                return
            self._redirect_headers[request_id] = headers_json
            if len(self._redirect_headers) > 256:
                self._redirect_headers.pop(next(iter(self._redirect_headers)))

    def _begin_route_handler(self) -> None:
        with self._active_route_condition:
            self._active_route_handlers += 1

    def _end_route_handler(self) -> None:
        with self._active_route_condition:
            self._active_route_handlers = max(0, self._active_route_handlers - 1)
            self._active_route_condition.notify_all()

    def _wait_for_route_handlers(self) -> None:
        if threading.current_thread() is self._route_thread:
            return
        with self._active_route_condition:
            while self._active_route_handlers > 0:
                hand_over()
                self._active_route_condition.wait(timeout=0.05)

    @_internal_calls
    def _auth_loop(self) -> None:
        while self._event_listeners_active() and self._fetch_auth_enabled:
            if self._proxy_auth_credentials is None and self._http_auth_credentials is None:
                _sleep(0.05)
                continue
            try:
                payload = json.loads(_call(self._auth_waiter.wait, 500.0))
            except TimeoutError:
                continue
            except Error:
                break
            request_id = str(payload.get("requestId") or "")
            if not request_id:
                continue
            if payload.get("_event") == "requestPaused":
                if self._has_active_routes():
                    continue
                try:
                    _call(self._core.fetch_continue, request_id, None, None, None, None, self._default_timeout)
                except Error:
                    break
                continue
            challenge = payload.get("authChallenge") if isinstance(payload.get("authChallenge"), dict) else {}
            source = str(challenge.get("source") or "").lower()
            credentials: Optional[tuple[str, str]]
            if source == "proxy":
                credentials = self._proxy_auth_credentials
            else:
                http_credentials = self._http_auth_credentials
                if http_credentials is None:
                    credentials = None
                else:
                    username, password, origin = http_credentials
                    challenge_origin = challenge.get("origin")
                    if origin is not None and _url_origin(str(challenge_origin or "")) != origin:
                        credentials = None
                    else:
                        credentials = (username, password)
            if credentials is None:
                try:
                    _call(
                        self._core.fetch_continue_auth_response,
                        request_id,
                        "CancelAuth",
                        self._default_timeout,
                    )
                except Error:
                    break
                continue
            username, password = credentials
            try:
                _call(
                    self._core.fetch_continue_with_auth,
                    request_id,
                    username,
                    password,
                    self._default_timeout,
                )
            except Error:
                break

    def route_from_har(
        self,
        har: str | Path,
        *,
        url: Any = None,
        not_found: Optional[str] = None,
        update: Optional[bool] = None,
        update_content: Optional[str] = None,
        update_mode: Optional[str] = None,
    ) -> None:
        url = "**/*" if url is None else url
        _validate_url_glob(self._base_url, url, method="Page.route_from_har")
        update_enabled = bool(update)
        if update_enabled:
            har_path = str(har)
            content_mode = _normalize_har_content_mode(
                update_content,
                path=har_path,
                allow_omit=True,
                label="Page.route_from_har: options.content",
            )
            har_mode = _normalize_har_mode(update_mode, label="Page.route_from_har: options.mode")
            _load_feature("har")
            self._har_recordings.append((har_path, url, content_mode, har_mode))
            self.on("request", lambda _: None)
            self.on("response", lambda _: None)
            return
        handler = _make_har_route_handler(
            har,
            not_found=not_found,
            update=update_enabled,
            method="Page.route_from_har",
        )
        self._add_route_registration(
            _RouteRegistration(url, handler, base_url=self._base_url, sees_redirect_hops=True)
        )

    def unroute(self, url: Any, handler: Optional[Callable[..., Any]] = None) -> None:
        removed: list[_RouteRegistration] = []
        kept_routes: list[_RouteRegistration] = []
        for registration in self._routes:
            if (
                registration.scope == "page"
                and registration.matcher == url
                and (handler is None or registration.handler == handler)
            ):
                removed.append(registration)
            else:
                kept_routes.append(registration)
        self._routes = kept_routes
        self._update_user_routes()
        self._disable_fetch_if_no_active_routes()
        _raise_first_route_handler_error("Page.unroute", removed)

    def _ensure_route_thread(self) -> None:
        existing = self._route_thread
        if existing is not None and existing.is_alive():
            if not self._fetch_enabled:
                self._enable_fetch_for_current_handlers()
            return
        self._route_waiter = self._core.route_event_waiter()
        self._enable_fetch_for_current_handlers()
        thread = threading.Thread(target=self._route_loop, daemon=True, name="rustwright-route-listener")
        self._route_thread = thread
        thread.start()

    def _route_loop(self) -> None:
        def update_fetch() -> bool:
            try:
                self._disable_fetch_if_no_active_routes()
            except Error:
                # Stop on a failed transition, just as on a failed waiter.
                return False
            return True

        listening = True
        while listening and self._event_listeners_active():
            if not self._fetch_enabled:
                _sleep(0.05)
                continue
            try:
                payload = json.loads(_call(self._route_waiter.wait, 500.0))
            except TimeoutError:
                # Another page can consume the last use of a shared context route.
                listening = update_fetch()
                continue
            except Error:
                break
            self._begin_route_handler()
            try:
                try:
                    request = _request_from_route_payload(payload, self)
                except TimeoutError:
                    # A stalled listener must not leave Fetch paused indefinitely.
                    try:
                        _internal_calls(_call)(
                            self._core.fetch_fail, payload["route_request_id"], "TimedOut", self._default_timeout,
                        )
                    except Error:
                        pass
                    continue
                except Error:
                    break
                route = Route(
                    self,
                    str(payload.get("route_request_id") or ""),
                    request,
                    original_headers=payload.get("original_headers"),
                    redirected_request_id=payload.get("redirected_request_id"),
                )
                if route._redirected_request_id is not None:
                    route._redirect_headers_json = self._redirect_headers.pop(route._redirected_request_id, None)
                if request.url.partition("#")[0].endswith("/favicon.ico"):
                    try:
                        _internal_calls(route.abort)("aborted")
                    except Error:
                        pass
                    continue
                if request.method == "OPTIONS":
                    try:
                        if _call(
                            self._core.fetch_fulfill_preflight,
                            route._route_request_id,
                            request.method,
                            list(route._original_headers.items()),
                            self._default_timeout,
                        ):
                            continue
                    except Error as exc:
                        if self._closed or _is_ignorable_route_error(exc):
                            continue
                        raise
                unhandled_handler_error = False
                for registration in list(reversed(self._routes)):
                    if route._redirected_request_id is not None and not registration.sees_redirect_hops:
                        continue
                    if not registration.matches(request):
                        continue
                    if not registration.consume():
                        continue
                    if registration.times == 0:
                        self._update_user_routes()
                        if registration.scope == "context" and self._context is not None:
                            for page in self._context.pages:
                                if page is not self:
                                    page._update_user_routes()
                    route._prepare_for_handler(internal=registration.internal)
                    if (
                        not registration.internal
                        and request._pause_id is not None
                        and request._route_pin is None
                    ):
                        request._route_pin = self._core.network_user_route(request._pause_id)
                    token = _ROUTE_DISPATCH_PAGE.set(self)
                    try:
                        invoke = self._invoke_route_handler
                        if registration.internal:
                            invoke = _internal_calls(invoke)
                        invoke(registration.handler, route, route.request)
                    except Exception as exc:
                        if route._fallback_requested:
                            continue
                        if not route._handled:
                            registration.record_handler_error(exc)
                            unhandled_handler_error = True
                        break
                    finally:
                        _ROUTE_DISPATCH_PAGE.reset(token)
                    if route._handled:
                        break
                    if route._fallback_requested:
                        continue
                    break
                if not route._handled and not unhandled_handler_error:
                    try:
                        route._continue_after_fallback()
                    except Error as exc:
                        if self._closed or _is_ignorable_route_error(exc):
                            continue
                        raise
            finally:
                # The route loop may wait indefinitely for the next pause.
                request = route = payload = None
                self._end_route_handler()
                listening = update_fetch()

    def _matching_route_registrations(self, request: Request) -> list[_RouteRegistration]:
        registrations = []
        for registration in reversed(self._routes):
            if registration.matches(request):
                registrations.append(registration)
        return registrations

    def _invoke_route_handler(self, handler: Callable[..., Any], route: Route, request: Request) -> None:
        try:
            parameters = inspect.signature(handler).parameters
        except (TypeError, ValueError):
            handler(route, request)
            return
        positional = [
            parameter
            for parameter in parameters.values()
            if parameter.kind in (parameter.POSITIONAL_ONLY, parameter.POSITIONAL_OR_KEYWORD)
        ]
        if len(positional) <= 1 and not any(
            parameter.kind == parameter.VAR_POSITIONAL for parameter in parameters.values()
        ):
            handler(route)
        else:
            handler(route, request)

    def wait_for_load_state(
        self,
        state: str = "load",
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        _DocumentWait(self, "state", state, timeout).run()

    def set_content(
        self,
        html: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        wait_until: Optional[str] = None,
    ) -> None:
        html = _normalize_required_string_argument(
            html,
            method="Page.set_content",
            name="html",
            missing_type_error="Frame.set_content() missing 1 required positional argument: 'html'",
        )
        timeout_ms = _navigation_timeout_for_method(self, timeout, method="Page.set_content")
        normalized_state = _normalize_lifecycle_state(wait_until, label="wait_until", method="Page.set_content")
        self._set_content(html, normalized_state, timeout_ms, "Page.set_content")

    def _set_content(self, html, normalized_state, timeout_ms, method):
        trace_params = None
        if self._context is not None and self._context.tracing._recording:
            trace_params = {"html": html, "timeout": timeout_ms, "waitUntil": normalized_state}
        call_id = self._trace_begin_action("setContent", trace_params)
        try:
            _call(self._core.set_content, html, normalized_state, timeout_ms, None, method, **_action_cancel_kwargs())
            self._slow_mo()
        except Exception as exc:
            self._trace_end_action(call_id, error=exc)
            raise
        self._trace_end_action(call_id)

    def _add_init_script_source(self, source: str, *, run_immediately: bool = False) -> None:
        _call(
            self._core.add_init_script, source, self._default_timeout, bool(run_immediately),
            self._installing_popup_listeners,
        )

    def add_init_script(self, script: Optional[str] = None, *, path: Optional[str] = None) -> None:
        self._add_init_script_source(
            _read_script(script=script, path=path, missing_message="Either path or script parameter must be specified")
        )

    def expose_function(self, name: str, callback: Callable[..., Any]) -> None:
        binding_name = _normalize_string_option(name, method="Page.expose_function", name="name")
        if self._context is not None and self._context._has_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered in the browser context')
        self._expose_binding(
            binding_name,
            callback,
            needs_source=False,
        )

    def expose_binding(self, name: str, callback: Callable[..., Any], *, handle: Optional[bool] = None) -> None:
        binding_name = _normalize_string_option(name, method="Page.expose_binding", name="name")
        if self._context is not None and self._context._has_binding_name(binding_name):
            raise Error(f'Function "{binding_name}" has been already registered in the browser context')
        wants_handle = (
            False
            if handle is None
            else _normalize_boolean_option(handle, method="Page.expose_binding", name="needs_handle")
        )
        self._expose_binding(binding_name, callback, needs_source=True, wants_handle=wants_handle)

    def _has_page_owned_binding_name(self, name: str) -> bool:
        return name in self._bindings and name not in self._context_binding_names

    def _install_context_binding(
        self,
        name: str,
        callback: Callable[..., Any],
        *,
        needs_source: bool,
        wants_handle: bool,
    ) -> None:
        if name in self._bindings and name not in self._context_binding_names:
            raise Error(f'Function "{name}" has been already registered')
        self._context_binding_names.add(name)
        self._expose_binding(
            name,
            callback,
            needs_source=needs_source,
            wants_handle=wants_handle,
            allow_existing=True,
        )

    def _expose_binding(
        self,
        name: str,
        callback: Callable[..., Any],
        *,
        needs_source: bool,
        wants_handle: bool = False,
        allow_existing: bool = False,
    ) -> None:
        binding_name = str(name)
        if binding_name in self._bindings and not allow_existing:
            raise Error(f'Function "{binding_name}" has been already registered')
        self._bindings[binding_name] = (callback, needs_source, wants_handle)
        endpoint = self._ensure_binding_server()
        dispatch_name = self._ensure_binding_dispatcher()
        source = _binding_install_script(
            binding_name,
            endpoint,
            dispatch_name,
            seq_name=self._binding_seq_name,
            callbacks_name=self._binding_callbacks_name,
            resolve_name=self._binding_resolve_name,
            handle_store_name=self._binding_handles_name,
            handle_marker_name=self._binding_handle_marker_name,
            handle=wants_handle,
        )
        self._add_init_script_source(source, run_immediately=True)

    def _ensure_binding_server(self) -> str:
        if self._binding_endpoint:
            return self._binding_endpoint

        server = _api._BindingServer(self._handle_binding_payload)
        self._binding_server = server
        self._binding_endpoint = server.endpoint
        return self._binding_endpoint

    def _ensure_binding_dispatcher(self) -> str:
        if self._binding_dispatch_name:
            return self._binding_dispatch_name
        self._binding_dispatch_name = _page_internal_global("bindingDispatch")
        _call(
            self._core.add_binding, self._binding_dispatch_name, self._default_timeout, self._installing_popup_listeners,
        )
        self._binding_dispatch_waiter = self._core.binding_event_waiter(self._binding_dispatch_name)
        thread = threading.Thread(target=self._binding_dispatch_loop, daemon=True, name="rustwright-binding-dispatch")
        self._binding_dispatch_thread = thread
        thread.start()
        return self._binding_dispatch_name

    def _binding_dispatch_loop(self) -> None:
        while self._event_listeners_active():
            try:
                raw_payload = self._binding_dispatch_waiter.wait(500.0)
            except TimeoutError:
                continue
            except Error:
                if self._closed:
                    break
                continue
            except Exception:
                break
            payload: Any = None
            source_frame: Frame = self.main_frame
            try:
                payload = json.loads(raw_payload)
                callback_id = str(payload.get("id") or "")
                if isinstance(payload, dict):
                    source_frame = self._binding_callback_frame(payload)
                response = self._handle_binding_payload(payload)
            except Exception as exc:
                callback_id = str(payload.get("id") or "") if isinstance(payload, dict) else ""
                response = {"ok": False, "error": str(exc)}
            if not callback_id:
                continue
            try:
                self._resolve_binding_callback(source_frame, callback_id, response)
            except Error:
                if self._closed:
                    break

    @_internal_calls
    def _resolve_binding_callback(self, frame: Frame, callback_id: str, response: Dict[str, Any]) -> None:
        expression = "([name, id, response]) => globalThis[name]?.(id, response)"
        arg_json = json.dumps([self._binding_resolve_name, callback_id, response])
        if frame._is_main:
            _call(self._core.evaluate, expression, arg_json, self._default_timeout)
            return
        frame.evaluate(expression, [self._binding_resolve_name, callback_id, response])

    @_internal_calls
    def _binding_callback_frame(self, payload: Dict[str, Any]) -> Frame:
        callback_source = payload.get("callbackSource")
        if not isinstance(callback_source, dict):
            return self._binding_source_frame(payload)
        callback_payload = {"source": callback_source}
        return self._binding_source_frame(callback_payload)

    def _handle_binding_payload(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        binding_name = str(payload.get("name") or "")
        callback_info = self._bindings.get(binding_name)
        if callback_info is None:
            raise Error(f"binding {binding_name!r} is not registered")
        callback, needs_source, wants_handle = callback_info
        args = list(payload.get("args") or [])
        source_frame = self._binding_source_frame(payload)
        if wants_handle:
            args = [self._binding_handle_from_payload(args, source_frame)]
        if needs_source:
            result = callback(
                {"page": self, "frame": source_frame, "context": self._context},
                *args,
            )
        else:
            result = callback(*args)
        json.dumps(result)
        return {"ok": True, "value": result}

    @_internal_calls
    def _binding_source_frame(self, payload: Dict[str, Any]) -> Frame:
        source = payload.get("source")
        if not isinstance(source, dict):
            return self.main_frame
        if source.get("isMainFrame"):
            return self.main_frame
        source_url = str(source.get("url") or "")
        source_name = str(source.get("name") or "")
        frame_index = source.get("frameIndex")
        if isinstance(frame_index, (int, float)) and int(frame_index) >= 0:
            frame = self._frame_from_path((_frame_at(int(frame_index)),), live=True)
            frame._name = source_name
            frame._url = source_url
            return frame
        if not source_url and not source_name:
            return self.main_frame
        for frame in list(self._frame_object_cache.values()):
            if frame._is_main:
                continue
            frame_url = frame._url
            frame_name = frame.name
            url_matches = bool(source_url) and frame_url == source_url
            name_matches = bool(source_name) and frame_name == source_name
            if url_matches and (not source_name or name_matches):
                return frame
        return self.main_frame

    @_internal_calls
    def _binding_handle_from_payload(self, args: list[Any], source_frame: Frame) -> JSHandle:
        if len(args) != 1 or not isinstance(args[0], dict):
            raise Error("expose_binding(handle=True) expects exactly one handle argument")
        handle_id = args[0].get(self._binding_handle_marker_name)
        if not handle_id:
            raise Error("expose_binding(handle=True) missing handle payload")
        return source_frame.evaluate_handle(
            """([storeName, handleId]) => {
            const store = globalThis[storeName];
            if (!store || !store.has(handleId)) throw new Error('binding handle is no longer available');
            const value = store.get(handleId);
            store.delete(handleId);
            return value;
            }""",
            [self._binding_handles_name, str(handle_id)],
        )

    def _navigation_referer(self, url: str, referer: Optional[str], method: str, state: str) -> Optional[str]:
        if referer is not None:
            referer = _normalize_string_option(referer, method=method, name="referer")
            header = self._core.extra_referer
            if header is not None and header != referer:
                _call(self._core.goto_error, method, url, state, 0, '"referer" is already specified as extra HTTP header')
        return referer

    def set_extra_http_headers(self, headers: Dict[str, str]) -> None:
        normalized = _normalize_set_extra_http_headers(
            headers,
            method="Page.set_extra_http_headers",
        )
        _call(self._core.set_extra_http_headers, json.dumps(normalized), self._setup_timeout())

    def _set_bypass_service_worker(self, enabled: bool) -> None:
        _call(self._core.set_bypass_service_worker, bool(enabled), self._default_timeout)

    def _block_service_workers(self) -> None:
        if self._service_workers_blocked:
            return
        self._set_bypass_service_worker(True)
        self.add_init_script(_SERVICE_WORKERS_BLOCK_SCRIPT)
        try:
            self.evaluate(_SERVICE_WORKERS_BLOCK_SCRIPT)
        except Error:
            pass
        self._service_workers_blocked = True

    def set_viewport_size(self, viewport_size: Dict[str, int]) -> None:
        normalized = _normalize_size_option(
            viewport_size,
            method="Page.set_viewport_size",
            name="viewport_size",
            field_prefix="viewportSize",
        )
        _call_with_method_prefix(
            "Page.set_viewport_size", self._core.set_viewport_size,
            normalized["width"], normalized["height"], self._setup_timeout(),
        )
        self._viewport_size = normalized

    def _ensure_touch_enabled(self, method: str) -> None:
        if not self._has_touch:
            if method == "Touchscreen.tap":
                raise Error("Touchscreen.tap: hasTouch must be enabled on the browser context before using the touchscreen.")
            raise Error(f"{method}: The page does not support tap. Use hasTouch context option to enable touch support.")

    def emulate_media(
        self,
        *,
        color_scheme: Optional[str] = None,
        reduced_motion: Optional[str] = None,
        forced_colors: Optional[str] = None,
        contrast: Optional[str] = None,
        media: Optional[str] = None,
    ) -> None:
        changes = _clean_options({
            "color_scheme": color_scheme, "reduced_motion": reduced_motion,
            "forced_colors": forced_colors, "contrast": contrast,
        })
        _normalize_context_environment_options(changes, method="Page.emulate_media")
        if media is not None:
            changes["media"] = _normalize_choice_option(
                media, method="Page.emulate_media", name="media", allowed={"screen", "print"},
                choices="screen|print|no-override", no_override=True,
            )
        _call(self._core.set_emulated_media, json.dumps(changes), self._default_timeout)

    def _evaluate_with_method(self, expression: str, arg: Any = None, *, method: str) -> Any:
        expression = _normalize_string_option(expression, method=method, name="expression")
        call_id = None
        dialog_operation_release = self._begin_dialog_operation()
        try:
            try:
                console_marker = self._console_dispatch_marker_if_listening()
                trace_params = None
                if self._context is not None and self._context.tracing._recording:
                    trace_params = {"expression": expression, "arg": arg}
                call_id = self._trace_begin_action("evaluate", trace_params)
                self._maybe_start_transient_popup_adoption(expression)
                observation_start = self._observation_start("frameattached", "framenavigated", "framedetached")
                value = _evaluate_value(self, self._main_frame, expression, arg, method)
            finally:
                dialog_operation_release()
        except BaseException as exc:
            self._trace_end_action(call_id, error=exc)
            raise
        self._trace_end_action(call_id, result={"value": value})
        self._settle_console_dispatch_after_action(console_marker)
        if observation_start is not None:
            self._settle_observations(observation_start)
        return value

    def evaluate(self, expression: str, arg: Any = None) -> Any:
        return self._evaluate_with_method(expression, arg, method="Page.evaluate")

    def _evaluate_handle_with_timeout(
        self,
        expression: str,
        arg: Any = None,
        *,
        timeout_ms: Optional[float] = None,
        method: str = "Page.evaluate_handle",
    ) -> JSHandle:
        expression = _normalize_string_option(expression, method=method, name="expression")
        return _evaluate_value(self, self._main_frame, expression, arg, method, by_value=False, timeout=timeout_ms)

    def evaluate_handle(self, expression: str, arg: Any = None) -> JSHandle:
        return self._evaluate_handle_with_timeout(expression, arg)

    def wait_for_function(
        self,
        expression: str,
        *,
        arg: Any = None,
        timeout: Optional[_Milliseconds] = None,
        polling: Any = None,
    ) -> JSHandle:
        if expression is None:
            raise TypeError("Frame.wait_for_function() missing 1 required positional argument: 'expression'")
        return self._main_frame._wait_for_function(
            expression, arg=arg, timeout=timeout, polling=polling, method="Page.wait_for_function"
        )

    def add_script_tag(
        self,
        *,
        url: Optional[str] = None,
        path: Optional[Union[str, Path]] = None,
        content: Optional[str] = None,
        type: Optional[str] = None,
    ) -> "ElementHandle":
        source = _read_script_tag_source(content=content, path=path, url=url, method="Page.add_script_tag")
        script_type = None if type is None else _normalize_string_option(type, method="Page.add_script_tag", name="type")
        installed = self.evaluate(
            """([source, url, scriptType]) => new Promise((resolve, reject) => {
            const script = document.createElement('script');
            if (scriptType) script.type = scriptType;
            if (url) {
              script.onload = () => resolve(true);
              script.onerror = () => reject(new Error(`Failed to load script ${url}`));
              script.src = url;
            } else {
              script.textContent = source || '';
            }
            document.head.appendChild(script);
            if (!url) {
              const marker = `__rustwrightInlineScriptProbe_${Math.random().toString(36).slice(2)}`;
              const probe = document.createElement('script');
              probe.textContent = `globalThis[${JSON.stringify(marker)}] = true;`;
              document.head.appendChild(probe);
              const installed = globalThis[marker] === true;
              try { delete globalThis[marker]; } catch (_) {}
              try { probe.remove(); } catch (_) {}
              resolve(installed);
            }
            })""",
            [source, url, script_type],
        )
        if url is None and installed is not True:
            raise Error("Page.add_script_tag: Executing inline script violates the page Content Security Policy")
        return _element_handle_from_locator(self.locator("script").last)

    def add_style_tag(
        self,
        *,
        url: Optional[str] = None,
        path: Optional[Union[str, Path]] = None,
        content: Optional[str] = None,
    ) -> "ElementHandle":
        source = _read_style_tag_source(content=content, path=path, url=url, method="Page.add_style_tag")
        self.evaluate(
            """([source, url]) => new Promise((resolve, reject) => {
            const node = document.createElement(url ? 'link' : 'style');
            if (url) {
              node.rel = 'stylesheet';
              node.onload = () => resolve(true);
              node.onerror = () => reject(new Error(`Failed to load stylesheet ${url}`));
              node.href = url;
            } else {
              node.textContent = source || '';
            }
            document.head.appendChild(node);
            if (!url) resolve(true);
            })""",
            [source, url],
        )
        return _element_handle_from_locator(self.locator("link[rel='stylesheet'],style").last)

    def title(self) -> str:
        if self._closed:
            raise TargetClosedError(f"Page.title: {_TARGET_CLOSED_MESSAGE}")
        return _call_with_method_prefix("Page.title", self._core.title, self._default_timeout)

    def content(self, *, include_shadow: Optional[bool] = None) -> str:
        """Return the page HTML, optionally including open shadow roots as templates."""
        shadow = _normalize_action_boolean(include_shadow, method="Page.content", name="include_shadow")
        return _call_with_method_prefix("Page.content", self._core.content, bool(shadow))

    def locator(
        self,
        selector: str,
        *,
        has_text: Any = None,
        has_not_text: Any = None,
        has: Optional["Locator"] = None,
        has_not: Optional["Locator"] = None,
    ) -> "Locator":
        return _apply_locator_options(
            Locator(self, selector),
            {"has_text": has_text, "has_not_text": has_not_text, "has": has, "has_not": has_not},
        )

    def _selector_locator(self, selector: str, options: Optional[dict[str, Any]] = None) -> tuple[Locator, _Lookup]:
        locator = self.locator(selector)
        return locator._for_lookup("Page", options)

    def eval_on_selector(self, selector: str, expression: str, arg: Any = None, *, strict: Optional[bool] = None) -> Any:
        selector = _normalize_selector_option(selector, method="Page.eval_on_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._evaluate_with_method(
            expression,
            arg,
            method="Page.eval_on_selector", lookup_selector=selector,
            lookup=lookup,
        )

    def eval_on_selector_all(self, selector: str, expression: str, arg: Any = None) -> Any:
        selector = _normalize_selector_option(selector, method="Page.eval_on_selector_all")
        return self.locator(selector)._evaluate_all_with_method(
            expression,
            arg,
            method="Page.eval_on_selector_all",
        )

    def dispatch_event(
        self,
        selector: str,
        type: str,
        event_init: Optional[dict[str, Any]] = None,
        *,
        timeout: Optional[_Milliseconds] = None,
        strict: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Page.dispatch_event",
            missing_type_error="Frame.dispatch_event() missing 1 required positional argument: 'selector'",
        )
        type = _normalize_required_string_argument(
            type,
            method="Page.dispatch_event",
            name="type",
            missing_type_error="Frame.dispatch_event() missing 1 required positional argument: 'type'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.dispatch_event")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._dispatch_event(type, event_init, timeout=timeout, lookup=lookup)

    def get_attribute(
        self,
        selector: str,
        name: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(
            selector,
            method="Page.get_attribute",
            missing_type_error="Frame.get_attribute() missing 1 required positional argument: 'selector'",
        )
        name = _normalize_required_string_argument(
            name,
            method="Page.get_attribute",
            name="name",
            missing_type_error="Frame.get_attribute() missing 1 required positional argument: 'name'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.get_attribute")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._get_attribute(name, timeout=timeout, lookup=lookup)

    def inner_html(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(
            selector,
            method="Page.inner_html",
            missing_type_error="Frame.inner_html() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.inner_html")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._inner_html(timeout=timeout, lookup=lookup)

    def query_selector(self, selector: str, *, strict: Optional[bool] = None) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="Page.query_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._ensure_single("query_selector", lookup=lookup)
        return _element_handle_from_locator(locator, lookup=lookup) if locator.count() > 0 else None

    def query_selector_all(self, selector: str) -> list["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="Page.query_selector_all")
        locator, _ = self._selector_locator(selector, {"strict": False})
        return locator.element_handles()

    def wait_for_selector(
        self,
        selector: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        state: Optional[str] = None,
        strict: Optional[bool] = None,
    ) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(
            selector,
            method="Page.wait_for_selector",
            missing_type_error="Frame.wait_for_selector() missing 1 required positional argument: 'selector'",
        )
        state = _normalize_wait_for_selector_state(state, method="Page.wait_for_selector")
        timeout = _default_timeout_for_method(self, timeout, method="Page.wait_for_selector")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._wait_for(state=state, timeout=timeout, lookup=lookup, return_handle=True)

    def click(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        strict: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Page.click", locals()).run()

    def dblclick(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Page.dblclick", locals()).run()

    def fill(
        self,
        selector: str,
        value: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Page.fill",
            missing_type_error="Frame.fill() missing 1 required positional argument: 'selector'",
        )
        value = _normalize_required_string_argument(
            value,
            method="Page.fill",
            name="value",
            missing_type_error="Frame.fill() missing 1 required positional argument: 'value'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.fill")
        action_options = _clean_options(
            {"no_wait_after": no_wait_after, "strict": strict, "force": force}
        )
        call_id = self._trace_begin_action(
            "fill",
            {
                "selector": selector,
                "value": value,
                "timeout": timeout,
                **action_options,
            },
        )
        try:
            locator, lookup = self._selector_locator(selector, {"strict": strict})
            locator._fill_impl(
                value,
                timeout=timeout,
                no_wait_after=no_wait_after,
                force=force,
                lookup=lookup,
            )
        except Exception as exc:
            self._trace_end_action(call_id, error=exc)
            raise
        self._trace_end_action(call_id)

    def type(
        self,
        selector: str,
        text: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Page.type",
            missing_type_error="Frame.type() missing 1 required positional argument: 'selector'",
        )
        text = _normalize_required_string_argument(
            text,
            method="Page.type",
            name="text",
            missing_type_error="Frame.type() missing 1 required positional argument: 'text'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.type")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._type(
            text,
            delay=delay,
            timeout=timeout,
            no_wait_after=no_wait_after,
            lookup=lookup,
        )

    def press(
        self,
        selector: str,
        key: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
    ) -> None:
        method = "Page.press"
        no_wait_after = _normalize_action_boolean(no_wait_after, method=method, name="no_wait_after")
        selector = _normalize_selector_option(
            selector,
            method=method,
            missing_type_error="Frame.press() missing 1 required positional argument: 'selector'",
        )
        key = _normalize_required_string_argument(
            key,
            method=method,
            name="key",
            missing_type_error="Frame.press() missing 1 required positional argument: 'key'",
        )
        timeout = _default_timeout_for_method(self, timeout, method=method)
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._press(key, delay=delay, timeout=timeout, no_wait_after=no_wait_after, lookup=lookup)

    def hover(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Page.hover", locals()).run()

    def tap(
        self,
        selector: str,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Page.tap", locals()).run()

    def drag_and_drop(
        self,
        source: str,
        target: str,
        *,
        source_position: Optional[dict[str, Any]] = None,
        target_position: Optional[dict[str, Any]] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
    ) -> None:
        method = "Page.drag_and_drop"
        source_position = _normalize_action_position(source_position, method=method, prefix="sourcePosition")
        target_position = _normalize_action_position(target_position, method=method, prefix="targetPosition")
        force = _normalize_action_boolean(force, method=method, name="force")
        trial = _normalize_action_boolean(trial, method=method, name="trial")
        steps = _normalize_action_steps(steps, method=method)
        source = _normalize_required_string_argument(
            source,
            method=method,
            name="source",
            missing_type_error="Frame.drag_and_drop() missing 1 required positional argument: 'source'",
        )
        target = _normalize_required_string_argument(
            target,
            method=method,
            name="target",
            missing_type_error="Frame.drag_and_drop() missing 1 required positional argument: 'target'",
        )
        timeout = _default_timeout_for_method(self, timeout, method=method)
        locator_options = {"strict": strict}
        locator, lookup = self._selector_locator(source, locator_options)
        target_locator, _ = self._selector_locator(target, locator_options)
        locator._drag_to_impl(
            "Page.drag_and_drop",
            target_locator,
            source_position=source_position,
            target_position=target_position,
            force=force,
            no_wait_after=no_wait_after,
            timeout=timeout,
            trial=trial,
            steps=steps,
            lookup=lookup,
        )

    def focus(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Page.focus",
            missing_type_error="Frame.focus() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.focus")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._focus_impl(timeout=timeout, lookup=lookup)

    def check(
        self,
        selector: str,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Page.check", locals()).run()

    def uncheck(
        self,
        selector: str,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Page.uncheck", locals()).run()

    def select_option(
        self,
        selector: str,
        value: Any = None,
        *,
        index: Any = None,
        label: Any = None,
        element: Any = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        strict: Optional[bool] = None,
    ) -> Any:
        selector = _normalize_selector_option(
            selector,
            method="Page.select_option",
            missing_type_error="Frame.select_option() missing 1 required positional argument: 'selector'",
        )
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._select_option_impl(
            "Page.select_option",
            value,
            index=index,
            label=label,
            element=element,
            timeout=timeout,
            no_wait_after=no_wait_after,
            force=force,
            lookup=lookup,
        )

    def set_input_files(
        self,
        selector: str,
        files: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        strict: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        selector = _normalize_selector_option(
            selector,
            method="Page.set_input_files",
            missing_type_error="Frame.set_input_files() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.set_input_files")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        locator._set_input_files_impl(
            "Page.set_input_files",
            files,
            timeout=timeout,
            no_wait_after=no_wait_after,
            lookup=lookup,
        )

    def text_content(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(
            selector,
            method="Page.text_content",
            missing_type_error="Frame.text_content() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.text_content")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._text_content(timeout=timeout, lookup=lookup)

    def inner_text(
        self,
        selector: str,
        *,
        strict: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Optional[str]:
        selector = _normalize_selector_option(
            selector,
            method="Page.inner_text",
            missing_type_error="Frame.inner_text() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.inner_text")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._inner_text(timeout=timeout, lookup=lookup)

    def is_visible(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Page.is_visible")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_visible(timeout=timeout, lookup=lookup)

    def is_hidden(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(selector, method="Page.is_hidden")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return not locator._is_visible(timeout=timeout, lookup=lookup)

    def is_enabled(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(
            selector,
            method="Page.is_enabled",
            missing_type_error="Frame.is_enabled() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.is_enabled")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_enabled_with_method("Page.is_enabled", timeout=timeout, lookup=lookup)

    def is_disabled(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(
            selector,
            method="Page.is_disabled",
            missing_type_error="Frame.is_disabled() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.is_disabled")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return not locator._is_enabled_with_method("Page.is_disabled", timeout=timeout, lookup=lookup)

    def is_checked(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(
            selector,
            method="Page.is_checked",
            missing_type_error="Frame.is_checked() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.is_checked")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_checked_with_method("Page.is_checked", timeout=timeout, lookup=lookup)

    def set_checked(
        self,
        selector: str,
        checked: bool,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        strict: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Page.set_checked", locals()).run()

    def is_editable(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> bool:
        selector = _normalize_selector_option(
            selector,
            method="Page.is_editable",
            missing_type_error="Frame.is_editable() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.is_editable")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._is_editable_with_method("Page.is_editable", timeout=timeout, lookup=lookup)

    def input_value(self, selector: str, *, strict: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> str:
        selector = _normalize_selector_option(
            selector,
            method="Page.input_value",
            missing_type_error="Frame.input_value() missing 1 required positional argument: 'selector'",
        )
        timeout = _default_timeout_for_method(self, timeout, method="Page.input_value")
        locator, lookup = self._selector_locator(selector, {"strict": strict})
        return locator._input_value(timeout=timeout, lookup=lookup)

    def _normalize_screenshot_clip(
        self,
        clip: Any,
        *,
        method: str,
    ) -> Optional[dict[str, float]]:
        if clip is None:
            return None
        if not isinstance(clip, dict):
            raise Error(f"{method}: clip: expected object, got {_playwright_type_name(clip)}")
        return {
            field: _normalize_float_option(clip.get(field), method=method, name=f"clip.{field}")
            for field in ("x", "y", "width", "height")
        }

    def _screenshot_viewport(self) -> Optional[tuple[int, int, float]]:
        if self._viewport_size is None:
            return None
        return self._viewport_size["width"], self._viewport_size["height"], self._device_scale_factor

    def screenshot(
        self,
        *,
        path: Optional[Union[str, Path]] = None,
        full_page: bool = False,
        clip: Optional[dict[str, float]] = None,
        timeout: Optional[_Milliseconds] = None,
        type: Optional[Literal["jpeg", "png", "webp"]] = None,
        quality: Optional[int] = None,
        omit_background: Optional[bool] = None,
        style: Optional[str] = None,
        mask: Any = None,
        mask_color: Optional[str] = None,
        animations: Optional[str] = None,
        caret: Optional[str] = None,
        scale: Optional[str] = None,
    ) -> bytes:
        """Capture a PNG, JPEG, or WebP image. WebP is lossless at the default quality of 100."""
        return self._screenshot(
            None,
            path=path,
            full_page=full_page,
            clip=clip,
            timeout=timeout,
            type=type,
            quality=quality,
            omit_background=omit_background,
            style=style,
            mask=mask,
            mask_color=mask_color,
            animations=animations,
            caret=caret,
            scale=scale,
        )

    def _screenshot_options(
        self, method: str, *, path: Any, full_page: Any, clip: Any, image_type: Any, quality: Any,
        omit_background: Any, style: Any, mask_color: Any, animations: Any, caret: Any, scale: Any,
    ) -> dict[str, Any]:
        if self._closed:
            raise TargetClosedError(f"{method}: {_TARGET_CLOSED_MESSAGE}")
        path = _normalize_path_arg(path)
        image_type, quality = _normalize_screenshot_options(method=method, path=path, image_type=image_type, quality=quality)
        options = {
            "path": path,
            "type": image_type,
            "quality": quality,
            "fullPage": False if full_page is None else _normalize_boolean_option(full_page, method=method, name="full_page"),
            "clip": self._normalize_screenshot_clip(clip, method=method),
        }
        if omit_background is not None:
            options["omitBackground"] = _normalize_boolean_option(omit_background, method=method, name="omit_background")
        for name, value in (("animations", animations), ("caret", caret), ("scale", scale), ("style", style), ("mask_color", mask_color)):
            if value is not None:
                options["maskColor" if name == "mask_color" else name] = _normalize_string_option(value, method=method, name=name)
        return options

    def _screenshot(
        self,
        target: Optional[Union["Locator", "ElementHandle"]],
        *,
        path: Optional[str] = None,
        full_page: bool = False,
        clip: Optional[dict[str, float]] = None,
        timeout: Optional[float] = None,
        type: Optional[str] = None,
        quality: Optional[int] = None,
        omit_background: Optional[bool] = None,
        style: Optional[str] = None,
        mask: Any = None,
        mask_color: Optional[str] = None,
        animations: Optional[str] = None,
        caret: Optional[str] = None,
        scale: Optional[str] = None,
    ) -> bytes:
        started = time.monotonic()
        method = "Page.screenshot"
        if target is not None:
            method = "ElementHandle.screenshot" if isinstance(target, ElementHandle) else "Locator.screenshot"
        timeout_ms = _default_timeout_for_method(self, timeout, method=method)
        deadline = started + timeout_ms / 1000 if timeout_ms > 0 else None

        def remaining() -> float:
            if deadline is None:
                return timeout_ms
            ms = (deadline - time.monotonic()) * 1000
            if ms <= 0:
                raise _method_timeout_error(method, timeout_ms)
            return ms

        options = self._screenshot_options(
            method, path=path, full_page=full_page, clip=clip, image_type=type, quality=quality,
            omit_background=omit_background, style=style, mask_color=mask_color,
            animations=animations, caret=caret, scale=scale,
        )

        def locator_spec(locator: Locator) -> dict[str, Any]:
            locator._check_selector_input(method)
            return {"selector": locator._selector, **locator._frame_args()}

        try:
            if target is not None:
                if isinstance(target, ElementHandle):
                    target = target._live_locator("screenshot", timeout=remaining())
                    assert target is not None
                options["target"] = locator_spec(target)
            if mask is not None:
                if isinstance(mask, (Locator, ElementHandle)):
                    mask = [mask]
                if not isinstance(mask, Iterable) or isinstance(mask, (str, bytes, bytearray)):
                    raise Error("mask must be a sequence of Locator")
                masks = []
                for item in mask:
                    if isinstance(item, ElementHandle):
                        item = item._live_locator("screenshot", require_attached=False, timeout=remaining())
                        if item is None:
                            continue
                    if not isinstance(item, Locator):
                        raise Error("mask must be a sequence of Locator")
                    if item._page is not self:
                        raise Error("mask locator must belong to the same page")
                    if not item._frame._detached:
                        masks.append(locator_spec(item))
                options["mask"] = masks
            options["timeout"] = remaining()
            return _call_with_method_prefix(
                method, self._core.screenshot, _json(options), self._screenshot_viewport(), self._has_touch,
                **_action_cancel_kwargs(),
            )
        except TimeoutError as exc:
            _, separator, log = str(exc).partition("\n")
            error = TimeoutError(f"{_method_timeout_error(method, timeout_ms)}{separator}{log}")
            raise _copy_wire_error_metadata(exc, error) from None
        except Error as exc:
            detail = str(exc).removeprefix(f"{method}: ")
            detail = re.sub(r"^(?:Page|Frame|Locator|ElementHandle)\.\w+: ", "", detail, count=1)
            message = f"{method}: {detail}"
            if message == str(exc):
                raise
            raise _copy_wire_error_metadata(exc, exc.__class__(message)) from None

    def pdf(
        self,
        *,
        path: Any = None,
        print_background: Optional[bool] = None,
        landscape: Optional[bool] = None,
        display_header_footer: Optional[bool] = None,
        header_template: Optional[str] = None,
        footer_template: Optional[str] = None,
        page_ranges: Optional[str] = None,
        format: Optional[str] = None,
        width: Any = None,
        height: Any = None,
        prefer_css_page_size: Optional[bool] = None,
        margin: Optional[dict[str, Any]] = None,
        scale: Any = None,
        tagged: Optional[bool] = None,
        outline: Optional[bool] = None,
    ) -> bytes:
        normalized_path = _normalize_path_arg(path)
        pdf_options = _normalize_pdf_options(
            {},
            print_background=print_background,
            landscape=landscape,
            display_header_footer=display_header_footer,
            header_template=header_template,
            footer_template=footer_template,
            page_ranges=page_ranges,
            format=format,
            width=width,
            height=height,
            prefer_css_page_size=prefer_css_page_size,
            margin=margin,
            scale=scale,
            tagged=tagged,
            outline=outline,
        )

        encoded = _call(
            self._core.pdf,
            normalized_path,
            self._default_timeout,
            json.dumps(pdf_options, separators=(",", ":")),
        )
        return base64.b64decode(encoded)

    @property
    def workers(self) -> list[Any]:
        try:
            core_workers = _call(self._core.list_workers, self._default_timeout)
        except Exception:
            with self._worker_state_lock:
                return list(self._workers.values())
        live_target_ids: set[str] = set()
        for core_worker in core_workers:
            target_id = str(getattr(core_worker, "target_id", "") or "")
            if not target_id:
                continue
            try:
                worker = self._worker_from_core(core_worker)
            except Exception:
                continue
            if getattr(worker, "_closed", False):
                continue
            live_target_ids.add(target_id)
        with self._worker_state_lock:
            stale_workers = [
                worker
                for target_id, worker in self._workers.items()
                if target_id not in live_target_ids
            ]
        for worker in stale_workers:
            self._remove_worker(worker)
        with self._worker_state_lock:
            return list(self._workers.values())

    def wait_for_timeout(self, timeout: _Milliseconds) -> None:
        _sleep(_normalize_wait_timeout(timeout, method="Page.wait_for_timeout") / 1000)

    def is_closed(self) -> bool:
        return self._closed

    def _event_listeners_active(self) -> bool:
        return not self._closed and not self._closing and not self._crashed and not self._event_pump_stopped

    def _stop_event_pump(self) -> None:
        with self._event_pump_stop_lock:
            if self._event_pump_stopped:
                return
            self._event_pump_stopped = True
            try:
                self._event_stream.close()
            except Exception:
                pass
        pump = getattr(self, "_event_pump_thread", None)
        if pump is not None and pump is not threading.current_thread():
            _join_thread(pump, timeout=1.0)

    def _stop_worker_thread(self) -> None:
        lock = getattr(self, "_worker_thread_lock", None)
        if lock is None:
            lock = threading.Lock()
            self._worker_thread_lock = lock
        with lock:
            self._worker_thread_stop.set()
            worker = self._worker_thread
        if worker is not None and worker is not threading.current_thread():
            _join_thread(worker, timeout=0.2)

    def _reap_worker_event_threads(self) -> None:
        for worker in list(self._workers.values()):
            worker._closed = True
            worker._reap_event_threads()

    def _remove_page_from_context(self) -> None:
        if self._context is not None and self in self._context._pages:
            self._context._pages.remove(self)

    def bring_to_front(self) -> None:
        _call_with_method_prefix("Page.bring_to_front", self._core.bring_to_front)

    def opener(self) -> Optional["Page"]:
        return self._opener if self._opener and not self._opener.is_closed() else None


    def requests(self) -> list[Request]:
        if not self._closed and hasattr(self._core, "page_requests"):
            return [
                self._adopt_request(request)
                for raw in _call(self._core.page_requests)
                if (request := _request_from_payload(_network_payload(raw), self)) is not None
            ]
        with self._network_history_lock_for():
            return self._network_log_values_since("request", 0)

    def console_messages(self, *, filter: Optional[str] = None) -> list[ConsoleMessage]:
        if filter not in {None, "all", "since-navigation"}:
            raise Error("Page.console_messages: filter: expected one of (all|since-navigation)")
        messages = json.loads(_call(self._core.console_messages, filter == "all"))
        return [_page_console_from_payload(self, message) for message in messages]

    def clear_console_messages(self) -> None:
        _call(self._core.clear_console_messages)
        with self._worker_state_lock:
            self._prune_closed_workers()

    def page_errors(self, *, filter: Optional[str] = None) -> list[Any]:
        if filter not in {None, "all", "since-navigation"}:
            raise Error("Page.page_errors: filter: expected one of (all|since-navigation)")
        errors = json.loads(_call(self._core.page_errors, filter == "all"))
        return [_page_error_from_payload(error) for error in errors]

    def clear_page_errors(self) -> None:
        _call(self._core.clear_page_errors)

    def request_gc(self) -> None:
        session = CDPSession(_call(self._core.cdp_session))
        session.send("HeapProfiler.collectGarbage")

    def unroute_all(self, *, behavior: Optional[str] = None) -> None:
        removed = [registration for registration in self._routes if registration.scope == "page"]
        self._routes = [registration for registration in self._routes if registration.scope != "page"]
        self._update_user_routes()
        if _unroute_all_should_wait(behavior):
            self._wait_for_route_handlers()
        self._disable_fetch_if_no_active_routes()
        _raise_first_route_handler_error("Page.unroute_all", removed)

    def route_web_socket(self, url: Any, handler: Callable[..., Any]) -> None:
        _validate_url_glob(self._base_url, url, method="Page.route_web_socket", web_socket=True)
        self._add_websocket_route(url, handler)

    def _add_websocket_route(self, url: Any, handler: Callable[..., Any]) -> None:
        self._websocket_routes.append((url, handler))
        self._ensure_websocket_route_shim()

    def _ensure_websocket_route_shim(self) -> None:
        if not self._websocket_route_binding_installed:
            self.expose_function(self._websocket_route_binding_name, self._handle_websocket_route_payload)
            self._websocket_route_binding_installed = True
        if not self._websocket_route_script_installed:
            source = _websocket_route_install_script(
                self._websocket_route_binding_name,
                installed_name=self._websocket_route_installed_name,
                deliver_name=self._websocket_route_deliver_name,
            )
            if self._installing_popup_listeners:
                self._add_init_script_source(source, run_immediately=True)
            else:
                self.add_init_script(source)
                try:
                    self.evaluate(source)
                except Error:
                    pass
            self._websocket_route_script_installed = True

    def _handle_websocket_route_payload(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        kind = str(payload.get("type") or "")
        if kind == "create":
            url = str(payload.get("url") or "")
            raw_protocols = payload.get("protocols")
            protocols = [str(item) for item in raw_protocols] if isinstance(raw_protocols, list) else []
            handler = self._matching_websocket_route_handler(url)
            if handler is None:
                return {"routed": False}
            self._websocket_route_next_id += 1
            route_id = str(self._websocket_route_next_id)
            route = WebSocketRoute(self, route_id, url, protocols=protocols)
            self._websocket_route_objects[route_id] = route
            route._callback_depth += 1
            try:
                handler(route)
            finally:
                route._callback_depth -= 1
            return {
                "routed": True,
                "id": route_id,
                "protocol": route._selected_protocol,
                "commands": route._take_commands(),
            }
        route = self._websocket_route_objects.get(str(payload.get("id") or ""))
        if route is None:
            return {"ok": False, "commands": []}
        if kind == "message":
            route._dispatch_message(payload.get("message"))
            return {"ok": True, "commands": route._take_commands()}
        if kind == "close":
            code = payload.get("code")
            try:
                code_value = None if code is None else int(code)
            except (TypeError, ValueError):
                code_value = None
            reason = None if payload.get("reason") is None else str(payload.get("reason"))
            route._dispatch_close(code_value, reason)
            self._websocket_route_objects.pop(route._route_id, None)
            return {"ok": True, "commands": route._take_commands()}
        return {"ok": False, "commands": []}

    def _matching_websocket_route_handler(self, url: str) -> Optional[Callable[..., Any]]:
        for matcher, handler in reversed(self._websocket_routes):
            if _url_matches(self._base_url, matcher, url, web_socket=True):
                return handler
        return None

    def expect_request_finished(self, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> _EventContextManager:
        return _event_context_manager(self, "requestfinished", predicate, timeout, method="Page.expect_request_finished")

    def expect_navigation(
        self,
        *,
        url: Any = None,
        wait_until: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> _NavigationContextManager:
        _validate_url_glob(self._base_url, url, method="Page.expect_navigation")
        return _NavigationContextManager(self, url, wait_until, timeout)

    @_internal_calls
    def _start_video_recording(
        self,
        directory: str | Path,
        *,
        size: Optional[dict[str, int]] = None,
    ) -> Video:
        if self._video is None:
            self._video = Video(self, directory, size=size)
            if not self._installing_popup_listeners:
                self._video._start()
        return self._video

    def pause(self) -> None:
        location = _PAUSE_CALL_LOCATION.get()
        if location is None:
            location = _pause_call_location()
        context = self._context
        browser = context._browser if context is not None else None
        # Playwright stops the script only in a headed browser that it
        # launched. In a headless browser, and in a browser that it attached
        # to, the call returns at once.
        if browser is None or not browser._headed or self._closed:
            return None
        debugger = context._debugger
        token = debugger._begin_page_pause(location)
        if token is None:
            return None
        try:
            debugger._emit_local_event(debugger.Events.PausedStateChanged)
            _print_pause_hint(location)
            # A pause that starts right after `debugger.resume()` waits here
            # until the core has removed the hook of the pause before it.
            peers = [page._core for page in context._pages if page is not self and not page._closed]
            _call(self._core.pause, token, peers, debugger._pause_gate, **_action_cancel_kwargs())
        finally:
            debugger._end_page_pause(token)
        return None

    def add_locator_handler(
        self,
        locator: "Locator",
        handler: Callable[..., Any],
        *,
        no_wait_after: Optional[bool] = None,
        times: Any = None,
    ) -> None:
        if not isinstance(locator, Locator):
            getattr(locator, "_impl_obj")
        if locator._frame is not self.main_frame:
            raise Error("Locator must belong to the main frame of this page")
        normalized_no_wait_after = (
            _normalize_boolean_option(
                no_wait_after,
                method="Page.add_locator_handler",
                name="no_wait_after",
            )
            if no_wait_after is not None
            else False
        )
        if times == 0:
            return
        # Only a positive whole number can reach zero by repeated subtraction.
        limit = None
        if isinstance(times, (int, float)) and 0 < times < 2**63 and int(times) == times:
            limit = int(times)

        def callback() -> Any:
            # Like the client, defer argument and callable errors until delivery.
            return handler(locator) if self._handler_accepts_locator(handler) else handler()

        uid = _call(
            self._core.add_locator_handler, locator._selector, locator_dispatch(self),
            getattr(handler, "_async_locator_handler", False) is True, normalized_no_wait_after, limit,
        )
        self._locator_callbacks[uid] = callback

    def remove_locator_handler(self, locator: "Locator") -> None:
        if not isinstance(locator, Locator):
            getattr(locator, "_impl_obj")
        if locator._frame is self.main_frame:
            for uid in _call(self._core.remove_locator_handler, locator._selector):
                self._locator_callbacks.pop(uid, None)

    @staticmethod
    def _handler_accepts_locator(handler: Callable[..., Any]) -> bool:
        try:
            signature = inspect.signature(handler)
        except (TypeError, ValueError):
            return True
        for parameter in signature.parameters.values():
            if parameter.kind == inspect.Parameter.VAR_POSITIONAL:
                return True
            if parameter.kind in {inspect.Parameter.POSITIONAL_ONLY, inspect.Parameter.POSITIONAL_OR_KEYWORD}:
                return parameter.default is inspect.Parameter.empty
        return False

    def pick_locator(self) -> "Locator":
        if self._closed:
            raise TargetClosedError(f"Page.pick_locator: {_TARGET_CLOSED_MESSAGE}")
        key = self._pick_locator_state_name
        self._pick_locator_cancelled.clear()
        self.evaluate(_PICK_LOCATOR_INSTALL_SCRIPT.replace("__ANCESTORS__", _rustwright._LOCATOR_ANCESTORS), key)
        timeout_ms = self._default_timeout if self._default_timeout > 0 else 24 * 60 * 60 * 1000
        deadline = time.monotonic() + (timeout_ms / 1000)
        try:
            while True:
                if self._closed:
                    raise TargetClosedError(f"Page.pick_locator: {_TARGET_CLOSED_MESSAGE}")
                if self._pick_locator_cancelled.is_set():
                    raise Error("pick_locator was canceled")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("timed out waiting for locator pick")
                state = self.evaluate(_PICK_LOCATOR_STATE_SCRIPT, key)
                if isinstance(state, dict):
                    if state.get("cancelled"):
                        raise Error("pick_locator was canceled")
                    selector = state.get("selector")
                    if selector:
                        return self.locator(str(selector))
                _sleep(min(0.05, max(0.001, remaining)))
        finally:
            self.cancel_pick_locator()

    def cancel_pick_locator(self) -> None:
        self._pick_locator_cancelled.set()
        if self._closed:
            return
        try:
            self.evaluate(_PICK_LOCATOR_CANCEL_SCRIPT, self._pick_locator_state_name)
        except Error:
            return

    def aria_snapshot(
        self,
        *,
        boxes: Optional[bool] = None,
        depth: Optional[int] = None,
        mode: Optional[Literal["ai", "default"]] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> str:
        return _capture_aria(self, None, "Page.aria_snapshot", boxes, depth, mode, timeout, False)

    def aria_snapshot_json(
        self,
        *,
        boxes: Optional[bool] = None,
        depth: Optional[int] = None,
        mode: Optional[Literal["ai", "default"]] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Any:
        return _capture_aria(self, None, "Page.aria_snapshot_json", boxes, depth, mode, timeout, True)

    def _acquire_sync_close_follower(self) -> Optional[int]:
        current_thread = threading.get_ident()
        with self._rustwright_sync_close_condition:
            if self._rustwright_sync_close_state != _SYNC_CLOSE_CLOSING:
                return None
            if self._rustwright_sync_close_owner == current_thread:
                return None
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_waiters[generation] = (
                self._rustwright_sync_close_waiters.get(generation, 0) + 1
            )
            return generation

    def _wait_for_sync_close_generation(self, generation: int) -> None:
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            try:
                while generation not in self._rustwright_sync_close_outcomes:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        _raise_close_wait_timeout("Page.close")
                    hand_over()
                    self._rustwright_sync_close_condition.wait(timeout=remaining)
                outcome = self._rustwright_sync_close_outcomes[generation]
            finally:
                waiter_count = self._rustwright_sync_close_waiters.get(generation, 0)
                if waiter_count <= 1:
                    self._rustwright_sync_close_waiters.pop(generation, None)
                else:
                    self._rustwright_sync_close_waiters[generation] = waiter_count - 1
        if outcome.error is not None:
            _raise_close_error(outcome.error)

    @_internal_calls
    def _fallback_close_dialog(self) -> None:
        self._maybe_fallback_pending_dialogs()


    def _wait_for_sync_close_completion(self) -> None:
        generation = self._acquire_sync_close_follower()
        if generation is not None:
            self._wait_for_sync_close_generation(generation)

    def _begin_sync_close(self) -> bool:
        current_thread = threading.get_ident()
        deadline = _sync_close_wait_deadline()
        with self._rustwright_sync_close_condition:
            while (
                self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING
                or (
                    self._rustwright_async_close_state == "closing"
                    and self._rustwright_async_close_sync_owner != current_thread
                )
            ):
                if (
                    self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING
                    and self._rustwright_sync_close_owner == current_thread
                ):
                    return False
                if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSING:
                    waited_generation = self._rustwright_sync_close_generation
                    self._rustwright_sync_close_waiters[waited_generation] = (
                        self._rustwright_sync_close_waiters.get(waited_generation, 0) + 1
                    )
                    try:
                        while waited_generation not in self._rustwright_sync_close_outcomes:
                            remaining = deadline - time.monotonic()
                            if remaining <= 0:
                                _raise_close_wait_timeout("Page.close")
                            hand_over()
                            self._rustwright_sync_close_condition.wait(timeout=remaining)
                        outcome = self._rustwright_sync_close_outcomes[waited_generation]
                    finally:
                        waiter_count = self._rustwright_sync_close_waiters.get(waited_generation, 0)
                        if waiter_count <= 1:
                            self._rustwright_sync_close_waiters.pop(waited_generation, None)
                        else:
                            self._rustwright_sync_close_waiters[waited_generation] = waiter_count - 1
                    if outcome.error is not None:
                        _raise_close_error(outcome.error)
                    return False
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    _raise_close_wait_timeout("Page.close")
                hand_over()
                self._rustwright_sync_close_condition.wait(timeout=remaining)
            if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                outcome = self._rustwright_sync_close_outcomes.get(self._rustwright_sync_close_generation)
                if outcome is not None and outcome.error is not None:
                    _raise_close_error(outcome.error)
                return False
            for generation in tuple(self._rustwright_sync_close_outcomes):
                if not self._rustwright_sync_close_waiters.get(generation, 0):
                    self._rustwright_sync_close_outcomes.pop(generation, None)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSING
            self._rustwright_sync_close_owner = current_thread
            self._rustwright_sync_close_generation += 1
            return True
    def _finish_sync_close_success(self) -> None:
        with self._rustwright_sync_close_condition:
            generation = self._rustwright_sync_close_generation
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(generation)
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_condition.notify_all()

    def _finish_sync_close_failure(self, error: BaseException) -> None:
        with self._rustwright_sync_close_condition:
            generation = self._rustwright_sync_close_generation
            snapshot = _CloseErrorSnapshot.from_exception(error)
            self._rustwright_sync_close_outcomes[generation] = _CloseAttemptOutcome(
                generation, snapshot
            )
            terminal = (
                getattr(self, "_rustwright_sync_close_native_disposed", False)
                and getattr(self, "_rustwright_sync_close_cleanup_complete", False)
            )
            self._closed = terminal
            self._closing = terminal
            self._rustwright_sync_close_state = _SYNC_CLOSE_CLOSED if terminal else _SYNC_CLOSE_OPEN
            self._rustwright_sync_close_owner = None
            self._rustwright_sync_close_condition.notify_all()
    def _note_event_batch_consumed(self, terminal: bool) -> None:
        if terminal and isinstance(self._context, BrowserContext):
            self._context._abandon_popup(self)
        with self._event_dispatch_condition:
            # Native cursors track reads; several drained batches can share one.
            # Only consumption of the terminal envelope completes this barrier.
            self._event_pump_terminal_consumed |= terminal
            self._event_dispatch_condition.notify_all()

    def _wait_for_close_event_dispatch_or_fallback(
        self,
        initial_beforeunload_count: Optional[int] = None,
    ) -> bool:
        deadline = _sync_close_wait_deadline()
        with self._event_dispatch_condition:
            while True:
                if (
                    initial_beforeunload_count is not None
                    and self._beforeunload_dispatch_count != initial_beforeunload_count
                ):
                    return True
                if self._event_pump_terminal_consumed:
                    return True
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                hand_over()
                self._event_dispatch_condition.wait(timeout=remaining)
        self._fallback_close_dialog()
        return False



    def close(self, *, run_before_unload: Optional[bool] = None, reason: Optional[str] = None) -> None:
        with self._rustwright_sync_close_condition:
            if self._rustwright_sync_close_state == _SYNC_CLOSE_CLOSED:
                return
        normalized_reason = None
        if reason is not None:
            normalized_reason = _normalize_string_option(reason, method="Page.close", name="reason")
        if not self._begin_sync_close():
            return
        try:
            if self._owns_context:
                normalized_reason = _abort_owned_requests(self, normalized_reason)
            self._close_impl(
                normalized_reason=normalized_reason,
                run_before_unload=bool(run_before_unload or False),
            )
        except BaseException as exc:
            self._finish_sync_close_failure(exc)
            raise
        else:
            self._finish_sync_close_success()

    def _close_on_disconnect(self, errors: list[BaseException]) -> None:
        if not self._begin_sync_close():
            return
        # Chrome owns the tab and drops its sessions with the transport.
        self._closing = True
        self._rustwright_sync_close_native_disposed = True
        self._rustwright_sync_close_default_context_cleaned = True
        self._stop_local_resources(errors)
        _cdp_cleanup(errors, self._run_close_cleanup)
        self._closed = True
        self._finish_sync_close_success()

    @_internal_calls
    def _stop_local_resources(self, errors: list[BaseException]) -> None:
        if self._video is not None:
            _cdp_cleanup(errors, self._video._finalize)
        _cdp_cleanup(errors, self._screencast.stop)
        if self._binding_server is not None:
            _cdp_cleanup(errors, self._binding_server.stop)
            self._binding_server = None
        self._crash_session = self._crash_waiter = None
        _cdp_cleanup(errors, self._stop_event_pump)
        _cdp_cleanup(errors, self._detach_worker_console_propagation, force=True)
        _cdp_cleanup(errors, self._stop_worker_thread)
        _cdp_cleanup(errors, self._reap_worker_event_threads)

    def _purge_owned_default_context(self) -> None:
        if self._rustwright_sync_close_default_context_cleaned:
            return
        if self._owns_context and self._context is not None:
            self._context._cleanup_default_context_state()
        self._rustwright_sync_close_default_context_cleaned = True

    def _run_close_cleanup(self) -> None:
        self._closed = False
        self._closing = True
        first_error: Optional[BaseException] = None

        def run_cleanup(stage: Callable[[], None], marker: str) -> None:
            nonlocal first_error
            if getattr(self, marker, False):
                return
            try:
                stage()
            except BaseException as exc:
                if first_error is None:
                    first_error = exc
                return
            setattr(self, marker, True)
            _update_page_cleanup_complete(self)

        run_cleanup(
            self._mark_owned_cdp_sessions_closed,
            "_rustwright_sync_close_sessions_closed",
        )
        run_cleanup(
            self._remove_page_from_context,
            "_rustwright_sync_close_context_removed",
        )
        if not self._rustwright_sync_close_close_event_emitted:
            self._closed = True
            try:
                _emit_event(self._event_handlers, "close", self, isolate_exceptions=self._disconnecting_over_cdp)
            except BaseException as exc:
                first_error = first_error or exc
            else:
                self._rustwright_sync_close_close_event_emitted = True
                _update_page_cleanup_complete(self)
        run_cleanup(self._release_memory_buffers, "_rustwright_sync_close_memory_released")
        if not self._rustwright_sync_close_owned_context_closed:
            def close_owned_context() -> None:
                if not self._owns_context:
                    return
                if (
                    self._context is not None
                    and getattr(self._context, "_rustwright_sync_close_state", _SYNC_CLOSE_OPEN)
                    == _SYNC_CLOSE_OPEN
                    and getattr(self._context, "_rustwright_async_close_state", "open") != "closing"
                ):
                    self._context.close()

            run_cleanup(close_owned_context, "_rustwright_sync_close_owned_context_closed")
        _update_page_cleanup_complete(self)
        native_disposed = getattr(self, "_rustwright_sync_close_native_disposed", True)
        if self._rustwright_sync_close_cleanup_complete and native_disposed:
            self._closed = True
            self._closing = True
        else:
            self._closed = False
            self._closing = False
        if first_error is not None:
            raise first_error

    def _close_impl(self, *, normalized_reason: Optional[str], run_before_unload: bool) -> None:
        self._closed_reason = normalized_reason
        if normalized_reason and hasattr(self._core, "set_close_reason"):
            self._core.set_close_reason(normalized_reason)
        first_error: Optional[BaseException] = None
        native_attempted = self._rustwright_sync_close_native_disposed
        try:
            if self._video is not None:
                self._video._finalize()
            self._screencast.stop()
            for har_path, url_filter, content_mode, har_mode in self._har_recordings:
                _write_har(har_path, [self], url_filter, content_mode=content_mode, har_mode=har_mode)
            # Bounded wait: a blocked route handler must not stall close. Without the lock,
            # the Fetch flags can race the route thread; close accepts that.
            hand_over()
            acquired = self._active_route_condition.acquire(timeout=1.0)
            try:
                if not acquired or self._fetch_enabled or self._fetch_auth_enabled or self._fetch_cache_disabled:
                    try:
                        self._disable_fetch(force_cache_reset=not acquired, timeout_ms=_CLOSE_WAIT_FALLBACK_MS)
                    except Error:
                        pass
                    else:
                        self._fetch_auth_enabled = False
            finally:
                if acquired:
                    self._active_route_condition.release()
            if self._binding_server is not None:
                hand_over()
                self._binding_server.stop()
                self._binding_server = None
            if self._crash_session is not None:
                try:
                    self._crash_session.detach()
                except Error:
                    pass
                self._crash_session = None
                self._crash_waiter = None
            if not self._rustwright_sync_close_native_disposed:
                self._purge_owned_default_context()
                with self._event_dispatch_condition:
                    beforeunload_dispatch_count = self._beforeunload_dispatch_count
                if not run_before_unload:
                    self._closing = True
                native_attempted = True
                try:
                    _call(self._core.close, _CLOSE_WAIT_FALLBACK_MS, run_before_unload)
                except Error as exc:
                    if not _is_ignorable_close_error(exc):
                        raise
                self._rustwright_sync_close_native_disposed = True
                if run_before_unload:
                    self._rustwright_sync_close_beforeunload_count = beforeunload_dispatch_count
            if self._rustwright_sync_close_beforeunload_count is not None:
                if not self._wait_for_close_event_dispatch_or_fallback(
                    self._rustwright_sync_close_beforeunload_count
                ):
                    raise TimeoutError("Page.close: timed out waiting for beforeunload event dispatch; retry close")
                self._rustwright_sync_close_beforeunload_count = None
        except BaseException as exc:
            first_error = exc
        finally:
            if native_attempted and self._rustwright_sync_close_beforeunload_count is None:
                try:
                    self._stop_event_pump()
                    self._detach_worker_console_propagation(force=True)
                    self._stop_worker_thread()
                    self._reap_worker_event_threads()
                except BaseException as exc:
                    if first_error is None:
                        first_error = exc
                try:
                    self._run_close_cleanup()
                except BaseException as exc:
                    if first_error is None:
                        first_error = exc
        if first_error is not None:
            raise first_error

    @staticmethod
    def _event_dispatch_owner() -> Any:
        owner = _EVENT_DISPATCH_OWNER.get()
        return owner if owner is not None else threading.get_ident()

    def _retire_event_handler_registration_locked(self, state: _EventHandlerRegistration) -> None:
        if not (state.cancelled or state.claimed) or state.pending or state.executing:
            return
        key = (state.event, id(state.handler))
        if self._event_handler_registrations.get(key) is state:
            self._event_handler_registrations.pop(key, None)

    def _cancel_event_handler_locked(
        self,
        event: str,
        handler: Callable[..., Any],
    ) -> Optional[_EventHandlerRegistration]:
        key = (event, id(handler))
        state = self._event_handler_registrations.get(key)
        if state is None or state.handler is not handler:
            return None
        if state is _EVENT_DISPATCH_REGISTRATION.get() and getattr(handler, "_rustwright_once", False):
            # The wrapper removes itself before an async callback takes ownership.
            state.claimed = True
            return state
        state.cancelled = True
        state.pending = 0
        self._retire_event_handler_registration_locked(state)
        self._event_dispatch_condition.notify_all()
        return state

    def _activate_event_handler(
        self,
        state: _EventHandlerRegistration,
        owner: Any,
    ) -> bool:
        with self._event_dispatch_condition:
            if state.cancelled or state.pending <= 0:
                self._retire_event_handler_registration_locked(state)
                return False
            state.pending -= 1
            state.executing[owner] = state.executing.get(owner, 0) + 1
            return True

    def _defer_current_event_handler(self) -> Optional[_EventHandlerRegistration]:
        state = _EVENT_DISPATCH_REGISTRATION.get()
        owner = self._event_dispatch_owner()
        if not isinstance(state, _EventHandlerRegistration):
            return None
        with self._event_dispatch_condition:
            if state.cancelled or state.executing.get(owner, 0) <= 0:
                return None
            count = state.executing[owner] - 1
            if count:
                state.executing[owner] = count
            else:
                state.executing.pop(owner, None)
            state.pending += 1
            _EVENT_DISPATCH_DEFERRED.set(True)
            self._event_dispatch_condition.notify_all()
            return state

    def _activate_deferred_event_handler(
        self,
        state: _EventHandlerRegistration,
        owner: Any,
    ) -> bool:
        activated = self._activate_event_handler(state, owner)
        if not activated:
            dispatch = _EVENT_DIALOG_DISPATCH.get()
            if isinstance(dispatch, _DialogDispatch):
                dispatch.settle()
        return activated

    def _release_deferred_event_handler(self, state: _EventHandlerRegistration) -> None:
        with self._event_dispatch_condition:
            if state.pending > 0:
                state.pending -= 1
            self._retire_event_handler_registration_locked(state)
            self._event_dispatch_condition.notify_all()
        dispatch = _EVENT_DIALOG_DISPATCH.get()
        if isinstance(dispatch, _DialogDispatch):
            dispatch.settle()

    def _finish_event_handler(
        self,
        state: _EventHandlerRegistration,
        owner: Any = None,
    ) -> None:
        owner = self._event_dispatch_owner() if owner is None else owner
        with self._event_dispatch_condition:
            count = state.executing.get(owner, 0)
            if count <= 1:
                state.executing.pop(owner, None)
            else:
                state.executing[owner] = count - 1
            self._retire_event_handler_registration_locked(state)
            self._event_dispatch_condition.notify_all()
        dispatch = _EVENT_DIALOG_DISPATCH.get()
        if isinstance(dispatch, _DialogDispatch):
            dispatch.settle()
    def _wait_for_event_handler_removal(
        self,
        event: str,
        handler: Callable[..., Any],
    ) -> None:
        if _ROUTE_DISPATCH_PAGE.get() is self:
            return
        owner = self._event_dispatch_owner()
        key = (event, id(handler))
        current_loop, current_task = _running_asyncio_loop_and_task()
        with self._event_dispatch_condition:
            while True:
                state = self._event_handler_registrations.get(key)
                if state is None or state.handler is not handler:
                    return
                if state.executing.get(owner, 0) and (
                    current_task is None or owner is current_task
                ):
                    return
                if current_loop is not None:
                    loop_owned = False
                    for executing_owner in state.executing:
                        if executing_owner is current_task:
                            continue
                        get_loop = getattr(executing_owner, "get_loop", None)
                        if not callable(get_loop):
                            continue
                        try:
                            executing_loop = get_loop()
                        except Exception:
                            continue
                        if executing_loop is not current_loop:
                            continue
                        loop_owned = True
                        cancel = getattr(executing_owner, "cancel", None)
                        if callable(cancel):
                            cancel()
                    if loop_owned:
                        return
                if not state.executing:
                    self._retire_event_handler_registration_locked(state)
                    return
                hand_over()
                self._event_dispatch_condition.wait()

    def _listener_registration_cursor(self, event: str) -> Optional[int]:
        dispatch_context = _EVENT_DISPATCH_SEQUENCE.get()
        if isinstance(dispatch_context, tuple) and len(dispatch_context) == 2:
            dispatch_source, dispatch_sequence = dispatch_context
            if (
                dispatch_source is self
                and isinstance(dispatch_sequence, int)
                and not isinstance(dispatch_sequence, bool)
            ):
                return dispatch_sequence + 1
        cursor_method = getattr(self._core, "event_cursor", None)
        if callable(cursor_method):
            try:
                return int(cursor_method())
            except (Error, TypeError, ValueError):
                pass
        return None

    def _dialog_fallback_suppressed(self, dialog: Dialog) -> bool:
        return bool(getattr(dialog, "_captured", False))

    def _dialog_dispatch_finished(self, dispatch: _DialogDispatch) -> None:
        if getattr(dispatch.dialog, "_handled", False):
            return
        with self._dialog_state_lock:
            self._pending_dialog_dispatches.add(dispatch)
        dispatch.maybe_fallback()

    def _forget_dialog_dispatch(self, dispatch: _DialogDispatch) -> None:
        with self._dialog_state_lock:
            self._pending_dialog_dispatches.discard(dispatch)

    def _dialog_was_handled(self, _dialog: Dialog) -> None:
        with self._dialog_state_lock:
            pending = list(self._pending_dialog_dispatches)
            self._pending_dialog_dispatches.clear()
        for dispatch in pending:
            dispatch.mark_handled()

    def _maybe_fallback_pending_dialogs(self) -> None:
        with self._dialog_state_lock:
            pending = list(self._pending_dialog_dispatches)
        for dispatch in pending:
            dispatch.maybe_fallback()

    def _acquire_dialog_waiter(self) -> Callable[[], None]:
        with self._dialog_state_lock:
            self._dialog_waiter_count += 1
        released = False
        release_lock = threading.Lock()

        def release() -> None:
            nonlocal released
            with release_lock:
                if released:
                    return
                released = True
            with self._dialog_state_lock:
                self._dialog_waiter_count = max(self._dialog_waiter_count - 1, 0)
            self._maybe_fallback_pending_dialogs()

        return release

    def _begin_dialog_operation(self) -> Callable[[], None]:
        with self._dialog_state_lock:
            self._dialog_operation_count += 1
        released = False
        release_lock = threading.Lock()

        def release() -> None:
            nonlocal released
            with release_lock:
                if released:
                    return
                released = True
            with self._dialog_state_lock:
                self._dialog_operation_count = max(self._dialog_operation_count - 1, 0)
            self._maybe_fallback_pending_dialogs()

        return release

    def _capture_dialog(
        self,
        dialog: Dialog,
        owner_release: Optional[Callable[[], None]] = None,
    ) -> None:
        dialog._capture(owner_release)

    def _dialog_operation_active(self) -> bool:
        with self._dialog_state_lock:
            return self._dialog_operation_count > 0

    def _dispatch_event_handlers(
        self,
        event: str,
        *args: Any,
        event_sequence: Optional[int] = None,
        _dialog_dispatch: Optional[_DialogDispatch] = None,
    ) -> bool:
        registrations = self._snapshot_event_handlers(event, event_sequence=event_sequence)
        if event == "dialog" and self._context is not None:
            context_handlers = []
            for handler in self._context._dialog_handlers():
                state = _EventHandlerRegistration(event, handler)
                state.pending = 1
                context_handlers.append(state)
            registrations = context_handlers + registrations
        dialog_dispatch = _dialog_dispatch
        if dialog_dispatch is None and event == "dialog" and args:
            dialog_dispatch = _DialogDispatch(self, args[0], len(registrations))
            attach_dispatch = getattr(args[0], "_attach_dispatch", None)
            if callable(attach_dispatch):
                attach_dispatch(dialog_dispatch)
        activated = False
        for state in registrations:
            owner = threading.get_ident()
            if not self._activate_event_handler(state, owner):
                if dialog_dispatch is not None:
                    dialog_dispatch.settle()
                continue
            activated = True
            sequence_token = _EVENT_DISPATCH_SEQUENCE.set((self, event_sequence))
            owner_token = _EVENT_DISPATCH_OWNER.set(owner)
            registration_token = _EVENT_DISPATCH_REGISTRATION.set(state)
            deferred_token = _EVENT_DISPATCH_DEFERRED.set(False)
            dialog_token = _EVENT_DIALOG_DISPATCH.set(dialog_dispatch)
            claim: Optional[int] = None
            if (
                event == "dialog"
                and args
                and not getattr(state.handler, "_rustwright_dialog_predicate_waiter", False)
            ):
                claim_handler = getattr(args[0], "_claim_handler", None)
                if callable(claim_handler):
                    claim = claim_handler()
            claim_token = _EVENT_DIALOG_CLAIM.set(claim)
            handler_raised = False
            try:
                try:
                    state.handler(*args)
                except Exception:
                    handler_raised = True
                    continue
                except BaseException:
                    handler_raised = True
                    raise
            finally:
                deferred = _EVENT_DISPATCH_DEFERRED.get()
                _EVENT_DISPATCH_DEFERRED.reset(deferred_token)
                _EVENT_DISPATCH_REGISTRATION.reset(registration_token)
                _EVENT_DISPATCH_OWNER.reset(owner_token)
                _EVENT_DISPATCH_SEQUENCE.reset(sequence_token)
                if not deferred:
                    if handler_raised:
                        release_claim = getattr(args[0], "_release_handler_claim", None) if args else None
                        if callable(release_claim):
                            release_claim(claim)
                    self._finish_event_handler(state, owner)
                _EVENT_DIALOG_CLAIM.reset(claim_token)
                _EVENT_DIALOG_DISPATCH.reset(dialog_token)
        if dialog_dispatch is not None:
            dialog_dispatch.finish_if_idle()
        return activated
    @_internal_calls
    def _dismiss_dialog_if_unhandled(self, dialog: Dialog) -> None:
        with dialog._fallback_lock:
            if dialog._handled or dialog._fallback_attempted:
                return
            dialog._fallback_attempted = True
        try:
            dialog.dismiss()
        except Exception:
            pass
        finally:
            dispatch = getattr(dialog, "_dispatch", None)
            if dispatch is not None:
                self._forget_dialog_dispatch(dispatch)

    def _handle_dialog_event(self, payload: dict[str, Any]) -> None:
        dialog = Dialog(self, payload)
        self._dispatch_event_handlers("dialog", dialog)
        with self._event_dispatch_condition:
            if dialog.type == "beforeunload":
                self._beforeunload_dispatch_count += 1
            self._event_dispatch_condition.notify_all()

    def _update_dialog_interest(self) -> None:
        if self._closed or self._disconnecting_over_cdp:
            return
        setter = getattr(self._core, "set_dialog_interest", None)
        if setter is not None:
            setter(len(self._event_handlers.get("dialog", ())))

    def _snapshot_event_handlers(
        self,
        event: str,
        *,
        event_sequence: Optional[int] = None,
    ) -> list[_EventHandlerRegistration]:
        detach_worker_forwards = False
        with self._event_dispatch_condition:
            registrations: list[_EventHandlerRegistration] = []
            for handler in self._event_handlers.get(event, []):
                if event in {"console", "pageerror"} and event_sequence is not None:
                    cursor = self._event_handler_cursors.get((event, id(handler)))
                    if cursor is None and (event, id(handler)) not in self._event_handler_cursors:
                        continue
                    if cursor is not None and event_sequence < cursor:
                        continue
                state = self._event_handler_registrations.get((event, id(handler)))
                if state is None or state.handler is not handler:
                    state = _EventHandlerRegistration(event, handler)
                    self._event_handler_registrations[(event, id(handler))] = state
                if state.cancelled:
                    continue
                state.pending += 1
                registrations.append(state)
            once_wrappers = getattr(self, "_once_event_wrappers", None)
            if isinstance(once_wrappers, list):
                claimed_ids = {
                    id(wrapper)
                    for stored_event, _original, wrapper in once_wrappers
                    if stored_event == event
                    and any(state.handler is wrapper for state in registrations)
                }
                if claimed_ids:
                    self._event_handlers[event] = [
                        handler
                        for handler in self._event_handlers.get(event, [])
                        if id(handler) not in claimed_ids
                    ]
                    if event == "dialog":
                        self._update_dialog_interest()
                    detach_worker_forwards = (
                        event == "console" and not self._event_handlers.get("console")
                    )
                    if event == "console" and not self._event_handlers.get("console"):
                        try:
                            self._set_worker_forwarding_interest(False)
                        except Exception:
                            pass
                    if event in {"console", "worker"} and not (
                        self._event_handlers.get("console") or self._event_handlers.get("worker")
                    ):
                        try:
                            self._set_worker_event_interest(False)
                        except Exception:
                            pass
        if detach_worker_forwards:
            self._detach_worker_console_propagation()
        return registrations



    def on(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            return _listen_network(self, event, f)
        self._on(event, f)

    def _on(self, event: str, f: Callable[..., Any], *, original: Any = None) -> None:
        local = self._closed or self._disconnecting_over_cdp or self._installing_popup_listeners
        if not local and event == "console":
            self._ensure_console_thread()
        elif not local and event == "pageerror":
            self._ensure_page_error_thread()
        with self._event_dispatch_condition:
            if not local and event == "console":
                start_forwarding = not self._event_handlers.get("console")
                self._set_worker_forwarding_interest(True)
            if not local and event in {"console", "worker"}:
                self._set_worker_event_interest(True)
            removed = _remove_listener_from_handlers(self, event, f, self._event_handlers)
            self._cancel_event_handler_locked(event, removed)
            self._event_handlers.setdefault(event, []).append(f)
            if event == "dialog":
                self._update_dialog_interest()
            if original is not None:
                self.__dict__.setdefault("_once_event_wrappers", []).append((event, original, f))
            if event in {"console", "pageerror"}:
                self._event_handler_cursors[(event, id(f))] = 0 if local else self._listener_registration_cursor(event)
            self._event_handler_registrations[(event, id(f))] = _EventHandlerRegistration(event, f)
        if local:
            return
        if event == "console":
            self._ensure_worker_thread()
            if start_forwarding:
                self._attach_existing_worker_console_propagation()
        elif event == "download":
            self._ensure_download_thread()
        elif event == "filechooser":
            self._ensure_file_chooser_thread()
        elif event == "popup":
            self._ensure_popup_thread()
        elif event == "websocket":
            self._ensure_websocket_thread()
        elif event == "worker":
            self._ensure_worker_thread()
        elif event == "crash":
            self._ensure_crash_thread()

    def once(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            return _listen_network(self, event, f, once=True)
        _register_once_listener(self, event, f)
    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        if event in _NETWORK_EVENTS:
            if hasattr(self, "_network_emitter"):
                self._network_emitter.remove(event, f)
            return
        detach_worker_forwards = False
        with self._event_dispatch_condition:
            removed = _remove_listener_from_handlers(self, event, f, self._event_handlers)
            self._cancel_event_handler_locked(event, removed)
            if event == "dialog":
                self._update_dialog_interest()
            if event in {"console", "pageerror"}:
                self._event_handler_cursors.pop((event, id(f)), None)
                if removed is not f:
                    self._event_handler_cursors.pop((event, id(removed)), None)
            if self._closed or self._disconnecting_over_cdp:
                return
            if event == "console" and not self._event_handlers.get("console"):
                detach_worker_forwards = True
                try:
                    self._set_worker_forwarding_interest(False)
                except Exception:
                    pass
            if event in {"console", "worker"} and not (
                self._event_handlers.get("console") or self._event_handlers.get("worker")
            ):
                try:
                    self._set_worker_event_interest(False)
                except Exception:
                    pass
                with self._worker_thread_lock:
                    self._worker_thread_stop.set()
        self._wait_for_event_handler_removal(event, removed)
        if detach_worker_forwards:
            self._detach_worker_console_propagation()

    def _ack_event_batch(self) -> bool:
        ack_batch = getattr(self._event_stream, "ack_batch", None)
        if not callable(ack_batch):
            return True
        try:
            _call(ack_batch)
        except Error:
            return False
        return True

    def _event_pump(self) -> None:
        while self._event_listeners_active():
            try:
                batch = json.loads(_call(self._event_stream.wait_batch, 500.0, 64))
            except Error:
                break
            if not isinstance(batch, list):
                if not self._ack_event_batch():
                    break
                continue
            stop_after_ack = False
            terminal_consumed = False
            for envelope in batch:
                if not isinstance(envelope, dict):
                    continue
                kind = str(envelope.get("kind") or "")
                if kind == "_closed":
                    terminal_consumed = True
                    stop_after_ack = True
                    break
                if kind == "_overflow":
                    self._reconcile_event_stream_overflow(envelope.get("payload"))
                    continue
                if kind not in _PAGE_OBSERVATION_EVENTS:
                    continue
                event_sequence = envelope.get("seq")
                if isinstance(event_sequence, bool) or not isinstance(event_sequence, int):
                    event_sequence = None
                self._handle_observation_event(
                    kind,
                    envelope.get("payload"),
                    event_sequence=event_sequence,
                )
                if not self._event_listeners_active():
                    stop_after_ack = True
                    break
            if not self._ack_event_batch():
                break
            self._note_event_batch_consumed(terminal_consumed)
            if stop_after_ack:
                return

    def _reconcile_event_stream_overflow(self, payload: Any) -> None:
        dropped = payload.get("dropped") if isinstance(payload, dict) else None
        try:
            dropped_count = max(int(dropped), 0)
        except (TypeError, ValueError):
            dropped_count = 0
        warnings.warn(
            f"rustwright page event stream overflow: dropped {dropped_count} event(s)",
            RuntimeWarning,
            stacklevel=2,
        )

    def _handle_observation_event(
        self,
        event: str,
        payload: Any,
        *,
        event_sequence: Optional[int] = None,
    ) -> None:
        payload = payload if isinstance(payload, dict) else {}
        if event == "dialog":
            self._handle_dialog_event(payload)
        elif event == "console":
            self._handle_console_event(payload, event_sequence=event_sequence)
        elif event == "pageerror":
            self._handle_page_error_event(payload, event_sequence=event_sequence)
        elif event in {"load", "domcontentloaded"}:
            self._handle_page_cdp_event(event)
        elif event == "framenavigated":
            self._dispatch_event_handlers(event, self._frame_from_navigated_payload(payload))
        elif event in {"frameattached", "framedetached"}:
            self._handle_frame_lifecycle_event(event, payload)
        if event_sequence is not None and event in {"frameattached", "framenavigated", "framedetached"}:
            with self._event_dispatch_condition:
                self._last_observation_sequence = event_sequence
                self._event_dispatch_condition.notify_all()

    def _observation_start(self, *events: str) -> Optional[int]:
        if not any(self._event_handlers.get(event) for event in events):
            return None
        if _EVENT_DISPATCH_OWNER.get() is not None or threading.current_thread() is self._event_pump_thread:
            return None
        if not hasattr(self._event_stream, "last_observation"):
            return None
        return self._core.event_cursor()

    def _settle_observations(self, start: int) -> None:
        # Only wait for events already in the log when the action finishes.
        last = self._event_stream.last_observation(start)
        if last is None:
            return
        deadline = time.monotonic() + 0.5
        with self._event_dispatch_condition:
            while self._last_observation_sequence < last and self._event_listeners_active():
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self._event_pump_terminal_consumed:
                    return
                hand_over()
                self._event_dispatch_condition.wait(remaining)

    def _handle_console_event(
        self,
        payload: dict[str, Any],
        *,
        event_sequence: Optional[int] = None,
    ) -> None:
        if event_sequence is not None:
            payload = dict(payload)
            payload["__rustwright_cdp_event_seq"] = event_sequence
        event = ConsoleMessage(self, payload)
        self._dispatch_console_event(event, event_sequence=event_sequence)

    def _dispatch_console_event(
        self,
        event: ConsoleMessage,
        *,
        event_sequence: Optional[int] = None,
    ) -> None:
        self._dispatch_event_handlers("console", event, event_sequence=event_sequence)
        with self._console_dispatch_condition:
            self._console_dispatch_generation += 1
            self._console_dispatch_condition.notify_all()

    def _handle_page_error_event(
        self,
        payload: dict[str, Any],
        *,
        event_sequence: Optional[int] = None,
    ) -> None:
        event = _page_error_from_payload(payload)
        self._dispatch_page_error_event(event, event_sequence=event_sequence)

    def _dispatch_page_error_event(
        self,
        event: Error,
        *,
        event_sequence: Optional[int] = None,
    ) -> None:
        self._dispatch_event_handlers("pageerror", event, event_sequence=event_sequence)

    def _page_cdp_event_generation(self, event: str) -> int:
        with self._page_cdp_event_condition:
            return self._page_cdp_event_generations.get(event, 0)

    def _wait_for_page_cdp_event_dispatch(
        self,
        event: str,
        generation: int,
        timeout: float,
    ) -> None:
        if not self._event_handlers.get(event):
            return
        deadline = time.monotonic() + min(max(timeout, 0.0) / 1000, 0.5)
        with self._page_cdp_event_condition:
            while self._page_cdp_event_generations.get(event, 0) <= generation:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return
                hand_over()
                self._page_cdp_event_condition.wait(timeout=remaining)

    def _mark_context_pageload_pending(self) -> None:
        with self._context_pageload_lock:
            self._context_pageload_pending = True

    def _clear_context_pageload_pending(self) -> None:
        with self._context_pageload_lock:
            self._context_pageload_pending = False

    def _dispatch_context_pageload_if_pending(self) -> None:
        with self._context_pageload_lock:
            if not self._context_pageload_pending:
                return
            self._context_pageload_pending = False
        if self._context is not None:
            try:
                _emit_event(self._context._event_handlers, "pageload", self)
            except Exception:
                pass

    def _handle_page_cdp_event(self, event: str) -> None:
        self._dispatch_event_handlers(event, self)
        with self._page_cdp_event_condition:
            self._page_cdp_event_generations[event] = (
                self._page_cdp_event_generations.get(event, 0) + 1
            )
            self._page_cdp_event_condition.notify_all()

    def _handle_frame_lifecycle_event(self, event: str, payload: dict[str, Any]) -> None:
        envelope = {"params": payload}
        frame = self._frame_from_attached_payload(envelope) if event == "frameattached" else self._frame_from_detached_payload(envelope)
        self._dispatch_frame_lifecycle_event(event, frame)

    def _dispatch_frame_lifecycle_event(self, event: str, frame: Frame) -> None:
        self._dispatch_event_handlers(event, frame)

    def _record_request(self, request: Request) -> Request:
        with self._network_history_lock_for():
            request = self._adopt_request(request)
            self._record_network_event("request", request)
            return request

    def _request_key(self, request: Request) -> Optional[tuple[str, str]]:
        if request._hop_id is not None:
            return ("hop", str(request._hop_id))
        if not request._request_id or not request.url:
            return None
        return (str(request._request_id), request.url)

    def _adopt_request(self, request: Request) -> Request:
        with self._network_history_lock_for():
            key = self._request_key(request)
            if key is None:
                return request
            existing = self._requests_by_key.get(key)
            if existing is None:
                self._requests_by_key[key] = request
                return request
            if existing._handle is None and request._revision >= existing._revision:
                existing._revision = request._revision
                existing._failure_text = request._failure_text
            return existing

    def _remember_fulfilled_route_body(self, request_id: int | str, body: bytes) -> None:
        with self._network_history_lock_for():
            # Earlier redirect hops can share the network id. Only the next response owns this body.
            self._fulfilled_route_bodies[request_id] = body
            while len(self._fulfilled_route_bodies) > 200:
                self._fulfilled_route_bodies.pop(next(iter(self._fulfilled_route_bodies)))
            self._prune_navigation_responses_locked()

    def _ensure_console_thread(self) -> None:
        self._event_stream.enable_runtime()

    def _ensure_page_error_thread(self) -> None:
        self._event_stream.enable_runtime()

    def _ensure_crash_thread(self) -> None:
        if self._crashed:
            return
        existing = self._crash_thread
        if existing is not None and existing.is_alive():
            return
        browser = self._context._browser if self._context is not None else None
        if browser is None or not self._target_id:
            return
        if self._closing or self._closed or browser._closed:
            return
        session = browser._root_session()
        try:
            self._crash_waiter = session._event_waiter("Target.targetCrashed")
            session.send("Target.setDiscoverTargets", {"discover": True})
        except Error:
            try:
                session.detach()
            except Error:
                pass
            return
        self._crash_session = session
        thread = threading.Thread(target=self._crash_loop, daemon=True, name="rustwright-page-crash-listener")
        self._crash_thread = thread
        thread.start()

    def _crash_loop(self) -> None:
        session = self._crash_session
        waiter = self._crash_waiter
        if session is None or waiter is None:
            return
        try:
            while self._event_listeners_active() and not self._crashed:
                try:
                    payload = session._wait_for_event("Target.targetCrashed", timeout=500.0, waiter=waiter)
                except TimeoutError:
                    continue
                except Error:
                    break
                if str(payload.get("targetId") or "") != self._target_id:
                    continue
                self._mark_crashed()
                break
        finally:
            try:
                session.detach()
            except Error:
                pass
            if self._crash_session is session:
                self._crash_session = None
                self._crash_waiter = None

    def _ensure_download_thread(self) -> None:
        existing = self._download_thread
        if existing is not None and existing.is_alive():
            return
        self._download_waiter = self._download_event_waiter()
        thread = threading.Thread(target=self._download_loop, daemon=True, name="rustwright-download-listener")
        self._download_thread = thread
        thread.start()

    def _download_loop(self) -> None:
        while self._event_listeners_active():
            if not self._event_handlers.get("download"):
                _sleep(0.05)
                continue
            try:
                event = self._wait_for_download_event(timeout=500.0, waiter=self._download_waiter)
            except TimeoutError:
                continue
            except Error:
                break
            self._dispatch_event_handlers("download", event)

    def _ensure_file_chooser_thread(self) -> None:
        existing = self._file_chooser_thread
        if existing is not None and existing.is_alive():
            return
        self._file_chooser_waiter = self._file_chooser_event_waiter()
        thread = threading.Thread(
            target=self._file_chooser_loop,
            daemon=True,
            name="rustwright-filechooser-listener",
        )
        self._file_chooser_thread = thread
        thread.start()

    def _file_chooser_loop(self) -> None:
        while self._event_listeners_active():
            if not self._event_handlers.get("filechooser"):
                _sleep(0.05)
                continue
            try:
                event = self._wait_for_file_chooser_event(timeout=500.0, waiter=self._file_chooser_waiter)
            except TimeoutError:
                continue
            except Error:
                break
            if not self._should_dispatch_file_chooser_listener_event(event):
                continue
            self._dispatch_event_handlers("filechooser", event)

    def _should_dispatch_file_chooser_listener_event(self, event: FileChooser) -> bool:
        key = (
            getattr(event, "_frame_id", ""),
            int(getattr(event, "_backend_node_id", 0) or 0),
            getattr(event, "_mode", ""),
        )
        now = time.monotonic()
        if key == self._file_chooser_last_dispatch_key and now - self._file_chooser_last_dispatch_at < 0.05:
            return False
        self._file_chooser_last_dispatch_key = key
        self._file_chooser_last_dispatch_at = now
        return True

    def _ensure_popup_thread(self) -> None:
        existing = self._popup_thread
        if existing is not None and existing.is_alive():
            return
        thread = threading.Thread(
            target=self._popup_loop,
            args=(self._popup_event_waiter(),),
            daemon=True,
            name="rustwright-popup-listener",
        )
        self._popup_thread = thread
        thread.start()

    def _popup_loop(self, waiter: Any) -> None:
        _listen_for_targets(self, "popup", waiter, self._wait_for_popup_event)

    def _ensure_websocket_thread(self) -> None:
        existing = self._websocket_thread
        if existing is not None and existing.is_alive():
            return
        self._websocket_waiter = self._core.websocket_event_waiter("created")
        thread = threading.Thread(target=self._websocket_loop, daemon=True, name="rustwright-websocket-listener")
        self._websocket_thread = thread
        thread.start()

    def _websocket_loop(self) -> None:
        while self._event_listeners_active():
            if not self._event_handlers.get("websocket"):
                _sleep(0.05)
                continue
            try:
                event = self._wait_for_websocket_event(timeout=500.0, waiter=self._websocket_waiter)
            except TimeoutError:
                continue
            except Error:
                break
            self._dispatch_event_handlers("websocket", event)

    def _ensure_worker_thread(self) -> None:
        with self._event_dispatch_condition, self._worker_thread_lock:
            if not self._event_listeners_active():
                return
            if not (self._event_handlers.get("console") or self._event_handlers.get("worker")):
                return
            self._worker_thread_stop.clear()
            if self._worker_thread is not None and self._worker_thread.is_alive():
                return
            # Auto-attachment is already active. This only reserves a local cursor.
            self._worker_waiter = self._worker_event_waiter()
            self._worker_thread = threading.Thread(
                target=self._worker_loop, daemon=True, name="rustwright-worker-listener"
            )
            self._worker_thread.start()

    def _worker_loop(self) -> None:
        current_thread = threading.current_thread()
        try:
            while self._event_listeners_active():
                lock = getattr(self, "_worker_thread_lock", None)
                if lock is None:
                    lock = threading.Lock()
                    self._worker_thread_lock = lock
                with lock:
                    if self._worker_thread is not current_thread:
                        return
                    has_handlers = bool(self._event_handlers.get("worker") or self._event_handlers.get("console"))
                    if self._worker_thread_stop.is_set() and not has_handlers:
                        self._worker_thread = None
                        return
                if not has_handlers:
                    hand_over()
                    self._worker_thread_stop.wait(0.05)
                    continue
                try:
                    event = self._wait_for_worker_event(timeout=50.0, waiter=self._worker_waiter)
                except TimeoutError:
                    continue
                except Error:
                    break
                self._dispatch_event_handlers("worker", event)

        finally:
            lock = getattr(self, "_worker_thread_lock", None)
            if lock is None:
                lock = threading.Lock()
                self._worker_thread_lock = lock
            with lock:
                if self._worker_thread is current_thread:
                    self._worker_thread = None


class _PointerCall:
    def __init__(self, owner: Any, method: str, args: dict[str, Any]):
        self.method = method
        surface, self.operation = method.split(".")
        handle = surface == "ElementHandle"
        if surface == "Page":
            self.page = owner
        elif handle:
            self.page = owner._locator._page
        else:
            self.page = owner._page
        options = _clean_options({
            "modifiers": _normalize_action_modifiers(args.get("modifiers"), method=method),
            "position": _normalize_action_position(args.get("position"), method=method),
            "delay": _normalize_action_delay(args.get("delay"), method=method),
            "button": _normalize_action_button(args.get("button"), method=method),
            "click_count": _normalize_action_click_count(args.get("click_count"), method=method),
        })
        for key in ("force", "trial"):
            if args.get(key) is not None:
                options[key] = _normalize_boolean_option(args[key], method=method, name=key)
        if self.operation == "click" and args.get("no_wait_after") is not None:
            options["no_wait_after"] = _normalize_boolean_option(
                args["no_wait_after"], method=method, name="no_wait_after",
            )
        if args.get("scroll") is not None:
            options["scroll"] = _normalize_choice_option(
                args["scroll"], method=method, name="scroll", allowed={"none"}, choices="none",
            )
        if "selector" in args:
            name = {"click": "_click", "set_checked": "check"}.get(self.operation, self.operation)
            selector = _normalize_selector_option(
                args["selector"], method=method,
                missing_type_error=(
                    f"Frame.{name}() missing 1 required positional argument: 'selector'"
                    if surface == "Page" or self.operation == "click" else None
                ),
            )
            locator = Locator(owner, selector)
        else:
            locator = owner._locator if handle else owner
        options["timeout"] = _default_timeout_for_method(self.page, args.get("timeout"), method=method)
        self.strict = True
        if "selector" in args:
            self.strict = _selector_strict(self.page, {"strict": args.get("strict"), "strict_method": method})
        if self.operation == "tap" and not handle:
            self.page._ensure_touch_enabled(method)
        if handle:
            owner._ensure_not_disposed(self.operation)
        if self.operation == "set_checked":
            options["checked"] = bool(args["checked"])
        if args.get("steps") is not None:
            mouse_steps = surface in {"Locator", "ElementHandle"} and self.operation in {"click", "dblclick"}
            step_method = "Mouse.move" if mouse_steps else method
            options["steps"] = max(1, _normalize_integer_option(args["steps"], method=step_method, name="steps"))
        _raise_if_owner_unavailable(self.page, method=method)
        locator._check_selector_input(method)
        self.locator = locator
        self.selector = "*" if handle else locator._selector
        if isinstance(locator._frame, Frame) and not locator._frame._is_main:
            options["frame_id"] = locator._frame._document_frame_id()
        self.extra = locator._frame_args()
        if handle:
            self.extra["handle"] = _json(owner._handle._payload)
        self.options = options
        self.trace = None

    def begin(self) -> None:
        if self.method == "Page.click":
            self.trace = self.page._trace_begin_action("click", {"selector": self.selector, **self.options})
        self.release = self.page._begin_dialog_operation()

    def arguments(self) -> tuple[str, bool, str, str]:
        return self.selector, self.strict, self.operation, _json(self.options)

    def finish(self, error: Optional[BaseException]) -> None:
        self.release()
        if self.method == "Page.click":
            self.page._trace_end_action(self.trace, error=error)
        if isinstance(error, Exception):
            _raise_if_owner_unavailable(self.page, use_close_reason=True, method=self.method)

    def run(self) -> None:
        self.begin()
        try:
            result = self.locator._target_state(self.options["timeout"], pointer=self)
        except BaseException as error:
            self.finish(error)
            raise
        self.finish(None)
        if result:
            self.page._slow_mo()


class _UnreportedNetwork:
    """Record ownership before a popup has a Python Page, including failed setup."""

    _network_history_lock_for = Page._network_history_lock_for
    _request_key = Page._request_key
    _adopt_request = Page._adopt_request
    _record_request = Page._adopt_request
    _transfer_fulfilled_route_body_locked = Page._transfer_fulfilled_route_body_locked

    def __init__(self, context_core, handle, timeout):
        self._context_core = context_core
        self._handle = handle
        self._default_timeout = timeout
        self._network_history_lock = threading.RLock()
        self._requests_by_key = weakref.WeakValueDictionary()
        self._fulfilled_route_bodies = {}

    @property
    def _core(self):
        page = self._context_core.network_page(self._handle)
        if page is None:
            raise TargetClosedError(_TARGET_CLOSED_MESSAGE)
        return page

    def _record_response(self, response):
        return response

    def _prune_navigation_responses(self):
        pass

    def bind(self, page):
        with self._network_history_lock:
            page._network_history_lock = self._network_history_lock
            page._requests_by_key = self._requests_by_key
            for request in list(self._requests_by_key.values()):
                request._page = page
                if request._response is not None:
                    request._response._page = page


class Locator(_LocatorGetters, _EventEmitter):
    def __init__(self, frame_or_page: Frame | Page, selector: str):
        self._frame = getattr(frame_or_page, "_main_frame", frame_or_page)
        self._selector = selector

    @property
    def _impl_obj(self) -> "Locator":
        return self

    @property
    def _page(self) -> Page:
        return self._frame.page if isinstance(self._frame, Frame) else self._frame

    @property
    def page(self) -> Page:
        return self._page

    def __repr__(self) -> str:
        return f"<Locator frame={self._frame!r} selector={self._selector!r}>"

    def _frame_args(self) -> dict[str, Any]:
        path = getattr(self._frame, "_locator_path", ())
        return {"frame": path} if path else {}

    def nth(self, index: Any) -> "Locator":
        return Locator(self._frame, _build_selector("nth", self._selector, value=str(index)))

    @property
    def first(self) -> "Locator":
        return self.nth(0)

    @property
    def last(self) -> "Locator":
        return self.nth(-1)

    @property
    def visible(self) -> "Locator":
        return self.filter(visible=True)

    def within(self, locator: "Locator") -> "Locator":
        return locator.locator(self)

    def _for_lookup(self, owner: str, options: Optional[dict[str, Any]]) -> tuple["Locator", _Lookup]:
        method = (options or {}).get("strict_method") or f"{owner}.{sys._getframe(2).f_code.co_name}"
        strict = _selector_strict(self._page, {**(options or {}), "strict_method": method})
        self._validate_selector(method)
        return self, _Lookup(method, strict)

    def _ensure_single(self, action: str, *, lookup: _Lookup = _LOCATOR_CALL) -> None:
        if not lookup.strict:
            return
        method = lookup.method or _locator_method_for_action(action)
        info = self._target_state(method=method, lookup=lookup)
        count = int(info.get("count") or 0)
        if count > 1:
            raise Error(
                f"{method}: strict mode violation: {self._render()} resolved to {count} elements while trying to {action}"
            )

    def filter(
        self,
        *,
        has_text: Any = None,
        has_not_text: Any = None,
        has: Optional["Locator"] = None,
        has_not: Optional["Locator"] = None,
        visible: Optional[bool] = None,
    ) -> "Locator":
        for value, name in ((has, "has"), (has_not, "hasNot")):
            if value is not None:
                if not isinstance(value, Locator):
                    getattr(value, "_impl_obj")
                if not self._frame._same_live_frame(value._frame):
                    raise Error(f'Inner "{name}" locator must belong to the same frame.')
        return Locator(self._frame, _build_selector(
            "filter", self._selector,
            **{key: value._selector for key, value in (("has", has), ("has_not", has_not)) if value is not None},
            has_text=None if has_text is None else _text_matcher(has_text),
            has_not_text=None if has_not_text is None else _text_matcher(has_not_text),
            visible=None if visible is None else bool(visible),
        ))

    def _relative_to(self, frame: Frame) -> str:
        if not self._frame._same_live_frame(frame):
            raise Error("Locators must belong to the same frame.")
        return self._selector

    def and_(self, locator: "Locator") -> "Locator":
        other = locator._impl_obj._relative_to(self._frame)
        return Locator(self._frame, _build_selector("and", self._selector, value=other))

    def or_(self, locator: "Locator") -> "Locator":
        other = locator._impl_obj._relative_to(self._frame)
        return Locator(self._frame, _build_selector("or", self._selector, value=other))

    def locator(
        self,
        selector_or_locator: Any,
        *,
        has_text: Any = None,
        has_not_text: Any = None,
        has: Optional["Locator"] = None,
        has_not: Optional["Locator"] = None,
    ) -> "Locator":
        if isinstance(selector_or_locator, str):
            selector = _build_selector("child", self._selector, value=selector_or_locator)
        else:
            if not self._frame._same_live_frame(selector_or_locator._frame):
                raise Error("Locators must belong to the same frame.")
            selector = _build_selector("chain", self._selector, value=selector_or_locator._selector)
        return _apply_locator_options(
            Locator(self._frame, selector),
            {"has_text": has_text, "has_not_text": has_not_text, "has": has, "has_not": has_not},
        )

    def frame_locator(self, selector: str) -> FrameLocator:
        return FrameLocator(self._frame, _build_selector("child", self._selector, value=selector))

    def describe(self, description: str) -> "Locator":
        return Locator(self._frame, _build_selector("describe", self._selector, value=str(description)))

    @property
    def description(self) -> Optional[str]:
        return _rustwright._selector_description(self._selector) or None

    def normalize(self) -> "Locator":
        return self

    def _render(self) -> str:
        try:
            return _rustwright._selector_render(self._selector)
        except (TypeError, ValueError, RuntimeError):
            return f"locator({self._selector!r})"

    def _waiting_log(self) -> str:
        return f"\nCall log:\n  - waiting for {self._render()}"

    def _validate_selector(self, method: str) -> None:
        self._check_selector_input(method)
        _call_with_method_prefix(method, _rustwright._selector_validate, self._selector)

    def _check_selector_input(self, method: str) -> None:
        if getattr(self._frame, "_detached", False):
            raise Error(f"{method}: Frame was detached")
        if not isinstance(self._selector, str):
            raise Error(f"{method}: selector: expected string, got {_playwright_type_name(self._selector)}")
        if not self._selector.isascii() and re.search(r"[\ud800-\udfff]", self._selector):
            raise Error(f"{method}: Selector contains an unpaired Unicode surrogate")

    def _eval_write(self, body: str, timeout: Optional[float] = None, *, method: Optional[str] = None, lookup: _Lookup = _LOCATOR_CALL) -> Any:
        return self._eval(body, timeout, method=method, write=True, lookup=lookup)

    def _eval(
        self, body: str, timeout: Optional[float] = None, *, method: Optional[str] = None, write: bool = False,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> Any:
        method = lookup.method or method
        self._check_selector_input(method or "Locator")
        args = (
            self._page._core.locator_eval,
            self._selector, lookup.strict,
            body,
            self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
            write,
        )
        result = _call_with_method_prefix(method, *args, **self._frame_args())
        return _decode_json_result_json(result)

    def _native_locator_fast_path(
        self,
        operation: str,
        *,
        timeout: Optional[float],
        method: str,
        args: Optional[dict[str, Any]] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> Any:
        method = lookup.method or method
        self._check_selector_input(method)
        payload = args or {}
        result = _call_with_method_prefix(
            method,
            self._page._core.locator_fast_path,
            self._selector, lookup.strict,
            operation,
            _json(payload),
            self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
            **self._frame_args(),
        )
        return _decode_json_result_json(result)

    def _try_fast_simple_attribute_text_read(
        self,
        *,
        property_name: str,
        timeout: Optional[float],
        method: str,
        action: str,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> Any:
        result = self._native_locator_fast_path(
            "attribute_text",
            timeout=timeout,
            method=method,
            args={"property": property_name},
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return result.get("value")
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to {action}")
        return _MISSING

    def _try_fast_simple_attribute_visibility(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "attribute_visibility",
            timeout=timeout,
            method="Locator.is_visible",
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return bool(result.get("value"))
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to check visibility")
        return _MISSING

    def _try_fast_simple_css_count(self, *, timeout: Optional[float]) -> Any:
        result = self._native_locator_fast_path(
            "css_count",
            timeout=timeout,
            method="Locator.count",
            lookup=_COLLECTION_CALL,
        )
        if isinstance(result, dict) and result.get("ok"):
            return int(result.get("count") or 0)
        return _MISSING

    def _try_fast_simple_css_text_read(
        self,
        *,
        property_name: str,
        timeout: Optional[float],
        method: str,
        action: str,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> Any:
        result = self._native_locator_fast_path(
            "css_text",
            timeout=timeout,
            method=method,
            args={"property": property_name},
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return result.get("value")
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to {action}")
        return _MISSING

    def _try_fast_simple_css_all_texts(
        self,
        *,
        property_name: str,
        timeout: Optional[float],
        method: str,
    ) -> Any:
        result = self._native_locator_fast_path(
            "css_all_texts",
            lookup=_COLLECTION_CALL,
            timeout=timeout,
            method=method,
            args={"property": property_name},
        )
        if isinstance(result, dict) and result.get("ok"):
            values = result.get("values")
            return values if isinstance(values, list) else []
        return _MISSING

    def _try_fast_simple_css_attribute(self, name: str, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_attribute",
            timeout=timeout,
            method="Locator.get_attribute",
            args={"name": name},
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            value = result.get("value")
            return None if value is None else str(value)
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to get attribute")
        return _MISSING

    def _try_fast_simple_css_inner_html(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_inner_html",
            timeout=timeout,
            method="Locator.inner_html",
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            value = result.get("value")
            return "" if value is None else str(value)
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to read inner HTML")
        return _MISSING

    def _try_fast_simple_css_visibility(self, *, lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_visibility",
            timeout=None,
            method="Locator.is_visible",
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return bool(result.get("value"))
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to check visibility")
        return _MISSING

    def _try_fast_simple_css_enabled_state(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_enabled",
            timeout=timeout,
            method="Locator.is_enabled",
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return bool(result.get("value"))
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to check enabled state")
        return _MISSING

    def _try_fast_simple_css_bounding_box(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_bounding_box",
            timeout=timeout,
            method="Locator.bounding_box",
            lookup=lookup,
        )
        if isinstance(result, dict) and result.get("ok"):
            box = result.get("box")
            if box is None:
                return None
            if isinstance(box, dict):
                return {
                    "x": float(box.get("x") or 0),
                    "y": float(box.get("y") or 0),
                    "width": float(box.get("width") or 0),
                    "height": float(box.get("height") or 0),
                }
        if isinstance(result, dict) and result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to read bounding box")
        return _MISSING

    def _try_fast_simple_role_count(self, *, timeout: Optional[float]) -> Any:
        result = self._native_locator_fast_path(
            "role_count",
            timeout=timeout,
            method="Locator.count",
            lookup=_COLLECTION_CALL,
        )
        if isinstance(result, dict) and result.get("ok"):
            return int(result.get("count") or 0)
        return _MISSING

    def _try_fast_simple_role_attribute(self, name: str, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "role_attribute",
            timeout=timeout,
            method="Locator.get_attribute",
            args={"name": name},
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            return result.get("value")
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to get attribute")
        return _MISSING

    def _try_fast_simple_role_visibility(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "role_visibility",
            timeout=timeout,
            method="Locator.is_visible",
            lookup=lookup,
        )
        if isinstance(result, dict) and result.get("ok"):
            return bool(result.get("value"))
        if isinstance(result, dict) and result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to check visibility")
        return _MISSING

    def _try_fast_simple_text_visibility(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "text_visibility",
            timeout=timeout,
            method="Locator.is_visible",
            lookup=lookup,
        )
        if isinstance(result, dict) and result.get("ok"):
            return bool(result.get("value"))
        if isinstance(result, dict) and result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to check visibility")
        return _MISSING

    def _target_state(
        self,
        timeout: Optional[float] = None,
        *,
        method: Optional[str] = None,
        scroll: bool = False,
        stable: bool = False,
        receives_events: bool = False,
        project_rect: bool = False,
        action_position: Optional[dict[str, Any]] = None,
        lookup: _Lookup = _LOCATOR_CALL,
        pointer: Optional[_PointerCall] = None,
        checkpoint_ms: Optional[float] = None,
        lookup_checkpoint: bool = False,
    ) -> Any:
        # A pointer request owns the complete state check and input transaction.
        # Never retry this branch in the Python read loop.
        if pointer is not None:
            return _call_with_method_prefix(
                pointer.method, self._page._core.action, *pointer.arguments(),
                **pointer.extra, **_action_cancel_kwargs(),
            )
        method = lookup.method or method
        self._check_selector_input(method or "Locator")
        options = {
            "scroll": bool(scroll),
            "stable": bool(stable),
            "receives_events": bool(receives_events),
            "stable_position_required": True,
            "action_position": None
            if action_position is None
            else {
                "x": float(action_position.get("x", 0)),
                "y": float(action_position.get("y", 0)),
            },
        }
        if project_rect:
            options["project_rect"] = True
        if checkpoint_ms is not None:
            options["checkpoint_ms"] = checkpoint_ms
            options["lookup"] = lookup_checkpoint
        result = _call_with_method_prefix(
            method,
            self._page._core.locator_probe_state,
            self._selector, lookup.strict,
            _json(options),
            self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
            **_action_cancel_kwargs(),
            **self._frame_args(),
        )
        return _decode_json_result_json(result)

    def _select_apply(
        self,
        values: list[str],
        labels: list[str],
        indexes: list[int],
        *,
        timeout: float,
        method: str,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> dict[str, Any]:
        result = _call_action(
            _call_with_method_prefix,
            method,
            self._page._core.locator_select_apply,
            self._selector, lookup.strict,
            _json(values),
            _json(labels),
            _json(indexes),
            timeout,
            **self._frame_args(),
        )
        return _decode_json_result_json(result)

    @staticmethod
    def _state_matches(info: dict[str, Any], state: str) -> bool:
        if state == "attached":
            return bool(info.get("attached"))
        if state == "visible":
            return bool(info.get("attached") and info.get("visible"))
        if state == "enabled":
            return bool(info.get("attached") and info.get("enabled"))
        if state == "selectable":
            return bool(info.get("attached") and info.get("visible") and info.get("enabled"))
        if state == "editable":
            return bool(info.get("attached") and info.get("visible") and info.get("enabled") and info.get("editable"))
        if state == "stable":
            return bool(info.get("attached") and info.get("visible"))
        if state == "actionable":
            return bool(
                info.get("attached")
                and info.get("visible")
                and info.get("enabled")
                and info.get("receives_events")
            )
        return bool(info.get("attached"))

    def _wait_for_single(
        self,
        action: str,
        *,
        state: str = "attached",
        timeout: Optional[float] = None,
        check_stable: bool = True,
        scroll: bool = False,
        action_position: Optional[dict[str, Any]] = None,
        lookup: _Lookup = _LOCATOR_CALL,
        force: bool = False,
    ) -> dict[str, Any]:
        _check_action_cancelled()
        method = lookup.method or _locator_method_for_action(action)
        _raise_if_owner_unavailable(self._page, method=method)
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        timeout_disabled = timeout_ms <= 0
        deadline = time.monotonic() + (24 * 60 * 60 if timeout_disabled else max(timeout_ms, 0.0) / 1000)
        last_info: dict[str, Any] = {}
        requires_stable = check_stable and state in {"actionable", "stable"}

        while True:
            _check_action_cancelled()
            _raise_if_owner_unavailable(self._page, method=method)
            remaining_ms = max((deadline - time.monotonic()) * 1000, 1.0)
            command_timeout = _actionability_probe_timeout(remaining_ms, timeout_disabled)
            try:
                last_info = self._target_state(
                    command_timeout,
                    method=method,
                    scroll=scroll or state == "actionable",
                    project_rect=action == "read bounding box",
                    lookup_checkpoint=action in {"select text", "drag"} and not last_info.get("attached"),
                    checkpoint_ms=remaining_ms if not force and action in {
                        "type", "press", "press sequentially", "focus", "blur", "drag", "set input files",
                        "select option", "select text", "wait for element state",
                    } else None,
                    stable=requires_stable,
                    receives_events=state == "actionable",
                    action_position=action_position,
                    lookup=lookup,
                )
            except TimeoutError as exc:
                if getattr(exc, "_rustwright_wait_log", None):
                    raise
                # A single actionability probe that exceeds its own budget is transient,
                # not fatal: over a high-latency remote-CDP transport one probe's round
                # trips can outlast a small fixed cap. Surface owner unavailability
                # immediately, otherwise keep polling until the outer deadline instead of
                # aborting the whole action (matches Playwright and the fill/select-apply
                # loops). Doing this before the deadline check means a page/context/browser
                # that closed mid-probe raises the precise owner error rather than a
                # generic timeout when the deadline coincides.
                _raise_if_owner_unavailable(self._page, method=method)
                if time.monotonic() >= deadline:
                    break
                _sleep_until_next_poll(deadline)
                continue
            _check_action_cancelled()
            count = int(last_info.get("count") or 0)
            if lookup.strict and count > 1:
                raise Error(
                    f"{method}: strict mode violation: {self._render()} resolved to {count} elements while trying to {action}"
                )
            if self._state_matches(last_info, state) and (not requires_stable or bool(last_info.get("stable"))):
                return last_info
            if time.monotonic() >= deadline:
                break
            _sleep_until_next_poll(deadline)

        count = int(last_info.get("count") or 0)
        detail = "no element matched" if count == 0 else f"last state was {dict(sorted(last_info.items()))}"
        raise TimeoutError(
            f"timed out waiting for locator to be {state} while trying to {action}; {detail}{self._waiting_log()}"
        )

    def _wait_for_forced_visible_pointer_action(
        self,
        action: str,
        *,
        method: str,
        timeout: Optional[float],
        action_position: Optional[dict[str, Any]] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> dict[str, Any]:
        info = self._wait_for_single(
            action,
            state="attached",
            timeout=timeout,
            check_stable=False,
            force=True,
            action_position=action_position,
            lookup=lookup,
        )
        if not bool(info.get("visible")):
            raise Error(f"{method}: Element is not visible")
        return info

    def _owner_frame(self) -> Frame:
        owners = _call(_rustwright._selector_frames, self._selector)
        if not owners:
            return self._frame
        parent = self._frame
        for owner in owners:
            frame = self._page._frame_from_path((*parent._locator_path, owner))
            frame._bound_parent = parent
            parent = frame
        return parent

    def _evaluate_with_method(
        self,
        expression: str,
        arg: Any = None,
        *,
        timeout: Optional[float] = None,
        method: str,
        kind: str = "user",
        lookup_selector: Optional[str] = None,
        report_miss: bool = False,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> Any:
        expression = _normalize_string_option(expression, method=method, name="expression")
        self._validate_selector(method)
        return _evaluate_value(
            self._page, self._owner_frame(), expression, arg, method, locator=self, by_value=True, kind=kind,
            lookup_selector=lookup_selector, report_miss=report_miss, strict=lookup.strict,
            timeout=self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
        )

    def evaluate(self, expression: str, arg: Any = None, *, timeout: Optional[_Milliseconds] = None) -> Any:
        return self._evaluate_with_method(expression, arg, timeout=timeout, method="Locator.evaluate")

    def _evaluate_handle_with_method(
        self,
        expression: str,
        arg: Any = None,
        *,
        timeout: Optional[float] = None,
        method: str,
    ) -> JSHandle:
        expression = _normalize_string_option(expression, method=method, name="expression")
        self._validate_selector(method)
        return _evaluate_value(
            self._page, self._owner_frame(), expression, arg, method, locator=self, by_value=False,
            timeout=self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
        )

    def evaluate_handle(self, expression: str, arg: Any = None, *, timeout: Optional[_Milliseconds] = None) -> JSHandle:
        return self._evaluate_handle_with_method(expression, arg, timeout=timeout, method="Locator.evaluate_handle")

    def _evaluate_all_with_method(
        self,
        expression: str,
        arg: Any = None,
        *,
        method: str,
        none_missing_message: Optional[str] = None,
        kind: str = "user",
    ) -> Any:
        if expression is None:
            if none_missing_message is not None:
                raise TypeError(none_missing_message)
            raise Error(f"{method}: expression: expected string, got undefined")
        expression = _normalize_string_option(expression, method=method, name="expression")
        self._validate_selector(method)
        return _evaluate_value(
            self._page, self._owner_frame(), expression, arg, method, locator=self, all_matches=True, kind=kind,
            timeout=self._page._default_timeout if kind == "engine_read" else None,
        )

    def evaluate_all(self, expression: str, arg: Any = None) -> Any:
        return self._evaluate_all_with_method(
            expression,
            arg,
            method="Locator.evaluate_all",
            none_missing_message="Frame.eval_on_selector_all() missing 1 required positional argument: 'expression'",
        )

    def count(self) -> int:
        fast_count = self._try_fast_simple_css_count(timeout=self._page._default_timeout)
        if fast_count is not _MISSING:
            return int(fast_count)
        fast_count = self._try_fast_simple_role_count(timeout=self._page._default_timeout)
        if fast_count is not _MISSING:
            return int(fast_count)
        fast_count = self._try_fast_simple_label_count(timeout=self._page._default_timeout)
        if fast_count is not _MISSING:
            return int(fast_count)
        return int(_call_with_method_prefix(
            "Locator.count", self._page._core.count,
            self._selector, False, self._page._default_timeout,
            **self._frame_args(),
        ))

    def click(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.click", locals()).run()

    def dispatch_event(
        self,
        type: str,
        event_init: Optional[dict[str, Any]] = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        return self._dispatch_event(type, event_init, timeout=timeout)

    def _dispatch_event(
        self,
        type: str,
        event_init: Optional[dict[str, Any]] = None,
        *,
        timeout: Optional[float] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        type = _normalize_required_string_argument(
            type,
            method="Locator.dispatch_event",
            name="type",
            missing_type_error="Frame.dispatch_event() missing 1 required positional argument: 'type'",
        )
        self._evaluate_with_method(
            _rustwright._DISPATCH_EVENT, [type, event_init or {}], timeout=timeout,
            method="Locator.dispatch_event", kind="engine_write",
            lookup=lookup,
        )
        self._page._slow_mo()

    def dblclick(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.dblclick", locals()).run()

    def _dispatch_drag(
        self,
        *,
        position: Optional[dict[str, Any]],
        timeout: Optional[float],
        steps: int = 1,
        target: Optional["Locator"] = None,
        target_position: Optional[dict[str, Any]] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        action: dict[str, Any] = {"steps": max(1, int(steps))}
        if position is not None:
            action["position"] = {"x": float(position.get("x", 0)), "y": float(position.get("y", 0))}
        if target is not None:
            action.update(
                targetLocator=target._selector,
                targetFrame=target._frame._locator_path,
            )
            if target_position is not None:
                action["targetPosition"] = {
                    "x": float(target_position.get("x", 0)),
                    "y": float(target_position.get("y", 0)),
                }
        _call(
            self._page._core.dispatch_drag,
            self._selector, lookup.strict,
            json.dumps(action),
            self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
            **_action_cancel_kwargs(),
            **self._frame_args(),
        )

    def _try_fast_simple_label_count(self, *, timeout: Optional[float]) -> Any:
        result = self._native_locator_fast_path(
            "label_count",
            timeout=timeout,
            method="Locator.count",
            lookup=_COLLECTION_CALL,
        )
        if isinstance(result, dict) and result.get("ok"):
            return int(result.get("count") or 0)
        return _MISSING

    def _try_fast_simple_label_attribute(self, name: str, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "label_attribute",
            timeout=timeout,
            method="Locator.get_attribute",
            args={"name": name},
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            value = result.get("value")
            return None if value is None else str(value)
        if result.get("type") == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to get attribute")
        return _MISSING

    def _fill(self, value: str, *, action: str, timeout: Optional[float] = None, force: Optional[bool] = None, lookup: _Lookup = _LOCATOR_CALL) -> None:
        method = lookup.method or _locator_method_for_action(action)
        self._check_selector_input(method)
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        _call_with_method_prefix(
            method,
            self._page._core.locator_fill_actionable,
            self._selector, lookup.strict,
            str(value),
            bool(force),
            action,
            timeout_ms,
            **_action_cancel_kwargs(),
            **self._frame_args(),
        )
        self._page._slow_mo()

    def fill(
        self,
        value: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> None:
        return self._fill_impl(value, timeout=timeout, no_wait_after=no_wait_after, force=force)

    def _fill_impl(
        self,
        value: str,
        *,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        value = _normalize_required_string_argument(
            value,
            method="Locator.fill",
            name="value",
            missing_type_error="Frame.fill() missing 1 required positional argument: 'value'",
        )
        self._fill(value, action="fill", timeout=timeout, force=force, lookup=lookup)

    def type(
        self,
        text: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        return self._type(text, delay=delay, timeout=timeout, no_wait_after=no_wait_after)

    def _type(
        self,
        text: str,
        *,
        delay: Optional[float] = None,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        text = _normalize_required_string_argument(
            text,
            method="Locator.type",
            name="text",
            missing_type_error="Frame.type() missing 1 required positional argument: 'text'",
        )
        delay_value = None if delay is None else _normalize_float_option(
            delay, method="Locator.type", name="delay"
        )
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.type")
        # Native typing does not know which keys the page keyboard holds.
        keyboard = getattr(self._page, "_keyboard", None)
        if keyboard is not None and (keyboard._modifiers or keyboard._pressed_keys):
            self._press_sequentially(text, delay=delay_value, timeout=timeout, no_wait_after=no_wait_after, lookup=lookup)
            return
        deadline = None if timeout_ms <= 0 else time.monotonic() + (timeout_ms / 1000)
        self._wait_for_single("type", state="attached", timeout=timeout_ms, lookup=lookup)
        remaining_ms = 0.0 if deadline is None else max((deadline - time.monotonic()) * 1000, 1.0)
        _call(
            self._page._core.type_text_native,
            self._selector, lookup.strict,
            text,
            delay_value,
            remaining_ms,
            **_action_cancel_kwargs(),
            **self._frame_args(),
        )
        self._page._slow_mo()

    def press(
        self,
        key: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        return self._press(key, delay=delay, timeout=timeout, no_wait_after=no_wait_after)

    def _press(
        self,
        key: str,
        *,
        delay: Optional[float] = None,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        key = _normalize_required_string_argument(
            key,
            method="Locator.press",
            name="key",
            missing_type_error="Frame.press() missing 1 required positional argument: 'key'",
        )
        no_wait_after = _normalize_action_boolean(no_wait_after, method="Locator.press", name="no_wait_after")
        delay_value = None if delay is None else _normalize_float_option(
            delay, method="Locator.press", name="delay"
        )
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.press")
        deadline = None if timeout_ms <= 0 else time.monotonic() + (timeout_ms / 1000)
        self._wait_for_single("press", state="attached", timeout=timeout_ms, lookup=lookup)
        remaining_ms = 0.0 if deadline is None else max((deadline - time.monotonic()) * 1000, 1.0)
        _call_native_key(
            "Locator.press",
            key,
            self._page._core.press_key_native,
            self._selector, lookup.strict,
            key,
            delay_value,
            remaining_ms,
            **_action_cancel_kwargs(),
            **self._frame_args(),
        )
        self._page._slow_mo()

    def hover(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "Locator.hover", locals()).run()

    def tap(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.tap", locals()).run()

    def drag_to(
        self,
        target: "Locator",
        *,
        timeout: Optional[_Milliseconds] = None,
        trial: Optional[bool] = None,
        force: Optional[bool] = None,
        source_position: Optional[dict[str, Any]] = None,
        target_position: Optional[dict[str, Any]] = None,
        no_wait_after: Optional[bool] = None,
        steps: Optional[int] = None,
    ) -> None:
        self._drag_to_impl(
            "Locator.drag_to",
            target,
            timeout=timeout,
            trial=trial,
            force=force,
            source_position=source_position,
            target_position=target_position,
            no_wait_after=no_wait_after,
            steps=steps,
        )

    def _drag_to_impl(
        self,
        method: str,
        target: "Locator",
        *,
        timeout: Optional[float] = None,
        trial: Optional[bool] = None,
        force: Optional[bool] = None,
        source_position: Optional[dict[str, Any]] = None,
        target_position: Optional[dict[str, Any]] = None,
        no_wait_after: Optional[bool] = None,
        steps: Optional[int] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        if not isinstance(target, Locator):
            getattr(target, "_impl_obj")
        if target._page is not self._page:
            raise Error("drag_to() requires locators from the same page")
        source_position = _normalize_action_position(source_position, method=method, prefix="sourcePosition")
        target_position = _normalize_action_position(target_position, method=method, prefix="targetPosition")
        force = _normalize_action_boolean(force, method=method, name="force")
        trial = _normalize_action_boolean(trial, method=method, name="trial")
        steps = _normalize_action_steps(steps, method=method)
        forced = bool(force)
        if forced:
            self._wait_for_forced_visible_pointer_action(
                "drag",
                method=method,
                timeout=timeout,
                action_position=source_position,
                lookup=lookup,
            )
            target._wait_for_forced_visible_pointer_action(
                "drag target",
                method=method,
                timeout=timeout,
                action_position=target_position,
                lookup=lookup,
            )
        else:
            self._wait_for_single(
                "drag",
                state="actionable",
                timeout=timeout,
                check_stable=not bool(trial),
                action_position=source_position,
                lookup=lookup,
            )
            target._wait_for_single(
                "drag target",
                state="actionable",
                timeout=timeout,
                check_stable=not bool(trial),
                action_position=target_position,
                lookup=lookup,
            )
        if trial:
            return
        self._dispatch_drag(
            position=source_position,
            timeout=timeout,
            steps=max(1, int(steps or 1)),
            target=target,
            target_position=target_position,
            lookup=lookup,
        )
        self._page._slow_mo()

    def focus(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        return self._focus_impl(timeout=timeout)

    def _focus_impl(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> None:
        self._wait_for_single("focus", state="attached", timeout=timeout, lookup=lookup)
        _call_action(self._focus, timeout=timeout, lookup=lookup)

    def _focus(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> None:
        self._eval_write(
            """
	if (!el) throw new Error('No element matches locator');
if (typeof el.focus === 'function') el.focus();
return true;
""",
            timeout,
            lookup=lookup,
        )
        self._page._slow_mo()

    def _focus_for_keyboard_action(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> bool:
        # The caller waits before committing the focus/type/cleanup sequence.
        self._focus(timeout=timeout, lookup=lookup)
        return bool(
            self._eval_write(
                """
if (!el) throw new Error('No element matches locator');
const doc = el.ownerDocument || document;
if (doc.activeElement === el) return false;
let fallback = doc.querySelector('[data-rustwright-keyboard-fallback="true"]');
if (!fallback) {
  fallback = doc.createElement('div');
  fallback.setAttribute('data-rustwright-keyboard-fallback', 'true');
  fallback.setAttribute('aria-hidden', 'true');
  fallback.tabIndex = -1;
  fallback.style.cssText = 'position:fixed;left:-10000px;top:-10000px;width:1px;height:1px;opacity:0;pointer-events:none;';
  (doc.body || doc.documentElement).appendChild(fallback);
}
fallback.focus();
return doc.activeElement === fallback;
""",
                timeout,
                lookup=lookup,
            )
        )

    def _cleanup_keyboard_fallback_focus(self, *, lookup: _Lookup = _LOCATOR_CALL) -> None:
        try:
            self._eval_write(
                """
const doc = el && (el.ownerDocument || document);
if (!doc) return true;
for (const fallback of Array.from(doc.querySelectorAll('[data-rustwright-keyboard-fallback="true"]'))) {
  fallback.remove();
}
return true;
""",
                1_000,
                lookup=lookup,
            )
        except Exception:
            pass

    def blur(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        self._wait_for_single("blur", state="attached", timeout=timeout)
        _call_action(
            self._eval_write,
            """
	if (!el) throw new Error('No element matches locator');
if (typeof el.blur === 'function') el.blur();
return true;
""",
            timeout,
        )
        self._page._slow_mo()

    def clear(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> None:
        self._fill("", action="clear", timeout=timeout, force=force)

    def _checked_state_now(self, method: str, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> dict[str, Any]:
        state = _decode_json_result_json(
            _call_with_method_prefix(
                method,
                self._page._core.locator_check_apply,
                self._selector, lookup.strict,
                self._page._default_timeout if timeout is None else _to_milliseconds(timeout),
                **self._frame_args(),
            )
        )
        if not isinstance(state, dict) or state.get("valid") is False:
            raise Error(f"{method}: Error: Not a checkbox or radio button")
        return state

    def check(
        self,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.check", locals()).run()

    def uncheck(
        self,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.uncheck", locals()).run()

    def set_checked(
        self,
        checked: bool,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "Locator.set_checked", locals()).run()

    def select_option(
        self,
        value: Any = None,
        *,
        index: Any = None,
        label: Any = None,
        element: Any = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> list[str]:
        return self._select_option_impl(
            "Locator.select_option",
            value,
            index=index,
            label=label,
            element=element,
            timeout=timeout,
            no_wait_after=no_wait_after,
            force=force,
        )

    def _select_option_impl(
        self,
        method: str,
        value: Any = None,
        *,
        index: Any = None,
        label: Any = None,
        element: Any = None,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> list[str]:
        started = time.monotonic()
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        forced = bool(force)
        raw_values = _normalize_select_options(value, method=method, field="valueOrLabel")
        raw_labels = _normalize_select_options(label, method=method, field="label")
        raw_indexes = _normalize_select_options(index, method=method, field="index")
        try:
            self._wait_for_single("select option", state="enabled" if forced else "selectable", timeout=timeout_ms, lookup=lookup, force=forced)
        except TimeoutError as exc:
            if getattr(exc, "_rustwright_wait_log", None):
                raise
            raise _method_timeout_error(method, timeout_ms) from None
        if element is not None:
            elements = element if isinstance(element, (list, tuple)) else [element]
            for option in elements:
                raw_indexes.append(option._evaluate_with_timeout(
                    _rustwright._OPTION_INDEX, timeout_ms=timeout_ms, method=method, kind="engine_read",
                ))
        deadline = started + timeout_ms / 1000 if timeout_ms > 0 else float("inf")
        disabled = False
        while True:
            remaining_ms = max((deadline - time.monotonic()) * 1000, 1.0)
            if not forced:
                _call_with_method_prefix(
                    method, self._page._core.action_checkpoint,
                    remaining_ms if timeout_ms > 0 else 0, **_action_cancel_kwargs(),
                )
                remaining_ms = max((deadline - time.monotonic()) * 1000, 1.0)
            command_timeout = _actionability_probe_timeout(remaining_ms, timeout_ms <= 0)
            try:
                result = self._select_apply(
                    raw_values,
                    raw_labels,
                    raw_indexes,
                    timeout=command_timeout,
                    method=method,
                    lookup=lookup,
                )
            except TimeoutError:
                # A transient select-apply probe timeout is retried until the outer deadline
                # (see the fill-apply loop), but owner unavailability is surfaced immediately.
                _raise_if_owner_unavailable(self._page, method=method)
                if time.monotonic() >= deadline:
                    break
                _sleep_until_next_poll(deadline)
                continue
            if isinstance(result, dict) and result.get("ok"):
                selected = [str(item) for item in result.get("selected") or []]
                self._page._slow_mo()
                return selected
            disabled = isinstance(result, dict) and bool(result.get("disabled"))
            if time.monotonic() >= deadline:
                break
            _sleep_until_next_poll(deadline)
        error = _method_timeout_error(method, timeout_ms)
        if disabled:
            raise TimeoutError(f"{error}\nCall log:\n  - option being selected is not enabled")
        raise error

    def _set_input_files_impl(
        self,
        method: str,
        files: Any,
        *,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        self._wait_for_single("set input files", state="attached", timeout=timeout, lookup=lookup)
        payloads = _file_payloads(files)
        _call_action(
            self._eval_write,
            _rustwright._LOCATOR_SET_INPUT_FILES.replace("__PAYLOADS__", json.dumps(payloads)),
            timeout,
            method=method,
            lookup=lookup,
        )
        self._page._slow_mo()

    def set_input_files(
        self,
        files: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        self._set_input_files_impl(
            "Locator.set_input_files",
            files,
            timeout=timeout,
            no_wait_after=no_wait_after,
        )

    def text_content(self, *, timeout: Optional[_Milliseconds] = None) -> Optional[str]:
        return self._text_content(timeout=timeout)

    def _text_content(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> Optional[str]:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.text_content")
        fast_value = self._try_fast_simple_css_text_read(
            property_name="textContent",
            timeout=timeout_ms,
            method="Locator.text_content",
            action="read text content",
            lookup=lookup,
        )
        if fast_value is not _MISSING:
            return None if fast_value is None else str(fast_value)
        fast_value = self._try_fast_simple_attribute_text_read(
            property_name="textContent",
            timeout=timeout_ms,
            method="Locator.text_content",
            action="read text content",
            lookup=lookup,
        )
        if fast_value is not _MISSING:
            return None if fast_value is None else str(fast_value)
        self._ensure_single("read text content", lookup=lookup)
        self._wait_for(state="attached", timeout=timeout_ms, lookup=lookup)
        return _call(
            self._page._core.text_content,
            self._selector, lookup.strict,
            timeout_ms,
            **self._frame_args(),
        )

    def get_attribute(self, name: str, *, timeout: Optional[_Milliseconds] = None) -> Optional[str]:
        return self._get_attribute(name, timeout=timeout)

    def _get_attribute(self, name: str, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> Optional[str]:
        name = _normalize_required_string_argument(
            name,
            method="Locator.get_attribute",
            name="name",
            missing_type_error="Frame.get_attribute() missing 1 required positional argument: 'name'",
        )
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.get_attribute")
        fast_attribute = self._try_fast_simple_css_attribute(name, timeout=timeout_ms, lookup=lookup)
        if fast_attribute is not _MISSING:
            return fast_attribute
        fast_attribute = self._try_fast_simple_role_attribute(name, timeout=timeout_ms, lookup=lookup)
        if fast_attribute is not _MISSING:
            return fast_attribute
        fast_attribute = self._try_fast_simple_label_attribute(name, timeout=timeout_ms, lookup=lookup)
        if fast_attribute is not _MISSING:
            return fast_attribute
        strict_single = "true" if lookup.strict else "false"
        missing_marker = "__RUSTWRIGHT_MISSING_LOCATOR_FOR_ATTRIBUTE__"
        try:
            value = self._eval(
                f"""
if ({strict_single} && matches.length > 1) return matches.length;
if (!el) throw new Error({json.dumps(missing_marker)});
return el.getAttribute({json.dumps(str(name))});
""",
                timeout_ms,
                method="Locator.get_attribute",
                lookup=lookup,
            )
            if isinstance(value, int):
                raise Error(f"strict mode violation: {self._render()} resolved to {value} elements while trying to get attribute")
            return value
        except Error as exc:
            if missing_marker not in str(exc):
                raise
        self._wait_for_single("get attribute", state="attached", timeout=timeout_ms, lookup=lookup)
        return self._eval(
            f"""
if (!el) throw new Error('No element matches locator');
return el.getAttribute({json.dumps(str(name))});
""",
            timeout_ms,
            method="Locator.get_attribute",
            lookup=lookup,
        )

    def inner_html(self, *, timeout: Optional[_Milliseconds] = None) -> Optional[str]:
        return self._inner_html(timeout=timeout)

    def _inner_html(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> Optional[str]:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.inner_html")
        fast_value = self._try_fast_simple_css_inner_html(timeout=timeout_ms, lookup=lookup)
        if fast_value is not _MISSING:
            return None if fast_value is None else str(fast_value)
        self._wait_for_single("read inner HTML", state="attached", timeout=timeout_ms, lookup=lookup)
        return self._eval(
            """
	if (!el) throw new Error('No element matches locator');
	return el.innerHTML;
	""",
            timeout_ms,
            lookup=lookup,
        )

    def inner_text(self, *, timeout: Optional[_Milliseconds] = None) -> Optional[str]:
        return self._inner_text(timeout=timeout)

    def _inner_text(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> Optional[str]:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.inner_text")
        fast_value = self._try_fast_simple_css_text_read(
            property_name="innerText",
            timeout=timeout_ms,
            method="Locator.inner_text",
            action="read inner text",
            lookup=lookup,
        )
        if fast_value is not _MISSING:
            return None if fast_value is None else str(fast_value)
        fast_value = self._try_fast_simple_attribute_text_read(
            property_name="innerText",
            timeout=timeout_ms,
            method="Locator.inner_text",
            action="read inner text",
            lookup=lookup,
        )
        if fast_value is not _MISSING:
            return None if fast_value is None else str(fast_value)
        self._ensure_single("read inner text", lookup=lookup)
        self._wait_for(state="attached", timeout=timeout_ms, lookup=lookup)
        return _call(
            self._page._core.inner_text,
            self._selector, lookup.strict,
            timeout_ms,
            **self._frame_args(),
        )

    def is_visible(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return self._is_visible(timeout=timeout)

    def _is_visible(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> bool:
        fast_value = self._try_fast_simple_css_visibility(lookup=lookup)
        if fast_value is not _MISSING:
            return bool(fast_value)
        fast_value = self._try_fast_simple_attribute_visibility(timeout=timeout, lookup=lookup)
        if fast_value is not _MISSING:
            return bool(fast_value)
        fast_value = self._try_fast_simple_role_visibility(timeout=timeout, lookup=lookup)
        if fast_value is not _MISSING:
            return bool(fast_value)
        fast_value = self._try_fast_simple_text_visibility(timeout=timeout, lookup=lookup)
        if fast_value is not _MISSING:
            return bool(fast_value)
        self._ensure_single("check visibility", lookup=lookup)
        return bool(
            _call_with_method_prefix(
                lookup.method or "Locator.is_visible",
                self._page._core.is_visible,
                self._selector, lookup.strict,
                self._page._default_timeout,
                **self._frame_args(),
            )
        )

    def is_hidden(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return not self._is_visible(timeout=timeout, lookup=_Lookup("Locator.is_hidden"))

    def _wait_for_attached_with_method(self, method: str, timeout_ms: float, *, lookup: _Lookup = _LOCATOR_CALL) -> None:
        try:
            self._wait_for(state="attached", timeout=timeout_ms, lookup=lookup)
        except TimeoutError:
            raise _method_timeout_error(method, timeout_ms) from None

    def _is_enabled_with_method(self, method: str, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> bool:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        try:
            fast_value = self._try_fast_simple_css_enabled_state(timeout=timeout_ms, lookup=lookup)
        except TimeoutError as exc:
            raise _copy_wire_error_metadata(exc, _method_timeout_error(method, timeout_ms)) from None
        if fast_value is not _MISSING:
            return bool(fast_value)
        self._ensure_single("check enabled state", lookup=lookup)
        self._wait_for_attached_with_method(method, timeout_ms, lookup=lookup)
        return bool(self._eval("return !!el && !disabledState(stateTarget(el));", timeout_ms, method=method, lookup=lookup))

    def is_enabled(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return self._is_enabled_with_method("Locator.is_enabled", timeout=timeout)

    def is_disabled(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return not self._is_enabled_with_method("Locator.is_disabled", timeout=timeout)

    def _is_checked_with_method(self, method: str, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> bool:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        self._ensure_single("check checked state", lookup=lookup)
        self._wait_for_attached_with_method(method, timeout_ms, lookup=lookup)
        state = self._checked_state_now(method, timeout=timeout_ms, lookup=lookup)
        return bool(state.get("checked"))

    def is_checked(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return self._is_checked_with_method("Locator.is_checked", timeout=timeout)

    def _is_editable_with_method(self, method: str, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> bool:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        self._ensure_single("check editable state", lookup=lookup)
        self._wait_for_attached_with_method(method, timeout_ms, lookup=lookup)
        result = self._eval(
            "if (!el) throw new Error('No element matches locator'); return editableState(el);",
            timeout_ms,
            method=method,
            lookup=lookup,
        )
        if isinstance(result, bool):
            return result
        raise Error(
            f"{method}: Error: Element is not an <input>, <textarea>, <select> or [contenteditable] "
            "and does not have a role allowing [aria-readonly]"
        )

    def is_editable(self, *, timeout: Optional[_Milliseconds] = None) -> bool:
        return self._is_editable_with_method("Locator.is_editable", timeout=timeout)

    def input_value(self, *, timeout: Optional[_Milliseconds] = None) -> str:
        return self._input_value(timeout=timeout)

    def _input_value(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> str:
        timeout_ms = _default_timeout_for_method(self._page, timeout, method="Locator.input_value")
        fast_value = self._try_fast_simple_css_input_value(timeout=timeout_ms, lookup=lookup)
        if fast_value is not _MISSING:
            return fast_value
        self._ensure_single("read input value", lookup=lookup)
        self._wait_for(state="attached", timeout=timeout_ms, lookup=lookup)
        result = self._eval(
            """
if (!el) throw new Error('No element matches locator');
const tagName = String(el.tagName || '').toUpperCase();
if (tagName === 'INPUT' || tagName === 'TEXTAREA' || tagName === 'SELECT') {
  return { ok: true, value: el.value };
}
return { ok: false };
""",
            timeout_ms,
            lookup=lookup,
        )
        if isinstance(result, dict) and result.get("ok"):
            value = result.get("value")
            return "" if value is None else str(value)
        raise Error("Locator.input_value: Error: Node is not an <input>, <textarea> or <select> element")

    def _try_fast_simple_css_input_value(self, *, timeout: Optional[float], lookup: _Lookup = _LOCATOR_CALL) -> Any:
        result = self._native_locator_fast_path(
            "css_input_value",
            timeout=timeout,
            method="Locator.input_value",
            lookup=lookup,
        )
        if not isinstance(result, dict):
            return _MISSING
        if result.get("ok"):
            value = result.get("value")
            return "" if value is None else str(value)
        result_type = result.get("type")
        if result_type in {"fallback", "not-applicable"}:
            return _MISSING
        if result_type == "strict":
            count = int(result.get("count") or 0)
            raise Error(f"strict mode violation: {self._render()} resolved to {count} elements while trying to read input value")
        raise Error("Locator.input_value: Error: Node is not an <input>, <textarea> or <select> element")

    def all_inner_texts(self) -> list[Optional[str]]:
        fast_texts = self._try_fast_simple_css_all_texts(
            property_name="innerText",
            timeout=self._page._default_timeout,
            method="Locator.all_inner_texts",
        )
        if fast_texts is not _MISSING:
            return fast_texts
        return self._evaluate_all_with_method(
            "els => els.map(el => el.innerText)", method="Locator.all_inner_texts", kind="engine_read",
        )

    def all_text_contents(self) -> list[Optional[str]]:
        fast_texts = self._try_fast_simple_css_all_texts(
            property_name="textContent",
            timeout=self._page._default_timeout,
            method="Locator.all_text_contents",
        )
        if fast_texts is not _MISSING:
            return [None if value is None else str(value) for value in fast_texts]
        return self._evaluate_all_with_method(
            "els => els.map(el => el.textContent)", method="Locator.all_text_contents", kind="engine_read",
        )

    def all(self) -> list["Locator"]:
        return [self.nth(index) for index in range(self.count())]

    def element_handles(self) -> list["ElementHandle"]:
        return [_element_handle_from_locator(self, index, lookup=_COLLECTION_CALL) for index in range(self.count())]

    def bounding_box(self, *, timeout: Optional[_Milliseconds] = None) -> Optional[dict[str, float]]:
        return self._bounding_box(timeout=timeout)

    def _bounding_box(self, *, timeout: Optional[float] = None, lookup: _Lookup = _LOCATOR_CALL) -> Optional[dict[str, float]]:
        fast_box = self._try_fast_simple_css_bounding_box(timeout=timeout, lookup=lookup)
        if fast_box is not _MISSING:
            return fast_box
        state = self._wait_for_single("read bounding box", state="attached", timeout=timeout, lookup=lookup)
        rect = state.get("rect")
        if not state.get("has_layout") or not isinstance(rect, dict):
            return None
        return {key: float(rect[key]) for key in ("x", "y", "width", "height")}

    def scroll_into_view_if_needed(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        _PointerCall(self, "Locator.scroll_into_view_if_needed", locals()).run()

    def select_text(self, *, force: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        self._wait_for_single("select text", state="attached" if force else "visible", timeout=timeout, force=bool(force))
        _call_action(
            self._eval_write,
            """
if (!el) throw new Error('No element matches locator');
if ((el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) && typeof el.select === 'function') {
  el.select();
  return true;
}
const ownerDocument = el.ownerDocument || document;
const ownerWindow = ownerDocument.defaultView || window;
const selection = ownerWindow.getSelection();
const range = ownerDocument.createRange();
range.selectNodeContents(el);
selection.removeAllRanges();
selection.addRange(range);
return true;
""",
            timeout,
        )

    def press_sequentially(
        self,
        text: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        return self._press_sequentially(text, delay=delay, timeout=timeout, no_wait_after=no_wait_after)

    def _press_sequentially(
        self,
        text: str,
        *,
        delay: Optional[float] = None,
        timeout: Optional[float] = None,
        no_wait_after: Optional[bool] = None,
        lookup: _Lookup = _LOCATOR_CALL,
    ) -> None:
        text = _normalize_required_string_argument(
            text,
            method="Locator.press_sequentially",
            name="text",
            missing_type_error="Frame.type() missing 1 required positional argument: 'text'",
        )
        delay_value = None if delay is None else _normalize_float_option(
            delay,
            method="Locator.press_sequentially",
            name="delay",
        )
        self._wait_for_single("press sequentially", state="attached", timeout=timeout, lookup=lookup)

        def dispatch() -> None:
            fallback_focused = self._focus_for_keyboard_action(timeout=timeout, lookup=lookup)
            try:
                if fallback_focused:
                    self._page.keyboard._type_without_text(text, delay=delay_value)
                else:
                    self._page.keyboard.type(text, delay=delay_value)
                self._page._slow_mo()
            finally:
                if fallback_focused:
                    self._cleanup_keyboard_fallback_focus(lookup=lookup)

        _call_action(dispatch)

    def screenshot(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        type: Optional[Literal["jpeg", "png", "webp"]] = None,
        path: Optional[Union[str, Path]] = None,
        quality: Optional[int] = None,
        omit_background: Optional[bool] = None,
        animations: Optional[str] = None,
        caret: Optional[str] = None,
        scale: Optional[str] = None,
        mask: Any = None,
        mask_color: Optional[str] = None,
        style: Optional[str] = None,
    ) -> bytes:
        return self._page._screenshot(
            self,
            timeout=timeout,
            type=type,
            path=path,
            quality=quality,
            omit_background=omit_background,
            animations=animations,
            caret=caret,
            scale=scale,
            mask=mask,
            mask_color=mask_color,
            style=style,
        )

    def highlight(self) -> None:
        self._eval("return true;", timeout=1_000, lookup=_COLLECTION_CALL)

    @property
    def content_frame(self) -> FrameLocator:
        return FrameLocator(self._frame, self._selector)

    def aria_snapshot(
        self,
        *,
        boxes: Optional[bool] = None,
        depth: Optional[int] = None,
        mode: Optional[Literal["ai", "default"]] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> str:
        return _capture_aria(self._page, self, "Locator.aria_snapshot", boxes, depth, mode, timeout, False)

    def aria_snapshot_json(
        self,
        *,
        boxes: Optional[bool] = None,
        depth: Optional[int] = None,
        mode: Optional[Literal["ai", "default"]] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> Any:
        return _capture_aria(self._page, self, "Locator.aria_snapshot_json", boxes, depth, mode, timeout, True)

    def wait_for(
        self,
        *,
        state: str = "visible",
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        return self._wait_for(state=state, timeout=timeout)

    def _wait_for(
        self,
        *,
        state: str = "visible",
        timeout: Optional[float] = None,
        lookup: _Lookup = _LOCATOR_CALL,
        return_handle: bool = False,
    ) -> Optional["ElementHandle"]:
        method = lookup.method or "Locator.wait_for"
        state = _normalize_wait_for_selector_state(state, method=method)
        timeout_ms = _default_timeout_for_method(self._page, timeout, method=method)
        self._check_selector_input(method)
        # Only the starting frame is fixed. A FrameLocator can still find a new child.
        frame_id = self._frame._document_frame_id() if isinstance(self._frame, Frame) else None
        result = _call_wait_with_playwright_timeout(
            method, self._page._core.wait_for_selector,
            self._selector, lookup.strict, state, timeout_ms,
            frame_id=frame_id, return_handle=return_handle, **self._frame_args(), **_action_cancel_kwargs(),
        )
        if return_handle and state in {"attached", "visible"}:
            handle = JSHandle(self._page, json.loads(result), owner_frame=self._owner_frame())
            return ElementHandle(self, handle=handle)
        return None

    def element_handle(self, *, timeout: Optional[_Milliseconds] = None) -> Optional["ElementHandle"]:
        return self._wait_for(state="attached", timeout=timeout, return_handle=True)


def _element_handle_from_locator(
    locator: Locator, index: int = 0, *, lookup: _Lookup = _LOCATOR_CALL,
) -> "ElementHandle":
    # Index the completed query. Appending nth to a capture would change the selector.
    handle = _evaluate_value(
        locator._page, locator._owner_frame(), "(element) => element", None, lookup.method or "Locator.evaluate_handle",
        locator=locator, by_value=False, strict=lookup.strict, match_index=index, timeout=locator._page._default_timeout,
    )
    return ElementHandle(locator, handle=handle)


class ElementHandle(_EventEmitter):
    def __init__(self, locator: Locator, handle: JSHandle):
        self._locator = locator
        self._handle = handle
        self._disposed = False

    def __str__(self) -> str:
        return str(self._handle)

    def __repr__(self) -> str:
        return f"<JSHandle preview={self._handle}>"

    def _ensure_not_disposed(self, method: str) -> None:
        if self._disposed or self._handle._disposed:
            raise TargetClosedError(f"ElementHandle.{method}: {_TARGET_CLOSED_MESSAGE}")

    def _remote_element_snapshot(self, method: str, timeout: Optional[float]) -> dict[str, Any]:
        self._ensure_not_disposed(method)
        snapshot = self._handle._evaluate_with_method(
            "(node) => {" + _rustwright._LOCATOR_ANCESTORS + """
            const isElement = !!node && typeOf(node) === 1 && typeof node.tagName === 'string';
            if (!isElement) return { is_element: false, attached: false, selector: null };
            const parts = [];
            let current = node;
            while (current && typeOf(current) === 1) {
                const tag = current.tagName.toLowerCase();
                let index = 1;
                let sibling = preceding(current);
                while (sibling) {
                    if (sibling.tagName === current.tagName) index += 1;
                    sibling = preceding(sibling);
                }
                parts.unshift(`${tag}:nth-of-type(${index})`);
                if (tag === 'html') break;
                current = parentOf(current);
            }
            return { is_element: true, attached: !!node.isConnected, selector: parts.join(' > ') };
            }""",
            method="JSHandle.evaluate" if timeout is None else f"ElementHandle.{method}",
            timeout_ms=timeout,
            kind="engine_read",
        )
        if not isinstance(snapshot, dict) or not snapshot.get("is_element"):
            raise Error(f"ElementHandle.{method}: JSHandle is not an Element")
        return snapshot

    def _live_locator(
        self, method: str, *, require_attached: bool = True, timeout: Optional[float] = None,
    ) -> Optional[Locator]:
        snapshot = self._remote_element_snapshot(method, timeout)
        if not snapshot.get("attached"):
            if require_attached:
                raise Error(f"ElementHandle.{method}: Element is not attached to the DOM")
            return None
        selector = snapshot.get("selector")
        if not selector:
            raise Error(f"ElementHandle.{method}: Element is not attached to the DOM")
        owner = self.owner_frame()
        # The snapshot already checked attachment in the element's own document.
        return Locator(owner, str(selector))

    def as_element(self) -> "ElementHandle":
        return self

    def _timeout_for_method(self, timeout: Any, method: str) -> float:
        return _default_timeout_for_method(self._locator._page, timeout, method=method)

    def click(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.click", locals()).run()

    def dblclick(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        steps: Optional[int] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.dblclick", locals()).run()

    def fill(
        self,
        value: str,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
    ) -> None:
        value = _normalize_required_string_argument(value, method="ElementHandle.fill", name="value")
        timeout = self._timeout_for_method(timeout, "ElementHandle.fill")
        locator = self._live_locator("fill")
        assert locator is not None
        locator.fill(value, timeout=timeout, no_wait_after=no_wait_after, force=force)

    def type(
        self,
        text: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        text = _normalize_required_string_argument(text, method="ElementHandle.type", name="text")
        timeout = self._timeout_for_method(timeout, "ElementHandle.type")
        locator = self._live_locator("type")
        assert locator is not None
        locator.type(text, delay=delay, timeout=timeout, no_wait_after=no_wait_after)

    def press(
        self,
        key: str,
        *,
        delay: Optional[_Milliseconds] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        method = "ElementHandle.press"
        key = _normalize_required_string_argument(key, method=method, name="key")
        no_wait_after = _normalize_action_boolean(no_wait_after, method=method, name="no_wait_after")
        timeout = self._timeout_for_method(timeout, method)
        locator = self._live_locator("press")
        assert locator is not None
        locator.press(key, delay=delay, timeout=timeout, no_wait_after=no_wait_after)

    def hover(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
        force: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
        steps: Optional[int] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.hover", locals()).run()

    def tap(
        self,
        *,
        modifiers: Optional[Iterable[str]] = None,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.tap", locals()).run()

    def dispatch_event(self, type: str, event_init: Optional[dict[str, Any]] = None) -> None:
        self._ensure_not_disposed("dispatch_event")
        type = _normalize_required_string_argument(type, method="ElementHandle.dispatch_event", name="type")
        self._evaluate_with_timeout(
            _rustwright._DISPATCH_EVENT, [type, event_init or {}], method="ElementHandle.dispatch_event",
            timeout_ms=self._locator._page._default_timeout, kind="engine_write",
        )
        self._locator._page._slow_mo()

    def _evaluate_with_timeout(
        self,
        expression: str,
        arg: Any = None,
        *,
        timeout_ms: float,
        method: str,
        kind: str = "user",
    ) -> Any:
        self._ensure_not_disposed("evaluate")
        return self._handle._evaluate_with_method(
            expression, arg, method=method, kind=kind, timeout_ms=timeout_ms,
        )

    def evaluate(self, expression: str, arg: Any = None) -> Any:
        self._ensure_not_disposed("evaluate")
        return self._handle._evaluate_with_method(expression, arg, method="ElementHandle.evaluate")

    def evaluate_handle(self, expression: str, arg: Any = None) -> JSHandle:
        self._ensure_not_disposed("evaluate_handle")
        return self._handle._evaluate_handle_with_method(expression, arg, method="ElementHandle.evaluate_handle")

    def _query_selector_handle(
        self, method: str, selector: str, *, all_matches: bool, strict: bool = False,
    ) -> JSHandle:
        self._ensure_not_disposed(method)
        object_id = self._handle._object_id
        if not object_id:
            raise Error(f"ElementHandle.{method}: JSHandle is not an Element")
        payload = json.loads(
            _call_with_method_prefix(
                f"ElementHandle.{method}",
                self._locator._page._core.element_handle_query_selector,
                object_id,
                selector, strict,
                all_matches,
                self._locator._page._default_timeout,
                *self._handle._session_args(),
                main_world=method == "eval_on_selector_all",
                **_action_cancel_kwargs(),
            )
        )
        return JSHandle(
            self._locator._page,
            payload,
            owner_frame=self._handle._owner_frame,
        )

    def _element_handle_from_remote(
        self,
        selector: str,
        index: int,
        handle: JSHandle,
    ) -> Optional["ElementHandle"]:
        if not handle._object_id:
            handle.dispose()
            return None
        return ElementHandle(self._locator.locator(selector).nth(index), handle=handle)

    def query_selector_all(self, selector: str) -> list["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="ElementHandle.query_selector_all")
        array_handle = self._query_selector_handle("query_selector_all", selector, all_matches=True)
        try:
            properties = array_handle.get_properties()
        finally:
            array_handle.dispose()
        result = []
        for index in range(len(properties)):
            handle = properties.get(str(index))
            if handle is None:
                continue
            element = self._element_handle_from_remote(selector, index, handle)
            if element is not None:
                result.append(element)
        return result

    def eval_on_selector(self, selector: str, expression: str, arg: Any = None) -> Any:
        selector = _normalize_selector_option(selector, method="ElementHandle.eval_on_selector")
        expression = _normalize_string_option(
            expression,
            method="ElementHandle.eval_on_selector",
            name="expression",
        )
        handle = self._query_selector_handle(
            "eval_on_selector", selector, all_matches=False, strict=_selector_strict(self._locator._page),
        )
        try:
            if not handle._object_id:
                raise Error(f'ElementHandle.eval_on_selector: Failed to find element matching selector "{selector}"')
            return handle._evaluate_with_method(expression, arg, method="ElementHandle.eval_on_selector")
        finally:
            handle.dispose()

    def eval_on_selector_all(self, selector: str, expression: str, arg: Any = None) -> Any:
        selector = _normalize_selector_option(selector, method="ElementHandle.eval_on_selector_all")
        expression = _normalize_string_option(
            expression,
            method="ElementHandle.eval_on_selector_all",
            name="expression",
        )
        handle = self._query_selector_handle("eval_on_selector_all", selector, all_matches=True)
        try:
            return handle._evaluate_with_method(expression, arg, method="ElementHandle.eval_on_selector_all")
        finally:
            handle.dispose()

    def query_selector(self, selector: str) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="ElementHandle.query_selector")
        return self._query_one("query_selector", selector, _selector_strict(self._locator._page))

    def _query_one(self, method: str, selector: str, strict: bool) -> Optional["ElementHandle"]:
        handle = self._query_selector_handle(method, selector, all_matches=False, strict=strict)
        return self._element_handle_from_remote(selector, 0, handle)

    def wait_for_selector(
        self,
        selector: str,
        *,
        state: Optional[str] = None,
        timeout: Optional[_Milliseconds] = None,
        strict: Optional[bool] = None,
    ) -> Optional["ElementHandle"]:
        selector = _normalize_selector_option(selector, method="ElementHandle.wait_for_selector")
        normalized_state = _normalize_wait_for_selector_state(state, method="ElementHandle.wait_for_selector")
        strict = _selector_strict(self._locator._page, {"strict": strict, "strict_method": "ElementHandle.wait_for_selector"})
        timeout = self._timeout_for_method(timeout, "ElementHandle.wait_for_selector")
        self._ensure_not_disposed("wait_for_selector")
        object_id = self._handle._object_id
        if not object_id:
            raise Error("ElementHandle.wait_for_selector: JSHandle is not an Element")
        result = _call_wait_with_playwright_timeout(
            "ElementHandle.wait_for_selector",
            self._locator._page._core.element_handle_wait_for_selector,
            object_id,
            selector, strict, normalized_state, timeout,
            *self._handle._session_args(), **_action_cancel_kwargs(),
        )
        if normalized_state in {"hidden", "detached"}:
            return None
        handle = JSHandle(self._locator._page, json.loads(result), owner_frame=self._handle._owner_frame)
        return self._element_handle_from_remote(selector, 0, handle)

    def focus(self) -> None:
        locator = self._live_locator("focus")
        assert locator is not None
        locator.focus()

    def check(
        self,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.check", locals()).run()

    def uncheck(
        self,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.uncheck", locals()).run()

    def set_checked(
        self,
        checked: bool,
        *,
        position: Optional[dict[str, Any]] = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
        trial: Optional[bool] = None,
        scroll: Optional[Literal["none"]] = None,
    ) -> None:
        _PointerCall(self, "ElementHandle.set_checked", locals()).run()

    def select_option(
        self,
        value: Any = None,
        *,
        index: Any = None,
        label: Any = None,
        element: Any = None,
        timeout: Optional[_Milliseconds] = None,
        force: Optional[bool] = None,
        no_wait_after: Optional[bool] = None,
    ) -> Any:
        locator = self._live_locator("select_option")
        assert locator is not None
        return locator._select_option_impl(
            "ElementHandle.select_option",
            value,
            index=index,
            label=label,
            element=element,
            timeout=timeout,
            force=force,
            no_wait_after=no_wait_after,
        )

    def set_input_files(
        self,
        files: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        no_wait_after: Optional[bool] = None,
    ) -> None:
        timeout = self._timeout_for_method(timeout, "ElementHandle.set_input_files")
        locator = self._live_locator("set_input_files")
        assert locator is not None
        locator._set_input_files_impl(
            "ElementHandle.set_input_files",
            files,
            timeout=timeout,
            no_wait_after=no_wait_after,
        )

    def text_content(self) -> Optional[str]:
        self._ensure_not_disposed("text_content")
        return self.evaluate("(el) => el.textContent")

    def inner_text(self) -> Optional[str]:
        self._ensure_not_disposed("inner_text")
        return self.evaluate(f"el => {{{_rustwright._LOCATOR_INNER_TEXT}}}")

    def inner_html(self) -> Optional[str]:
        self._ensure_not_disposed("inner_html")
        return self.evaluate("(el) => el.innerHTML")

    def get_attribute(self, name: str) -> Optional[str]:
        self._ensure_not_disposed("get_attribute")
        name = _normalize_required_string_argument(name, method="ElementHandle.get_attribute", name="name")
        return self.evaluate("(el, name) => el.getAttribute(name)", name)

    def is_visible(self) -> bool:
        locator = self._live_locator("is_visible", require_attached=False)
        return False if locator is None else locator.is_visible()

    def is_hidden(self) -> bool:
        locator = self._live_locator("is_hidden", require_attached=False)
        return True if locator is None else locator.is_hidden()

    def is_enabled(self) -> bool:
        locator = self._live_locator("is_enabled")
        assert locator is not None
        return locator._is_enabled_with_method("ElementHandle.is_enabled")

    def is_disabled(self) -> bool:
        locator = self._live_locator("is_disabled")
        assert locator is not None
        return not locator._is_enabled_with_method("ElementHandle.is_disabled")

    def is_editable(self) -> bool:
        locator = self._live_locator("is_editable")
        assert locator is not None
        return locator._is_editable_with_method("ElementHandle.is_editable")

    def input_value(self, *, timeout: Optional[_Milliseconds] = None) -> str:
        self._ensure_not_disposed("input_value")
        result = self._handle.evaluate(
            """(el) => {
            const tagName = String((el && el.tagName) || '').toUpperCase();
            if (tagName === 'INPUT' || tagName === 'TEXTAREA' || tagName === 'SELECT') {
                return { ok: true, value: el.value };
            }
            return { ok: false };
            }"""
        )
        if isinstance(result, dict) and result.get("ok"):
            value = result.get("value")
            return "" if value is None else str(value)
        raise Error("ElementHandle.input_value: Error: Node is not an <input>, <textarea> or <select> element")

    def is_checked(self) -> bool:
        locator = self._live_locator("is_checked")
        assert locator is not None
        return locator._is_checked_with_method("ElementHandle.is_checked")

    def bounding_box(self) -> Optional[dict[str, float]]:
        locator = self._live_locator("bounding_box", require_attached=False)
        return None if locator is None else locator.bounding_box()

    def scroll_into_view_if_needed(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        _PointerCall(self, "ElementHandle.scroll_into_view_if_needed", locals()).run()

    def select_text(self, *, force: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        timeout = self._timeout_for_method(timeout, "ElementHandle.select_text")
        locator = self._live_locator("select_text")
        assert locator is not None
        locator.select_text(force=force, timeout=timeout)

    def wait_for_element_state(self, state: str, *, timeout: Optional[_Milliseconds] = None) -> None:
        state = _normalize_element_handle_wait_state(state)
        timeout = self._timeout_for_method(timeout, "ElementHandle.wait_for_element_state")
        timeout_message = f"ElementHandle.wait_for_element_state: Timeout {_format_timeout_value(timeout)}ms exceeded."
        if state in {"visible", "hidden"}:
            self._ensure_not_disposed("wait_for_element_state")
            _call_wait_with_playwright_timeout(
                "ElementHandle.wait_for_element_state",
                self._locator._page._core.element_handle_wait_for_visibility,
                _json(self._handle._payload), state == "visible", timeout, **_action_cancel_kwargs(),
            )
            return
        locator = self._live_locator("wait_for_element_state")
        assert locator is not None
        if state == "stable":
            try:
                locator._wait_for_single("wait for element state", state="stable", timeout=timeout)
            except TimeoutError:
                raise TimeoutError(timeout_message) from None
            return
        deadline = time.monotonic() + ((timeout or locator._page._default_timeout) / 1000)
        while time.monotonic() < deadline:
            _call_with_method_prefix(
                "ElementHandle.wait_for_element_state", locator._page._core.action_checkpoint,
                max(1, (deadline - time.monotonic()) * 1000), **_action_cancel_kwargs(),
            )
            if state == "enabled" and self.is_enabled():
                return
            if state == "disabled" and self.is_disabled():
                return
            if state == "editable" and self.is_editable():
                return
            _sleep(0.05)
        raise TimeoutError(timeout_message)

    def screenshot(
        self,
        *,
        timeout: Optional[_Milliseconds] = None,
        type: Optional[Literal["jpeg", "png", "webp"]] = None,
        path: Optional[Union[str, Path]] = None,
        quality: Optional[int] = None,
        omit_background: Optional[bool] = None,
        animations: Optional[str] = None,
        caret: Optional[str] = None,
        scale: Optional[str] = None,
        mask: Any = None,
        mask_color: Optional[str] = None,
        style: Optional[str] = None,
    ) -> bytes:
        return self._locator._page._screenshot(
            self,
            timeout=timeout,
            type=type,
            path=path,
            quality=quality,
            omit_background=omit_background,
            animations=animations,
            caret=caret,
            scale=scale,
            mask=mask,
            mask_color=mask_color,
            style=style,
        )

    def get_property(self, property_name: str) -> JSHandle:
        self._ensure_not_disposed("get_property")
        property_name = _normalize_string_option(property_name, method="ElementHandle.get_property", name="name")
        return self._handle.get_property(property_name)

    def get_properties(self) -> dict[str, JSHandle]:
        self._ensure_not_disposed("get_properties")
        names = self.evaluate("(el) => Object.keys(el)")
        return {str(name): self.get_property(str(name)) for name in names}

    def json_value(self) -> Any:
        self._ensure_not_disposed("json_value")
        return self._handle.json_value()

    def content_frame(self) -> Optional[Frame]:
        # A handle returned by evaluate_handle can have a wildcard locator.
        locator = self._live_locator("content_frame", require_attached=False)
        if locator is None:
            return None
        frame_index = _call_with_method_prefix(
            "ElementHandle.content_frame",
            locator._page._core.locator_frame_index,
            locator._selector, True, locator._page._default_timeout,
            **locator._frame_args(),
        )
        if frame_index < 0:
            return None
        owner_frame = self.owner_frame()
        frame = self._locator._page._frame_from_path((*owner_frame._locator_path, _frame_at(frame_index)), live=True)
        if owner_frame._frame_id is None:
            if owner_frame._is_main:
                owner_frame._frame_id = self._locator._page._main_frame_id_from_cdp()
            else:
                _ = self._locator._page.frames
        cdp_children = self._locator._page._cdp_child_frame_entries(owner_frame._frame_id)
        if 0 <= frame_index < len(cdp_children):
            cdp_frame = cdp_children[frame_index]
            frame_id = cdp_frame.get("id")
            if frame_id:
                frame._frame_id = str(frame_id)
            frame._url = str(cdp_frame.get("url") or frame._url)
            frame._name = str(cdp_frame.get("name") or frame._name)
        owner_frame._remember_child_frame(frame)
        return frame

    def owner_frame(self) -> Frame:
        return self._handle._owner_frame or self._locator._owner_frame()

    def _dispose_with_timeout(self, timeout_ms: Optional[float]) -> None:
        self._handle._dispose_with_timeout(timeout_ms)
        self._disposed = True

    def dispose(self) -> None:
        self._dispose_with_timeout(None)


@dataclass
class _PreparedEvaluateArgument:
    value: Any
    handles: list[Any] = field(default_factory=list)
    wire: bool = False
    as_data: InitVar[bool] = False

    def __post_init__(self, as_data: bool) -> None:
        arg = self.value
        if arg is None:
            self.value = None if as_data else "null"
            return
        self._seen: dict[int, tuple[Any, int]] = {}
        try:
            graph = self._encode(arg, "", 0)
            self.value = graph if as_data else json_module_dumps(graph)
        except RecursionError:
            raise Error("Cannot serialize argument: object reference chain is too long.") from None

    def _encode(self, value: Any, path: str, depth: int) -> Any:
        if depth > 256:
            raise Error("Cannot serialize argument: object reference chain is too long.")
        if value is None or isinstance(value, (str, int)):
            return value
        if isinstance(value, float):
            if math.isfinite(value) and (value or math.copysign(1, value) > 0):
                return value
            self.wire = True
            return {"__rustwright_cdp_unserializable_value__": "-0" if not value else json.dumps(value)}
        if isinstance(value, (dict, collections.abc.Sequence)) and not isinstance(
            value, (url_parse.ParseResult, bytes, bytearray, memoryview)
        ):
            self.wire = True
            key = id(value)
            if key in self._seen:
                return {"__rustwright_cdp_ref__": self._seen[key][1]}
            ref = len(self._seen) + 1
            self._seen[key] = (value, ref)
            if isinstance(value, dict):
                entries = []
                for name, child in value.items():
                    position = (f"{path}.{name}" if path else name) if isinstance(name, str) else f"{path}[{name}]"
                    if not isinstance(name, str):
                        if name is None or isinstance(name, (bool, float)):
                            if isinstance(name, float) and name.is_integer() and abs(name) < 1e21:
                                name = int(name)
                            name = json.dumps(name)
                        else:
                            name = str(name)
                    entries.append([name, self._encode(child, position, depth + 1)])
                return {"__rustwright_cdp_object__": ref, "entries": entries}
            items = [self._encode(child, f"{path}[{i}]", depth + 1) for i, child in enumerate(value)]
            return {"__rustwright_cdp_array__": ref, "items": items}

        self.wire = True
        if isinstance(value, datetime):
            return {"__rustwright_cdp_date__": value.astimezone(timezone.utc).isoformat()}
        if isinstance(value, url_parse.ParseResult):
            return {"__rustwright_cdp_url__": value.geturl()}
        if isinstance(value, re.Pattern):
            source, flags = _regex_source_flags(value)
            return {"__rustwright_cdp_regexp__": {"p": source, "f": flags}}
        if isinstance(value, (bytes, bytearray, memoryview)):
            return {"__rustwright_cdp_bytes__": base64.b64encode(bytes(value)).decode()}
        if isinstance(value, Exception):
            import traceback

            return {"__rustwright_cdp_error__": {
                "name": value.name if isinstance(value, Error) else type(value).__name__,
                "message": str(value),
                "stack": (value.stack if isinstance(value, Error) else "") or "".join(
                    traceback.format_exception(type(value), value, value.__traceback__)
                ),
            }}
        if isinstance(value, _AsyncEvaluateHandle):
            value = value._sync
        if isinstance(value, (JSHandle, ElementHandle)):
            self.handles.append(value)
            return {"__rustwright_cdp_handle__": len(self.handles) - 1}
        position = f' at position "{path}"' if path else ""
        raise Error(f"Attempting to serialize unexpected value{position}: {value}")


class _AsyncEvaluateHandle:
    _sync: Any


def _decode_evaluation(text: str) -> Any:
    refs = {}

    def read(node: Any, path: str) -> Any:
        if isinstance(node, list):
            return [read(child, f"{path}[{i}]") for i, child in enumerate(node)]
        if not isinstance(node, dict):
            return node
        if "__rustwright_cdp_ref__" in node:
            return refs[node["__rustwright_cdp_ref__"]]
        if "__rustwright_cdp_array__" in node:
            items = refs[node["__rustwright_cdp_array__"]] = node["items"]
            for i, child in enumerate(items):
                items[i] = read(child, f"{path}[{i}]")
            return items
        if "__rustwright_cdp_object__" in node:
            entries = refs[node["__rustwright_cdp_object__"]] = node["entries"]
            for key, child in entries.items():
                entries[key] = read(child, f"{path}.{key}" if path else key)
            return entries
        key, payload = next(iter(node.items()))
        tag = key[len("__rustwright_cdp_"):-2]
        if tag == "unserializable_value":
            if payload.endswith("n"):
                return int(payload[:-1])
            tag = "unserializable"
        try:
            return _decode_wire_leaf(tag, payload)
        except Error as exc:
            if path and tag == "date":
                raise Error(str(exc).replace("Date:", f'Date at position "{path}":')) from None
            raise

    return read(json.loads(text), "")


def _evaluation_options(page, prepared, method, frame=None, receiver=None, locator=None,
                        all_matches=False, by_value=True, snapshot=False, kind="user", report_miss=False,
                        polling=None, property_read=False, strict=True, match_index=0):
    options = {"wire": prepared.wire, "handle": not by_value, "snapshot": snapshot}
    if kind != "user":
        options["kind"] = kind
    if polling is not None:
        options["polling"] = polling
    if property_read:
        options["property_read"] = True
    if receiver is not None:
        options["receiver"] = receiver._payload
    if locator is not None:
        if all_matches and isinstance(locator._frame, Frame) and not locator._frame._is_main:
            options["frame"] = locator._frame._frame_id
        options.update(locator=locator._selector, index=match_index, all=all_matches, report_miss=report_miss,
                       strict=strict and not all_matches, scope=getattr(locator._frame, "_locator_path", ()))
    elif frame is not None and not frame._is_main and receiver is None:
        if frame._detached:
            raise Error(f"{method}: Frame was detached")
        if frame._frame_id:
            options["frame"] = frame._frame_id
        elif frame._path:
            options["scope"] = frame._path
        else:
            raise Error(f"{method}: Frame was detached")
    handles = []
    for handle in prepared.handles:
        if handle._disposed:
            raise Error(f"{type(handle).__name__} is disposed: no object with guid")
        if isinstance(handle, ElementHandle):
            handle = handle._handle
        if handle._disposed:
            raise Error("ElementHandle is disposed: no object with guid")
        if handle._object_id and handle._page is not page:
            raise Error(f"{method}: JSHandles can be evaluated only in the context they were created!")
        handles.append(handle._payload)
    options["handles"] = handles
    return json_module_dumps(options)


def _evaluate_value(
    page: Any, frame: Any, expression: str, arg: Any, method: str, *,
    by_value: bool = True, timeout: Optional[float] = None, receiver: Optional[JSHandle] = None,
    locator: Optional[Locator] = None, all_matches: bool = False, snapshot: bool = False, kind: str = "user",
    lookup_selector: Optional[str] = None, polling: Optional[float] = None, property_read: bool = False,
    report_miss: bool = False, strict: bool = True, match_index: int = 0,
) -> Any:
    prepared = _PreparedEvaluateArgument(arg)
    options = _evaluation_options(page, prepared, method, frame, receiver, locator, all_matches,
                                  by_value, snapshot, kind, report_miss or lookup_selector is not None,
                                  polling, property_read, strict, match_index)
    result = _call_with_method_prefix(method, page._core.evaluate_value, expression, prepared.value,
                                      options, timeout, **_action_cancel_kwargs())
    if result is None:
        if lookup_selector is not None:
            raise Error(f'{method}: Failed to find element matching selector "{lookup_selector}"')
        raise Error("no element matched")
    return _decode_evaluation(result) if by_value else JSHandle(page, json.loads(result), owner_frame=frame)


class Keyboard(_EventEmitter):
    def __init__(self, page: Page):
        self._page = page
        self._modifiers: set[str] = set()
        self._pressed_keys: set[str] = set()
        self._input_state_poisoned: Optional[str] = None
        self._uncertain_pressed_key: Optional[str] = None
        self._primary_modifier = str(_call(self._page._core.keyboard_primary_modifier))

    def type(self, text: str, *, delay: Optional[_Milliseconds] = None) -> None:
        self._ensure_input_state_usable()
        text = _normalize_string_option(text, method="Keyboard.type", name="text")
        delay_value = None if delay is None else _normalize_float_option(delay, method="Keyboard.type", name="delay")
        if not self._modifiers and not self._pressed_keys:
            _call(
                self._page._core.keyboard_type_native,
                text,
                delay_value,
                self._page._default_timeout,
            )
            return
        for char in text:
            if char in "\r\n":
                self.press("Enter", delay=delay_value)
            elif self._is_known_key(char):
                self.press(char, delay=delay_value)
            else:
                self.insert_text(char)
                self._sleep_for_delay(delay_value)

    def _type_without_text(self, text: str, *, delay: Optional[float] = None) -> None:
        self._ensure_input_state_usable()
        text = _normalize_string_option(text, method="Keyboard.type", name="text")
        delay_value = None if delay is None else _normalize_float_option(delay, method="Keyboard.type", name="delay")
        for char in text:
            if char in "\r\n":
                self._press_without_text("Enter", delay=delay_value)
            elif self._is_known_key(char):
                self._press_without_text(char, delay=delay_value)
            else:
                self._sleep_for_delay(delay_value)

    def insert_text(self, text: str) -> None:
        self._ensure_input_state_usable()
        text = _normalize_string_option(text, method="Keyboard.insert_text", name="text")
        self._send("Input.insertText", {"text": text})

    def press(self, key: str, *, delay: Optional[_Milliseconds] = None) -> None:
        self._ensure_input_state_usable()
        key = _normalize_string_option(key, method="Keyboard.press", name="key")
        delay_value = None if delay is None else _normalize_float_option(delay, method="Keyboard.press", name="delay")
        if not self._modifiers and not self._pressed_keys:
            _call_native_key(
                "Keyboard.press",
                key,
                self._page._core.keyboard_press_native,
                key,
                delay_value,
                self._page._default_timeout,
            )
            return
        modifiers, base_key = self._split_shortcut(key)
        self._validate_key(self._normalize_modifier(base_key) or base_key, "press")
        base_descriptor = self._key_descriptor(base_key, "press")
        if (
            base_descriptor["impliedShift"]
            and "Shift" not in self._modifiers
            and "Shift" not in modifiers
        ):
            modifiers.append("Shift")
        pressed_modifiers: list[str] = []
        primary_error: Optional[BaseException] = None
        try:
            for modifier in modifiers:
                pressed_modifiers.append(modifier)
                self.down(modifier)
            self.down(base_key)
            self._sleep_for_delay(delay_value)
        except BaseException as error:
            primary_error = error
        finally:
            self._release_after_press(base_key, pressed_modifiers, primary_error)

    def down(self, key: str) -> None:
        self._ensure_input_state_usable()
        self._down_impl(key, insert_text=True)

    def _press_without_text(self, key: str, *, delay: Optional[float] = None) -> None:
        self._ensure_input_state_usable()
        key = _normalize_string_option(key, method="Keyboard.press", name="key")
        delay_value = None if delay is None else _normalize_float_option(delay, method="Keyboard.press", name="delay")
        modifiers, base_key = self._split_shortcut(key)
        base_descriptor = self._key_descriptor(base_key, "press")
        if (
            base_descriptor["impliedShift"]
            and "Shift" not in self._modifiers
            and "Shift" not in modifiers
        ):
            modifiers.append("Shift")
        self._validate_key(self._normalize_modifier(base_key) or base_key, "press")
        pressed_modifiers: list[str] = []
        primary_error: Optional[BaseException] = None
        try:
            for modifier in modifiers:
                pressed_modifiers.append(modifier)
                self._down_impl(modifier, insert_text=False)
            self._down_impl(base_key, insert_text=False)
            self._sleep_for_delay(delay_value)
        except BaseException as error:
            primary_error = error
        finally:
            self._release_after_press(base_key, pressed_modifiers, primary_error)

    def _release_after_press(
        self,
        base_key: str,
        pressed_modifiers: list[str],
        primary_error: Optional[BaseException],
    ) -> None:
        errors = [] if primary_error is None else [primary_error]
        release_keys = [base_key, *reversed(pressed_modifiers)]
        released_identities: set[str] = set()
        for key in release_keys:
            key_identity = self._key_identity(key)
            if key_identity in released_identities:
                continue
            released_identities.add(key_identity)
            if (
                key_identity not in self._pressed_keys
                and self._uncertain_pressed_key != key_identity
            ):
                continue
            try:
                self._up_impl(key)
            except BaseException as error:
                errors.append(error)
        if not errors:
            return
        primary_error = errors[0]
        context = primary_error.__context__
        if any(context is error for error in errors):
            context = None
        for error in reversed(errors[1:]):
            error.__context__ = context
            context = error
        primary_error.__context__ = context
        raise primary_error

    def _down_impl(self, key: str, *, insert_text: bool) -> None:
        key = _normalize_string_option(key, method="Keyboard.down", name="key")
        modifier = self._normalize_modifier(key)
        event_key = modifier if key == "ControlOrMeta" and modifier else key
        normalized_key = modifier or key
        key_identity = self._key_identity(normalized_key)
        event_modifiers = self._modifiers | ({modifier} if modifier else set())
        params = self._key_event_params(event_key, "down", event_modifiers)
        descriptor = self._key_descriptor(event_key, "down")
        text = descriptor["text"]
        if text is None:
            text = self._input_text_for_key(event_key, event_modifiers)
        params["type"] = "rawKeyDown"
        commands = self._editing_commands(event_key, event_modifiers)
        if commands:
            params["commands"] = commands
        if key_identity in self._pressed_keys:
            params["autoRepeat"] = True
        try:
            commitment = self._send("Input.dispatchKeyEvent", params)
        except Error:
            if (self._input_state_poisoned or "").startswith("rawKeyDown"):
                self._uncertain_pressed_key = key_identity
            raise
        if commitment == "written_unconfirmed":
            self._uncertain_pressed_key = key_identity
        self._pressed_keys.add(key_identity)
        if modifier:
            self._modifiers.add(modifier)
        if insert_text and text is not None:
            char_params = self._key_event_params(event_key, "down", event_modifiers)
            char_params["type"] = "char"
            char_params["text"] = text
            char_params["unmodifiedText"] = text
            self._send("Input.dispatchKeyEvent", char_params)

    def up(self, key: str) -> None:
        key = _normalize_string_option(key, method="Keyboard.up", name="key")
        key_identity = self._key_identity(key)
        if self._input_state_poisoned is not None:
            if (
                key_identity not in self._pressed_keys
                and self._uncertain_pressed_key != key_identity
            ):
                self._ensure_input_state_usable()
        self._up_impl(key)

    def _up_impl(self, key: str) -> None:
        key = _normalize_string_option(key, method="Keyboard.up", name="key")
        modifier = self._normalize_modifier(key)
        event_key = modifier if key == "ControlOrMeta" and modifier else key
        normalized_key = modifier or key
        key_identity = self._key_identity(normalized_key)
        event_modifiers = self._modifiers - ({modifier} if modifier else set())
        params = self._key_event_params(event_key, "up", event_modifiers)
        params["type"] = "keyUp"
        commitment = self._send("Input.dispatchKeyEvent", params)
        self._pressed_keys.discard(key_identity)
        if modifier:
            self._modifiers.discard(modifier)
        if (
            commitment == "confirmed"
            and self._uncertain_pressed_key == key_identity
            and (
                (self._input_state_poisoned or "").startswith("rawKeyDown")
                or (self._input_state_poisoned or "").startswith("keyUp")
            )
        ):
            self._input_state_poisoned = None
            self._uncertain_pressed_key = None

    def _send(self, method: str, params: dict[str, Any]) -> str:
        outcome = _decode_json_result_json(
            _call(
                self._page._core.keyboard_dispatch_native,
                method,
                json.dumps(params),
                self._page._default_timeout,
            )
        )
        error_message = outcome.get("error")
        commitment = outcome.get("commitment")
        if commitment == "written_unconfirmed" and params.get("type") in {
            "rawKeyDown",
            "char",
            "keyUp",
        }:
            self._input_state_poisoned = (
                f"{params.get('type')} dispatch was written but unconfirmed"
            )
        if error_message is None:
            return str(commitment)
        error = _translate_error(RuntimeError(str(error_message)))
        if commitment == "written_unconfirmed":
            self._input_state_poisoned = (
                f"{params.get('type', method)} dispatch may have reached the browser"
            )
        raise error

    def _ensure_input_state_usable(self) -> None:
        if self._input_state_poisoned is not None:
            raise Error(
                "Keyboard input state is uncertain after an unconfirmed key event; "
                "create a new page before sending more input"
            )

    def _sleep_for_delay(self, delay: Optional[float]) -> None:
        if delay is None:
            return
        seconds = max(float(delay), 0.0) / 1000.0
        if seconds:
            _sleep(seconds)

    def _split_shortcut(self, key: str) -> tuple[list[str], str]:
        if "+" not in key or key == "+":
            return [], key
        parts = key.split("+")
        if any(not part for part in parts):
            return [], key
        modifiers: list[str] = []
        for part in parts[:-1]:
            modifier = self._normalize_modifier(part)
            if modifier is None:
                self._raise_unknown_key("press", part)
            modifiers.append(modifier)
        return modifiers, parts[-1]

    def _normalize_modifier(self, key: str) -> Optional[str]:
        mapping = {
            "Alt": "Alt",
            "AltLeft": "Alt",
            "AltRight": "Alt",
            "Control": "Control",
            "ControlLeft": "Control",
            "ControlRight": "Control",
            "ControlOrMeta": self._primary_modifier,
            "Meta": "Meta",
            "MetaLeft": "Meta",
            "MetaRight": "Meta",
            "Shift": "Shift",
            "ShiftLeft": "Shift",
            "ShiftRight": "Shift",
        }
        return mapping.get(key)

    def _modifiers_mask(self, modifiers: Optional[set[str]] = None) -> int:
        modifiers = self._modifiers if modifiers is None else modifiers
        mask = 0
        if "Alt" in modifiers:
            mask |= 1
        if "Control" in modifiers:
            mask |= 2
        if "Meta" in modifiers:
            mask |= 4
        if "Shift" in modifiers:
            mask |= 8
        return mask

    def _editing_commands(
        self, key: str, modifiers: Optional[set[str]] = None
    ) -> list[str]:
        """Map the connected browser's primary+A chord to selectAll."""
        modifiers = self._modifiers if modifiers is None else modifiers
        if key.lower() == "a" and modifiers == {self._primary_modifier}:
            return ["selectAll"]
        return []

    def _should_insert_text(
        self, key: str, modifiers: Optional[set[str]] = None
    ) -> bool:
        modifiers = self._modifiers if modifiers is None else modifiers
        if len(key) != 1:
            return False
        return not bool(modifiers.intersection({"Alt", "Control", "Meta"}))

    def _text_for_key(
        self, key: str, modifiers: Optional[set[str]] = None
    ) -> str:
        modifiers = self._modifiers if modifiers is None else modifiers
        if "Shift" in modifiers and len(key) == 1 and key.isalpha():
            return key.upper()
        return key

    def _input_text_for_key(
        self, key: str, modifiers: Optional[set[str]] = None
    ) -> Optional[str]:
        modifiers = self._modifiers if modifiers is None else modifiers
        if bool(modifiers.intersection({"Alt", "Control", "Meta"})):
            return None
        if key in {"Enter", "NumpadEnter"}:
            return "\r"
        if key == "Space":
            return " "
        physical_text = self._physical_key_text(key, modifiers)
        if physical_text is not None:
            return physical_text
        numpad_text = {
            "NumpadAdd": "+",
            "NumpadSubtract": "-",
            "NumpadMultiply": "*",
            "NumpadDivide": "/",
        }.get(key)
        if numpad_text is not None:
            return numpad_text
        if self._should_insert_text(key, modifiers):
            return self._text_for_key(key, modifiers)
        return None

    def _key_identity(self, key: str) -> str:
        modifier = self._normalize_modifier(key)
        return modifier or key

    def _physical_key_text(
        self, key: str, modifiers: Optional[set[str]] = None
    ) -> Optional[str]:
        modifiers = self._modifiers if modifiers is None else modifiers
        shifted = "Shift" in modifiers
        if re.fullmatch(r"Key[A-Z]", key):
            letter = key[-1]
            return letter if shifted else letter.lower()
        if re.fullmatch(r"Digit[0-9]", key):
            normal = key[-1]
            shifted_digits = {
                "1": "!",
                "2": "@",
                "3": "#",
                "4": "$",
                "5": "%",
                "6": "^",
                "7": "&",
                "8": "*",
                "9": "(",
                "0": ")",
            }
            return shifted_digits[normal] if shifted else normal
        punctuation = {
            "Backquote": ("`", "~"),
            "Minus": ("-", "_"),
            "Equal": ("=", "+"),
            "BracketLeft": ("[", "{"),
            "BracketRight": ("]", "}"),
            "Backslash": ("\\", "|"),
            "Semicolon": (";", ":"),
            "Quote": ("'", '"'),
            "Comma": (",", "<"),
            "Period": (".", ">"),
            "Slash": ("/", "?"),
        }.get(key)
        if punctuation is None:
            return None
        return punctuation[1] if shifted else punctuation[0]

    def _key_descriptor(self, key: str, action: str = "press") -> dict[str, Any]:
        aliases = {
            "Alt": ("Alt", "AltLeft", 18, 1),
            "AltLeft": ("Alt", "AltLeft", 18, 1),
            "AltRight": ("Alt", "AltRight", 18, 2),
            "Enter": ("Enter", "Enter", 13, 0),
            "Tab": ("Tab", "Tab", 9, 0),
            "Backspace": ("Backspace", "Backspace", 8, 0),
            "Control": ("Control", "ControlLeft", 17, 1),
            "ControlLeft": ("Control", "ControlLeft", 17, 1),
            "ControlRight": ("Control", "ControlRight", 17, 2),
            "Escape": ("Escape", "Escape", 27, 0),
            "PageUp": ("PageUp", "PageUp", 33, 0),
            "PageDown": ("PageDown", "PageDown", 34, 0),
            "End": ("End", "End", 35, 0),
            "Home": ("Home", "Home", 36, 0),
            "Insert": ("Insert", "Insert", 45, 0),
            "Delete": ("Delete", "Delete", 46, 0),
            "Meta": ("Meta", "MetaLeft", 91, 1),
            "MetaLeft": ("Meta", "MetaLeft", 91, 1),
            "MetaRight": ("Meta", "MetaRight", 92, 2),
            "Shift": ("Shift", "ShiftLeft", 16, 1),
            "ShiftLeft": ("Shift", "ShiftLeft", 16, 1),
            "ShiftRight": ("Shift", "ShiftRight", 16, 2),
            "ArrowLeft": ("ArrowLeft", "ArrowLeft", 37, 0),
            "ArrowUp": ("ArrowUp", "ArrowUp", 38, 0),
            "ArrowRight": ("ArrowRight", "ArrowRight", 39, 0),
            "ArrowDown": ("ArrowDown", "ArrowDown", 40, 0),
            "CapsLock": ("CapsLock", "CapsLock", 20, 0),
            "NumLock": ("NumLock", "NumLock", 144, 0),
            "ScrollLock": ("ScrollLock", "ScrollLock", 145, 0),
            "PrintScreen": ("PrintScreen", "PrintScreen", 44, 0),
            "Pause": ("Pause", "Pause", 19, 0),
            "ContextMenu": ("ContextMenu", "ContextMenu", 93, 0),
            "Numpad0": ("Insert", "Numpad0", 45, 3),
            "Numpad1": ("End", "Numpad1", 35, 3),
            "Numpad2": ("ArrowDown", "Numpad2", 40, 3),
            "Numpad3": ("PageDown", "Numpad3", 34, 3),
            "Numpad4": ("ArrowLeft", "Numpad4", 37, 3),
            "Numpad5": ("Clear", "Numpad5", 12, 3),
            "Numpad6": ("ArrowRight", "Numpad6", 39, 3),
            "Numpad7": ("Home", "Numpad7", 36, 3),
            "Numpad8": ("ArrowUp", "Numpad8", 38, 3),
            "Numpad9": ("PageUp", "Numpad9", 33, 3),
            "NumpadAdd": ("+", "NumpadAdd", 107, 3),
            "NumpadSubtract": ("-", "NumpadSubtract", 109, 3),
            "NumpadMultiply": ("*", "NumpadMultiply", 106, 3),
            "NumpadDivide": ("/", "NumpadDivide", 111, 3),
            "NumpadDecimal": ("\x00", "NumpadDecimal", 46, 3),
            "NumpadEnter": ("Enter", "NumpadEnter", 13, 3),
            " ": (" ", "Space", 32, 0),
            "Space": (" ", "Space", 32, 0),
            "`": ("`", "Backquote", 192, 0),
            "~": ("~", "Backquote", 192, 0),
            "-": ("-", "Minus", 189, 0),
            "_": ("_", "Minus", 189, 0),
            "=": ("=", "Equal", 187, 0),
            "+": ("+", "Equal", 187, 0),
            "[": ("[", "BracketLeft", 219, 0),
            "{": ("{", "BracketLeft", 219, 0),
            "]": ("]", "BracketRight", 221, 0),
            "}": ("}", "BracketRight", 221, 0),
            "\\": ("\\", "Backslash", 220, 0),
            "|": ("|", "Backslash", 220, 0),
            ";": (";", "Semicolon", 186, 0),
            ":": (":", "Semicolon", 186, 0),
            "'": ("'", "Quote", 222, 0),
            '"': ('"', "Quote", 222, 0),
            ",": (",", "Comma", 188, 0),
            "<": ("<", "Comma", 188, 0),
            ".": (".", "Period", 190, 0),
            ">": (">", "Period", 190, 0),
            "/": ("/", "Slash", 191, 0),
            "?": ("?", "Slash", 191, 0),
            "!": ("!", "Digit1", 49, 0),
            "@": ("@", "Digit2", 50, 0),
            "#": ("#", "Digit3", 51, 0),
            "$": ("$", "Digit4", 52, 0),
            "%": ("%", "Digit5", 53, 0),
            "^": ("^", "Digit6", 54, 0),
            "&": ("&", "Digit7", 55, 0),
            "*": ("*", "Digit8", 56, 0),
            "(": ("(", "Digit9", 57, 0),
            ")": (")", "Digit0", 48, 0),
        }
        for index in range(1, 13):
            aliases[f"F{index}"] = (f"F{index}", f"F{index}", 111 + index, 0)
        if key in aliases:
            normalized, code, virtual_key, location = aliases[key]
        elif re.fullmatch(r"Key[A-Z]", key):
            normalized = self._physical_key_text(key) or key[-1].lower()
            code = key
            virtual_key = ord(key[-1])
            location = 0
        elif re.fullmatch(r"Digit[0-9]", key):
            normalized = self._physical_key_text(key) or key[-1]
            code = key
            virtual_key = ord(key[-1])
            location = 0
        elif self._physical_key_text(key) is not None:
            normalized = self._physical_key_text(key) or ""
            code = key
            virtual_key = aliases[normalized][2] if normalized in aliases else 0
            location = 0
        elif len(key) == 1:
            if not key.isascii() or not (key.isalpha() or key.isdigit()):
                self._raise_unknown_key(action, key)
            normalized = key
            upper = key.upper()
            code = f"Key{upper}" if upper.isalpha() else f"Digit{key}" if key.isdigit() else ""
            virtual_key = ord(upper)
            location = 0
        else:
            self._raise_unknown_key(action, key)
        text = self._input_text_for_key(key)
        implied_shift = key in frozenset("~_+{}|:\"<>?!@#$%^&*()")
        return {
            "key": normalized,
            "code": code,
            "windowsVirtualKeyCode": virtual_key,
            "nativeVirtualKeyCode": virtual_key,
            "location": location,
            "text": text,
            "impliedShift": implied_shift,
        }

    def _key_event_params(
        self,
        key: str,
        action: str = "press",
        modifiers: Optional[set[str]] = None,
    ) -> dict[str, Any]:
        descriptor = self._key_descriptor(key, action)
        params = {
            name: value
            for name, value in descriptor.items()
            if name not in {"text", "impliedShift"}
        }
        params["modifiers"] = self._modifiers_mask(modifiers)
        if descriptor["location"] == 3:
            params["isKeypad"] = True
        return params

    def _validate_key(self, key: str, action: str) -> None:
        self._key_event_params(key, action)

    def _is_known_key(self, key: str) -> bool:
        try:
            self._key_event_params(key)
        except Error:
            return False
        return True

    def _raise_unknown_key(self, action: str, key: str) -> None:
        raise Error(f"Keyboard.{action}: Unknown key: {json.dumps(str(key), ensure_ascii=False)}")


class Mouse(_EventEmitter):
    def __init__(self, page: Page):
        self._page = page

    def move(self, x: float, y: float, *, steps: Optional[int] = None) -> None:
        target_x, target_y = self._normalize_point("Mouse.move", x, y)
        step_count = 1 if steps is None else max(
            _normalize_integer_option(steps, method="Mouse.move", name="steps"),
            1,
        )
        self._send("mouseMoved", x=target_x, y=target_y, steps=step_count)

    def _click(
        self,
        x: float,
        y: float,
        *,
        delay: Optional[float] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
        steps: Optional[int] = None,
        method: str = "Mouse.click",
    ) -> None:
        target_x, target_y = self._normalize_point(method, x, y)
        button = self._normalize_button(button or "left", method=method)
        click_count_value = self._normalize_click_count(click_count, method=method)
        delay_value = self._normalize_delay(delay, method=method)
        step_count = 1 if steps is None else max(
            _normalize_integer_option(steps, method="Mouse.move", name="steps"),
            1,
        )
        _call(
            self._page._core.dispatch_mouse_click_sequence,
            target_x,
            target_y,
            step_count,
            button,
            click_count_value,
            delay_value,
            self._page.keyboard._modifiers_mask(),
            30_000.0,
        )

    def click(
        self,
        x: float,
        y: float,
        *,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
        click_count: Optional[int] = None,
    ) -> None:
        self._click(x, y, delay=delay, button=button, click_count=click_count)

    def _dblclick(
        self,
        x: float,
        y: float,
        *,
        delay: Optional[float] = None,
        button: Optional[str] = None,
        steps: Optional[int] = None,
        method: str = "Mouse.dblclick",
    ) -> None:
        self._click(x, y, delay=delay, button=button, click_count=2, steps=steps, method=method)

    def dblclick(
        self,
        x: float,
        y: float,
        *,
        delay: Optional[_Milliseconds] = None,
        button: Optional[str] = None,
    ) -> None:
        self._dblclick(x, y, delay=delay, button=button)

    def down(self, *, button: Optional[str] = None, click_count: Optional[int] = None) -> None:
        button = self._normalize_button(button or "left", method="Mouse.down")
        click_count_value = self._normalize_click_count(click_count, method="Mouse.down")
        self._send("mousePressed", button=button, clickCount=click_count_value)

    def up(self, *, button: Optional[str] = None, click_count: Optional[int] = None) -> None:
        button = self._normalize_button(button or "left", method="Mouse.up")
        click_count_value = self._normalize_click_count(click_count, method="Mouse.up")
        self._send("mouseReleased", button=button, clickCount=click_count_value)

    def wheel(self, delta_x: float, delta_y: float) -> None:
        delta_x = _normalize_float_option(delta_x, method="Mouse.wheel", name="delta_x")
        delta_y = _normalize_float_option(delta_y, method="Mouse.wheel", name="delta_y")
        self._send("mouseWheel", deltaX=delta_x, deltaY=delta_y)

    def _send(self, event_type: str, **params: Any) -> None:
        params.update(type=event_type, modifiers=self._page.keyboard._modifiers_mask())
        _call(self._page._core.dispatch_mouse_events, json.dumps([params]), 30_000.0)

    def _normalize_point(self, method: str, x: Any, y: Any) -> tuple[float, float]:
        return (
            _normalize_float_option(x, method=method, name="x"),
            _normalize_float_option(y, method=method, name="y"),
        )

    def _normalize_delay(self, delay: Any, *, method: str) -> Optional[float]:
        if delay is None:
            return None
        return _normalize_float_option(delay, method=method, name="delay")

    def _normalize_click_count(self, click_count: Any, *, method: str) -> int:
        if click_count is None:
            return 1
        return _normalize_integer_option(click_count, method=method, name="click_count")

    def _normalize_button(self, button: Any, *, method: str) -> str:
        value = str(button or "left")
        if value not in {"left", "right", "middle"}:
            raise Error(f"{method}: button: expected one of (left|right|middle)")
        return value


class Touchscreen(_EventEmitter):
    def __init__(self, page: Page):
        self._page = page

    def tap(self, x: float, y: float) -> None:
        self._tap_at(x, y, require_has_touch=True)

    def _tap_at(self, x: Any, y: Any, *, require_has_touch: bool) -> None:
        x_value = _normalize_float_option(x, method="Touchscreen.tap", name="x")
        y_value = _normalize_float_option(y, method="Touchscreen.tap", name="y")
        if require_has_touch:
            self._page._ensure_touch_enabled("Touchscreen.tap")
        session = CDPSession(_call(self._page._core.cdp_session))
        modifiers = self._page.keyboard._modifiers_mask()
        touch_point = {
            "x": x_value,
            "y": y_value,
            "id": 0,
            "radiusX": 1,
            "radiusY": 1,
            "force": 1,
        }
        session.send(
            "Input.dispatchTouchEvent",
            {"type": "touchStart", "touchPoints": [touch_point], "modifiers": modifiers},
        )
        session.send(
            "Input.dispatchTouchEvent",
            {"type": "touchEnd", "touchPoints": [], "modifiers": modifiers},
        )


def _ws_read_exact(conn: _api.socket.socket, size: int) -> Optional[bytes]:
    data = b""
    while len(data) < size:
        chunk = conn.recv(size - len(data))
        if not chunk:
            return None
        data += chunk
    return data


def _ws_read_frame(conn: _api.socket.socket) -> tuple[bool, int, bytes] | None:
    header = _ws_read_exact(conn, 2)
    if header is None:
        return None
    final = bool(header[0] & 0x80)
    opcode = header[0] & 0x0F
    masked = bool(header[1] & 0x80)
    length = header[1] & 0x7F
    if length == 126:
        extended = _ws_read_exact(conn, 2)
        if extended is None:
            return None
        length = int.from_bytes(extended, "big")
    elif length == 127:
        extended = _ws_read_exact(conn, 8)
        if extended is None:
            return None
        length = int.from_bytes(extended, "big")
    mask = _ws_read_exact(conn, 4) if masked else b""
    if mask is None:
        return None
    payload = _ws_read_exact(conn, length)
    if payload is None:
        return None
    if masked:
        payload = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    return final, opcode, payload


def _ws_send_frame(conn: _api.socket.socket, opcode: int, payload: bytes, *, mask: bool = True) -> None:
    first = 0x80 | (opcode & 0x0F)
    length = len(payload)
    if length < 126:
        header = bytes([first, (0x80 if mask else 0) | length])
    elif length <= 0xFFFF:
        header = bytes([first, (0x80 if mask else 0) | 126]) + length.to_bytes(2, "big")
    else:
        header = bytes([first, (0x80 if mask else 0) | 127]) + length.to_bytes(8, "big")
    if mask:
        mask_key = os.urandom(4)
        payload = bytes(byte ^ mask_key[index % 4] for index, byte in enumerate(payload))
        hand_over()
        conn.sendall(header + mask_key + payload)
    else:
        hand_over()
        conn.sendall(header + payload)


class _WebSocketServerRoute(_EventEmitter):
    def __init__(
        self,
        url: str,
        *,
        ignore_https_errors: bool = False,
        protocols: Optional[list[str]] = None,
    ):
        self._url = url
        self._message_handler: Optional[Callable[[str | bytes], Any]] = None
        self._close_handler: Optional[Callable[[Optional[int], Optional[str]], Any]] = None
        self._closed = False
        self._ignore_https_errors = bool(ignore_https_errors)
        self._protocols = [str(protocol) for protocol in (protocols or []) if str(protocol)]
        self._protocol = ""
        hand_over()
        self._conn = self._connect(url)
        self._reader_thread = threading.Thread(
            target=self._reader_loop,
            daemon=True,
            name="rustwright-websocket-server-route",
        )
        self._reader_thread.start()

    @property
    def url(self) -> str:
        return self._url

    @property
    def protocols(self) -> list[str]:
        return list(self._protocols)

    @property
    def protocol(self) -> str:
        return self._protocol

    def _connect(self, url: str) -> _api.socket.socket:
        parsed = url_parse.urlsplit(url)
        if parsed.scheme not in {"ws", "wss"}:
            raise Error("WebSocketRoute.connect_to_server() currently supports ws:// and wss:// URLs")
        host = parsed.hostname
        if not host:
            raise Error("WebSocket URL is missing a host")
        port = parsed.port or (443 if parsed.scheme == "wss" else 80)
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"
        raw_conn = _api.socket.create_connection((host, port), timeout=5)
        if parsed.scheme == "wss":
            context = _api.ssl._create_unverified_context() if self._ignore_https_errors else _api.ssl.create_default_context()
            conn = context.wrap_socket(raw_conn, server_hostname=host)
        else:
            conn = raw_conn
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        protocol_header = (
            f"Sec-WebSocket-Protocol: {', '.join(self._protocols)}\r\n"
            if self._protocols
            else ""
        )
        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            f"{protocol_header}"
            "\r\n"
        )
        conn.sendall(request.encode("ascii"))
        response = b""
        while b"\r\n\r\n" not in response:
            chunk = conn.recv(4096)
            if not chunk:
                break
            response += chunk
        text = response.decode("latin1", errors="replace")
        if " 101 " not in text.split("\r\n", 1)[0]:
            conn.close()
            raise Error("WebSocket server did not accept the upgrade")
        accept_expected = base64.b64encode(_api.hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()).decode("ascii")
        if accept_expected.lower() not in text.lower():
            conn.close()
            raise Error("WebSocket server returned an invalid accept key")
        for line in text.split("\r\n"):
            if line.lower().startswith("sec-websocket-protocol:"):
                self._protocol = line.split(":", 1)[1].strip()
                break
        conn.settimeout(0.2)
        return conn

    def send(self, message: str | bytes) -> None:
        if self._closed:
            return
        if isinstance(message, bytes):
            _ws_send_frame(self._conn, 2, message, mask=True)
        else:
            _ws_send_frame(self._conn, 1, str(message).encode("utf-8"), mask=True)

    def close(self, *, code: Optional[int] = None, reason: Optional[str] = None) -> None:
        self._close(code=code, reason=reason, notify=True)

    def _close(self, *, code: Optional[int] = None, reason: Optional[str] = None, notify: bool = True) -> None:
        if self._closed:
            return
        self._closed = True
        payload = (1000 if code is None else int(code)).to_bytes(2, "big") + ("" if reason is None else str(reason)).encode("utf-8")
        try:
            _ws_send_frame(self._conn, 8, payload, mask=True)
        except OSError:
            pass
        try:
            self._conn.close()
        except OSError:
            pass
        if notify and self._close_handler is not None:
            self._close_handler(code, reason)

    def on_message(self, handler: Callable[[str | bytes], Any]) -> None:
        self._message_handler = handler

    def on_close(self, handler: Callable[[Optional[int], Optional[str]], Any]) -> None:
        self._close_handler = handler

    def _reader_loop(self) -> None:
        fragmented_opcode: Optional[int] = None
        fragmented_chunks: list[bytes] = []
        socket_timeout = _api.socket.timeout
        while not self._closed:
            try:
                frame = _ws_read_frame(self._conn)
            except socket_timeout:
                continue
            except OSError:
                break
            if frame is None:
                break
            final, opcode, payload = frame
            if opcode == 8:
                code = int.from_bytes(payload[:2], "big") if len(payload) >= 2 else None
                reason = payload[2:].decode("utf-8", errors="replace") if len(payload) > 2 else ""
                self._closed = True
                if self._close_handler is not None:
                    self._close_handler(code, reason)
                return
            if opcode == 9:
                try:
                    _ws_send_frame(self._conn, 10, payload, mask=True)
                except OSError:
                    break
                continue
            if opcode == 10:
                continue
            if opcode == 0:
                if fragmented_opcode is None:
                    continue
                fragmented_chunks.append(payload)
                if not final:
                    continue
                opcode = fragmented_opcode
                payload = b"".join(fragmented_chunks)
                fragmented_opcode = None
                fragmented_chunks = []
            elif not final and opcode in {1, 2}:
                fragmented_opcode = opcode
                fragmented_chunks = [payload]
                continue
            if opcode == 1:
                message: str | bytes = payload.decode("utf-8", errors="replace")
            elif opcode == 2:
                message = payload
            else:
                continue
            if self._message_handler is not None:
                self._message_handler(message)
        self._closed = True
        if self._close_handler is not None:
            self._close_handler(None, None)


class WebSocketRoute(_EventEmitter):
    def __init__(self, page: Page, route_id: str, url: str, *, protocols: Optional[list[str]] = None):
        self._page = page
        self._route_id = str(route_id)
        self._url = str(url)
        self._protocols = [str(protocol) for protocol in (protocols or []) if str(protocol)]
        self._selected_protocol = ""
        self._message_handler: Optional[Callable[[str | bytes], Any]] = None
        self._close_handler: Optional[Callable[[Optional[int], Optional[str]], Any]] = None
        self._pending_commands: list[dict[str, Any]] = []
        self._callback_depth = 0
        self._closed = False
        self._server_route: Optional[_WebSocketServerRoute] = None

    @property
    def url(self) -> str:
        return self._url

    @property
    def protocols(self) -> list[str]:
        """Return the subprotocols the page requested, in order."""
        return list(self._protocols)

    def connect_to_server(self) -> "WebSocketRoute":
        if self._server_route is None:
            ignore_https_errors = False
            if self._page._context is not None:
                ignore_https_errors = bool(
                    _option_value(self._page._context._options, "ignore_https_errors", "ignoreHTTPSErrors")
                )
            self._server_route = _WebSocketServerRoute(
                self._url,
                ignore_https_errors=ignore_https_errors,
                protocols=self._protocols,
            )
            self._server_route.on_message(self.send)
            self._server_route.on_close(lambda code, reason: self.close(code=code, reason=reason))
            self._selected_protocol = self._server_route.protocol
            if self._selected_protocol:
                self._pending_commands.append({"type": "protocol", "protocol": self._selected_protocol})
                if self._callback_depth == 0:
                    self._flush()
        return self._server_route  # type: ignore[return-value]

    def send(self, message: str | bytes) -> None:
        if self._closed:
            return
        command: dict[str, Any] = {"type": "message"}
        if isinstance(message, bytes):
            command["data"] = base64.b64encode(message).decode("ascii")
            command["base64"] = True
        else:
            command["data"] = str(message)
            command["base64"] = False
        self._pending_commands.append(command)
        if self._callback_depth == 0:
            self._flush()

    def close(self, *, code: Optional[int] = None, reason: Optional[str] = None) -> None:
        if self._closed:
            return
        self._closed = True
        self._pending_commands.append(
            {
                "type": "close",
                "code": 1000 if code is None else int(code),
                "reason": "" if reason is None else str(reason),
            }
        )
        if self._callback_depth == 0:
            self._flush()

    def on_message(self, handler: Callable[[str | bytes], Any]) -> None:
        self._message_handler = handler

    def on_close(self, handler: Callable[[Optional[int], Optional[str]], Any]) -> None:
        self._close_handler = handler

    def _take_commands(self) -> list[dict[str, Any]]:
        commands = self._pending_commands
        self._pending_commands = []
        return commands

    def _flush(self) -> None:
        commands = self._take_commands()
        if not commands:
            return
        try:
            self._page.evaluate(
                "([name, id, commands]) => globalThis[name]?.(id, commands)",
                [self._page._websocket_route_deliver_name, self._route_id, commands],
            )
        except Error:
            return

    def _dispatch_message(self, message: Any) -> None:
        if isinstance(message, dict) and "base64" in message:
            payload: str | bytes = base64.b64decode(str(message.get("base64") or ""))
        else:
            payload = "" if message is None else str(message)
        handler = self._message_handler
        if handler is None:
            if self._server_route is not None:
                self._server_route.send(payload)
            return
        self._callback_depth += 1
        try:
            handler(payload)
        finally:
            self._callback_depth -= 1

    def _dispatch_close(self, code: Optional[int], reason: Optional[str]) -> None:
        self._closed = True
        handler = self._close_handler
        if handler is None:
            if self._server_route is not None:
                self._server_route._close(code=code, reason=reason, notify=False)
            return
        self._callback_depth += 1
        try:
            handler(code, reason)
        finally:
            self._callback_depth -= 1


class WebSocket(_EventEmitter):
    _CORE_EVENTS = {"close", "framesent", "framereceived", "socketerror"}

    def __repr__(self) -> str:
        return f"<WebSocket url={self._url!r}>"

    def __init__(
        self,
        url: str = "",
        *,
        page: Optional[Page] = None,
        request_id: Optional[str] = None,
        closed: bool = False,
    ):
        self._url = str(url)
        self._page = page
        self._request_id = request_id
        self._closed = closed
        self._event_threads: dict[str, threading.Thread] = {}

    @property
    def url(self) -> str:
        return self._url

    def is_closed(self) -> bool:
        return self._closed

    def wait_for_event(self, event: str, predicate: Any = None, *, timeout: Optional[_Milliseconds] = None) -> Any:
        return self._wait_for_event(event, predicate=predicate, timeout=timeout)

    def expect_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _LocalEventContextManager | _WebSocketObjectEventContextManager:
        if event in self._CORE_EVENTS:
            return _event_context_manager(self, f"websocket.{event}", predicate, timeout)
        return _LocalEventContextManager(self, event, predicate, timeout)

    def on(self, event: str, f: Callable[..., Any]) -> None:
        super().on(event, f)
        if event in self._CORE_EVENTS:
            self._ensure_event_thread(event)

    def once(self, event: str, f: Callable[..., Any]) -> None:
        _register_once_listener(self, event, f)

    def _event_waiter(self, event: str) -> Any:
        if self._page is None or self._request_id is None:
            return None
        kind = "closed" if event == "close" else event
        return self._page._core.websocket_event_waiter(kind, self._request_id)

    def _wait_for_event(
        self,
        event: str,
        predicate: Any = None,
        timeout: Optional[float] = None,
        waiter: Any = None,
        close_waiter: Any = None,
    ) -> Any:
        if self._page is None or self._request_id is None or event not in self._CORE_EVENTS:
            with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
                pass
            return event_info.value
        return _wait_for_descriptor_event(
            self,
            f"websocket.{event}",
            predicate,
            timeout=timeout,
            waiter=waiter,
            competing_waiter=close_waiter,
        )

    def _ensure_event_thread(self, event: str) -> None:
        existing = self._event_threads.get(event)
        if existing is not None and existing.is_alive():
            return
        thread = threading.Thread(
            target=self._event_loop,
            args=(event,),
            daemon=True,
            name=f"rustwright-websocket-{event}-listener",
        )
        self._event_threads[event] = thread
        thread.start()

    def _event_loop(self, event: str) -> None:
        while not self._closed:
            if not self._event_handlers_for_emitter().get(event):
                _sleep(0.05)
                continue
            try:
                self._wait_for_event(event, timeout=500.0)
            except TimeoutError:
                continue
            except Error:
                break
            if event == "close":
                self._closed = True
                break


class Worker(_EventEmitter):
    def __repr__(self) -> str:
        return f"<Worker url={self._url!r}>"

    def __init__(self, url: str = "", page: Optional[Page] = None, core: Any = None):
        self._core = core
        self._url = str(url or (getattr(core, "url", "") if core is not None else ""))
        self._target_id = str(getattr(core, "target_id", "") or "")
        self._session_id = str(getattr(core, "session_id", "") or "")
        self._page = page
        self._default_timeout = page._default_timeout if page is not None else 30_000.0
        self._closed = False
        self._close_event_fired = False
        self._event_threads: dict[str, threading.Thread] = {}
        self._event_thread_stops: dict[str, threading.Event] = {}
        self._event_thread_generations: dict[str, int] = {}
        self._next_event_thread_generation = 0
        self._event_thread_lock = threading.Lock()

    @property
    def url(self) -> str:
        # A new worker may still be paused while its console listener is installed.
        if not self._url and self._core is not None:
            try:
                self._url = str(self.evaluate("() => self.location.href"))
            except Error:
                pass
        return self._url

    def evaluate(self, expression: str, arg: Any = None) -> Any:
        if self._core is None:
            raise Error("worker is not attached")
        return _evaluate_value(self, None, expression, arg, "Worker.evaluate", by_value=True)

    def evaluate_handle(self, expression: str, arg: Any = None) -> JSHandle:
        if self._core is None:
            raise Error("worker is not attached")
        return _evaluate_value(self, None, expression, arg, "Worker.evaluate_handle", by_value=False)

    def _event_waiter(self, event: str) -> Any:
        if event == "console":
            if self._core is None:
                raise Error("worker is not attached")
            return _call(self._core.console_event_waiter, self._default_timeout)
        if event != "close":
            raise Error(f"worker event {event!r} is not implemented")
        if self._core is None:
            raise Error("worker is not attached")
        return self._core.close_event_waiter()

    def _mark_capture_ready(self) -> bool:
        if self._core is None:
            return True
        mark_ready = getattr(self._core, "mark_capture_ready", None)
        if not callable(mark_ready):
            return True
        return bool(_call(mark_ready))

    def _wait_for_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[float] = None,
        waiter: Any = None,
        close_waiter: Any = None,
    ) -> Any:
        if event == "console":
            return _wait_for_descriptor_event(
                self,
                "worker.console",
                predicate,
                timeout=timeout,
                waiter=waiter,
                competing_waiter=close_waiter,
            )
        if event != "close":
            with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
                pass
            return event_info.value
        if self._closed and waiter is None:
            with _LocalEventContextManager(self, event, predicate, timeout) as event_info:
                pass
            return event_info.value
        return _wait_for_descriptor_event(
            self,
            "worker.close",
            predicate,
            timeout=timeout,
            waiter=waiter,
        )

    def expect_event(
        self,
        event: str,
        predicate: Any = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> _WorkerObjectEventContextManager | _LocalEventContextManager:
        if event not in {"close", "console"}:
            return _LocalEventContextManager(self, event, predicate, timeout)
        return _event_context_manager(self, f"worker.{event}", predicate, timeout)

    def on(self, event: str, f: Callable[..., Any]) -> None:
        super().on(event, f)
        if event in {"close", "console"}:
            self._ensure_event_thread(event)

    def once(self, event: str, f: Callable[..., Any]) -> None:
        _register_once_listener(self, event, f)

    def remove_listener(self, event: str, f: Callable[..., Any]) -> None:
        super().remove_listener(event, f)
        if event not in {"close", "console"}:
            return
        if self._event_handlers_for_emitter().get(event):
            return
        with self._event_thread_lock:
            stop = self._event_thread_stops.get(event)
        if stop is not None:
            stop.set()

    def _ensure_event_thread(self, event: str) -> None:
        with self._event_thread_lock:
            existing = self._event_threads.get(event)
            if existing is not None and existing.is_alive():
                stop = self._event_thread_stops.get(event)
                if stop is not None:
                    stop.clear()
                return
            self._next_event_thread_generation += 1
            generation = self._next_event_thread_generation
        descriptor = _event_waiter_descriptor(f"worker.{event}")
        waiter = descriptor.waiter_factory(self)
        close_waiter = (
            descriptor.competing_waiter_factory(self)
            if descriptor.competing_waiter_factory is not None
            else None
        )
        stop = threading.Event()
        thread = threading.Thread(
            target=self._event_loop,
            args=(event, waiter, close_waiter, stop, generation),
            daemon=True,
            name=f"rustwright-worker-{event}-listener",
        )
        with self._event_thread_lock:
            existing = self._event_threads.get(event)
            if existing is not None and existing.is_alive():
                return
            self._event_thread_stops[event] = stop
            self._event_thread_generations[event] = generation
            self._event_threads[event] = thread
        thread.start()

    def _event_loop(
        self,
        event: str,
        waiter: Any,
        close_waiter: Any,
        stop: threading.Event,
        generation: int,
    ) -> None:
        current_thread = threading.current_thread()
        stop_decided = False
        try:
            while not self._closed:
                with self._event_thread_lock:
                    if (
                        self._event_threads.get(event) is not current_thread
                        or self._event_thread_generations.get(event) != generation
                    ):
                        return
                    handlers = self._event_handlers_for_emitter().get(event)
                    if stop.is_set() and not handlers:
                        stop_decided = True
                        return
                if not handlers:
                    hand_over()
                    stop.wait(0.05)
                    continue
                try:
                    self._wait_for_event(
                        event,
                        timeout=50.0,
                        waiter=waiter,
                        close_waiter=close_waiter,
                    )
                except TimeoutError:
                    continue
                except Error:
                    return
                except Exception:
                    return
                if event == "close":
                    return
        finally:
            restart = False
            with self._event_thread_lock:
                owns_thread = (
                    self._event_threads.get(event) is current_thread
                    and self._event_thread_generations.get(event) == generation
                )
                if owns_thread:
                    handlers = self._event_handlers_for_emitter().get(event)
                    self._event_threads.pop(event, None)
                    self._event_thread_stops.pop(event, None)
                    self._event_thread_generations.pop(event, None)
                    restart = stop_decided and bool(handlers) and not self._closed
            if restart:
                self._ensure_event_thread(event)

    def _reap_event_threads(self) -> None:
        with self._event_thread_lock:
            for stop in self._event_thread_stops.values():
                stop.set()
            threads = list(self._event_threads.values())
        for thread in threads:
            if thread is not threading.current_thread():
                _join_thread(thread, timeout=1.0)
        with self._event_thread_lock:
            for event, thread in list(self._event_threads.items()):
                if not thread.is_alive():
                    self._event_threads.pop(event, None)
                    self._event_thread_stops.pop(event, None)
                    self._event_thread_generations.pop(event, None)


def _required_expectation_arg(value: Any, method: str, name: str) -> Any:
    __tracebackhide__ = True
    if value is _MISSING:
        raise TypeError(f"{method}() missing 1 required argument: {name!r}")
    return value


def _is_text_expectation_sequence(value: Any) -> bool:
    return isinstance(value, collections.abc.Sequence) and not isinstance(value, str)


def _is_regex_like(value: Any) -> bool:
    return hasattr(value, "search") and hasattr(value, "pattern")


def _expect_text(value: Any) -> Any:
    __tracebackhide__ = True
    if not isinstance(value, str) and not _is_regex_like(value):
        raise Error("value must be a string or regular expression")
    return _text_matcher(value)


class _Expectation:
    def __init__(
        self, actual: Any, negate: bool = False, timeout: Optional[float] = None,
        message: Optional[str] = None, is_soft: bool = False,
    ):
        self.actual = actual
        self._negate = negate
        self._is_soft = is_soft
        self._timeout = timeout
        self._custom_message = message
        self._event_handlers: dict[str, list[Callable[..., Any]]] = {}

    @property
    def not_to(self) -> "_Expectation":
        return type(self)(self.actual, not self._negate, self._timeout, self._custom_message, self._is_soft)

    @property
    def not_(self) -> "_Expectation":
        return self.not_to

    def on(self, event: Any, f: Any) -> None:
        if callable(f):
            _add_listener_to_handlers(self, str(event), f, self._event_handlers)

    def once(self, event: Any, f: Any) -> None:
        if not callable(f):
            return
        _register_once_listener(self, str(event), f)

    def remove_listener(self, event: Any, f: Any) -> None:
        _remove_listener_from_handlers(self, str(event), f, self._event_handlers)

    def _timeout_ms(self, timeout: Optional[_Milliseconds], api_method: str) -> float:
        __tracebackhide__ = True
        value = timeout if timeout is not None else self._timeout or 5_000.0
        ms = _normalize_float_option(value, method=api_method, name="timeout")
        if not math.isfinite(ms):
            raise Error("Out of range float values are not JSON compliant")
        return ms

    def _expect(self, method: str, timeout: Optional[_Milliseconds], kind: str, want: Any = _MISSING, **matcher: Any) -> Any:
        __tracebackhide__ = True
        locator = self.actual if isinstance(self.actual, Locator) else None
        api = ("LocatorAssertions." if locator is not None else "PageAssertions.") + method
        ms = self._timeout_ms(timeout, api)
        matcher["kind"] = kind
        matcher["method"] = "to_have_property" if kind == "property" else method
        if kind == "aria":
            matcher["expected"] = want or ""
        elif kind == "property":
            matcher["path"] = matcher.pop("name").split(".")
            if self._supports_property(want):
                simple = want is None or isinstance(want, (bool, str, int))
                matcher["expected"] = want if simple else _PreparedEvaluateArgument(want, as_data=True).value
            else:
                matcher.update(kind="read_property", attempt=0)
        elif kind == "count":
            matcher["expected"] = None if want is None else _normalize_float_option(
                want, method=api, name="expected_number"
            )
        elif kind == "values" or (kind in ("text", "class") and _is_text_expectation_sequence(want)):
            if not isinstance(want, (list, tuple)):
                raise Error("Expected a list or tuple of strings or patterns")
            if kind == "class" and matcher["contains"] and any(map(_is_regex_like, want)):
                raise Error('"expected" argument in to_contain_class cannot contain RegExp values')
            matcher["expected"] = [_expect_text(item) for item in want]
        elif want is not _MISSING:
            if kind == "class" and matcher["contains"] and _is_regex_like(want):
                raise Error('"expected" argument in to_contain_class cannot be a RegExp value')
            matcher["expected"] = _expect_text(want)

        if kind in ("count", "viewport"):
            number = want if kind == "count" else matcher["ratio"]
            if number is not None and not math.isfinite(number):
                raise Error("Out of range float values are not JSON compliant")

        scope = {}
        if locator is not None:
            try:
                locator._check_selector_input(api)
                frame = locator._frame
                if isinstance(frame, Frame) and not frame._is_main and frame._frame_id:
                    scope = {"frame_id": frame._frame_id}
                else:
                    scope = locator._frame_args()
            except Error as exc:
                return self._fail(method, matcher, want, {"message": str(exc)}, locator._page, locator)
        return self._dispatch(api, matcher, want, ms, scope)

    def _dispatch(self, api, matcher, want, ms, scope):
        # Only the async adapter yields a future. Both paths resume the same comparison.
        __tracebackhide__ = True
        next(self._checks(api, matcher, want, ms, scope, asynchronous=False), None)

    def _checks(self, api, matcher, want, ms, scope, *, asynchronous):
        __tracebackhide__ = True
        locator = self.actual if isinstance(self.actual, Locator) else None
        page = locator._page if locator is not None else self.actual
        if locator is None:
            call = page._core.expect_page_async if asynchronous else page._core.expect_page
            args = ()
        else:
            call = page._core.expect_locator_async if asynchronous else page._core.expect_locator
            args = (locator._selector,)
        while True:
            try:
                result = _call_with_method_prefix(
                    api, call, *args, matcher, self._negate, ms, **scope, **_action_cancel_kwargs()
                )
                if asynchronous:
                    result = yield result
            except TimeoutError as exc:
                if getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None) != "timeout":
                    raise
                result = {"timed_out": True}
            except Error as exc:
                if getattr(exc, _WIRE_ERROR_KIND_ATTRIBUTE, None) == "selector":
                    result = {"message": str(exc).removeprefix(f"{api}: ")}
                else:
                    raise
            if result is None:
                return
            if "resume" not in result:
                break
            if self._js_property_values_equal(want, _decode_evaluation(result["value"])) != self._negate:
                return
            matcher["resume"] = result["resume"]
            matcher["attempt"] += 1

        self._fail(api.rsplit(".", 1)[-1], matcher, want, result, page, locator)

    def _fail(self, method, matcher, want, result, page, locator):
        __tracebackhide__ = True
        value = result.get("value")
        actual = value if value is None or matcher["kind"] == "aria" else _decode_evaluation(value)
        error = assertion_error(
            method, matcher, None if want is _MISSING else want, actual, result,
            locator, page, self._custom_message, self._negate,
        )
        _record_soft_or_raise(error, self._is_soft)

    @classmethod
    def _supports_property(cls, value: Any) -> bool:
        if type(value) in (list, tuple):
            return all(cls._supports_property(item) for item in value)
        if isinstance(value, dict):
            return all(isinstance(k, str) and k != "__proto__" and cls._supports_property(v) for k, v in value.items())
        if isinstance(value, int):
            return abs(value) <= 2**53
        return value is None or isinstance(value, (str, float))

    @classmethod
    def _js_property_values_equal(cls, expected: Any, actual: Any) -> bool:
        if isinstance(expected, bool) or isinstance(actual, bool):
            return isinstance(expected, bool) and isinstance(actual, bool) and expected is actual
        if isinstance(expected, (int, float)) and isinstance(actual, (int, float)):
            if isinstance(expected, float) and isinstance(actual, float) and math.isnan(expected) and math.isnan(actual):
                return True
            return expected == actual
        if isinstance(expected, (list, tuple)) and isinstance(actual, (list, tuple)):
            return len(expected) == len(actual) and all(
                cls._js_property_values_equal(want, got) for want, got in zip(expected, actual)
            )
        if isinstance(expected, dict) and isinstance(actual, dict):
            return expected.keys() == actual.keys() and all(
                cls._js_property_values_equal(item, actual[key]) for key, item in expected.items()
            )
        return type(expected) is type(actual) and expected == actual

    def to_have_text(
        self,
        expected: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        ignore_case: Optional[bool] = None,
        use_inner_text: Optional[bool] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(expected, "to_have_text", "expected")
        return self._expect("to_have_text", timeout, "text", value, contains=False,
                            ignore_case=ignore_case, inner=bool(use_inner_text))

    def to_contain_text(
        self,
        expected: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        ignore_case: Optional[bool] = None,
        use_inner_text: Optional[bool] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(expected, "to_contain_text", "expected")
        return self._expect("to_contain_text", timeout, "text", value, contains=True,
                            ignore_case=ignore_case, inner=bool(use_inner_text))

    def to_be_visible(self, *, visible: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_visible", timeout, "visible" if visible is None or visible else "hidden")

    def to_be_hidden(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_hidden", timeout, "hidden")

    def to_be_enabled(self, *, enabled: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_enabled", timeout, "enabled" if enabled is None or enabled else "disabled")

    def to_be_disabled(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_disabled", timeout, "disabled")

    def to_be_editable(self, *, editable: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_editable", timeout, "editable" if editable is None or editable else "readonly")

    def to_be_checked(
        self,
        *,
        checked: Optional[bool] = None,
        indeterminate: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_checked", timeout, "checked", checked=None if checked is None else checked is not False,
                            indeterminate=bool(indeterminate))

    def to_be_attached(self, *, attached: Optional[bool] = None, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_attached", timeout, "attached" if attached is None or attached else "detached")

    def to_be_empty(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_empty", timeout, "empty")

    def to_be_focused(self, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_be_focused", timeout, "focused")

    def to_have_count(self, count: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(count, "to_have_count", "count")
        return self._expect("to_have_count", timeout, "count", value)

    def to_have_value(self, value: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_value", timeout, "value", _required_expectation_arg(value, "to_have_value", "value"))

    def to_have_values(self, values: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_values", timeout, "values", _required_expectation_arg(values, "to_have_values", "values"))

    def to_have_attribute(
        self,
        name: str,
        value: Any,
        *,
        ignore_case: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_attribute", timeout, "attribute", value, name=name, ignore_case=ignore_case)

    def to_have_id(self, id: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_id", timeout, "id", _required_expectation_arg(id, "to_have_id", "id"))

    def to_have_class(self, expected: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(expected, "to_have_class", "expected")
        return self._expect("to_have_class", timeout, "class", value, contains=False)

    def to_contain_class(self, expected: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(expected, "to_contain_class", "expected")
        return self._expect("to_contain_class", timeout, "class", value, contains=True)

    def to_have_role(self, role: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(role, "to_have_role", "role")
        if _is_regex_like(value):
            raise Error('"role" argument in to_have_role must be a string')
        return self._expect("to_have_role", timeout, "role", value)

    def to_have_accessible_name(
        self,
        name: Any,
        *,
        ignore_case: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(name, "to_have_accessible_name", "name")
        return self._expect("to_have_accessible_name", timeout, "accessible", value,
                            field="name", ignore_case=ignore_case)

    def to_have_accessible_description(
        self,
        description: Any,
        *,
        ignore_case: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(description, "to_have_accessible_description", "description")
        return self._expect("to_have_accessible_description", timeout, "accessible", value,
                            field="description", ignore_case=ignore_case)

    def to_have_accessible_error_message(
        self,
        error_message: Any,
        *,
        ignore_case: Optional[bool] = None,
        timeout: Optional[_Milliseconds] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(error_message, "to_have_accessible_error_message", "error_message")
        return self._expect("to_have_accessible_error_message", timeout, "accessible", value,
                            field="error", ignore_case=ignore_case)

    def to_match_aria_snapshot(self, expected: str, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        if not isinstance(expected, str) and expected not in (None, False, 0):
            subject = "Locator" if isinstance(self.actual, Locator) else "Page"
            raise Error(f"{subject}Assertions.to_match_aria_snapshot: source is not a string")
        return self._expect("to_match_aria_snapshot", timeout, "aria", expected)

    def to_have_css(self, name: str, value: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_css", timeout, "css", value, name=name)

    def to_have_js_property(self, name: str, value: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        return self._expect("to_have_js_property", timeout, "property", value, name=name)

    def to_be_in_viewport(self, *, ratio: Optional[float] = None, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = 0.0 if ratio is None else _normalize_float_option(
            ratio, method="LocatorAssertions.to_be_in_viewport", name="expected_number"
        )
        return self._expect("to_be_in_viewport", timeout, "viewport", ratio=value)

    def to_be_ok(self) -> None:
        __tracebackhide__ = True
        if not isinstance(self.actual, APIResponse):
            raise ValueError(f"Unsupported type: {type(self.actual)}")
        if self.actual.ok == self._negate:
            error = response_error(self.actual, self._custom_message, self._negate)
            _record_soft_or_raise(error, self._is_soft)

    def to_have_title(self, title_or_reg_exp: Any, *, timeout: Optional[_Milliseconds] = None) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(title_or_reg_exp, "to_have_title", "title_or_reg_exp")
        return self._expect("to_have_title", timeout, "title", value)

    def to_have_url(
        self,
        url_or_reg_exp: Any,
        *,
        timeout: Optional[_Milliseconds] = None,
        ignore_case: Optional[bool] = None,
    ) -> None:
        __tracebackhide__ = True
        value = _required_expectation_arg(url_or_reg_exp, "to_have_url", "url_or_reg_exp")
        if isinstance(value, str) and self.actual._base_url:
            value = url_parse.urljoin(self.actual._base_url, value)
        return self._expect("to_have_url", timeout, "url", value, ignore_case=ignore_case)


def _install_expectation_negated_aliases() -> None:
    def make_alias(target_name: str) -> Callable[..., Any]:
        if target_name == "to_be_checked":
            def alias(self: _Expectation, *, timeout: Optional[_Milliseconds] = None) -> Any:
                __tracebackhide__ = True
                return self.not_to.to_be_checked(timeout=timeout)

            alias.__name__ = "not_to_be_checked"
            return alias

        def alias(self: _Expectation, *args: Any, **kwargs: Any) -> Any:
            __tracebackhide__ = True
            if target_name == "to_have_accessible_description" and "name" in kwargs and "description" not in kwargs:
                kwargs = dict(kwargs)
                kwargs["description"] = kwargs.pop("name")
            return getattr(self.not_to, target_name)(*args, **kwargs)

        alias.__name__ = f"not_{target_name}"
        signature = inspect.signature(getattr(_Expectation, target_name))
        alias.__signature__ = signature  # type: ignore[attr-defined]
        return alias

    for target_name in (name for name in dir(_Expectation) if name.startswith("to_")):
        setattr(_Expectation, f"not_{target_name}", make_alias(target_name))


_install_expectation_negated_aliases()


for _cls, _properties in (
    (
        BrowserType,
        {
            "name": "",
        },
    ),
    (
        Playwright,
        {
            "chromium": None,
            "firefox": None,
            "webkit": None,
            "request": None,
            "selectors": None,
        },
    ),
    (
        BrowserContext,
        {
            "request": None,
        },
    ),
    (
        ConsoleMessage,
        {
            "type": "",
            "text": "",
            "args": None,
            "location": None,
            "page": None,
            "timestamp": 0.0,
        },
    ),
    (
        Dialog,
        {
            "type": "",
            "message": "",
            "default_value": "",
        },
    ),
    (
        Download,
        {
            "url": "",
            "suggested_filename": "",
        },
    ),
):
    for _property_name, _default in _properties.items():
        setattr(_cls, _property_name, _stored_property(_property_name, _default))
del _cls, _properties, _property_name, _default


_ASSERTION_IMPL_PARAMETER_RENAMES = {
    "error_message": "errorMessage",
    "ignore_case": "ignoreCase",
    "title_or_reg_exp": "titleOrRegExp",
    "url_or_reg_exp": "urlOrRegExp",
    "use_inner_text": "useInnerText",
}
_ASSERTION_IMPL_REVERSE_PARAMETER_RENAMES = {
    public_name: internal_name
    for internal_name, public_name in _ASSERTION_IMPL_PARAMETER_RENAMES.items()
}


def _assertion_impl_signature(method_name: str) -> inspect.Signature:
    signature = inspect.signature(getattr(_Expectation, method_name))
    converted: list[inspect.Parameter] = []
    for parameter in signature.parameters.values():
        if parameter.name == "self":
            converted.append(parameter)
            continue
        public_name = _ASSERTION_IMPL_PARAMETER_RENAMES.get(parameter.name, parameter.name)
        converted.append(
            parameter.replace(
                name=public_name,
                kind=inspect.Parameter.POSITIONAL_OR_KEYWORD,
            )
        )

    if method_name in {"to_have_text", "not_to_have_text", "to_contain_text", "not_to_contain_text"}:
        order = {"expected": 0, "useInnerText": 1, "timeout": 2, "ignoreCase": 3}
        converted = [converted[0], *sorted(converted[1:], key=lambda parameter: order.get(parameter.name, 99))]
    elif method_name == "to_be_checked":
        order = {"timeout": 0, "checked": 1, "indeterminate": 2}
        converted = [converted[0], *sorted(converted[1:], key=lambda parameter: order.get(parameter.name, 99))]

    return signature.replace(parameters=converted)


def _call_assertion_impl_method(target: Any, method_name: str, args: tuple[Any, ...], kwargs: dict[str, Any]) -> Any:
    __tracebackhide__ = True
    signature = inspect.signature(getattr(type(target), method_name))
    public_parameters = list(signature.parameters.values())[1:]
    if len(args) > len(public_parameters):
        raise TypeError(f"{method_name}() takes {len(public_parameters) + 1} positional arguments but more were given")

    translated = dict(kwargs)
    for index, value in enumerate(args):
        public_name = public_parameters[index].name
        internal_name = _ASSERTION_IMPL_REVERSE_PARAMETER_RENAMES.get(public_name, public_name)
        if public_name in translated or internal_name in translated:
            raise TypeError(f"{method_name}() got multiple values for argument '{public_name}'")
        translated[internal_name] = value
    for public_name, internal_name in _ASSERTION_IMPL_REVERSE_PARAMETER_RENAMES.items():
        if public_name in translated:
            if internal_name in translated:
                raise TypeError(f"{method_name}() got multiple values for argument '{public_name}'")
            translated[internal_name] = translated.pop(public_name)
    return getattr(target._expectation, method_name)(**translated)


def _make_assertion_impl_method(method_name: str) -> Callable[..., Any]:
    def method(self: Any, *args: Any, **kwargs: Any) -> Any:
        __tracebackhide__ = True
        return _call_assertion_impl_method(self, method_name, args, kwargs)

    method.__name__ = method_name
    method.__signature__ = _assertion_impl_signature(method_name)  # type: ignore[attr-defined]
    return method


class _AssertionImplBase:
    def __init__(
        self,
        actual: Any,
        *,
        negate: bool = False,
        timeout: Optional[float] = None,
        message: Optional[str] = None,
        is_soft: bool = False,
    ):
        self._expectation = _Expectation(actual, negate=negate, timeout=timeout, message=message, is_soft=is_soft)


class _APIResponseAssertionsImpl(_AssertionImplBase):
    pass


class _LocatorAssertionsImpl(_AssertionImplBase):
    pass


class _PageAssertionsImpl(_AssertionImplBase):
    pass


_API_RESPONSE_ASSERTION_IMPL_METHODS = ["to_be_ok", "not_to_be_ok"]
_PAGE_ASSERTION_IMPL_METHODS = ["to_have_title", "to_have_url", "not_to_have_title", "not_to_have_url"]
_LOCATOR_ASSERTION_IMPL_METHODS = sorted(
    name
    for name in dir(_Expectation)
    if (name.startswith("to_") or name.startswith("not_to_"))
    and name not in set(_API_RESPONSE_ASSERTION_IMPL_METHODS + _PAGE_ASSERTION_IMPL_METHODS)
)

_PAGE_ASSERTION_IMPL_METHODS += ["to_match_aria_snapshot", "not_to_match_aria_snapshot"]

for _impl_cls, _method_names in (
    (_APIResponseAssertionsImpl, _API_RESPONSE_ASSERTION_IMPL_METHODS),
    (_LocatorAssertionsImpl, _LOCATOR_ASSERTION_IMPL_METHODS),
    (_PageAssertionsImpl, _PAGE_ASSERTION_IMPL_METHODS),
):
    for _method_name in _method_names:
        setattr(_impl_cls, _method_name, _make_assertion_impl_method(_method_name))
del _impl_cls, _method_names, _method_name


class _AssertionPublicMixin:
    def on(self, event: Any, f: Any) -> None:
        self._expectation.on(event, f)

    def once(self, event: Any, f: Any) -> None:
        self._expectation.once(event, f)

    def remove_listener(self, event: Any, f: Any) -> None:
        self._expectation.remove_listener(event, f)


def _make_assertion_public_method(method_name: str) -> Callable[..., Any]:
    def method(self: Any, *args: Any, **kwargs: Any) -> Any:
        __tracebackhide__ = True
        return getattr(self._expectation, method_name)(*args, **kwargs)

    method.__name__ = method_name
    method.__signature__ = inspect.signature(getattr(_Expectation, method_name))  # type: ignore[attr-defined]
    return method


class APIResponseAssertions(_AssertionPublicMixin, _AssertionImplBase):
    pass


class LocatorAssertions(_AssertionPublicMixin, _AssertionImplBase):
    pass


class PageAssertions(_AssertionPublicMixin, _AssertionImplBase):
    pass


for _public_cls, _method_names in (
    (APIResponseAssertions, _API_RESPONSE_ASSERTION_IMPL_METHODS),
    (LocatorAssertions, _LOCATOR_ASSERTION_IMPL_METHODS),
    (PageAssertions, _PAGE_ASSERTION_IMPL_METHODS),
):
    for _method_name in _method_names:
        setattr(_public_cls, _method_name, _make_assertion_public_method(_method_name))
del _public_cls, _method_names, _method_name


class Expect:
    def __init__(self) -> None:
        self._timeout: Any = None

    def __call__(
        self,
        actual: Any,
        message: Optional[str] = None,
        *,
        timeout: Optional[_Milliseconds] = None,
    ) -> APIResponseAssertions | LocatorAssertions | PageAssertions:
        __tracebackhide__ = True
        return self._dispatch(actual, message, timeout, False)

    def soft(self, actual: Any, message: Optional[str] = None) -> APIResponseAssertions | LocatorAssertions | PageAssertions:
        __tracebackhide__ = True
        return self._dispatch(actual, message, None, True)

    def _dispatch(self, actual, message, timeout, is_soft):
        __tracebackhide__ = True
        if not isinstance(actual, (Page, Locator, APIResponse)):
            raise ValueError(f"Unsupported type: {type(actual)}")
        effective_timeout = timeout if timeout is not None else self._timeout
        if isinstance(actual, Page):
            return PageAssertions(actual, timeout=effective_timeout, message=message, is_soft=is_soft)
        if isinstance(actual, Locator):
            return LocatorAssertions(actual, timeout=effective_timeout, message=message, is_soft=is_soft)
        return APIResponseAssertions(actual, timeout=effective_timeout, message=message, is_soft=is_soft)

    def set_options(self, timeout: Any = _UNSET) -> None:
        if timeout is not _UNSET:
            self._timeout = timeout


APIResponseAssertionsImpl = _APIResponseAssertionsImpl
LocatorAssertionsImpl = _LocatorAssertionsImpl
PageAssertionsImpl = _PageAssertionsImpl
ChromiumBrowserContext = BrowserContext
expect = Expect()


__all__ = [
    "APIRequest",
    "APIRequestContext",
    "APIResponse",
    "APIResponseAssertions",
    "APIResponseAssertionsImpl",
    "BackendMarker",
    "Browser",
    "BrowserBindResult",
    "BrowserContext",
    "BrowserType",
    "CDPSession",
    "ChromiumBrowserContext",
    "ConsoleMessage",
    "Cookie",
    "DebuggerLocation",
    "DebuggerPausedDetails",
    "Dialog",
    "Download",
    "ElementHandle",
    "Error",
    "UnknownOutcomeError",
    "Expect",
    "FileChooser",
    "FilePayload",
    "FloatRect",
    "FormData",
    "Frame",
    "FrameLocator",
    "Geolocation",
    "HttpCredentials",
    "JSHandle",
    "Keyboard",
    "Locator",
    "LocatorAssertions",
    "LocatorAssertionsImpl",
    "Mouse",
    "Page",
    "PageAssertions",
    "PageAssertionsImpl",
    "PdfMargins",
    "Playwright",
    "PlaywrightContextManager",
    "Position",
    "ProxySettings",
    "Request",
    "ResourceTiming",
    "Response",
    "Route",
    "SourceLocation",
    "StorageState",
    "StorageStateCookie",
    "Touchscreen",
    "TimeoutError",
    "Video",
    "ViewportSize",
    "WebError",
    "WebErrorLocation",
    "expect",
    "sync_playwright",
    "WebSocket",
    "WebSocketRoute",
    "WebStorage",
    "WebStorageItem",
    "Worker",
    "backend_marker",
]

_bind_exports(globals())
