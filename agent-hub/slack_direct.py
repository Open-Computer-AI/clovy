"""Link a single Instinct DM using Slack's user API and Socket Mode.

Clovy's core runs the Socket Mode websocket (`POST /api/core/slack/watch`) and streams one
JSON event per line back; this module owns the saved connection, history, sends and the
update feed the window long-polls.
"""

import base64
from collections import deque
from datetime import datetime, timezone
import http.client
import json
import re
import socket
import subprocess
import sys
import threading
from urllib.parse import parse_qs, urlencode, urlsplit, urlunsplit

from bridge_core import HttpPoolError, SHARED_HTTP_POOL
from bridge_core import SUPPORT, write_private_json as write_private


MANIFEST = {
    'display_information': {'name': 'Clovy Instinct',
                            'description': 'Read and reply to your Instinct DM in Clovy.'},
    'oauth_config': {'scopes': {'user': ['im:read', 'im:history', 'chat:write']}},
    'settings': {
        'socket_mode_enabled': True,
        'event_subscriptions': {'user_events': ['message.im']},
    },
}
TIMESTAMP = re.compile(r'[0-9]{1,12}\.[0-9]{6}')
DM = re.compile(r'D[A-Z0-9]{8,15}')
WATCH_PATH = '/api/core/slack/watch'
# The core writes an empty line every 15 s; a minute of nothing means the stream is gone.
WATCH_READ_TIMEOUT = 60
KEYCHAIN = ['/usr/bin/security', 'find-generic-password', '-a', 'clovy',
            '-s', 'com.clovy.instinct.slack', '-w']


class SlackError(Exception):
    """Slack failure with local UI-safe text."""

    def __init__(self, message, status=409):
        super().__init__(message)
        self.status = status


def slack_api(token, method, *, http_method='POST', **fields):
    address = 'https://slack.com/api/' + method
    encoded = urlencode(fields)
    url = address + ('?' + encoded if http_method == 'GET' else '')
    body = None if http_method == 'GET' else encoded.encode()
    headers = {'Authorization': 'Bearer ' + token}
    if body is not None:
        headers['Content-Type'] = 'application/x-www-form-urlencoded'
    try:
        status_code, _, raw = SHARED_HTTP_POOL.request(
            url, method=http_method, headers=headers, body=body, timeout=12,
        )
    except HttpPoolError:
        raise SlackError('Clovy could not reach Slack. Check your connection.', 502) from None
    if status_code == 429:
        raise SlackError('Slack is limiting history requests. Try again shortly.', 429)
    if status_code >= 300:
        raise SlackError('Slack could not complete this request.', 502)
    try:
        result = json.loads(raw)
    except ValueError:
        raise SlackError('Clovy could not reach Slack. Check your connection.', 502) from None
    if not isinstance(result, dict) or not result.get('ok'):
        error = result.get('error') if isinstance(result, dict) else None
        messages = {
            'invalid_auth': 'Slack rejected this token. Check which token you copied.',
            'not_authed': 'Slack requires authorization.',
            'token_revoked': 'The Slack token was revoked. Reconnect in Clovy.',
            'missing_scope': 'Install Clovy Instinct with the user permissions in the manifest.',
            'channel_not_found': 'This Slack account cannot open the specified direct message.',
            'thread_not_found': 'Slack could not find that thread.',
            'not_in_channel': 'This Slack account is not a member of the direct message.',
        }
        raise SlackError(messages.get(error, 'Slack declined this request. Check the chat before retrying.'))
    return result


def dm_id(value):
    if not isinstance(value, str):
        return None
    candidate = value.strip()
    if DM.fullmatch(candidate):
        return candidate
    parsed = urlsplit(candidate)
    if (parsed.scheme != 'https' or not parsed.hostname
            or not parsed.hostname.endswith('.slack.com')):
        return None
    parts = parsed.path.split('/')
    return next((part for part in parts if DM.fullmatch(part)), None)


SLACK_FALLBACK = SUPPORT / 'slack' / 'connection.json'


def saved_connection():
    if sys.platform != 'darwin':
        try:
            saved = json.loads(SLACK_FALLBACK.read_text())
            return saved if isinstance(saved, dict) else None
        except (OSError, ValueError):
            return None
    try:
        result = subprocess.run(KEYCHAIN, capture_output=True, timeout=8, check=True)
        return json.loads(base64.b64decode(result.stdout, validate=False))
    except (OSError, TypeError, ValueError, subprocess.SubprocessError):
        return None


def store_connection(connection):
    if sys.platform != 'darwin':
        try:
            SLACK_FALLBACK.parent.mkdir(parents=True, exist_ok=True)
            write_private(SLACK_FALLBACK, connection)
        except OSError:
            raise SlackError('Could not save the Slack connection.') from None
        return
    # Use stdin so Keychain credentials never appear in process arguments.
    encoded = base64.b64encode(json.dumps(connection, separators=(',', ':')).encode()).decode()
    command = f'add-generic-password -U -a clovy -s com.clovy.instinct.slack -w {encoded}\n'
    try:
        subprocess.run(['/usr/bin/security', '-i'], input=command, capture_output=True,
                       text=True, timeout=10, check=True)
    except (OSError, subprocess.SubprocessError):
        raise SlackError('Could not save the Slack connection in Keychain.') from None
    if saved_connection() != connection:
        raise SlackError('Could not save the Slack connection in Keychain.')


def row(message, actor):
    ts = message.get('ts', '')
    if not isinstance(ts, str) or not TIMESTAMP.fullmatch(ts):
        return None
    text = message.get('text', '')
    if not isinstance(text, str):
        text = ''
    names = [name for file in (message.get('files') or []) if isinstance(file, dict)
             for name in [file.get('title') or file.get('name')] if isinstance(name, str) and name]
    try:
        stamp = datetime.fromtimestamp(float(ts), timezone.utc).isoformat()
    except (ValueError, OverflowError, OSError):
        return None
    item = {'id': ts, 'text': text.strip(), 'self': message.get('user') == actor,
            'timestamp': stamp,
            'appSent': bool(message.get('app_id') or message.get('bot_id'))}
    if names:
        item['attachmentNames'] = names
    return item


def assistant_title(message):
    """The name Slack's own History list gives an assistant thread."""
    meta = message.get('assistant_app_thread')
    title = meta.get('title') if isinstance(meta, dict) else None
    return title.strip() if isinstance(title, str) else ''


class CoreWatch:
    """One live-socket stream from Clovy's core: its lines, until it ends or is closed."""

    def __init__(self, core, key, config):
        host, _, port = core.rpartition(':')
        self.connection = http.client.HTTPConnection(host, int(port), timeout=12)
        try:
            self.connection.request('POST', WATCH_PATH, body=json.dumps(config).encode(), headers={
                'Content-Type': 'application/json', 'X-Mossline-Native': key,
            })
            self.response = self.connection.getresponse()
            if self.response.status != 200:
                raise OSError('The core refused the Slack watch.')
            if self.connection.sock is not None:
                self.connection.sock.settimeout(WATCH_READ_TIMEOUT)
        except (OSError, http.client.HTTPException):
            self.close()
            raise OSError('Could not reach the core for Slack live updates.') from None

    def lines(self):
        while True:
            try:
                line = self.response.readline()
            except (OSError, ValueError, AttributeError, http.client.HTTPException):
                # AttributeError: http.client, when `close` hangs up during a read.
                return
            if not line:
                return
            yield line

    def close(self):
        sock = self.connection.sock
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        try:
            self.connection.close()
        except OSError:
            pass


class SlackDirect:
    def __init__(self, *, core=None, key=None, on_change=None):
        # The core's loopback address (`127.0.0.1:PORT`) and the process secret it checks.
        self.core = core
        self.key = key
        self.on_change = on_change
        self.connection = None
        self.condition = threading.Condition()
        self.revision = 0
        self.events = deque(maxlen=120)
        self.live = False
        self.process = None
        self.stopped = False
        self.retry_min = 2.0
        self.retry_max = 60.0

    def start(self):
        connection = saved_connection()
        if isinstance(connection, dict) and all(connection.get(k) for k in ('user', 'app', 'channel', 'actor', 'team')):
            self.use(connection)

    def connect(self, body):
        user, app = body.get('userToken'), body.get('appToken')
        channel = dm_id(body.get('conversation'))
        if not isinstance(user, str) or not re.fullmatch(r'xoxp-[A-Za-z0-9-]+', user.strip()):
            raise SlackError('Enter the User OAuth Token from Slack OAuth & Permissions.', 400)
        if not isinstance(app, str) or not re.fullmatch(r'xapp-[A-Za-z0-9-]+', app.strip()):
            raise SlackError('Enter the app-level token from Slack Basic Information.', 400)
        if not channel:
            raise SlackError('Paste a link to your Instinct direct message or one of its threads.', 400)
        user, app = user.strip(), app.strip()
        account = slack_api(user, 'auth.test')
        info = slack_api(user, 'conversations.info', channel=channel).get('channel', {})
        if not info.get('is_im') or info.get('id') != channel:
            raise SlackError('Choose the exact one-to-one Slack DM with Instinct.')
        slack_api(user, 'conversations.history', channel=channel, limit=1)
        slack_api(app, 'apps.connections.open')
        connection = {'user': user, 'app': app, 'channel': channel, 'actor': account['user_id'],
                      'team': account['team_id'], 'workspace': account.get('team', 'Slack')}
        store_connection(connection)
        self.use(connection)
        return self.status()

    @staticmethod
    def _reap(watch):
        if watch is not None:
            watch.close()

    def use(self, connection):
        with self.condition:
            previous, self.process = self.process, None
            self.connection = connection
            self.live = False
            self.events.clear()
            self.publish({'reset': True})
        self._reap(previous)
        if self.core and self.key:
            threading.Thread(target=self.watch, args=(connection,), daemon=True).start()

    def stop(self):
        with self.condition:
            self.stopped = True
            previous, self.process = self.process, None
            self.condition.notify_all()
        self._reap(previous)

    def selected(self):
        with self.condition:
            if not self.connection:
                raise SlackError('Connect the Instinct direct message to Slack first.')
            return self.connection

    def status(self):
        with self.condition:
            return {'ready': bool(self.connection), 'live': self.live,
                    'workspace': (self.connection or {}).get('workspace')}

    def publish(self, event):
        self.revision += 1
        self.events.append((self.revision, event))
        self.condition.notify_all()
        if callable(self.on_change):
            try:
                self.on_change(event)
            except Exception:
                pass

    def updates(self, since):
        with self.condition:
            self.condition.wait_for(lambda: self.revision != since or self.stopped, timeout=20)
            missed = since > self.revision or bool(self.events and since and since < self.events[0][0] - 1)
            return {'revision': self.revision, 'live': self.live, 'missed': missed,
                    'events': [event for revision, event in self.events if missed or revision > since]}

    def watch(self, connection):
        delay = self.retry_min
        while True:
            with self.condition:
                if self.stopped or self.connection is not connection:
                    return
            try:
                watch = CoreWatch(self.core, self.key,
                                  {k: connection[k] for k in ('app', 'channel', 'team', 'actor')})
            except OSError:
                watch = None
            auth_failed = False
            if watch is not None:
                with self.condition:
                    if self.stopped or self.connection is not connection:
                        self._reap(watch)
                        return
                    self.process = watch
                for line in watch.lines():
                    try:
                        event = json.loads(line)
                    except ValueError:
                        continue
                    if not isinstance(event, dict):
                        continue
                    with self.condition:
                        if self.stopped or self.connection is not connection:
                            break
                        if event.get('authError'):
                            auth_failed = True
                            self.live = False
                            self.publish({'live': False})
                            break
                        if 'live' in event:
                            self.live = bool(event['live'])
                            if self.live:
                                delay = self.retry_min
                        self.publish(event)
                self._reap(watch)
                with self.condition:
                    if self.process is watch:
                        self.process = None
                        self.live = False
                        self.publish({'live': False})
            with self.condition:
                if self.stopped or self.connection is not connection or auth_failed:
                    return
                self.condition.wait_for(lambda: self.stopped or self.connection is not connection, timeout=delay)
                if self.stopped or self.connection is not connection:
                    return
            delay = min(delay * 2, self.retry_max)

    def threads(self, cursor=''):
        config = self.selected()
        fields = {'channel': config['channel'], 'limit': 30}
        if cursor:
            fields['cursor'] = cursor
        result = slack_api(config['user'], 'conversations.history', **fields)
        threads = []
        for message in result.get('messages') or []:
            if not isinstance(message, dict):
                continue
            item = row(message, config['actor'])
            if item and message.get('thread_ts') in (None, '', item['id']):
                latest = message.get('latest_reply')
                thread = {**item, 'replies': message.get('reply_count', 0),
                          'lastReply': latest if isinstance(latest, str) and TIMESTAMP.fullmatch(latest)
                          else item['id']}
                if title := assistant_title(message):
                    thread['title'] = title
                threads.append(thread)
        next_cursor = (result.get('response_metadata') or {}).get('next_cursor') or ''
        return {'threads': threads, 'next': next_cursor}

    def thread(self, root, cursor='', after=''):
        config = self.selected()
        fields = {'channel': config['channel'], 'ts': root, 'limit': 50}
        if cursor:
            fields['cursor'] = cursor
        if after:
            fields['oldest'] = after
        result = slack_api(config['user'], 'conversations.replies', **fields)
        messages = [item for message in (result.get('messages') or [])
                    if isinstance(message, dict) and (item := row(message, config['actor']))]
        next_cursor = (result.get('response_metadata') or {}).get('next_cursor') or ''
        return {'messages': messages, 'next': next_cursor}

    def composer(self, root):
        config = self.selected()
        channel = config['channel']
        result = slack_api(config['user'], 'chat.getPermalink', http_method='GET',
                           channel=channel, message_ts=root)
        link = urlsplit(result.get('permalink', ''))
        params = parse_qs(link.query)
        message = '/{}/p{}'.format(channel, root.replace('.', ''))
        if (link.scheme != 'https' or not link.hostname or not link.hostname.endswith('.slack.com')
                or link.netloc != link.hostname or link.path != '/archives' + message
                or params.get('thread_ts', [root]) != [root]
                or params.get('cid', [channel]) != [channel]
                or link.fragment or result.get('channel') != channel):
            raise SlackError('Slack did not return a valid link to that thread.')
        url = urlunsplit((link.scheme, link.hostname, '/messages' + message,
                          urlencode({'thread_ts': root}), ''))
        return {'url': url, 'team': config['team'], 'channel': channel, 'root': root}

    def send(self, root, text):
        if not isinstance(text, str) or not 0 < len(text.strip()) <= 10000:
            raise SlackError('Enter a reply between 1 and 10,000 characters.', 400)
        config = self.selected()
        result = slack_api(config['user'], 'chat.postMessage', channel=config['channel'],
                           thread_ts=root, text=text.strip(), unfurl_links='false', unfurl_media='false')
        item = row(result.get('message', {}), config['actor'])
        if not item:
            raise SlackError('Slack did not return a message confirmation. Check the thread before retrying.')
        with self.condition:
            if self.connection is config:
                self.publish({'thread': root, 'incoming': False, 'ts': item['id']})
        return item
