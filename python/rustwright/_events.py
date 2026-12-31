"""Registration and invocation for objects on the ordered connection stream."""
from __future__ import annotations

import contextvars
import inspect
from functools import partial
import sys
import threading
from contextlib import contextmanager
from dataclasses import dataclass

internal_context = set()


def listener_errors():
    import asyncio

    pytest = sys.modules.get("pytest")
    if pytest is None:
        return (Exception, asyncio.CancelledError)
    return (Exception, asyncio.CancelledError, pytest.fail.Exception, pytest.skip.Exception, pytest.xfail.Exception)


@dataclass(eq=False)
class Registration:
    original: object
    context: contextvars.Context
    once: bool
    mapper: object = None
    fired: bool = False


class Emitter:
    def __init__(self, owner, key, interest, expand, trim):
        self.owner = owner
        self.key = key
        self.interest = interest
        self.expand = expand
        self.trim = trim
        self.lock = threading.RLock()
        self.listeners = {}
        self.emitting = 0

    per_event = False

    def add(self, event, handler, once=False, *, mapper=None):
        if not self.per_event:
            self.owner.check()
        if not isinstance(event, str):
            raise TypeError("Event name must be a string")
        event = str.__str__(event)
        if not callable(handler):
            raise TypeError("Event handler must be callable")
        context = contextvars.Context()
        for var, value in contextvars.copy_context().items():
            if var not in internal_context:
                context.run(var.set, value)
        registration = Registration(handler, context, once, mapper)
        with self.lock:
            first = event not in self.listeners if self.per_event else not self.listeners
            self.listeners.setdefault(event, []).append(registration)
            if first:
                try:
                    self.owner.subscribe(self)
                except BaseException:
                    del self.listeners[event]
                    raise

    def remove(self, event, handler):
        if not self.per_event:
            self.owner.check()
        event = str.__str__(event)
        while True:
            with self.lock:
                snapshot = tuple(self.listeners.get(event, ()))
            token = next((r for r in reversed(snapshot) if r.original is handler or r.original == handler), None)
            if token is None:
                return
            with self.lock:
                if self._remove_token(event, token):
                    return

    def _remove_token(self, event, token):
        entries = self.listeners.get(event, ())
        if token not in entries:
            return False
        if not self.emitting and len(self.listeners) == len(entries) == 1:
            self.interest(False)
        entries.remove(token)
        if not entries:
            del self.listeners[event]
            if self.per_event and self.listeners:
                self.interest(True)
        return True

    @contextmanager
    def emission(self):
        with self.lock:
            self.emitting += 1
        try:
            yield
        finally:
            with self.lock:
                self.emitting -= 1
                if not self.emitting and not self.listeners:
                    self.interest(False)

    def sync_units(self, kind, payload):
        with self.emission():
            yield from self.units(kind, payload)

    def units(self, kind, payload):
        """expand must not wait or call Rustwright while the iterator is shared."""
        # Suspend the iterator before invoking user code. A new deliverer can
        # continue with this snapshot, then take the next emission's snapshot.
        for event, value in self.expand(kind, payload):
            with self.lock:
                snapshot = tuple(self.listeners.get(event, ()))
            for registration in snapshot:
                if registration.once:
                    with self.lock:
                        if registration.fired:
                            continue
                        registration.fired = True
                        self._remove_token(event, registration)
                yield partial(self._invoke, registration, value)

    def _invoke(self, registration, value):
        fn = registration.original
        context = registration.context.copy()
        result = context.run(fn, *self.trim(fn, (value,)))
        if inspect.isawaitable(result):
            context.run(self.owner.schedule, result)
            return True
        return False
