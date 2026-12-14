"""Serve the local Mossline inbox and its connector adapters."""

import argparse
import base64
import hashlib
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
import time
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, quote, unquote, urlencode, urlsplit

import bug_report
from bridge_core import BridgeHub, HttpPoolError, SHARED_HTTP_POOL
from messages_mac import MacMessages, MessagesError
from slack_direct import MANIFEST as SLACK_MANIFEST, TIMESTAMP as SLACK_TIMESTAMP, SlackDirect, SlackError
from wajo_fo import CHAT_ROUTE as FO_CHAT, FoError, WajoFo


ROOT = Path(__file__).resolve().parent
BEEPER = 'http://127.0.0.1:23373'
STATIC = {
    '/': ('index.html', 'text/html'),
    '/inbox.css': ('inbox.css', 'text/css'),
    '/inbox.js': ('inbox.js', 'text/javascript'),
    '/grok_voice.js': ('grok_voice.js', 'text/javascript'),
    '/grok_voice_worklet.js': ('grok_voice_worklet.js', 'text/javascript'),
    '/orb.js': ('orb.js', 'text/javascript'),
    '/vendor/thinking-orbs/engine.js': ('vendor/thinking-orbs/engine.js', 'text/javascript'),
}
NAMES = {
    'instinct': {'instinct', 'instinct ai'},
    'fo': {'fo', 'fo by wajo', 'wajo fo', 'wajo'},
    'boardy': {'boardy', 'boardy boardman'},
}
# System Settings, Privacy and Security, Full Disk Access & Microphone.
FULL_DISK_ACCESS = 'x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'
MICROPHONE_ACCESS = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'
FO_PIN = re.compile(r'/api/fo/chats/fo-([A-Za-z0-9_-]{1,200})/pin')
FO_REMOVE_ACCOUNT = re.compile(r'/api/fo/accounts/(primary|acct-[a-f0-9]{12})/remove')
# What `--no-fo` turns away: every route of Fo through a Fo account. Clovy's core answers
# them before they reach this service; the iMessage Fo (`fo`) stays here.
NO_FO_PATHS = re.compile(r'/api/(?:fo/.*|messages/fo-[A-Za-z0-9_-]{1,200})')
class InboxError(Exception):
    def __init__(self, message, status=409):
        super().__init__(message)
        self.status = status


def beeper(path, *, token=None, data=None, form=None):
    headers = {'Accept': 'application/json'}
    body = None
    method = 'GET'
    if data is not None:
        headers['Content-Type'] = 'application/json'
        body = json.dumps(data).encode()
        method = 'POST'
    if form is not None:
        headers['Content-Type'] = 'application/x-www-form-urlencoded'
        body = urlencode(form).encode()
        method = 'POST'
    if token:
        headers['Authorization'] = 'Bearer ' + token
    try:
        code, _, raw = SHARED_HTTP_POOL.request(
            BEEPER + path, method=method, headers=headers, body=body,
            timeout=12, max_bytes=16 * 1024 * 1024,
        )
    except HttpPoolError as error:
        if 'safety cap' in str(error):
            raise InboxError('Beeper returned an unexpectedly large response.', 502) from None
        raise URLError(str(error)) from error
    if code >= 400:
        raise HTTPError(BEEPER + path, code, f'HTTP {code}', {}, None)
    if code >= 300:
        raise URLError(f'Unexpected redirect HTTP {code}')
    return json.loads(raw) if raw else {}


def contact_id(value):
    return re.sub(r'[().\s-]', '', value).casefold() if '@' not in value else value.strip().casefold()


def status(label, detail='', ready=False):
    return {'label': label, 'detail': detail, 'ready': ready}


def message(text, identifier, outgoing, timestamp):
    return {'text': text, 'id': identifier, 'self': outgoing, 'timestamp': timestamp}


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
    def __init__(self, origin, frontend_origin=None, mac_messages=None, native_key=None, slack=None,
                 fo=None, open_url=None, static_dir=None, internal_host=None, no_fo=False):
        self.origin = origin
        # Behind Clovy's core with CLOVY_FO_CORE=1 the core serves Fo's account chats: this
        # service then has only the iMessage Fo.
        self.no_fo = no_fo
        # Behind Clovy's core the window uses `origin`, and the core reaches this
        # service on its own private loopback address. Both are accepted.
        self.hosts = {urlsplit(origin).netloc, internal_host} - {None}
        opener = 'open' if sys.platform == 'darwin' else 'xdg-open'
        self.open_url = open_url or (lambda url: subprocess.run([opener, url], check=False, timeout=10))
        self.static_dir = Path(static_dir).resolve() if static_dir else None
        self.write_origins = {origin, frontend_origin} - {None}
        self.mac_messages = mac_messages
        # The process secret the desktop shell sends with its sign-in steps.
        self.native_key = native_key
        self.slack = slack
        self.fo = fo
        self.session = secrets.token_urlsafe(32)
        self.token = None
        self.client_id = None
        self.flow = None
        self.fo_contact = ''
        self.chats = {}
        self.status_cache = None
        self.status_time = 0
        self.lock = threading.RLock()
        self.status_lock = threading.Lock()
        self.hub = BridgeHub()
        if fo:
            fo.on_change = self._on_fo_change
        if slack:
            slack.on_change = lambda event: self.hub.events.publish('slack', {'thread': event.get('thread')})
            self.hub.register(
                'slack', 'slack-socket-mode', ('threads', 'realtime'),
                slack.status,
                slack.stop,
            )
        if mac_messages:
            self.hub.register(
                'imessage', 'apple-messages-sqlite', ('chat', 'attachments', 'tapbacks'),
                lambda: {'platform': sys.platform, 'available': True},
            )

    def _on_fo_change(self):
        self.forget_status()
        self.hub.events.publish('fo')

    def forget_status(self):
        with self.lock:
            self.status_cache = None
        self.hub.events.publish('status')

    def connect_url(self):
        state = secrets.token_urlsafe(24)
        verifier = secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip('=')
        redirect = self.origin + '/oauth/callback'
        registration = beeper('/oauth/register', data={
            'client_name': 'Mossline', 'redirect_uris': [redirect], 'grant_types': ['authorization_code'],
            'response_types': ['code'], 'token_endpoint_auth_method': 'none',
        })
        client = registration['client_id']
        with self.lock:
            self.flow = (state, verifier, redirect, client, time.monotonic() + 300)
        query = urlencode({'response_type': 'code', 'client_id': client, 'redirect_uri': redirect,
                           'scope': 'read write', 'state': state, 'code_challenge': challenge,
                           'code_challenge_method': 'S256'})
        return BEEPER + '/oauth/authorize?' + query

    def finish_connection(self, params):
        with self.lock:
            flow = self.flow
            if not flow or time.monotonic() > flow[4] or not secrets.compare_digest(flow[0], params.get('state', [''])[0]):
                raise InboxError('Start a new Beeper authorization from Connections.', 400)
            self.flow = None
            if 'code' not in params:
                raise InboxError('Beeper authorization was declined.', 403)
            _, verifier, redirect, client, _ = flow
        token = beeper('/oauth/token', form={
            'grant_type': 'authorization_code', 'client_id': client, 'redirect_uri': redirect,
            'code_verifier': verifier, 'code': params['code'][0],
        })['access_token']
        self.disconnect()
        with self.lock:
            self.client_id = client
            self.token = token
            self.status_cache = None

    def disconnect(self):
        with self.lock:
            token, client_id = self.token, self.client_id
            self.token = self.client_id = self.status_cache = None
            self.chats.clear()
        if token:
            try:
                beeper('/oauth/revoke', form={'token': token, 'token_type_hint': 'access_token',
                                                'client_id': client_id})
            except HTTPError as error:
                error.close()
            except (URLError, TimeoutError, OSError):
                # Discard local access even when the desktop authority cannot be reached.
                pass

    def search_imessage(self, agent, accounts):
        exact = self.fo_contact if agent == 'fo' else ''
        search = exact or agent
        query = [('query', search), ('type', 'single'), ('limit', 40)]
        query.extend(('accountIDs', item) for item in accounts)
        results = beeper('/v1/chats/search?' + urlencode(query), token=self.token)['items']
        matches = set()
        for chat in results:
            if chat.get('accountID') not in accounts or chat.get('type') != 'single' or chat.get('isReadOnly'):
                continue
            others = [p for p in (chat.get('participants') or {}).get('items', []) if not p.get('isSelf')]
            if exact:
                values = [chat.get('title'), (chat.get('localChatID') or '').split(';')[-1]]
                values.extend(person.get(key) for person in others for key in ('phoneNumber', 'email', 'username'))
                found = any(contact_id(value) == exact for value in values if value)
            else:
                labels = [chat.get('title'), *(person.get('fullName') for person in others)]
                found = any(value.strip().casefold() in NAMES[agent] for value in labels if value)
            if found:
                matches.add(chat['id'])
        return matches.pop() if len(matches) == 1 else None

    def connections(self, force=False):
        found = self.local_connections(force)
        if not self.fo:
            return found
        # Fo's account chats are checked apart from the cache: a run that
        # starts or ends shows on the next check, not twelve seconds later.
        state, chats = self.fo.state()
        statuses = {**found['statuses'], **chats}
        if state['route'] == 'account' and not state['signedIn']:
            statuses['fo'] = status('Sign in to Fo', 'Open Connections and sign in with your Fo account.')
        return {**found, 'statuses': statuses, 'fo': state}

    def local_connections(self, force=False):
        with self.status_lock:
            now = time.monotonic()
            with self.lock:
                if not force and self.status_cache is not None:
                    waiting = any(state['label'] in {'Checking', 'Starting'}
                                  for state in self.status_cache['statuses'].values())
                    if now - self.status_time < (4 if waiting else 12):
                        return self.status_cache
                token = self.token
            statuses = {agent: status('Connect Beeper', 'Open Connections to authorize Beeper Desktop.')
                        for agent in NAMES}
            beeper_state = 'unauthorized'
            new_chats = {}
            if token:
                try:
                    accounts = beeper('/v1/accounts', token=token)
                    beeper_state = 'connected'
                    imessage = []
                    for account in accounts:
                        if account.get('status') != 'connected':
                            continue
                        connector = (account.get('bridge') or {}).get('type') or ''
                        descriptor = f'{account.get("network", "")} {connector}'.casefold()
                        if 'imessage' in descriptor:
                            imessage.append(account['accountID'])
                    for agent in () if self.mac_messages else NAMES:
                        chat = self.search_imessage(agent, imessage) if imessage else None
                        if chat:
                            new_chats[agent] = chat
                            statuses[agent] = status('Connected', ready=True)
                        elif imessage:
                            detail = ('Open Connections and enter the contact from Fo’s iMessage chat.'
                                      if agent == 'fo' else f'Confirm that your existing {agent.title()} chat appears in Beeper.')
                            statuses[agent] = status('Chat unresolved', detail)
                        else:
                            statuses[agent] = status('Connect iMessage', 'Add your iMessage account in Beeper Desktop.')
                except HTTPError as error:
                    error.close()
                    new_chats.clear()
                    beeper_state = 'unavailable'
                    for agent in NAMES:
                        statuses[agent] = status('Beeper unavailable', 'Check that Beeper Desktop is running and reauthorize in Connections.')
                except (URLError, TimeoutError, KeyError, ValueError, TypeError):
                    new_chats.clear()
                    beeper_state = 'unavailable'
                    for agent in NAMES:
                        statuses[agent] = status('Beeper unavailable', 'Check that Beeper Desktop is running and reauthorize in Connections.')
            if self.mac_messages:
                try:
                    checked = self.mac_messages.check(NAMES)
                except MessagesError as error:
                    checked = dict.fromkeys(NAMES, error)
                for agent, error in checked.items():
                    statuses[agent] = (
                        {**status('Needs setup', str(error)), 'canLink': error.can_link,
                         **({'needsAccess': True} if error.needs_access else {})}
                        if error else status('Connected', 'Syncing from Apple Messages on this Mac.', ready=True)
                    )
            result = {
                'statuses': statuses,
                'beeper': beeper_state,
            }
            with self.lock:
                self.chats.clear()
                self.chats.update(new_chats)
                self.status_time = now
                self.status_cache = result
            return result

    def conversation(self, agent):
        fo_chat = self.fo and FO_CHAT.fullmatch(agent)
        if fo_chat:
            return self.fo.history(fo_chat[1])
        if self.mac_messages and agent in NAMES:
            return self.mac_messages.history(agent)
        token, path = self.get_beeper_chat(agent)
        items = beeper(path, token=token)['items']
        return sorted((message(item['text'], item['id'], item.get('isSender', False), item.get('timestamp'))
                       for item in items if item.get('text') and not item.get('isDeleted') and not item.get('isHidden')),
                      key=lambda item: item['timestamp'] or '')

    def get_beeper_chat(self, agent):
        # Refresh outside self.lock and use local_connections() so Beeper lookups never
        # touch WajoFo.lock while holding Inbox.lock (preventing AB-BA deadlock).
        connection = self.local_connections()['statuses'][agent]
        with self.lock:
            chat = self.chats.get(agent)
            if not self.token or not chat:
                raise InboxError(connection['detail'] or 'The conversation is unavailable.')
            return self.token, '/v1/chats/' + quote(chat, safe='') + '/messages'

    def send(self, agent, text):
        if not isinstance(text, str) or len(text.strip()) > 10000 or not text.strip():
            raise InboxError('Enter a message between 1 and 10,000 characters.', 400)
        fo_chat = self.fo and FO_CHAT.fullmatch(agent)
        if fo_chat:
            self.fo.send(fo_chat[1], text.strip())
            return {'queued': False}
        if self.mac_messages and agent in NAMES:
            self.mac_messages.send(agent, text.strip())
            return {'queued': False}
        token, path = self.get_beeper_chat(agent)
        beeper(path, token=token, data={'text': text.strip()})
        self.hub.events.publish('messages', {'agent': agent})
        return {'queued': False}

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
        """The connections a bug report counts. Clovy's core serves Dot and Grok, and names
        how many of its Dots and Grok bots are ready in X-Clovy-Dot-Ready and
        X-Clovy-Grok-Ready; this service has neither. With CLOVY_FO_CORE=1 it serves Fo's
        account chats too, and names the ready ones in X-Clovy-Fo-Ready."""
        found = self.inbox.connections()

        def ready(header):
            raw = self.headers.get(header, '')
            return int(raw) if isinstance(raw, str) and raw.isascii() and raw.isdigit() and len(raw) <= 2 else 0

        dots, groks = ready('X-Clovy-Dot-Ready'), ready('X-Clovy-Grok-Ready')
        fos = ready('X-Clovy-Fo-Ready')
        core_fo = self.headers.get('X-Clovy-Fo-Ready') is not None
        statuses = {route: state for route, state in (found.get('statuses') or {}).items()
                    if route.split('-', 1)[0] not in ('dot', 'grok')
                    and not (core_fo and route.startswith('fo-'))}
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
        if self.inbox.no_fo and NO_FO_PATHS.fullmatch(url.path):
            self.json({'error': 'This inbox route does not exist.'}, 404)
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
            if self.command == 'GET' and url.path == '/oauth/callback':
                self.inbox.finish_connection(parse_qs(url.query))
                self.respond(200, 'text/plain; charset=utf-8', b'Beeper connected. Return to the Mossline tab.')
                return
            if self.command == 'POST' and url.path in ('/api/fo/native/start', '/api/fo/native/finish'):
                native_key = self.headers.get('X-Mossline-Native', '')
                if not self.inbox.native_key or not self.inbox.fo or not secrets.compare_digest(
                    native_key, self.inbox.native_key,
                ):
                    raise InboxError('Start Fo sign-in from the desktop app.', 403)
                if url.path.endswith('/start'):
                    self.json({'url': self.inbox.fo.begin_login()})
                else:
                    self.inbox.fo.finish_login(self.read_body().get('callback'))
                    self.json({'ok': True})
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
            slack = self.inbox.slack
            if slack and url.path.startswith('/api/slack/'):
                action = url.path.removeprefix('/api/slack/')
                query = parse_qs(url.query)
                cursor = query.get('cursor', [''])[0]
                if len(cursor) > 512:
                    raise InboxError('Invalid Slack history cursor.', 400)
                if self.command == 'GET' and action == 'status':
                    self.json({**slack.status(), 'manifest': SLACK_MANIFEST})
                    return
                if self.command == 'POST' and action == 'connect':
                    self.json(slack.connect(self.read_body()))
                    return
                if self.command == 'GET' and action == 'threads':
                    self.json(slack.threads(cursor))
                    return
                if self.command == 'GET' and action == 'updates':
                    since = query.get('after', ['0'])[0]
                    if not re.fullmatch(r'[0-9]{1,16}', since):
                        raise InboxError('Invalid Slack update cursor.', 400)
                    self.json(slack.updates(int(since)))
                    return
                root = action.removeprefix('threads/')
                compose_root = root.removesuffix('/composer')
                if (self.command == 'GET' and action.startswith('threads/')
                        and compose_root != root and SLACK_TIMESTAMP.fullmatch(compose_root)):
                    self.json(slack.composer(compose_root))
                    return
                if action.startswith('threads/') and SLACK_TIMESTAMP.fullmatch(root):
                    if self.command == 'GET':
                        after = query.get('afterTs', [''])[0]
                        if after and not SLACK_TIMESTAMP.fullmatch(after):
                            raise InboxError('Invalid Slack message timestamp.', 400)
                        self.json(slack.thread(root, cursor, after))
                    else:
                        self.json(slack.send(root, self.read_body().get('text')))
                    return
            if self.command == 'POST' and url.path == '/api/system/full-disk-access':
                self.read_body()
                if sys.platform != 'darwin':
                    raise InboxError('Full Disk Access settings are only available on macOS.', 400)
                self.inbox.open_url(FULL_DISK_ACCESS)
                self.json({'ok': True})
                return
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
            if self.inbox.fo and self.command == 'GET' and url.path == '/api/fo/inspector':
                fo_state, _ = self.inbox.fo.state()
                chats = fo_state.get('chats') or []
                self.json({
                    'route': fo_state.get('route', 'imessage'),
                    'accounts': fo_state.get('accounts') or [],
                    'pinnedChats': [c for c in chats if c.get('pinned')],
                    'totalChats': len(chats),
                })
                return
            fo = self.inbox.fo
            if fo and self.command == 'POST' and url.path == '/api/fo/route':
                fo.choose(self.read_body().get('route'))
                self.json({'route': fo.route})
                return
            if fo and self.command == 'POST' and url.path == '/api/fo/signout':
                self.read_body()
                fo.sign_out()
                self.json({'signedIn': False})
                return
            fo_removing = FO_REMOVE_ACCOUNT.fullmatch(url.path)
            if fo and self.command == 'POST' and fo_removing:
                self.read_body()
                result = fo.remove_account(fo_removing[1])
                self.inbox.forget_status()
                self.json(result)
                return
            if fo and self.command == 'POST' and url.path == '/api/fo/chats':
                body = self.read_body()
                account_id = body.get('accountId') if isinstance(body.get('accountId'), str) else None
                self.json(fo.new_chat(account_id=account_id))
                return
            if fo and self.command == 'GET' and url.path == '/api/fo/history':
                self.json({'chats': fo.all_chats(force=parse_qs(url.query).get('refresh') == ['1'])})
                return
            pinning = FO_PIN.fullmatch(url.path)
            if fo and self.command == 'POST' and pinning:
                pinned = self.read_body().get('pinned')
                if not isinstance(pinned, bool):
                    raise InboxError('Say whether to pin the chat.', 400)
                fo.pin(pinning[1], pinned)
                with self.inbox.lock:
                    self.inbox.status_cache = None
                self.json({'pinned': pinned})
                return
            if self.command == 'GET' and url.path == '/connect/beeper':
                self.respond(302, 'text/plain', b'', Location=self.inbox.connect_url())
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
            # A photo, file or link picture from an iMessage chat: drawn inline,
            # or opened on the Mac with the app that owns it.
            shared = re.fullmatch(r'/api/messages/([a-z]+)/attachments/([0-9]{1,12})(/open)?', url.path)
            if shared and self.inbox.mac_messages and shared[1] in NAMES:
                if self.command == 'GET' and not shared[3]:
                    self.respond(200, *self.inbox.mac_messages.attachment_image(shared[1], shared[2]))
                    return
                if self.command == 'POST' and shared[3]:
                    self.read_body()
                    self.json(self.inbox.mac_messages.open_attachment(shared[1], shared[2]))
                    return
            found = re.fullmatch(r'/api/messages/([A-Za-z0-9_-]+)', url.path)
            if found and (found[1] in NAMES or (self.inbox.fo and FO_CHAT.fullmatch(found[1]))):
                if self.command == 'GET':
                    self.json(self.inbox.conversation(found[1]))
                elif self.headers.get('Content-Type', '').lower().startswith('multipart/form-data'):
                    raise InboxError('This connection does not support sending attachments.', 415)
                else:
                    self.json(self.inbox.send(found[1], self.read_body().get('text')))
                return
            target = re.fullmatch(r'/api/target/([a-z]+)', url.path)
            if (self.command == 'POST' and target and target[1] in NAMES
                    and (self.inbox.mac_messages or target[1] == 'fo')):
                candidate = self.read_body().get('contact')
                normalized = contact_id(candidate) if isinstance(candidate, str) else ''
                if not re.fullmatch(r'\+[1-9][0-9]{6,14}|[^\s@]+@[^\s@]+\.[^\s@]+', normalized):
                    raise InboxError('Enter the iMessage phone number with a country code or the email address.', 400)
                with self.inbox.lock:
                    if self.inbox.mac_messages:
                        self.inbox.mac_messages.link(target[1], normalized)
                    else:
                        self.inbox.fo_contact = normalized
                    self.inbox.status_cache = None
                self.json({'saved': True})
                return
            if self.command == 'POST' and url.path == '/api/disconnect/beeper':
                self.inbox.disconnect()
                self.json({'disconnected': True})
                return
            self.json({'error': 'This inbox route does not exist.'}, 404)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except (InboxError, SlackError, FoError) as error:
            self.json({'error': str(error)}, error.status)
        except MessagesError as error:
            self.json({'error': str(error)}, 409)
        except HTTPError as error:
            code = error.code
            error.close()
            self.json({'error': f'Beeper returned HTTP {code}. Check the connection before trying again.'}, 502)
        except (URLError, TimeoutError, OSError, KeyError, ValueError):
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
    parser.add_argument('--mac-messages', action='store_true', help='Use local Apple Messages for Instinct and Fo.')
    parser.add_argument('--static-dir', help='Serve a built frontend dist/ directory on the same origin.')
    parser.add_argument('--no-fo', action='store_true',
                        help="Leave Fo's account chats to Clovy's core; keep only the iMessage Fo.")
    parser.add_argument('--watch-stdin', action='store_true', help='Shut down when stdin reaches EOF (parent exited).')
    args = parser.parse_args()
    if args.frontend_origin and not re.fullmatch(r'http://127\.0\.0\.1:[0-9]{1,5}', args.frontend_origin):
        parser.error('The frontend origin must be an exact http://127.0.0.1:PORT origin.')
    native_key = os.getenv('MOSS_DOT_NATIVE_KEY')
    # Clovy's core runs Slack's live socket; it serves the window on the public port.
    core = f'127.0.0.1:{args.public_port}' if args.public_port else None
    slack = SlackDirect(core=core, key=native_key) if native_key else None
    fo = WajoFo() if native_key and not args.no_fo else None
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
            MacMessages() if args.mac_messages else None, native_key, slack, fo,
            static_dir=args.static_dir,
            internal_host=f'127.0.0.1:{server.server_port}' if args.public_port else None,
            no_fo=args.no_fo,
        )
        server.inbox = inbox
        if slack:
            slack.start()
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
            inbox.disconnect()


if __name__ == '__main__':
    main()
