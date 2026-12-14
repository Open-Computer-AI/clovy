"""Unified bridge runtime for Clovy's Agent Hub.

Consolidates shared bridge infrastructure across Grok, Fo, Slack, and
iMessage/Beeper into one stdlib-only core:
- HttpPool: thread-safe HTTP/HTTPS keep-alive connection pool with redirect
  blocking, response size caps, and reuse telemetry.
- EventBus: thread-safe pub/sub bus powering real-time SSE (/api/events)
  notifications across all bridges.
- BridgeHub: unified adapter registry, health/metrics snapshot, and clean
  lifecycle teardown.
- NodeBridgeWorker: persistent multiplexed JSON-RPC supervisor for the single
  warm Node.js bridge worker (bridge_worker.mjs), eliminating per-request V8
  cold starts for Grok and Slack.
- Clovy's data folders, shared atomic private file I/O, bounded reads, NoRedirect, and
  process reaping.
"""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass, field
import http.client
import json
import os
from pathlib import Path
import select
import ssl
import subprocess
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


def _runtime_dir():
    override = os.environ.get('MOSS_RUNTIME_DIR', '').strip()
    if override:
        return Path(override)
    return SUPPORT / 'runtime'


# Clovy's data folder, and the folder of runtimes it ships (grokbot).
SUPPORT = _support_dir()
RUNTIME = _runtime_dir()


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


def reap_process(proc, timeout: float = 3.0):
    """Gracefully terminate a subprocess, escalating to kill() if it does not exit."""
    if proc is None:
        return
    try:
        if proc.poll() is not None:
            return
        proc.terminate()
        try:
            proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            try:
                proc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                pass
    except OSError:
        pass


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
    """Unified registry for all Clovy agent bridges (Dot, Grok, Fo, Slack, iMessage)."""

    def __init__(self, http_pool: HttpPool | None = None, event_bus: EventBus | None = None):
        self.http = http_pool or SHARED_HTTP_POOL
        self._owns_http = http_pool is not None
        self.events = event_bus or EventBus()
        self._lock = threading.Lock()
        self._bridges: dict[str, BridgeRegistration] = {}
        self._worker: NodeBridgeWorker | None = None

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

    def attach_worker(self, worker: "NodeBridgeWorker"):
        with self._lock:
            self._worker = worker

    def snapshot(self) -> dict:
        with self._lock:
            entries = list(self._bridges.values())
            worker = self._worker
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
            "nodeWorker": worker.stats() if worker else {"running": False},
        }

    def stop_all(self):
        self.events.close()
        with self._lock:
            entries = list(self._bridges.values())
            worker = self._worker
        for entry in entries:
            if callable(entry.stop_fn):
                try:
                    entry.stop_fn()
                except Exception:
                    pass
        if worker is not None:
            try:
                worker.stop()
            except Exception:
                pass
        if self._owns_http:
            self.http.close()


class NodeBridgeError(RuntimeError):
    """Raised when the persistent Node bridge worker returns an error or crashes."""

    def __init__(self, message: str, code: str = "worker_error"):
        super().__init__(message)
        self.code = code


@dataclass
class _PendingRpc:
    event: threading.Event = field(default_factory=threading.Event)
    result: object = None
    error: NodeBridgeError | None = None


class NodeBridgeWorker:
    """Supervises ONE persistent warm Node.js bridge worker (bridge_worker.mjs).

    Multiplexes JSON-RPC calls (Grok reader, attachment, profile, voice) and
    long-lived live streams (Grok feed, Slack Socket Mode) over a single
    stdin/stdout NDJSON pipe — eliminating per-call Node.js cold starts.
    """

    def __init__(self, node_bin: str, worker_script: Path, env: dict[str, str] | None = None):
        self._node = node_bin
        self._script = Path(worker_script)
        self._env = env
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._proc: subprocess.Popen | None = None
        self._reader: threading.Thread | None = None
        self._next_id = 0
        self._pending: dict[int, _PendingRpc] = {}
        self._stream_handlers: dict[str, list] = {}
        self._stopped = False
        self._calls = 0
        self._restarts = 0

    def available(self) -> bool:
        return bool(self._node and self._script.is_file())

    def on_stream(self, stream_name: str, callback):
        with self._lock:
            self._stream_handlers.setdefault(stream_name, []).append(callback)

    def _ensure_started(self):
        with self._lock:
            if self._stopped:
                raise NodeBridgeError("Bridge worker is stopped.", "stopped")
            if self._proc is not None and self._proc.poll() is None:
                return self._proc
            if not self.available():
                raise NodeBridgeError("Node bridge worker is unavailable.", "unavailable")
            proc = subprocess.Popen(
                [self._node, str(self._script)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                env=self._env,
            )
            self._proc = proc
            self._restarts += 1
            reader = threading.Thread(
                target=self._read_loop,
                args=(proc,),
                name="clovy-node-bridge",
                daemon=True,
            )
            self._reader = reader
            reader.start()
            return proc

    def _read_loop(self, proc: subprocess.Popen):
        stdout = proc.stdout
        try:
            if stdout is None:
                return
            for raw_line in stdout:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except ValueError:
                    continue
                if not isinstance(msg, dict):
                    continue
                if "id" in msg and isinstance(msg["id"], int):
                    req_id = msg["id"]
                    with self._lock:
                        slot = self._pending.pop(req_id, None)
                    if slot is not None:
                        if "error" in msg and msg["error"] is not None:
                            err = msg["error"]
                            if isinstance(err, dict):
                                slot.error = NodeBridgeError(
                                    str(err.get("message") or "Bridge worker error."),
                                    str(err.get("code") or "worker_error"),
                                )
                            else:
                                slot.error = NodeBridgeError(str(err))
                        else:
                            slot.result = msg.get("result")
                        slot.event.set()
                elif "stream" in msg and isinstance(msg.get("stream"), str):
                    stream_name = msg["stream"]
                    event = msg.get("event")
                    with self._lock:
                        handlers = list(self._stream_handlers.get(stream_name, ()))
                    for handler in handlers:
                        try:
                            handler(event)
                        except Exception:
                            pass
        finally:
            if stdout is not None:
                try:
                    stdout.close()
                except OSError:
                    pass
            with self._lock:
                current = self._proc is proc
                if current:
                    self._proc = None
                pending = list(self._pending.values())
                self._pending.clear()
                # Live streams (Grok feed, Slack watch) die with the process:
                # tell their owners so they start again on a new worker.
                exited = current and not self._stopped
                handlers = [h for hs in self._stream_handlers.values() for h in hs] if exited else []
            for slot in pending:
                slot.error = NodeBridgeError("Bridge worker exited unexpectedly.", "worker_exited")
                slot.event.set()
            for handler in handlers:
                try:
                    handler({"workerExited": True})
                except Exception:
                    pass

    def call(self, method: str, params: dict | None = None, timeout: float = 20.0):
        proc = self._ensure_started()
        with self._lock:
            self._next_id += 1
            req_id = self._next_id
            slot = _PendingRpc()
            self._pending[req_id] = slot
            self._calls += 1
        payload = json.dumps({"id": req_id, "method": method, "params": params or {}}) + "\n"
        try:
            with self._write_lock:
                if proc.stdin is None:
                    raise NodeBridgeError("Bridge worker stdin closed.", "worker_closed")
                proc.stdin.write(payload)
                proc.stdin.flush()
        except Exception as exc:
            with self._lock:
                self._pending.pop(req_id, None)
            reap_process(proc, timeout=1.0)
            raise NodeBridgeError(f"Bridge worker write failed: {exc}", "write_failed") from exc

        if not slot.event.wait(timeout=timeout):
            with self._lock:
                self._pending.pop(req_id, None)
            raise NodeBridgeError(f"Bridge worker timed out on {method}.", "timeout")
        if slot.error is not None:
            raise slot.error
        return slot.result

    def stats(self) -> dict:
        with self._lock:
            running = self._proc is not None and self._proc.poll() is None
            return {
                "running": running,
                "calls": self._calls,
                "starts": self._restarts,
                "inFlight": len(self._pending),
            }

    def stop(self):
        with self._lock:
            self._stopped = True
            proc = self._proc
            self._proc = None
            pending = list(self._pending.values())
            self._pending.clear()
        for slot in pending:
            slot.error = NodeBridgeError("Bridge worker stopped.", "stopped")
            slot.event.set()
        if proc is not None:
            try:
                if proc.stdin:
                    proc.stdin.close()
            except OSError:
                pass
            reap_process(proc, timeout=2.0)
