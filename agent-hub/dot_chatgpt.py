"""Clovy's own Dot features, talking to ChatGPT directly.

Beeper's Dots bridge (stock beeper/chatgpt-dots, unmodified) keeps each ChatGPT
account's sign-in in its bridge.db and renews it. Agent Hub reads that sign-in and
makes the calls below itself, the way Clovy's bridge patches used to make them
inside the bridge: older history, Dot's cloud browser, its name and character,
voice calls, its working status, and its current name and picture.

Agent Hub never renews or writes the sign-in. If ChatGPT says it expired, Agent Hub
reads bridge.db again (the bridge may have just renewed it) and otherwise reports
the failure, so the bridge and Agent Hub can never sign each other out.

Every call first checks, as the bridge did, that the Matrix room is a Dot room of
the owner's linked account and that ChatGPT still says it is that Dot's one-to-one
room with the signed-in user. Each method answers what the bridge's route answered,
or raises Refusal with the status and text the route would have sent.
"""

import base64
import binascii
import hashlib
from http.client import HTTPException
import math
from datetime import datetime, timezone
import json
import re
import sqlite3
import struct
import time
import unicodedata
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, quote, unquote, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener, getproxies_environment
import uuid
import zlib

BACKEND = 'https://chatgpt.com/backend-api'
REALTIME = 'https://chatgpt.com'
# The bridge's own request identity, unchanged, so ChatGPT sees the same client.
USER_AGENT = 'BeeperDotsBridge/0.1'
REQUEST_TIMEOUT = 30
RENEW_MARGIN = 5 * 60
READ_RETRY_DELAY = 1
MAX_RESPONSE = 4 << 20
MAX_SDP = 64 << 10
PAGE = 32
CALL_ID = re.compile(r'rtc_[A-Za-z0-9_-]{8,180}')
# The preset Dot avatars ChatGPT's own editor offers, in its order.
AVATARS = ['sunglasses', 'bow-tie', 'balancing-ball', 'cowboy', 'beanie', 'mustache', 'pirate',
           'feather', 'monocle', 'party-hat', 'bowler', 'headphones']
# The avatar type of a Dot drawn by ChatGPT's character editor. ChatGPT refuses to
# replace one of those with a preset.
RENDERED = 'rendered-interactive'
NAME_LIMIT = 40
# The character resource bundle ChatGPT's editor stamps on the characters it saves,
# used when Clovy is not given the installed app's own.
RESOURCE_BUNDLE = 'b0c8e5cd46036005caeb910fb296863b7f9d79761438d95e0828e06522dcc614'
SNAPSHOT_LIMIT = 2 << 20
SNAPSHOT_MINIMUM = 512
APPEARANCE_LIMIT = 16 << 10
EDIT_LIMIT = 4 << 20
AVATAR_LIMIT = 4 << 20
AVATAR_HOSTS = ('.oaiusercontent.com', '.oaistatic.com')
SANITIZE = re.compile(r'[^a-zA-Z0-9 _.,:;()/-]')
NO_VALUE = object()
# What Go's strings.Fields splits on (unicode.IsSpace). Python's str.split also splits
# on \x1c to \x1f, which Go keeps, so a name with them is refused as Go refuses it.
GO_WS = ('\t\n\v\f\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008'
         '\u2009\u200a\u2028\u2029\u202f\u205f\u3000')
GO_SPACE = re.compile('[' + GO_WS + ']+')
TIMESTAMP = re.compile(r'(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(Z|z|[+-]\d{2}:\d{2})')


class Refusal(Exception):
    """What the bridge's route answered instead of a result: its status and text."""

    def __init__(self, code, detail):
        super().__init__(detail)
        self.code = code
        self.detail = detail


class Upstream(Exception):
    """ChatGPT answered with an error status (the bridge's chatgpt.HTTPError)."""

    def __init__(self, status, path, detail='', body=''):
        super().__init__(f'ChatGPT returned HTTP {status}' + (f': {detail}' if detail else ''))
        self.status = status
        self.path = path
        self.detail = detail
        self.body = body


class Failure(Exception):
    """Any other failure, with the bridge's error text."""


class Missing(Failure):
    """ChatGPT did not return the requested message (chatgpt.ErrMessageNotFound)."""


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def upstream_error(error):
    """Read ChatGPT's error the way the bridge's newHTTPError does."""
    try:
        raw = error.read(4096)
    except (OSError, HTTPException):
        raw = b''
    finally:
        error.close()
    text = raw.decode(errors='replace')
    detail, body = '', text.strip(GO_WS)
    try:
        parsed = json.loads(raw)
    except ValueError:
        parsed = None
    if isinstance(parsed, dict) and 'detail' in parsed:
        value = parsed['detail']
        try:
            body = raw_values(text)['detail'].strip(GO_WS)
        except (ValueError, KeyError, IndexError):
            body = json.dumps(value, separators=(',', ':'), ensure_ascii=False)
        if isinstance(value, str):
            detail = value.strip(GO_WS)
        elif isinstance(value, dict) and isinstance(value.get('message'), str):
            detail = value['message'].strip(GO_WS)
        elif value is None:
            message = (parsed.get('error') or {}).get('message') if isinstance(parsed.get('error'), dict) else None
            detail = message.strip(GO_WS) if isinstance(message, str) else ''
    elif isinstance(parsed, dict) and isinstance(parsed.get('error'), dict):
        message = parsed['error'].get('message')
        detail = message.strip(GO_WS) if isinstance(message, str) else ''
    return Upstream(error.code, urlsplit(error.geturl() or '').path, detail,
                    body.encode()[:500].decode(errors='ignore'))


def fields(text):
    """Go's strings.Fields."""
    return [part for part in GO_SPACE.split(text) if part]


def raw_values(text):
    """The raw text of each top-level value of a JSON object, as Go's json.RawMessage keeps it."""
    decoder, values = json.JSONDecoder(), {}
    skip = re.compile(r'[ \t\n\r]*')
    at = skip.match(text, 0).end()
    if text[at:at + 1] != '{':
        return values
    at = skip.match(text, at + 1).end()
    while at < len(text) and text[at] != '}':
        key, at = decoder.raw_decode(text, at)
        at = skip.match(text, at).end() + 1
        start = skip.match(text, at).end()
        _, at = decoder.raw_decode(text, start)
        values[key] = text[start:at]
        at = skip.match(text, at).end()
        if text[at:at + 1] == ',':
            at = skip.match(text, at + 1).end()
    return values


def identity(token):
    """The account, user and expiry a ChatGPT access token carries, or None."""
    parts = token.split('.') if isinstance(token, str) else []
    if len(parts) != 3:
        return None
    try:
        claims = json.loads(base64.urlsafe_b64decode(parts[1] + '=' * (-len(parts[1]) % 4)))
        auth = claims.get('https://api.openai.com/auth') or {}
        account, user, expires = auth.get('chatgpt_account_id'), auth.get('chatgpt_user_id'), claims.get('exp')
    except (ValueError, TypeError, AttributeError, binascii.Error):
        return None
    if (not isinstance(account, str) or not account
            or not isinstance(user, str) or not user
            or not isinstance(expires, (int, float)) or isinstance(expires, bool) or expires <= 0):
        return None
    account_user = auth.get('chatgpt_account_user_id')
    return {'account': account, 'user': user,
            'account_user': account_user if isinstance(account_user, str) else '',
            'expires': expires}



def login_id(token):
    """The bridge's login id for a token's ChatGPT account and user (pkg/connector/login.go), or None."""
    who = identity(token)
    if not who:
        return None
    return hashlib.sha256(f"{who['account']}\x00{who['user']}".encode()).hexdigest()

def instant(value):
    """A ChatGPT timestamp as (seconds, nanoseconds, text as Go writes it), or None.
    Go writes RFC 3339 with trailing zeros of the fraction dropped and a zero offset as Z."""
    if value is None:
        return None
    match = TIMESTAMP.fullmatch(value) if isinstance(value, str) else None
    if not match:
        raise Failure('invalid ChatGPT timestamp')
    year, month, day, hour, minute, second, fraction, offset = match.groups()
    if offset in ('Z', 'z'):
        shift = 0
    else:
        shift = (int(offset[1:3]) * 60 + int(offset[4:6])) * 60 * (1 if offset[0] == '+' else -1)
    try:
        moment = datetime(int(year), int(month), int(day), int(hour), int(minute), int(second), tzinfo=timezone.utc)
    except ValueError as error:
        raise Failure('invalid ChatGPT timestamp') from error
    seconds = int(moment.timestamp()) - shift
    fraction = (fraction or '')[:9]
    nanos = int(fraction.ljust(9, '0') or 0)
    if seconds == -62135596800 and nanos == 0 and shift == 0:
        return None  # Go's zero time
    digits = fraction.rstrip('0')
    text = f'{year}-{month}-{day}T{hour}:{minute}:{second}' + (f'.{digits}' if digits else '')
    return seconds, nanos, text + ('Z' if shift == 0 else offset)


class Session:
    """One verified Dot room of one signed-in account."""

    def __init__(self, room, profile, state, login, credentials, who):
        self.room = room
        self.profile = profile
        self.state = state
        self.login = login
        self.credentials = credentials
        self.identity = who
        self.verified = None


class DotChatGPT:
    def __init__(self, database, owner, *, opener=None, sleep=time.sleep, clock=time.time):
        self.database = database
        self.owner = owner
        # Like Go's default transport: proxies only from the environment, no redirects.
        self.opener = opener or build_opener(ProxyHandler(getproxies_environment()), NoRedirect())
        self.sleep = sleep
        self.clock = clock

    # Reading the bridge's sign-in.

    def _read(self, room_mxid):
        """The ChatGPT room, its saved state and the sign-in behind a Matrix room."""
        try:
            db = sqlite3.connect(self.database.resolve().as_uri() + '?mode=ro', uri=True, timeout=5)
        except sqlite3.Error as error:
            raise Refusal(404, 'Dot room not found') from error
        try:
            portal = db.execute('SELECT id, receiver FROM portal WHERE mxid = ?', (room_mxid,)).fetchone()
            if not portal or not portal[1]:
                raise Refusal(404, 'Dot room not found')
            login = db.execute('SELECT metadata FROM user_login WHERE id = ? AND user_mxid = ?',
                               (portal[1], self.owner)).fetchone()
        except sqlite3.Error as error:
            raise Refusal(404, 'Dot room not found') from error
        finally:
            db.close()
        if not login:
            raise Refusal(404, 'Dot room not found')
        try:
            metadata = json.loads(login[0])
        except (TypeError, ValueError):
            metadata = {}
        return portal[0], portal[1], metadata

    def _credentials(self, login):
        try:
            db = sqlite3.connect(self.database.resolve().as_uri() + '?mode=ro', uri=True, timeout=5)
            try:
                row = db.execute('SELECT metadata FROM user_login WHERE id = ? AND user_mxid = ?',
                                 (login, self.owner)).fetchone()
            finally:
                db.close()
            return (json.loads(row[0]).get('credentials') or {}) if row else {}
        except (sqlite3.Error, TypeError, ValueError, AttributeError):
            return {}

    def session(self, room_mxid, deadline):
        """The bridge's reactionClient: a verified Dot room, or the route's refusal."""
        room, login, metadata = self._read(room_mxid)
        rooms = metadata.get('rooms') if isinstance(metadata.get('rooms'), dict) else {}
        state = rooms.get(room)
        credentials = metadata.get('credentials') if isinstance(metadata.get('credentials'), dict) else {}
        who = identity(credentials.get('access_token'))
        profile = state.get('profile') if isinstance(state, dict) else None
        if not isinstance(profile, dict) or who is None:
            raise Refusal(502, 'The Dot room could not be verified')
        session = Session(room, profile, state, login, credentials, who)
        try:
            session.verified = self.verify(session, deadline)
            dot, human = self.members(session, session.verified)
        except (Upstream, Failure) as error:
            raise Refusal(502, 'The Dot room could not be verified') from error
        if dot != state.get('dot_member') or human != state.get('human_member'):
            raise Refusal(502, 'The Dot room could not be verified')
        return session

    def verify(self, session, deadline):
        profile = session.profile
        room = self.do(session, 'GET', '/messaging/rooms/' + quote(profile.get('messaging_room_id') or '', safe=''),
                       deadline=deadline)
        if (not isinstance(room, dict) or room.get('type') != 'DM' or room.get('app_source') != 'chatgpt:messaging'
                or room.get('id') != profile.get('messaging_room_id') or room.get('aeon_id') != profile.get('id')):
            raise Failure('room is not the discovered Dot room')
        members = room.get('members') if isinstance(room.get('members'), list) else []
        if not any(isinstance(m, dict) and m.get('aeon_id') == profile.get('id') and m.get('account_user_id')
                   for m in members):
            raise Failure('Dot room has no verified Dot member')
        return room

    @staticmethod
    def members(session, room):
        """The bridge's roomMembers: the one Dot and the one human, who must be the signed-in user."""
        dot = human = ''
        members = [m for m in room.get('members') or [] if isinstance(m, dict)]
        for member in members:
            aeon = member.get('aeon_id') or ''
            if aeon == session.profile.get('id'):
                dot = member.get('account_user_id') or ''
            elif aeon == '':
                if human:
                    raise Failure('Dot room has multiple human members')
                human = member.get('account_user_id') or ''
        if not dot or not human or len(room.get('members') or []) != 2:
            raise Failure('expected a verified one-to-one Dot room')
        who = session.identity
        if human not in (who['user'], who['account_user']):
            raise Failure('room human member does not match token user')
        return dot, human

    # Calling ChatGPT with the bridge's sign-in.

    def do(self, session, method, path, body=None, *, origin=BACKEND, expect='json', deadline):
        """The bridge's doAt: one retry for a read that met a 502 to 504."""
        try:
            return self.attempt(session, method, origin + path, body, expect, deadline)
        except Upstream as error:
            if method != 'GET' or not 502 <= error.status <= 504:
                raise
            if deadline - self.clock() <= READ_RETRY_DELAY:
                raise
            self.sleep(READ_RETRY_DELAY)
            return self.attempt(session, method, origin + path, body, expect, deadline)

    def attempt(self, session, method, target, body, expect, deadline):
        if session.identity['expires'] - self.clock() < RENEW_MARGIN:
            self._reload(session)
        try:
            return self.request(session, method, target, body, expect, deadline)
        except Upstream as error:
            if error.status != 401 or not self._reload(session):
                raise
            return self.request(session, method, target, body, expect, deadline)

    def _reload(self, session):
        """Take the bridge's renewed sign-in, if it has one. Never renews it here."""
        credentials = self._credentials(session.login)
        who = identity(credentials.get('access_token'))
        if who is None or credentials.get('access_token') == session.credentials.get('access_token'):
            return False
        if who['account'] != session.identity['account']:
            return False
        session.credentials, session.identity = credentials, who
        return True

    def request(self, session, method, target, body, expect, deadline):
        content_type = 'application/json'
        data = None
        if isinstance(body, Multipart):
            data, content_type = body.data, body.content_type
        elif isinstance(body, SDP):
            data, content_type = body.text.encode(), 'application/sdp'
        elif body is not None:
            data = json.dumps(body, separators=(',', ':'), ensure_ascii=False).encode()
        remaining = deadline - self.clock()
        if remaining <= 0:
            raise Failure('context deadline exceeded')
        account = session.identity['account']
        source = Request(target, data=data, method=method, headers={
            'Authorization': 'Bearer ' + session.credentials['access_token'],
            'ChatGPT-Account-Id': account,
            'X-OpenAI-Expected-Account-Id': account,
            'Content-Type': content_type,
            'User-Agent': USER_AGENT,
        })
        try:
            with self.opener.open(source, timeout=min(REQUEST_TIMEOUT, remaining)) as response:
                if expect is None:
                    return None
                if expect == 'sdp':
                    return screen_answer(response)
                if expect == 'call':
                    return voice_call(response)
                raw = response.read(MAX_RESPONSE + 1)
        except HTTPError as error:
            raise upstream_error(error) from None
        except (URLError, OSError, HTTPException, ValueError) as error:
            if deadline - self.clock() <= 0:
                raise Failure('context deadline exceeded') from error
            raise Failure('ChatGPT transport failed; delivery may be unknown') from error
        if len(raw) > MAX_RESPONSE:
            raise Failure('ChatGPT response exceeded the supported size')
        try:
            return json.loads(raw)
        except ValueError as error:
            raise Failure('ChatGPT returned an unexpected response') from error

    def _any_session(self):
        """Return a minimal Session for the first valid ChatGPT login stored in bridge.db."""
        try:
            db = sqlite3.connect(self.database.resolve().as_uri() + '?mode=ro', uri=True, timeout=5)
            try:
                rows = db.execute(
                    'SELECT id, metadata FROM user_login WHERE user_mxid = ? ORDER BY id',
                    (self.owner,),
                ).fetchall()
            finally:
                db.close()
        except (sqlite3.Error, OSError) as error:
            raise Refusal(503, 'ChatGPT transcription requires a connected Dot account.') from error
        for login, raw_meta in rows:
            try:
                metadata = json.loads(raw_meta)
            except (TypeError, ValueError):
                continue
            credentials = metadata.get('credentials') if isinstance(metadata.get('credentials'), dict) else {}
            who = identity(credentials.get('access_token'))
            if who is not None:
                return Session('', {}, {}, login, credentials, who)
        raise Refusal(503, 'ChatGPT transcription requires a signed-in Dot account.')

    def transcribe(self, audio_bytes, *, filename='speech.wav', content_type='audio/wav',
                   room_mxid=None, language=None):
        """Transcribe speech via ChatGPT's /backend-api/transcribe using the connected Dot session."""
        if not audio_bytes:
            raise Refusal(400, 'No audio was recorded.')
        deadline = self.clock() + 30
        session = None
        if room_mxid:
            try:
                _, login, metadata = self._read(room_mxid)
                credentials = metadata.get('credentials') if isinstance(metadata.get('credentials'), dict) else {}
                who = identity(credentials.get('access_token'))
                if who is not None:
                    session = Session('', {}, {}, login, credentials, who)
            except Refusal:
                session = None
        if session is None:
            session = self._any_session()
        form = Multipart()
        form.file('file', filename, content_type, audio_bytes)
        if language and isinstance(language, str):
            form.field('language', language[:16])
        result = self.do(session, 'POST', '/transcribe', form.close(), deadline=deadline)
        text = result.get('text') if isinstance(result, dict) else None
        if not isinstance(text, str):
            raise Failure('ChatGPT did not return a transcript.')
        return {'text': text.strip(), 'provider': 'chatgpt'}

    # Working status: GET /v3/clovy/activity/{room}.

    def activity(self, room_mxid):
        deadline = self.clock() + 8
        session = self.session(room_mxid, deadline)
        if not session.profile.get('id'):
            raise Refusal(502, "ChatGPT could not read Dot's working status")
        try:
            activity = self.do(session, 'GET', '/tbo/' + quote(session.profile['id'], safe='') + '/activity/header',
                               deadline=deadline)
        except (Upstream, Failure) as error:
            raise Refusal(502, "ChatGPT could not read Dot's working status") from error
        if not isinstance(activity, dict):
            raise Refusal(502, "ChatGPT could not read Dot's working status")
        text, short = activity.get('text'), activity.get('short_text')
        revision = activity.get('revision')
        return {'text': text if isinstance(text, str) else '', 'shortText': short if isinstance(short, str) else '',
                'shimmer': activity.get('should_shimmer_dot_name') is True,
                'revision': revision if isinstance(revision, int) and not isinstance(revision, bool) else 0}

    # Dot's cloud browser: POST /v3/clovy/computer/{room}.

    def computer(self, room_mxid, offer):
        self._read(room_mxid)
        if not browser_offer(offer):
            raise Refusal(400, 'A view-only WebRTC offer is required')
        deadline = self.clock() + 45
        session = self.session(room_mxid, deadline)
        try:
            return {'answer': self.browser_session(session, offer, deadline)}
        except Upstream as error:
            raise Refusal(502, f'ChatGPT rejected the Dot viewer request (HTTP {error.status})') from error
        except Failure as error:
            raise Refusal(502, 'Dot’s cloud browser is unavailable') from error

    def browser_session(self, session, offer, deadline):
        profile = session.profile
        if not profile.get('id') or not profile.get('active_root_thread_id'):
            raise Failure('unverified Dot screen session')
        base = '/tbo/' + quote(profile['id'], safe='') + '/environment'

        def status():
            result = self.do(session, 'GET', base + '/status', deadline=deadline)
            return result.get('status') if isinstance(result, dict) else None

        current = status()
        if current == 'offline':
            self.do(session, 'POST', base + '/wake', expect=None, deadline=deadline)
            current = status()
        waits = (0.4, 0.7, 1.0)
        step = 0
        while current != 'connected':
            if deadline - self.clock() <= 1.5:
                raise Failure('context deadline exceeded')
            self.sleep(waits[min(step, len(waits) - 1)])
            step += 1
            current = status()
        query = urlencode({'aeon_id': profile['id'], 'source': 'aeon', 'thread_id': profile['active_root_thread_id']})
        return self.do(session, 'POST', '/realtime/cua?' + query, SDP(offer), origin=REALTIME, expect='sdp',
                       deadline=deadline)

    def environment_status(self, room_mxid, *, wake=False):
        """Return Dot's cloud browser environment status ('connected'|'offline'|'waking'), optionally waking it."""
        deadline = self.clock() + 10
        session = self.session(room_mxid, deadline)
        profile = session.profile
        if not profile.get('id'):
            return {'status': 'unknown'}
        base = '/tbo/' + quote(profile['id'], safe='') + '/environment'
        try:
            result = self.do(session, 'GET', base + '/status', deadline=deadline)
            state = result.get('status') if isinstance(result, dict) else 'unknown'
            if wake and state == 'offline':
                self.do(session, 'POST', base + '/wake', expect=None, deadline=deadline)
                state = 'waking'
            return {'status': state if isinstance(state, str) else 'unknown'}
        except (Upstream, Failure):
            return {'status': 'unknown'}

    def inspector(self, room_mxid):
        """Collect Dot's full profile, activity log, environment status, and pause/device state."""
        deadline = self.clock() + 12
        session = self.session(room_mxid, deadline)
        profile = session.profile
        dot_id = quote(profile.get('id') or '', safe='')
        if not dot_id:
            return {'computerStatus': 'unknown', 'activityItems': [], 'paused': False, 'devices': [], 'profile': {}}
        env_status = 'unknown'
        try:
            env = self.do(session, 'GET', f'/tbo/{dot_id}/environment/status', deadline=deadline)
            if isinstance(env, dict) and isinstance(env.get('status'), str):
                env_status = env['status']
        except (Upstream, Failure):
            pass

        tbo = {}
        try:
            raw_tbo = self.do(session, 'GET', f'/tbo/{dot_id}', deadline=deadline)
            if isinstance(raw_tbo, dict):
                tbo = raw_tbo
        except (Upstream, Failure):
            pass

        activity_items = []
        for path in (f'/tbo/{dot_id}/activity', f'/tbo/{dot_id}/tasks'):
            try:
                raw_act = self.do(session, 'GET', path, deadline=deadline)
                rows = None
                if isinstance(raw_act, list):
                    rows = raw_act
                elif isinstance(raw_act, dict):
                    for key in ('items', 'activities', 'tasks', 'runs', 'events'):
                        if isinstance(raw_act.get(key), list):
                            rows = raw_act[key]
                            break
                if rows:
                    for item in rows[:25]:
                        if isinstance(item, dict):
                            activity_items.append({
                                'id': str(item.get('id') or item.get('task_id') or len(activity_items)),
                                'title': str(item.get('title') or item.get('name') or item.get('summary') or 'Task'),
                                'status': str(item.get('status') or item.get('state') or 'Completed'),
                                'detail': str(item.get('detail') or item.get('description') or item.get('subtitle') or ''),
                                'at': item.get('updated_at') or item.get('created_at') or '',
                            })
                    break
            except (Upstream, Failure):
                continue

        devices = []
        raw_devices = tbo.get('devices') if isinstance(tbo.get('devices'), list) else []
        for dev in raw_devices[:10]:
            if isinstance(dev, dict):
                devices.append({
                    'id': str(dev.get('id') or len(devices)),
                    'name': str(dev.get('name') or dev.get('hostname') or 'Device'),
                    'status': str(dev.get('status') or ('Connected' if dev.get('connected') else 'No access')),
                })

        return {
            'computerStatus': env_status,
            'paused': bool(tbo.get('paused') or tbo.get('is_paused')),
            'activityItems': activity_items,
            'devices': devices,
            'profile': {
                'name': tbo.get('name') or profile.get('name') or 'Dot',
                'instructions': tbo.get('instructions') or tbo.get('system_prompt') or '',
            },
        }

    def set_paused(self, room_mxid, paused):
        """Pause or resume Dot via ChatGPT's /tbo/{id} endpoint."""
        deadline = self.clock() + 10
        session = self.session(room_mxid, deadline)
        dot_id = quote(session.profile.get('id') or '', safe='')
        if not dot_id:
            raise Failure('Dot profile ID unavailable')
        action = 'pause' if paused else 'resume'
        try:
            self.do(session, 'POST', f'/tbo/{dot_id}/{action}', {}, deadline=deadline)
            return {'paused': bool(paused)}
        except (Upstream, Failure):
            try:
                self.do(session, 'PATCH', f'/tbo/{dot_id}', {'is_paused': bool(paused)}, deadline=deadline)
                return {'paused': bool(paused)}
            except (Upstream, Failure) as error:
                raise Failure('Could not update Dot pause state') from error

    # Voice calls: POST /v3/clovy/voice/{room}/{start|attach|stop}.

    def voice(self, room_mxid, action, payload):
        self._read(room_mxid)
        if action not in ('start', 'attach', 'stop'):
            raise Refusal(404, '404 page not found')
        payload = payload if isinstance(payload, dict) else {}
        if set(payload) - {'offer', 'callId', 'durationMs'}:
            raise Refusal(400, 'Invalid Dot voice request')
        raw_offer = payload.get('offer')
        raw_call_id = payload.get('callId')
        raw_duration = payload.get('durationMs')
        offer = '' if raw_offer is None else raw_offer
        call_id = '' if raw_call_id is None else raw_call_id
        duration = 0 if raw_duration is None else raw_duration
        if (not isinstance(offer, str) or not isinstance(call_id, str)
                or not isinstance(duration, int) or isinstance(duration, bool) or duration < 0):
            raise Refusal(400, 'Invalid Dot voice request')
        if action == 'start':
            if not offer or call_id:
                raise Refusal(400, 'A WebRTC audio offer is required')
        elif not call_id or offer:
            raise Refusal(400, 'A Dot voice call ID is required')
        deadline = self.clock() + 45
        session = self.session(room_mxid, deadline)
        try:
            path = self.voice_path(session, call_id, action)
            if action == 'start':
                if not voice_offer(offer):
                    raise Failure('a two-way audio offer is required')
                call = self.do(session, 'POST', path, {'sdp': offer}, expect='call', deadline=deadline)
                return {'answer': call['answer'], 'callId': call['callId'], 'attachmentOwner': call['attachmentOwner']}
            if action == 'attach':
                self.do(session, 'POST', path, expect=None, deadline=deadline)
                return {'attached': True}
            body = {'client_duration_ms': duration} if duration > 0 else None
            self.do(session, 'POST', path, body, expect=None, deadline=deadline)
            return {'stopped': True}
        except (Upstream, Failure) as error:
            raise Refusal(502, voice_error(error, action)) from error

    @staticmethod
    def voice_path(session, call_id, action):
        profile = session.profile
        if not profile.get('id') or not profile.get('active_root_thread_id'):
            raise Failure('unverified Dot voice session')
        path = '/tbo/' + quote(profile['id'], safe='') + '/voice/calls'
        if not call_id:
            return path
        if not CALL_ID.fullmatch(call_id):
            raise Failure('invalid Dot voice call ID')
        return path + '/' + quote(call_id, safe='') + '/' + action

    # Name and character: GET and PATCH /v3/clovy/profile/{room}.

    def profile(self, room_mxid, edit=None):
        self._read(room_mxid)
        if isinstance(edit, dict) and isinstance(edit.get('character'), dict):
            edit = {**edit, 'character': dict(edit['character'])}  # leave the caller's edit as it was
        if edit is not None:
            size = len(json.dumps(edit, separators=(',', ':')).encode())
            if (size > EDIT_LIMIT or not isinstance(edit, dict) or not edit_shape(edit)
                    or edit.get('name') is None and edit.get('avatar') is None and edit.get('character') is None):
                raise Refusal(400, 'A name or avatar is required')
        deadline = self.clock() + 60
        session = self.session(room_mxid, deadline)
        dot = quote(session.profile.get('id') or '', safe='')
        try:
            current = self.do(session, 'GET', '/tbo/' + dot, deadline=deadline)
            current = current if isinstance(current, dict) else {}
            if edit is not None:
                try:
                    change, character = profile_change(edit, current)
                except Failure as invalid:
                    raise Refusal(400, str(invalid)) from None
                if character is not None:
                    manifest = self.character_manifest(session, character, edit['character'].get('bundle') or '',
                                                       edit['character']['picture'], deadline)
                    change['avatar_type'], change['avatar_manifest'] = RENDERED, manifest
                if any(key in change for key in ('display_name', 'avatar', 'avatar_type')):
                    if 'avatar' in change:
                        change['only_if_default_avatar'] = False
                    ordered = {key: change[key] for key in
                               ('display_name', 'avatar', 'only_if_default_avatar', 'avatar_type', 'avatar_manifest')
                               if key in change}
                    current = self.do(session, 'PATCH', '/tbo/' + dot, ordered, deadline=deadline)
                    current = current if isinstance(current, dict) else {}
        except Upstream as error:
            raise Refusal(502, f'ChatGPT rejected the Dot profile request (HTTP {error.status})') from error
        except Failure as error:
            raise Refusal(502, 'ChatGPT could not be reached') from error
        return project_profile(current)

    def character_manifest(self, session, appearance, bundle, picture, deadline):
        """Upload a character's picture the way ChatGPT's editor does and return the
        avatar_manifest to save."""
        picture = snapshot_png(picture)
        manifest = {'schema_version': 1, 'resource_bundle_id': bundle or RESOURCE_BUNDLE, 'appearance': appearance}
        upload = Multipart()
        upload.file('file', 'avatar.png', 'image/png', picture)
        upload.field('avatar_manifest', json.dumps(manifest, separators=(',', ':'), ensure_ascii=False))
        response = self.do(session, 'POST', '/cloud-aeons/avatar-snapshots', upload.close(), deadline=deadline)
        snapshot = response.get('snapshot') if isinstance(response, dict) else None
        if not isinstance(snapshot, dict):
            raise Failure('ChatGPT returned no character picture')
        manifest['snapshot'] = snapshot
        return manifest

    # Older messages: GET /v3/clovy/history/{room}?before=.

    def history(self, room_mxid, before=''):
        self._read(room_mxid)
        if len(before) > 512:
            raise Refusal(400, 'Invalid history cursor')
        deadline = self.clock() + 12
        session = self.session(room_mxid, deadline)
        try:
            return self.read_history(session, before, deadline)
        except (Upstream, Failure) as error:
            raise Refusal(502, 'Older Dot messages are unavailable') from error

    def read_history(self, session, before, deadline):
        state, room = session.state, session.profile.get('messaging_room_id') or ''
        initial = before == ''
        baseline = state.get('baseline') or ''
        if initial:
            before = baseline
        if initial and not before:
            page = self.messages(session, room, 'after', '', deadline)
        else:
            try:
                page = self.messages(session, room, 'before', before, deadline)
            except (Upstream, Missing) as error:
                if not initial or not missing(error):
                    raise
                # ChatGPT can forget the message the Dot was linked at; start from the
                # newest page instead and walk back from there.
                page = self.messages(session, room, 'after', '', deadline)
        items = list(page['items'])
        result = {'messages': [], 'before': older_cursor(page, before)}
        if initial and baseline:
            try:
                message = self.message(session, room, baseline, deadline)
            except (Upstream, Missing) as error:
                if not missing(error):
                    raise
                message = None
            if message is not None:
                items.append(message)
        result['messages'] = project_history(state, items)
        return result

    def messages(self, session, room, direction, cursor, deadline):
        if direction == 'before' and not cursor:
            raise Failure('missing older Dot history cursor')
        query = {'limit': str(PAGE)}
        if cursor:
            query[direction] = cursor
        page = self.do(session, 'GET', '/messaging/rooms/' + quote(room, safe='') + '/messages?' + urlencode(query),
                       deadline=deadline)
        return read_page(page)

    def message(self, session, room, message_id, deadline):
        if not message_id:
            raise Failure('refusing unverified Dot room or missing message identity')
        query = urlencode({'around': message_id, 'limit': str(PAGE)})
        page = read_page(self.do(session, 'GET', '/messaging/rooms/' + quote(room, safe='') + '/messages?' + query,
                                 deadline=deadline))
        for item in sorted(page['items'], key=created_key):
            if item.get('id') == message_id:
                return item
        raise Missing('ChatGPT did not return the requested message')

    # Dot's current name and picture, which the bridge copied into Matrix every 20 seconds.

    def look(self, room_mxid):
        """Dot's name, picture URL and picture identity as ChatGPT has them now."""
        session = self.session(room_mxid, self.clock() + 15)
        member = next((m for m in session.verified.get('members') or []
                       if isinstance(m, dict) and m.get('account_user_id') == session.state.get('dot_member')), {})
        name = member.get('name') if isinstance(member.get('name'), str) else ''
        url = member.get('avatar_url') if isinstance(member.get('avatar_url'), str) else ''
        return {'name': name.strip(GO_WS), 'avatarUrl': url, 'avatarId': avatar_id(member)}

    def picture(self, url):
        """Download Dot's picture from ChatGPT's storage, as the bridge's DotAvatar does."""
        parts = urlsplit(url)
        host = parts.hostname or ''
        if (parts.scheme != 'https' or parts.username or parts.password or parts.port
                or not (host.endswith(AVATAR_HOSTS) or host == 'cdn.openai.com')):
            raise Failure('Dot avatar uses an unsupported storage origin')
        try:
            with self.opener.open(Request(url, headers={'User-Agent': USER_AGENT}), timeout=REQUEST_TIMEOUT) as response:
                data = response.read(AVATAR_LIMIT + 1)
        except HTTPError as error:
            error.close()
            raise Failure('Dot avatar download failed') from error
        except (OSError, ValueError, HTTPException) as error:
            raise Failure('Dot avatar download failed') from error
        if len(data) > AVATAR_LIMIT:
            raise Failure('Dot avatar exceeds the supported download size')
        kind, width, height = image_kind(data)
        if not kind or not 1 <= width <= 4096 or not 1 <= height <= 4096:
            raise Failure('Dot avatar must be a supported raster image no larger than 4096 pixels')
        return kind, data


def missing(error):
    """Whether ChatGPT no longer has the message asked for."""
    return isinstance(error, Missing) or isinstance(error, Upstream) and error.status == 404


def created_key(item):
    moment = item.get('_created')
    return (moment[0], moment[1]) if moment else (-1 << 62, 0)


def read_page(page):
    if not isinstance(page, dict):
        raise Failure('ChatGPT returned an unexpected message page')
    items = []
    for item in page.get('items') or []:
        if not isinstance(item, dict):
            raise Failure('ChatGPT returned an unexpected message')
        items.append({**item, '_created': instant(item.get('created_at'))})
    prev = page.get('prev_cursor')
    return {'items': items, 'prev': prev if isinstance(prev, str) else ''}


def older_cursor(page, before):
    cursor = page['prev']
    # The native endpoint sometimes omits prev_cursor even for a full page.
    if not cursor and len(page['items']) == PAGE:
        oldest = None
        for row in page['items']:
            if row.get('id') and row['_created'] and (oldest is None or created_key(row) < created_key(oldest)):
                oldest = row
        if oldest is not None:
            cursor = oldest['id']
    return '' if cursor == before else cursor


def project_history(state, rows):
    linked = instant(state.get('linked') or None)
    linked_key = (linked[0], linked[1]) if linked else (-1 << 62, 0)
    dot, human = state.get('dot_member'), state.get('human_member')
    result, seen = [], set()
    for row in rows:
        content = row.get('content') if isinstance(row.get('content'), dict) else {}
        if (not row.get('id') or not row['_created'] or created_key(row) > linked_key
                or row.get('deleted_at') is not None
                or row.get('account_user_id') not in (dot, human) or row['id'] in seen):
            continue
        text = _text(content.get('text')).strip(GO_WS)
        raw_attachments = content.get('attachments') if isinstance(content.get('attachments'), list) else []
        attachment = bool(raw_attachments)
        names = []
        for item in raw_attachments:
            if not isinstance(item, dict):
                continue
            for key in ('name', 'file_name', 'filename', 'title'):
                value = item.get(key)
                if isinstance(value, str) and value.strip(GO_WS):
                    names.append(value.strip(GO_WS))
                    break
        card = history_card(row)
        if card is not None:
            if not card.get('prompt') and not card.get('title'):
                card = None
            else:
                text = card.get('prompt', '') + card.get('title', '')
        if not text and attachment:
            text = names[0] if names else 'Attachment in ChatGPT'
        if text:
            seen.add(row['id'])
            message = {'id': 'dot-history:' + row['id'], 'text': text, 'self': row.get('account_user_id') == human,
                       'timestamp': row['_created'][2]}
            if attachment:
                message['attachment'] = True
            if names:
                message['attachmentName'] = names[0]
                if len(names) > 1:
                    message['attachmentNames'] = names
            if card is not None:
                message['event'] = card
            result.append((created_key(row), message))
    result.sort(key=lambda pair: pair[0])
    return [message for _, message in result]


def history_card(row):
    """What an older question (option picker or confirmation with choices) or
    confirmation asked, and how it ended."""
    content = row.get('content') if isinstance(row.get('content'), dict) else {}
    elicitation = content.get('elicitation')
    if isinstance(elicitation, dict):
        question = confirmation_question(row).strip(GO_WS)
        found = choices(elicitation)
        if found is not None:
            return {'type': 'choice', **({'prompt': question} if question else {}),
                    'options': [label for label, _ in found]}
        status = elicitation.get('status') if isinstance(elicitation.get('status'), str) else ''
        status = status.strip(GO_WS).lower() or 'pending'
        return {'type': 'approval', **({'title': question} if question else {}), 'status': status}
    picker = option_picker(row)
    if picker is None:
        return None
    options, selected = picker
    prompt = _text(content.get('text')).strip(GO_WS)
    card = {'type': 'choice', **({'prompt': prompt} if prompt else {}), 'options': options}
    if selected is not None and selected >= 0:
        card['answer'] = options[selected]
    return card


def option_picker(row):
    metadata = row.get('message_metadata')
    picker = metadata.get('option_picker') if isinstance(metadata, dict) else None
    if not isinstance(picker, dict):
        return None
    options, selected = picker.get('options'), picker.get('selected')
    if not isinstance(options, list) or not options or not all(isinstance(o, str) and o.strip(GO_WS) for o in options):
        return None
    if selected is not None and (not isinstance(selected, int) or isinstance(selected, bool)
                                 or selected < -1 or selected >= len(options)):
        return None
    return options, selected


def confirmation_question(row):
    content = row.get('content') if isinstance(row.get('content'), dict) else {}
    text = _text(content.get('text'))
    elicitation = content.get('elicitation')
    summary = elicitation_summary(elicitation) if isinstance(elicitation, dict) else ''
    if summary and summary != text:
        if text:
            text += '\n\n'
        text += summary
    return text


def _params(elicitation):
    params = elicitation.get('params')
    return params if isinstance(params, dict) else {}


def _text(value):
    return value if isinstance(value, str) else ''


def elicitation_valid(elicitation):
    params = _params(elicitation)
    thread = _text(elicitation.get('thread_id'))
    turn = _text(params.get('turnId'))
    return (bool(_text(elicitation.get('request_id')).strip(GO_WS)) and bool(thread.strip(GO_WS))
            and _text(params.get('threadId')) == thread and (turn == '' or turn == _text(elicitation.get('turn_id'))))


def _form(elicitation, *allowed):
    params = _params(elicitation)
    mode = _text(params.get('mode'))
    server = _text(params.get('serverName'))
    if (not elicitation_valid(elicitation) or mode not in ('', 'form') or not _text(params.get('message')).strip(GO_WS)
            or server in ('browser', 'browser-use')):
        return None
    meta = params.get('_meta')
    if meta is not None and not isinstance(meta, dict):
        return None
    meta = meta or {}
    if any(key not in allowed for key in meta):
        return None
    schema = params.get('requestedSchema')
    if not isinstance(schema, dict) or schema.get('type') != 'object' or not isinstance(schema.get('properties'), dict):
        return None
    required = schema.get('required')
    if required is not None and (not isinstance(required, list) or not all(isinstance(r, str) for r in required)):
        return None
    return meta, schema


def tool_approval(elicitation):
    params = _params(elicitation)
    if (not elicitation_valid(elicitation) or _text(params.get('mode')) not in ('', 'form')
            or not _text(params.get('message')).strip(GO_WS)):
        return None
    meta = params.get('_meta')
    if not isinstance(meta, dict) or meta.get('codex_approval_kind') != 'mcp_tool_call':
        return None
    if 'codex_requires_user_input' in meta and meta['codex_requires_user_input'] is not False:
        return None
    schema = params.get('requestedSchema')
    if (not isinstance(schema, dict) or schema.get('type') != 'object' or not isinstance(schema.get('properties'), dict)
            or schema['properties'] or schema.get('required')):
        return None
    persist = meta.get('persist')
    if persist is None:
        persist = []
    elif isinstance(persist, str):
        persist = [persist]
    elif not isinstance(persist, list) or not all(isinstance(p, str) for p in persist):
        return None
    if any(option not in ('session', 'always') for option in persist):
        return None
    return persist


def binary(elicitation):
    """Whether a confirmation needs no form data (the bridge's AcceptContent)."""
    if tool_approval(elicitation) is not None:
        return True
    form = _form(elicitation, 'reason', 'openai/confirmation')
    if form is None:
        return False
    meta, schema = form
    properties, required = schema['properties'], schema.get('required') or []
    if not properties and not required:
        return True
    confirmation = meta.get('openai/confirmation')
    if (not isinstance(confirmation, dict) or confirmation.get('version') != 1 or not confirmation.get('field')
            or not isinstance(confirmation.get('field'), str) or len(properties) != 1 or len(required) != 1
            or required[0] != confirmation['field']):
        return False
    field = properties.get(confirmation['field'])
    if not isinstance(field, dict) or field.get('type') != 'boolean':
        return False
    return all(key in ('type', 'title', 'description', 'default') for key in field)


def choices(elicitation):
    """The labelled choices of a question asked as a confirmation, or None."""
    form = _form(elicitation, 'reason')
    if form is None:
        return None
    _, schema = form
    properties = schema['properties']
    if len(properties) != 1 or binary(elicitation):
        return None
    (name, keys), = properties.items()
    if any(required != name for required in schema.get('required') or []):
        return None
    if not isinstance(keys, dict):
        return None
    if any(key not in ('type', 'title', 'description', 'default', 'enum', 'enumNames', 'oneOf', 'anyOf')
           for key in keys):
        return None
    kind = keys.get('type')
    enum, names = keys.get('enum'), keys.get('enumNames')
    if kind is not None and not isinstance(kind, str):
        return None
    for value in (enum, names):
        if value is not None and (not isinstance(value, list) or not all(isinstance(v, str) for v in value)):
            return None
    for value in (keys.get('oneOf'), keys.get('anyOf')):
        if value is not None and not isinstance(value, list):
            return None
    kind, enum, names = kind or '', enum or [], names or []
    found = []
    if kind == 'boolean' and 'enum' not in keys and 'oneOf' not in keys and 'anyOf' not in keys:
        found = [('Yes', True), ('No', False)]
    elif kind != 'string':
        return None
    elif 'enum' in keys and 'oneOf' not in keys and 'anyOf' not in keys:
        if 'enumNames' in keys and len(names) != len(enum):
            return None
        found = [(names[i] if names else value, value) for i, value in enumerate(enum)]
    elif ('oneOf' in keys) != ('anyOf' in keys) and 'enum' not in keys and 'enumNames' not in keys:
        for option in (keys.get('oneOf') or []) + (keys.get('anyOf') or []):
            if not isinstance(option, dict) or not isinstance(option.get('const'), str):
                return None
            if any(key not in ('const', 'title') for key in option):
                return None
            title = option.get('title')
            if title is not None and not isinstance(title, str):
                return None
            value = option['const']
            found.append(((title or '') if (title or '').strip(GO_WS) else value, value))
    else:
        return None
    if not found or any(not label.strip(GO_WS) for label, _ in found):
        return None
    return found


def elicitation_summary(elicitation):
    params = _params(elicitation)
    text = _text(params.get('message'))
    meta = params.get('_meta')
    if meta is None:
        meta = {}
    if not isinstance(meta, dict):
        return text
    reason, display = meta.get('reason'), meta.get('tool_params_display')
    if reason is not None and not isinstance(reason, str):
        return text
    if display is not None and (not isinstance(display, list) or not all(
            isinstance(d, dict) and isinstance(d.get('display_name', ''), str) for d in display)):
        return text
    confirmation = meta.get('openai/confirmation')
    presentation = confirmation.get('presentation') if isinstance(confirmation, dict) else None
    fields = presentation.get('fields') if isinstance(presentation, dict) else None
    if reason and reason.strip(GO_WS) and reason not in text:
        text += '\n\n' + reason
    for field in fields if isinstance(fields, list) else []:
        if not isinstance(field, dict):
            continue
        label, value = _text(field.get('label')), _text(field.get('value'))
        if value.strip(GO_WS) and value not in text:
            text += '\n\n' + label + ' ' + value
    if tool_approval(elicitation) is not None:
        # A row without a value shows nothing; a null value shows as null, as in Go.
        rows = [(_text(d.get('display_name')), d.get('value', NO_VALUE)) for d in display or []]
        if not rows:
            given = meta.get('tool_params')
            given = given if isinstance(given, dict) else {}
            rows = [(name, given[name]) for name in sorted(given)]
        for name, raw in rows:
            if raw is NO_VALUE:
                continue
            value = raw if isinstance(raw, str) else json.dumps(raw, separators=(',', ':'), ensure_ascii=False)
            if len(value) > 500:
                value = value[:500] + '…'
            if value.strip(GO_WS):
                text += '\n\n' + name + ': ' + value
    return text


# Profiles and characters.

def project_profile(current):
    rendered = current.get('avatar_type') == RENDERED
    out = {'name': current.get('display_name') if isinstance(current.get('display_name'), str) else ''}
    if current.get('avatar') in AVATARS:
        out['avatar'] = current['avatar']
    out.update({'avatars': list(AVATARS), 'rendered': rendered})
    restorable = False
    if rendered:
        appearance, bundle = manifest_appearance(current.get('avatar_manifest'))
        if appearance is not None:
            try:
                character = appearance_character(appearance)
            except Failure:
                character = None
            if character is not None:
                restorable = True
                if character:
                    out['character'] = character
            out['appearance'] = appearance
        if bundle:
            out['bundle'] = bundle
    out['restorable'] = restorable
    return out


def edit_shape(edit):
    """Whether an edit decodes as the bridge's clovyEdit."""
    if edit.get('name') is not None and not isinstance(edit['name'], str):
        return False
    if edit.get('avatar') is not None and not isinstance(edit['avatar'], str):
        return False
    character = edit.get('character')
    if character is None:
        return True
    if not isinstance(character, dict):
        return False
    picture, bundle = character.get('picture'), character.get('bundle')
    if bundle is not None and not isinstance(bundle, str):
        return False
    if picture is None:
        character['picture'] = b''
        return True
    if not isinstance(picture, str):
        return False
    try:
        character['picture'] = base64.b64decode(picture, validate=True)
    except (binascii.Error, ValueError):
        return False
    return True


def clean_name(name):
    """A Dot name the way ChatGPT's editor keeps it (trimmed, inner spaces collapsed), or None."""
    name = ' '.join(fields(name))
    if not name or len(name) > NAME_LIMIT:
        return None
    if any(unicodedata.category(c) == 'Cc' or c in '  ' for c in name):
        return None
    return name


def appearance_character(appearance):
    """Check a character appearance and return the preset it names ('' for none)."""
    raw = json.dumps(appearance, separators=(',', ':'), ensure_ascii=False) if isinstance(appearance, dict) else ''
    version = appearance.get('schemaVersion') if isinstance(appearance, dict) else None
    if (len(raw.encode()) < 2 or len(raw.encode()) > APPEARANCE_LIMIT
            or not isinstance(version, (int, float)) or isinstance(version, bool)
            or not 1 <= version <= 9 or not isinstance(appearance.get('shape'), str) or not appearance['shape']):
        raise Failure('Unknown character')
    found = []
    for key in ('hereCharacter', 'sourceCharacter'):
        value = appearance.get(key)
        if value is not None and not isinstance(value, dict):
            raise Failure('Unknown character')
        if isinstance(value, dict):
            if value.get('id') is not None and not isinstance(value['id'], str):
                raise Failure('Unknown character')
            found.append(value.get('id') or '')
    return found[0] if found else ''


def manifest_appearance(manifest):
    """The appearance and resource bundle of a stored character."""
    if (not isinstance(manifest, dict)
            or len(json.dumps(manifest, separators=(',', ':'), ensure_ascii=False).encode()) > 64 << 10):
        return None, ''
    appearance, bundle = manifest.get('appearance'), manifest.get('resource_bundle_id')
    if not isinstance(appearance, dict) or bundle is not None and not isinstance(bundle, str):
        return None, ''
    return appearance, bundle if bundle_id(bundle) else ''


def bundle_id(value):
    return isinstance(value, str) and re.fullmatch(r'[0-9a-f]{64}', value) is not None


def profile_change(edit, current):
    """Validate an edit from Clovy: the PATCH to send and, for a new character, its appearance."""
    change = {}
    name, avatar, character = edit.get('name'), edit.get('avatar'), edit.get('character')
    if avatar is not None and character is not None:
        raise Failure('Choose one avatar at a time')
    if name is not None:
        clean = clean_name(name)
        if clean is None:
            raise Failure('Use a name of 1 to 40 characters')
        if clean != current.get('display_name'):
            change['display_name'] = clean
    rendered = current.get('avatar_type') == RENDERED
    if avatar is not None and avatar != current.get('avatar'):
        if avatar not in AVATARS:
            raise Failure('Unknown Dot avatar')
        if rendered:
            raise Failure('This Dot uses a character from ChatGPT; pick a character instead')
        change['avatar'] = avatar
    if character is None:
        return change, None
    appearance_character(character.get('appearance'))
    if character.get('bundle') and not bundle_id(character['bundle']):
        raise Failure('Unknown character')
    check_snapshot(character['picture'])
    if rendered:
        wearing, _ = manifest_appearance(current.get('avatar_manifest'))
        if wearing is not None and wearing == character['appearance']:
            return change, None
    return change, character['appearance']


def avatar_id(member):
    """The bridge's RoomMember.AvatarID: what identifies Dot's picture."""
    if member.get('avatar_file_id'):
        return member['avatar_file_id']
    url = member.get('avatar_url') or ''
    if not isinstance(url, str):
        return ''
    parts = urlsplit(url)
    host = parts.hostname or ''
    query = parts.query
    if host.endswith('.oaiusercontent.com'):
        query = ''
    elif host == 'chatgpt.com':
        query = urlencode({'id': parse_qs(parts.query).get('id', [])}, doseq=True)
    return parts._replace(query=query, fragment='').geturl() if parts.scheme else url.split('#')[0]


# Pictures.

def check_snapshot(data):
    """A square PNG of 64 to 2048 pixels, under 2 MiB."""
    if not data or len(data) > SNAPSHOT_LIMIT:
        raise Failure('The character picture must be a square PNG under 2 MiB')
    kind, width, height = image_kind(data)
    if kind != 'image/png' or width != height or not 64 <= width <= 2048:
        raise Failure('The character picture must be a square PNG under 2 MiB')


def snapshot_png(data):
    """Scale a smaller picture up to the 512 pixels ChatGPT requires. ChatGPT's own
    character portraits are 256 pixels."""
    check_snapshot(data)
    if image_kind(data)[1] >= SNAPSHOT_MINIMUM:
        return data
    width, height, pixels = decode_png(data)
    return encode_png(SNAPSHOT_MINIMUM, scale(premultiply(pixels), width, SNAPSHOT_MINIMUM))


def image_kind(data):
    """The type and size of a PNG, JPEG or GIF, or (None, 0, 0)."""
    if data[:8] == b'\x89PNG\r\n\x1a\n' and data[12:16] == b'IHDR' and len(data) >= 24:
        width, height = struct.unpack('>II', data[16:24])
        return 'image/png', width, height
    if data[:6] in (b'GIF87a', b'GIF89a') and len(data) >= 10:
        width, height = struct.unpack('<HH', data[6:10])
        return 'image/gif', width, height
    if data[:2] == b'\xff\xd8':
        at = 2
        while at + 1 < len(data):
            while at < len(data) and data[at] != 0xFF:
                at += 1
            while at < len(data) and data[at] == 0xFF:
                at += 1
            if at >= len(data):
                break
            marker = data[at]
            at += 1
            if marker in (0xD8, 0xD9, 0x01) or 0xD0 <= marker <= 0xD7:
                continue
            if at + 2 > len(data):
                break
            length = struct.unpack('>H', data[at:at + 2])[0]
            if length < 2 or at + length > len(data):
                break
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC) and at + 7 <= len(data):
                height, width = struct.unpack('>HH', data[at + 3:at + 7])
                return 'image/jpeg', width, height
            at += length
    return None, 0, 0


def decode_png(data):
    """Decode an 8-bit, non-interlaced PNG to straight-alpha RGBA rows."""
    try:
        return _decode_png(data)
    except (struct.error, IndexError, TypeError, ValueError, zlib.error) as error:
        raise Failure('The character picture must be a square PNG under 2 MiB') from error


def _decode_png(data):
    at, chunks, palette, transparency = 8, [], None, None
    width = height = depth = color = interlace = None
    while at + 8 <= len(data):
        length, kind = struct.unpack('>I4s', data[at:at + 8])
        body = data[at + 8:at + 8 + length]
        at += 12 + length
        if kind == b'IHDR':
            width, height, depth, color, _, _, interlace = struct.unpack('>IIBBBBB', body)
        elif kind == b'PLTE':
            palette = [tuple(body[i:i + 3]) for i in range(0, len(body), 3)]
        elif kind == b'tRNS':
            transparency = body
        elif kind == b'IDAT':
            chunks.append(body)
        elif kind == b'IEND':
            break
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(color)
    if depth != 8 or interlace != 0 or channels is None or (color == 3 and not palette):
        raise Failure('The character picture must be a square PNG under 2 MiB')
    stride = width * channels
    if not 0 < width <= 2048 or not 0 < height <= 2048:
        raise Failure('The character picture must be a square PNG under 2 MiB')
    raw = zlib.decompressobj().decompress(b''.join(chunks), height * (stride + 1))
    if len(raw) < height * (stride + 1):
        raise Failure('The character picture must be a square PNG under 2 MiB')
    previous = bytearray(stride)
    pixels = bytearray(width * height * 4)
    for y in range(height):
        start = y * (stride + 1)
        kind, line = raw[start], bytearray(raw[start + 1:start + 1 + stride])
        for i in range(stride):
            left = line[i - channels] if i >= channels else 0
            up = previous[i]
            corner = previous[i - channels] if i >= channels else 0
            if kind == 1:
                line[i] = (line[i] + left) & 0xFF
            elif kind == 2:
                line[i] = (line[i] + up) & 0xFF
            elif kind == 3:
                line[i] = (line[i] + ((left + up) >> 1)) & 0xFF
            elif kind == 4:
                p = left + up - corner
                pa, pb, pc = abs(p - left), abs(p - up), abs(p - corner)
                line[i] = (line[i] + (left if pa <= pb and pa <= pc else up if pb <= pc else corner)) & 0xFF
            elif kind != 0:
                raise Failure('The character picture must be a square PNG under 2 MiB')
        previous = line
        out = y * width * 4
        for x in range(width):
            p = x * channels
            if color == 6:
                pixels[out:out + 4] = line[p:p + 4]
            elif color == 2:
                r, g, b = line[p], line[p + 1], line[p + 2]
                alpha = 0 if (transparency and len(transparency) >= 6
                              and struct.unpack('>HHH', transparency[:6]) == (r, g, b)) else 255
                pixels[out:out + 4] = bytes((r, g, b, alpha))
            elif color == 0:
                v = line[p]
                alpha = 0 if (transparency and len(transparency) >= 2
                              and struct.unpack('>H', transparency[:2])[0] == v) else 255
                pixels[out:out + 4] = bytes((v, v, v, alpha))
            elif color == 4:
                pixels[out:out + 4] = bytes((line[p], line[p], line[p], line[p + 1]))
            else:
                index = line[p]
                r, g, b = palette[index] if index < len(palette) else (0, 0, 0)
                alpha = transparency[index] if transparency and index < len(transparency) else 255
                pixels[out:out + 4] = bytes((r, g, b, alpha))
            out += 4
    return width, height, pixels


def premultiply(pixels):
    """Straight alpha to Go's premultiplied RGBA, as draw.Draw converts it."""
    out = bytearray(len(pixels))
    for i in range(0, len(pixels), 4):
        alpha = pixels[i + 3] * 0x101
        for c in range(3):
            out[i + c] = (pixels[i + c] * 0x101 * alpha // 0xFFFF) >> 8
        out[i + 3] = pixels[i + 3]
    return out


def scale(source, n, size):
    """Resize a square premultiplied image bilinearly (the bridge's clovyScale)."""
    out = bytearray(size * size * 4)
    ratio = n / size
    clamp = [min(max(v, 0), n - 1) for v in range(-1, n + 1)]
    columns = []
    for x in range(size):
        sx = (x + 0.5) * ratio - 0.5
        x0 = int(sx // 1)
        columns.append((clamp[x0 + 1] * 4, clamp[x0 + 2] * 4, sx - x0))
    for y in range(size):
        sy = (y + 0.5) * ratio - 0.5
        y0 = int(sy // 1)
        fy = sy - y0
        top_row, bottom_row = clamp[y0 + 1] * n * 4, clamp[y0 + 2] * n * 4
        at = y * size * 4
        for left, right, fx in columns:
            for c in range(4):
                top = source[top_row + left + c] * (1 - fx) + source[top_row + right + c] * fx
                bottom = source[bottom_row + left + c] * (1 - fx) + source[bottom_row + right + c] * fx
                out[at + c] = int(round_half_away(top * (1 - fy) + bottom * fy))
            at += 4
    return out


def round_half_away(value):
    """Go's math.Round: halves away from zero."""
    whole = math.floor(abs(value))
    whole += 1 if abs(value) - whole >= 0.5 else 0
    return whole if value >= 0 else -whole


def encode_png(size, premultiplied):
    """Encode a premultiplied RGBA image as Go's png.Encode writes an *image.RGBA."""
    opaque = all(premultiplied[i] == 255 for i in range(3, len(premultiplied), 4))
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        start = y * size * 4
        for i in range(start, start + size * 4, 4):
            r, g, b, a = premultiplied[i:i + 4]
            if opaque:
                rows += bytes((r, g, b))
            elif a == 0:
                rows += b'\0\0\0\0'
            elif a == 255:
                rows += bytes((r, g, b, a))
            else:
                rows += bytes(((r * 0xFFFF // a) >> 8, (g * 0xFFFF // a) >> 8, (b * 0xFFFF // a) >> 8, a))

    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body) & 0xFFFFFFFF)

    header = struct.pack('>IIBBBBB', size, size, 8, 2 if opaque else 6, 0, 0, 0)
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', header) + chunk(b'IDAT', zlib.compress(bytes(rows)))
            + chunk(b'IEND', b''))


# WebRTC offers and answers.

class SDP:
    def __init__(self, text):
        self.text = text


class Multipart:
    def __init__(self):
        self.boundary = uuid.uuid4().hex
        self.parts = []

    def file(self, name, filename, kind, data):
        self.parts.append(f'--{self.boundary}\r\nContent-Disposition: form-data; name="{name}"; '
                          f'filename="{filename}"\r\nContent-Type: {kind}\r\n\r\n'.encode() + data + b'\r\n')

    def field(self, name, value):
        self.parts.append(f'--{self.boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n'.encode()
                          + value.encode() + b'\r\n')

    def close(self):
        self.data = b''.join(self.parts) + f'--{self.boundary}--\r\n'.encode()
        self.content_type = 'multipart/form-data; boundary=' + self.boundary
        return self


def browser_offer(offer):
    """A browser offer with an inactive microphone and receive-only video."""
    if not isinstance(offer, str) or len(offer) > MAX_SDP or not offer.startswith('v=0\r\n'):
        return False
    section = audio = video = ''
    for line in offer.split('\r\n'):
        if line.startswith('m='):
            section = line[2:].split(' ', 1)[0]
        if line in ('a=sendonly', 'a=sendrecv'):
            return False
        if line in ('a=recvonly', 'a=inactive'):
            if section == 'audio':
                audio = line
            elif section == 'video':
                video = line
    return audio == 'a=inactive' and video == 'a=recvonly'


def voice_offer(offer):
    """Exactly one two-way audio track plus an optional data channel."""
    if len(offer) > MAX_SDP or not offer.startswith('v=0\r\n'):
        return False
    section, session_direction, audio_direction, audio_count = '', 'sendrecv', '', 0
    for line in offer.split('\r\n'):
        if line.startswith('m='):
            parts = fields(line[2:])
            if len(parts) < 4:
                return False
            section = parts[0]
            if section == 'audio':
                audio_count += 1
                if parts[1] == '0':
                    return False
                audio_direction = session_direction
            elif section != 'application':
                return False
        if line in ('a=sendrecv', 'a=sendonly', 'a=recvonly', 'a=inactive'):
            if section == '':
                session_direction = line[2:]
            elif section == 'audio':
                audio_direction = line[2:]
    return audio_count == 1 and audio_direction == 'sendrecv'


def screen_answer(response):
    if response.headers.get_content_type() != 'application/sdp':
        raise Failure('unexpected Dot screen response type')
    data = response.read(MAX_SDP + 1)
    if len(data) > MAX_SDP or not data.startswith(b'v=0'):
        raise Failure('invalid Dot screen answer')
    return data.decode()


def voice_call(response):
    kind = response.headers.get_content_type()
    data = response.read(MAX_SDP + 1)
    try:
        answer = data.decode('utf-8')
    except UnicodeDecodeError as error:
        raise Failure(f'invalid Dot voice answer ({kind})') from error
    if len(data) > MAX_SDP or not answer.strip(GO_WS).startswith('v=0'):
        raise Failure(f'invalid Dot voice answer ({kind})')
    location = urlsplit(response.headers.get('Location') or '')
    if location.query or location.fragment or location.username or location.password:
        raise Failure('invalid Dot voice call location')
    if location.netloc and location.hostname not in ('chatgpt.com', 'api.openai.com'):
        raise Failure('unexpected Dot voice call origin')
    prefix = '/v1/realtime/calls/'
    if not location.path.startswith(prefix):
        raise Failure('unexpected Dot voice call path')
    call = unquote(location.path[len(prefix):])
    if not CALL_ID.fullmatch(call):
        raise Failure('invalid Dot voice call ID')
    return {'answer': answer, 'callId': call,
            'attachmentOwner': response.headers.get('OpenAI-Voice-Attachment-Owner') or 'client'}


def voice_error(error, action):
    """The bridge's writeClovyVoiceError text."""
    if isinstance(error, Upstream):
        detail = SANITIZE.sub('', ' '.join(fields(error.detail or error.body)))[:120]
        if not detail:
            return f'ChatGPT rejected the Dot voice {action} request (HTTP {error.status})'
        return f'ChatGPT rejected the Dot voice {action} request (HTTP {error.status}: {detail})'
    detail = SANITIZE.sub('', ' '.join(fields(str(error))))[:120]
    if detail:
        return f'ChatGPT could not complete the Dot voice {action} request ({detail})'
    return 'ChatGPT could not complete the Dot voice request'
