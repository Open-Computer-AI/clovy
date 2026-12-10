"""Run the local Dot bridge and read its Matrix portal.

The bridge is Beeper's chatgpt-dots as published. Clovy's own Dot features (older
history, the cloud browser, name and character, voice calls, working status, and
Dot's current name and picture) talk to ChatGPT from Agent Hub; see dot_chatgpt.py."""

import base64
from datetime import datetime, timezone
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import quote, urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener

from dot_characters import CHARACTERS
from dot_chatgpt import DotChatGPT, Failure as ChatGPTFailure, Refusal, login_id
from local_files import open_private_file


import sys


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


SUPPORT = _support_dir()
RUNTIME = _runtime_dir()
SERVER = 'mossline.localhost'
MATRIX_PORT = 8396
BRIDGE_PORT = 8397
MATRIX = f'http://127.0.0.1:{MATRIX_PORT}'
BRIDGE = f'http://127.0.0.1:{BRIDGE_PORT}/_matrix/provision/v3'
OWNER = f'@mossline:{SERVER}'
BOT = f'@dotsbot:{SERVER}'
# Messages typed in the ChatGPT app reach Matrix from the bridge's ghost for the
# signed-in ChatGPT user ("human:<account>:<user>"), not from OWNER.
HUMAN_GHOST = re.compile(r'@dots_human=3a[^:]+:' + re.escape(SERVER))
PROVISION_OWNER = '?' + urlencode({'user_id': OWNER})
AVATAR_LIMIT = 4 << 20
ATTACHMENT_LIMIT = 20 << 20  # chatgpt-dots MaxUploadSize
# How long after a sign-in to look for the new Dot's invite. The bridge sends it
# about a second after the sign-in finishes.
INVITE_WATCH = 30
# How long a sign-in started in Clovy's ChatGPT window holds off other sign-ins.
WINDOW_HOLD = 15 * 60
# How often Clovy re-reads Dot's name and picture from ChatGPT, so a change made in
# a ChatGPT app shows within seconds.
LOOK_REFRESH = 20
DOT_ROUTE = re.compile(r'dot(?:-[a-f0-9]{24})?')
# A custom character Clovy replaced with a preset, kept so it can be put back.
KEPT_CHARACTERS = 'clovy-kept-characters.json'
KEPT_LOCK = threading.Lock()
# Dot's questions and confirmations arrive as Matrix polls; ending one records the outcome.
POLL_START = 'org.matrix.msc3381.poll.start'
POLL_END = 'org.matrix.msc3381.poll.end'
POLL_RESPONSE = 'org.matrix.msc3381.poll.response'
POLL_TEXT = 'org.matrix.msc1767.text'
# How Clovy's card answers map onto the bridge's poll answers.
CARD_ANSWERS = {'approve': 'accept', 'session': 'accept-conversation', 'always': 'accept-always',
                'deny': 'decline', 'dismiss': 'decline'}
DELETED = '[Message deleted in ChatGPT]'
# What the bridge writes where ChatGPT sent something Matrix cannot show.
STAND_INS = (
    (re.compile(r'\[Unsupported ChatGPT attachment\]'), 'Dot sent something that opens only in ChatGPT'),
    (re.compile(r'\[ChatGPT attachment unavailable: [^\]\n]*\]'), 'A file from Dot is no longer available'),
    (re.compile(r'This card needs the ChatGPT interface: \S+'), 'Dot sent a card that opens only in ChatGPT'),
)
# A ChatGPT task card: its title, then one of these.
TASK_STATUSES = frozenset({
    'Loading task details…', 'Starting…', 'Working…', 'Waiting for input', 'Completed', 'Failed',
    'Interrupted', 'Task details temporarily unavailable', 'Status unavailable',
})
MEDIA = re.compile(r'mxc://([A-Za-z0-9][A-Za-z0-9.-]*(?::[0-9]{1,5})?)/([A-Za-z0-9_-]+)')
MAX_LOG_BYTES = 5 * 1024 * 1024
FILES = SUPPORT / 'dot' / 'files'
FILE_LIMIT = 50 << 20
# Version 2 pages keep older questions and confirmations; earlier ones are read again.
ARCHIVE_VERSION = 2


class DotError(Exception):
    """A Dot failure with UI-safe text."""


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def request(url, *, token=None, body=None, content_type='application/json', method=None, timeout=5):
    headers = {'Accept': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    if body is not None:
        headers['Content-Type'] = content_type
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
    with build_opener(NoRedirect()).open(
        Request(url, data=body, headers=headers, method=method), timeout=timeout,
    ) as response:
        return json.load(response)


def download(url, *, token, limit):
    """Read a media file, refusing anything over limit."""
    headers = {'Authorization': 'Bearer ' + token}
    with build_opener(NoRedirect()).open(Request(url, headers=headers), timeout=60) as response:
        data = response.read(limit + 1)
    if len(data) > limit:
        raise DotError('This file is larger than 50 MiB. Open it in ChatGPT.')
    return data


def _close_http_error(error):
    if isinstance(error, HTTPError):
        error.close()


def write_private(path, data, *, compact=False):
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


def fresh_sync(homeserver):
    """Turn off Synapse's two-minute sync response cache. Clovy is its only
    client, and it asks the same initial sync every few seconds to catch the
    invite to a newly linked Dot's room; with the cache on, that answer stays
    two minutes old, so a new account took two minutes to appear."""
    settings = json.loads(homeserver.read_text())
    caches = settings.setdefault('caches', {})
    if caches.get('sync_response_cache_duration') != 0:
        caches['sync_response_cache_duration'] = 0
        write_private(homeserver, settings)


def route_of(account, primary):
    """The inbox route for a bridge login: plain 'dot' for the primary account."""
    return 'dot' if account == primary else 'dot-' + hashlib.sha256(account.encode()).hexdigest()[:24]


class DotConversation:
    def __init__(self, data, *, route='dot', token=None):
        self.data = data
        self.route = route
        self.lock = threading.RLock()
        self.archive_lock = threading.Lock()
        self.token = token
        self.room = None
        self.account = None
        self.cursor = None
        self.timeline = {}
        # The Matrix events behind the timeline, and how each ended poll closed.
        self.sources = {}
        self.ended = {}
        self.older_available = False
        self.computer_available = False
        self.archive_state = None
        archive_file = 'history-cache.json' if route == 'dot' else f'{route}-history.json'
        self.archive_path = data / archive_file
        self.profile_media = None
        self.typing_source = None
        self.appearance_cache = None
        self.appearance_fetching = False
        self.profile_cache = None
        # Dot's name and picture as ChatGPT has them: (account, room, read at, look).
        self.look_cache = None
        self.look_fetching = False
        # The last picture downloaded from ChatGPT: (picture identity, type, bytes).
        self.picture_cache = None
        # Bumped when the account changes or Dot is edited, so a read of Dot that
        # started earlier never replaces what a later one found.
        self.generation = 0
        self.chatgpt = DotChatGPT(data / 'bridge.db', OWNER)

    def matrix(self, endpoint, **kwargs):
        return request(MATRIX + '/_matrix/client/v3' + endpoint, token=self.token, **kwargs)

    def provision(self, endpoint, *, query=None, **kwargs):
        params = urlencode({**(query or {}), 'user_id': OWNER})
        return request(BRIDGE + endpoint + '?' + params, token=self.token, **kwargs)

    def select_account(self, account):
        with self.lock:
            if self.account != account:
                self.account = account
                self.room = self.cursor = None
                self.profile_media = None
                self.typing_source = None
                self.appearance_cache = None
                self.appearance_fetching = False
                self.profile_cache = None
                self.look_cache = None
                self.look_fetching = False
                self.picture_cache = None
                self.generation += 1
                self.timeline.clear()
                self.sources.clear()
                self.ended.clear()

    def archive_key(self):
        with self.lock:
            if not self.account or not self.room or not self.older_available:
                return None
            return hashlib.sha256(f'{self.account}\0{self.room}'.encode()).hexdigest()

    def bridge_channel(self, events):
        for item in events:
            if item.get('type') not in ('m.bridge', 'uk.half-shot.bridge') or item.get('sender') != BOT:
                continue
            content = item.get('content', {})
            channel = content.get('channel', {})
            if (content.get('protocol', {}).get('id') == 'chatgpt-dots'
                    and channel.get('fi.mau.receiver') == self.account):
                return channel
        return {}

    def find_room(self, rooms=None):
        if rooms is None:
            rooms = self.joined_room_state()
        matching = [room for room, events in rooms.items() if self.bridge_channel(events)]
        return matching[0] if len(matching) == 1 else None

    def accept_invites(self):
        """Join every room the bridge has invited Clovy to, and say which."""
        scope = {'room': {'timeline': {'limit': 0}, 'state': {'types': ['m.bridge', 'm.room.member']}}}
        rooms = self.matrix('/sync?' + urlencode({'timeout': 0, 'filter': json.dumps(scope)})).get('rooms', {})
        joined = []
        for room, invite in rooms.get('invite', {}).items():
            events = invite.get('invite_state', {}).get('events', [])
            if any(event.get('type') == 'm.room.member' and event.get('state_key') == OWNER
                   and event.get('sender') == BOT for event in events):
                self.matrix('/join/' + quote(room, safe=''), body={})
                joined.append(room)
        return joined

    def joined_room_state(self):
        self.accept_invites()
        rooms = {}
        for room in self.matrix('/joined_rooms').get('joined_rooms', []):
            events = self.matrix('/rooms/' + quote(room, safe='') + '/state')
            if any(item.get('type') == 'm.room.create' and item.get('content', {}).get('type') == 'm.space'
                   for item in events):
                continue
            rooms[room] = events
        return rooms

    def profile(self):
        with self.lock:
            self.profile_media = None
            self.typing_source = None
            if not self.account or not self.room:
                return {}
            try:
                events = self.matrix('/rooms/' + quote(self.room, safe='') + '/state')
            except (OSError, ValueError) as error:
                _close_http_error(error)
                return {}
            channel = self.bridge_channel(events)
            name = channel.get('displayname')
            image = channel.get('avatar_url')
            profile = {'name': name.strip()} if isinstance(name, str) and name.strip() else {}
            if channel:
                members = [event['state_key'] for event in events
                           if event.get('type') == 'm.room.member'
                           and event.get('content', {}).get('membership') == 'join'
                           and event.get('state_key', '').startswith('@dots_dot=3a')]
                if len(members) == 1:
                    key = hashlib.sha256(f'{self.account}\0{self.room}'.encode()).hexdigest()
                    self.typing_source = (key, self.room, members[0])
                    profile['activityKey'] = key
            local = re.fullmatch(r'mxc://' + re.escape(SERVER) + r'/([A-Za-z0-9_-]+)',
                                 image if isinstance(image, str) else '')
            if local:
                key = hashlib.sha256(f'{self.room}\0{image}'.encode()).hexdigest()
                self.profile_media = (key, ('matrix', local[1]))
                profile['avatar'] = f'/api/{self.route}/avatar/{key}'
            look = self.look_cache if self.look_cache and self.look_cache[:2] == (self.account, self.room) else None
            if look:
                found = look[3]
                if found.get('name'):
                    profile['name'] = found['name']
                if found.get('avatarUrl'):
                    key = hashlib.sha256(f'{self.room}\0{found["avatarId"]}'.encode()).hexdigest()
                    self.profile_media = (key, ('chatgpt', found['avatarUrl'], found['avatarId']))
                    profile['avatar'] = f'/api/{self.route}/avatar/{key}'
            if (self.computer_available and not self.look_fetching
                    and (not look or time.monotonic() - look[2] >= LOOK_REFRESH)):
                self.look_fetching = True
                threading.Thread(target=self._fetch_look, args=(self.account, self.room, look, self.generation),
                                 daemon=True).start()
            if self.appearance_cache and self.appearance_cache[:2] == (self.account, self.room):
                if isinstance(self.appearance_cache[2], dict):
                    profile['appearance'] = self.appearance_cache[2]
            elif self.computer_available and not self.appearance_fetching:
                account, room = self.account, self.room
                self.appearance_fetching = True
                threading.Thread(target=self._fetch_appearance, args=(account, room, self.generation),
                                 daemon=True).start()
            return profile

    def _fetch_appearance(self, account, room, generation):
        appearance = None
        raw = None
        try:
            result = self.provision_profile(room, None)
            if isinstance(result, dict):
                raw = result
                if isinstance(result.get('appearance'), dict):
                    appearance = result['appearance']
        except DotError:
            pass
        finally:
            with self.lock:
                if self.generation == generation:
                    if self.account == account and self.room == room:
                        self.appearance_cache = (account, room, appearance)
                        if raw is not None:
                            self.profile_cache = (account, room, time.monotonic(), raw)
                    self.appearance_fetching = False

    def _fetch_look(self, account, room, previous, generation):
        """Read Dot's name and picture from ChatGPT; keep the last ones if that fails."""
        found = previous[3] if previous else {}
        try:
            found = self.chatgpt.look(room)
        except (Refusal, ChatGPTFailure, OSError, ValueError):
            pass
        finally:
            with self.lock:
                if self.generation == generation:
                    if self.account == account and self.room == room:
                        self.look_cache = (account, room, time.monotonic(), found)
                    self.look_fetching = False

    def stale_look(self):
        """Read Dot's name and picture again on the next profile read, ignoring reads
        that started before Dot was changed."""
        with self.lock:
            self.generation += 1
            self.look_fetching = self.appearance_fetching = False
            if self.look_cache:
                self.look_cache = (*self.look_cache[:2], float('-inf'), self.look_cache[3])

    def avatar(self, key):
        with self.lock:
            media = self.profile_media
            if not self.token or not media or media[0] != key:
                return None
            token = self.token
            cached = self.picture_cache
        if media[1][0] == 'chatgpt':
            _, url, identity = media[1]
            if cached and cached[0] == identity:
                return cached[1:]
            try:
                kind, image = self.chatgpt.picture(url)
            except (ChatGPTFailure, OSError, ValueError):
                return None
            if kind not in ('image/png', 'image/jpeg', 'image/gif'):
                return None
            with self.lock:
                if self.profile_media != media:
                    return None
                self.picture_cache = (identity, kind, image)
            return kind, image
        url = f'{MATRIX}/_matrix/client/v1/media/download/{SERVER}/{media[1][1]}'
        source = Request(url, headers={'Authorization': 'Bearer ' + token})
        try:
            with build_opener(NoRedirect()).open(source, timeout=5) as response:
                kind = response.headers.get_content_type()
                if kind not in ('image/png', 'image/jpeg', 'image/gif'):
                    return None
                image = response.read(AVATAR_LIMIT + 1)
        except OSError:
            return None
        with self.lock:
            if image and len(image) <= AVATAR_LIMIT and self.profile_media == media:
                return kind, image
        return None

    def activity(self, key, since):
        with self.lock:
            source = self.typing_source
            if not source or source[0] != key or not self.token:
                return None
            token = self.token
        _, room, member = source
        exclude = {'types': []}
        scope = {'presence': exclude, 'account_data': exclude, 'room': {
            'rooms': [room], 'timeline': {'types': [], 'limit': 0}, 'state': exclude,
            'account_data': exclude, 'ephemeral': {'types': ['m.typing']},
        }}
        params = {'timeout': 15000 if since else 0, 'filter': json.dumps(scope)}
        if since:
            params['since'] = since
        result = request(MATRIX + '/_matrix/client/v3/sync?' + urlencode(params), token=token, timeout=20)
        with self.lock:
            if self.typing_source != source:
                return None
        updates = {'cursor': result['next_batch']}
        if not since:
            updates['typing'] = False
        ephemeral = result.get('rooms', {}).get('join', {}).get(room, {}).get('ephemeral', {})
        for event in ephemeral.get('events', []):
            if event.get('type') == 'm.typing':
                updates['typing'] = member in event.get('content', {}).get('user_ids', [])
        return updates

    def computer(self, offer):
        with self.lock:
            if not self.room or not self.computer_available:
                raise DotError('Connect your Dot to open its cloud browser.')
            room, account = self.room, self.account
        if not isinstance(offer, str) or not offer.startswith('v=0\r\n') or len(offer) > 65536:
            raise DotError('A browser video offer is required.')
        try:
            answer = self.chatgpt.computer(room, offer)['answer']
        except Refusal as error:
            detail = error.detail[:180].strip()
            if re.fullmatch(r'ChatGPT rejected the Dot viewer request \(HTTP [1-5][0-9]{2}\)', detail):
                raise DotError(detail + '.') from error
            raise DotError('Could not connect to Dot’s cloud browser.') from error
        except (OSError, ValueError, KeyError) as error:
            raise DotError('Could not connect to Dot’s cloud browser.') from error
        with self.lock:
            if self.room != room or self.account != account:
                raise DotError('The linked Dot changed.')
        if not isinstance(answer, str) or not answer.startswith('v=0'):
            raise DotError('Dot returned an invalid video answer.')
        return {'answer': answer}

    def environment_status(self, *, wake=False):
        """Inspect Dot's cloud browser environment status (and optionally pre-wake it)."""
        with self.lock:
            room = self.room
            available = self.computer_available
        if not room or not available:
            return {'status': 'unavailable'}
        try:
            return self.chatgpt.environment_status(room, wake=wake)
        except (Refusal, ChatGPTFailure, OSError, ValueError):
            return {'status': 'unknown'}

    def inspector(self):
        with self.lock:
            room = self.room
            available = self.computer_available
        if not room or not available:
            return {'computerStatus': 'unavailable', 'activityItems': [], 'paused': False, 'devices': [], 'profile': {}}
        try:
            return self.chatgpt.inspector(room)
        except (Refusal, ChatGPTFailure, OSError, ValueError):
            return {'computerStatus': 'unknown', 'activityItems': [], 'paused': False, 'devices': [], 'profile': {}}

    def set_paused(self, paused):
        with self.lock:
            room = self.room
        if not room:
            raise DotError('Connect Dot before pausing or resuming it.')
        try:
            return self.chatgpt.set_paused(room, paused)
        except (Refusal, ChatGPTFailure, OSError, ValueError) as error:
            raise DotError(str(error) or 'Could not update Dot pause state.') from error

    def voice(self, action, body):
        """One step of a voice call with the linked Dot: start (an audio offer), attach, or stop.
        Agent Hub allocates the call with ChatGPT; the audio then flows straight to ChatGPT."""
        with self.lock:
            if not self.room or not self.computer_available:
                raise DotError('Connect your Dot to call it.')
            room, account = self.room, self.account
        body = body if isinstance(body, dict) else {}
        if action == 'start':
            offer = body.get('offer')
            if not isinstance(offer, str) or not offer.startswith('v=0\r\n') or len(offer) > 65536:
                raise DotError('A microphone offer is required to call Dot.')
            payload = {'offer': offer}
        elif action in ('attach', 'stop'):
            call_id = body.get('callId')
            if not isinstance(call_id, str) or not re.fullmatch(r'rtc_[A-Za-z0-9_-]{8,180}', call_id):
                raise DotError('That Dot call is not valid.')
            payload = {'callId': call_id}
            duration = body.get('durationMs')
            if action == 'stop' and duration is not None:
                if not isinstance(duration, int) or isinstance(duration, bool) or not 0 <= duration < 86_400_000:
                    raise DotError('That Dot call is not valid.')
                payload['durationMs'] = duration
        else:
            raise DotError('That Dot call action is not supported.')
        try:
            result = self.chatgpt.voice(room, action, payload)
        except Refusal as error:
            detail = error.detail[:240].strip()
            match = re.fullmatch(r'ChatGPT (?:rejected|could not complete) the Dot voice \w+ request \(([^)]{1,160})\)', detail)
            if match:
                raise DotError(f'ChatGPT could not connect the call ({match[1]}).') from error
            raise DotError('Could not connect the call to Dot.') from error
        except (OSError, ValueError) as error:
            raise DotError('Could not connect the call to Dot.') from error
        with self.lock:
            if self.room != room or self.account != account:
                raise DotError('The linked Dot changed.')
        if action != 'start':
            return {'ok': True}
        if (not isinstance(result, dict) or not isinstance(result.get('answer'), str)
                or not result['answer'].startswith('v=0')
                or not isinstance(result.get('callId'), str) or not result['callId'].startswith('rtc_')):
            raise DotError('Dot returned an invalid call answer.')
        return {'answer': result['answer'], 'callId': result['callId'],
                'attachmentOwner': result.get('attachmentOwner') or 'client'}

    def editable_profile(self, change=None, *, cached=False):
        """Read Dot's name and character from ChatGPT, or change them first.

        Agent Hub PATCHes ChatGPT's /tbo/{id}, the same call ChatGPT's own Dot editor
        makes, then reads Dot's name and picture again. A
        character is one of ChatGPT's presets, whose portrait is uploaded as its saved
        picture the way ChatGPT's editor uploads its render, or the user's own design,
        which Clovy keeps with its picture before replacing it so it can be saved back."""
        with self.lock:
            if not self.room or not self.computer_available:
                raise DotError('Connect your Dot to edit it.')
            room, account = self.room, self.account
        kept_key = hashlib.sha256(f'{account}\0{room}'.encode()).hexdigest()
        body = None
        if change is not None:
            name, character = change.get('name'), change.get('character')
            if (name is None and character is None or name is not None and not isinstance(name, str)
                    or character is not None and not isinstance(character, str)):
                raise DotError('Send a name or a character.')
            body = {} if name is None else {'name': name}
            if character == 'kept':
                kept = self.kept_character(kept_key)
                if not kept or not kept.get('picture'):
                    raise DotError('Your own character is no longer available.')
                body['character'] = {'appearance': kept['appearance'], 'picture': kept['picture'],
                                     **({'bundle': kept['bundle']} if kept.get('bundle') else {})}
            elif character is not None:
                preset, picture = CHARACTERS.get(character)
                if not preset:
                    raise DotError('That character is not available in your ChatGPT app.')
                bundle = CHARACTERS.bundle()
                body['character'] = {'appearance': preset['appearance'],
                                     'picture': base64.b64encode(picture).decode(),
                                     **({'bundle': bundle} if bundle else {})}
        presets = CHARACTERS.appearances()
        if body and 'character' in body and change.get('character') != 'kept':
            # Never replace the user's own design unless Clovy holds a copy to put back.
            current = self.provision_profile(room, None)
            if self.own_character(current, presets) and not self.keep_character(kept_key, current):
                raise DotError('Clovy can\'t keep a copy of this character to switch back to, '
                               'so change it in the ChatGPT app.')
        result = None
        if cached and body is None:
            with self.lock:
                entry = self.profile_cache
                if entry and entry[:2] == (account, room) and time.monotonic() - entry[2] < 120:
                    result = entry[3]
        if result is None:
            result = self.provision_profile(room, body)
        with self.lock:
            if self.room != room or self.account != account:
                raise DotError('The linked Dot changed.')
            if isinstance(result, dict):
                self.profile_cache = (account, room, time.monotonic(), result)
        avatars = result.get('avatars') if isinstance(result, dict) else None
        if not isinstance(avatars, list) or not all(isinstance(item, str) for item in avatars):
            raise DotError('ChatGPT returned an unexpected Dot profile.')
        characters = CHARACTERS.list()
        own = self.own_character(result, presets)
        current = None if own else result.get('character')
        if not isinstance(current, str) or current not in presets:
            current = None
        if own and body is None:
            self.keep_character(kept_key, result)
        kept = self.kept_character(kept_key)
        restorable = bool(kept and kept.get('picture'))
        if own and restorable and kept['appearance'] == result.get('appearance'):
            current = 'kept'
        avatar = result.get('avatar')
        appearance = result.get('appearance') if isinstance(result.get('appearance'), dict) else None
        with self.lock:
            if self.account == account and self.room == room:
                self.appearance_cache = (account, room, appearance)
        return {'name': str(result.get('name') or ''), 'avatar': avatar if avatar in avatars else None,
                'avatars': avatars, 'rendered': result.get('rendered') is True,
                'character': current, 'characters': characters, 'kept': restorable,
                'appearance': appearance,
                'keptAppearance': kept['appearance'] if restorable else None,
                # A design Clovy cannot save back is left alone.
                'locked': own and current != 'kept'}

    @staticmethod
    def own_character(profile, presets):
        """Whether the Dot wears a character of the user's own rather than a preset as
        ChatGPT ships it; a preset with a changed texture or color counts as their own."""
        if not isinstance(profile, dict) or profile.get('rendered') is not True:
            return False
        preset = presets.get(profile.get('character'))
        return preset is None or preset != profile.get('appearance')

    def provision_profile(self, room, body):
        try:
            result = self.chatgpt.profile(room, body or None)
            if body:
                self.stale_look()
            return result
        except Refusal as error:
            detail = error.detail[:180].strip()
            if error.code == 400 and detail and len(detail) < 120:
                raise DotError(detail.rstrip('.') + '.') from error
            if re.fullmatch(r'ChatGPT rejected the Dot profile request \(HTTP [1-5][0-9]{2}\)', detail):
                raise DotError(detail + '.') from error
            raise DotError('Could not reach ChatGPT to update Dot.') from error
        except (OSError, ValueError) as error:
            raise DotError('Could not reach ChatGPT to update Dot.') from error

    def working_status(self):
        """Read Dot's live header working status from ChatGPT."""
        with self.lock:
            if not self.room or not self.computer_available:
                return {}
            room = self.room
        try:
            result = self.chatgpt.activity(room)
        except (Refusal, OSError, ValueError):
            return {}
        if not isinstance(result, dict):
            return {}
        out = {}
        text = result.get('text')
        if isinstance(text, str) and text.strip():
            out['text'] = text.strip()
        short_text = result.get('shortText') or result.get('short_text')
        if isinstance(short_text, str) and short_text.strip():
            out['shortText'] = short_text.strip()
        if result.get('shimmer') is True or result.get('should_shimmer_dot_name') is True:
            out['shimmer'] = True
        if isinstance(result.get('revision'), int):
            out['revision'] = result['revision']
        return out

    def kept_characters(self):
        try:
            kept = json.loads((self.data / KEPT_CHARACTERS).read_text())
        except (OSError, ValueError):
            return {}
        return kept if isinstance(kept, dict) else {}

    def kept_character(self, key):
        with KEPT_LOCK:
            entry = self.kept_characters().get(key)
        if not isinstance(entry, dict) or not isinstance(entry.get('appearance'), dict):
            return None
        return entry

    def keep_character(self, key, profile):
        """Keep the user's own character and its current picture; True if it is kept."""
        appearance = profile.get('appearance')
        if profile.get('restorable') is not True or not isinstance(appearance, dict):
            return False
        bundle = profile.get('bundle') if isinstance(profile.get('bundle'), str) else ''
        with KEPT_LOCK:
            entry = self.kept_characters().get(key)
        if isinstance(entry, dict) and entry.get('appearance') == appearance and entry.get('picture'):
            return True
        with self.lock:
            media = self.profile_media
        if media is None:
            self.profile()
            with self.lock:
                media = self.profile_media
        picture = self.avatar(media[0]) if media else None
        if not picture or picture[0] != 'image/png':
            return False
        with KEPT_LOCK:
            kept = self.kept_characters()
            kept[key] = {'appearance': appearance, 'bundle': bundle, 'type': picture[0],
                         'picture': base64.b64encode(picture[1]).decode()}
            self.data.mkdir(mode=0o700, parents=True, exist_ok=True)
            write_private(self.data / KEPT_CHARACTERS, kept, compact=True)
        return True

    def kept_picture(self):
        with self.lock:
            if not self.room or not self.account:
                return None
            key = hashlib.sha256(f'{self.account}\0{self.room}'.encode()).hexdigest()
        entry = self.kept_character(key)
        if not entry or entry.get('type') not in ('image/png', 'image/jpeg', 'image/gif'):
            return None
        try:
            return entry['type'], base64.b64decode(entry['picture'], validate=True)
        except (KeyError, TypeError, ValueError):
            return None

    def history(self):
        with self.lock:
            if not self.room:
                raise DotError('Connect your existing Dot in Settings.')
            scope = {'room': {'rooms': [self.room], 'timeline': {'limit': 100},
                              'state': {'types': []}, 'ephemeral': {'types': []}}}
            params = {'timeout': 0, 'filter': json.dumps(scope)}
            if self.cursor:
                params['since'] = self.cursor
            result = self.matrix('/sync?' + urlencode(params))
            room = result.get('rooms', {}).get('join', {}).get(self.room, {})
            timeline = room.get('timeline', {})
            events = timeline.get('events', [])
            if timeline.get('limited'):
                endpoint = '/rooms/' + quote(self.room, safe='') + '/messages?dir=b&limit=100'
                events = list(reversed(self.matrix(endpoint).get('chunk', [])))
                self.timeline.clear()
                self.sources.clear()
                self.ended.clear()
            for event in events:
                self.absorb(event)
            self.cursor = result['next_batch']
            output = sorted(self.timeline.values(), key=lambda message: message['timestamp'] or '')[-100:]
            self.timeline = {entry['id']: entry for entry in output}
            self.sources = {key: self.sources[key] for key in self.timeline if key in self.sources}
            self.ended = {key: self.ended[key] for key in self.timeline if key in self.ended}
            return output

    def absorb(self, event):
        """Fold one Matrix event into the timeline: a message, a poll, an edit, an ended poll or a removal."""
        kind, content = event.get('type'), event.get('content') or {}
        relation = content.get('m.relates_to') or {}
        target = relation.get('event_id')
        if kind == 'm.room.redaction':
            gone = event.get('redacts') or content.get('redacts')
            for store in (self.timeline, self.sources, self.ended):
                store.pop(gone, None)
            return
        original = self.sources.get(target) if isinstance(target, str) else None
        same_sender = bool(original) and original.get('sender') == event.get('sender')
        if kind == 'm.room.message' and relation.get('rel_type') == 'm.replace':
            replacement = content.get('m.new_content')
            if same_sender and isinstance(replacement, dict):
                self.sources[target] = {**original, 'content': replacement}
                self.project(target)
            return
        if kind == POLL_END:
            if same_sender and original.get('type') == POLL_START:
                body = content.get(POLL_TEXT) or content.get('body')
                self.ended[target] = body.strip() if isinstance(body, str) else ''
                self.project(target)
            return
        if kind in ('m.room.message', POLL_START) and isinstance(event.get('event_id'), str):
            self.sources[event['event_id']] = event
            self.project(event['event_id'])

    def project(self, event_id):
        item = message_from_event(self.sources[event_id], self.ended.get(event_id))
        if item:
            self.timeline[event_id] = item[1]
        else:
            self.timeline.pop(event_id, None)

    def answer_card(self, entry_id, action, value=None):
        """Answer one of Dot's open polls; the bridge passes the answer to ChatGPT."""
        with self.lock:
            room, account = self.room, self.account
            source = self.sources.get(entry_id) if entry_id not in self.ended else None
            event = (self.timeline.get(entry_id) or {}).get('event') or {}
        if not room:
            raise DotError('Connect your existing Dot in Settings.')
        if not source or source.get('type') != POLL_START or event.get('type') != 'ask':
            raise DotError('That question is no longer waiting for you.')
        answers = {answer_id for answer_id, _ in poll_answers((source.get('content') or {}).get(POLL_START))}
        if event.get('ask') == 'question':
            answer = value if action == 'answer' else CARD_ANSWERS.get(action) if action == 'dismiss' else None
        elif event.get('ask') == 'approval' and action != 'dismiss':
            answer = CARD_ANSWERS.get(action)
        else:
            answer = None
        if answer not in answers:
            raise DotError('Answer this one in ChatGPT.')
        with self.lock:
            if (self.room, self.account) != (room, account):
                raise DotError('The Dot account changed. Check the active chat before answering again.')
        endpoint = f'/rooms/{quote(room, safe="")}/send/{POLL_RESPONSE}/{secrets.token_hex(16)}'
        self.matrix(endpoint, method='PUT', body={
            'm.relates_to': {'rel_type': 'm.reference', 'event_id': entry_id},
            POLL_RESPONSE: {'answers': [answer]},
        })
        return {'sent': True}

    def open_file(self, entry_id, *, opener=subprocess.run):
        """Download a file from the Dot conversation, then open it (or show it in Finder)."""
        with self.lock:
            source = self.sources.get(entry_id) or {}
            token = self.token
        content = source.get('content') or {}
        media = MEDIA.fullmatch(content.get('url') or '') if isinstance(content.get('url'), str) else None
        name = content.get('filename') or content.get('body')
        if (source.get('type') != 'm.room.message' or not media or media[1] in {'.', '..'}
                or '..' in media[1] or not isinstance(name, str) or not name.strip()):
            raise DotError('Clovy cannot open this file. Open it in ChatGPT.')
        size = (content.get('info') or {}).get('size')
        if isinstance(size, int) and size > FILE_LIMIT:
            raise DotError('This file is larger than 50 MiB. Open it in ChatGPT.')
        path = f'/{quote(media[1], safe="")}/{quote(media[2], safe="")}'
        try:
            data = download(MATRIX + '/_matrix/client/v1/media/download' + path, token=token, limit=FILE_LIMIT)
        except HTTPError as error:
            code = error.code
            error.close()
            if code not in (404, 405):
                raise DotError('The local Matrix server did not send the file. Try again.') from error
            try:
                data = download(MATRIX + '/_matrix/media/v3/download' + path, token=token, limit=FILE_LIMIT)
            except (HTTPError, OSError) as fallback_error:
                _close_http_error(fallback_error)
                raise DotError('The local Matrix server did not send the file. Try again.') from fallback_error
        except OSError as error:
            raise DotError('The local Matrix server did not send the file. Try again.') from error
        return open_private_file(FILES, f'{self.route}/{entry_id}', name.strip(), data, opener=opener)

    def send(self, text, attachment=None):
        with self.lock:
            if not self.room:
                raise DotError('Connect your existing Dot in Settings.')
            room, account = self.room, self.account
        content = {'msgtype': 'm.text', 'body': text}
        if attachment:
            name, mime, data = attachment
            upload = MATRIX + '/_matrix/media/v3/upload?' + urlencode({'filename': name})
            try:
                mxc = request(upload, token=self.token, body=data, content_type=mime,
                              method='POST', timeout=45)['content_uri']
                if not isinstance(mxc, str) or not mxc.startswith('mxc://'):
                    raise ValueError('Invalid Matrix media URI')
            except HTTPError as error:
                code = error.code
                error.close()
                if code == 413:
                    raise DotError('The Matrix server rejected this file size. Try a smaller file.') from error
                raise DotError('Could not upload the attachment to the local Matrix server.') from error
            except (OSError, KeyError, ValueError) as error:
                raise DotError('Could not upload the attachment to the local Matrix server.') from error
            media_type = mime.split('/', 1)[0]
            content = {
                'msgtype': 'm.' + (media_type if media_type in {'image', 'audio', 'video'} else 'file'),
                'body': text or name, 'filename': name, 'url': mxc,
                'info': {'mimetype': mime, 'size': len(data)},
            }
        with self.lock:
            if (self.room, self.account) != (room, account):
                raise DotError('The Dot account changed. Check the active chat before sending again.')
            endpoint = f'/rooms/{quote(room, safe="")}/send/m.room.message/{secrets.token_hex(16)}'
            self.matrix(endpoint, body=content, method='PUT')

    def read_archive(self, key):
        if not self.archive_state or self.archive_state['key'] != key:
            try:
                saved = json.loads((self.archive_path).read_text())
                if (not isinstance(saved, dict) or saved.get('key') != key or saved.get('version') != ARCHIVE_VERSION or
                        not isinstance(saved.get('messages'), list) or
                        (saved.get('before') is not None and not isinstance(saved['before'], str))):
                    saved = None
            except (OSError, ValueError):
                saved = None
            self.archive_state = saved or {'key': key, 'version': ARCHIVE_VERSION, 'messages': [], 'before': None}
        return self.archive_state

    def cached_history(self):
        with self.archive_lock:
            key = self.archive_key()
            if not key:
                raise DotError('Connect Dot to load older messages.')
            cache = self.read_archive(key)
            if key != self.archive_key():
                raise DotError('The linked Dot changed. Reload the chat.')
            return {'messages': cache['messages'], 'before': cache['before']}

    def older(self, before):
        with self.lock:
            room, key = self.room, self.archive_key()
        if not key:
            raise DotError('Connect Dot to load older messages.')
        if len(before) > 512:
            raise DotError('The message history cursor is invalid. Reload the Dot chat.')
        with self.archive_lock:
            if key != self.archive_key():
                raise DotError('The linked Dot changed. Reload the chat.')
            cache = self.read_archive(key)
            cursor = cache['before']
            if cursor is not None and (not cursor or before != cursor):
                return {'messages': cache['messages'], 'before': cursor}
            if cursor is None and before:
                raise DotError('The message history cursor is invalid. Reload the Dot chat.')
            try:
                page = self.chatgpt.history(room, before)
                if key != self.archive_key():
                    raise DotError('The linked Dot changed. Reload the chat.')
                following = page['before']
                if following == before:
                    following = ''
                messages = {message['id']: message for message in (*page['messages'], *cache['messages'])}
                updated = {'key': key, 'version': ARCHIVE_VERSION, 'messages': list(messages.values()),
                           'before': following}
                write_private(self.archive_path, updated, compact=True)
                self.archive_state = updated
                return {'messages': page['messages'], 'before': following}
            except (Refusal, OSError, ValueError, KeyError, TypeError) as error:
                raise DotError('Could not load and cache older Dot messages. Try again.') from error


class DotMatrix(DotConversation):
    def __init__(self, data=SUPPORT / 'dot', runtime=None):
        super().__init__(data)
        self.runtime = Path(runtime) if runtime is not None else _runtime_dir()
        self.processes = []
        self.proc_lock = threading.Lock()
        self.stop_event = threading.Event()
        self.failure = ''
        self.login = None
        self.login_started = None
        self.login_lock = threading.Lock()
        self.accounts_lock = threading.Lock()
        self.clock = time.time
        # Bridge login id -> a note shown on that account while it still works,
        # such as a sign-in Clovy could not renew.
        self.attention = {}
        # Called with the bridge login id of an account removed in Settings.
        self.on_removed = lambda login: None
        # Called when a new sign-in's Dot has been joined, so a cached status
        # that still says "Waiting for Dot" is not served again.
        self.on_linked = lambda: None
        self.accounts = {'dot': self}
        # Routes that have a ChatGPT sign-in in the bridge, working or not.
        self.login_routes = set()
        self.primary_path = data / 'primary-account.json'

    def connection(self):
        return self.connections()['dot'][1]

    def connections(self):
        if self.failure:
            return {'dot': (self, ('Service unavailable', self.failure, False))}
        if not self.token:
            return {'dot': (self, ('Starting', 'Starting the local Matrix server and Dots bridge.', False))}
        try:
            with self.accounts_lock:
                return self.refresh_accounts()
        except (OSError, ValueError, KeyError) as error:
            _close_http_error(error)
            return {'dot': (self, ('Service unavailable', 'The local Dots bridge did not respond.', False))}

    def refresh_accounts(self):
        logins = self.provision('/whoami')['logins']
        try:
            saved_primary = json.loads(self.primary_path.read_text())
            primary = saved_primary['id'] if isinstance(saved_primary, dict) and isinstance(saved_primary.get('id'), str) else None
        except (OSError, ValueError, KeyError, TypeError):
            primary = None
        if not primary and logins:
            primary = logins[0]['id']
            write_private(self.primary_path, {'id': primary})
        sign_in = ('Sign in', 'Sign in with the ChatGPT account that owns your Dot.', False)
        result = {'dot': (self, sign_in)}
        next_accounts = {'dot': self}
        pending = []
        route_account = {route_of(login['id'], primary): login['id'] for login in logins}
        self.login_routes = set(route_account)
        for login in logins:
            account = login['id']
            route = route_of(account, primary)
            target = self.accounts.get(route)
            if target is None:
                target = DotConversation(self.data, route=route, token=self.token)
                target.older_available = self.older_available
                target.computer_available = self.computer_available
            next_accounts[route] = target
            state = login.get('state') or {}
            if state.get('state_event') in ('BAD_CREDENTIALS', 'LOGGED_OUT'):
                target.select_account(None)
                result[route] = (target, ('Sign in', 'The ChatGPT session needs to be renewed.', False))
                continue
            target.select_account(account)
            pending.append((route, target))
        if not any(login['id'] == primary for login in logins):
            self.select_account(None)
        for route, target in self.accounts.items():
            if route not in next_accounts:
                target.select_account(None)
        rooms = self.joined_room_state() if any(not target.room for _, target in pending) else {}
        for route, target in pending:
            with target.lock:
                if not target.room:
                    target.room = target.find_room(rooms)
                synced = self.attention.get(route_account[route]) or 'Syncing through the local Dots bridge.'
                label = ('Connected', synced, True) if target.room else (
                    'Waiting for Dot', 'The bridge is creating your Dot conversation.', False,
                )
                result[route] = (target, label)
        self.accounts = next_accounts
        return result

    def remove_account(self, route):
        """Sign the bridge out of one ChatGPT account and drop it from Clovy. Its
        number stays reserved, so signing in to it again brings it back as it was."""
        if not self.token:
            raise DotError('The local Dots bridge is still starting.')
        with self.login_lock, self.accounts_lock:
            try:
                logins = self.provision('/whoami')['logins']
            except (OSError, ValueError, KeyError) as error:
                _close_http_error(error)
                raise DotError('The local Dots bridge did not respond.') from error
            try:
                saved_primary = json.loads(self.primary_path.read_text()) if self.primary_path.exists() else {}
                primary = saved_primary.get('id') if isinstance(saved_primary, dict) else None
            except (OSError, ValueError, TypeError):
                primary = None
            account = next((login['id'] for login in logins if route_of(login['id'], primary) == route), None)
            if account is None:
                raise DotError('That ChatGPT account is not signed in here.')
            try:
                self.provision('/logout/' + quote(account, safe=''), body={}, method='POST', timeout=30)
            except (OSError, ValueError) as error:
                _close_http_error(error)
                raise DotError('The Dots bridge could not sign out of that account.') from error
            target = self.accounts.pop(route, None) if route != 'dot' else self
            if target is not None:
                target.select_account(None)
            self.login_routes.discard(route)
            self.attention.pop(account, None)
        self.on_removed(account)
        return {'removed': True}

    def account_numbers(self, routes):
        """The number each account is shown with. The primary account is 1; every
        other keeps the number it got when Clovy first saw it, so signing in to
        another account never renumbers the ones you already know."""
        path = self.data / 'account-order.json'
        with self.accounts_lock:
            try:
                saved = json.loads(path.read_text())
            except (FileNotFoundError, ValueError):
                saved = []
            order = [route for route in saved if isinstance(route, str) and route != 'dot'] \
                if isinstance(saved, list) else []
            fresh = [route for route in sorted(routes) if route != 'dot' and route not in order]
            if fresh:
                order += fresh
                self.data.mkdir(mode=0o700, parents=True, exist_ok=True)
                write_private(path, order)
        return {'dot': 1, **{route: number for number, route in enumerate(order, start=2)}}

    def conversation(self, route):
        with self.accounts_lock:
            target = self.accounts.get(route)
        if target is None:
            raise DotError('This Dot account is no longer linked.')
        return target

    def transcribe(self, audio_bytes, *, route=None, filename='speech.wav',
                   content_type='audio/wav', language=None):
        """Transcribe audio using a connected ChatGPT/Dot account."""
        room_mxid = None
        if route:
            with self.accounts_lock:
                target = self.accounts.get(route)
            if target is not None:
                with target.lock:
                    room_mxid = target.room
        try:
            return self.chatgpt.transcribe(
                audio_bytes, filename=filename, content_type=content_type,
                room_mxid=room_mxid, language=language,
            )
        except (Refusal, ChatGPTFailure, OSError, ValueError) as error:
            raise DotError(str(error) or 'ChatGPT could not transcribe that audio.') from error

    def updates(self, since):
        with self.accounts_lock:
            targets = tuple(self.accounts.items())
        watched = {}
        for route, target in targets:
            with target.lock:
                if target.room:
                    member = target.typing_source[2] if target.typing_source else None
                    watched[target.room] = (route, target, target.account, member)
        if not watched:
            raise DotError('Link a Dot before starting live sync.')
        exclude = {'types': []}
        scope = {'presence': exclude, 'account_data': exclude, 'room': {
            'rooms': list(watched),
            'timeline': {'types': ['m.room.message', 'm.room.redaction', POLL_START, POLL_END], 'limit': 30},
            'state': exclude, 'account_data': exclude, 'ephemeral': {'types': ['m.typing']},
        }}
        params = {'timeout': 15000 if since else 0, 'filter': json.dumps(scope), 'set_presence': 'offline'}
        if since:
            params['since'] = since
        try:
            result = self.matrix('/sync?' + urlencode(params), timeout=20)
            updates = {'cursor': result['next_batch'], 'changed': [], 'typing': {}}
        except (OSError, ValueError, KeyError) as error:
            _close_http_error(error)
            raise DotError('Dot live sync paused. Clovy will try again.') from error
        joined = result.get('rooms', {}).get('join', {})
        for room, (route, target, account, member) in watched.items():
            with target.lock:
                if target.room != room or target.account != account:
                    continue
            data = joined.get(room, {})
            timeline = data.get('timeline', {})
            if not since or timeline.get('events') or timeline.get('limited'):
                updates['changed'].append(route)
            if not since:
                updates['typing'][route] = False
            for event in data.get('ephemeral', {}).get('events', []):
                if member and event.get('type') == 'm.typing':
                    updates['typing'][route] = member in event.get('content', {}).get('user_ids', [])
        return updates

    def start(self):
        threading.Thread(target=self.bootstrap, daemon=True).start()

    def bootstrap(self):
        try:
            self.prepare()
        except (DotError, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            self.failure = str(error) if isinstance(error, DotError) else 'The local Dot service could not start.'
            self.stop()

    def prepare(self):
        python = self.runtime / 'synapse/bin/python'
        if not python.is_file():
            fallback_python = SUPPORT / 'runtime/synapse/bin/python'
            if fallback_python.is_file():
                python = fallback_python
        binary = self.runtime / 'chatgpt-dots-clovy'
        if not binary.is_file():
            binary = self.runtime / 'chatgpt-dots'
        if not binary.is_file():
            fallback_bin = SUPPORT / 'runtime/chatgpt-dots-clovy'
            if fallback_bin.is_file():
                binary = fallback_bin
            elif (SUPPORT / 'runtime/chatgpt-dots').is_file():
                binary = SUPPORT / 'runtime/chatgpt-dots'
        if not python.is_file() or not binary.is_file():
            raise DotError('Install the local Synapse and Dots bridge runtimes.')
        self.data.mkdir(mode=0o700, parents=True, exist_ok=True)
        config = self.data / 'bridge.json'
        registration = self.data / 'registration.yaml'
        homeserver = self.data / 'homeserver.json'
        owner = self.data / 'owner.json'
        if not owner.exists():
            write_private(owner, {'password': secrets.token_urlsafe(32), 'registration': secrets.token_urlsafe(32)})
        credentials = json.loads(owner.read_text())
        if not config.exists():
            write_private(config, {
                'network': {},
                'bridge': {'permissions': {OWNER: 'admin'}, 'split_portals': True, 'async_events': False},
                'backfill': {'enabled': False, 'queue': {'enabled': False}},
                'database': {'type': 'sqlite3-fk-wal', 'uri': 'file:bridge.db?_txlock=immediate'},
                'homeserver': {'address': MATRIX, 'domain': SERVER, 'software': 'standard'},
                'appservice': {'address': f'http://127.0.0.1:{BRIDGE_PORT}', 'hostname': '127.0.0.1',
                               'port': BRIDGE_PORT, 'id': 'mossline-dots', 'bot': {'username': 'dotsbot'},
                               'username_template': 'dots_{{.}}', 'as_token': secrets.token_urlsafe(32),
                               'hs_token': secrets.token_urlsafe(32)},
                'provisioning': {'allow_matrix_auth': True, 'debug_endpoints': False},
                'encryption': {'allow': False, 'default': False, 'require': False},
                'logging': {'min_level': 'warn', 'writers': [{'type': 'stdout', 'format': 'json'}]},
            })
        if not registration.exists():
            subprocess.run([binary, '-c', config, '-r', registration, '-g'], cwd=self.data,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=12)
        if not homeserver.exists():
            write_private(homeserver, {
                'server_name': SERVER, 'report_stats': False, 'enable_registration': False,
                'registration_shared_secret': credentials['registration'],
                'macaroon_secret_key': secrets.token_urlsafe(32),
                'signing_key_path': str(self.data / 'server.signing.key'),
                'trusted_key_servers': [], 'federation_domain_whitelist': [],
                'listeners': [{'port': MATRIX_PORT, 'type': 'http', 'tls': False,
                               'bind_addresses': ['127.0.0.1'], 'resources': [{'names': ['client']}]}],
                'database': {'name': 'sqlite3', 'args': {'database': str(self.data / 'homeserver.db')}},
                'media_store_path': str(self.data / 'media'),
                'app_service_config_files': [str(registration)],
            })
        fresh_sync(homeserver)
        self.launch([python, '-m', 'synapse.app.homeserver', '--config-path', homeserver], 'synapse')
        self.wait_for(MATRIX + '/_matrix/client/versions')
        token = credentials.get('token')
        if token:
            try:
                request(MATRIX + '/_matrix/client/v3/account/whoami', token=token)
            except HTTPError as error:
                code = error.code
                error.close()
                if code != 401:
                    raise
                token = None
        if not token:
            token = self.register_owner(credentials)
            write_private(owner, {**credentials, 'token': token})
        self.launch([binary, '-c', config, '-n'], 'bridge')
        self.wait_for(BRIDGE + '/login/flows' + PROVISION_OWNER, token=token)
        self.older_available = True
        self.computer_available = True
        self.token = token

    def launch(self, argv, label):
        with self.proc_lock:
            if self.stop_event.is_set():
                raise DotError('The local Dot service stopped.')
            log_path = self.data / f'{label}.log'
            try:
                if log_path.exists() and log_path.stat().st_size > MAX_LOG_BYTES:
                    log_path.write_text('')
            except OSError:
                pass
            with log_path.open('a') as log:
                self.processes.append(subprocess.Popen(argv, cwd=self.data, stdout=log, stderr=log))

    def wait_for(self, url, token=None):
        deadline = time.monotonic() + 25
        while not self.stop_event.is_set() and time.monotonic() < deadline:
            with self.proc_lock:
                exited = any(process.poll() is not None for process in self.processes)
            if exited:
                break
            try:
                request(url, token=token, timeout=1)
                return
            except OSError as error:
                _close_http_error(error)
                self.stop_event.wait(0.25)
        raise DotError('The local Dot service did not become ready. Check its startup logs.')

    def register_owner(self, credentials):
        registration = MATRIX + '/_synapse/admin/v1/register'
        nonce = request(registration)['nonce']
        username = 'mossline'
        password = credentials['password']
        signature = hmac.new(credentials['registration'].encode(),
                             '\0'.join([nonce, username, password, 'notadmin']).encode(),
                             hashlib.sha1).hexdigest()
        try:
            return request(registration, body={'nonce': nonce, 'username': username, 'password': password,
                                               'admin': False, 'mac': signature})['access_token']
        except HTTPError as error:
            code = error.code
            error.close()
            if code != 400:
                raise
            return request(MATRIX + '/_matrix/client/v3/login', body={
                'type': 'm.login.password', 'identifier': {'type': 'm.id.user', 'user': username},
                'password': password,
            })['access_token']

    def stop(self):
        with self.proc_lock:
            self.stop_event.set()
            processes = list(self.processes)
            self.processes.clear()
        for process in reversed(processes):
            if process.poll() is None:
                try:
                    process.terminate()
                except OSError:
                    pass
        for process in reversed(processes):
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    process.kill()
                    process.wait(timeout=2)
                except (OSError, subprocess.TimeoutExpired):
                    pass

    def begin_login(self):
        if not self.token:
            raise DotError('The local Dots bridge is still starting.')
        with self.login_lock:
            self.start_login()
            self.login_started = self.clock()

    def window_open(self):
        """Whether Clovy's ChatGPT window has a sign-in open. One left open longer
        than WINDOW_HOLD is taken as abandoned, so it cannot block re-linking forever."""
        with self.login_lock:
            started = self.login_started
            return bool(self.login) and started is not None and self.clock() - started < WINDOW_HOLD

    def end_window(self):
        """Clovy's ChatGPT window closed. A sign-in it left open is dropped."""
        with self.login_lock:
            self.login = None
            self.login_started = None

    def sign_in(self, access, session, still_wanted=None):
        """Sign the bridge in with a website session made from an OAuth token, in a
        bridge sign-in of its own. A repeat sign-in of the same account keeps its
        rooms; another account is added as a new one."""
        if not all(isinstance(value, str) and 0 < len(value) < 24000 for value in (access, session)):
            raise DotError('ChatGPT did not return a renewable sign-in.')
        if not self.token:
            raise DotError('The local Dots bridge is still starting.')
        account = login_id(access)
        if not account:
            raise DotError('ChatGPT did not return a renewable sign-in.')
        with self.login_lock:
            if self.login and self.login_started is not None and self.clock() - self.login_started < WINDOW_HOLD:
                raise DotError('Finish or close the ChatGPT sign-in window first.')
            if still_wanted is not None and not still_wanted():
                raise DotError('That ChatGPT account was removed from Clovy.')
            try:
                before = {login['id'] for login in self.provision('/whoami')['logins']}
                step = self.provision('/login/start/cookies', body={})
                if step.get('step_id') != 'chatgpt-dots.cookies':
                    raise DotError('The Dots bridge returned an unexpected sign-in step.')
                login = step['login_id']
            except (OSError, KeyError, ValueError, TypeError) as error:
                _close_http_error(error)
                raise DotError('Could not start ChatGPT sign-in.') from error
            self._complete(login, access, session)
        self.watch_for_invite()
        return {'loginId': account, 'added': account not in before}

    def start_login(self):
        self.login = None
        try:
            step = self.provision('/login/start/cookies', body={})
            if step.get('step_id') != 'chatgpt-dots.cookies':
                raise DotError('The Dots bridge returned an unexpected sign-in step.')
            self.login = step['login_id']
        except (OSError, KeyError, ValueError) as error:
            _close_http_error(error)
            raise DotError('Could not start ChatGPT sign-in.') from error

    def finish_login(self, access, session):
        if not all(isinstance(value, str) and 0 < len(value) < 24000 for value in (access, session)):
            raise DotError('ChatGPT did not return a renewable sign-in.')
        with self.login_lock:
            if not self.login:
                raise DotError('Start ChatGPT sign-in again in Clovy.')
            login, self.login, self.login_started = self.login, None, None
            try:
                self._complete(login, access, session)
            except DotError:
                # A failed step ends that sign-in on the bridge. Start a fresh one so
                # the same ChatGPT window can try again once the account is fixed.
                try:
                    self.start_login()
                    self.login_started = self.clock()
                except DotError:
                    pass
                raise
        self.watch_for_invite()

    def _complete(self, login, access, session):
        """The bridge's cookie step for one sign-in, raising DotError with its reason."""
        endpoint = f'/login/step/{quote(login, safe="")}/chatgpt-dots.cookies/cookies'
        try:
            result = self.provision(endpoint, body={'access_token': access, 'session_token': session}, timeout=55)
        except HTTPError as error:
            message = login_problem(error)
            error.close()
            raise DotError(message) from None
        except (OSError, ValueError, KeyError):
            raise DotError('The bridge could not link your Dot. Check the ChatGPT account and try again.') from None
        if not isinstance(result, dict) or result.get('type') != 'complete':
            raise DotError('The bridge could not finish ChatGPT sign-in.')

    def watch_for_invite(self):
        """The bridge invites Clovy to a new Dot's room about a second after the
        sign-in finishes. Join it here instead of waiting for Clovy to ask for its
        status, which it does only every few seconds and not while its window is
        hidden."""
        threading.Thread(target=self.watch_invites, kwargs={'deadline': time.monotonic() + INVITE_WATCH},
                         daemon=True).start()

    def watch_invites(self, *, deadline, every=1.0):
        joined = False
        while not self.stop_event.is_set() and time.monotonic() < deadline:
            try:
                found = self.accept_invites()
            except (OSError, ValueError, KeyError) as error:
                _close_http_error(error)
                found = []
            if found:
                joined = True
                self.on_linked()
            elif joined:
                # The bridge sends the Dot's space and room a moment apart; a
                # look that finds nothing more means both are in.
                return
            self.stop_event.wait(every)


def login_problem(error):
    """The bridge's own reason a sign-in failed, such as a ChatGPT account with
    no Dot chosen, which the person can fix and retry. Its first sentence only:
    anything after is the bridge's internal detail."""
    try:
        reason = json.loads(error.read(4096)).get('error')
    except (OSError, ValueError, AttributeError):
        reason = None
    if not isinstance(reason, str) or not reason.strip():
        return 'The bridge could not link your Dot. Check the ChatGPT account and try again.'
    reason = ' '.join(reason.split())
    match = re.match(r'(.+?[.!?])(?::\s|$)', reason)
    return (match.group(1) if match else reason)[:240]


def poll_answers(poll):
    """A poll's answers as (id, label) pairs."""
    answers = poll.get('answers') if isinstance(poll, dict) else None
    return [(answer['id'], answer[POLL_TEXT].strip()) for answer in answers or []
            if isinstance(answer, dict) and isinstance(answer.get('id'), str)
            and isinstance(answer.get(POLL_TEXT), str) and answer[POLL_TEXT].strip()]


def poll_event(poll, ended):
    """Dot's question or confirmation: a card while open, the outcome once it ends."""
    question = (poll.get('question') or {}).get(POLL_TEXT) if isinstance(poll, dict) else None
    answers = poll_answers(poll)
    if not isinstance(question, str) or not question.strip() or not answers:
        return None
    question = question.strip()
    ids = {answer_id for answer_id, _ in answers}
    choices = [(answer_id, label) for answer_id, label in answers if answer_id.startswith('choice-')]
    if ended is not None:
        if choices:
            answered = ended.removeprefix('Answered: ') if ended.startswith('Answered: ') else None
            return question, {'type': 'choice', 'prompt': question, 'options': [label for _, label in choices],
                              **({'answer': answered} if answered else {})}
        status = ended.removeprefix('Confirmation status: ') if ended.startswith('Confirmation status: ') else 'closed'
        return question, {'type': 'approval', 'title': question, 'status': status.strip().lower() or 'closed'}
    if choices:
        ask = {'ask': 'question', 'prompt': question, 'options': [{'label': label, 'value': answer_id}
                                                                   for answer_id, label in choices],
               'multiSelect': False, 'allowCustom': False, 'skip': 'decline' in ids}
    elif 'accept' in ids:
        ask = {'ask': 'approval', 'title': question, 'always': 'accept-always' in ids,
               'session': 'accept-conversation' in ids}
    else:
        ask = {'ask': 'owner', 'text': question}
    return question, {**ask, 'type': 'ask'}


def notice_event(body, own=False):
    """A notice Dot's bridge wrote: Dot's own words, a call summary, a task card, or a
    stand-in for something only ChatGPT shows."""
    text = body.strip()
    if text == DELETED:
        return None
    for index, (pattern, label) in enumerate(STAND_INS):
        if pattern.search(text):
            caption = pattern.sub('', text).strip()
            if caption and own and index == 0:
                # A call with Dot comes back on your side as its summary, with the call itself attached.
                return caption, {'type': 'voice'}
            return (caption, None) if caption else (label, {'type': 'notice'})
    lines = [line.strip() for line in text.split('\n') if line.strip()]
    if len(lines) == 2 and lines[1] in TASK_STATUSES:
        return f'{lines[0]} · {lines[1]}', {'type': 'notice'}
    return text, None


def message_from_event(event, ended=None):
    kind = event.get('type')
    if kind not in ('m.room.message', POLL_START) or not event.get('event_id'):
        return None
    content = event.get('content') or {}
    relation = content.get('m.relates_to') or {}
    if relation.get('rel_type') == 'm.replace':
        return None
    timestamp = event.get('origin_server_ts')
    sender = event.get('sender') or ''
    base = {
        'id': event['event_id'],
        'self': sender == OWNER or bool(HUMAN_GHOST.fullmatch(sender)),
        'timestamp': datetime.fromtimestamp(timestamp / 1000, timezone.utc).isoformat() if timestamp else None,
    }
    if kind == POLL_START:
        found = poll_event(content.get(POLL_START), ended)
        return (event['event_id'], {**base, 'self': False, 'text': found[0], 'event': found[1]}) if found else None
    body = content.get('body')
    if not isinstance(body, str) or not body.strip():
        return None
    if sender == BOT:
        # The bridge itself, such as an answer ChatGPT did not confirm.
        return event['event_id'], {**base, 'self': False, 'text': body.strip(), 'event': {'type': 'notice'}}
    if content.get('msgtype') in ('m.notice', 'm.server_notice'):
        found = notice_event(body, base['self'])
        if not found:
            return None
        text, notice = found
        return event['event_id'], {**base, 'text': text, **({'event': notice} if notice else {})}
    attachment = bool(content.get('url') or content.get('file'))
    msgtype = content.get('msgtype')
    filename = content.get('filename') if attachment else None
    if attachment and not (isinstance(filename, str) and filename.strip()) and msgtype in ('m.file', 'm.image', 'm.audio', 'm.video'):
        filename = body.strip()
    return event['event_id'], {
        **base, 'text': body,
        **({'attachment': True} if attachment else {}),
        **({'attachmentName': filename} if isinstance(filename, str) and filename else {}),
        **({'attachmentIds': [event['event_id']]} if content.get('url') else {}),
    }
