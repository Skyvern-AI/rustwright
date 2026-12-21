#!/usr/bin/env python3
"""Start one Chrome and a local relay that records when browser commands are in flight."""

from __future__ import annotations

import asyncio
import contextlib
import json
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import websockets


def union_seconds(intervals: list[tuple[float, float]]) -> float:
    total, end = 0.0, float("-inf")
    for start, stop in sorted(intervals):
        if stop <= end:
            continue
        total += stop - max(start, end)
        end = stop
    return total


class BrowserTap:
    """Context manager: ``address`` is a WebSocket URL; ``report()`` is valid after exit."""

    def __init__(self, executable: str, one_way_delay_s: float = 0.0) -> None:
        self.executable = executable
        self.one_way_delay_s = one_way_delay_s
        self.address = ""
        self.pending: dict[tuple[str, int], float] = {}
        self.intervals: list[tuple[float, float]] = []
        self.commands = 0
        self.first = self.last = 0.0

    def __enter__(self) -> BrowserTap:
        self.profile = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.chrome = subprocess.Popen(
            [self.executable, "--headless", "--no-sandbox", "--remote-debugging-port=0",
             "--no-first-run", "--no-default-browser-check", "--use-mock-keychain",
             "--password-store=basic", f"--user-data-dir={self.profile.name}", "about:blank"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        port_file = Path(self.profile.name) / "DevToolsActivePort"
        deadline = time.monotonic() + 30
        while not (port_file.is_file() and len(port_file.read_text().split()) == 2):
            if time.monotonic() > deadline or self.chrome.poll() is not None:
                raise RuntimeError("Chrome did not open its debugging port")
            time.sleep(0.02)
        port, path = port_file.read_text().split()
        self.upstream = f"ws://127.0.0.1:{port}{path}"
        self.ready = threading.Event()
        self.thread = threading.Thread(target=lambda: asyncio.run(self._serve()), daemon=True)
        self.thread.start()
        if not self.ready.wait(10):
            raise RuntimeError("relay did not start")
        return self

    async def _serve(self) -> None:
        self.loop = asyncio.get_running_loop()
        self.stop = asyncio.Event()
        options = {"max_size": None, "compression": None, "ping_interval": None}

        async def handle(client) -> None:
            async with websockets.connect(self.upstream, **options) as browser:
                async def forward(queue: asyncio.Queue, target) -> None:
                    # Messages keep their order and overlap in flight, as on a real network.
                    while True:
                        due, message = await queue.get()
                        wait = due - time.perf_counter()
                        if wait > 0:
                            await asyncio.sleep(wait)
                        await target.send(message)

                async def deliver(queue: asyncio.Queue, target, message) -> None:
                    if self.one_way_delay_s:
                        queue.put_nowait((time.perf_counter() + self.one_way_delay_s, message))
                    else:
                        await target.send(message)

                upstream_queue: asyncio.Queue = asyncio.Queue()
                downstream_queue: asyncio.Queue = asyncio.Queue()

                async def to_browser() -> None:
                    async for message in client:
                        now = time.perf_counter()
                        payload = json.loads(message)
                        self.first = self.first or now
                        self.last = now
                        if "id" in payload:
                            self.commands += 1
                            self.pending[(payload.get("sessionId", ""), payload["id"])] = now
                        await deliver(upstream_queue, browser, message)

                async def to_client() -> None:
                    async for message in browser:
                        now = time.perf_counter()
                        payload = json.loads(message)
                        self.last = now
                        if "id" in payload:
                            key = (payload.get("sessionId", ""), payload["id"])
                            started = self.pending.pop(key, None)
                            if started is not None:
                                self.intervals.append((started, now))
                        await deliver(downstream_queue, client, message)

                tasks = [asyncio.create_task(to_browser()), asyncio.create_task(to_client())]
                forwards = [asyncio.create_task(forward(upstream_queue, browser)),
                            asyncio.create_task(forward(downstream_queue, client))]
                await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
                for task in [*tasks, *forwards]:
                    task.cancel()
                    with contextlib.suppress(Exception, asyncio.CancelledError):
                        await task

        async with websockets.serve(handle, "127.0.0.1", 0, **options) as server:
            port = server.sockets[0].getsockname()[1]
            self.address = f"ws://127.0.0.1:{port}/"
            self.ready.set()
            await self.stop.wait()

    def __exit__(self, *_: object) -> None:
        self.loop.call_soon_threadsafe(self.stop.set)
        self.thread.join(timeout=10)
        self.chrome.terminate()
        try:
            self.chrome.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.chrome.kill()
        self.profile.cleanup()

    def report(self) -> dict[str, float]:
        return {
            "browser_ms": union_seconds(self.intervals) * 1000,
            "span_ms": (self.last - self.first) * 1000,
            "commands": self.commands,
            "unanswered": len(self.pending),
        }
