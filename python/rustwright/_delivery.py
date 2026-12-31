"""One thread starts handlers in wire order. At its first wait it hands off
delivery permanently. A resumed handler can run alongside the new deliverer.
Application waits outside Rustwright cannot hand over automatically.
"""
from __future__ import annotations

import contextvars
import inspect
import threading
import weakref
from collections import deque
from contextlib import nullcontext

from ._events import listener_errors

_creation = threading.Lock()
_current = threading.local()
_locator_stack = contextvars.ContextVar("locator_stack", default=())


class HandlerError(Exception):
    def __init__(self, error):
        self.error = error


def locator_dispatch(page):
    owner = weakref.ref(page)

    async def run(callback, uid, resume):
        import inspect
        token = _locator_stack.set((*_locator_stack.get(), uid))
        try:
            result = callback()
            if inspect.isawaitable(result):
                await result
        except BaseException as exc:
            resume(HandlerError(exc))
        else:
            resume()
        finally:
            _locator_stack.reset(token)

    def dispatch(uid, last, resume):
        page = owner()
        if page is None:
            if resume is not None:
                resume()
            return
        callbacks = page._locator_callbacks
        callback = callbacks.pop(uid, None) if last else callbacks.get(uid)
        if callback is None:
            if resume is not None:
                resume()
            return
        if resume is not None:
            return run(callback, uid, resume)
        token = _locator_stack.set((*_locator_stack.get(), uid))
        try:
            callback()
        except BaseException as exc:
            raise HandlerError(exc) from None
        finally:
            _locator_stack.reset(token)

    return dispatch


def hand_over():
    owner = getattr(_current, "delivery", None)
    return owner is None or owner.transfer()


def check_loop(loop):
    import asyncio
    if asyncio.get_running_loop() is not loop:
        raise RuntimeError("Use the connection's running asyncio loop")


def for_owner(owner, loop):
    with _creation:
        delivery = vars(owner).get("_ordered_delivery")
        if delivery is None:
            delivery = owner._ordered_delivery = SyncDelivery(owner) if loop is None else AsyncDelivery(loop, owner)
            browser_type = getattr(owner, "_browser_type", None)
            if browser_type is not None:
                vars(browser_type).setdefault("_deliveries", weakref.WeakSet()).add(delivery)
        if delivery.loop is not loop:
            raise RuntimeError("Connection already belongs to another event loop")
        return delivery


def stop_readers(browser_type):
    with _creation:
        readers = tuple(getattr(browser_type, "_deliveries", ()))
    for reader in readers:
        reader.stop()


class Delivery:
    loop = None

    def __init__(self, owner):
        self.condition = threading.Condition()
        # Keep registered objects through End without rooting the browser from an idle reader.
        owner._delivery_objects = {}
        owner._delivery_error = None
        self.owner = weakref.ref(owner)
        self.port = None
        self.closed = False

    @property
    def objects(self):
        owner = self.owner()
        return owner._delivery_objects if owner is not None else {}

    def check(self):
        if self.loop is not None:
            check_loop(self.loop)

    def before_call(self):
        self.check()
        with self.condition:
            owner = self.owner()
            if owner is None:
                return
            error, owner._delivery_error = owner._delivery_error, None
            if self.port is not None:
                self.port.check_error()
        if error is not None:
            raise error

    def subscribe(self, emitter):
        with self.condition:
            if self.closed:
                return
            port = emitter.interest(True)
            if port is False:
                return
            self.objects[emitter.key] = emitter
            if port is not None:
                self.port = port
                try:
                    self.start()
                except BaseException:
                    self.stop()
                    raise

    def units_for(self, kind, key, data, network):
        if network is not None:
            context, revision, handle = network
            source = self.lookup(kind, key) or self.lookup(kind, context)
            if source is not None:
                units = source.network_units(kind, key, context, revision, handle, data)
                if self.loop is None:
                    # A wait gives away the reader. Keep this fan-out on the original stack.
                    def emit():
                        try:
                            for invoke in units:
                                invoke()
                        finally:
                            units.close()
                    yield emit
                else:
                    yield from units
        elif (emitter := self.lookup(kind, key)) is not None:
            yield from emitter.sync_units(kind, data)

    def lookup(self, kind, key):
        with self.condition:
            return self.objects.pop(key, None) if kind == "end" else self.objects.get(key)

    def stop(self, error=None):
        with self.condition:
            if self.closed:
                return
            self.closed = True
            port, self.port = self.port, None
            self.condition.notify_all()
            owner = self.owner()
            if error is not None and owner is not None:
                owner._delivery_error = BaseException.with_traceback(error, None)
            emitters = tuple(self.objects.values())
            self.objects.clear()
        # Release native waits before touching any registration lock.
        if port is not None:
            port.stop()
        for emitter in emitters:
            if hasattr(emitter, "disconnect"):
                emitter.disconnect()

    def record(self, error):
        trace = BaseException.__traceback__.__get__(error)
        with self.condition:
            owner = self.owner()
            if not self.closed and owner is not None:
                error = BaseException.with_traceback(error, None)
                if self.port is None:
                    owner._delivery_error = error
                else:
                    if isinstance(error, (RuntimeError, ValueError)):
                        BaseException.__setattr__(error, "_rustwright_listener_error", True)
                    self.port.record_error(error)
        hand_over()
        try:
            import logging

            logging.getLogger("rustwright").error("Error occurred in event listener", exc_info=(type(error), error, trace))
        except BaseException:
            pass


class AsyncDelivery(Delivery):
    def __init__(self, loop, owner):
        super().__init__(owner)
        self.loop = loop
        self.handlers = set()

    def listen_for_locators(self, core):
        self.check()
        with self.condition:
            if self.closed:
                raise RuntimeError("Connection has closed")
            port = core.locator_reader()
            if port is not None:
                self.port = port
                try:
                    self.start()
                except BaseException:
                    self.stop()
                    raise

    def start(self):
        import asyncio
        try:
            running = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if running is not self.loop:
            self.loop.call_soon_threadsafe(self.start_on_loop, context=contextvars.Context())
        else:
            self.start_on_loop()

    def start_on_loop(self):
        with self.condition:
            if self.closed:
                return
            self.port.bind_loop()
        coro = self.read()
        try:
            self.reader = contextvars.Context().run(self.loop.create_task, coro)
        except BaseException as error:
            self.stop(error)
            coro.close()
            raise
        self.reader.add_done_callback(self.finished, context=contextvars.Context())

    def finished(self, task):
        self.reader = None
        self.stop(None if task.cancelled() else task.exception())

    def schedule(self, result):
        import asyncio
        task = asyncio.ensure_future(result, loop=self.loop)
        self.handlers.add(task)
        task.add_done_callback(self.handler_done)

    def handler_done(self, task):
        self.handlers.discard(task)
        if not task.cancelled() and (exc := task.exception()) is not None:
            if isinstance(exc, listener_errors()):
                self.record(exc)
            else:
                self.stop(exc)

    async def read(self):
        while not self.closed:
            batch = await self.port.take_async()
            if not batch:
                return
            for item in batch:
                if self.closed:
                    return
                await self.deliver(*item)
                del item
            del batch

    async def invoke_locator(self, done):
        result = done.invoke()
        if result is not None:
            await result

    async def invoke_route(self, key, item):
        emitter = self.lookup("route", key)
        if emitter is None:
            item.route()[-1].begin(False)
            return
        with emitter.route_call(item) as invoke:
            result = invoke()
            if inspect.isawaitable(result):
                await result

    async def deliver(self, kind, key, data, done, network=None):
        if kind == "route":
            self.schedule(self.invoke_route(key, done))
            await self.reactions()
            return
        if kind == "locator":
            self.schedule(self.invoke_locator(done))
            await self.reactions()
            return
        if done is not None:
            if done.release():
                await self.reactions()
            return
        if network is None:
            emitter = self.lookup(kind, key)
            if emitter is None:
                return
            scope = emitter.emission()
            units = emitter.units(kind, data)
        else:
            scope = nullcontext()
            units = self.units_for(kind, key, data, network)
        with scope:
            turn = False
            try:
                for invoke in units:
                    turn |= invoke()
            except listener_errors() as exc:
                self.record(exc)
            finally:
                units.close()
            if turn:
                await self.reactions()

    async def reactions(self):
        import asyncio
        ready = getattr(self.loop, "_ready", None)
        for _ in range(2 if ready is None else 100):
            await asyncio.sleep(0)
            if ready is not None and not ready:
                break


class SyncDelivery(Delivery):
    def __init__(self, owner):
        super().__init__(owner)
        self.ready = deque()
        self.units = iter(())
        self.spares = 0
        self.available = False

    def start(self):
        if not self.spares:
            thread = threading.Thread(target=self.run, name="rustwright-delivery", daemon=True)
            contextvars.Context().run(thread.start)
        self.available = True
        self.condition.notify()

    def transfer(self):
        with self.condition:
            if self.closed:
                return False
            try:
                self.start()
            except RuntimeError:
                return False
            self.port.enter(None)
            _current.delivery = None
            return True

    def run(self):
        try:
            while True:
                with self.condition:
                    self.spares += 1
                    try:
                        self.condition.wait_for(lambda: self.available or self.closed, 3)
                        if not self.available:
                            return
                        self.available = False
                    finally:
                        self.spares -= 1
                    _current.delivery = self
                    if self.closed:
                        return
                    self.port.enter(hand_over)
                while _current.delivery is self and not self.closed:
                    if not self.step():
                        self.stop()
                        return
        except BaseException as exc:
            self.stop(exc)
        finally:
            if self.closed and getattr(_current, "delivery", None) is self:
                self.ready.clear()
                self.units = iter(())
            _current.delivery = None

    def step(self):
        invoke = next(self.units, None)
        if self.closed:
            return False
        if invoke is not None:
            try:
                invoke()
            except listener_errors() as exc:
                if _current.delivery is self:
                    # Logging can itself wait. Discard the rest before reporting.
                    self.units.close()
                self.record(exc)
            return True
        if not self.ready:
            port = self.port
            if port is None:
                return False
            batch = port.take()
            if not batch or self.closed:
                return False
            self.ready.extend(batch)
        kind, key, data, done, network = self.ready.popleft()
        if kind == "route":
            emitter = self.lookup(kind, key)
            if emitter is None:
                done.route()[-1].begin(False)
            else:
                with emitter.route_call(done) as invoke:
                    result = invoke()
                    if inspect.isawaitable(result):
                        self.schedule(result)
        elif done is not None:
            done.release()
        else:
            self.units = self.units_for(kind, key, data, network)
        return True

    def schedule(self, result):
        import asyncio
        async def run():
            asyncio.get_running_loop().call_soon(hand_over)
            await result

        asyncio.run(run())
