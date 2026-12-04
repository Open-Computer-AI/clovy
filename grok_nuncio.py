"""Discover Grok bots and route each conversation by its Nuncio agent ID."""

import json
from pathlib import Path
import re
import shutil
import subprocess
import threading
import time
from urllib.parse import parse_qs, urlencode, urljoin, urlsplit
from uuid import uuid4

from dot_matrix import SUPPORT, write_private


INSTALLED = SUPPORT / 'runtime/grokbot/node_modules/.bin/grokbot'
FEED = Path(__file__).with_name('grok_feed.mjs')
ATTACHMENT_SENDER = Path(__file__).with_name('grok_attachment.mjs')
PROFILE_EDITOR = Path(__file__).with_name('grok_profile.mjs')
VOICE_BRIDGE = Path(__file__).with_name('grok_voice.mjs')
VOICE_TOOLS = frozenset({'search_conversations'})
CACHE = SUPPORT / 'grok' / 'history-cache.json'
# Version 2 keeps calls, automation changes, notices, closed cards, files and bot links.
CACHE_VERSION = 2


def clean_text(value, limit):
    return value.strip()[:limit] if isinstance(value, str) else ''


def agent_ref(value):
    if isinstance(value, dict) and clean_text(value.get('id'), 100) and clean_text(value.get('name'), 100):
        return {'id': clean_text(value['id'], 100), 'name': clean_text(value['name'], 100)}
    return None


def cached_raw(raw):
    """Keep only the shown fields of the rows grokbot-core leaves unparsed."""
    if not isinstance(raw, dict):
        return None
    kind = raw.get('kind')
    if kind == 'voice-call' and isinstance(raw.get('call'), dict):
        duration = raw['call'].get('durationMs')
        conversation = raw.get('conversation') if isinstance(raw.get('conversation'), dict) else {}
        turns = [{'speaker': turn['speaker'], 'text': clean_text(turn.get('text'), 2000)}
                 for turn in conversation.get('turns') or []
                 if isinstance(turn, dict) and turn.get('speaker') in {'user', 'assistant'}
                 and clean_text(turn.get('text'), 2000)]
        return {'kind': kind, 'call': {
            'durationMs': duration if isinstance(duration, (int, float)) and duration >= 0 else 0,
            'ending': clean_text(raw['call'].get('ending'), 40),
        }, 'conversation': {'turns': turns[:80]}}
    event = raw.get('event') if kind == 'event' else None
    if isinstance(event, dict) and event.get('type') == 'automation-changed' and clean_text(
            event.get('automationName'), 200):
        return {'kind': kind, 'event': {'type': 'automation-changed', 'action': clean_text(event.get('action'), 40),
                                        'automationName': clean_text(event['automationName'], 200)}}
    if kind == 'notice' and clean_text(raw.get('text'), 2000):
        return {'kind': kind, 'text': clean_text(raw['text'], 2000)}
    if kind == 'user-attachment' and clean_text(raw.get('file_name'), 255):
        return {'kind': kind, 'file_name': clean_text(raw['file_name'], 255),
                **({'clientNonce': raw['clientNonce']} if clean_text(raw.get('clientNonce'), 200) else {})}
    return None


def cached_card(card_type, message):
    """Keep the question or approval a closed card showed, never its script or request."""
    message = message if isinstance(message, dict) else {}
    widget = message.get('widget')
    if card_type == 'widget' and isinstance(widget, dict) and clean_text(widget.get('prompt'), 1000):
        options = [clean_text(option.get('label'), 200) for option in widget.get('options') or []
                   if isinstance(option, dict)]
        return {'type': card_type, 'widget': {'prompt': clean_text(widget['prompt'], 1000),
                                              'options': [{'label': label} for label in options if label][:12]}}
    approval = message.get('approval')
    if card_type == 'auto-review-approval' and isinstance(approval, dict):
        title = clean_text(approval.get('cardDescription'), 300) or clean_text(approval.get('summary'), 300)
        if title:
            return {'type': card_type, 'approval': {'cardDescription': title,
                                                    'cardTarget': clean_text(approval.get('cardTarget'), 300),
                                                    'status': clean_text(approval.get('status'), 40)}}
    return None


def cached_entry(entry, attachment_name=None):
    """Reduce a transcript row to what Clovy shows. Applying it twice changes nothing."""
    kind = entry['kind']
    row = {key: entry[key] for key in ('seq', 'entryId', 'kind', 'timestampMs') if key in entry}
    attachment_name = attachment_name or entry.get('attachmentName')
    if kind in {'user-message', 'assistant-message'} and entry.get('content', '').strip():
        agents = {key: agent_ref(entry.get(key)) for key in ('fromAgent', 'toAgent')}
        return {**row, 'content': entry['content'], **{key: value for key, value in agents.items() if value},
                **({'clientNonce': entry['clientNonce']} if entry.get('clientNonce') else {}),
                **({'attachmentName': attachment_name} if attachment_name else {})}
    reply = entry.get('reply') if isinstance(entry.get('reply'), dict) else {}
    if kind == 'reply' and reply.get('content', '').strip():
        return {**row, 'reply': {'content': reply['content']}}
    if kind == 'reply' and reply.get('type') == 'attachment' and clean_text(reply.get('fileName'), 255):
        return {**row, 'reply': {'type': 'attachment', 'fileName': clean_text(reply['fileName'], 255)}}
    if kind == 'card' and entry.get('open'):
        return {**row, 'open': True}
    card = cached_card(entry.get('cardType'), entry.get('message')) if kind == 'card' else None
    if card:
        return {**row, 'cardType': card['type'], 'message': card}
    raw = cached_raw(entry.get('raw')) if kind == 'unknown' else None
    return {**row, 'raw': raw} if raw else None


class GrokError(Exception):
    """A Grok failure with UI-safe text."""


class Nuncio:
    def __init__(self, executable, selector=None, cache_path=CACHE):
        self.executable = executable
        self.selector = selector or 'Grok Bot'
        self.agent = None
        self.bots = {}
        self.lock = threading.Lock()
        self.changed = threading.Condition(self.lock)
        self.checking = False
        self.checked_at = 0
        self.state = ('Checking', 'Checking the local Nuncio sign-in.', False)
        self.node = shutil.which('node') if Path(executable).is_file() else None
        self.process = None
        self.feed_key = None
        self.stopped = threading.Event()
        self.revision = 0
        self.feed = {}
        self.updated = {}
        self.reset_revision = 0
        self.cache_path = cache_path
        self.transcripts = {}
        self.attachment_sends = {}

    def restore_transcripts(self, bots):
        try:
            saved = json.loads(self.cache_path.read_text())
            if saved['version'] != CACHE_VERSION:
                return
            for agent, transcript in saved['transcripts'].items():
                if agent in bots and agent not in self.transcripts:
                    cursor = transcript['cursor']
                    if all(isinstance(cursor[key], str) and cursor[key].isascii() and cursor[key].isdigit()
                           for key in ('generation', 'afterUpdatedSeq')):
                        rows = {str(int(row['seq'])): row for row in transcript['entries']}
                        self.transcripts[agent] = {'cursor': cursor, 'rows': rows}
        except (OSError, ValueError, TypeError, KeyError, AttributeError):
            pass  # The provider can rebuild a missing or unreadable cache.

    def save_transcript(self, agent, cursor, entries, *, replace=False):
        previous = self.transcripts.get(agent)
        rows = {}
        if previous and not replace and previous['cursor']['generation'] == cursor['generation']:
            rows = previous['rows'].copy()
        for entry in entries:
            seq = entry['seq']
            nonce = entry.get('clientNonce')
            attachment_name = self.attachment_sends.pop((agent, nonce), None)
            row = cached_entry(entry, attachment_name or rows.get(seq, {}).get('attachmentName'))
            if row is None:
                rows.pop(seq, None)
            else:
                rows[seq] = row
        transcript = {'cursor': cursor, 'rows': rows}
        if previous != transcript:
            self.transcripts[agent] = transcript
            try:
                self.cache_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                write_private(self.cache_path, {'version': CACHE_VERSION, 'transcripts': {
                    bot: {'cursor': saved['cursor'], 'entries': self.ordered_entries(saved)}
                    for bot, saved in self.transcripts.items()
                }}, compact=True)
            except OSError:
                pass  # Keep the conversation available from memory.
        self.publish(agent, {'entries': self.ordered_entries(transcript)})

    @staticmethod
    def ordered_entries(transcript):
        rows = transcript['rows']
        return [rows[seq] for seq in sorted(rows, key=int)]

    def call(self, command, *arguments):
        try:
            result = subprocess.run(
                [str(self.executable), command, '--json', *arguments],
                cwd=Path(self.executable).resolve().parent,
                capture_output=True, text=True, timeout=20, check=True,
            )
            return json.loads(result.stdout)
        except subprocess.CalledProcessError as error:
            detail = (error.stderr or '').casefold()
            if any(indicator in detail for indicator in ('grokbot login', 'unauthenticated', 'unauthorized')):
                raise GrokError('Sign in to Nuncio to reconnect Grok Bot.') from error
            if command == 'send':
                raise GrokError('Nuncio did not confirm the send. Check Grok Bot before retrying.') from error
            raise GrokError('Nuncio could not reach your Grok Bot account.') from error
        except (subprocess.TimeoutExpired, OSError, ValueError) as error:
            if command == 'send':
                raise GrokError('Nuncio did not confirm the send. Check Grok Bot before retrying.') from error
            raise GrokError('Nuncio did not return a transcript. Check the connection and try again.') from error

    def probe(self):
        bots = {}
        try:
            agents = self.call('agents')['agents']
            bots = {row['agentId']: row['name'] for row in agents if row.get('kind') == 'agent'}
            matches = [identifier for identifier, name in bots.items() if self.selector in (identifier, name)]
            if len(matches) != 1:
                agent = None
                state = ('Choose Grok Bot', 'Select an exact bot name or ID for Nuncio.', False)
            else:
                agent = matches[0]
                state = ('Connected', 'Using your existing local Nuncio sign-in.', True)
        except (GrokError, ValueError, KeyError, TypeError) as error:
            agent = None
            detail = str(error) if isinstance(error, GrokError) else 'Nuncio could not identify the Grok Bot.'
            state = ('Sign in' if detail.startswith('Sign in') else 'Connection unavailable', detail, False)
        with self.lock:
            if self.stopped.is_set():
                return
            changed = agent != self.agent or set(bots) != set(self.bots)
            self.agent = agent
            self.bots = bots
            if changed:
                self.reset_feed()
                self.transcripts = {bot: history for bot, history in self.transcripts.items() if bot in bots}
                if bots:
                    self.restore_transcripts(bots)
                    for bot, transcript in self.transcripts.items():
                        self.publish(bot, {'entries': self.ordered_entries(transcript)})
                if self.node and bots:
                    self.feed_key = object()
                    threading.Thread(target=self.watch, args=(tuple(bots), self.feed_key), daemon=True).start()
            self.state = state
            self.checked_at = time.monotonic()
            self.checking = False

    def connection(self, force=False):
        with self.lock:
            if not self.checking and (force or not self.checked_at or time.monotonic() - self.checked_at > 90):
                self.checking = True
                threading.Thread(target=self.probe, daemon=True).start()
            return self.state

    def route(self, agent):
        return 'grok' if agent == self.agent else f'grok-{agent}'

    def roster(self):
        with self.lock:
            return [{'id': self.route(agent), 'name': name or 'Grok Bot'} for agent, name in self.bots.items()]

    def resolve(self, route):
        agent = self.agent if route == 'grok' else route.removeprefix('grok-')
        if agent not in self.bots:
            raise GrokError(self.state[1] if route == 'grok' else 'This bot is no longer available in Nuncio.')
        return agent

    def publish(self, agent, update):
        current = self.feed.setdefault(agent, {})
        if any(current.get(name) != value for name, value in update.items()):
            current.update(update)
            self.revision += 1
            self.updated[agent] = self.revision
            self.changed.notify_all()

    def reset_feed(self):
        self.feed_key = None
        if self.process and self.process.poll() is None:
            self.process.terminate()
        self.process = None
        self.feed = {}
        self.updated = {}
        self.revision += 1
        self.reset_revision = self.revision
        self.changed.notify_all()

    def stop(self):
        self.stopped.set()
        with self.lock:
            self.reset_feed()

    def watch(self, agents, key):
        delay = 2
        cli = str(Path(self.executable).resolve())
        while not self.stopped.is_set():
            with self.lock:
                if key is not self.feed_key:
                    return
                try:
                    process = subprocess.Popen(
                        [self.node, str(FEED), cli, *agents], text=True,
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    )
                except OSError:
                    return  # The normal transcript poll remains available.
                self.process = process
                cursors = {agent: self.transcripts[agent]['cursor'] for agent in agents if agent in self.transcripts}
            try:
                with process.stdin:
                    process.stdin.write(json.dumps(cursors))
                with process.stdout:
                    for line in process.stdout:
                        update = json.loads(line)
                        agent = update.pop('agentId', None)
                        with self.lock:
                            if key is not self.feed_key:
                                return
                            if agent in self.bots:
                                transcript = update.pop('transcript', None)
                                if transcript:
                                    self.save_transcript(agent, **transcript)
                                else:
                                    self.publish(agent, update)
                        if update.get('streaming'):
                            delay = 2
            except (OSError, ValueError):
                pass
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                with self.lock:
                    if key is self.feed_key:
                        self.process = None
                        for agent in agents:
                            self.publish(agent, {'streaming': False, 'activity': None})
            self.stopped.wait(delay)
            delay = min(delay * 2, 30)

    def updates(self, after, timeout=20):
        with self.changed:
            changed = self.changed.wait_for(lambda: self.revision != after or self.stopped.is_set(), timeout)
            result = {'revision': self.revision}
            if changed:
                result['reset'] = after < self.reset_revision
                result['bots'] = {self.route(agent): dict(value) for agent, value in self.feed.items()
                                  if self.updated.get(agent, 0) > after}
            return result

    def live_entries(self, route='grok'):
        with self.lock:
            return self.feed.get(self.resolve(route), {}).get('entries')

    def send_attachment(self, route, text, attachment):
        if not self.node:
            raise GrokError('File uploads are unavailable through this Grok connection.')
        name, _, data = attachment
        nonce = str(uuid4())
        with self.lock:
            agent = self.resolve(route)
            if len(self.attachment_sends) >= 100:
                self.attachment_sends.pop(next(iter(self.attachment_sends)))
            self.attachment_sends[agent, nonce] = name
        meta = json.dumps({'agentId': agent, 'messageId': nonce, 'name': name, 'text': text}).encode()
        cli = str(Path(self.executable).resolve())
        try:
            result = subprocess.run(
                [self.node, str(ATTACHMENT_SENDER), cli],
                input=meta + b'\n' + data, capture_output=True, timeout=90,
            )
            receipt = json.loads(result.stdout)
        except (OSError, ValueError) as error:
            raise GrokError('Grok did not confirm the attachment send. Check the chat before retrying.') from error
        except subprocess.TimeoutExpired as error:
            raise GrokError('Grok timed out. Check the chat before retrying the attachment.') from error
        if result.returncode != 0:
            raise GrokError(receipt.get('error', 'Grok did not confirm the attachment send.'))
        return {**receipt, 'sentMessageId': nonce}

    def profile(self, route, change=None):
        """Read a bot's name and avatar, or change them through Nuncio's gateway updateAgent."""
        if not self.node:
            raise GrokError('Editing bots is unavailable through this Grok connection.')
        with self.lock:
            agent = self.resolve(route)
        edit = {}
        if change is not None:
            edit = {key: change[key] for key in ('name', 'avatarShape', 'avatarColor')
                    if isinstance(change, dict) and change.get(key) is not None}
            if not edit or not all(isinstance(value, str) for value in edit.values()):
                raise GrokError('Send a name or an avatar.')
        cli = str(Path(self.executable).resolve())
        try:
            result = subprocess.run(
                [self.node, str(PROFILE_EDITOR), cli],
                input=json.dumps({'agentId': agent, **edit}).encode(), capture_output=True, timeout=45,
            )
            reply = json.loads(result.stdout)
        except (OSError, ValueError, subprocess.TimeoutExpired) as error:
            raise GrokError('Grok did not answer. Try again in a moment.') from error
        if result.returncode != 0 or not isinstance(reply, dict) or not isinstance(reply.get('name'), str):
            raise GrokError(reply.get('error') if isinstance(reply, dict) and isinstance(reply.get('error'), str)
                            else 'Grok could not update this bot.')
        with self.lock:
            if agent in self.bots:
                self.bots[agent] = reply['name']
                self.publish(agent, {'profile': reply['profile']})
        return {'name': reply['name'], 'avatarShape': reply.get('avatarShape'),
                'avatarColor': reply.get('avatarColor'), 'profile': reply['profile']}

    def voice_request(self, payload):
        """Call Nuncio's signed-in Grok transport for one voice operation."""
        if not self.node:
            raise GrokError('Grok voice needs the signed-in Nuncio CLI and Node.js.')
        cli = str(Path(self.executable).resolve())
        try:
            result = subprocess.run(
                [self.node, str(VOICE_BRIDGE), cli], input=json.dumps(payload).encode(),
                capture_output=True, timeout=45,
            )
            reply = json.loads(result.stdout)
        except (OSError, ValueError, subprocess.TimeoutExpired) as error:
            raise GrokError('Nuncio could not start Grok voice. Check its sign-in and try again.') from error
        if result.returncode or not isinstance(reply, dict):
            detail = reply.get('error') if isinstance(reply, dict) else None
            raise GrokError(detail if isinstance(detail, str) else 'Grok voice could not reach the selected bot.')
        return reply

    def voice_session(self, route):
        """Prepare a same-bot voice session and its short-lived browser credential."""
        with self.lock:
            agent = self.resolve(route)
            name = self.bots[agent]
        result = self.voice_request({
            'action': 'start', 'agentId': agent, 'agentName': name, 'spokenLanguage': 'en',
        })
        if not isinstance(result.get('credential'), dict) or not isinstance(result.get('session'), dict):
            raise GrokError('Grok did not return a complete voice session.')
        return {'agentId': agent, 'agentName': name, **result}

    def voice_tool(self, agent, call_id, name, tool_input):
        """Run one voice tool through Nuncio, pinned to the resolved agent."""
        if name not in VOICE_TOOLS:
            raise GrokError('This Grok voice tool is not supported in Clovy yet.')
        with self.lock:
            if agent not in self.bots:
                raise GrokError('This bot is no longer available in Nuncio.')
        result = self.voice_request({
            'action': 'tool', 'agentId': agent, 'callId': call_id, 'name': name, 'input': tool_input,
            'line': {
                'theyJustTalked': True, 'newsOwed': False, 'receiptOwed': False,
                'alreadySpokeThisTurn': False,
            },
        })
        if not isinstance(result, dict):
            raise GrokError('Grok returned an invalid voice tool result.')
        raw_kind = result.get('kind')
        kinds = {
            1: 'served', 2: 'unknown_tool', 3: 'invalid_input',
            'VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_SERVED': 'served',
            'VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_UNKNOWN_TOOL': 'unknown_tool',
            'VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_INVALID_INPUT': 'invalid_input',
        }
        kind = (raw_kind if isinstance(raw_kind, str)
                and raw_kind in {'served', 'unknown_tool', 'invalid_input'}
                else kinds.get(raw_kind) if type(raw_kind) in {int, str} else None)
        output = result.get('output') if kind == 'served' else {'ok': False, 'error': 'Voice search failed.'}
        if output is None:
            raise GrokError('Grok returned an empty voice tool result.')
        try:
            size = len(json.dumps(output, ensure_ascii=False).encode())
        except (TypeError, ValueError) as error:
            raise GrokError('Grok returned an invalid voice tool result.') from error
        if size > 65000:
            raise GrokError('Grok returned an oversized voice tool result.')
        return {'output': output}

    def run(self, command, *arguments, route='grok'):
        with self.lock:
            agent = self.resolve(route)
        return self.call(command, '--agent', agent, *arguments)

    def computer(self):
        with self.lock:
            self.resolve('grok')
        result = self.call('vnc', '--window', '1', '--print-url')
        try:
            viewer = urlsplit(result['url'])
            params = parse_qs(viewer.query)
            token = params['network_token'][0]
            path = params['path'][0]
            socket = urlsplit(urljoin(viewer.geturl(), path))
            if (viewer.scheme != 'https' or viewer.port not in (None, 443)
                    or viewer.username is not None
                    or not re.fullmatch(r'(?:[a-z0-9-]+\.)+cursorvm\.com', viewer.hostname or '')
                    or not viewer.path.endswith('/vnc.html')
                    or (socket.scheme, socket.netloc) != (viewer.scheme, viewer.netloc)):
                raise ValueError
        except (KeyError, IndexError, TypeError, ValueError):
            raise GrokError('Nuncio did not return a Grok computer viewer.') from None
        return viewer._replace(query=urlencode({
            'network_token': token, 'path': path, 'autoconnect': 'true',
            'view_only': 'true', 'shared': 'true', 'resize': 'scale',
        }), fragment='').geturl()
