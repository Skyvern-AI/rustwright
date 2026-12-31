"""Prepare the agent's opt-in reference markers for the utility world."""

import json
from typing import List, Optional

from rustwright import _rustwright


REF_HOOK = "snapshotOptions.track(node, row)"


def assert_hook_unique(helper: Optional[str] = None) -> None:
    """Fail loudly when the shared reader's ref hook has drifted."""

    source = _rustwright._ARIA_SNAPSHOT if helper is None else helper
    occurrences = source.count(REF_HOOK)
    if occurrences != 1:
        raise RuntimeError(
            "Canonical accessibility snapshot ref hook drifted: "
            "expected exactly one occurrence, found %d" % occurrences
        )


def build_fingerprint_expression(mask_password_values: bool = True, *, marker: Optional[str] = None) -> str:
    """Read a masked fingerprint in the same isolated world as the snapshot."""

    options = json.dumps({
        "maskPasswordValues": mask_password_values, "remaining": 5000, "fingerprint": True, "marker": marker, "maxChars": 200000,
    })
    return f"if (matches.length !== 1) return null;\nreturn ariaSnapshot(el, false, false, ({_rustwright._ARIA_AGENT})({options}, el));"


def build_restore_expression(attr: str, session: str, dirty: bool) -> str:
    options = json.dumps({
        "maskPasswordValues": True, "remaining": 5000, "maxChars": 200000,
        "restoreAll": {"attr": attr, "session": session, "dirty": dirty},
    })
    return f"return ariaSnapshot(el, false, false, ({_rustwright._ARIA_AGENT})({options}, el));"


def _require_int(name: str, value: int, minimum: int) -> None:
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        raise ValueError("%s must be an integer greater than or equal to %d" % (name, minimum))


def build_tagging_expression(
    *,
    attr: str,
    generation: str,
    start_at: int,
    max_refs: int,
    max_chars: int,
    mask_password_values: bool,
    max_depth: int = 8,
    keep: Optional[List[str]] = None,
) -> str:
    """Build an arrow-function expression that snapshots and tags one document."""

    if not isinstance(attr, str) or not attr:
        raise ValueError("attr must be a non-empty string")
    if not isinstance(generation, str) or not generation:
        raise ValueError("generation must be a non-empty string")
    if not isinstance(mask_password_values, bool):
        raise ValueError("mask_password_values must be a boolean")
    _require_int("start_at", start_at, 0)
    _require_int("max_refs", max_refs, 1)
    _require_int("max_chars", max_chars, 1)
    _require_int("max_depth", max_depth, 0)

    assert_hook_unique()
    args = {
        "attr": attr,
        "generation": generation,
        "startAt": start_at,
        "maxRefs": max_refs,
        "maxChars": max_chars,
        "maskPasswordValues": mask_password_values,
        "maxDepth": max_depth,
        "keep": keep,
    }
    return f"({_rustwright._ARIA_AGENT})({json.dumps(args)})"
