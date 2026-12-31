#!/usr/bin/env python3
from __future__ import annotations

import inspect
import sys


REQUIRED_PAGE_METHODS = {
    "aria_snapshot",
    "take_auth",
    "remove_init_script",
    "frame_element",
    "node_frame",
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
    "cancel",
    "return_handle",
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
            (page.add_locator_handler, "self selector callback asynchronous no_wait_after times"),
            (page.remove_locator_handler, "self selector"),
            (page.locator_reader, "self"),
            (page.set_close_reason, "self reason"),
            (page.action_checkpoint, "self timeout_ms cancel"),
            (page.screenshot, "self options_json viewport has_touch cancel"),
            (page.screenshot_async, "self options_json viewport has_touch"),
            (page.action, "self selector strict method options frame handle cancel"),
            (page.action_async, "self selector strict method options frame handle"),
            (page.fill_actionable_async, "self selector strict value timeout_ms"),
            (page.locator_fill_actionable, "self selector strict value forced action timeout_ms cancel frame"),
            (page.aria_snapshot, "self selector boxes depth ai timeout_ms json frame cancel asynchronous"),
            (page.wait_for_selector_async, "self selector strict state timeout_ms return_handle"),
            (page.node_frame, "self object_id content timeout_ms session_id owner_id"),
            (page.frame_element, "self frame_id timeout_ms"),
            (page.add_binding, "self name timeout_ms defer"),
            (page.element_handle_wait_for_visibility, "self handle visible timeout_ms cancel"),
            (page.dispatch_mouse_events, "self events_json timeout_ms"),
            (page.dispatch_mouse_click_sequence,
             "self target_x target_y step_count button click_count delay_ms modifiers timeout_ms"),
            (_rustwright.Browser.on_disconnect, "self callback"),
            (_rustwright.Browser.start_har, "self options context page regex"),
            (_rustwright._HarReplay.lookup, "self url method headers post read"),
            (_rustwright._proxy_parts, "server"),
            (_rustwright._RequestContext.validate_client_certificate, "cert key"),
            (_rustwright._RequestContext.fetch,
             "self method url query headers body timeout_ms fail insecure redirects retries asynchronous page"),
            (_rustwright._CookieJar.storage_state, "self indexed_db opfs"),
        ):
            signature = inspect.signature(call)
            if list(signature.parameters) != expected.split():
                raise ValueError(f"{call.__qualname__} has signature {signature}, expected {expected}")
        inspect.signature(page.locator_fill_actionable).bind(None, "*", True, "", False, "fill", 0, None, frame=None)
        inspect.signature(page.wait_for_selector).bind(
            None, "*", True, "visible", 0, frame=None, cancel=None, return_handle=True
        )
        inspect.signature(page.aria_snapshot).bind(
            None, "*", False, None, False, 0, False, frame=None, cancel=None, asynchronous=True
        )
        inspect.signature(page.evaluate_value).bind(None, "", "", "", timeout_ms=0, cancel=None)
        inspect.signature(page.response_body).bind(None, "id", 0, cancel=None)
        for suffix in ("", "_async"):
            inspect.signature(getattr(page, "expect_locator" + suffix)).bind(
                None, None, None, False, 0, frame=None, cancel=None)
            inspect.signature(getattr(page, "expect_page" + suffix)).bind(None, None, False, 0, cancel=None)
    except (AttributeError, TypeError, ValueError) as exc:
        print(f"Native extension is stale: {exc}. Rebuild the extension.", file=sys.stderr)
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
