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

from bridge_core import SUPPORT, NoRedirect, write_private_json as write_private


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
MAX_VIEWED = 20
MAX_RESPONSE = 16 * 1024 * 1024
MAX_KEYCHAIN_COMMAND = 4000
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
    """One Fo session, kept as a macOS Keychain generic password (or 0o600 fallback on Linux)."""

    FALLBACK = SUPPORT / 'fo' / 'session.json'

    def __init__(self, slot='primary', data_dir=None):
        self.slot = slot or 'primary'
        self._account = KEYCHAIN[0] if self.slot == 'primary' else f'{KEYCHAIN[0]}-{self.slot}'
        base = Path(data_dir) if data_dir else SUPPORT / 'fo'
        self._fallback = self.FALLBACK if (self.slot == 'primary' and data_dir is None) else (
            base / ('session.json' if self.slot == 'primary' else f'session-{self.slot}.json')
        )

    def load(self):
        if sys.platform != 'darwin':
            try:
                saved = json.loads(self._fallback.read_text())
                return saved if isinstance(saved, dict) else None
            except (OSError, ValueError):
                return None
        try:
            found = subprocess.run(['/usr/bin/security', 'find-generic-password', '-a', self._account,
                                    '-s', KEYCHAIN[1], '-w'], capture_output=True, timeout=8, check=True)
            return json.loads(base64.b64decode(found.stdout, validate=False))
        except (OSError, TypeError, ValueError, subprocess.SubprocessError):
            return None

    def save(self, session):
        if sys.platform != 'darwin':
            try:
                self._fallback.parent.mkdir(parents=True, exist_ok=True)
                write_private(self._fallback, session)
            except OSError:
                raise FoError('Could not save the Fo sign-in.') from None
            return
        encoded = base64.b64encode(json.dumps(session, separators=(',', ':')).encode()).decode()
        # stdin keeps the token out of process arguments; security -i splits lines >= 4096 bytes.
        command = f'add-generic-password -U -a {self._account} -s {KEYCHAIN[1]} -w {encoded}\n'
        if len(command.encode('utf-8')) >= MAX_KEYCHAIN_COMMAND:
            raise FoError('Fo sign-in payload is too large for Keychain.')
        try:
            subprocess.run(['/usr/bin/security', '-i'], input=command, capture_output=True,
                           text=True, timeout=10, check=True)
        except (OSError, subprocess.SubprocessError):
            raise FoError('Could not save the Fo sign-in in Keychain.') from None
        if self.load() != session:
            raise FoError('Could not verify the saved Fo sign-in in Keychain.')

    def clear(self):
        if sys.platform != 'darwin':
            try:
                self._fallback.unlink(missing_ok=True)
            except OSError:
                pass
            return
        try:
            subprocess.run(['/usr/bin/security', 'delete-generic-password', '-a', self._account,
                            '-s', KEYCHAIN[1]], capture_output=True, timeout=8, check=False)
        except (OSError, subprocess.SubprocessError):
            pass


import io
from urllib.error import HTTPError, URLError
from bridge_core import HttpPoolError, SHARED_HTTP_POOL


class _PooledResponse(io.BytesIO):
    def __init__(self, status, data):
        super().__init__(data)
        self.status = status

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def fetch(method, url, *, headers, data=None, timeout=30):
    # Stream long-lived :run responses directly; pool all short JSON calls with HTTP keep-alive.
    if url.endswith(':run'):
        return build_opener(NoRedirect()).open(Request(url, data=data, headers=headers, method=method), timeout=timeout)
    try:
        status, _, body = SHARED_HTTP_POOL.request(
            url, method=method, headers=headers, body=data, timeout=timeout, max_bytes=MAX_RESPONSE,
        )
    except HttpPoolError as exc:
        raise URLError(str(exc)) from exc
    if status >= 400:
        raise HTTPError(url, status, f'HTTP {status}', {}, io.BytesIO(body))
    if status >= 300:
        raise URLError(f'Unexpected redirect HTTP {status}')
    return _PooledResponse(status, body)


class WajoFo:
    def __init__(self, data=SUPPORT / 'fo', vault=None, opener=fetch, clock=time.time,
                 *, account_id='primary', _child=False, _vault_factory=None):
        self.data = Path(data)
        self.account_id = account_id
        self._child = _child
        self._vault_factory = _vault_factory or (lambda slot: Keychain(slot, data_dir=self.data))
        self.vault = vault or Keychain(account_id, data_dir=self.data if account_id != 'primary' else None)
        self.open = opener
        self.clock = clock
        self.lock = threading.RLock()
        self.refresh_lock = threading.Lock()
        self.session = self.vault.load()
        self.unsaved = None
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
        self.extra = {}
        # Saved accounts whose Keychain read failed at startup. They stay in
        # accounts.json so one failed read does not lose them for good.
        self._unreadable = []
        if not _child:
            self._load_extra_accounts()

    def _accounts_file(self):
        return self.data / 'accounts.json'

    def _load_extra_accounts(self):
        try:
            saved = json.loads(self._accounts_file().read_text())
        except (OSError, ValueError):
            return
        if not isinstance(saved, list):
            return
        for entry in saved:
            slot = entry.get('id') if isinstance(entry, dict) else None
            if not isinstance(slot, str) or not re.fullmatch(r'acct-[a-f0-9]{12}', slot):
                continue
            child = WajoFo(
                data=self.data, vault=self._vault_factory(slot), opener=self.open,
                clock=self.clock, account_id=slot, _child=True,
            )
            if child.session:
                child.on_change = lambda: self.on_change()
                self.extra[slot] = child
            elif slot not in self._unreadable:
                self._unreadable.append(slot)

    def _save_extra_accounts(self):
        if self._child:
            return
        self.data.mkdir(parents=True, exist_ok=True)
        rows = [{'id': slot} for slot in (*self.extra, *(s for s in self._unreadable if s not in self.extra))]
        write_private(self._accounts_file(), rows)

    def _all_accounts(self):
        with self.lock:
            extras = list(self.extra.values())
        return [self, *extras]

    def _owns_session(self, session):
        bare = session[3:] if isinstance(session, str) and session.startswith('fo-') else session
        identifier = chat_id(bare)
        with self.lock:
            if bare in self.history_cache or identifier in self.runs:
                return True
            return any(
                chat['id'] == identifier
                for chat in (*self.fresh, *(self.recents or []), *self.viewed, *(self.everything or []))
            )

    def _owner(self, session):
        if self._child:
            return self
        for account in self._all_accounts():
            if account._owns_session(session):
                return account
        with self.lock:
            if self.session:
                return self
            for child in self.extra.values():
                if child.session:
                    return child
        return self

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
        if self.route != 'account':
            return False
        for acct in self._all_accounts():
            with acct.lock:
                if acct.session:
                    return True
        return False

    # Sign-in

    def begin_login(self):
        with self.lock:
            self.verifier = b64url(secrets.token_bytes(32))
            challenge = b64url(hashlib.sha256(self.verifier.encode()).digest())
        return LOGIN + '/?' + urlencode({'return_to': 'wajo://auth', 'code_challenge': challenge,
                                         'code_challenge_method': 'S256'})

    def _apply_session(self, session):
        self.vault.save(session)
        with self.lock:
            self.session = session
            self.account = None
            self.recents = None
            self.everything = None
            self.fresh = []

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
        user_id = session['user_id']
        with self.lock:
            primary_uid = self.session.get('user_id') if self.session else None
            matching_extra = next(
                (child for child in self.extra.values() if child.session and child.session.get('user_id') == user_id),
                None,
            )
        # An account that is already an extra stays one, even while the main
        # account is signed out, so the same user never appears twice.
        if primary_uid == user_id or (not primary_uid and matching_extra is None):
            self._apply_session(session)
            added = False
        elif matching_extra is not None:
            matching_extra._apply_session(session)
            added = False
        else:
            slot = 'acct-' + secrets.token_hex(6)
            child = WajoFo(
                data=self.data, vault=self._vault_factory(slot), opener=self.open,
                clock=self.clock, account_id=slot, _child=True,
            )
            child.on_change = lambda: self.on_change()
            child._apply_session(session)
            with self.lock:
                self.extra[slot] = child
                self._save_extra_accounts()
            added = True
        self.choose('account')
        return {'added': added, 'userId': user_id}

    def exchange(self, path, body):
        try:
            with self.open('POST', LOGIN + path, headers={'Content-Type': 'application/json',
                                                         'Accept': 'application/json'},
                           data=json.dumps(body).encode(), timeout=25) as response:
                raw = response.read(MAX_RESPONSE + 1)
                if len(raw) > MAX_RESPONSE:
                    raise FoError('Fo returned an unexpectedly large response.', 502)
                session = json.loads(raw)
        except HTTPError as error:
            code = error.code
            error.close()
            raise FoError(f'Fo could not finish sign-in (HTTP {code}).', status=code) from error
        except (URLError, OSError, ValueError) as error:
            raise FoError('Could not reach Fo. Check your connection.', status=502) from error
        expires = self.expiry(session)
        if (not isinstance(session, dict) or expires is None or expires <= self.clock()
                or not all(isinstance(session.get(key), str) and session[key] and not re.search(r'\s', session[key])
                           for key in ('wajo_token', 'refresh_token', 'user_id'))):
            raise FoError('Fo did not return a usable session. Try again.', status=502)
        return {key: session[key] for key in ('wajo_token', 'refresh_token', 'user_id', 'session_expires_at')}

    @staticmethod
    def expiry(session):
        try:
            dt = datetime.fromisoformat(session['session_expires_at'].replace('Z', '+00:00'))
            if dt.tzinfo is None:
                return None
            return dt.timestamp()
        except (TypeError, KeyError, ValueError, AttributeError):
            return None

    def token(self):
        self.save_pending()
        with self.lock:
            session = self.session
            if not session:
                raise FoError('Sign in to Fo in Settings.')
            if (self.expiry(session) or 0) - self.clock() >= 60:
                return session['wajo_token']
        # Serialize token refresh outside self.lock so on_change() never deadlocks with Inbox.lock.
        with self.refresh_lock:
            with self.lock:
                session = self.session
                if not session:
                    raise FoError('Sign in to Fo in Settings.')
                if (self.expiry(session) or 0) - self.clock() >= 60:
                    return session['wajo_token']
                refresh_token = session['refresh_token']
            try:
                fresh = self.exchange('/auth/native-refresh', {'refreshToken': refresh_token})
            except FoError as error:
                if error.status in (400, 401):
                    self.forget()
                    raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from None
                raise FoError('Could not refresh Fo sign-in. Check your connection.', 502) from None
            # Keep the renewed session before saving it: Wajo may have rotated the refresh token,
            # so dropping it when Keychain refuses the save would sign the user out.
            with self.lock:
                self.session = fresh
                self.unsaved = fresh
            self.save_pending()
            return fresh['wajo_token']

    def save_pending(self):
        """Save a renewed session Keychain refused earlier; keep it in memory if it refuses again."""
        with self.lock:
            pending = self.unsaved
            if pending is None or pending is not self.session:
                self.unsaved = None
                return
        try:
            self.vault.save(pending)
        except FoError:
            return
        with self.lock:
            if self.unsaved is pending:
                self.unsaved = None

    def forget(self):
        self.vault.clear()
        with self.lock:
            self.session = self.account = self.recents = self.everything = None
            self.fresh, self.viewed = [], []
            self.history_cache.clear()
        self.on_change()

    def sign_out(self):
        with self.lock:
            session = self.session
        if session:
            try:
                self.open('POST', LOGIN + '/auth/native-signout',
                          headers={'Content-Type': 'application/json'},
                          data=json.dumps({'refreshToken': session['refresh_token']}).encode(), timeout=10).close()
            except HTTPError as error:
                error.close()
            except (URLError, OSError):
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
                raw = response.read(MAX_RESPONSE + 1)
                if len(raw) > MAX_RESPONSE:
                    raise FoError('Fo sent an unexpectedly large reply.', 502)
        except HTTPError as error:
            code = error.code
            error.close()
            if code == 401:
                self.forget()
                raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from error
            if code == 403:
                raise FoError('Fo declined access to that request.', 403) from error
            raise FoError(f'Fo could not complete that (HTTP {code}).', 502) from error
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
            return [dict(chat) for chat in (*self.fresh, *self.recents, *self.viewed)]

    def remove_account(self, account_id):
        if account_id == 'primary':
            self.sign_out()
            return {'removed': True, 'id': 'primary'}
        with self.lock:
            child = self.extra.pop(account_id, None)
            if child is None:
                raise FoError('That Fo account is not linked.', 404)
            self._save_extra_accounts()
        child.sign_out()
        self.on_change()
        return {'removed': True, 'id': account_id}

    def all_chats(self, force=False):
        """Every top-level Fo chat across all signed-in Fo accounts, newest first."""
        if not self._child and self.extra:
            merged, seen = [], set()
            for acct in self._all_accounts():
                with acct.lock:
                    has_session = bool(acct.session)
                if not has_session:
                    continue
                try:
                    label = acct.profile()
                    for chat in acct._own_all_chats(force=force):
                        if chat['id'] not in seen:
                            seen.add(chat['id'])
                            merged.append({**chat, 'accountId': acct.account_id,
                                           **({'accountName': label} if label else {})})
                except FoError:
                    continue
            merged.sort(key=lambda chat: chat['at'], reverse=True)
            return merged
        return self._own_all_chats(force=force)

    def _own_all_chats(self, force=False):
        """Every top-level Fo chat for this single Fo account, newest first."""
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
            pinned = {chat['id'] for chat in self.chats(force=force) if chat['pinned']}
            for chat in rows:
                chat['pinned'] = chat['pinned'] or chat['id'] in pinned
            rows.sort(key=lambda chat: chat['at'], reverse=True)
            with self.lock:
                self.everything, self.everything_at = rows, self.clock()
        with self.lock:
            fresh = [chat for chat in self.fresh if chat['id'] not in {row['id'] for row in self.everything}]
            return [dict(chat) for chat in (*fresh, *self.everything)]

    def pin(self, session, pinned):
        owner = self._owner(session)
        if owner is not self:
            owner.pin(session, pinned)
            return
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
        with self.lock:
            if self.account is not None:
                return self.account
        try:
            found = self.call('GET', '/v1/users/me/profile', host=USER, timeout=10)
            profile = found.get('profile') or found
            full = ' '.join(filter(None, (profile.get('firstName'), profile.get('lastName'))))
            account = (profile.get('displayName') or full or '').strip()
        except FoError:
            return ''
        with self.lock:
            self.account = account
            return self.account

    def state(self):
        """What /api/status reports about Fo across all signed-in Fo accounts."""
        accounts_list = self._all_accounts()
        any_signed_in = False
        all_chats = []
        seen_ids = set()
        statuses = {}
        account_rows = []
        primary_account = ''
        first_error = None
        for idx, acct in enumerate(accounts_list):
            with acct.lock:
                signed_in = bool(acct.session)
            if not signed_in:
                continue
            any_signed_in = True
            acct_chats = []
            acct_name = ''
            acct_error = None
            try:
                acct_chats = acct.chats()
                acct_name = acct.profile()
            except FoError as error:
                acct_error = str(error)
                first_error = first_error or acct_error
                with acct.lock:
                    signed_in = bool(acct.session)
            if not signed_in:
                continue
            if not primary_account and acct_name:
                primary_account = acct_name
            account_rows.append({
                'id': acct.account_id,
                'account': acct_name or f'Account {idx + 1}',
                'signedIn': True,
                'chatCount': len(acct_chats),
                'canRemove': True,
                **({'error': acct_error} if acct_error else {}),
            })
            with acct.lock:
                active_runs = set(acct.runs)
            detail = f'Using {acct_name or "your Fo account"}.'
            for chat in acct_chats:
                if chat['id'] in seen_ids:
                    continue
                seen_ids.add(chat['id'])
                tagged = {**chat, 'accountId': acct.account_id, **({'accountName': acct_name} if acct_name else {})}
                all_chats.append(tagged)
                statuses[chat['id']] = {
                    'label': 'Connected',
                    'detail': detail,
                    'ready': True,
                    'responding': chat['id'] in active_runs,
                }
        state = {
            'route': self.route,
            'signedIn': any_signed_in and bool(account_rows),
            'account': primary_account,
            'accounts': account_rows,
            'chats': all_chats,
            **({'error': first_error} if first_error else {}),
        }
        return state, statuses

    def new_chat(self, account_id=None):
        if not self._child:
            target = self
            if account_id and account_id != 'primary':
                with self.lock:
                    target = self.extra.get(account_id)
                if target is None:
                    raise FoError('That Fo account is not linked.', 404)
            else:
                with self.lock:
                    if not self.session and self.extra:
                        target = next(iter(self.extra.values()))
            if target is not self:
                return target.new_chat()
        with self.lock:
            agent = self.agent
        if not agent:
            agent = self.call('GET', '/v1/agentHandles/fo').get('id') or ''
            if not SESSION.fullmatch(agent):
                raise FoError('Fo did not say which agent to talk to.', 502)
            with self.lock:
                self.agent = agent
        session = self.call('POST', f'/v1/agents/{agent}/sessions:generateId', {'agentId': agent}).get('sessionId') or ''
        if not SESSION.fullmatch(session):
            raise FoError('Fo did not start a new chat.', 502)
        chat = {'id': chat_id(session), 'name': 'New chat', 'pinned': False, 'kind': 'chat',
                'at': datetime.now(timezone.utc).isoformat().replace('+00:00', 'Z'),
                'accountId': self.account_id}
        with self.lock:
            self.fresh.insert(0, chat)
            self.history_cache[session] = []
        self.on_change()
        return dict(chat)

    # One chat

    def history(self, session):
        owner = self._owner(session)
        if owner is not self:
            return owner.history(session)
        with self.lock:
            identifier = chat_id(session)
            listed = {chat['id'] for chat in (*self.fresh, *(self.recents or []), *self.viewed)}
            if identifier not in listed:
                # Opened from the chat history page: keep it in status until recents list it.
                found = [dict(chat) for chat in self.everything or [] if chat['id'] == identifier]
                if found:
                    self.viewed = (self.viewed + found)[-MAX_VIEWED:]
            run = self.runs.get(chat_id(session))
            cached = self.history_cache.get(session)
            # A chat made here has nothing on Fo's side until its first message.
            new = any(chat['id'] == chat_id(session) for chat in self.fresh)
        if cached is None or (run is None and not new):
            cached = history_messages(self.call('GET', f'/v1/sessions/{session}/events').get('events'))
            with self.lock:
                self.history_cache[session] = cached
        with self.lock:
            run = self.runs.get(chat_id(session))
            if run is None:
                return list(cached)
            live = list(cached)
            if run['sent'] and not any(row['self'] and row['text'].strip() == run['sent']['text'].strip()
                                       for row in cached[run['before']:]):
                live.append(run['sent'])
            if run['reply'].strip():
                live.append({'text': run['reply'], 'id': run['id'], 'self': False, 'timestamp': run['since']})
            return live

    def send(self, session, text):
        owner = self._owner(session)
        if owner is not self:
            return owner.send(session, text)
        identifier = chat_id(session)
        now = datetime.now(timezone.utc).isoformat()
        with self.lock:
            if identifier in self.runs:
                raise FoError('Fo is still replying. Wait for it to finish, then send again.')
            before = len(self.history_cache.get(session) or [])
            run = {
                'id': f'fo-live-{secrets.token_hex(6)}', 'reply': '', 'since': now, 'before': before,
                'sent': {'text': text, 'id': f'fo-sent-{secrets.token_hex(6)}', 'self': True, 'timestamp': now},
            }
            self.runs[identifier] = run
        try:
            headers = {'Accept': 'application/x-ndjson, application/json', 'Content-Type': 'application/json',
                       'Authorization': 'Bearer ' + self.token()}
            stream = self.open('POST', f'{AGENT}/v1/sessions/{session}:run', headers=headers,
                               data=json.dumps({'chatMessage': text}).encode(), timeout=600)
        except HTTPError as error:
            code = error.code
            error.close()
            with self.lock:
                if self.runs.get(identifier) is run:
                    self.runs.pop(identifier, None)
            if code == 401:
                self.forget()
                raise FoError('Your Fo sign-in expired. Sign in again in Settings.') from error
            if code == 403:
                raise FoError('Fo declined access to that chat.', 403) from error
            if code == 429:
                raise FoError('Fo is receiving too many messages. Try again in a moment.', 429) from error
            raise FoError('Fo did not accept the message. Check the chat before retrying.', 502) from error
        except BaseException as error:
            with self.lock:
                if self.runs.get(identifier) is run:
                    self.runs.pop(identifier, None)
            if isinstance(error, FoError):
                raise
            if isinstance(error, (URLError, OSError)):
                raise FoError('Could not reach Fo. Check the chat before retrying.', 502) from error
            raise
        self.on_change()
        threading.Thread(target=self.follow, args=(session, stream, run), daemon=True).start()

    def follow(self, session, stream, run=None):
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
                        current = self.runs.get(identifier)
                        if current is None or (run is not None and current is not run):
                            break
                        if 'reset' in frame:
                            current['reply'] = ''
                        elif isinstance(frame.get('textDelta'), dict) and isinstance(frame['textDelta'].get('text'), str) and frame['textDelta']['text']:
                            current['reply'] += frame['textDelta']['text']
                        elif isinstance(frame.get('textFinal'), dict) and isinstance(frame['textFinal'].get('text'), str) and frame['textFinal']['text']:
                            current['reply'] = frame['textFinal']['text']
                    run_done = frame.get('runDone')
                    if 'runDone' in frame and (not isinstance(run_done, dict) or str(run_done.get('status') or '').lower().removeprefix(
                            'agent_run_status_') != 'running'):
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
                if run is None or self.runs.get(identifier) is run:
                    self.runs.pop(identifier, None)
                self.recents_at = 0
            self.on_change()
