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

from dot_matrix import RUNTIME, SUPPORT, write_private
from local_files import open_private_file


INSTALLED = (
    RUNTIME / 'grokbot/node_modules/.bin/grokbot'
    if (RUNTIME / 'grokbot/node_modules/.bin/grokbot').is_file()
    else SUPPORT / 'runtime/grokbot/node_modules/.bin/grokbot'
)
FEED = Path(__file__).with_name('grok_feed.mjs')
ATTACHMENT_SENDER = Path(__file__).with_name('grok_attachment.mjs')
PROFILE_EDITOR = Path(__file__).with_name('grok_profile.mjs')
VOICE_BRIDGE = Path(__file__).with_name('grok_voice.mjs')
READER = Path(__file__).with_name('grok_reader.mjs')
FILES = SUPPORT / 'grok' / 'files'
BOT_FILE = re.compile(r'/home/box/agent-data/agents/([^/]+)/(?:assets|attachments)/(?!\.\.?$)[^/]+')
VOICE_TOOLS = frozenset({'search_conversations'})
CACHE = SUPPORT / 'grok' / 'history-cache.json'
# Version 3 keeps calls, automation changes, notices, cards (open ones with what they ask),
# files with the bot's own path, and bot links.
CACHE_VERSION = 4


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
        path = bot_file(raw.get('file_path'))
        return {'kind': kind, 'file_name': clean_text(raw['file_name'], 255),
                **({'clientNonce': raw['clientNonce']} if clean_text(raw.get('clientNonce'), 200) else {}),
                **({'file_path': path} if path else {})}
    return None


def bot_file(value):
    path = value.removeprefix('file://') if isinstance(value, str) else ''
    return path if BOT_FILE.fullmatch(path) else ''


OWNER_CARDS = {
    'connector': lambda message: f"Connect {clean_text(message.get('connector'), 80) or 'an app'}",
    'scm-connect': lambda message: 'Connect a code host',
    'secret-request': lambda message: 'Add a secret',
    'user-form': lambda message: 'Fill in a secure form',
    'credential-request': lambda message: 'Use a saved login',
    'virtual-card-approval': lambda message: 'Approve a virtual card purchase',
    'cookie-origin-approval': lambda message: "Let it use your browser's logins",
    'meeting-join-consent': lambda message: 'Check in before it joins a meeting',
    'connector-grant': lambda message: 'Allow a connector for this turn',
    'appearance-picker': lambda message: 'Pick a look for it',
    'email-offer': lambda message: 'Take an email address of its own',
}


ANSWER_LIMIT = 4000


def widget_question(widget):
    """One question of a widget: its prompt, its choices, and how it may be answered."""
    options = [{'label': clean_text(option.get('label'), 200),
                'value': clean_text(option.get('value'), 1000) or clean_text(option.get('label'), 200)}
               for option in widget.get('options') or [] if isinstance(option, dict)]
    return {'prompt': clean_text(widget.get('prompt'), 1000) or 'Question',
            'options': [option for option in options if option['label']][:12],
            'multiSelect': widget.get('multiSelect') is True, 'allowCustom': widget.get('allowCustom') is True}


def cached_ask(card_type, message):
    """What an open card asks, and whether Clovy may answer it. Never its script."""
    message = message if isinstance(message, dict) else {}
    widget = message.get('widget')
    if card_type == 'widget' and isinstance(widget, dict):
        if widget.get('ruleChange'):
            return {'type': 'owner', 'text': 'It proposes a change to your approval rules'}
        ask = {'type': 'question', **widget_question(widget)}
        # A stepped widget asks several questions in turn and takes one answer for all of them.
        steps = [widget_question(step) for step in widget.get('steps') or [] if isinstance(step, dict)][:8]
        return {**ask, 'steps': steps} if steps else ask
    approval = message.get('approval')
    if card_type == 'auto-review-approval' and isinstance(approval, dict):
        copy = approval.get('summaryCopy') if isinstance(approval.get('summaryCopy'), dict) else {}
        if copy.get('kind') == 'phone_call':
            return {'type': 'owner', 'text': 'Place a phone call'}
        if approval.get('surface') == 'bot_share':
            return {'type': 'owner', 'text': 'Share this bot as a template'}
        title = (clean_text(approval.get('cardDescription'), 300) or clean_text(approval.get('summary'), 300)
                 or clean_text(approval.get('reason'), 300) or 'Approval needed')
        return {'type': 'approval', 'title': title, 'target': clean_text(approval.get('cardTarget'), 300)}
    ask = message.get('ask')
    if card_type == 'local-tool-permission' and isinstance(ask, dict):
        return {'type': 'approval', 'title': clean_text(ask.get('action'), 300) or 'Mac permission',
                'target': clean_text(ask.get('target'), 300)}
    describe = OWNER_CARDS.get(card_type)
    return {'type': 'owner', 'text': describe(message) if describe else 'It needs you in its app'}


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
        path = bot_file(reply.get('path') or reply.get('url'))
        return {**row, 'reply': {'type': 'attachment', 'fileName': clean_text(reply['fileName'], 255),
                                 **({'path': path} if path else {})}}
    if kind == 'card' and entry.get('open'):
        ask = entry['ask'] if isinstance(entry.get('ask'), dict) else cached_ask(entry.get('cardType'), entry.get('message'))
        return {**row, 'open': True, 'cardType': clean_text(entry.get('cardType'), 60), 'ask': ask}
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
        self.older_rows = {}
        self.profile_cache = {}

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
            # Signed out, every grokbot run falls back to the Grok Bot app's Keychain key and
            # can show a macOS prompt, so only check() (someone asking) runs it again.
            signed_out = self.checked_at and self.state[0] == 'Sign in'
            if not self.checking and not signed_out and (
                    force or not self.checked_at or time.monotonic() - self.checked_at > 90):
                self.checking = True
                threading.Thread(target=self.probe, daemon=True).start()
            return self.state

    def check(self):
        """Check the sign-in now, signed out or not: someone asked, or it just changed."""
        with self.lock:
            if not self.checking:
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

    def profile(self, route, change=None, *, cached=False):
        """Read a bot's name and avatar, or change them through Nuncio's gateway updateAgent."""
        if not self.node:
            raise GrokError('Editing bots is unavailable through this Grok connection.')
        with self.lock:
            agent = self.resolve(route)
            if cached and change is None:
                entry = self.profile_cache.get(agent)
                if entry and time.monotonic() - entry[0] < 120:
                    return dict(entry[1])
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
        payload = {'name': reply['name'], 'avatarShape': reply.get('avatarShape'),
                   'avatarColor': reply.get('avatarColor'), 'profile': reply['profile']}
        with self.lock:
            if agent in self.bots:
                self.bots[agent] = reply['name']
                self.publish(agent, {'profile': reply['profile']})
            self.profile_cache[agent] = (time.monotonic(), payload)
        return dict(payload)

    def read(self, request, *, timeout=60):
        """Run one read-only Grok read through grok_reader.mjs and return its raw output."""
        if not self.node:
            raise GrokError('This needs the signed-in Nuncio CLI and Node.js.')
        cli = str(Path(self.executable).resolve())
        try:
            result = subprocess.run([self.node, str(READER), cli], input=json.dumps(request).encode(),
                                    capture_output=True, timeout=timeout)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise GrokError('Grok did not answer in time. Try again.') from error
        if result.returncode != 0:
            raise GrokError(result.stderr.decode(errors='replace')[:300] or 'Grok could not be reached.')
        return result.stdout

    def known_row(self, agent, entry_id):
        rows = self.transcripts.get(agent, {}).get('rows', {}).values()
        return next((row for row in rows if row.get('entryId') == entry_id),
                    self.older_rows.get(agent, {}).get(entry_id))

    def older(self, route, before):
        """One page of the conversation before seq `before`, oldest first."""
        if not (isinstance(before, str) and before.isascii() and before.isdigit()):
            raise GrokError('Choose a point in the conversation to load before.')
        with self.lock:
            agent = self.resolve(route)
        try:
            page = json.loads(self.read({'action': 'history', 'agentId': agent, 'beforeSeq': before}))
            rows = [row for row in map(cached_entry, page['entries']) if row]
        except (ValueError, TypeError, KeyError) as error:
            raise GrokError('Grok sent older messages Clovy could not read.') from error
        with self.lock:
            kept = self.older_rows.setdefault(agent, {})
            for row in rows:
                kept[row['entryId']] = row
            while len(kept) > 2000:
                kept.pop(next(iter(kept)))
        return {'entries': rows, 'more': bool(page.get('more'))}

    def resolve_card(self, route, entry_id, action, value=None):
        """Answer, dismiss, approve or deny one open card, through the CLI's own checks."""
        with self.lock:
            agent = self.resolve(route)
            row = self.known_row(agent, entry_id)
        ask = (row or {}).get('ask') if (row or {}).get('open') else None
        if not ask:
            raise GrokError('That card is no longer waiting for you.')
        kind = ask['type']
        if kind == 'question' and action == 'answer' and isinstance(value, str) and value.strip():
            if len(value.strip()) > ANSWER_LIMIT:
                raise GrokError('That answer is too long. Shorten it and send it again.')
            arguments = ('answer', '--agent', agent, '--card', entry_id, '--', value.strip())
        elif kind == 'question' and action == 'dismiss':
            arguments = ('answer', '--agent', agent, '--card', entry_id, '--dismiss')
        elif kind == 'approval' and action in {'approve', 'always', 'deny'}:
            arguments = ('deny' if action == 'deny' else 'approve', '--agent', agent, '--card', entry_id, '--yes',
                         *(('--always',) if action == 'always' else ()))
        else:
            raise GrokError('Answer this one in Grok\'s app.')
        try:
            subprocess.run([str(self.executable), arguments[0], '--json', *arguments[1:]],
                           cwd=Path(self.executable).resolve().parent,
                           capture_output=True, text=True, timeout=30, check=True)
        except subprocess.CalledProcessError as error:
            raise GrokError('Grok did not take that answer. The card may have closed; check the chat.') from error
        except (subprocess.TimeoutExpired, OSError) as error:
            raise GrokError('Grok did not confirm the answer. Check the chat before trying again.') from error
        return {'ok': True}

    def open_file(self, route, entry_id, *, opener=subprocess.run):
        """Download a file the bot posted or received, then open it (or show it in Finder)."""
        with self.lock:
            agent = self.resolve(route)
            row = self.known_row(agent, entry_id) or {}
        reply, raw = row.get('reply') or {}, row.get('raw') or {}
        path, name = (reply.get('path'), reply.get('fileName')) if reply.get('path') else (
            raw.get('file_path'), raw.get('file_name'))
        match = BOT_FILE.fullmatch(path or '')
        if not (match and match.group(1) == agent and name):
            raise GrokError('Clovy cannot open this file. Open it in Grok\'s app.')
        data = self.read({'action': 'file', 'agentId': agent, 'path': path}, timeout=180)
        return open_private_file(FILES, f'{agent}/{entry_id}', name, data, opener=opener)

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
