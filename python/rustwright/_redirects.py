"""Load urllib's redirect base class only when a request needs a redirect limit."""

from __future__ import annotations

from typing import Any

from . import sync_api

HTTPRedirectHandler = sync_api.url_request.HTTPRedirectHandler


class _NoRedirectHandler(HTTPRedirectHandler):
    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
        return None


class _LimitedRedirectHandler(HTTPRedirectHandler):
    def __init__(self, max_redirects: int):
        super().__init__()
        self._max_redirects = max_redirects
        self._redirects = 0

    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> Any:
        if self._redirects >= self._max_redirects:
            raise sync_api._MaxRedirectsExceeded()
        self._redirects += 1
        return super().redirect_request(req, fp, code, msg, headers, newurl)
