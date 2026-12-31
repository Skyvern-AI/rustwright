#!/usr/bin/env python3
from __future__ import annotations

import inspect
import sys


REQUIRED_PAGE_METHODS = {
    "aria_snapshot",
    "dispatch_mouse_events",
    "dispatch_mouse_click_sequence",
    "web_storage",
}

REQUIRED_WAIT_FOR_SELECTOR_PARAMETERS = [
    "self",
    "selector",
    "strict",
    "state",
    "timeout_ms",
    "frame",
]


def main() -> int:
    try:
        from rustwright import _rustwright
    except Exception as exc:
        print(f"Could not import rustwright._rustwright: {exc}", file=sys.stderr)
        return 1

    missing = sorted(name for name in REQUIRED_PAGE_METHODS if not hasattr(_rustwright.Page, name))
    if missing:
        print(
            "rustwright native extension is stale; missing Page methods: "
            + ", ".join(missing)
            + ". Rebuild the Docker image or reinstall the Rust extension.",
            file=sys.stderr,
        )
        return 1

    try:
        parameters = list(inspect.signature(_rustwright.Page.wait_for_selector).parameters)
        page = _rustwright.Page
        for name in ("_INDEXED_DB_SNAPSHOT", "_INDEXED_DB_RESTORE"):
            getattr(_rustwright, name)
        # Check the order of positional arguments as well as their number.
        for call, expected in (
            (_rustwright._selector_register, "name script content_script"),
            (page.set_locator_handler_interest, "self enabled"),
            (page.fill_actionable_async, "self selector strict value timeout_ms on_poll"),
            (page.dispatch_mouse_events, "self events_json timeout_ms"),
            (page.dispatch_mouse_click_sequence,
             "self target_x target_y step_count button click_count delay_ms modifiers timeout_ms"),
            (_rustwright.Browser.on_disconnect, "self callback"),
            (_rustwright._proxy_parts, "server target bypass"),
            (_rustwright._CookieJar.storage_state, "self indexed_db opfs"),
        ):
            signature = inspect.signature(call)
            if list(signature.parameters) != expected.split():
                raise ValueError(f"{call.__qualname__} has signature {signature}, expected {expected}")
        inspect.signature(_rustwright._proxy_parts).bind("server")
        inspect.signature(page.element_handle_query_selector).bind(None, None, "*", True, main_world=True)
        inspect.signature(page.response_body).bind(None, "id", 0, cancel=None, one_attempt=True)
        for suffix in ("", "_async"):
            inspect.signature(getattr(page, "expect_locator" + suffix)).bind(
                None, None, None, False, 0, frame=None, frame_id=None, cancel=None)
            inspect.signature(getattr(page, "expect_page" + suffix)).bind(None, None, False, 0, cancel=None)
    except (AttributeError, TypeError, ValueError) as exc:
        print(f"Native extension is stale: {exc}. Rebuild the extension.", file=sys.stderr)
        return 1

    if not {"cancel", "asynchronous"}.issubset(inspect.signature(_rustwright.Page.aria_snapshot).parameters):
        print("Native Page.aria_snapshot lacks cancellation support. Rebuild the extension.", file=sys.stderr)
        return 1

    if parameters != REQUIRED_WAIT_FOR_SELECTOR_PARAMETERS:
        print(
            "rustwright native extension is stale; Page.wait_for_selector signature is "
            f"{parameters}, expected {REQUIRED_WAIT_FOR_SELECTOR_PARAMETERS}. "
            "Rebuild the Docker image or reinstall the Rust extension.",
            file=sys.stderr,
        )
        return 1

    print("rustwright native extension ABI check passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
