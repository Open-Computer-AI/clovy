"""Serve the local Mossline inbox and its connector adapters."""

import argparse
import base64
from http.cookies import CookieError, SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import sys
import threading
from urllib.parse import parse_qs, unquote, urlsplit

import bug_report
from bridge_core import BridgeHub


ROOT = Path(__file__).resolve().parent
STATIC = {
    '/': ('index.html', 'text/html'),
    '/inbox.css': ('inbox.css', 'text/css'),
    '/inbox.js': ('inbox.js', 'text/javascript'),
    '/grok_voice.js': ('grok_voice.js', 'text/javascript'),
    '/grok_voice_worklet.js': ('grok_voice_worklet.js', 'text/javascript'),
    '/orb.js': ('orb.js', 'text/javascript'),
    '/vendor/thinking-orbs/engine.js': ('vendor/thinking-orbs/engine.js', 'text/javascript'),
}
MICROPHONE_ACCESS = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'


class InboxError(Exception):
    def __init__(self, message, status=409):
        super().__init__(message)
        self.status = status


STATIC_MIME = {
    '.html': 'text/html; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.mjs': 'text/javascript; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.svg': 'image/svg+xml',
    '.png': 'image/png',
    '.jpg': 'image/jpeg',
    '.jpeg': 'image/jpeg',
    '.webp': 'image/webp',
    '.ico': 'image/x-icon',
    '.woff2': 'font/woff2',
    '.wav': 'audio/wav',
    '.mp3': 'audio/mpeg',
    '.json': 'application/json; charset=utf-8',
    '.wasm': 'application/wasm',
}


class Inbox:
    def __init__(self, origin, frontend_origin=None, native_key=None,
                 open_url=None, static_dir=None, internal_host=None):
        self.origin = origin
        # Behind Clovy's core the window uses `origin`, and the core reaches this
        # service on its own private loopback address. Both are accepted.
        self.hosts = {urlsplit(origin).netloc, internal_host} - {None}
        opener = 'open' if sys.platform == 'darwin' else 'xdg-open'
        self.open_url = open_url or (lambda url: subprocess.run([opener, url], check=False, timeout=10))
        self.static_dir = Path(static_dir).resolve() if static_dir else None
        self.write_origins = {origin, frontend_origin} - {None}
        # The process secret the desktop shell sends with its sign-in steps.
        self.native_key = native_key
        self.session = secrets.token_urlsafe(32)
        self.lock = threading.RLock()
        self.hub = BridgeHub()

    def forget_status(self):
        self.hub.events.publish('status')

    def connections(self, force=False):
        """The base /api/status answer. Clovy's core owns every connection status (Dot, Grok,
        Fo, Slack, Apple Messages) and merges them over this; nothing is served from here."""
        return {'statuses': {}, 'beeper': 'unauthorized'}

    def transcribe(self, payload):
        """Clovy's core transcribes with a ChatGPT (Dot) or Grok account; this service has
        neither and answers with the 503 text the core matches, so keep it as it is."""
        if not isinstance(payload, dict):
            raise InboxError('Send an audio recording to transcribe.', 400)
        agent = payload.get('agent') if isinstance(payload.get('agent'), str) else ''
        language = payload.get('language') if isinstance(payload.get('language'), str) else 'en'
        wav_b64 = payload.get('wavBase64') if isinstance(payload.get('wavBase64'), str) else ''
        pcm_b64 = payload.get('pcmBase64') if isinstance(payload.get('pcmBase64'), str) else ''
        wav_bytes = b''
        if wav_b64:
            try:
                wav_bytes = base64.b64decode(wav_b64, validate=True)
            except (ValueError, TypeError) as error:
                raise InboxError('The audio payload could not be decoded.', 400) from error
        if not wav_bytes and not pcm_b64:
            raise InboxError('No audio was recorded.', 400)
        if len(wav_bytes) > 12 * 1024 * 1024 or len(pcm_b64) > 16 * 1024 * 1024:
            raise InboxError('The recording is too long. Try a shorter clip.', 413)
        raise InboxError('Connect a Dot (ChatGPT) or Grok account to transcribe speech.', 503)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass  # OAuth codes may appear in request paths.

    @property
    def inbox(self):
        return self.server.inbox

    def respond(self, code, kind, body, *, csp=None, cache_control='no-store', **headers):
        try:
            self.send_response(code)
            self.send_header('Content-Type', kind)
            self.send_header('Content-Length', str(len(body)))
            self.send_header('Cache-Control', cache_control)
            self.send_header('Referrer-Policy', 'no-referrer')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.send_header('Content-Security-Policy', csp or "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'")
            for key, value in headers.items():
                self.send_header(key.replace('_', '-'), value)
            self.end_headers()
            if self.command != 'HEAD':
                self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def json(self, data, code=200):
        self.respond(code, 'application/json; charset=utf-8', json.dumps(data).encode())

    def report_connections(self):
        """The connections a bug report counts. Clovy's core serves Dot, Grok, Fo's account
        chats and Apple Messages, and names how many of its Dots, Grok bots and Fo chats are
        ready in X-Clovy-Dot-Ready, X-Clovy-Grok-Ready and X-Clovy-Fo-Ready, and which of
        Instinct, Fo and Boardy over iMessage are ready in X-Clovy-Messages-Ready; those
        headers, which only the core sets, are the only source for them."""
        found = self.inbox.connections()

        def ready(header):
            raw = self.headers.get(header, '')
            return int(raw) if isinstance(raw, str) and raw.isascii() and raw.isdigit() and len(raw) <= 2 else 0

        dots, groks = ready('X-Clovy-Dot-Ready'), ready('X-Clovy-Grok-Ready')
        fos = ready('X-Clovy-Fo-Ready')
        statuses = {route: state for route, state in (found.get('statuses') or {}).items()
                    if route.split('-', 1)[0] not in ('dot', 'grok') and not route.startswith('fo-')}
        messages = self.headers.get('X-Clovy-Messages-Ready')
        for agent in ('instinct', 'fo', 'boardy'):
            statuses.pop(agent, None)
        if isinstance(messages, str):
            named = {name.strip() for name in messages.split(',')}
            for agent in ('instinct', 'fo', 'boardy'):
                if agent in named:
                    statuses[agent] = {'ready': True}
        if 0 < dots <= 64:
            statuses.update({f'dot-core-{index}': {'ready': True} for index in range(dots)})
        if 0 < groks <= 64:
            statuses.update({f'grok-core-{index}': {'ready': True} for index in range(groks)})
        if 0 < fos <= 64:
            statuses.update({f'fo-core-{index}': {'ready': True} for index in range(fos)})
        return {**found, 'statuses': statuses}

    def do_GET(self):
        self.route()

    def do_HEAD(self):
        self.route()

    def do_POST(self):
        self.route()

    def route(self):
        url = urlsplit(self.path)
        if self.headers.get('Host') not in self.inbox.hosts:
            self.json({'error': 'Open the inbox using its loopback URL.'}, 403)
            return
        try:
            if self.command in ('GET', 'HEAD') and url.path == '/api/session':
                self.respond(
                    200, 'application/json; charset=utf-8', b'{"service":"agent-hub"}',
                    Set_Cookie=f'inbox_session={self.inbox.session}; HttpOnly; SameSite=Lax; Path=/',
                )
                return
            if self.command in ('GET', 'HEAD') and self.inbox.static_dir and not url.path.startswith(('/api/', '/oauth/', '/grok-viewer/')):
                rel = 'index.html' if url.path in ('', '/') else unquote(url.path).lstrip('/')
                target = (self.inbox.static_dir / rel).resolve()
                if target.is_relative_to(self.inbox.static_dir) and target.is_file() and target.stat().st_size <= 20 * 1024 * 1024:
                    mime = STATIC_MIME.get(target.suffix.lower())
                    if mime:
                        is_index = rel == 'index.html'
                        headers = {
                            'Cross_Origin_Opener_Policy': 'same-origin',
                            'Cross_Origin_Embedder_Policy': 'require-corp',
                            'Cross_Origin_Resource_Policy': 'same-origin',
                        }
                        if is_index:
                            headers['Set_Cookie'] = f'inbox_session={self.inbox.session}; HttpOnly; SameSite=Lax; Path=/'
                        # The core serves the Grok computer viewer on localhost:<public port>.
                        port = urlsplit(self.inbox.origin).port
                        frame_src = f"'self' http://localhost:{port}" if port else "'self'"
                        csp = (
                            "default-src 'self'; script-src 'self' 'unsafe-inline'; "
                            "style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; "
                            "media-src 'self' data: blob:; worker-src 'self' blob:; "
                            "font-src 'self'; connect-src 'self' wss://api.x.ai; "
                            f"frame-src {frame_src}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
                        ) if is_index else None
                        cache = 'no-store' if is_index else ('public, max-age=31536000, immutable' if rel.startswith('assets/') else 'private, max-age=300')
                        self.respond(200, mime, target.read_bytes(), csp=csp, cache_control=cache, **headers)
                        return
            if self.command == 'GET' and url.path in STATIC:
                name, kind = STATIC[url.path]
                headers = {'Set_Cookie': f'inbox_session={self.inbox.session}; HttpOnly; SameSite=Lax; Path=/'} if url.path == '/' else {}
                csp = None
                if url.path == '/':
                    csp = "default-src 'self'; connect-src 'self' wss://api.x.ai; object-src 'none'; frame-ancestors 'none'; base-uri 'none'"
                self.respond(200, kind + '; charset=utf-8', (ROOT / name).read_bytes(), csp=csp, **headers)
                return
            try:
                cookies = SimpleCookie(self.headers.get('Cookie', ''))
            except CookieError as error:
                raise InboxError('Open Clovy to start a local session.', 400) from error
            session = cookies.get('inbox_session')
            if not session or not secrets.compare_digest(session.value, self.inbox.session):
                raise InboxError('Open Clovy to start a local session.', 403)
            if self.command == 'POST' and self.headers.get('Origin') not in self.inbox.write_origins:
                raise InboxError('Send requests must come from Clovy.', 403)
            if self.command == 'GET' and url.path == '/api/report-bug/details':
                query = parse_qs(url.query)
                self.json(bug_report.details(self.report_connections(), bug_report.log_path(),
                                             query.get('version', [''])[0], query.get('commit', [''])[0]))
                return
            if self.command == 'POST' and url.path == '/api/report-bug':
                body = self.read_body()
                text, agent = body.get('text'), body.get('agent', '')
                if not isinstance(text, str) or not text.strip():
                    raise InboxError('Describe what happened.', 400)
                if not isinstance(agent, str) or agent not in bug_report.REPORT_AGENTS:
                    raise InboxError('Pick an agent from the list.', 400)
                info = None
                if body.get('details') is True:
                    info = bug_report.details(self.report_connections(), bug_report.log_path(),
                                              str(body.get('version', '')), str(body.get('commit', '')))
                self.inbox.open_url(bug_report.issue_url(text[:20000], agent, info))
                self.json({'opened': True})
                return
            if self.command == 'POST' and url.path == '/api/system/microphone-access':
                self.read_body()
                if sys.platform != 'darwin':
                    raise InboxError('Microphone privacy settings are only available on macOS.', 400)
                self.inbox.open_url(MICROPHONE_ACCESS)
                self.json({'ok': True})
                return
            if self.command == 'POST' and url.path == '/api/transcribe':
                self.json(self.inbox.transcribe(self.read_body(max_bytes=16 * 1024 * 1024)))
                return
            if self.command == 'GET' and url.path == '/api/health':
                self.json({
                    'service': 'agent-hub',
                    'unifiedBridge': True,
                    'eventSeq': self.inbox.hub.events.sequence,
                })
                return
            if self.command == 'GET' and url.path == '/api/bridges':
                self.json(self.inbox.hub.snapshot())
                return
            if self.command == 'GET' and url.path == '/api/events':
                self.stream_events(url)
                return
            if self.command == 'GET' and url.path == '/api/status':
                self.json(self.inbox.connections(force=parse_qs(url.query).get('refresh') == ['1']))
                return
            self.json({'error': 'This inbox route does not exist.'}, 404)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except InboxError as error:
            self.json({'error': str(error)}, error.status)
        except (TimeoutError, OSError, KeyError, ValueError):
            self.json({'error': 'The connector could not complete this request. Check the conversation before retrying a send.'}, 502)

    def stream_events(self, url):
        """Serve real-time unified bridge notifications over Server-Sent Events."""
        raw_after = parse_qs(url.query).get('after', ['0'])[0]
        try:
            seq = max(0, int(raw_after))
        except ValueError:
            seq = 0
        try:
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
            self.send_header('Cache-Control', 'no-cache, no-store')
            self.send_header('Connection', 'keep-alive')
            self.send_header('X-Accel-Buffering', 'no')
            self.send_header('X-Content-Type-Options', 'nosniff')
            self.end_headers()
            current = self.inbox.hub.events.sequence
            if seq == 0:
                seq = current
            self.wfile.write(f'event: connected\ndata: {json.dumps({"seq": seq})}\n\n'.encode())
            self.wfile.flush()
            while True:
                next_seq, events, closed = self.inbox.hub.events.wait_since(seq, timeout=15.0)
                if closed:
                    return
                if events:
                    seq = next_seq
                    payload = json.dumps({'seq': seq, 'events': events})
                    self.wfile.write(f'event: update\ndata: {payload}\n\n'.encode())
                else:
                    self.wfile.write(b': keepalive\n\n')
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def read_body(self, max_bytes=70000):
        try:
            size = int(self.headers.get('Content-Length') or 0)
        except ValueError as error:
            raise InboxError('Send a small JSON object.', 400) from error
        if not 0 < size <= max_bytes or self.headers.get_content_type() != 'application/json':
            raise InboxError('Send a small JSON object.', 400)
        try:
            value = json.loads(self.rfile.read(size))
        except ValueError as error:
            raise InboxError('The JSON request is invalid.', 400) from error
        if not isinstance(value, dict):
            raise InboxError('Send a JSON object.', 400)
        return value

class InboxServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--port', type=int, default=4391)
    parser.add_argument('--public-port', type=int,
                        help="The loopback port Clovy's core serves the window on, in front of this service.")
    parser.add_argument('--frontend-origin', help='Allow writes from one additional loopback frontend origin.')
    parser.add_argument('--static-dir', help='Serve a built frontend dist/ directory on the same origin.')
    parser.add_argument('--watch-stdin', action='store_true', help='Shut down when stdin reaches EOF (parent exited).')
    args = parser.parse_args()
    if args.frontend_origin and not re.fullmatch(r'http://127\.0\.0\.1:[0-9]{1,5}', args.frontend_origin):
        parser.error('The frontend origin must be an exact http://127.0.0.1:PORT origin.')
    native_key = os.getenv('MOSS_DOT_NATIVE_KEY')
    stopping = threading.Event()
    server_ref = [None]

    def stop_service(*_):
        if stopping.is_set():
            return
        stopping.set()
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        srv = server_ref[0]
        if srv is not None:
            threading.Thread(target=srv.shutdown, daemon=True).start()
        else:
            raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, stop_service)
    with InboxServer(('127.0.0.1', args.port), Handler) as server:
        server_ref[0] = server
        inbox = Inbox(
            f'http://127.0.0.1:{args.public_port or server.server_port}', args.frontend_origin,
            native_key,
            static_dir=args.static_dir,
            internal_host=f'127.0.0.1:{server.server_port}' if args.public_port else None,
        )
        server.inbox = inbox
        if args.watch_stdin:
            def watch_parent():
                try:
                    while sys.stdin.buffer.read(1):
                        pass
                except OSError:
                    pass
                server.shutdown()
            threading.Thread(target=watch_parent, daemon=True).start()
        print(f'Clovy is listening at {inbox.origin}', flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            inbox.hub.stop_all()


if __name__ == '__main__':
    main()
