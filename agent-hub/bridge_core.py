"""Unified bridge runtime for Clovy's Agent Hub.

Consolidates shared bridge infrastructure across Fo, Slack, and
iMessage/Beeper into one stdlib-only core:
- HttpPool: thread-safe HTTP/HTTPS keep-alive connection pool with redirect
  blocking, response size caps, and reuse telemetry.
- EventBus: thread-safe pub/sub bus powering real-time SSE (/api/events)
  notifications across all bridges.
- BridgeHub: unified adapter registry, health/metrics snapshot, and clean
  lifecycle teardown.
- Clovy's data folder, shared atomic private file I/O, bounded reads and NoRedirect.
"""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass
import http.client
import json
import os
from pathlib import Path
import select
import ssl
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request


DEFAULT_MAX_BYTES = 16 * 1024 * 1024


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Reject automatic HTTP redirects so auth headers never leak cross-origin."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def write_private(path: Path, text: str, mode: int = 0o600):
    """Atomically write a private UTF-8 file using a unique temp file + replace."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path.parent, 0o700)
    except OSError:
        pass
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    tmp_path = Path(tmp_name)
    try:
        try:
            os.fchmod(fd, mode)
        except OSError:
            pass
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            try:
                os.fsync(handle.fileno())
            except OSError:
                pass
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def _support_dir():
    if sys.platform == 'darwin':
        return Path.home() / 'Library/Application Support/Mossline'
    xdg = os.environ.get('XDG_DATA_HOME', '').strip()
    return (Path(xdg) if xdg else Path.home() / '.local/share') / 'mossline'


# Clovy's data folder.
SUPPORT = _support_dir()


def write_private_json(path, data, *, compact=False):
    """Atomically write `data` as a JSON file only this user can read."""
    path = Path(path)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f'.{path.name}.', suffix='.tmp', dir=path.parent)
    temporary = Path(tmp_name)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, 'w', encoding='utf-8') as out:
            if compact:
                json.dump(data, out, separators=(',', ':'), ensure_ascii=False)
            else:
                json.dump(data, out, indent=2)
        temporary.replace(path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def read_bounded(stream, limit: int = DEFAULT_MAX_BYTES) -> bytes:
    """Read at most `limit` bytes from a file-like response stream."""
    data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"Response exceeded {limit} byte safety cap.")
    return data


class HttpPoolError(RuntimeError):
    """Raised when an upstream HTTP request fails at transport or size-limit level."""


class HttpPool:
    """Thread-safe keep-alive HTTP/HTTPS connection pool (stdlib http.client).

    Eliminates repeated TCP + TLS handshakes for frequent bridge calls while
    enforcing TLS verification, redirect non-following, and response size limits.
    """

    def __init__(self, max_per_origin: int = 6, idle_ttl: float = 45.0):
        self._max_per_origin = max_per_origin
        self._idle_ttl = idle_ttl
        # A send is never retried (it could be delivered twice), so it only
        # goes out on a connection that was busy moments ago. Many servers
        # close idle keep-alive sockets within a few seconds.
        self.send_idle_max = 2.0
        self._lock = threading.Lock()
        self._pools: dict[tuple[str, str, int], deque[tuple[http.client.HTTPConnection, float]]] = {}
        self._ssl_context = ssl.create_default_context()
        self._closed = False
        self._requests = 0
        self._reused = 0
        self._errors = 0
        self._total_ms = 0.0

    def _acquire(self, scheme: str, host: str, port: int, timeout: float, *, idempotent: bool = True):
        key = (scheme, host, port)
        now = time.monotonic()
        max_idle = self._idle_ttl if idempotent else min(self._idle_ttl, self.send_idle_max)
        with self._lock:
            bucket = self._pools.get(key)
            while bucket:
                conn, stored_at = bucket.pop()
                if now - stored_at <= max_idle and conn.sock is not None and self._still_open(conn):
                    conn.timeout = timeout
                    try:
                        conn.sock.settimeout(timeout)
                    except OSError:
                        self._close_conn(conn)
                        continue
                    return conn, True
                self._close_conn(conn)
        if scheme == "https":
            conn = http.client.HTTPSConnection(host, port, timeout=timeout, context=self._ssl_context)
        else:
            conn = http.client.HTTPConnection(host, port, timeout=timeout)
        return conn, False

    def _release(self, scheme: str, host: str, port: int, conn: http.client.HTTPConnection):
        key = (scheme, host, port)
        with self._lock:
            if self._closed or conn.sock is None:
                self._close_conn(conn)
                return
            bucket = self._pools.setdefault(key, deque())
            if len(bucket) >= self._max_per_origin:
                self._close_conn(conn)
                return
            bucket.append((conn, time.monotonic()))

    @staticmethod
    def _still_open(conn) -> bool:
        """An idle keep-alive socket that reads as ready was closed by the server."""
        try:
            readable, _, _ = select.select([conn.sock], [], [], 0)
        except (OSError, ValueError, TypeError):
            return False
        return not readable

    @staticmethod
    def _close_conn(conn):
        try:
            conn.close()
        except Exception:
            pass

    def request(
        self,
        url: str,
        *,
        method: str = "GET",
        headers: dict[str, str] | None = None,
        body: bytes | None = None,
        timeout: float = 15.0,
        max_bytes: int = DEFAULT_MAX_BYTES,
    ) -> tuple[int, dict[str, str], bytes]:
        parsed = urllib.parse.urlsplit(url)
        scheme = parsed.scheme.lower()
        if scheme not in ("http", "https") or not parsed.hostname:
            raise HttpPoolError(f"Unsupported URL scheme or host: {url}")
        host = parsed.hostname
        port = parsed.port or (443 if scheme == "https" else 80)
        target = parsed.path or "/"
        if parsed.query:
            target = f"{target}?{parsed.query}"
        req_headers = {"Connection": "keep-alive"}
        if headers:
            req_headers.update(headers)
        idempotent = method.upper() in ("GET", "HEAD", "OPTIONS")
        started = time.monotonic()

        for attempt in range(2):
            conn, was_reused = self._acquire(scheme, host, port, timeout, idempotent=idempotent)
            try:
                conn.request(method.upper(), target, body=body, headers=req_headers)
                response = conn.getresponse()
                status = response.status
                resp_headers = {k.lower(): v for k, v in response.getheaders()}
                if method.upper() == "HEAD":
                    data = b""
                    response.read()
                else:
                    data = read_bounded(response, max_bytes)
                keep_alive = not response.will_close and resp_headers.get("connection", "").lower() != "close"
                if keep_alive:
                    self._release(scheme, host, port, conn)
                else:
                    self._close_conn(conn)
                elapsed_ms = (time.monotonic() - started) * 1000.0
                with self._lock:
                    self._requests += 1
                    if was_reused:
                        self._reused += 1
                    self._total_ms += elapsed_ms
                return status, resp_headers, data
            except (
                http.client.RemoteDisconnected,
                http.client.BadStatusLine,
                ConnectionResetError,
                BrokenPipeError,
            ) as exc:
                self._close_conn(conn)
                if was_reused and idempotent and attempt == 0:
                    continue
                with self._lock:
                    self._errors += 1
                raise HttpPoolError(str(exc) or "Upstream connection closed") from exc
            except Exception as exc:
                self._close_conn(conn)
                with self._lock:
                    self._errors += 1
                raise HttpPoolError(str(exc) or "Upstream request failed") from exc

        raise HttpPoolError("Upstream request failed after keep-alive retry")

    def stats(self) -> dict:
        with self._lock:
            pooled = sum(len(bucket) for bucket in self._pools.values())
            avg_ms = round(self._total_ms / self._requests, 2) if self._requests else 0.0
            return {
                "requests": self._requests,
                "reused": self._reused,
                "errors": self._errors,
                "pooledConnections": pooled,
                "avgLatencyMs": avg_ms,
            }

    def close(self):
        with self._lock:
            self._closed = True
            buckets = list(self._pools.values())
            self._pools.clear()
        for bucket in buckets:
            for conn, _ in bucket:
                self._close_conn(conn)


# Process-wide keep-alive pool shared by Beeper, Slack, and Wajo Fo bridges.
SHARED_HTTP_POOL = HttpPool()


class EventBus:
    """Thread-safe real-time event bus powering Server-Sent Events (/api/events)."""

    def __init__(self, history_limit: int = 256):
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._seq = 0
        self._history: deque[dict] = deque(maxlen=history_limit)
        self._closed = False
        self._subscribers = 0

    @property
    def sequence(self) -> int:
        with self._lock:
            return self._seq

    def publish(self, topic: str, payload: dict | None = None) -> int:
        with self._cond:
            if self._closed:
                return self._seq
            self._seq += 1
            event = {
                "seq": self._seq,
                "topic": topic,
                "ts": round(time.time(), 3),
            }
            if payload:
                event["data"] = payload
            self._history.append(event)
            self._cond.notify_all()
            return self._seq

    def wait_since(self, after: int = 0, timeout: float = 15.0) -> tuple[int, list[dict], bool]:
        """Block until events with seq > after exist, timeout expires, or bus closes.

        Returns (latest_seq, events, closed).
        """
        deadline = time.monotonic() + max(0.05, timeout)
        with self._cond:
            self._subscribers += 1
            try:
                while not self._closed and self._seq <= after:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return self._seq, [], False
                    self._cond.wait(timeout=remaining)
                if self._closed:
                    return self._seq, [], True
                if self._history and after < self._history[0]["seq"] - 1:
                    return self._seq, [{"seq": self._seq, "topic": "resync", "ts": round(time.time(), 3)}], False
                events = [ev for ev in self._history if ev["seq"] > after]
                return self._seq, events, False
            finally:
                self._subscribers = max(0, self._subscribers - 1)

    def stats(self) -> dict:
        with self._lock:
            return {
                "sequence": self._seq,
                "subscribers": self._subscribers,
                "buffered": len(self._history),
                "closed": self._closed,
            }

    def close(self):
        with self._cond:
            self._closed = True
            self._cond.notify_all()


@dataclass
class BridgeRegistration:
    name: str
    protocol: str
    capabilities: tuple[str, ...]
    health_fn: object
    stop_fn: object = None


class BridgeHub:
    """Unified registry for Agent Hub's bridges (Fo, Slack, iMessage)."""

    def __init__(self, http_pool: HttpPool | None = None, event_bus: EventBus | None = None):
        self.http = http_pool or SHARED_HTTP_POOL
        self._owns_http = http_pool is not None
        self.events = event_bus or EventBus()
        self._lock = threading.Lock()
        self._bridges: dict[str, BridgeRegistration] = {}

    def register(
        self,
        name: str,
        protocol: str,
        capabilities: tuple[str, ...],
        health_fn,
        stop_fn=None,
    ):
        with self._lock:
            self._bridges[name] = BridgeRegistration(
                name=name,
                protocol=protocol,
                capabilities=tuple(capabilities),
                health_fn=health_fn,
                stop_fn=stop_fn,
            )

    def snapshot(self) -> dict:
        with self._lock:
            entries = list(self._bridges.values())
        bridges = {}
        for entry in entries:
            try:
                status = entry.health_fn()
            except Exception as exc:
                status = {"ready": False, "error": str(exc)}
            bridges[entry.name] = {
                "protocol": entry.protocol,
                "capabilities": list(entry.capabilities),
                "status": status,
            }
        return {
            "unified": True,
            "bridges": bridges,
            "httpPool": self.http.stats(),
            "eventBus": self.events.stats(),
        }

    def stop_all(self):
        self.events.close()
        with self._lock:
            entries = list(self._bridges.values())
        for entry in entries:
            if callable(entry.stop_fn):
                try:
                    entry.stop_fn()
                except Exception:
                    pass
        if self._owns_http:
            self.http.close()
