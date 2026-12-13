"""Link a single Instinct DM using Slack's user API and Socket Mode."""

import base64
from concurrent.futures import ThreadPoolExecutor, wait
from collections import deque
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import threading
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlencode, urlsplit, urlunsplit
from urllib.request import Request, build_opener

from bridge_core import HttpPoolError, SHARED_HTTP_POOL
from dot_matrix import SUPPORT, NoRedirect, write_private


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
SOCKET = Path(__file__).with_name('slack_socket.mjs')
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


class SlackDirect:
    def __init__(self, *, worker=None, on_change=None):
        self.worker = worker
        self.on_change = on_change
        self.connection = None
        self.condition = threading.Condition()
        self.revision = 0
        self.events = deque(maxlen=120)
        self.live = False
        self.process = None
        self.node = shutil.which('node')
        self.stopped = False
        self.retry_min = 2.0
        self.retry_max = 30.0
        # Each thread's latest line, keyed by root and kept until a newer reply.
        self.latest_lines = {}
        if self.worker is not None:
            self.worker.on_stream('slack', self._on_worker_event)

    def start(self):
        connection = saved_connection()
        if isinstance(connection, dict) and all(connection.get(k) for k in ('user', 'app', 'channel', 'actor', 'team')):
            self.use(connection)

    def connect(self, body):
        if not self.node:
            raise SlackError('Clovy needs its local Node runtime for Slack live updates.')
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
    def _reap(process):
        if process is None:
            return
        if process.poll() is None:
            try:
                process.terminate()
            except OSError:
                return
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            try:
                process.kill()
                process.wait(timeout=2)
            except (OSError, subprocess.TimeoutExpired):
                pass

    def _on_worker_event(self, event):
        if not isinstance(event, dict):
            return
        with self.condition:
            if self.stopped or not self.connection:
                return
            if event.get('authError'):
                self.live = False
                self.publish({'live': False})
                return
            if event.get('workerExited'):
                # The watch died with the worker; start it again on a new one.
                self.live = False
                self.publish({'live': False})
                connection = self.connection
                threading.Thread(target=self._restart_worker_watch, args=(connection,), daemon=True).start()
                return
            if 'live' in event:
                self.live = bool(event['live'])
            self.publish(event)

    def _restart_worker_watch(self, connection):
        delay = self.retry_min
        while True:
            with self.condition:
                self.condition.wait_for(lambda: self.stopped or self.connection is not connection, timeout=delay)
                if self.stopped or self.connection is not connection:
                    return
            try:
                self.worker.call('slack.watchStart', {k: connection[k] for k in ('app', 'channel', 'team', 'actor')},
                                 timeout=10)
                return
            except Exception:
                delay = min(delay * 2, self.retry_max)

    def use(self, connection):
        with self.condition:
            previous, self.process = self.process, None
            self.connection = connection
            self.live = False
            self.events.clear()
            self.publish({'reset': True})
        self._reap(previous)
        if self.worker is not None and self.worker.available():
            def _start_in_worker():
                try:
                    self.worker.call(
                        'slack.watchStart',
                        {k: connection[k] for k in ('app', 'channel', 'team', 'actor')},
                        timeout=10,
                    )
                except Exception:
                    # Fall back to dedicated socket watch if unified worker fails to start.
                    if self.node:
                        self.watch(connection)
            threading.Thread(target=_start_in_worker, daemon=True).start()
            return
        if self.node:
            threading.Thread(target=self.watch, args=(connection,), daemon=True).start()

    def stop(self):
        with self.condition:
            self.stopped = True
            previous, self.process = self.process, None
            self.condition.notify_all()
        if self.worker is not None and self.worker.available():
            try:
                self.worker.call('slack.watchStop', {}, timeout=2)
            except Exception:
                pass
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
        delay = 2.0
        while True:
            with self.condition:
                if self.stopped or self.connection is not connection:
                    return
                try:
                    self.process = process = subprocess.Popen(
                        [self.node, str(SOCKET)], text=True, stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    )
                except OSError:
                    return
            auth_failed = False
            try:
                try:
                    with process.stdin:
                        process.stdin.write(json.dumps({k: connection[k] for k in ('app', 'channel', 'team', 'actor')}))
                except OSError:
                    pass
                for line in process.stdout:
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
                                delay = 2.0
                        self.publish(event)
            except OSError:
                pass
            finally:
                if process.stdout:
                    try:
                        process.stdout.close()
                    except OSError:
                        pass
                self._reap(process)
                with self.condition:
                    if self.process is process:
                        self.process = None
                        self.live = False
                        self.publish({'live': False})
                    stop_now = self.stopped or self.connection is not connection or auth_failed
            if stop_now:
                return
            with self.condition:
                self.condition.wait_for(lambda: self.stopped or self.connection is not connection, timeout=delay)
                if self.stopped or self.connection is not connection:
                    return
            delay = min(delay * 2, 60.0)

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
        self._add_latest_lines(config, threads)
        next_cursor = (result.get('response_metadata') or {}).get('next_cursor') or ''
        return {'threads': threads, 'next': next_cursor}

    def _latest_line(self, config, root, latest):
        result = slack_api(config['user'], 'conversations.replies', channel=config['channel'],
                           ts=root, oldest=latest, inclusive='true', limit=2)
        for message in result.get('messages') or []:
            if isinstance(message, dict) and message.get('ts') == latest:
                return row(message, config['actor'])
        return None

    def _add_latest_lines(self, config, threads, budget=4.0):
        """Give each thread its latest reply, so the list can show where it stands.

        Slack's history only carries the thread's first message, so this asks for
        the newest reply of each thread that changed. Answers are kept by root and
        reply, so a refresh only asks about threads with something new. A thread
        Slack does not answer for in time simply has no latest line yet."""
        wanted = [t for t in threads if t['lastReply'] != t['id']
                  and self.latest_lines.get(t['id'], (None,))[0] != t['lastReply']]
        if wanted:
            pool = ThreadPoolExecutor(max_workers=4)
            jobs = {pool.submit(self._latest_line, config, t['id'], t['lastReply']): t
                    for t in wanted}
            done, _ = wait(jobs, timeout=budget)
            pool.shutdown(wait=False, cancel_futures=True)
            for job in done:
                thread = jobs[job]
                try:
                    line = job.result()
                except SlackError:
                    continue
                if line is not None:
                    self.latest_lines[thread['id']] = (thread['lastReply'], line)
        for thread in threads:
            cached = self.latest_lines.get(thread['id'])
            if cached and cached[0] == thread['lastReply']:
                line = cached[1]
                names = line.get('attachmentNames') or []
                thread['preview'] = line['text'] or ', '.join(names)
                thread['previewSelf'] = line['self']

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
