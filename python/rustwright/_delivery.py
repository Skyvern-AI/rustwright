"""One thread starts handlers in wire order. At its first wait it hands off
delivery permanently. A resumed handler can run alongside the new deliverer.
Application waits outside Rustwright cannot hand over automatically.
"""
from __future__ import annotations

import contextvars
import threading
import weakref
from collections import deque

from ._events import listener_errors

_creation = threading.Lock()
_current = threading.local()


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
        if delivery.loop is not loop:
            raise RuntimeError("Connection already belongs to another event loop")
        return delivery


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
            self.objects.clear()
        if port is not None:
            port.stop()

    def record(self, error):
        trace = BaseException.__traceback__.__get__(error)
        with self.condition:
            owner = self.owner()
            if not self.closed and owner is not None:
                owner._delivery_error = BaseException.with_traceback(error, None)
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

    def start(self):
        coro = self.read()
        try:
            self.reader = contextvars.Context().run(self.loop.create_task, coro)
        except BaseException:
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

    async def deliver(self, kind, key, data, done):
        if done is not None:
            if done.release():
                await self.reactions()
            return
        emitter = self.lookup(kind, key)
        if emitter is not None:
            turn = False
            with emitter.emission():
                try:
                    for invoke in emitter.units(kind, data):
                        turn |= invoke()
                except listener_errors() as exc:
                    self.record(exc)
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
        kind, key, data, done = self.ready.popleft()
        if done is not None:
            done.release()
        elif (emitter := self.lookup(kind, key)) is not None:
            self.units = emitter.sync_units(kind, data)
        return True

    def schedule(self, result):
        import asyncio
        hand_over()

        async def run():
            await result

        asyncio.run(run())
