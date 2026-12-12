"""Live Grok and Slack feeds over the shared Node bridge worker.

These pin what happens when a feed fails, when the worker process dies, and
when the Grok bot list changes while a feed is running.
"""
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from pathlib import Path

from bridge_core import NodeBridgeWorker
from grok_nuncio import Nuncio
from slack_direct import SlackDirect


class FakeWorker:
    """Records calls; feed behaviour per account is set by the test."""

    def __init__(self, lock_to_watch=None):
        self.handlers = {}
        self.calls = []
        self.closes_at_once = set()
        self.lock_to_watch = lock_to_watch
        self.mutex = threading.Lock()

    def available(self):
        return True

    def on_stream(self, name, callback):
        self.handlers.setdefault(name, []).append(callback)

    def emit(self, name, event):
        for handler in list(self.handlers.get(name, ())):
            handler(event)

    def call(self, method, params=None, timeout=20):
        params = params or {}
        locked = self.lock_to_watch.locked() if self.lock_to_watch is not None else None
        with self.mutex:
            self.calls.append((time.monotonic(), method, dict(params), locked))
        if method == 'grok.feedStart' and params.get('accountId') in self.closes_at_once:
            threading.Thread(target=self.emit, args=('grok', {'accountId': params['accountId'], 'closed': True}),
                             daemon=True).start()
        return {'started': True}

    def of(self, method, account=None):
        with self.mutex:
            return [c for c in self.calls if c[1] == method and (account is None or c[2].get('accountId') == account)]


def wait_for(check, timeout=3.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if check():
            return True
        time.sleep(0.02)
    return check()


class GrokFeedTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.worker = FakeWorker()
        self.grok = Nuncio(__file__, cache_path=Path(self.temp.name) / 'history.json', worker=self.worker,
                           accounts_path=Path(self.temp.name) / 'accounts.json')
        self.worker.lock_to_watch = self.grok.lock
        self.grok.feed_retry_min = 0.05
        self.grok.feed_retry_max = 0.4
        self.grok.feed_healthy_after = 5.0
        self.addCleanup(self.grok.stop)

    def start(self, bots, accounts):
        with self.grok.lock:
            self.grok.bots = {bot: bot for bot in bots}
            self.grok.bot_accounts = dict(accounts)
            self.grok.feed_key = key = object()
        threading.Thread(target=self.grok.watch, args=(tuple(bots), key), daemon=True).start()
        return key

    def test_a_feed_that_fails_at_once_backs_off(self):
        self.worker.closes_at_once.add('default')
        self.start(['main'], {})
        self.assertTrue(wait_for(lambda: len(self.worker.of('grok.feedStart')) >= 4, timeout=3))
        times = [c[0] for c in self.worker.of('grok.feedStart')]
        gaps = [b - a for a, b in zip(times, times[1:])]
        self.assertGreater(gaps[-1], gaps[0] * 1.5, gaps)

    def test_a_failing_account_does_not_restart_a_healthy_one(self):
        self.worker.closes_at_once.add('second')
        self.start(['main', 'other'], {'other': 'second'})
        self.assertTrue(wait_for(lambda: len(self.worker.of('grok.feedStart', 'second')) >= 3))
        self.assertEqual(len(self.worker.of('grok.feedStart', 'default')), 1)

    def test_the_feed_restarts_after_the_worker_dies(self):
        self.start(['main'], {})
        self.assertTrue(wait_for(lambda: len(self.worker.of('grok.feedStart')) == 1))
        self.worker.emit('grok', {'workerExited': True})
        self.assertTrue(wait_for(lambda: len(self.worker.of('grok.feedStart')) == 2))

    def test_a_replaced_watcher_stops_only_dropped_accounts_without_the_lock(self):
        self.start(['main', 'other'], {'other': 'second'})
        self.assertTrue(wait_for(lambda: len(self.worker.of('grok.feedStart')) == 2))
        with self.grok.lock:
            # The new bot list keeps the default account and drops "second".
            self.grok.bots = {'main': 'main'}
            self.grok.bot_accounts = {}
            self.grok.feed_key = object()
        self.assertTrue(wait_for(lambda: self.worker.of('grok.feedStop')))
        time.sleep(0.3)
        stops = self.worker.of('grok.feedStop')
        self.assertEqual([c[2].get('accountId') for c in stops], ['second'])
        self.assertFalse(any(c[3] for c in stops), 'feedStop was called while holding the Grok lock')


class SlackFeedTests(unittest.TestCase):
    def test_the_watch_restarts_after_the_worker_dies(self):
        worker = FakeWorker()
        slack = SlackDirect(worker=worker)
        slack.retry_min = 0.05
        slack.retry_max = 0.2
        self.addCleanup(slack.stop)
        slack.use({'app': 'x', 'channel': 'D1', 'team': 'T1', 'actor': 'U1', 'user': 'u'})
        self.assertTrue(wait_for(lambda: len(worker.of('slack.watchStart')) == 1))
        worker.emit('slack', {'live': True})
        self.assertTrue(slack.status()['live'])
        worker.emit('slack', {'workerExited': True})
        self.assertFalse(slack.status()['live'])
        self.assertTrue(wait_for(lambda: len(worker.of('slack.watchStart')) == 2))


class WorkerExitTests(unittest.TestCase):
    def test_stream_handlers_hear_when_the_worker_exits(self):
        with tempfile.TemporaryDirectory() as temp:
            script = Path(temp) / 'worker.py'
            script.write_text(textwrap.dedent('''
                import sys
                sys.stdin.readline()
            '''))
            worker = NodeBridgeWorker(sys.executable, script)
            heard = []
            worker.on_stream('grok', heard.append)
            worker.on_stream('slack', heard.append)
            with self.assertRaises(Exception):
                worker.call('ping', timeout=3)
            self.assertTrue(wait_for(lambda: len(heard) == 2))
            self.assertEqual(heard, [{'workerExited': True}, {'workerExited': True}])

    def test_a_deliberate_stop_is_not_reported_as_an_exit(self):
        with tempfile.TemporaryDirectory() as temp:
            script = Path(temp) / 'worker.py'
            script.write_text('import sys, time\nsys.stdin.readline()\ntime.sleep(30)\n')
            worker = NodeBridgeWorker(sys.executable, script)
            heard = []
            worker.on_stream('grok', heard.append)
            worker._ensure_started()
            worker.stop()
            time.sleep(0.3)
            self.assertEqual(heard, [])


if __name__ == '__main__':
    unittest.main()


class GrokRouteInputTests(unittest.TestCase):
    """A bad 'agent' value gets a 400 answer instead of a dropped connection."""

    def post(self, path, body):
        from unittest.mock import MagicMock, patch
        from inbox_server import Handler, Inbox
        inbox = Inbox('http://127.0.0.1:4391', None, None)
        inbox.nuncio = MagicMock()
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = path
        handler.headers = {'Host': '127.0.0.1:4391', 'Origin': 'http://127.0.0.1:4391',
                           'Cookie': f'inbox_session={inbox.session}'}
        with patch.object(handler, 'json') as reply, patch.object(handler, 'read_body', return_value=body):
            handler.route()
        return reply, inbox.nuncio

    def test_non_string_or_unknown_agents_are_refused(self):
        cases = [
            ('/api/grok/routines/toggle', {'automationId': 'a1', 'enabled': True}),
            ('/api/grok/routines/delete', {'automationId': 'a1'}),
            ('/api/grok/files/delete', {'section': 'team', 'name': 'notes.md'}),
            ('/api/grok/interrupt', {}),
            ('/api/grok/voice/set', {'voice': 'ara'}),
        ]
        for path, body in cases:
            for agent in (5, ['grok'], None, 'not-a-bot'):
                reply, nuncio = self.post(path, {**body, 'agent': agent})
                self.assertEqual(reply.call_args.args[1], 400, (path, agent))
                self.assertEqual(nuncio.method_calls, [], (path, agent))

    def test_a_known_agent_still_works(self):
        reply, nuncio = self.post('/api/grok/files/delete', {'agent': 'grok', 'section': 'team', 'name': 'a.md'})
        nuncio.delete_file.assert_called_once_with('grok', 'team', 'a.md', '')


class GrokApprovalTests(unittest.TestCase):
    def test_a_session_approval_is_refused_not_turned_into_a_single_approval(self):
        from unittest.mock import patch
        from grok_nuncio import GrokError
        grok = Nuncio(__file__, cache_path=Path(tempfile.mkdtemp()) / 'history.json')
        grok.agent = 'main'
        grok.bots = {'main': 'Grok Bot'}
        row = {'entryId': 'card-1', 'open': True, 'ask': {'type': 'approval', 'title': 'Run a command'}}
        with patch.object(grok, 'known_row', return_value=row), \
                patch('grok_nuncio.subprocess.run') as run:
            with self.assertRaises(GrokError):
                grok.resolve_card('grok', 'card-1', 'session')
            run.assert_not_called()
            grok.resolve_card('grok', 'card-1', 'approve')
            self.assertEqual(run.call_count, 1)


class ExtraGrokAccountTests(unittest.TestCase):
    """A bot on an extra Grok account never acts through the main account's sign-in."""

    def setUp(self):
        self.grok = Nuncio(__file__, cache_path=Path(tempfile.mkdtemp()) / 'history.json')
        self.grok.node = '/usr/bin/false'
        self.grok.agent = 'main'
        self.grok.bots = {'main': 'Grok Bot', 'other': 'Other Bot'}
        self.grok.bot_accounts = {'other': 'second'}
        self.route = self.grok.route('other')

    def test_main_account_fallbacks_are_refused_for_an_extra_account(self):
        from unittest.mock import patch
        from grok_nuncio import GrokError
        row = {'entryId': 'card-1', 'open': True, 'ask': {'type': 'approval', 'title': 'Run a command'}}
        actions = {
            'send': lambda: self.grok.run('send', 'hello', route=self.route),
            'card': lambda: self.grok.resolve_card(self.route, 'card-1', 'approve'),
            'computer': lambda: self.grok.computer(self.route),
            'attachment': lambda: self.grok.send_attachment(
                self.route, 'hi', ('a.txt', 'text/plain', b'x')),
            'profile': lambda: self.grok.profile(self.route, {'name': 'New name'}),
            'older': lambda: self.grok.read({'action': 'history', 'agentId': 'other', 'beforeSeq': '1'}),
            'voice': lambda: self.grok.voice_request({'action': 'start', 'agentId': 'other'}),
        }
        for name, action in actions.items():
            with patch.object(self.grok, 'known_row', return_value=row), \
                    patch('grok_nuncio.subprocess.run') as run:
                with self.assertRaises(GrokError, msg=name) as raised:
                    action()
                run.assert_not_called()
                self.assertIn("Open this in Grok", str(raised.exception), name)

    def test_the_main_account_still_uses_its_own_sign_in(self):
        from unittest.mock import MagicMock, patch
        done = MagicMock(stdout='{"ok": true}', returncode=0)
        with patch('grok_nuncio.subprocess.run', return_value=done) as run:
            self.grok.run('send', 'hello', route='grok')
        run.assert_called_once()
