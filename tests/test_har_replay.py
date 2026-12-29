from __future__ import annotations

import base64
import json
import zipfile
from pathlib import Path
from typing import Any, Optional

import pytest

from rustwright.sync_api import Request, _make_har_route_handler

URL = "https://example.test/graphql"


class FakeRoute:
    def __init__(self) -> None:
        self.calls: list[tuple[str, Any]] = []

    def fulfill(self, **kwargs: Any) -> None:
        self.calls.append(("fulfill", kwargs))

    def continue_(self) -> None:
        self.calls.append(("continue", None))

    def abort(self, error_code: str = "failed") -> None:
        self.calls.append(("abort", error_code))


def _entry(
    body: str,
    *,
    method: str = "POST",
    url: str = URL,
    post_data: Optional[dict[str, Any]] = None,
    headers: Optional[list[dict[str, str]]] = None,
) -> dict[str, Any]:
    request: dict[str, Any] = {"method": method, "url": url, "headers": headers or []}
    if post_data is not None:
        request["postData"] = post_data
    return {
        "request": request,
        "response": {
            "status": 200,
            "headers": [{"name": "Content-Type", "value": "text/plain"}],
            "content": {"mimeType": "text/plain", "text": body},
        },
    }


def _write_har(path: Path, entries: list[dict[str, Any]]) -> Path:
    path.write_text(json.dumps({"log": {"version": "1.2", "entries": entries}}), encoding="utf-8")
    return path


def _request(
    body: Optional[bytes] = None,
    *,
    method: str = "POST",
    url: str = URL,
    headers: Optional[dict[str, str]] = None,
) -> Request:
    request = Request(url=url, method=method, headers=headers or {}, post_data=body)  # type: ignore[arg-type]
    assert request.post_data_buffer == body
    return request


def _serve(handler: Any, request: Request) -> tuple[str, Any]:
    route = FakeRoute()
    handler(route, request)
    assert len(route.calls) == 1
    kind, value = route.calls[0]
    if kind == "fulfill":
        return kind, value["body"]
    return kind, value


def test_posts_to_one_url_are_told_apart_by_text_body(tmp_path: Path) -> None:
    har = _write_har(
        tmp_path / "a.har",
        [
            _entry("first", post_data={"mimeType": "application/json", "text": '{"q":1}'}),
            _entry("second", post_data={"mimeType": "application/json", "text": '{"q":2}'}),
        ],
    )
    handler = _make_har_route_handler(har)
    assert _serve(handler, _request(b'{"q":1}')) == ("fulfill", b"first")
    assert _serve(handler, _request(b'{"q":2}')) == ("fulfill", b"second")


def test_posts_are_told_apart_by_base64_body(tmp_path: Path) -> None:
    raw1, raw2 = b"\x00\xffone", b"\x00\xfftwo"
    har = _write_har(
        tmp_path / "a.har",
        [
            _entry("first", post_data={"text": base64.b64encode(raw1).decode(), "encoding": "base64"}),
            _entry("second", post_data={"text": base64.b64encode(raw2).decode(), "encoding": "base64"}),
        ],
    )
    handler = _make_har_route_handler(har)
    assert _serve(handler, _request(raw1)) == ("fulfill", b"first")
    assert _serve(handler, _request(raw2)) == ("fulfill", b"second")


def test_posts_are_told_apart_by_attached_body_in_zip(tmp_path: Path) -> None:
    har_text = json.dumps(
        {
            "log": {
                "entries": [
                    _entry("first", post_data={"mimeType": "application/json", "_file": "req1.json"}),
                    _entry("second", post_data={"mimeType": "application/json", "_file": "req2.json"}),
                ]
            }
        }
    )
    archive = tmp_path / "a.zip"
    with zipfile.ZipFile(archive, "w") as zf:
        zf.writestr("har.har", har_text)
        zf.writestr("req1.json", '{"q":1}')
        zf.writestr("req2.json", '{"q":2}')
    handler = _make_har_route_handler(archive)
    assert _serve(handler, _request(b'{"q":2}')) == ("fulfill", b"second")
    assert _serve(handler, _request(b'{"q":1}')) == ("fulfill", b"first")


def test_posts_are_told_apart_by_attached_body_beside_har_file(tmp_path: Path) -> None:
    har = _write_har(
        tmp_path / "a.har",
        [
            _entry("first", post_data={"_file": "req1.bin"}),
            _entry("second", post_data={"_file": "req2.bin"}),
        ],
    )
    (tmp_path / "req1.bin").write_bytes(b"one")
    (tmp_path / "req2.bin").write_bytes(b"two")
    handler = _make_har_route_handler(har)
    assert _serve(handler, _request(b"two")) == ("fulfill", b"second")
    assert _serve(handler, _request(b"one")) == ("fulfill", b"first")


def test_unrecorded_post_body_is_not_found(tmp_path: Path) -> None:
    har = _write_har(tmp_path / "a.har", [_entry("first", post_data={"text": "a"})])
    assert _serve(_make_har_route_handler(har), _request(b"b")) == ("abort", "failed")
    assert _serve(_make_har_route_handler(har, not_found="fallback"), _request(b"b")) == ("continue", None)


def test_recording_without_body_matches_any_post_body(tmp_path: Path) -> None:
    har = _write_har(
        tmp_path / "a.har",
        [_entry("bodied", post_data={"text": "a"}), _entry("bodyless")],
    )
    handler = _make_har_route_handler(har)
    assert _serve(handler, _request(b"zzz")) == ("fulfill", b"bodyless")
    assert _serve(handler, _request(b"a")) == ("fulfill", b"bodied")


def test_multipart_bodies_match_across_boundaries(tmp_path: Path) -> None:
    def body(boundary: str, value: str) -> str:
        return (
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"f\"\r\n\r\n{value}\r\n--{boundary}--\r\n"
        )

    def ct(boundary: str) -> str:
        return f"multipart/form-data; boundary={boundary}"

    har = _write_har(
        tmp_path / "a.har",
        [
            _entry(
                "one",
                post_data={"mimeType": ct("rec1"), "text": body("rec1", "1")},
                headers=[{"name": "Content-Type", "value": ct("rec1")}],
            ),
            _entry(
                "two",
                post_data={"mimeType": ct("rec2"), "text": body("rec2", "2")},
                headers=[{"name": "Content-Type", "value": ct("rec2")}],
            ),
        ],
    )
    handler = _make_har_route_handler(har)
    request = _request(body("live", "2").encode(), headers={"Content-Type": ct("live")})
    assert _serve(handler, request) == ("fulfill", b"two")
    request = _request(body("live", "3").encode(), headers={"Content-Type": ct("live")})
    assert _serve(handler, request) == ("abort", "failed")


def test_most_matching_request_headers_wins_and_first_on_tie(tmp_path: Path) -> None:
    get = "https://example.test/data"
    har = _write_har(
        tmp_path / "a.har",
        [
            _entry("html", method="GET", url=get, headers=[{"name": "Accept", "value": "text/html"}]),
            _entry(
                "json",
                method="GET",
                url=get,
                headers=[{"name": "accept", "value": "application/json"}, {"name": "X-A", "value": "1"}],
            ),
            _entry("json-dup", method="GET", url=get, headers=[{"name": "Accept", "value": "application/json"}]),
        ],
    )
    handler = _make_har_route_handler(har)
    assert _serve(handler, _request(method="GET", url=get, headers={"Accept": "text/html"})) == ("fulfill", b"html")
    assert _serve(
        handler, _request(method="GET", url=get, headers={"ACCEPT": "application/json"})
    ) == ("fulfill", b"json")
    assert _serve(handler, _request(method="GET", url=get, headers={"Accept": "TEXT/HTML"})) == ("fulfill", b"html")
    assert _serve(handler, _request(method="GET", url=get)) == ("fulfill", b"html")


@pytest.mark.parametrize("as_zip", [False, True])
def test_single_entry_per_request_replays_without_rereading(tmp_path: Path, as_zip: bool) -> None:
    entries = [
        _entry("page", method="GET", url="https://example.test/"),
        _entry("posted", url="https://example.test/api", post_data={"text": "x"}),
    ]
    if as_zip:
        har: Path = tmp_path / "a.zip"
        with zipfile.ZipFile(har, "w") as zf:
            zf.writestr("har.har", json.dumps({"log": {"entries": entries}}))
    else:
        har = _write_har(tmp_path / "a.har", entries)
    handler = _make_har_route_handler(har)
    har.unlink()
    for _ in range(3):
        assert _serve(handler, _request(method="GET", url="https://example.test/")) == ("fulfill", b"page")
        assert _serve(handler, _request(b"x", url="https://example.test/api")) == ("fulfill", b"posted")
        assert _serve(handler, _request(method="GET", url="https://example.test/missing")) == ("abort", "failed")
