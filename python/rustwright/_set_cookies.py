"""Parse response cookies for API requests and routed requests."""

from __future__ import annotations

import re
import time
from datetime import timezone
from email.utils import parsedate_to_datetime
from typing import Any
from urllib.parse import urlsplit

from .sync_api import _domain_matches_cookie

_MAX_EXPIRY = 253402300799  # Last second of year 9999.


def _parse_set_cookies(url: str, headers: list[str]) -> list[dict[str, Any]]:
    target = urlsplit(url)
    host = target.hostname or ""
    default_path = target.path.rpartition("/")[0] or "/"
    cookies = []
    for header in headers:
        pair, *attributes = header.split(";")
        name, separator, value = pair.strip().partition("=")
        if not separator:
            name, value = "", name
        if not name and not value:
            continue
        attrs = {}
        expires = max_age = None
        for attribute in attributes:
            key, _, raw = attribute.partition("=")
            key, raw = key.strip().lower(), raw.strip()
            if key == "max-age" and re.fullmatch(r"-?[0-9]+", raw):
                max_age = float(raw)
            elif key == "expires":
                try:
                    date = parsedate_to_datetime(raw)
                    if date.tzinfo is None:
                        date = date.replace(tzinfo=timezone.utc)
                    expires = date.timestamp()
                except (ValueError, OverflowError, OSError):
                    pass
            else:
                attrs[key] = raw
        if max_age is not None:
            expires = time.time() + max_age if max_age > 0 else 0
        domain = attrs.get("domain", "").lower()
        if "." in domain and not domain.startswith("."):
            domain = "." + domain
        if domain and not _domain_matches_cookie(domain, host):
            continue
        path = attrs.get("path", "")
        same_site = attrs.get("samesite", "").capitalize()
        cookies.append({
            "name": name.strip(),
            "value": value.strip(),
            "domain": domain or (f"[{host}]" if ":" in host else host),
            "path": path if path.startswith("/") else default_path,
            "expires": -1 if expires is None else min(_MAX_EXPIRY, max(0, expires)),
            "httpOnly": "httponly" in attrs,
            "secure": "secure" in attrs,
            "sameSite": same_site if same_site in {"None", "Strict"} else "Lax",
        })
    return cookies
