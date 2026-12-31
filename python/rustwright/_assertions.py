"""Failure rendering and the per-test collector shared by both APIs."""

from __future__ import annotations

import re
from contextlib import contextmanager
from typing import Iterator

_errors: list[AssertionError] | None = None


@contextmanager
def _soft_scope() -> Iterator[list[AssertionError]]:
    global _errors
    if _errors is not None:
        raise AssertionError("nested soft assertion scopes are not supported")
    errors: list[AssertionError] = []
    _errors = errors
    try:
        yield errors
    finally:
        _errors = None


def _record_soft_or_raise(error: AssertionError, is_soft: bool) -> None:
    __tracebackhide__ = True
    if not is_soft:
        raise error
    if _errors is None:
        raise RuntimeError(
            "expect.soft(...) requires pytest-playwright>=0.7.3 "
            "(or pytest-playwright-asyncio>=0.7.3). Upgrade the plugin, "
            "or use a regular expect(...) assertion."
        )
    _errors.append(error)


# Most headings use the public method name. These keep Playwright's spelling.
_PREDICATES = {
    "to_have_css": "to have CSS",
    "to_have_id": "to have ID",
    "to_have_js_property": "to have JS Property",
    "to_have_role": "to have accessible role",
    "to_have_value": "to have Value",
    "to_have_values": "to have Values",
    "to_match_aria_snapshot": "to match Aria snapshot",
}


def _heading(method, matcher, page):
    kind = matcher["kind"]
    if kind == "title":
        return "Page title expected to be"
    if kind == "url":
        return "Page URL expected to be"
    subject = "Page" if page else "Locator"
    if method.startswith("to_be_") and kind != "viewport":
        state = kind
        if kind == "checked":
            if matcher["indeterminate"]:
                state = "indeterminate"
            elif matcher["checked"] is False:
                state = "unchecked"
        predicate = f"to be {state}"
    elif method == "to_contain_class" and isinstance(matcher["expected"], list):
        predicate = "to contain class names"
    else:
        predicate = _PREDICATES.get(method, method.replace("_", " "))
    return f"{subject} expected {predicate}"


def _strict_message(locator, result):
    count = result["count"]
    lines = [f"strict mode violation: {locator._render()} resolved to {count} elements:"]
    lines.extend(f"    {i}) {node}" for i, node in enumerate(result["previews"], 1))
    if count > 10:
        lines.append("    ...")
    return "\n".join(lines) + "\n"


def _snapshot_section(text):
    if not text:
        return ""
    if len(text) > 20_000:
        end = text.rfind("\n", 0, 20_001)
        keep = text[:end + 1]
        omitted = text.count("\n", end + 1) + int(not text.endswith("\n"))
        text = f"{keep}... ({omitted} more lines)"
    return f"\nAria snapshot:\n{text}"


def _call_log(lines):
    return "\nCall log:\n" + "\n".join(lines) + "\n" if lines and any(lines) else ""


def assertion_error(method, matcher, expected, actual, result, locator, page, custom, negated):
    __tracebackhide__ = True
    if matcher["kind"] in ("accessible", "role"):
        expected = None
    if custom:
        heading = custom
        if expected is not None:
            heading += f"\nExpected value: '{expected or '<None>'}'"
    else:
        heading = _heading(method, matcher, locator is None)
        if negated:
            heading = heading.replace("expected to", "expected not to")
        if expected is not None:
            heading += f" '{expected}'"

    problem = result.get("message")
    if result.get("strict") and not problem:
        problem = _strict_message(locator, result)
    reason = result.get("reason")
    log = result.get("log", "")
    if result.get("closed"):
        context = page.context
        detail = page._closed_reason or getattr(context, "_closed_reason", None) or getattr(
            getattr(context, "browser", None), "_closed_reason", None
        )
        if detail:
            reason += f": {detail}"
            log += f": {detail}"
        if "count" in result:
            reason = None
    problem = reason or problem
    error = f"\nError: {problem.removeprefix('Error: ')}" if problem else ""
    calls = f"{log}\n" if log else ""
    snapshot = _snapshot_section(result.get("aria_snapshot"))
    return AssertionError(f"{heading}\nActual value: {actual}{error} {calls}{snapshot}")


_TEXT = re.compile(
    r"(?:text/.*|image/svg(?:\+xml)?|application/(?:json|(?:x-)?javascript|xml.*|ecmascript|"
    r"graphql|x-www-form-urlencoded|.*\+(?:json|xml)))(?:;\s*charset=.*)?"
)


def response_error(response, custom, negated):
    __tracebackhide__ = True
    qualifier = "not " if negated else ""
    heading = custom or f"Response status expected {qualifier}to be within [200..299] range, was '{response.status}'"
    message = heading + _call_log(response._fetch_log)
    if _TEXT.fullmatch(response.headers.get("content-type", "")):
        # Four bytes cover any UTF-8 character. Slice after decoding to count characters.
        text = response.body()[:4000].decode("utf-8", errors="replace")[:1000]
        message += f"\n Response Text:\n{text}"
    return AssertionError(message)
