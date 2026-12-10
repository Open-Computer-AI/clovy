"""Linking a Dot with ChatGPT sign-in or the ChatGPT account already on this Mac.

Gets a ChatGPT OAuth access token (Codex device-code sign-in, a refresh, or
~/.codex/auth.json), turns it into a chatgpt.com website session the way the
ChatGPT desktop app does (/api/auth/link-session), and hands that session to
the bridge's own cookie sign-in. Tokens never appear in errors or logs.
"""

import base64
from contextlib import nullcontext
from http.client import HTTPException
import http.cookiejar
import json
from pathlib import Path
import re
import subprocess
import sys
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import HTTPCookieProcessor, ProxyHandler, Request, build_opener, getproxies_environment

from dot_chatgpt import NoRedirect, identity, login_id
from dot_matrix import SUPPORT, DotError, write_private

CLIENT_ID = 'app_EMoamEEZ73f0CkXaXp7hrann'
ISSUER = 'https://auth.openai.com'
DEVICE_PAGE = f'{ISSUER}/codex/device'
DEVICE_REDIRECT = f'{ISSUER}/deviceauth/callback'
CHATGPT = 'https://chatgpt.com'
SAFARI = ('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 '
          '(KHTML, like Gecko) Version/18.0 Safari/605.1.15')
KEYCHAIN_SERVICE = 'com.clovy.dot.chatgpt'
AUTH_FILE = Path.home() / '.codex' / 'auth.json'
LINKS_FILE = SUPPORT / 'dot' / 'links.json'
SOURCES = ('mac', 'device')
DAY = 86400
TIMEOUT = 30

DEVICE_OFF = 'Turn on device code sign-in for Codex in ChatGPT security settings, or sign in another way.'
NETWORK = 'Could not reach ChatGPT. Check the connection and try again.'
REFUSED = 'ChatGPT did not accept this sign-in. Try Sign in another way.'
ENDED = 'ChatGPT ended this sign-in. Sign in again.'
KEYCHAIN = 'Could not save the ChatGPT sign-in in Keychain.'
KEYCHAIN_READ = 'Could not read the ChatGPT sign-in from Keychain.'
# What OpenAI answers when a refresh token was rotated, reused or revoked.
REVOKED_CODES = {'invalid_grant', 'refresh_token_expired', 'refresh_token_reused', 'refresh_token_invalidated'}


class SignInError(Exception):
    """A sign-in step failed; the message is shown to the user and never holds a token."""


class Revoked(SignInError):
    """OpenAI no longer accepts the refresh token; only a new sign-in helps."""


def _claims(jwt):
    parts = jwt.split('.') if isinstance(jwt, str) else []
    if len(parts) != 3:
        return {}
    try:
        claims = json.loads(base64.urlsafe_b64decode(parts[1] + '=' * (-len(parts[1]) % 4)))
    except (ValueError, TypeError):
        return {}
    return claims if isinstance(claims, dict) else {}


def _opener():
    # Like Go's default transport: proxies only from the environment, no redirects.
    return build_opener(ProxyHandler(getproxies_environment()), NoRedirect())


def _call(opener, method, url, *, json_body=None, form=None, headers=None):
    """(status, parsed JSON or {}) for any HTTP answer; SignInError(NETWORK) when unreachable."""
    sent = {'User-Agent': SAFARI, 'Accept': 'application/json', **(headers or {})}
    data = None
    if json_body is not None:
        data = json.dumps(json_body).encode()
        sent['Content-Type'] = 'application/json'
    elif form is not None:
        data = urlencode(form).encode()
        sent['Content-Type'] = 'application/x-www-form-urlencoded'
    try:
        with opener.open(Request(url, data=data, headers=sent, method=method), timeout=TIMEOUT) as response:
            status, raw = getattr(response, 'status', 200), response.read(1 << 20)
    except HTTPError as error:
        try:
            status, raw = error.code, error.read(1 << 16)
        except (OSError, HTTPException):
            status, raw = error.code, b''
        finally:
            error.close()
    except (URLError, OSError, HTTPException, ValueError):
        raise SignInError(NETWORK) from None
    try:
        parsed = json.loads(raw) if raw else {}
    except ValueError:
        parsed = {}
    return status, parsed if isinstance(parsed, dict) else {}


def _error_code(answer):
    error = answer.get('error')
    if isinstance(error, dict):
        return error.get('code') or error.get('type') or ''
    return error if isinstance(error, str) else ''


class CodexOAuth:
    """Codex's public OAuth client at auth.openai.com: device-code sign-in and refresh."""

    def __init__(self, opener=None, clock=time.time):
        self.opener = opener or _opener()
        self.clock = clock

    def device_start(self):
        status, answer = _call(self.opener, 'POST', f'{ISSUER}/api/accounts/deviceauth/usercode',
                               json_body={'client_id': CLIENT_ID})
        if status >= 500:
            raise SignInError(NETWORK)
        code = answer.get('user_code') or answer.get('usercode')
        if status != 200 or not code or not answer.get('device_auth_id'):
            raise SignInError(DEVICE_OFF)
        try:
            interval = max(1, int(answer.get('interval') or 5))
        except (TypeError, ValueError):
            interval = 5
        return {'device_auth_id': answer['device_auth_id'], 'user_code': code, 'interval': interval}

    def device_poll(self, device_auth_id, user_code):
        """The grant once the user approved, or None while still waiting."""
        status, answer = _call(self.opener, 'POST', f'{ISSUER}/api/accounts/deviceauth/token',
                               json_body={'device_auth_id': device_auth_id, 'user_code': user_code})
        if status in (403, 404):
            return None
        if status >= 500:
            raise SignInError(NETWORK)
        if status != 200 or not answer.get('authorization_code') or not answer.get('code_verifier'):
            raise SignInError(REFUSED)
        return answer

    def exchange(self, grant):
        return self._token({'grant_type': 'authorization_code', 'code': grant['authorization_code'],
                            'redirect_uri': DEVICE_REDIRECT, 'client_id': CLIENT_ID,
                            'code_verifier': grant['code_verifier']})

    def refresh(self, refresh_token):
        tokens = self._token({'grant_type': 'refresh_token', 'refresh_token': refresh_token,
                              'client_id': CLIENT_ID})
        # OpenAI may answer without a new refresh token; the old one still holds then.
        tokens.setdefault('refresh_token', refresh_token)
        return tokens

    def _token(self, form):
        status, answer = _call(self.opener, 'POST', f'{ISSUER}/oauth/token', form=form)
        if status in (400, 401) and (_error_code(answer) in REVOKED_CODES or status == 401):
            raise Revoked(ENDED)
        if status >= 500 or status == 429:
            raise SignInError(NETWORK)
        if status != 200 or not login_id(answer.get('access_token')):
            raise SignInError(REFUSED)
        return {key: answer[key] for key in ('access_token', 'refresh_token', 'id_token') if answer.get(key)}


def _website_opener():
    return build_opener(
        ProxyHandler(getproxies_environment()),
        NoRedirect(),
        HTTPCookieProcessor(http.cookiejar.CookieJar()),
    )


def website_session(access_token, opener_factory=None, clock=time.time):
    """A chatgpt.com website session {access_token, session_token} made from an OAuth access token."""
    who = identity(access_token)
    if not who:
        raise SignInError(REFUSED)
    opener = (opener_factory or _website_opener)()  # a fresh cookie jar every time
    browser = {'Origin': CHATGPT, 'x-i-am-a-browser': 'true'}
    _call(opener, 'GET', f'{CHATGPT}/api/auth/session')  # like the app: read the session first
    expires_in = max(1, int(who['expires'] - clock()))
    status, _ = _call(opener, 'POST', f'{CHATGPT}/api/auth/link-session',
                      json_body={'auth_token': access_token, 'expires_in': expires_in}, headers=browser)
    if status >= 500:
        raise SignInError(NETWORK)
    if not 200 <= status < 300:
        raise SignInError(REFUSED)
    status, session = _call(opener, 'GET', f'{CHATGPT}/api/auth/session')
    access, cookie = session.get('accessToken'), session.get('sessionToken')
    if status != 200 or not isinstance(cookie, str) or not cookie or login_id(access) != login_id(access_token):
        raise SignInError(REFUSED)
    return {'access_token': access, 'session_token': cookie}


def read_local(path=AUTH_FILE, clock=time.time):
    """The ChatGPT sign-in Codex keeps on this Mac, when Clovy may use it; never writes the file."""
    try:
        saved = json.loads(Path(path).read_text())
        tokens = saved['tokens']
        if saved.get('auth_mode') != 'chatgpt' or not isinstance(tokens, dict):
            return None
        provenance = tokens.get('oauth_provenance') or {}
        access = tokens.get('access_token')
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        return None
    if not isinstance(provenance, dict) or provenance.get('client_id') != CLIENT_ID:
        return None
    who = identity(access)
    if not who or who['expires'] - clock() <= DAY:
        return None
    email = _claims(tokens.get('id_token')).get('email')
    return {'access_token': access, 'email': email if isinstance(email, str) else '',
            'login_id': login_id(access), 'expires': who['expires']}


class Vault:
    """Device sign-in refresh tokens in Keychain, one generic password per bridge login id.
    Only the refresh token is kept: a re-link always refreshes, and `security -i`
    reads 4096 bytes at a time, so a line holding whole JWTs would run as several
    commands and save a broken item."""

    LINE_LIMIT = 4000
    NOT_FOUND = 44  # errSecItemNotFound, as `security` exits
    SAFE_LOGIN = re.compile(r'[A-Za-z0-9._-]{1,128}')

    def __init__(self, run=subprocess.run, fallback_path=None):
        self.run = run
        self.fallback_path = Path(fallback_path) if fallback_path else SUPPORT / 'dot' / 'tokens.json'
        self.lock = threading.Lock()

    @classmethod
    def _validate_login(cls, login):
        if not isinstance(login, str) or not cls.SAFE_LOGIN.fullmatch(login):
            raise SignInError(KEYCHAIN)

    def _read_fallback(self):
        try:
            saved = json.loads(self.fallback_path.read_text())
        except (OSError, ValueError):
            return {}
        return saved if isinstance(saved, dict) else {}

    def load(self, login):
        """The saved tokens, None when there is no item, SignInError when Keychain cannot be read."""
        if not isinstance(login, str) or not self.SAFE_LOGIN.fullmatch(login):
            return None
        if sys.platform != 'darwin':
            with self.lock:
                entry = self._read_fallback().get(login)
            return entry if isinstance(entry, dict) else None
        try:
            found = self.run(['/usr/bin/security', 'find-generic-password', '-a', login, '-s', KEYCHAIN_SERVICE,
                              '-w'], capture_output=True, timeout=8, check=True)
        except subprocess.CalledProcessError as error:
            if error.returncode == self.NOT_FOUND:
                return None
            raise SignInError(KEYCHAIN_READ) from None
        except (OSError, subprocess.SubprocessError):
            raise SignInError(KEYCHAIN_READ) from None
        try:
            tokens = json.loads(base64.b64decode(found.stdout.strip(), validate=False))
        except (TypeError, ValueError):
            return None
        return tokens if isinstance(tokens, dict) else None

    def save(self, login, tokens):
        self._validate_login(login)
        kept = {'refresh_token': tokens.get('refresh_token')}
        if not kept['refresh_token']:
            raise SignInError(KEYCHAIN)
        if sys.platform != 'darwin':
            try:
                with self.lock:
                    saved = self._read_fallback()
                    saved[login] = kept
                    self.fallback_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                    write_private(self.fallback_path, saved)
            except OSError:
                raise SignInError(KEYCHAIN) from None
            return
        encoded = base64.b64encode(json.dumps(kept, separators=(',', ':')).encode()).decode()
        # stdin keeps the token out of process arguments.
        command = f'add-generic-password -U -a {login} -s {KEYCHAIN_SERVICE} -w {encoded}\n'
        if len(command.encode()) >= self.LINE_LIMIT:
            raise SignInError(KEYCHAIN)
        try:
            self.run(['/usr/bin/security', '-i'], input=command, capture_output=True, text=True, timeout=10,
                     check=True)
        except (OSError, subprocess.SubprocessError):
            raise SignInError(KEYCHAIN) from None

    def clear(self, login):
        if not isinstance(login, str) or not self.SAFE_LOGIN.fullmatch(login):
            return
        if sys.platform != 'darwin':
            with self.lock:
                saved = self._read_fallback()
                if saved.pop(login, None) is not None:
                    try:
                        write_private(self.fallback_path, saved)
                    except OSError:
                        pass
            return
        try:
            self.run(['/usr/bin/security', 'delete-generic-password', '-a', login, '-s', KEYCHAIN_SERVICE],
                     capture_output=True, timeout=8, check=False)
        except (OSError, subprocess.SubprocessError):
            pass

class Links:
    """Which bridge logins Clovy linked, and from where: {login_id: {source, linkedAt}}. No tokens."""

    def __init__(self, path=LINKS_FILE):
        self.path = Path(path)
        self.lock = threading.Lock()

    def _read(self):
        try:
            saved = json.loads(self.path.read_text())
        except (OSError, ValueError):
            return {}
        return {key: value for key, value in saved.items() if isinstance(value, dict)} \
            if isinstance(saved, dict) else {}

    def all(self):
        with self.lock:
            return self._read()

    def get(self, login):
        return self.all().get(login)

    def put(self, login, source):
        if source not in SOURCES:
            raise ValueError(f'unknown sign-in source {source!r}')
        with self.lock:
            saved = self._read()
            saved[login] = {'source': source, 'linkedAt': int(time.time())}
            self.path.parent.mkdir(parents=True, exist_ok=True)
            write_private(self.path, saved)

    def remove(self, login):
        with self.lock:
            saved = self._read()
            if saved.pop(login, None) is not None:
                write_private(self.path, saved)


RELINK_BEFORE = 3 * DAY
WARN_WITHIN = DAY
CHECK_EVERY = 3600
DEVICE_LIFE = 15 * 60
BACKOFF_FIRST = 5 * 60
BACKOFF_MOST = 3600
ATTENTION = 'Sign in again soon. Clovy could not renew this ChatGPT sign-in.'
NO_LOCAL = 'ChatGPT on this Mac is not signed in. Use Sign in with ChatGPT instead.'
WINDOW = 'Finish or close the ChatGPT sign-in window first.'
SIGNED_OUT = ('BAD_CREDENTIALS', 'LOGGED_OUT')


class NeedsSignIn(SignInError):
    """Only a new sign-in by the person can fix this account (another account, or no tokens)."""


class NotYet(SignInError):
    """Nothing newer to re-link with yet; try again later."""


def _open_page(url):
    opener = '/usr/bin/open' if sys.platform == 'darwin' else 'xdg-open'
    subprocess.run([opener, url], capture_output=True, timeout=10, check=False)


def _thread(target):
    threading.Thread(target=target, daemon=True).start()


class DotSignIn:
    """Links Dots with ChatGPT sign-in or the account on this Mac, and keeps them linked."""

    def __init__(self, matrix, *, oauth=None, vault=None, links=None, local=read_local, website=website_session,
                 open_url=None, clock=time.time, sleep=time.sleep, spawn=None, bridge_token=None):
        self.matrix = matrix
        self.oauth = oauth or CodexOAuth(clock=clock)
        self.vault = vault or Vault()
        self.links = links or Links(Path(matrix.data) / 'links.json')
        self.read = local
        self.website = website
        self.open_url = open_url or _open_page
        self.clock = clock
        self.sleep = sleep
        self.spawn = spawn or _thread
        self.bridge_token = bridge_token or (
            lambda login: (matrix.chatgpt._credentials(login) or {}).get('access_token'))
        self.lock = threading.Lock()
        self.relink_lock = threading.Lock()
        self.device = {'state': 'idle'}
        self.device_turn = 0
        # Login id -> {'at': next try, 'wait': seconds}; at is infinite once only a new sign-in helps.
        self.retry = {}
        # Login id -> refreshed tokens Keychain has not taken yet.
        self.unsaved = {}
        # Accounts removed in Settings since they were last signed in on purpose.
        self.removed = set()

    # Shared steps.

    def _bridge_logins(self):
        return {login['id']: (login.get('state') or {}).get('state_event')
                for login in self.matrix.provision('/whoami')['logins']}

    def _attention_lock(self):
        return getattr(self.matrix, 'accounts_lock', None) or nullcontext()

    def _gone(self, login):
        with self.lock:
            return login in self.removed

    def _link(self, access, source, relinking=False, still_wanted=None):
        """Sign the bridge in with this token. A re-link checks, under the bridge's
        sign-in lock, that the account was not removed meanwhile; a sign-in the
        person started on purpose brings a removed account back."""
        login = login_id(access)
        session = self.website(access)
        if still_wanted is not None:
            wanted = still_wanted
        elif relinking:
            wanted = lambda: not self._gone(login)
        else:
            wanted = None
        result = self.matrix.sign_in(session['access_token'], session['session_token'], still_wanted=wanted)
        login = result['loginId']
        with self.lock:
            self.removed.discard(login)
        previous = self.links.get(login)
        self.links.put(login, source)
        if source == 'mac' and previous and previous.get('source') == 'device':
            self.vault.clear(login)
        with self.lock:
            self.retry.pop(login, None)
            if source == 'mac':
                self.unsaved.pop(login, None)
        with self._attention_lock():
            self.matrix.attention.pop(login, None)
        return {'loginId': login, 'added': bool(result.get('added'))}

    def _refuse_while_window_open(self):
        if self.matrix.window_open():
            raise DotError(WINDOW)

    # Use ChatGPT on this Mac.

    def local(self):
        found = self.read()
        if not found:
            return {}
        try:
            states = self._bridge_logins()
        except (OSError, ValueError, KeyError, TypeError):
            states = {}
        login = found['login_id']
        linked = login in states and states[login] not in SIGNED_OUT and login not in self.matrix.attention
        return {'email': found.get('email') or '', 'linked': linked}

    def import_local(self):
        found = self.read()
        if not found:
            raise SignInError(NO_LOCAL)
        self._refuse_while_window_open()
        return self._link(found['access_token'], 'mac')

    # Sign in with ChatGPT.

    def device_start(self):
        self._refuse_while_window_open()
        with self.lock:
            self.device_turn += 1
            turn = self.device_turn
            self.device = {'state': 'idle'}
        started = self.oauth.device_start()
        with self.lock:
            if turn != self.device_turn:
                return {'code': started['user_code'], 'url': DEVICE_PAGE}
            self.device = {'state': 'pending', 'code': started['user_code'], 'since': self.clock()}
        self.spawn(lambda: self._poll(turn, started))
        self.open_url(DEVICE_PAGE)
        return {'code': started['user_code'], 'url': DEVICE_PAGE}

    def _expired(self):
        """Mark a pending device sign-in expired once it is too old. Caller holds the lock."""
        if self.device['state'] == 'pending' and self.clock() - self.device['since'] >= DEVICE_LIFE:
            self.device = {'state': 'expired'}
        return self.device['state'] != 'pending'

    def _settle(self, turn, state):
        with self.lock:
            if turn == self.device_turn:
                self.device = state

    def _poll(self, turn, started):
        try:
            while True:
                with self.lock:
                    if turn != self.device_turn or self._expired():
                        return
                grant = self.oauth.device_poll(started['device_auth_id'], started['user_code'])
                if grant:
                    break
                self.sleep(started['interval'])
            tokens = self.oauth.exchange(grant)
            with self.lock:
                if turn != self.device_turn:
                    return
            login = login_id(tokens.get('access_token'))
            if not login or not tokens.get('refresh_token'):
                raise SignInError(REFUSED)
            self._keep(login, tokens)
            result = self._link(
                tokens['access_token'], 'device',
                still_wanted=lambda: self._device_active(turn),
            )
        except Exception as error:  # noqa: BLE001 - every failure becomes the row's message
            if not self._device_active(turn):
                return
            detail = str(error) if isinstance(error, (SignInError, DotError)) else NETWORK
            self._settle(turn, {'state': 'failed', 'detail': detail})
            return
        self._settle(turn, {'state': 'linked', 'added': result['added']})

    def _device_active(self, turn):
        with self.lock:
            return turn == self.device_turn

    def device_status(self):
        with self.lock:
            self._expired()
            return {key: value for key, value in self.device.items() if key != 'since'}

    def window_closed(self):
        """Today's sign-in window was closed: its sign-in no longer holds others off."""
        self.matrix.end_window()
        return {'ok': True}

    def device_open(self):
        """Open OpenAI's code page again for a sign-in still waiting for approval."""
        status = self.device_status()
        if status['state'] == 'pending':
            self.open_url(DEVICE_PAGE)
        return status

    def device_cancel(self):
        with self.lock:
            self.device_turn += 1
            self.device = {'state': 'idle'}
        return {'state': 'idle'}

    # Staying linked.

    def _keep(self, login, tokens):
        """Save tokens to Keychain, or hold them in memory until a save works. True when saved."""
        if self._gone(login):
            return False
        try:
            self.vault.save(login, tokens)
        except SignInError:
            with self.lock:
                if login not in self.removed:
                    self.unsaved[login] = tokens
            return False
        if self._gone(login):
            self.vault.clear(login)
            return False
        with self.lock:
            self.unsaved.pop(login, None)
        return True

    def relink_due(self):
        """One pass over the accounts Clovy linked: re-link those near expiry or signed out."""
        with self.relink_lock:
            if not self.matrix.token or self.matrix.window_open():
                return
            try:
                states = self._bridge_logins()
            except (OSError, ValueError, KeyError, TypeError):
                return
            links = self.links.all()
            active = set(states) & set(links)
            with self.lock:
                for stale in list(self.retry):
                    if stale not in active:
                        self.retry.pop(stale, None)
                for stale in list(self.unsaved):
                    if stale not in active:
                        self.unsaved.pop(stale, None)
            for login, record in links.items():
                if login in states:
                    self._check(login, record, states[login])

    def _check(self, login, record, state):
        now = self.clock()
        with self.lock:
            held = self.unsaved.get(login)
        if held:
            self._keep(login, held)
        who = identity(self.bridge_token(login))
        left = who['expires'] - now if who else 0
        if state not in SIGNED_OUT and left >= RELINK_BEFORE:
            return
        with self.lock:
            retry = self.retry.get(login)
        if retry and now < retry['at']:
            return
        try:
            self.relink(login, record)
        except (Revoked, NeedsSignIn):
            if self._gone(login):
                return
            with self.lock:
                self.retry[login] = {'at': float('inf'), 'wait': BACKOFF_MOST}
            with self._attention_lock():
                self.matrix.attention[login] = ATTENTION
        except (SignInError, DotError, OSError, ValueError, KeyError):
            if self._gone(login):
                return
            wait = min(retry['wait'] * 2, BACKOFF_MOST) if retry else BACKOFF_FIRST
            with self.lock:
                self.retry[login] = {'at': now + wait, 'wait': wait}
            if left < WARN_WITHIN:
                with self._attention_lock():
                    self.matrix.attention[login] = ATTENTION

    def relink(self, login, record=None):
        """Sign the bridge in again for one linked account, with a newer token of the same account."""
        record = record or self.links.get(login)
        if not record:
            return
        if record.get('source') == 'mac':
            found = self.read()
            if not found:
                raise NotYet(ATTENTION)  # Codex may write a fresh sign-in later
            if found['login_id'] != login:
                raise NeedsSignIn(ATTENTION)
            current = identity(self.bridge_token(login))
            if current and found['expires'] <= current['expires']:
                raise NotYet(ATTENTION)
            self._link(found['access_token'], 'mac', relinking=True)
            return
        with self.lock:
            held = self.unsaved.get(login)
        tokens = held or self.vault.load(login)
        if not tokens or not tokens.get('refresh_token'):
            raise NeedsSignIn(ATTENTION)
        fresh = {**tokens, **self.oauth.refresh(tokens['refresh_token'])}
        if login_id(fresh.get('access_token')) != login:
            raise NeedsSignIn(ATTENTION)
        if self._gone(login):
            return
        saved = self._keep(login, fresh)
        self._link(fresh['access_token'], 'device', relinking=True)
        if not saved and held:
            # The rotated refresh token has lived only in memory through a whole
            # re-link: a restart now would lose this sign-in.
            self.matrix.attention[login] = ATTENTION

    def _next_wait(self):
        now = self.clock()
        with self.lock:
            soonest = min((retry['at'] for retry in self.retry.values()), default=float('inf'))
        return max(60, min(CHECK_EVERY, soonest - now))

    def run(self, stop):
        """Catch up at startup, then check every hour (sooner when a retry is due)."""
        while not self.matrix.token:
            if stop.wait(5):
                return
        while True:
            try:
                self.relink_due()
            except Exception:  # noqa: BLE001 - keep the timer alive; the next pass tries again
                pass
            if stop.wait(self._next_wait()):
                return

    def forget(self, login):
        """An account was removed in Settings: never re-link it."""
        with self.lock:
            self.removed.add(login)
        self.links.remove(login)
        self.vault.clear(login)
        with self.lock:
            self.retry.pop(login, None)
            self.unsaved.pop(login, None)
