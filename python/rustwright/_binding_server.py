from __future__ import annotations

import json
import os
import socket
import sys
import threading
from typing import Any, BinaryIO, Callable

try:
    # Avoid the hmac import cost when a script sets up its first WebSocket route.
    from _operator import _compare_digest as compare_digest
except ImportError:
    from hmac import compare_digest

_BAD_REQUEST = b"HTTP/1.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n"
_NOT_FOUND = b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n"
_MAX_LINE = 65536


def _close(connection: socket.socket) -> None:
    try:
        with connection:
            connection.shutdown(socket.SHUT_WR)
    except OSError:
        pass


class _BindingServer:
    """The local server of the page bindings.

    ``stop()`` wakes the accept loop with one loopback connection.
    If the connection fails, the loop exits at its next 5-second poll.
    """

    # The loop looks for the stop flag at least this often, for a stop that cannot open a connection.
    timeout = 5.0
    _stopping = False

    def __init__(self, dispatch: Callable[[dict[str, Any]], dict[str, Any]]) -> None:
        self.dispatch = dispatch
        self.socket = socket.socket()
        try:
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            self.socket.bind(("127.0.0.1", 0))
            self.socket.listen(16)
            self.server_address = self.socket.getsockname()
            path = f"/{os.urandom(32).hex()}/binding"
            self._path = path.encode("ascii")
            self.endpoint = f"http://127.0.0.1:{self.server_address[1]}{path}"
            # Do not use the value of socket.setdefaulttimeout().
            self.socket.settimeout(self.timeout)
            self._accept_thread = threading.Thread(
                target=self._accept_loop, daemon=True, name="rustwright-binding-server"
            )
            self._accept_thread.start()
        except BaseException:
            if hasattr(self, "_accept_thread"):
                # Closing the listener alone may leave accept() waiting for its timeout.
                self.stop()
            else:
                self._stopping = True
                self.socket.close()
            raise

    def _accept_loop(self) -> None:
        while not self._stopping:
            try:
                connection, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError:
                if self._stopping or self.socket.fileno() == -1:
                    return
                continue
            if self._stopping:
                _close(connection)
                return
            try:
                threading.Thread(target=self._handle, args=(connection,), daemon=True).start()
            except RuntimeError:
                _close(connection)

    def stop(self) -> None:
        if self._stopping:
            return
        self._stopping = True
        try:
            if sys.is_finalizing():
                return
            # Connect directly to the numeric address to avoid a name lookup and codec import.
            wake = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            try:
                wake.settimeout(0.2)
                wake.connect(self.server_address)
            finally:
                wake.close()
            self._accept_thread.join()
        except Exception:
            # A failed wake or join must not interrupt page cleanup.
            pass
        finally:
            try:
                self.socket.close()
            except OSError:
                pass

    def _handle(self, connection: socket.socket) -> None:
        try:
            with connection.makefile("rb") as reader:
                connection.sendall(self._response(reader))
        except OSError:
            pass
        finally:
            _close(connection)

    def _response(self, reader: BinaryIO) -> bytes:
        line = reader.readline(_MAX_LINE + 1)
        if len(line) > _MAX_LINE:
            return _BAD_REQUEST
        if not line.endswith(b"\n"):
            return b""
        parts = line.split()
        if len(parts) != 3 or b" ".join(parts) != line.rstrip(b"\r\n"):
            return _BAD_REQUEST
        method, path, version = parts
        major, _, minor = version[5:].partition(b".")
        if len(version) != 8 or not version.startswith(b"HTTP/") or not major.isdigit() or not minor.isdigit():
            return _BAD_REQUEST
        # Compare the suffix because a proxy may send an absolute URL.
        if not compare_digest(path[-len(self._path):], self._path):
            return _NOT_FOUND

        length = None
        for count in range(101):
            line = reader.readline(_MAX_LINE + 1)
            if line in (b"\r\n", b"\n"):
                break
            if len(line) > _MAX_LINE or count == 100:
                return _BAD_REQUEST
            if not line.endswith(b"\n"):
                return b""
            name, _, value = line.partition(b":")
            if name.lower() == b"content-length" and length is None:
                length = value.strip().lstrip(b"0")

        if length and not length.isdigit():
            return _BAD_REQUEST
        if method == b"OPTIONS":
            return (
                b"HTTP/1.0 204 No Content\r\n"
                b"Access-Control-Allow-Origin: *\r\n"
                b"Access-Control-Allow-Methods: POST, OPTIONS\r\n"
                b"Access-Control-Allow-Headers: content-type\r\n"
                b"Access-Control-Allow-Private-Network: true\r\n\r\n"
            )
        if method != b"POST":
            return b"HTTP/1.0 501 Not Implemented\r\nContent-Length: 0\r\n\r\n"
        try:
            content_length = int(length or b"0")
        except ValueError:
            return _BAD_REQUEST
        raw_body = bytearray()
        while len(raw_body) < content_length:
            chunk = reader.read(min(content_length - len(raw_body), 65536))
            if not chunk:
                return b""
            raw_body.extend(chunk)
        try:
            payload = json.loads(raw_body.decode("utf-8") or "{}")
            response = self.dispatch(payload)
            status = b"200 OK"
        except Exception as exc:
            response = {"ok": False, "error": str(exc)}
            status = b"500 Internal Server Error"
        body = json.dumps(response, separators=(",", ":")).encode("utf-8")
        return (
            b"HTTP/1.0 %s\r\n"
            b"Access-Control-Allow-Origin: *\r\n"
            b"Access-Control-Allow-Private-Network: true\r\n"
            b"Content-Type: application/json\r\n"
            b"Content-Length: %d\r\n\r\n" % (status, len(body)) + body
        )
