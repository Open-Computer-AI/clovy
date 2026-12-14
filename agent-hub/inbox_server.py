"""Serve the local Mossline inbox and its connector adapters."""

import argparse
import base64
from datetime import datetime, timezone
from email import policy
from email.parser import BytesParser
import hashlib
from http.cookies import CookieError, SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import sys
import threading
import time
from uuid import uuid4
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, quote, unquote, urlencode, urljoin, urlsplit
from urllib.request import Request, build_opener

import bug_report
from bridge_core import BridgeHub, HttpPoolError, NodeBridgeWorker, SHARED_HTTP_POOL
from dot_characters import CHARACTERS
from dot_matrix import ATTACHMENT_LIMIT, DOT_ROUTE, DotError, DotMatrix, NoRedirect
from dot_signin import DotSignIn, SignInError
from grok_nuncio import GrokError, INSTALLED, Nuncio, VOICE_TOOLS, cached_entry
from grok_signin import GrokSignIn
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
AGENTS = (*NAMES, 'dot', 'grok')
# What `--no-dot` turns away: every route that serves Dot's chats, accounts, sign-in or
# features. Clovy's core answers the ported ones before they reach this service.
NO_DOT_PATHS = re.compile(
    r'/api/(?:messages/dot(?:-[a-f0-9]{24})?(?:/.*)?|dot/.*|dot(?:-[a-f0-9]{24})?/.*)'
)
# System Settings, Privacy and Security, Full Disk Access & Microphone.
FULL_DISK_ACCESS = 'x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'
MICROPHONE_ACCESS = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'
FO_PIN = re.compile(r'/api/fo/chats/fo-([A-Za-z0-9_-]{1,200})/pin')
FO_REMOVE_ACCOUNT = re.compile(r'/api/fo/accounts/(primary|acct-[a-f0-9]{12})/remove')
GROK_REMOVE_ACCOUNT = re.compile(r'/api/grok/accounts/(acct-[a-f0-9]{12})/remove')
GROK_SIGN_IN_ROUTES = {('POST', '/api/grok/signin/start'): 'start',
                       ('GET', '/api/grok/signin/status'): 'status',
                       ('POST', '/api/grok/signin/open'): 'reopen',
                       ('POST', '/api/grok/signin/cancel'): 'cancel',
                       ('POST', '/api/grok/signin/signout'): 'sign_out',
                       ('GET', '/api/grok/signin/account'): 'account',
                       ('POST', '/api/grok/signin/check'): 'check'}
GROK_ROUTE = re.compile(r'grok-[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')


def is_grok_agent(value):
    """True for 'grok' or a secondary Grok bot route; False for anything else, of any type."""
    return isinstance(value, str) and (value == 'grok' or bool(GROK_ROUTE.fullmatch(value)))
GROK_VIEWER_ROUTE = re.compile(r'/grok-viewer/([A-Za-z0-9_-]{32})/(index\.html|(?:core|vendor)/(?:[\w-]+/)*[\w.-]+\.(?:js|wasm))')
NUNCIO_HEADER = re.compile(
    r'^\[(?:Project: [^\]\r\n]+? · )?Runtime: [^·\]\r\n]+'
    r'(?: · Session: [\w-]+:[^·\]\r\n]+)? · Job: [0-9a-fA-F]{8}\][ \t]'
)


# Dot sign-in with ChatGPT or the account on this Mac: native route -> DotSignIn method.
DOT_SIGN_IN_ROUTES = {
    '/api/dot/native/local': 'local',
    '/api/dot/native/import': 'import_local',
    '/api/dot/native/device/start': 'device_start',
    '/api/dot/native/device/status': 'device_status',
    '/api/dot/native/device/cancel': 'device_cancel',
    '/api/dot/native/device/open': 'device_open',
    '/api/dot/native/window/closed': 'window_closed',
}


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


AUTOMATION_ACTIONS = {'created': 'Created', 'updated': 'Updated', 'deleted': 'Deleted',
                      'disabled': 'Paused', 'enabled': 'Resumed'}


POSITIONAL_CARDS = {'connector', 'scm-connect'}
BOT_ROWS = {'reply', 'card', 'assistant-message'}


def grok_event(row):
    """Describe a transcript row that is not a chat message, or return None."""
    if row['kind'] == 'card' and row.get('open'):
        ask = row.get('ask')
        if not isinstance(ask, dict) or not isinstance(ask.get('type'), str):
            return None
        return ask.get('prompt') or ask.get('title') or ask.get('text'), {**ask, 'type': 'ask', 'ask': ask['type']}
    raw = row.get('raw') or {}
    message = row.get('message') or {}
    reply = row.get('reply') or {}
    if reply.get('type') == 'attachment' and isinstance(reply.get('fileName'), str):
        return reply['fileName'], {'type': 'file', 'name': reply['fileName']}
    if row['kind'] == 'card' and isinstance(message.get('widget'), dict):
        widget = message['widget']
        prompt = widget.get('prompt')
        if isinstance(prompt, str) and prompt:
            options = [option['label'] for option in (widget.get('options') or [])
                       if isinstance(option, dict) and isinstance(option.get('label'), str)]
            return prompt, {'type': 'choice', 'prompt': prompt, 'options': options}
    if row['kind'] == 'card' and isinstance(message.get('approval'), dict):
        approval = message['approval']
        title = approval.get('cardDescription')
        if isinstance(title, str) and title:
            return title, {'type': 'approval', 'title': title,
                           'target': approval.get('cardTarget', ''), 'status': approval.get('status', '')}
    if raw.get('kind') == 'voice-call' and isinstance(raw.get('call'), dict):
        call = raw['call']
        conversation = raw.get('conversation') if isinstance(raw.get('conversation'), dict) else {}
        return 'Voice call', {'type': 'call', 'durationMs': call.get('durationMs', 0),
                              'ending': call.get('ending', ''), 'turns': conversation.get('turns') or []}
    if raw.get('kind') == 'event' and isinstance(raw.get('event'), dict):
        ev = raw['event']
        name = ev.get('automationName')
        if isinstance(name, str) and name:
            action = AUTOMATION_ACTIONS.get(ev.get('action'), 'Changed')
            return f'{action} automation {name}', {'type': 'automation', 'action': action, 'name': name}
    if raw.get('kind') == 'notice' and isinstance(raw.get('text'), str):
        return raw['text'], {'type': 'notice'}
    return None


def grok_messages(entries, route=None):
    rows = [row for row in map(cached_entry, entries) if row]
    files, file_ids = {}, {}
    for row in rows:
        raw = row.get('raw') or {}
        if raw.get('kind') == 'user-attachment':
            key = raw.get('clientNonce') or row['entryId']
            files.setdefault(key, []).append(raw['file_name'])
            file_ids.setdefault(key, []).append(row['entryId'])
    # A connector card never records that it closed: it passes once the bot posts again.
    passed = {row['entryId'] for index, row in enumerate(rows)
              if row['kind'] == 'card' and row.get('open') and row.get('cardType') in POSITIONAL_CARDS
              and any(later['kind'] in BOT_ROWS for later in rows[index + 1:])}
    claimed = {row.get('clientNonce') for row in rows if row['kind'] == 'user-message'}
    output = []
    for row in rows:
        kind = row['kind']
        raw_time = row.get('timestampMs')
        timestamp = datetime.fromtimestamp(raw_time / 1000, timezone.utc).isoformat() if raw_time is not None else None
        raw = row.get('raw') or {}
        if raw.get('kind') == 'user-attachment':
            key = raw.get('clientNonce') or row['entryId']
            if key in claimed or file_ids.get(key, [None])[0] != row['entryId']:
                continue  # Shown on its message, or with the first file of its batch.
            names = files[key]
            output.append({**message(names[0], row['entryId'], True, timestamp), 'seq': row.get('seq'),
                           'attachment': True, 'attachmentName': names[0], 'attachmentNames': names,
                           'attachmentIds': file_ids[key]})
            continue
        if row['entryId'] in passed:
            continue
        outgoing = kind == 'user-message' and not row.get('fromAgent')
        text = row.get('content') if kind in {'user-message', 'assistant-message'} else (row.get('reply') or {}).get('content')
        event = None if text else grok_event(row)
        if event:
            text, event = event
        if not (isinstance(text, str) and text.strip()):
            continue
        item = message(text, row['entryId'], outgoing, timestamp)
        if row.get('seq') is not None:
            item['seq'] = row['seq']
        if event:
            item['event'] = event
        for key, field in (('fromAgent', 'from'), ('toAgent', 'to')):
            if row.get(key):
                agent = row[key]
                item[field] = {'id': route(agent['id']) if route else agent['id'], 'name': agent['name']}
        if outgoing:
            display_text = NUNCIO_HEADER.sub('', text, count=1)
            if display_text and display_text != text:
                item['displayText'] = display_text
            if row.get('clientNonce'):
                item['clientNonce'] = row['clientNonce']
            nonce = row.get('clientNonce')
            batch_names = list(files.get(nonce, []))
            if batch_names:
                names = batch_names
            elif row.get('attachmentName'):
                names = [row['attachmentName']]
            else:
                names = []
            if names:
                item.update(attachment=True, attachmentName=names[0], attachmentNames=names)
                if len(file_ids.get(nonce, [])) == len(names):
                    item['attachmentIds'] = file_ids[nonce]
        output.append(item)
    return output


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
    def __init__(self, origin, grokbot, grok_agent, frontend_origin=None, mac_messages=None,
                 dot=None, nuncio=None, dot_native_key=None, slack=None, fo=None, dot_signin=None,
                 grok_signin=None, open_url=None, static_dir=None, internal_host=None, no_dot=False):
        self.origin = origin
        # Behind Clovy's core with CLOVY_DOT_CORE=1 the core serves Dot itself: this
        # service then has no Dot at all, not even the legacy Beeper one.
        self.no_dot = no_dot
        # Behind Clovy's core the window uses `origin`, and the core reaches this
        # service on its own private loopback address. Both are accepted.
        self.hosts = {urlsplit(origin).netloc, internal_host} - {None}
        opener = 'open' if sys.platform == 'darwin' else 'xdg-open'
        self.open_url = open_url or (lambda url: subprocess.run([opener, url], check=False, timeout=10))
        self.static_dir = Path(static_dir).resolve() if static_dir else None
        self.write_origins = {origin, frontend_origin} - {None}
        self.grokbot = grokbot
        self.grok_agent = grok_agent
        self.mac_messages = mac_messages
        self.dot = dot
        self.nuncio = nuncio
        self.grok_signin = grok_signin
        self.dot_native_key = dot_native_key
        self.dot_signin = dot_signin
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
        self.grok_viewers = {}
        self.grok_voice = None
        self.grok_voice_attempt = 0
        self.hub = BridgeHub()
        if dot:
            dot.on_linked = self.forget_status
            self.hub.register(
                'dot', 'matrix-synapse', ('chat', 'attachments', 'voice', 'computer', 'profiles'),
                lambda: {'accounts': len(dot.connections()), 'ready': any(c.get('ready') for c in dot.connections().values())},
                dot.stop,
            )
        if nuncio:
            nuncio.on_change = lambda route: self.hub.events.publish('grok', {'agent': route})
            self.hub.register(
                'grok', 'nuncio-rpc', ('chat', 'attachments', 'voice', 'computer', 'profiles', 'cards'),
                lambda: {'bots': len(nuncio.bots), 'ready': bool(nuncio.agent)},
                nuncio.stop,
            )
        if fo:
            fo.on_change = self._on_fo_change
            self.hub.register(
                'fo', 'wajo-sse', ('chat', 'multi-thread', 'pinning'),
                lambda: {'signedIn': bool(fo.status().get('signedIn'))},
            )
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

    def start_grok_voice(self, route, *, voice=None, language=None):
        if not self.nuncio:
            raise InboxError('Set up the signed-in Nuncio CLI first.')
        # One call per Clovy session, and the newest start wins: a call whose
        # page reloaded or was cancelled mid-connect never sends /end, so it
        # must not block the next call until its credential expires.
        with self.lock:
            self.grok_voice_attempt += 1
            attempt = self.grok_voice_attempt
            self.grok_voice = None
        kwargs = {}
        if voice:
            kwargs['voice'] = voice
        if language:
            kwargs['language'] = language
        prepared = self.nuncio.voice_session(route, **kwargs)
        credential = prepared['credential']
        session = prepared['session']
        agent = prepared['agentId']
        expires_at = float(credential.get('expiresAtUnixSeconds', 0))
        if (not isinstance(credential.get('clientSecret'), str) or not credential['clientSecret']
                or not isinstance(credential.get('websocketUrl'), str)
                or not isinstance(credential.get('model'), str) or expires_at <= time.time() + 5
                or not isinstance(session.get('instructions'), str)
                or not isinstance(session.get('tools'), list)):
            raise InboxError('Grok did not return a usable voice session.', 502)
        supported = {'end_the_call', *VOICE_TOOLS}
        declarations = [tool for tool in session['tools'] if isinstance(tool, dict)
                        and tool.get('name') in supported]
        tools = {tool['name'] for tool in declarations if tool['name'] in VOICE_TOOLS}
        instructions = session['instructions'].rstrip() + (
            '\n\nUse only tools included in this voice session. Other native tools are unavailable.'
        )
        call_id = str(uuid4())
        with self.nuncio.lock:
            if agent not in self.nuncio.bots or self.nuncio.resolve(route) != agent:
                raise InboxError('This bot changed while Grok voice was starting.', 409)
        with self.lock:
            if attempt != self.grok_voice_attempt:
                raise InboxError('A newer Grok voice call replaced this one.', 409)
            self.grok_voice = {
                'agentId': agent, 'route': route, 'callId': call_id, 'expiresAt': expires_at,
                'tools': tools, 'toolCalls': set(),
            }
        greeting = session.get('greeting')
        grace = session.get('userFirstGraceMs')
        return {
            'callId': call_id,
            'credential': credential,
            'session': {
                'instructions': instructions, 'tools': declarations,
                **({'voice': session['voice']} if isinstance(session.get('voice'), str) else {}),
                **({'greeting': greeting[:8000]} if isinstance(greeting, str) and greeting else {}),
                **({'userFirstGraceMs': min(max(int(grace), 0), 10000)}
                   if type(grace) in {int, float} else {}),
            },
        }

    def grok_voice_tool(self, body):
        call_id = body.get('callId')
        tool_call_id = body.get('toolCallId')
        name = body.get('name')
        tool_input = body.get('input')
        if (not isinstance(call_id, str) or not re.fullmatch(r'[0-9a-f-]{36}', call_id)
                or not isinstance(tool_call_id, str) or not re.fullmatch(r'[A-Za-z0-9_-]{1,200}', tool_call_id)
                or not isinstance(name, str) or not re.fullmatch(r'[A-Za-z0-9_-]{1,64}', name)
                or not isinstance(tool_input, dict)
                or len(json.dumps(tool_input, ensure_ascii=False).encode()) > 60000):
            raise InboxError('The Grok voice tool request is invalid.', 400)
        with self.lock:
            active = self.grok_voice
            if not active or time.time() >= active['expiresAt']:
                self.grok_voice = None
                raise InboxError('This Grok voice call has expired.', 409)
            if call_id != active['callId']:
                raise InboxError('This Grok voice call is no longer active.', 409)
            if name not in active['tools']:
                raise InboxError('Grok requested a tool that this bot did not declare.', 403)
            if tool_call_id in active['toolCalls']:
                raise InboxError('This Grok voice tool call was already handled.', 409)
            if len(active['toolCalls']) >= 512:
                raise InboxError('This Grok voice call has reached its tool limit.', 429)
            active['toolCalls'].add(tool_call_id)
            agent = active['agentId']
        return self.nuncio.voice_tool(agent, call_id, name, tool_input)

    def end_grok_voice(self, call_id):
        if not isinstance(call_id, str):
            raise InboxError('The Grok voice call ID is invalid.', 400)
        with self.lock:
            if self.grok_voice and secrets.compare_digest(self.grok_voice['callId'], call_id):
                self.grok_voice = None
        return {'ended': True}

    def open_grok_computer(self):
        viewer = self.nuncio.computer()
        key = secrets.token_urlsafe(24)
        with self.lock:
            now = time.monotonic()
            self.grok_viewers = {item: entry for item, entry in list(self.grok_viewers.items())[-7:]
                                 if now < entry[0]}
            self.grok_viewers[key] = (now + 300, viewer)
        port = urlsplit(self.origin).port
        # Serve the proxied VNC viewer on `localhost` rather than `127.0.0.1` so remote
        # cursorvm JS cannot share Clovy's origin, cookies, or local write permissions.
        return f'http://localhost:{port}/grok-viewer/{key}/index.html' if port else f'/grok-viewer/{key}/index.html'

    def grok_computer_asset(self, key, path):
        with self.lock:
            entry = self.grok_viewers.get(key)
        if not entry or time.monotonic() >= entry[0]:
            raise InboxError('This Grok viewer has expired.', 404)
        viewer = urlsplit(entry[1])
        params = parse_qs(viewer.query)
        if path == 'index.html':
            socket = urlsplit(urljoin(viewer.geturl(), params['path'][0]))._replace(scheme='wss', fragment='')
            # The isolated page keeps the upstream credential out of the Clovy interface.
            address = json.dumps(socket.geturl()).replace('<', '\\u003c')
            page = """<!doctype html><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Grok computer</title>
<style>
html,body,#desktop{width:100%;height:100%;margin:0;background:#171717}
#status{position:absolute;inset:0;display:grid;place-items:center;font:14px system-ui;color:#eee;pointer-events:none}
#status[hidden]{display:none}
</style><div id="desktop"></div><div role="status" id="status">Connecting to Grok’s computer…</div>
<script type="module">
const status = document.getElementById("status");
try {
    status.textContent = "Loading Grok’s viewer…";
    const {default: RFB} = await import("./core/rfb.js");
    status.textContent = "Connecting to Grok’s computer…";
    const rfb = new RFB(document.getElementById("desktop"), SOCKET, {shared: true});
    rfb.viewOnly = true;
    rfb.scaleViewport = true;
    rfb.addEventListener("connect", () => { status.hidden = true; });
    rfb.addEventListener("disconnect", () => {
        status.textContent = "Grok’s computer disconnected. Go back to chat to reopen it.";
        status.hidden = false;
    });
} catch {
    status.textContent = "Could not load Grok’s viewer. Go back to chat to reopen it.";
}
</script>""".replace('SOCKET', address)
            return 'text/html; charset=utf-8', page.encode()

        source = urlsplit(urljoin(viewer.geturl(), path))
        if source.netloc != viewer.netloc or source.scheme != 'https':
            raise InboxError('Unknown Grok viewer asset.', 404)
        source = source._replace(query=urlencode({'network_token': params['network_token'][0]}), fragment='')
        with build_opener(NoRedirect()).open(source.geturl(), timeout=8) as response:
            data = response.read((4 << 20) + 1)
        if len(data) > 4 << 20:
            raise InboxError('Grok viewer asset is too large.', 502)
        return ('application/wasm' if path.endswith('.wasm') else 'text/javascript; charset=utf-8'), data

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
                    waiting = any(state['label'] in {'Checking', 'Starting', 'Waiting for Dot'}
                                  for state in self.status_cache['statuses'].values())
                    if now - self.status_time < (4 if waiting else 12):
                        return self.status_cache
                token = self.token
            legacy_dot = () if self.dot or self.no_dot else ('dot',)
            statuses = {agent: status('Connect Beeper', 'Open Connections to authorize Beeper Desktop.')
                        for agent in (*NAMES, *(() if self.no_dot else ('dot',)))}
            statuses['grok'] = status('Nuncio configured', ready=True) if self.grokbot else status('Set up Nuncio', 'Start the local service with a Nuncio CLI path to enable Grok Bot.')
            grok_bots = []
            if self.nuncio:
                statuses['grok'] = status(*self.nuncio.connection(force))
                grok_bots = self.nuncio.roster()
                for bot in grok_bots:
                    statuses[bot['id']] = {
                        **status('Connected', 'Using your existing local Nuncio sign-in.', True),
                        'feed': bool(self.nuncio.node),
                    }
                    if self.attachment_limit(bot['id']):
                        statuses[bot['id']]['attachmentLimit'] = ATTACHMENT_LIMIT
            if self.dot:
                accounts = self.dot.connections()
                numbers = self.dot.account_numbers(accounts)
                dot_lock = getattr(self.dot, 'accounts_lock', None)
                if dot_lock:
                    with dot_lock:
                        login_routes = set(self.dot.login_routes)
                else:
                    login_routes = set(self.dot.login_routes)
                for route in sorted(accounts, key=lambda route: numbers.get(route, 0)):
                    index = numbers.get(route, 1)
                    target, connection = accounts[route]
                    entry = statuses[route] = status(*connection)
                    entry['dotNumber'] = index
                    if route in login_routes:
                        entry['canRemove'] = True
                    if entry['ready']:
                        entry['dotProfile'] = target.profile()
                        entry['dotComputer'] = target.computer_available
                        entry['dotLive'] = True
                        entry['attachmentLimit'] = ATTACHMENT_LIMIT
                        if target.older_available:
                            entry['older'] = True
                            entry['archiveKey'] = target.archive_key()
                    if index > 1:
                        entry.setdefault('dotProfile', {})['accountLabel'] = f'Account {index}'
            beeper_state = 'unauthorized'
            new_chats = {}
            if token:
                try:
                    accounts = beeper('/v1/accounts', token=token)
                    beeper_state = 'connected'
                    imessage = []
                    dots = []
                    for account in accounts:
                        if account.get('status') != 'connected':
                            continue
                        connector = (account.get('bridge') or {}).get('type') or ''
                        descriptor = f'{account.get("network", "")} {connector}'.casefold()
                        if 'imessage' in descriptor:
                            imessage.append(account['accountID'])
                        if 'chatgpt' in descriptor or 'dots' in descriptor:
                            dots.append(account['accountID'])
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
                    if legacy_dot:
                        statuses['dot'] = status('Connect Dot', 'Sign in under ChatGPT Dots in Beeper Desktop.')
                    if legacy_dot and len(dots) == 1:
                        params = urlencode({'accountIDs': dots[0], 'limit': 10})
                        chats = beeper('/v1/chats?' + params, token=token)['items']
                        direct = [chat for chat in chats if chat.get('type') == 'single' and not chat.get('isReadOnly') and chat.get('accountID') == dots[0]]
                        if len(direct) == 1:
                            new_chats['dot'] = direct[0]['id']
                            statuses['dot'] = status('Connected', ready=True)
                        else:
                            statuses['dot'] = status('Chat unresolved', 'Open your primary Dot in Beeper to confirm the target conversation.')
                except HTTPError as error:
                    error.close()
                    new_chats.clear()
                    beeper_state = 'unavailable'
                    for agent in (*NAMES, *legacy_dot):
                        statuses[agent] = status('Beeper unavailable', 'Check that Beeper Desktop is running and reauthorize in Connections.')
                except (URLError, TimeoutError, KeyError, ValueError, TypeError):
                    new_chats.clear()
                    beeper_state = 'unavailable'
                    for agent in (*NAMES, *legacy_dot):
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
                'grokBots': grok_bots,
                'grokAccounts': self.nuncio.accounts_summary() if self.nuncio else [],
            }
            with self.lock:
                self.chats.clear()
                self.chats.update(new_chats)
                self.status_time = now
                self.status_cache = result
            return result

    def grok(self, command, *arguments, route='grok'):
        if self.nuncio:
            return self.nuncio.run(command, *arguments, route=route)
        if not self.grokbot or route != 'grok':
            raise InboxError('Set up the signed-in Nuncio CLI first.')
        selector = ['--agent', self.grok_agent] if self.grok_agent else []
        try:
            completed = subprocess.run([self.grokbot, command, '--json', *selector, *arguments],
                                       cwd=ROOT, capture_output=True, text=True, timeout=20, check=True)
            return json.loads(completed.stdout)
        except subprocess.TimeoutExpired as error:
            action = 'Check the Grok conversation before retrying.' if command == 'send' else 'Try refreshing the conversation.'
            raise InboxError('Nuncio timed out. ' + action, 504) from error
        except (subprocess.CalledProcessError, OSError, ValueError) as error:
            if command == 'send':
                raise InboxError('Nuncio returned an error. Check the Grok conversation before retrying.', 502) from error
            raise InboxError('Nuncio returned an error. Check its sign-in and Grok usage.', 502) from error

    def conversation(self, agent):
        fo_chat = self.fo and FO_CHAT.fullmatch(agent)
        if fo_chat:
            return self.fo.history(fo_chat[1])
        if self.mac_messages and agent in NAMES:
            return self.mac_messages.history(agent)
        if self.dot and DOT_ROUTE.fullmatch(agent):
            try:
                return self.dot.conversation(agent).history()
            except (OSError, ValueError, KeyError) as error:
                raise DotError('Could not refresh the Dot conversation.') from error
        if agent == 'grok' or GROK_ROUTE.fullmatch(agent):
            entries = self.nuncio.live_entries(agent) if self.nuncio else None
            return grok_messages(self.grok('tail', '-n', '50', route=agent)['entries'] if entries is None else entries,
                                 self.nuncio.route if self.nuncio else None)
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

    def attachment_limit(self, agent):
        if self.dot and DOT_ROUTE.fullmatch(agent):
            return ATTACHMENT_LIMIT
        if self.nuncio and self.nuncio.node and (agent == 'grok' or GROK_ROUTE.fullmatch(agent)):
            return ATTACHMENT_LIMIT
        return 0

    def send(self, agent, text, attachment=None):
        if attachment and not self.attachment_limit(agent):
            raise InboxError('This connection does not support sending attachments.', 415)
        if not isinstance(text, str) or len(text.strip()) > 10000 or (not text.strip() and not attachment):
            raise InboxError('Enter a message between 1 and 10,000 characters.', 400)
        fo_chat = self.fo and FO_CHAT.fullmatch(agent)
        if fo_chat:
            self.fo.send(fo_chat[1], text.strip())
            return {'queued': False}
        if self.mac_messages and agent in NAMES:
            self.mac_messages.send(agent, text.strip())
            return {'queued': False}
        if self.dot and DOT_ROUTE.fullmatch(agent):
            try:
                target = self.dot.conversation(agent)
                if attachment:
                    target.send(text.strip(), attachment)
                else:
                    target.send(text.strip())
            except (OSError, ValueError, KeyError) as error:
                raise DotError('Dot delivery is unconfirmed. Check the conversation before retrying.') from error
            return {'queued': False}
        if agent == 'grok' or GROK_ROUTE.fullmatch(agent):
            if attachment:
                return self.nuncio.send_attachment(agent, text.strip(), attachment)
            response = self.grok('send', '--', text.strip(), route=agent)
            receipt = {'queued': bool(response.get('queued'))}
            if response.get('sentMessageId'):
                receipt['sentMessageId'] = response['sentMessageId']
            return receipt
        token, path = self.get_beeper_chat(agent)
        beeper(path, token=token, data={'text': text.strip()})
        self.hub.events.publish('messages', {'agent': agent})
        return {'queued': False}

    def transcribe(self, payload):
        """Transcribe recorded speech using the user's connected ChatGPT (Dot) or Grok accounts.

        Routes automatically so EVERY agent (Dot, Grok Bot, Fo, Instinct, Boardy) can dictate:
        - Grok chats try Grok's native grok-transcribe first, then fall back to ChatGPT/Dot.
        - Dot, Fo, Instinct, and Boardy try ChatGPT/Dot /backend-api/transcribe first, then Grok.
        """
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

        is_grok_agent = agent == 'grok' or bool(GROK_ROUTE.fullmatch(agent))
        order = ('grok', 'chatgpt') if is_grok_agent else ('chatgpt', 'grok')
        errors = []

        for provider in order:
            if provider == 'chatgpt' and self.dot and wav_bytes:
                try:
                    dot_route = agent if DOT_ROUTE.fullmatch(agent) else None
                    return self.dot.transcribe(wav_bytes, route=dot_route, language=language)
                except DotError as error:
                    errors.append(str(error))
            elif provider == 'grok' and self.nuncio and pcm_b64:
                try:
                    grok_route = agent if is_grok_agent else 'grok'
                    return self.nuncio.transcribe(pcm_b64, route=grok_route, language=language)
                except GrokError as error:
                    errors.append(str(error))

        detail = errors[0] if errors else 'Connect a Dot (ChatGPT) or Grok account to transcribe speech.'
        raise InboxError(detail, 503)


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
        """The connections a bug report counts. With --no-dot, Clovy's core serves Dot and
        names how many of its Dots are ready in X-Clovy-Dot-Ready; Agent Hub has none."""
        found = self.inbox.connections()
        if not self.inbox.no_dot:
            return found
        raw = self.headers.get('X-Clovy-Dot-Ready', '')
        ready = int(raw) if isinstance(raw, str) and raw.isascii() and raw.isdigit() and len(raw) <= 2 else 0
        if not 0 < ready <= 64:
            return found
        statuses = {route: state for route, state in (found.get('statuses') or {}).items()
                    if route.split('-', 1)[0] != 'dot'}
        statuses.update({f'dot-core-{index}': {'ready': True} for index in range(ready)})
        return {**found, 'statuses': statuses}

    def do_GET(self):
        self.route()

    def do_HEAD(self):
        self.route()

    def do_POST(self):
        self.route()

    def route(self):
        url = urlsplit(self.path)
        origin_parts = urlsplit(self.inbox.origin)
        port = origin_parts.port
        host = self.headers.get('Host')
        if port and host == f'localhost:{port}':
            asset = GROK_VIEWER_ROUTE.fullmatch(url.path)
            if self.command not in ('GET', 'HEAD') or not asset or not self.inbox.nuncio:
                self.json({'error': 'Open the Grok viewer from Clovy.'}, 404)
                return
            try:
                kind, data = self.inbox.grok_computer_asset(*asset.groups())
            except InboxError as error:
                self.json({'error': str(error)}, error.status)
                return
            except HTTPError as error:
                error.close()
                self.json({'error': 'Grok viewer asset unavailable.'}, 502)
                return
            except (OSError, ValueError, KeyError):
                self.json({'error': 'Grok viewer asset unavailable.'}, 502)
                return
            allowed = ' '.join(sorted(self.inbox.write_origins))
            self.respond(
                200, kind, data,
                csp=(
                    "default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; "
                    "style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; "
                    "connect-src 'self' wss://*.cursorvm.com; worker-src 'self' blob:; "
                    f"frame-ancestors 'self' {allowed}; base-uri 'none'; form-action 'none'"
                ),
                Cross_Origin_Opener_Policy='same-origin',
                Cross_Origin_Embedder_Policy='require-corp',
                Cross_Origin_Resource_Policy='same-origin',
            )
            return
        if self.headers.get('Host') not in self.inbox.hosts:
            self.json({'error': 'Open the inbox using its loopback URL.'}, 403)
            return
        if self.inbox.no_dot and NO_DOT_PATHS.fullmatch(url.path):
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
            if self.command == 'POST' and url.path in ('/api/dot/native/start', '/api/dot/native/finish'):
                native_key = self.headers.get('X-Mossline-Native', '')
                if not self.inbox.dot_native_key or not self.inbox.dot or not secrets.compare_digest(
                    native_key, self.inbox.dot_native_key,
                ):
                    raise InboxError('Start Dot sign-in from the desktop app.', 403)
                if url.path.endswith('/start'):
                    self.inbox.dot.begin_login()
                else:
                    body = self.read_body()
                    self.inbox.dot.finish_login(body.get('accessToken'), body.get('sessionToken'))
                    with self.inbox.lock:
                        self.inbox.status_cache = None
                self.json({'ok': True})
                return
            if self.command == 'POST' and url.path in DOT_SIGN_IN_ROUTES:
                native_key = self.headers.get('X-Mossline-Native', '')
                if not self.inbox.dot_native_key or not self.inbox.dot_signin or not secrets.compare_digest(
                    native_key, self.inbox.dot_native_key,
                ):
                    raise InboxError('Start Dot sign-in from the desktop app.', 403)
                result = getattr(self.inbox.dot_signin, DOT_SIGN_IN_ROUTES[url.path])()
                if url.path.endswith('/import') or result.get('state') == 'linked':
                    with self.inbox.lock:
                        self.inbox.status_cache = None
                self.json(result)
                return
            if self.command == 'POST' and url.path in ('/api/fo/native/start', '/api/fo/native/finish'):
                native_key = self.headers.get('X-Mossline-Native', '')
                if not self.inbox.dot_native_key or not self.inbox.fo or not secrets.compare_digest(
                    native_key, self.inbox.dot_native_key,
                ):
                    raise InboxError('Start Fo sign-in from the desktop app.', 403)
                if url.path.endswith('/start'):
                    self.json({'url': self.inbox.fo.begin_login()})
                else:
                    self.inbox.fo.finish_login(self.read_body().get('callback'))
                    self.json({'ok': True})
                return
            if self.command == 'GET' and url.path == '/api/dot-character/entry':
                entry = CHARACTERS.engine_entry()
                self.json({
                    'available': bool(entry),
                    'frameUrl': f'/api/dot-character/{entry}' if entry else None,
                    'characters': CHARACTERS.list(),
                    'appearances': CHARACTERS.appearances(),
                })
                return
            if self.command == 'GET' and url.path.startswith('/api/dot-character/'):
                rel = url.path[len('/api/dot-character/'):]
                asset = CHARACTERS.engine_file(rel)
                if asset:
                    self.respond(
                        200, asset[0], asset[1],
                        cache_control='private, max-age=300',
                        csp=(
                            "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; "
                            "style-src 'self'; connect-src 'self'; worker-src 'self'; "
                            "img-src 'self' data: blob:; base-uri 'none'; frame-ancestors 'self'"
                        ),
                        Cross_Origin_Opener_Policy='same-origin',
                        Cross_Origin_Embedder_Policy='require-corp',
                        Cross_Origin_Resource_Policy='same-origin',
                    )
                else:
                    self.json({'error': 'Character engine asset is not available.'}, 404)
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
            nuncio = self.inbox.nuncio
            if self.command == 'GET' and url.path == '/api/grok/accounts':
                self.json({'accounts': nuncio.accounts_summary() if nuncio else []})
                return
            if not nuncio and not getattr(self.inbox, 'grok_signin', None) and self.command == 'GET' and url.path == '/api/grok/signin/account':
                self.json({'source': 'none'})
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/accounts/add/start':
                self.read_body()
                self.json(nuncio.add_account_start())
                return
            if nuncio and self.command == 'GET' and url.path == '/api/grok/accounts/add/status':
                state = nuncio.add_account_status()
                if state.get('state') == 'linked':
                    self.inbox.forget_status()
                self.json(state)
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/accounts/add/open':
                self.read_body()
                self.json(nuncio.add_account_open())
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/accounts/add/cancel':
                self.read_body()
                self.json(nuncio.add_account_cancel())
                return
            grok_removing = GROK_REMOVE_ACCOUNT.fullmatch(url.path)
            if nuncio and self.command == 'POST' and grok_removing:
                self.read_body()
                result = nuncio.remove_account(grok_removing[1])
                self.inbox.forget_status()
                self.json(result)
                return
            grok_signin = self.inbox.grok_signin
            grok_action = GROK_SIGN_IN_ROUTES.get((self.command, url.path))
            if grok_signin and grok_action:
                if self.command == 'POST':
                    self.read_body()
                state = getattr(grok_signin, grok_action)()
                if state.get('state') == 'linked' or grok_action in ('sign_out', 'check'):
                    self.inbox.forget_status()
                self.json(state)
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
            if nuncio and self.command == 'GET' and url.path == '/api/grok/inspector':
                agent = parse_qs(url.query).get('agent', ['grok'])[0]
                if agent != 'grok' and not GROK_ROUTE.fullmatch(agent):
                    raise InboxError('Unknown Grok bot.', 400)
                self.json(nuncio.inspector(agent))
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/routines/toggle':
                body = self.read_body()
                agent = body.get('agent', 'grok')
                auto_id = body.get('automationId', '')
                if not isinstance(auto_id, str) or not auto_id or not is_grok_agent(agent):
                    raise InboxError('Choose a valid routine to toggle.', 400)
                self.json(nuncio.toggle_routine(agent, auto_id, bool(body.get('enabled'))))
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/routines/delete':
                body = self.read_body()
                agent = body.get('agent', 'grok')
                auto_id = body.get('automationId', '')
                if not isinstance(auto_id, str) or not auto_id or not is_grok_agent(agent):
                    raise InboxError('Choose a valid routine to delete.', 400)
                self.json(nuncio.delete_routine(agent, auto_id))
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/files/delete':
                body = self.read_body()
                agent = body.get('agent', 'grok')
                section = body.get('section', 'team')
                name = body.get('name', '')
                path = body.get('path', '')
                if section not in ('team', 'only-you') or not isinstance(name, str) or not name or not is_grok_agent(agent):
                    raise InboxError('Choose a valid file to delete.', 400)
                self.json(nuncio.delete_file(agent, section, name, path if isinstance(path, str) else ''))
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/interrupt':
                body = self.read_body()
                agent = body.get('agent', 'grok')
                if not is_grok_agent(agent):
                    raise InboxError('Unknown Grok bot.', 400)
                self.json(nuncio.interrupt(agent))
                return
            if nuncio and self.command == 'POST' and url.path == '/api/grok/voice/set':
                body = self.read_body()
                agent = body.get('agent', 'grok')
                voice = body.get('voice', '')
                if not isinstance(voice, str) or not voice or not is_grok_agent(agent):
                    raise InboxError('Choose a valid Grok voice.', 400)
                self.json(nuncio.set_voice(agent, voice))
                return
            dot_inspector = re.fullmatch(r'/api/(dot(?:-[a-f0-9]{24})?)/(inspector|computer/wake|pause)', url.path)
            if dot_inspector and self.inbox.dot:
                dot_route, kind = dot_inspector[1], dot_inspector[2]
                conv = self.inbox.dot.conversation(dot_route)
                if self.command == 'GET' and kind == 'inspector':
                    self.json(conv.inspector())
                    return
                if self.command == 'POST' and kind == 'computer/wake':
                    self.read_body()
                    self.json(conv.environment_status(wake=True))
                    return
                if self.command == 'POST' and kind == 'pause':
                    body = self.read_body()
                    self.json(conv.set_paused(bool(body.get('paused'))))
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
            removing = re.fullmatch(r'/api/dot/accounts/(dot(?:-[a-f0-9]{24})?)/remove', url.path)
            if self.command == 'POST' and removing and self.inbox.dot:
                self.read_body()
                result = self.inbox.dot.remove_account(removing[1])
                with self.inbox.lock:
                    self.inbox.status_cache = None
                self.json(result)
                return
            if self.command == 'GET' and url.path == '/api/dot/updates' and self.inbox.dot:
                since = parse_qs(url.query).get('since', [''])[0]
                if len(since) > 512:
                    raise InboxError('The Dot live sync cursor is invalid.', 400)
                self.json(self.inbox.dot.updates(since))
                return
            portrait = re.fullmatch(r'/api/dot-characters/([a-z0-9_]{1,40})\.png', url.path)
            if self.command == 'GET' and portrait:
                image = CHARACTERS.portrait(portrait[1])
                if image:
                    self.respond(200, 'image/png', image, cache_control='private, max-age=300')
                else:
                    self.json({'error': 'That character is not available.'}, 404)
                return
            dot_path = re.fullmatch(r'/api/(dot(?:-[a-f0-9]{24})?)/(older|archive|computer|profile|card|file|kept-character|working-status|voice/(?:start|attach|stop)|avatar/[a-f0-9]{64})', url.path)
            if dot_path and self.inbox.dot:
                target = self.inbox.dot.conversation(dot_path[1])
                action = dot_path[2]
                if self.command == 'GET' and action == 'older':
                    before = parse_qs(url.query).get('before', [''])[0]
                    self.json(target.older(before))
                    return
                if self.command == 'GET' and action == 'archive':
                    self.json(target.cached_history())
                    return
                if self.command == 'POST' and action == 'computer':
                    self.json(target.computer(self.read_body().get('offer')))
                    return
                if self.command == 'POST' and action.startswith('voice/'):
                    self.json(target.voice(action.split('/')[1], self.read_body()))
                    return
                if self.command == 'POST' and action == 'card':
                    body = self.read_body()
                    if (not set(body) <= {'entryId', 'action', 'value'} or not isinstance(body.get('entryId'), str)
                            or body.get('action') not in {'answer', 'dismiss', 'approve', 'session', 'always', 'deny'}
                            or not isinstance(body.get('value', ''), str)):
                        raise InboxError('That answer is not one Clovy can send.', 400)
                    self.json(target.answer_card(body['entryId'], body['action'], body.get('value')))
                    return
                if self.command == 'POST' and action == 'file':
                    body = self.read_body()
                    if set(body) != {'entryId'} or not isinstance(body['entryId'], str):
                        raise InboxError('Choose one file to open.', 400)
                    self.json(target.open_file(body['entryId']))
                    return
                if action == 'profile':
                    change = self.read_body() if self.command == 'POST' else None
                    self.json(target.editable_profile(change, cached=change is None))
                    return
                if self.command == 'GET' and action == 'working-status':
                    self.json(target.working_status())
                    return
                if self.command == 'GET' and action == 'kept-character':
                    picture = target.kept_picture()
                    if picture:
                        self.respond(200, *picture)
                    else:
                        self.json({'error': 'Your own character is not available.'}, 404)
                    return
                if self.command == 'GET' and action.startswith('avatar/'):
                    avatar = target.avatar(action.split('/')[1])
                    if avatar:
                        self.respond(200, *avatar)
                    else:
                        self.json({'error': 'The Dot avatar is unavailable.'}, 404)
                    return
            if self.command == 'GET' and url.path == '/api/dot/activity' and self.inbox.dot:
                params = parse_qs(url.query)
                key = params.get('key', [''])[0]
                since = params.get('since', [''])[0]
                update = self.inbox.dot.activity(key, since)
                if update is None:
                    self.json({'error': 'The linked Dot changed.'}, 409)
                else:
                    self.json(update)
                return
            if self.command == 'GET' and url.path == '/api/grok/updates' and self.inbox.nuncio:
                raw_after = parse_qs(url.query).get('after', ['-1'])[0]
                try:
                    after = int(raw_after)
                except ValueError as error:
                    raise InboxError('Invalid Grok update cursor.', 400) from error
                state = self.inbox.nuncio.updates(after)
                for bot in state.get('bots', {}).values():
                    entries = bot.pop('entries', None)
                    if entries is not None:
                        bot['messages'] = grok_messages(entries, self.inbox.nuncio.route)
                self.json(state)
                return
            if self.command == 'POST' and url.path == '/api/grok/voice/session' and self.inbox.nuncio:
                body = self.read_body()
                if (not set(body).issubset({'agent', 'voice', 'language'})
                        or not isinstance(body.get('agent'), str)):
                    raise InboxError('Choose one Grok Bot for voice.', 400)
                voice = body.get('voice') if isinstance(body.get('voice'), str) else None
                lang = body.get('language') if isinstance(body.get('language'), str) else None
                kwargs = {}
                if voice:
                    kwargs['voice'] = voice
                if lang:
                    kwargs['language'] = lang
                self.json(self.inbox.start_grok_voice(body['agent'], **kwargs))
                return
            if self.command == 'POST' and url.path == '/api/grok/voice/tool' and self.inbox.nuncio:
                body = self.read_body()
                if set(body) != {'callId', 'toolCallId', 'name', 'input'}:
                    raise InboxError('The Grok voice tool request is invalid.', 400)
                self.json(self.inbox.grok_voice_tool(body))
                return
            if self.command == 'POST' and url.path == '/api/grok/voice/end' and self.inbox.nuncio:
                body = self.read_body()
                if set(body) != {'callId'}:
                    raise InboxError('The Grok voice call ID is invalid.', 400)
                self.json(self.inbox.end_grok_voice(body.get('callId')))
                return
            grok_profile = re.fullmatch(r'/api/(grok(?:-[0-9a-f-]{36})?)/profile', url.path)
            if grok_profile and self.inbox.nuncio and (grok_profile[1] == 'grok' or GROK_ROUTE.fullmatch(grok_profile[1])):
                change = self.read_body() if self.command == 'POST' else None
                result = self.inbox.nuncio.profile(grok_profile[1], change, cached=change is None)
                if change is not None:
                    self.inbox.forget_status()
                self.json(result)
                return
            grok_read = re.fullmatch(r'/api/(grok(?:-[0-9a-f-]{36})?)/(history|card|file)', url.path)
            if grok_read and self.inbox.nuncio and (grok_read[1] == 'grok' or GROK_ROUTE.fullmatch(grok_read[1])):
                route, action = grok_read[1], grok_read[2]
                if self.command == 'GET' and action == 'history':
                    page = self.inbox.nuncio.older(route, parse_qs(url.query).get('before', [''])[0])
                    self.json({'messages': grok_messages(page['entries'], self.inbox.nuncio.route),
                               'more': page['more']})
                    return
                if self.command == 'POST' and action == 'card':
                    body = self.read_body()
                    if (not set(body) <= {'entryId', 'action', 'value'} or not isinstance(body.get('entryId'), str)
                            or body.get('action') not in {'answer', 'dismiss', 'approve', 'session', 'always', 'deny'}
                            or not isinstance(body.get('value', ''), str)):
                        raise InboxError('That answer is not one Clovy can send.', 400)
                    self.json(self.inbox.nuncio.resolve_card(route, body['entryId'], body['action'], body.get('value')))
                    return
                if self.command == 'POST' and action == 'file':
                    body = self.read_body()
                    if set(body) != {'entryId'} or not isinstance(body['entryId'], str):
                        raise InboxError('Choose one file to open.', 400)
                    self.json(self.inbox.nuncio.open_file(route, body['entryId']))
                    return
            if self.command == 'POST' and url.path == '/api/grok/computer' and self.inbox.nuncio:
                self.read_body()
                self.json({'url': self.inbox.open_grok_computer()})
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
            if found and ((found[1] in AGENTS and not (self.inbox.no_dot and found[1] == 'dot')) or (self.inbox.dot and DOT_ROUTE.fullmatch(found[1]))
                          or (self.inbox.nuncio and GROK_ROUTE.fullmatch(found[1]))
                          or (self.inbox.fo and FO_CHAT.fullmatch(found[1]))):
                if self.command == 'GET':
                    self.json(self.inbox.conversation(found[1]))
                elif self.headers.get('Content-Type', '').lower().startswith('multipart/form-data'):
                    if not self.inbox.attachment_limit(found[1]):
                        raise InboxError('This connection does not support sending attachments.', 415)
                    caption, attachment = self.read_attachment()
                    self.json(self.inbox.send(found[1], caption, attachment))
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
        except SignInError as error:
            self.json({'error': str(error)}, 400)
        except MessagesError as error:
            self.json({'error': str(error)}, 409)
        except (DotError, GrokError) as error:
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

    def read_attachment(self):
        try:
            size = int(self.headers.get('Content-Length', '0'))
        except ValueError as error:
            raise InboxError('Invalid attachment size.', 400) from error
        if size > ATTACHMENT_LIMIT + 65536:
            raise InboxError('Attachments must be 20 MiB or smaller.', 413)
        content_type = self.headers.get('Content-Type', '')
        if size <= 0 or not re.fullmatch(r'[\x20-\x7e]{1,256}', content_type):
            raise InboxError('Invalid attachment upload.', 400)
        data = self.rfile.read(size)
        form = BytesParser(policy=policy.default).parsebytes(
            b'Content-Type: ' + content_type.encode('ascii') + b'\r\n\r\n' + data,
        )
        parts = {}
        for part in form.iter_parts():
            field = part.get_param('name', header='content-disposition')
            if (field not in {'file', 'text'} or field in parts or part.is_multipart()
                    or part.get_content_disposition() != 'form-data'):
                raise InboxError('Attach one file with an optional caption.', 400)
            parts[field] = part
        if len(data) != size or form.defects or form.get_content_type() != 'multipart/form-data' or 'file' not in parts:
            raise InboxError('Attach one file with an optional caption.', 400)
        file_part = parts['file']
        filename = file_part.get_filename()
        payload = file_part.get_payload(decode=True)
        if not filename or filename in {'.', '..'} or not re.fullmatch(r'[^/\\\x00-\x1f\x7f]{1,255}', filename) or not payload:
            raise InboxError('Select a non-empty file with a valid name.', 400)
        if len(payload) > ATTACHMENT_LIMIT:
            raise InboxError('Attachments must be 20 MiB or smaller.', 413)
        try:
            caption_bytes = parts['text'].get_payload(decode=True) if 'text' in parts else b''
            caption = (caption_bytes or b'').decode('utf-8')
        except UnicodeError as error:
            raise InboxError('The attachment caption must be valid UTF-8.', 400) from error
        return caption, (filename, file_part.get_content_type(), payload)


class InboxServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--port', type=int, default=4391)
    parser.add_argument('--public-port', type=int,
                        help="The loopback port Clovy's core serves the window on, in front of this service.")
    parser.add_argument('--frontend-origin', help='Allow writes from one additional loopback frontend origin.')
    parser.add_argument('--grokbot', default=os.getenv('AGENT_HUB_GROKBOT') or shutil.which('grokbot'))
    parser.add_argument('--grok-agent', default=os.getenv('AGENT_HUB_GROK_AGENT'))
    parser.add_argument('--mac-messages', action='store_true', help='Use local Apple Messages for Instinct and Fo.')
    parser.add_argument('--static-dir', help='Serve a built frontend dist/ directory on the same origin.')
    parser.add_argument('--watch-stdin', action='store_true', help='Shut down when stdin reaches EOF (parent exited).')
    parser.add_argument('--no-dot', action='store_true',
                        help="Leave Dot to Clovy's core: no Synapse, bridge, re-link timer or Dot routes.")
    args = parser.parse_args()
    if args.frontend_origin and not re.fullmatch(r'http://127\.0\.0\.1:[0-9]{1,5}', args.frontend_origin):
        parser.error('The frontend origin must be an exact http://127.0.0.1:PORT origin.')
    grokbot = shutil.which(args.grokbot) if args.grokbot else None
    if args.grokbot and not grokbot:
        parser.error('The supplied Nuncio CLI is not executable.')
    native_key = os.getenv('MOSS_DOT_NATIVE_KEY')
    node_bin = shutil.which('node')
    node_worker = (
        NodeBridgeWorker(node_bin, ROOT / 'bridge_worker.mjs')
        if native_key and node_bin and (ROOT / 'bridge_worker.mjs').is_file()
        else None
    )
    dot = DotMatrix() if native_key and not args.no_dot else None
    if native_key and not grokbot:
        grokbot = shutil.which(INSTALLED)
    nuncio = Nuncio(grokbot, args.grok_agent, worker=node_worker) if native_key and grokbot else None
    grok_signin = GrokSignIn(grokbot, on_change=lambda: nuncio.check()) if nuncio else None
    slack = SlackDirect(worker=node_worker) if native_key else None
    fo = WajoFo() if native_key else None
    signin = DotSignIn(dot) if dot else None
    if signin:
        dot.on_removed = signin.forget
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
            f'http://127.0.0.1:{args.public_port or server.server_port}', grokbot, args.grok_agent,
            args.frontend_origin,
            MacMessages() if args.mac_messages else None, dot, nuncio, native_key, slack, fo, signin,
            grok_signin, static_dir=args.static_dir,
            internal_host=f'127.0.0.1:{server.server_port}' if args.public_port else None,
            no_dot=args.no_dot,
        )
        if node_worker is not None:
            inbox.hub.attach_worker(node_worker)
        server.inbox = inbox
        if dot:
            dot.start()
            threading.Thread(target=signin.run, args=(dot.stop_event,), daemon=True).start()
        if nuncio:
            nuncio.connection()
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
            if grok_signin:
                grok_signin.cancel()
            inbox.hub.stop_all()
            inbox.disconnect()


if __name__ == '__main__':
    main()
