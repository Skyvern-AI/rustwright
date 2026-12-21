#!/usr/bin/env python3
"""Keep one browser open and repeat the form-fill job on request (one line in, one JSON line out)."""

from __future__ import annotations

import importlib.metadata
import json
import os
import sys
import tempfile
import time
from pathlib import Path

SUITE_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SUITE_DIR))

import fill_form as ff  # noqa: E402


def run_job(browser, config, config_path: Path, url: str, shots: Path) -> dict[str, float]:
    started = time.perf_counter()
    context = browser.new_context(viewport={"width": 400, "height": 600}, service_workers="block")
    ff.install_network_guard(context)
    context.add_init_script(ff.INIT_SUBMIT_GUARD_JS)
    page = context.new_page()
    opened = time.perf_counter()
    page.goto(url, wait_until="domcontentloaded", timeout=120_000)
    page.wait_for_selector(config["ready_selector"], timeout=120_000)
    context.set_offline(True)
    loaded = time.perf_counter()
    submit_count = page.evaluate(ff.DISABLE_SUBMIT_CONTROLS_JS, config["submit_selector"])
    for index, field in enumerate(config["fields"], start=1):
        visual = ff.visual_locator(page, field)
        visual.scroll_into_view_if_needed()
        visual.evaluate(ff.HIGHLIGHT_JS)
        ff.perform_action(page, field, config_path.parent)
        page.screenshot(path=str(shots / f"{index:03d}.png"))
        visual.evaluate(ff.RESTORE_HIGHLIGHT_JS)
    filled = time.perf_counter()
    guard = page.evaluate(ff.READ_SUBMIT_GUARD_JS, config["submit_selector"])
    if not guard["installed"] or guard["attempted"] or guard["guardedCount"] != submit_count:
        raise AssertionError(f"unsafe submit guard: {guard!r}")
    context.close()
    ended = time.perf_counter()
    return {
        "total_ms": (ended - started) * 1000,
        "open_ms": (opened - started) * 1000,
        "navigation_ms": (loaded - opened) * 1000,
        "fill_ms": (filled - loaded) * 1000,
        "close_ms": (ended - filled) * 1000,
        "fields": len(config["fields"]),
    }


def main() -> None:
    backend = os.environ["BACKEND"]
    if backend == "rustwright":
        from rustwright.sync_api import sync_playwright
    else:
        from playwright.sync_api import sync_playwright
    config_path = Path(os.environ["BENCH_FIELD_CONFIG"]).resolve()
    config = ff.load_config(config_path)
    url = os.environ["BENCH_JOB_URL"]
    with tempfile.TemporaryDirectory() as shots, sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            headless=True, executable_path=os.environ["BENCH_CHROMIUM_EXECUTABLE"]
        )
        hello = {
            "backend": backend,
            "package_version": importlib.metadata.version(backend),
            "browser_version": browser.version,
        }
        print(json.dumps(hello), flush=True)
        for line in sys.stdin:
            if line.strip() == "stop":
                break
            try:
                reply = {"ok": True, **run_job(browser, config, config_path, url, Path(shots))}
            except Exception as error:
                reply = {"ok": False, "error": f"{type(error).__name__}: {error}"[:600]}
            print(json.dumps(reply), flush=True)
        browser.close()


if __name__ == "__main__":
    main()
