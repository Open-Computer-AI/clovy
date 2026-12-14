"""Discover Grok bots and route each conversation by its Nuncio agent ID."""

import base64
import json
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import threading
import time
from urllib.parse import parse_qs, urlencode, urljoin, urlsplit
from uuid import uuid4

from bridge_core import NodeBridgeError
from bridge_core import RUNTIME, SUPPORT, write_private_json as write_private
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
ACCOUNTS_FILE = SUPPORT / 'grok' / 'accounts.json'
BOT_FILE = re.compile(r'/home/box/agent-data/agents/([^/]+)/(?:assets|attachments)/(?!\.\.?$)[^/]+')
VOICE_TOOLS = frozenset({'search_conversations'})
CACHE = SUPPORT / 'grok' / 'history-cache.json'
# Version 3 keeps calls, automation changes, notices, cards (open ones with what they ask),
# files with the bot's own path, and bot links.
CACHE_VERSION = 4
# How many older pages a service without its own feed reads to find a card or file.
ROW_SEARCH_PAGES = 40
BOT_KINDS = ('agent', 'GROK_BOT_AGENT_KIND_AGENT')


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
        existing = entry.get('ask')
        ask = existing if isinstance(existing, dict) and isinstance(existing.get('type'), str) else cached_ask(entry.get('cardType'), entry.get('message'))
        return {**row, 'open': True, 'cardType': clean_text(entry.get('cardType'), 60), 'ask': ask}
    card = cached_card(entry.get('cardType'), entry.get('message')) if kind == 'card' else None
    if card:
        return {**row, 'cardType': card['type'], 'message': card}
    raw = cached_raw(entry.get('raw')) if kind == 'unknown' else None
    return {**row, 'raw': raw} if raw else None


class GrokError(Exception):
    """A Grok failure with UI-safe text."""


EXTRA_ACCOUNT_ONLY = "Clovy can't do this for a bot on another Grok account yet. Open this in Grok for that account."
_ALL_ACCOUNTS = object()  # a feed 'closed' for every account (the worker died)


class Nuncio:
    def __init__(self, executable, selector=None, cache_path=CACHE, *, worker=None, on_change=None,
                 accounts_path=ACCOUNTS_FILE, feed=True):
        self.executable = executable
        # False when Clovy's core runs the Grok feed (--no-grok-feed): this service then
        # neither watches nor writes the history cache, and reads rows it lacks from the
        # cache the core writes, or from Grok.
        self.feed_enabled = feed
        self.selector = selector or 'Grok Bot'
        self.worker = worker
        self.on_change = on_change
        self.accounts_path = Path(accounts_path)
        self.agent = None
        self.bots = {}
        self.bot_accounts = {}
        self.extra_accounts = self._load_extra_accounts()
        self.account_states = {}
        self._extra_login = {'state': 'idle', 'canReopen': False}
        self._extra_login_url = None
        self.lock = threading.Lock()
        self.cache_lock = threading.Lock()
        self.changed = threading.Condition(self.lock)
        self.checking = False
        self.checked_at = 0
        self.state = ('Checking', 'Checking the local Nuncio sign-in.', False)
        self.node = shutil.which('node') if Path(executable).is_file() else None
        self.process = None
        self.feed_key = None
        self._worker_feed_key = None
        self._worker_feed_closed = threading.Event()
        self._feed_closed_lock = threading.Lock()
        self._feed_closed_accounts = set()
        # Feed restarts back off from feed_retry_min to feed_retry_max seconds;
        # a feed that stayed up for feed_healthy_after seconds starts over.
        self.feed_retry_min = 2.0
        self.feed_retry_max = 30.0
        self.feed_healthy_after = 60.0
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
        if self.worker is not None:
            self.worker.on_stream('grok', self._on_worker_feed)
            self.worker.on_stream('grok-login', self._on_worker_login)

    def _load_extra_accounts(self):
        try:
            raw = json.loads(self.accounts_path.read_text())
        except (OSError, ValueError):
            return []
        if not isinstance(raw, list):
            return []
        cleaned = []
        for item in raw:
            if not isinstance(item, dict):
                continue
            acct_id = item.get('id')
            label = item.get('label')
            if isinstance(acct_id, str) and re.fullmatch(r'acct-[a-f0-9]{12}', acct_id):
                cleaned.append({'id': acct_id, 'label': label if isinstance(label, str) and label else f'Account {len(cleaned) + 2}'})
        return cleaned

    def _save_extra_accounts(self):
        try:
            self.accounts_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            write_private(self.accounts_path, self.extra_accounts)
        except OSError:
            pass

    def _on_worker_login(self, event):
        if not isinstance(event, dict):
            return
        acct_id = event.get('accountId')
        state = event.get('state')
        linked = False
        with self.lock:
            if self._extra_login.get('accountId') != acct_id:
                return
            if state == 'pending':
                url = event.get('url')
                if isinstance(url, str) and url.startswith('https://'):
                    self._extra_login_url = url
                self._extra_login = {
                    'state': 'pending', 'accountId': acct_id,
                    'canReopen': bool(self._extra_login_url),
                }
            elif state == 'linked':
                if not any(item['id'] == acct_id for item in self.extra_accounts):
                    self.extra_accounts.append({
                        'id': acct_id,
                        'label': f'Account {len(self.extra_accounts) + 2}',
                    })
                    self._save_extra_accounts()
                self._extra_login_url = None
                self._extra_login = {'state': 'linked', 'accountId': acct_id, 'canReopen': False}
                linked = True
            elif state == 'failed':
                self._extra_login_url = None
                self._extra_login = {
                    'state': 'failed', 'accountId': acct_id, 'canReopen': False,
                    'detail': str(event.get('detail') or 'Grok sign-in did not finish. Try again.'),
                }
        if linked:
            self.check()
            if callable(self.on_change):
                try:
                    self.on_change('grok')
                except Exception:
                    pass

    def add_account_start(self):
        if self.worker is None or not self.worker.available():
            raise GrokError('Adding another Grok account needs the local Node bridge worker.')
        acct_id = 'acct-' + secrets.token_hex(6)
        cli = str(Path(self.executable).resolve())
        with self.lock:
            self._extra_login_url = None
            self._extra_login = {'state': 'pending', 'accountId': acct_id, 'canReopen': False}
        try:
            started = self.worker.call('grok.accountLoginStart', {'cli': cli, 'accountId': acct_id}, timeout=15)
        except NodeBridgeError as error:
            with self.lock:
                self._extra_login = {'state': 'failed', 'detail': str(error), 'canReopen': False}
            raise GrokError(str(error) or 'Could not start Grok sign-in.') from error
        with self.lock:
            url = started.get('url') if isinstance(started, dict) else None
            if isinstance(url, str) and url.startswith('https://'):
                self._extra_login_url = url
            if self._extra_login.get('accountId') == acct_id and self._extra_login.get('state') == 'pending':
                self._extra_login['canReopen'] = bool(self._extra_login_url)
            return dict(self._extra_login)

    def add_account_status(self):
        with self.lock:
            return dict(self._extra_login)

    def add_account_open(self):
        with self.lock:
            url = self._extra_login_url
            state = dict(self._extra_login)
        if url:
            opener = '/usr/bin/open' if sys.platform == 'darwin' else 'xdg-open'
            try:
                subprocess.run([opener, url], check=False, timeout=10)
            except OSError:
                pass
        return state

    def add_account_cancel(self):
        with self.lock:
            acct_id = self._extra_login.get('accountId')
            self._extra_login_url = None
            self._extra_login = {'state': 'idle', 'canReopen': False}
        if acct_id and self.worker is not None and self.worker.available():
            try:
                self.worker.call('grok.accountLoginCancel', {'accountId': acct_id}, timeout=5)
            except Exception:
                pass
        return {'state': 'idle', 'canReopen': False}

    def remove_account(self, account_id):
        with self.lock:
            before = len(self.extra_accounts)
            self.extra_accounts = [item for item in self.extra_accounts if item['id'] != account_id]
            if len(self.extra_accounts) == before:
                raise GrokError('That Grok account is not linked.')
            self._save_extra_accounts()
            self.account_states.pop(account_id, None)
        if self.worker is not None and self.worker.available():
            try:
                self.worker.call('grok.accountSignOut', {'accountId': account_id}, timeout=10)
            except Exception:
                pass
        self.check()
        return {'removed': True, 'id': account_id}

    def accounts_summary(self):
        with self.lock:
            rows = []
            default_bots = sum(1 for a in self.bot_accounts.values() if a == 'default')
            if self.account_states.get('default', {}).get('ready') or default_bots > 0:
                rows.append({
                    'id': 'default',
                    'label': 'Primary Grok account',
                    'ready': True,
                    'botsCount': default_bots,
                    'canRemove': False,
                })
            for item in self.extra_accounts:
                acct_id = item['id']
                st = self.account_states.get(acct_id, {})
                rows.append({
                    'id': acct_id,
                    'label': item['label'],
                    'ready': bool(st.get('ready')),
                    'botsCount': sum(1 for a in self.bot_accounts.values() if a == acct_id),
                    'canRemove': True,
                })
            return rows

    def restore_transcripts(self, bots):
        try:
            saved = json.loads(self.cache_path.read_text())
            if saved['version'] != CACHE_VERSION:
                return
            for agent, transcript in saved['transcripts'].items():
                if agent in bots and agent not in self.transcripts:
                    cursor = transcript['cursor']
                    if isinstance(cursor, dict) and all(isinstance(cursor.get(key), str) and cursor[key].isascii() and cursor[key].isdigit()
                           for key in ('generation', 'afterUpdatedSeq')):
                        cursor = {**cursor, 'agentId': agent}
                        rows = {str(int(row['seq'])): row for row in transcript['entries'] if isinstance(row, dict) and 'seq' in row}
                        self.transcripts[agent] = {'cursor': cursor, 'rows': rows}
        except (OSError, ValueError, TypeError, KeyError, AttributeError):
            pass  # The provider can rebuild a missing or unreadable cache.

    def _write_cache_snapshot(self, snapshot):
        if snapshot is None:
            return
        with self.cache_lock:
            try:
                self.cache_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                write_private(self.cache_path, snapshot, compact=True)
            except OSError:
                pass  # Keep the conversation available from memory.

    def save_transcript(self, agent, cursor, entries, *, replace=False, defer_write=False):
        previous = self.transcripts.get(agent)
        if not isinstance(cursor, dict) or 'generation' not in cursor:
            return None
        cursor = {**cursor, 'agentId': agent}
        rows = {}
        if previous and not replace and previous['cursor']['generation'] == cursor['generation']:
            rows = previous['rows'].copy()
        for entry in entries or ():
            if not isinstance(entry, dict) or 'seq' not in entry or 'kind' not in entry:
                continue
            try:
                seq = str(int(entry['seq']))
            except (TypeError, ValueError):
                continue
            nonce = entry.get('clientNonce')
            attachment_name = self.attachment_sends.pop((agent, nonce), None)
            row = cached_entry(entry, attachment_name or rows.get(seq, {}).get('attachmentName'))
            if row is None:
                rows.pop(seq, None)
            else:
                rows[seq] = row
        transcript = {'cursor': cursor, 'rows': rows}
        snapshot = None
        if previous != transcript:
            self.transcripts[agent] = transcript
            snapshot = {'version': CACHE_VERSION, 'transcripts': {
                bot: {'cursor': saved['cursor'], 'entries': self.ordered_entries(saved)}
                for bot, saved in self.transcripts.items()
            }}
            if not defer_write:
                self._write_cache_snapshot(snapshot)
        self.publish(agent, {'entries': self.ordered_entries(transcript)})
        return snapshot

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
        bot_accounts = {}
        account_states = {}
        agent = None
        state = ('Connection unavailable', 'Nuncio could not identify the Grok Bot.', False)
        previous_process = None
        try:
            primary_error = None
            try:
                raw = self.call('agents')
                agents = raw['agents'] if isinstance(raw, dict) and isinstance(raw.get('agents'), list) else None
                if agents is None:
                    raise ValueError('Invalid agents payload')
                primary_bots = {row['agentId']: row['name'] for row in agents
                                if isinstance(row, dict) and row.get('kind') == 'agent' and row.get('agentId')}
                for aid, name in primary_bots.items():
                    bots[aid] = name
                    bot_accounts[aid] = 'default'
                account_states['default'] = {'ready': True, 'botsCount': len(primary_bots)}
            except (GrokError, ValueError, KeyError, TypeError, AttributeError) as error:
                primary_error = error
                account_states['default'] = {'ready': False, 'botsCount': 0}

            with self.lock:
                extras = list(self.extra_accounts)
            if extras and self.worker is not None and self.worker.available():
                cli = str(Path(self.executable).resolve())
                for item in extras:
                    acct_id = item['id']
                    try:
                        extra_raw = self.worker.call('grok.listAgents', {'cli': cli, 'accountId': acct_id}, timeout=15)
                        extra_agents = extra_raw.get('agents') if isinstance(extra_raw, dict) and isinstance(extra_raw.get('agents'), list) else []
                        count = 0
                        for row in extra_agents:
                            # The worker sends the backend's rows, whose kind is the wire enum;
                            # the CLI's parsed rows say 'agent'.
                            if isinstance(row, dict) and row.get('kind') in BOT_KINDS and row.get('agentId'):
                                aid = row['agentId']
                                if aid not in bots:
                                    bots[aid] = row.get('name') or 'Grok Bot'
                                    bot_accounts[aid] = acct_id
                                    count += 1
                        account_states[acct_id] = {'ready': True, 'botsCount': count}
                    except Exception:
                        account_states[acct_id] = {'ready': False, 'botsCount': 0}

            if bots:
                matches = [identifier for identifier, name in bots.items() if self.selector in (identifier, name)]
                if len(matches) == 1:
                    agent = matches[0]
                    state = ('Connected', 'Using your existing local Nuncio sign-in.', True)
                elif primary_error is not None:
                    # Only secondary accounts connected; pick first available bot as primary route.
                    agent = next(iter(bots))
                    state = ('Connected', 'Using your connected Grok account.', True)
                else:
                    agent = None
                    state = ('Choose Grok Bot', 'Select an exact bot name or ID for Nuncio.', False)
            elif primary_error is not None:
                agent = None
                detail = str(primary_error) if isinstance(primary_error, GrokError) else 'Nuncio could not identify the Grok Bot.'
                state = ('Sign in' if detail.startswith('Sign in') else 'Connection unavailable', detail, False)
            else:
                agent = None
                state = ('Choose Grok Bot', 'Select an exact bot name or ID for Nuncio.', False)

            with self.lock:
                if self.stopped.is_set():
                    return
                changed = agent != self.agent or set(bots) != set(self.bots) or bot_accounts != self.bot_accounts
                self.agent = agent
                self.bots = bots
                self.bot_accounts = bot_accounts
                self.account_states = account_states
                if changed:
                    previous_process = self.reset_feed()
                    self.transcripts = {bot: history for bot, history in self.transcripts.items() if bot in bots}
                    if bots:
                        self.restore_transcripts(bots)
                        for bot, transcript in self.transcripts.items():
                            self.publish(bot, {'entries': self.ordered_entries(transcript)})
                    if self.node and bots and self.feed_enabled:
                        self.feed_key = object()
                        threading.Thread(target=self.watch, args=(tuple(bots), self.feed_key), daemon=True).start()
                self.state = state
                self.checked_at = time.monotonic()
        finally:
            self._reap_process(previous_process)
            with self.lock:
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

    def main_account_only(self, agent):
        """Refuse to act for a bot on an extra Grok account through tools that
        only know the main account's sign-in, instead of acting as the wrong account."""
        with self.lock:
            account = self.bot_accounts.get(agent, 'default')
        if account != 'default':
            raise GrokError(EXTRA_ACCOUNT_ONLY)

    def publish(self, agent, update):
        current = self.feed.setdefault(agent, {})
        if any(current.get(name) != value for name, value in update.items()):
            current.update(update)
            self.revision += 1
            self.updated[agent] = self.revision
            self.changed.notify_all()
            if callable(self.on_change):
                try:
                    self.on_change(self.route(agent))
                except Exception:
                    pass

    @staticmethod
    def _reap_process(process):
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

    def _on_worker_feed(self, update):
        if not isinstance(update, dict):
            return
        if update.get('closed') or update.get('workerExited'):
            account = _ALL_ACCOUNTS if update.get('workerExited') else (update.get('accountId') or 'default')
            with self._feed_closed_lock:
                self._feed_closed_accounts.add(account)
            self._worker_feed_closed.set()
            return
        update = dict(update)
        agent = update.pop('agentId', None)
        snapshot = None
        with self.lock:
            if self._worker_feed_key is None or self._worker_feed_key is not self.feed_key:
                return
            if agent in self.bots:
                transcript = update.pop('transcript', None)
                if isinstance(transcript, dict) and 'cursor' in transcript and 'entries' in transcript:
                    snapshot = self.save_transcript(agent, **transcript, defer_write=True)
                else:
                    self.publish(agent, update)
        if snapshot is not None:
            self._write_cache_snapshot(snapshot)

    def reset_feed(self):
        self.feed_key = None
        self._worker_feed_key = None
        self._worker_feed_closed.set()
        process, self.process = self.process, None
        if process and process.poll() is None:
            try:
                process.terminate()
            except OSError:
                pass
        self.feed = {}
        self.updated = {}
        self.revision += 1
        self.reset_revision = self.revision
        self.changed.notify_all()
        return process

    def stop(self):
        self.stopped.set()
        with self.lock:
            process = self.reset_feed()
        if self.worker is not None and self.worker.available():
            try:
                self.worker.call('grok.feedStop', {}, timeout=2)
            except Exception:
                pass
        self._reap_process(process)

    def _stop_account_feed(self, account):
        try:
            self.worker.call('grok.feedStop', {'accountId': account}, timeout=2)
        except Exception:
            pass

    def _watch_worker(self, agents, key, cli):
        """Run one worker feed per Grok account until the bot list changes.

        A feed that closes (or dies with the worker) is restarted on its own,
        with backoff, so one failing account never resets a healthy one. No
        worker call is made while holding self.lock: the worker's reader
        thread needs that lock to deliver feed updates.
        """
        with self.lock:
            if key is not self.feed_key:
                return
            self._worker_feed_key = key
            by_account = {}
            for agent in agents:
                by_account.setdefault(self.bot_accounts.get(agent, 'default'), []).append(agent)
        with self._feed_closed_lock:
            self._feed_closed_accounts.clear()
        self._worker_feed_closed.clear()
        now = time.monotonic()
        due = {account: now for account in by_account}
        delays = {account: 0.0 for account in by_account}
        started = {}

        def closed(account):
            ran = time.monotonic() - started.pop(account, time.monotonic())
            if ran >= self.feed_healthy_after or not delays[account]:
                delays[account] = self.feed_retry_min
            else:
                delays[account] = min(delays[account] * 2, self.feed_retry_max)
            due[account] = time.monotonic() + delays[account]
            with self.lock:
                if key is self.feed_key:
                    for agent in by_account[account]:
                        self.publish(agent, {'streaming': False, 'activity': None})

        while not self.stopped.is_set():
            with self.lock:
                current = key is self.feed_key
                kept = {self.bot_accounts.get(agent, 'default') for agent in self.bots} \
                    if not current and self.feed_key is not None else set()
            if not current:
                # A newer watcher restarts the accounts it still uses; stopping
                # those here would kill its fresh feed.
                for account in by_account:
                    if account not in kept:
                        self._stop_account_feed(account)
                return
            for account, account_agents in by_account.items():
                if due[account] is None or time.monotonic() < due[account]:
                    continue
                due[account] = None
                with self.lock:
                    saved = {agent: self.transcripts[agent]['cursor']
                             for agent in account_agents if agent in self.transcripts}
                try:
                    self.worker.call('grok.feedStart', {'cli': cli, 'accountId': account,
                                                        'agentIds': account_agents, 'saved': saved}, timeout=15)
                    started[account] = time.monotonic()
                except Exception:
                    closed(account)
            waits = [when - time.monotonic() for when in due.values() if when is not None]
            self._worker_feed_closed.wait(timeout=max(0.0, min([1.0, *waits])))
            self._worker_feed_closed.clear()
            with self._feed_closed_lock:
                ended, self._feed_closed_accounts = self._feed_closed_accounts, set()
            if _ALL_ACCOUNTS in ended:
                ended = set(by_account)
            for account in ended:
                if account in by_account and due[account] is None:
                    closed(account)

    def watch(self, agents, key):
        delay = 2
        cli = str(Path(self.executable).resolve())
        if self.worker is not None and self.worker.available():
            self._watch_worker(agents, key, cli)
            return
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
                try:
                    with process.stdin:
                        process.stdin.write(json.dumps(cursors))
                except OSError:
                    pass
                with process.stdout:
                    for line in process.stdout:
                        try:
                            update = json.loads(line)
                        except ValueError:
                            continue
                        if not isinstance(update, dict):
                            continue
                        agent = update.pop('agentId', None)
                        snapshot = None
                        with self.lock:
                            if key is not self.feed_key:
                                return
                            if agent in self.bots:
                                transcript = update.pop('transcript', None)
                                if isinstance(transcript, dict) and 'cursor' in transcript and 'entries' in transcript:
                                    snapshot = self.save_transcript(agent, **transcript, defer_write=True)
                                else:
                                    self.publish(agent, update)
                        if snapshot is not None:
                            self._write_cache_snapshot(snapshot)
                        if update.get('streaming'):
                            delay = 2
            except (OSError, ValueError, KeyError, TypeError):
                pass
            finally:
                if process.stdout:
                    try:
                        process.stdout.close()
                    except OSError:
                        pass
                self._reap_process(process)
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
                reset = after > self.revision or after < self.reset_revision
                result['reset'] = reset
                result['bots'] = {self.route(agent): dict(value) for agent, value in self.feed.items()
                                  if reset or self.updated.get(agent, 0) > after}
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
        cli = str(Path(self.executable).resolve())
        with self.lock:
            account_id = self.bot_accounts.get(agent, 'default')
        if self.worker is not None and self.worker.available():
            try:
                receipt = self.worker.call(
                    'grok.sendAttachment',
                    {
                        'cli': cli,
                        'accountId': account_id,
                        'message': {'agentId': agent, 'messageId': nonce, 'name': name, 'text': text},
                        'dataBase64': base64.b64encode(data).decode('ascii'),
                    },
                    timeout=210,
                )
            except NodeBridgeError as error:
                raise GrokError(str(error) or 'Grok did not confirm the attachment send.') from error
            if not isinstance(receipt, dict):
                raise GrokError('Grok did not confirm the attachment send. Check the chat before retrying.')
            return {**receipt, 'sentMessageId': nonce}
        self.main_account_only(agent)
        meta = json.dumps({'agentId': agent, 'messageId': nonce, 'name': name, 'text': text}).encode()
        try:
            result = subprocess.run(
                [self.node, str(ATTACHMENT_SENDER), cli],
                input=meta + b'\n' + data, capture_output=True, timeout=210,
            )
            receipt = json.loads(result.stdout)
        except (OSError, ValueError) as error:
            raise GrokError('Grok did not confirm the attachment send. Check the chat before retrying.') from error
        except subprocess.TimeoutExpired as error:
            raise GrokError('Grok timed out. Check the chat before retrying the attachment.') from error
        if not isinstance(receipt, dict):
            raise GrokError('Grok did not confirm the attachment send. Check the chat before retrying.')
        if result.returncode != 0:
            raise GrokError(receipt.get('error') if isinstance(receipt.get('error'), str)
                            else 'Grok did not confirm the attachment send.')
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
        with self.lock:
            account_id = self.bot_accounts.get(agent, 'default')
        if self.worker is not None and self.worker.available():
            try:
                reply = self.worker.call('grok.profile', {'cli': cli, 'accountId': account_id, 'agentId': agent, **edit}, timeout=65)
            except NodeBridgeError as error:
                raise GrokError(str(error) or 'Grok could not update this bot.') from error
            if not isinstance(reply, dict) or not isinstance(reply.get('name'), str) or not isinstance(reply.get('profile'), dict):
                raise GrokError('Grok could not update this bot.')
        else:
            self.main_account_only(agent)
            try:
                result = subprocess.run(
                    [self.node, str(PROFILE_EDITOR), cli],
                    input=json.dumps({'agentId': agent, **edit}).encode(), capture_output=True, timeout=65,
                )
                reply = json.loads(result.stdout)
            except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                raise GrokError('Grok did not answer. Try again in a moment.') from error
            if (result.returncode != 0 or not isinstance(reply, dict)
                    or not isinstance(reply.get('name'), str) or not isinstance(reply.get('profile'), dict)):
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
        """Run one read-only Grok read via the warm bridge worker or grok_reader.mjs."""
        if not self.node:
            raise GrokError('This needs the signed-in Nuncio CLI and Node.js.')
        cli = str(Path(self.executable).resolve())
        if self.worker is not None and self.worker.available():
            action = request.get('action')
            with self.lock:
                account_id = self.bot_accounts.get(request.get('agentId'), 'default')
            try:
                if action == 'history':
                    result = self.worker.call(
                        'grok.readOlder',
                        {'cli': cli, 'accountId': account_id, 'agentId': request.get('agentId'), 'beforeSeq': request.get('beforeSeq')},
                        timeout=timeout,
                    )
                    return json.dumps(result).encode()
                if action == 'file':
                    result = self.worker.call(
                        'grok.readFile',
                        {'cli': cli, 'accountId': account_id, 'agentId': request.get('agentId'), 'path': request.get('path')},
                        timeout=timeout,
                    )
                    return base64.b64decode(result.get('dataBase64', ''))
            except (NodeBridgeError, ValueError, TypeError) as error:
                raise GrokError(str(error) or 'Grok could not be reached.') from error
        self.main_account_only(request.get('agentId'))
        try:
            result = subprocess.run([self.node, str(READER), cli], input=json.dumps(request).encode(),
                                    capture_output=True, timeout=timeout)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise GrokError('Grok did not answer in time. Try again.') from error
        if result.returncode != 0:
            raw_err = result.stderr.decode(errors='replace').strip()
            safe_err = raw_err if raw_err and '\n' not in raw_err and 'file://' not in raw_err and '/node_modules/' not in raw_err else ''
            raise GrokError(safe_err[:300] or 'Grok could not be reached.')
        return result.stdout

    def known_row(self, agent, entry_id):
        rows = self.transcripts.get(agent, {}).get('rows', {}).values()
        return next((row for row in rows if row.get('entryId') == entry_id),
                    self.older_rows.get(agent, {}).get(entry_id))

    def _reload_cached(self, agent):
        """Take one bot's rows from the history cache again (the core keeps it current)."""
        saved = self.transcripts.pop(agent, None)
        self.restore_transcripts({agent})
        if agent not in self.transcripts and saved is not None:
            self.transcripts[agent] = saved

    def find_row(self, route, agent, entry_id):
        """A row this service did not see: without its own feed, look in the core's cache,
        then in Grok's pages, newest first. Never called holding self.lock."""
        if self.feed_enabled:
            return None
        with self.lock:
            self._reload_cached(agent)
            row = self.known_row(agent, entry_id)
        before = str(2 ** 63 - 1)
        for _ in range(ROW_SEARCH_PAGES):
            if row:
                return row
            try:
                page = self.older(route, before)
            except GrokError:
                return None
            seqs = [int(item['seq']) for item in page['entries'] if str(item.get('seq', '')).isdigit()]
            with self.lock:
                row = self.known_row(agent, entry_id)
            if not seqs or not page['more'] or min(seqs) >= int(before):
                return row
            before = str(min(seqs))
        return row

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
        row = row or self.find_row(route, agent, entry_id)
        ask = (row or {}).get('ask') if (row or {}).get('open') else None
        if not ask:
            raise GrokError('That card is no longer waiting for you.')
        self.main_account_only(agent)
        kind = ask['type']
        if kind == 'question' and action == 'answer' and isinstance(value, str) and value.strip():
            if len(value.strip()) > ANSWER_LIMIT:
                raise GrokError('That answer is too long. Shorten it and send it again.')
            arguments = ('answer', '--agent', agent, '--card', entry_id, '--', value.strip())
        elif kind == 'question' and action == 'dismiss':
            arguments = ('answer', '--agent', agent, '--card', entry_id, '--dismiss')
        # Grok has no per-chat approval, so 'session' is refused rather than
        # quietly approving just this one card.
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
            row = self.known_row(agent, entry_id)
        row = row or self.find_row(route, agent, entry_id) or {}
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
        if self.worker is not None and self.worker.available():
            method = 'grok.voiceStart' if payload.get('action') == 'start' else 'grok.voiceTool'
            with self.lock:
                account_id = self.bot_accounts.get(payload.get('agentId'), 'default')
            try:
                reply = self.worker.call(method, {'cli': cli, 'accountId': account_id, **payload}, timeout=45)
            except NodeBridgeError as error:
                raise GrokError(str(error) or 'Grok voice could not reach the selected bot.') from error
            if not isinstance(reply, dict):
                raise GrokError('Grok voice could not reach the selected bot.')
            return reply
        self.main_account_only(payload.get('agentId'))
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

    def voice_session(self, route, *, voice=None, language='en'):
        """Prepare a same-bot voice session and its short-lived browser credential."""
        with self.lock:
            agent = self.resolve(route)
            name = self.bots[agent]
        req = {
            'action': 'start', 'agentId': agent, 'agentName': name,
            'spokenLanguage': language or 'en',
        }
        result = self.voice_request(req)
        if not isinstance(result.get('credential'), dict) or not isinstance(result.get('session'), dict):
            raise GrokError('Grok did not return a complete voice session.')
        if voice and isinstance(voice, str):
            result['session'] = {**result['session'], 'voice': voice}
        return {'agentId': agent, 'agentName': name, **result}

    def set_voice(self, route, voice):
        """Persist the selected Grok Bot voice on Grok's server via SetGrokBotAgentVoice."""
        if not self.node or self.worker is None or not self.worker.available():
            return {'ok': True, 'voice': voice, 'localOnly': True}
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            return self.worker.call(
                'grok.setVoice',
                {'cli': cli, 'accountId': account_id, 'agentId': agent, 'voice': voice},
                timeout=12,
            )
        except NodeBridgeError:
            return {'ok': True, 'voice': voice, 'localOnly': True}

    def transcribe(self, pcm_base64, *, route='grok', language='en'):
        """Transcribe 24 kHz mono PCM16 audio through Grok's native grok-transcribe session."""
        if not self.node or self.worker is None or not self.worker.available():
            raise GrokError('Grok transcription needs the unified bridge worker.')
        with self.lock:
            agent = None
            try:
                agent = self.resolve(route)
            except GrokError:
                agent = self.agent or (next(iter(self.bots)) if self.bots else None)
            if not agent:
                raise GrokError('Connect a Grok account to use Grok transcription.')
            name = self.bots.get(agent, 'Grok Bot')
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            reply = self.worker.call(
                'grok.transcribe',
                {
                    'cli': cli,
                    'accountId': account_id,
                    'agentId': agent,
                    'agentName': name,
                    'pcmBase64': pcm_base64,
                    'language': language or 'en',
                },
                timeout=25,
            )
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Grok could not transcribe that audio.') from error
        text = reply.get('text') if isinstance(reply, dict) else None
        if not isinstance(text, str):
            raise GrokError('Grok did not return a transcript.')
        return {'text': text.strip(), 'provider': 'grok'}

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
            account_id = self.bot_accounts.get(agent, 'default')
        if command == 'send' and account_id != 'default' and self.worker is not None and self.worker.available():
            text = arguments[-1] if arguments else ''
            cli = str(Path(self.executable).resolve())
            try:
                return self.worker.call(
                    'grok.send',
                    {'cli': cli, 'accountId': account_id, 'agentId': agent, 'messageId': str(uuid4()), 'text': text},
                    timeout=20,
                )
            except NodeBridgeError as error:
                raise GrokError(str(error) or 'Grok did not confirm the send.') from error
        self.main_account_only(agent)
        return self.call(command, '--agent', agent, *arguments)

    def inspector(self, route='grok'):
        """Return Routines, Library files, Computers, Analytics, and Settings for a Grok bot."""
        if not self.node or self.worker is None or not self.worker.available():
            return {'routines': [], 'files': [], 'computers': [], 'settings': {}, 'analytics': {}}
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            reply = self.worker.call(
                'grok.inspector',
                {'cli': cli, 'accountId': account_id, 'agentId': agent},
                timeout=20,
            )
            return reply if isinstance(reply, dict) else {'routines': [], 'files': [], 'computers': [], 'settings': {}, 'analytics': {}}
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Could not load Grok Bot details.') from error

    def toggle_routine(self, route, automation_id, enabled):
        if not self.node or self.worker is None or not self.worker.available():
            raise GrokError('Grok routines require the unified bridge worker.')
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            return self.worker.call(
                'grok.routineToggle',
                {'cli': cli, 'accountId': account_id, 'agentId': agent,
                 'automationId': automation_id, 'enabled': bool(enabled)},
                timeout=15,
            )
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Could not update that routine.') from error

    def delete_routine(self, route, automation_id):
        if not self.node or self.worker is None or not self.worker.available():
            raise GrokError('Grok routines require the unified bridge worker.')
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            return self.worker.call(
                'grok.routineDelete',
                {'cli': cli, 'accountId': account_id, 'agentId': agent, 'automationId': automation_id},
                timeout=15,
            )
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Could not delete that routine.') from error

    def delete_file(self, route, section, name, path=''):
        if not self.node or self.worker is None or not self.worker.available():
            raise GrokError('Grok files require the unified bridge worker.')
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            return self.worker.call(
                'grok.fileDelete',
                {'cli': cli, 'accountId': account_id, 'agentId': agent,
                 'section': section, 'name': name, 'path': path},
                timeout=15,
            )
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Could not delete that file.') from error

    def interrupt(self, route='grok'):
        if not self.node or self.worker is None or not self.worker.available():
            raise GrokError('Interrupt requires the unified bridge worker.')
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        cli = str(Path(self.executable).resolve())
        try:
            return self.worker.call(
                'grok.interrupt',
                {'cli': cli, 'accountId': account_id, 'agentId': agent},
                timeout=12,
            )
        except NodeBridgeError as error:
            raise GrokError(str(error) or 'Could not interrupt Grok Bot.') from error

    def computer(self, route='grok'):
        with self.lock:
            agent = self.resolve(route)
            account_id = self.bot_accounts.get(agent, 'default')
        result = None
        if self.node and self.worker is not None and self.worker.available():
            cli = str(Path(self.executable).resolve())
            try:
                result = self.worker.call(
                    'grok.computerUrl',
                    {'cli': cli, 'accountId': account_id, 'windowIndex': 1},
                    timeout=25,
                )
            except NodeBridgeError:
                result = None
        if not isinstance(result, dict) or not result.get('url'):
            self.main_account_only(agent)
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
