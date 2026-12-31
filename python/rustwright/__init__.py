"""Rust-backed browser automation with a Playwright-shaped Python API."""

from importlib import import_module as _import_module
from typing import TYPE_CHECKING as _TYPE_CHECKING

from ._compat import enable_playwright_compat
from ._backend import BackendMarker, backend_marker

if _TYPE_CHECKING:
    from .async_api import async_playwright
    from .sync_api import (
        Browser,
        BrowserContext,
        BrowserType,
        ConsoleMessage,
        ElementHandle,
        Error,
        Download,
        FileChooser,
        Frame,
        FrameLocator,
        JSHandle,
        Locator,
        Page,
        Playwright,
        Response,
        TargetClosedError,
        TimeoutError,
        UnknownOutcomeError,
        Video,
        WebMCP,
        WebStorage,
        expect,
        sync_playwright,
    )

__all__ = [
    "Browser",
    "BrowserContext",
    "BrowserType",
    "BackendMarker",
    "ConsoleMessage",
    "Download",
    "ElementHandle",
    "Error",
    "FileChooser",
    "Frame",
    "FrameLocator",
    "JSHandle",
    "Locator",
    "Page",
    "Playwright",
    "Response",
    "TargetClosedError",
    "TimeoutError",
    "UnknownOutcomeError",
    "Video",
    "WebMCP",
    "WebStorage",
    "backend_marker",
    "enable_playwright_compat",
    "expect",
    "async_playwright",
    "sync_playwright",
]


_SUBMODULES = {"sync_api", "_devices"}


def _bind_exports(module_globals: dict[str, object]) -> None:
    for name in __all__:
        if name in module_globals:
            globals().setdefault(name, module_globals[name])


def __getattr__(name: str):
    if name in _SUBMODULES:
        return _import_module(f".{name}", __name__)
    if name not in __all__:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    module = ".async_api" if name == "async_playwright" else ".sync_api"
    api = _import_module(module, __name__)
    return globals().setdefault(name, getattr(api, name))


def __dir__() -> list[str]:
    return sorted(set(globals()) | set(__all__) | _SUBMODULES)
