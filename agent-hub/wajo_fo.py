"""Fo through your Fo account: Wajo's native API, as Fo's own apps use it.

Agent Hub keeps the Fo sign-in (in Keychain) and makes every Wajo call, so no
token reaches the web view. Each Fo chat is one Clovy agent, `fo-<session>`.
"""

import base64
from datetime import datetime, timezone
import hashlib
from itertools import repeat
import json
from pathlib import Path
import re
import secrets
import subprocess
import sys
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import Request, build_opener

from dot_matrix import SUPPORT, NoRedirect, write_private


LOGIN = 'https://login.wajo.ai'
AGENT = 'https://agent.api.wajo.ai'
USER = 'https://user.api.wajo.ai'
CHAT_ROUTE = re.compile(r'fo-([A-Za-z0-9_-]{1,200})')
SESSION = re.compile(r'[A-Za-z0-9_-]{1,200}')
ROUTES = {'imessage', 'account'}
RECENTS_FOR = 20
HISTORY_FOR = 60
# Fo's apps show this many recent chats before "View all"; recents read on
# until they have them, since call parts can fill whole pages.
RECENT_CHATS = 3
RECENT_PAGES = 5
HISTORY_PAGES = 20
KINDS = {'SESSION_CHANNEL_SMS': 'sms', 'SESSION_CHANNEL_EMAIL': 'email', 'SESSION_CHANNEL_VOICE': 'call'}
KEYCHAIN = ('clovy', 'com.clovy.fo.wajo')
# Messages Wajo writes into a chat as you, for Fo's own context. Fo's apps hide them.
INJECTED = (
    '[Scheduled action firing now]', '[Recurring scheduled run]', '[CONNECTED: ', '[ESCALATION ',
    'The outbound phone call you placed', '[MESSAGE FROM ANOTHER FO]',
    "Directive from the user's private sidebar about this thread:",
    "Firsthand report from this agent's own linked call session:",
    '(system) I have provided the credential or OAuth grant for connector ',
    '(system) I have connected OAuth for connector ', "(system) I've saved my login for ",
    "(system) I've connected my payment card",
)
ATTACHMENT_NOTE = re.compile(r'\s*\[Attachments uploaded in this turn\.[\s\S]*?\]\s*$')


class FoError(Exception):
    def __init__(self, message, status=409):
        super().__init__(message)
        self.status = status


def chat_id(session):
    return 'fo-' + session


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b'=').decode()


def chat_row(row, pinned=False):
    """One top-level Fo chat as Clovy lists it, or None for system chats and call parts."""
    session = row.get('sessionId') or ''
    if not SESSION.fullmatch(session) or row.get('system') or row.get('parentSessionId'):
        return None
    name = (row.get('sessionName') or '').strip() or 'Untitled chat'
    return {'id': chat_id(session), 'name': name[:120], 'pinned': pinned or bool(row.get('pinned')),
            'kind': KINDS.get(row.get('channel'), 'chat'), 'at': row.get('lastActivityAt') or ''}


def visible_user_text(text):
    if text.strip().startswith(INJECTED):
        return None
    return ATTACHMENT_NOTE.sub('', text)


def history_messages(events):
    """User and Fo text from ListSessionEvents, in order, without tool chatter."""
    rows = []
    for event in events or []:
        author = event.get('author')
        identifier = event.get('id')
        if author not in ('user', 'assistant') or not identifier or event.get('error'):
            continue
        text = event.get('text') or ''
        if author == 'user':
            text = visible_user_text(text)
            if text is None:
                continue
        names = [ref.get('filename') for ref in event.get('fileRefs') or [] if ref.get('filename')]
        if names:
            text = '\n'.join(filter(None, [text.strip(), *(f'Attached: {name}' for name in names)]))
        if not text.strip():
            continue
        rows.append({'text': text, 'id': identifier, 'self': author == 'user',
                     'timestamp': event.get('createdAt')})
    return rows


def frame_of(line):
    """One NDJSON frame from a run, unwrapped from Android's {"result": …}."""
    value = json.loads(line)
    if isinstance(value, dict) and isinstance(value.get('result'), dict):
        value = value['result']
    return value if isinstance(value, dict) else {}


class Keychain:
    """The Fo session, kept as one generic password like the Slack connection."""

    FALLBACK = SUPPORT / 'fo' / 'session.json'

    def load(self):
        if sys.platform != 'darwin':
            try:
                saved = json.loads(self.FALLBACK.read_text())
                return saved if isinstance(saved, dict) else None
            except (OSError, ValueError):
                return None
        try:
            found = subprocess.run(['/usr/bin/security', 'find-generic-password', '-a', KEYCHAIN[0],
                                    '-s', KEYCHAIN[1], '-w'], capture_output=True, timeout=8, check=True)
            return json.loads(base64.b64decode(found.stdout, validate=False))
        except (OSError, TypeError, ValueError, subprocess.SubprocessError):
            return None

    def save(self, session):
        if sys.platform != 'darwin':
            try:
                self.FALLBACK.parent.mkdir(parents=True, exist_ok=True)
                write_private(self.FALLBACK, session)
            except OSError:
                raise FoError('Could not save the Fo sign-in.') from None
            return
        encoded = base64.b64encode(json.dumps(session, separators=(',', ':')).encode()).decode()
        # stdin keeps the token out of process arguments.
        command = f'add-generic-password -U -a {KEYCHAIN[0]} -s {KEYCHAIN[1]} -w {encoded}\n'
        try:
            subprocess.run(['/usr/bin/security', '-i'], input=command, capture_output=True,
                           text=True, timeout=10, check=True)
        except (OSError, subprocess.SubprocessError):
            raise FoError('Could not save the Fo sign-in in Keychain.') from None

    def clear(self):
        if sys.platform != 'darwin':
            try:
                self.FALLBACK.unlink(missing_ok=True)
            except OSError:
                pass
            return
        try:
            subprocess.run(['/usr/bin/security', 'delete-generic-password', '-a', KEYCHAIN[0],
                            '-s', KEYCHAIN[1]], capture_output=True, timeout=8, check=False)
        except (OSError, subprocess.SubprocessError):
            pass


def fetch(method, url, *, headers, data=None, timeout=30):
    return build_opener(NoRedirect()).open(Request(url, data=data, headers=headers, method=method), timeout=timeout)


class WajoFo:
    def __init__(self, data=SUPPORT / 'fo', vault=None, opener=fetch, clock=time.time):
        self.data = Path(data)
        self.vault = vault or Keychain()
        self.open = opener
        self.clock = clock
        self.lock = threading.RLock()
        self.session = self.vault.load()
        self.verifier = None
        self.agent = None
        self.account = None
        self.recents = None
        self.recents_at = 0
        self.everything = None
        self.everything_at = 0
        self.viewed = []
        self.fresh = []
        self.runs = {}
        self.history_cache = {}
        self.on_change = lambda: None

    # The route

    @property
    def route(self):
        try:
            chosen = json.loads((self.data / 'route.json').read_text()).get('route')
        except (OSError, ValueError, AttributeError):
            chosen = None
        return chosen if chosen in ROUTES else 'imessage'

    def choose(self, route):
        if route not in ROUTES:
            raise FoError('Choose iMessage or your Fo account.', 400)
        self.data.mkdir(parents=True, exist_ok=True)
        write_private(self.data / 'route.json', {'route': route})
        self.on_change()

    @property
    def active(self):
        return self.route == 'account' and bool(self.session)

    # Sign-in

    def begin_login(self):
        with self.lock:
            self.verifier = b64url(secrets.token_bytes(32))
            challenge = b64url(hashlib.sha256(self.verifier.encode()).digest())
        return LOGIN + '/?' + urlencode({'return_to': 'wajo://auth', 'code_challenge': challenge,
                                         'code_challenge_method': 'S256'})

    def finish_login(self, callback):
        parts = urlsplit(callback if isinstance(callback, str) else '')
        query = parse_qs(parts.query, keep_blank_values=True)
        codes = query.get('code', [])
        if (parts.scheme.lower() != 'wajo' or parts.netloc.lower() != 'auth' or parts.path or parts.fragment
                or 'error' in query or len(codes) != 1 or not re.fullmatch(r'\S{1,4096}', codes[0])):
            raise FoError('Fo did not return a usable sign-in. Try again.', 400)
        with self.lock:
            verifier, self.verifier = self.verifier, None
        if not verifier:
            raise FoError('Start Fo sign-in again from Clovy.')
        session = self.exchange('/auth/native-redeem', {'code': codes[0], 'codeVerifier': verifier})
        self.vault.save(session)
        with self.lock:
            self.session = session
            self.account = None
            self.recents = None
            self.fresh = []
        self.choose('account')

    def exchange(self, path, body):
        try:
            with self.open('POST', LOGIN + path, headers={'Content-Type': 'application/json',
                                                         'Accept': 'application/json'},
                           data=json.dumps(body).encode(), timeout=25) as response:
                session = json.loads(response.read())
        except HTTPError as error:
            raise FoError(f'Fo could not finish sign-in (HTTP {error.code}).') from error
        except (URLError, OSError, ValueError) as error:
            raise FoError('Could not reach Fo. Check your connection.') from error
        expires = self.expiry(session)
        if (not isinstance(session, dict) or expires is None or expires <= self.clock()
                or not all(isinstance(session.get(key), str) and session[key] and not re.search(r'\s', session[key])
                           for key in ('wajo_token', 'refresh_token', 'user_id'))):
            raise FoError('Fo did not return a usable session. Try again.')
        return {key: session[key] for key in ('wajo_token', 'refresh_token', 'user_id', 'session_expires_at')}

    @staticmethod
    def expiry(session):
        try:
            return datetime.fromisoformat(session['session_expires_at'].replace('Z', '+00:00')).timestamp()
        except (TypeError, KeyError, ValueError, AttributeError):
            return None

    def token(self):
        with self.lock:
            session = self.session
            if not session:
                raise FoError('Sign in to Fo in Settings.')
            if (self.expiry(session) or 0) - self.clock() < 60:
                try:
                    session = self.exchange('/auth/native-refresh', {'refreshToken': session['refresh_token']})
                except FoError:
                    self.forget()
                    raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from None
                self.vault.save(session)
                self.session = session
            return session['wajo_token']

    def forget(self):
        self.vault.clear()
        with self.lock:
            self.session = self.account = self.recents = self.everything = None
            self.fresh, self.viewed = [], []
            self.history_cache.clear()
        self.on_change()

    def sign_out(self):
        session = self.session
        if session:
            try:
                self.open('POST', LOGIN + '/auth/native-signout',
                          headers={'Content-Type': 'application/json'},
                          data=json.dumps({'refreshToken': session['refresh_token']}).encode(), timeout=10).close()
            except (HTTPError, URLError, OSError):
                # Sign out here even when Fo cannot be reached.
                pass
        self.forget()

    # Wajo calls

    def call(self, method, path, body=None, *, host=AGENT, timeout=30):
        headers = {'Accept': 'application/json', 'Authorization': 'Bearer ' + self.token()}
        data = None
        if body is not None:
            headers['Content-Type'] = 'application/json'
            data = json.dumps(body).encode()
        try:
            with self.open(method, host + path, headers=headers, data=data, timeout=timeout) as response:
                raw = response.read()
        except HTTPError as error:
            if error.code in (401, 403):
                self.forget()
                raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from error
            raise FoError(f'Fo could not complete that (HTTP {error.code}).', 502) from error
        except (URLError, OSError) as error:
            raise FoError('Could not reach Fo. Check your connection.', 502) from error
        try:
            return json.loads(raw) if raw else {}
        except ValueError as error:
            raise FoError('Fo sent a reply Clovy could not read.', 502) from error

    def chats(self, force=False):
        """Pinned chats first, then recent ones, then new chats Fo has not listed yet."""
        with self.lock:
            stale = force or self.recents is None or self.clock() - self.recents_at >= RECENTS_FOR
        if stale:
            # Only recents say which chats are pinned. Fo's full list is newest
            # first and, unlike recents, keeps call parts from crowding out chats.
            pinned = self.call('GET', '/v1/sessions:recent?' + urlencode({'page_size': 30, 'self_only': 'true'}))
            rows = [chat for chat in map(chat_row, pinned.get('pinnedSessions') or [], repeat(True)) if chat]
            seen = {chat['id'] for chat in rows}
            token = ''
            for _ in range(RECENT_PAGES):
                query = {'page_size': 50}
                if token:
                    query['page_token'] = token
                page = self.call('GET', '/v1/sessions?' + urlencode(query))
                for row in page.get('sessions') or []:
                    chat = chat_row(row)
                    if chat and chat['id'] not in seen:
                        seen.add(chat['id'])
                        rows.append(chat)
                token = page.get('nextPageToken') or ''
                if not token or sum(not chat['pinned'] for chat in rows) >= RECENT_CHATS:
                    break
            with self.lock:
                self.recents, self.recents_at = rows, self.clock()
                self.fresh = [chat for chat in self.fresh if chat['id'] not in seen]
                self.viewed = [chat for chat in self.viewed if chat['id'] not in seen]
        with self.lock:
            return [*self.fresh, *self.recents, *self.viewed]

    def all_chats(self, force=False):
        """Every top-level Fo chat, newest first, for the chat history page."""
        with self.lock:
            stale = force or self.everything is None or self.clock() - self.everything_at >= HISTORY_FOR
        if stale:
            seen, rows, token = set(), [], ''
            for _ in range(HISTORY_PAGES):
                # Fo answers at most about 200 sessions a page.
                query = {'page_size': 200}
                if token:
                    query['page_token'] = token
                page = self.call('GET', '/v1/sessions?' + urlencode(query))
                for row in page.get('sessions') or []:
                    chat = chat_row(row)
                    if chat and chat['id'] not in seen:
                        seen.add(chat['id'])
                        rows.append(chat)
                token = page.get('nextPageToken') or ''
                if not token:
                    break
            # Fo's list does not say which chats are pinned; recents do.
            pinned = {chat['id'] for chat in self.chats() if chat['pinned']}
            for chat in rows:
                chat['pinned'] = chat['pinned'] or chat['id'] in pinned
            rows.sort(key=lambda chat: chat['at'], reverse=True)
            with self.lock:
                self.everything, self.everything_at = rows, self.clock()
        with self.lock:
            fresh = [chat for chat in self.fresh if chat['id'] not in {row['id'] for row in self.everything}]
            return [dict(chat) for chat in (*fresh, *self.everything)]

    def pin(self, session, pinned):
        self.call('POST', f'/v1/sessions/{session}:{"pin" if pinned else "unpin"}', {})
        identifier = chat_id(session)
        with self.lock:
            for chat in (*self.fresh, *(self.recents or []), *self.viewed, *(self.everything or [])):
                if chat['id'] == identifier:
                    chat['pinned'] = pinned
            # Recents move pinned chats to the top; read them again on the next check.
            self.recents_at = 0
        self.on_change()

    def profile(self):
        if self.account is None:
            try:
                found = self.call('GET', '/v1/users/me/profile', host=USER, timeout=10)
                profile = found.get('profile') or found
                full = ' '.join(filter(None, (profile.get('firstName'), profile.get('lastName'))))
                self.account = (profile.get('displayName') or full or '').strip()
            except FoError:
                return ''
        return self.account

    def state(self):
        """What /api/status reports about Fo."""
        signed_in = bool(self.session)
        state = {'route': self.route, 'signedIn': signed_in, 'account': '', 'chats': []}
        if not signed_in:
            return state, {}
        statuses = {}
        try:
            state['chats'] = self.chats()
            state['account'] = self.profile()
        except FoError as error:
            state['error'] = str(error)
            state['signedIn'] = bool(self.session)
        for chat in state['chats']:
            statuses[chat['id']] = {'label': 'Connected', 'detail': 'Using your Fo account.', 'ready': True,
                                    'responding': chat['id'] in self.runs}
        return state, statuses

    def new_chat(self):
        if not self.agent:
            agent = self.call('GET', '/v1/agentHandles/fo').get('id') or ''
            if not SESSION.fullmatch(agent):
                raise FoError('Fo did not say which agent to talk to.', 502)
            self.agent = agent
        session = self.call('POST', f'/v1/agents/{self.agent}/sessions:generateId', {'agentId': self.agent}).get('sessionId') or ''
        if not SESSION.fullmatch(session):
            raise FoError('Fo did not start a new chat.', 502)
        chat = {'id': chat_id(session), 'name': 'New chat', 'pinned': False, 'kind': 'chat',
                'at': datetime.now(timezone.utc).isoformat().replace('+00:00', 'Z')}
        with self.lock:
            self.fresh.insert(0, chat)
            self.history_cache[session] = []
        self.on_change()
        return chat

    # One chat

    def history(self, session):
        with self.lock:
            identifier = chat_id(session)
            listed = {chat['id'] for chat in (*self.fresh, *(self.recents or []), *self.viewed)}
            if identifier not in listed:
                # Opened from the chat history page: keep it in status until recents list it.
                self.viewed += [dict(chat) for chat in self.everything or [] if chat['id'] == identifier]
            run = self.runs.get(chat_id(session))
            cached = self.history_cache.get(session)
            # A chat made here has nothing on Fo's side until its first message.
            new = any(chat['id'] == chat_id(session) for chat in self.fresh)
        if cached is None or (run is None and not new):
            cached = history_messages(self.call('GET', f'/v1/sessions/{session}/events').get('events'))
            with self.lock:
                self.history_cache[session] = cached
        if run is None:
            return cached
        with self.lock:
            live = list(cached)
            if run['sent'] and not any(row['self'] and row['text'].strip() == run['sent']['text'].strip()
                                       for row in cached[run['before']:]):
                live.append(run['sent'])
            if run['reply'].strip():
                live.append({'text': run['reply'], 'id': run['id'], 'self': False, 'timestamp': run['since']})
            return live

    def send(self, session, text):
        identifier = chat_id(session)
        with self.lock:
            if identifier in self.runs:
                raise FoError('Fo is still replying. Wait for it to finish, then send again.')
        headers = {'Accept': 'application/x-ndjson, application/json', 'Content-Type': 'application/json',
                   'Authorization': 'Bearer ' + self.token()}
        try:
            stream = self.open('POST', f'{AGENT}/v1/sessions/{session}:run', headers=headers,
                               data=json.dumps({'chatMessage': text}).encode(), timeout=600)
        except HTTPError as error:
            if error.code in (401, 403):
                self.forget()
                raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from error
            if error.code == 429:
                raise FoError('Fo is receiving too many messages. Try again in a moment.', 429) from error
            raise FoError('Fo did not accept the message. Check the chat before retrying.', 502) from error
        except (URLError, OSError) as error:
            raise FoError('Could not reach Fo. Check the chat before retrying.', 502) from error
        now = datetime.now(timezone.utc).isoformat()
        with self.lock:
            before = len(self.history_cache.get(session) or [])
            self.runs[identifier] = {
                'id': f'fo-live-{secrets.token_hex(6)}', 'reply': '', 'since': now, 'before': before,
                'sent': {'text': text, 'id': f'fo-sent-{secrets.token_hex(6)}', 'self': True, 'timestamp': now},
            }
        self.on_change()
        threading.Thread(target=self.follow, args=(session, stream), daemon=True).start()

    def follow(self, session, stream):
        """Read Fo's reply as it streams, then reload the chat's real history."""
        identifier = chat_id(session)
        try:
            with stream:
                for line in stream:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        frame = frame_of(line)
                    except ValueError:
                        continue
                    if 'error' in frame or 'steered' in frame:
                        break
                    with self.lock:
                        run = self.runs[identifier]
                        if 'reset' in frame:
                            run['reply'] = ''
                        elif (frame.get('textDelta') or {}).get('text'):
                            run['reply'] += frame['textDelta']['text']
                        elif (frame.get('textFinal') or {}).get('text'):
                            run['reply'] = frame['textFinal']['text']
                    if 'runDone' in frame and (frame['runDone'] or {}).get('status', '').lower().removeprefix(
                            'agent_run_status_') != 'running':
                        break
        except (OSError, ValueError):
            pass
        finally:
            try:
                fresh = history_messages(self.call('GET', f'/v1/sessions/{session}/events').get('events'))
            except FoError:
                fresh = None
            with self.lock:
                if fresh is not None:
                    self.history_cache[session] = fresh
                else:
                    self.history_cache.pop(session, None)
                self.runs.pop(identifier, None)
                self.recents_at = 0
            self.on_change()
