import io
import json
import tempfile
import threading
import unittest
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit

from unittest.mock import Mock, patch

from inbox_server import Handler, Inbox
from wajo_fo import FoError, WajoFo, frame_of, history_messages


class Vault:
    def __init__(self, session=None):
        self.session = session

    def load(self):
        return self.session

    def save(self, session):
        self.session = session

    def clear(self):
        self.session = None


class Reply(io.BytesIO):
    def __init__(self, body):
        super().__init__(body if isinstance(body, bytes) else json.dumps(body).encode())


SESSION = {'wajo_token': 'access-1', 'refresh_token': 'refresh-1', 'user_id': 'user-1',
           'session_expires_at': '2099-01-01T00:00:00Z'}


class Wajo:
    """A stand-in for Wajo: answers by method and path, and records each call."""

    def __init__(self, routes):
        self.routes = routes
        self.calls = []

    def __call__(self, method, url, *, headers, data=None, timeout=30):
        parts = urlsplit(url)
        self.calls.append({'method': method, 'host': parts.netloc, 'path': parts.path,
                           'query': parse_qs(parts.query), 'headers': headers,
                           'body': json.loads(data) if data else None})
        answer = self.routes[(method, parts.path)]
        if isinstance(answer, int):
            raise HTTPError(url, answer, 'refused', {}, io.BytesIO(b'{}'))
        return Reply(answer(self.calls[-1]) if callable(answer) else answer)


def fo(routes, session=SESSION, clock=lambda: 1_800_000_000):
    folder = tempfile.mkdtemp()
    return WajoFo(folder, vault=Vault(dict(session) if session else None), opener=Wajo(routes), clock=clock)


class SignInTests(unittest.TestCase):
    def test_a_callback_is_redeemed_with_the_verifier_behind_its_challenge(self):
        import base64
        import hashlib
        client = fo({('POST', '/auth/native-redeem'): SESSION}, session=None)
        url = client.begin_login()
        query = parse_qs(urlsplit(url).query)
        self.assertEqual(urlsplit(url).netloc, 'login.wajo.ai')
        self.assertEqual(query['return_to'], ['wajo://auth'])
        client.finish_login('wajo://auth?code=abc123')
        verifier = client.open.calls[0]['body']['codeVerifier']
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b'=').decode()
        self.assertEqual(query['code_challenge'], [challenge])
        self.assertEqual(client.open.calls[0]['body']['code'], 'abc123')
        self.assertEqual(client.vault.session['wajo_token'], 'access-1')
        self.assertEqual(client.route, 'account')
        self.assertTrue(client.active)

    def test_only_a_wajo_auth_callback_with_one_code_is_accepted(self):
        client = fo({}, session=None)
        client.begin_login()
        for bad in ('https://auth?code=1', 'wajo://evil?code=1', 'wajo://auth?code=1&code=2',
                    'wajo://auth?error=denied&code=1', 'wajo://auth/path?code=1', 'wajo://auth'):
            with self.subTest(bad=bad), self.assertRaises(FoError):
                client.finish_login(bad)
        self.assertEqual(client.open.calls, [])

    def test_a_callback_without_a_started_sign_in_is_refused(self):
        client = fo({}, session=None)
        with self.assertRaises(FoError):
            client.finish_login('wajo://auth?code=abc')

    def test_an_expiring_session_is_refreshed_before_use(self):
        soon = {**SESSION, 'session_expires_at': '2027-01-15T08:00:10Z'}
        renewed = {**SESSION, 'wajo_token': 'access-2', 'session_expires_at': '2099-01-01T00:00:00Z'}
        client = fo({('POST', '/auth/native-refresh'): renewed,
                     ('GET', '/v1/agentHandles/fo'): {'id': 'agent-1'}},
                    session=soon, clock=lambda: 1_800_000_000)
        client.call('GET', '/v1/agentHandles/fo')
        self.assertEqual(client.open.calls[0]['body'], {'refreshToken': 'refresh-1'})
        self.assertEqual(client.open.calls[1]['headers']['Authorization'], 'Bearer access-2')
        self.assertEqual(client.vault.session['wajo_token'], 'access-2')

    def test_a_refused_token_signs_out_here(self):
        client = fo({('GET', '/v1/sessions:recent'): 401})
        with self.assertRaises(FoError):
            client.chats()
        self.assertIsNone(client.vault.session)
        self.assertFalse(client.active)


class ChatTests(unittest.TestCase):
    def test_pinned_chats_come_first_and_system_or_child_sessions_are_left_out(self):
        client = fo({('GET', '/v1/sessions:recent'): {
            'pinnedSessions': [{'sessionId': 'pin-1', 'sessionName': 'Trip to Lisbon'}],
            'sessions': [
                {'sessionId': 'pin-1', 'sessionName': 'Trip to Lisbon'},
                {'sessionId': 'r-1', 'sessionName': '  '},
                {'sessionId': 'sys', 'system': True},
                {'sessionId': 'kid', 'parentSessionId': 'r-1'},
                {'sessionId': 'bad id'},
            ],
        }})
        self.assertEqual(client.chats(), [
            {'id': 'fo-pin-1', 'name': 'Trip to Lisbon', 'pinned': True},
            {'id': 'fo-r-1', 'name': 'Untitled chat', 'pinned': False},
        ])
        self.assertEqual(client.open.calls[0]['query'], {'page_size': ['30'], 'self_only': ['true']})
        client.chats()
        self.assertEqual(len(client.open.calls), 1)

    def test_a_new_chat_shows_until_fo_lists_it(self):
        recents = {'sessions': []}
        client = fo({('GET', '/v1/agentHandles/fo'): {'id': 'agent-1'},
                     ('POST', '/v1/agents/agent-1/sessions:generateId'): {'sessionId': 'new-1'},
                     ('GET', '/v1/sessions:recent'): lambda _: recents})
        self.assertEqual(client.new_chat()['id'], 'fo-new-1')
        self.assertEqual(client.history('new-1'), [])
        self.assertEqual([chat['id'] for chat in client.chats(force=True)], ['fo-new-1'])
        recents['sessions'] = [{'sessionId': 'new-1', 'sessionName': 'Groceries'}]
        self.assertEqual(client.chats(force=True), [{'id': 'fo-new-1', 'name': 'Groceries', 'pinned': False}])

    def test_history_keeps_conversation_text_only(self):
        rows = history_messages([
            {'id': '1', 'author': 'user', 'text': 'Book a table', 'createdAt': 'a'},
            {'id': '2', 'author': 'assistant', 'text': 'Done, 8pm.', 'createdAt': 'b'},
            {'id': '3', 'author': 'user', 'text': '[Scheduled action firing now] remind'},
            {'id': '4', 'author': 'tool', 'text': 'internal'},
            {'id': '5', 'author': 'assistant', 'text': 'oops', 'error': 'failed'},
            {'id': '6', 'author': 'user', 'text': 'Here [Attachments uploaded in this turn. a.pdf]',
             'fileRefs': [{'filename': 'a.pdf'}]},
        ])
        self.assertEqual([(row['id'], row['self'], row['text']) for row in rows], [
            ('1', True, 'Book a table'), ('2', False, 'Done, 8pm.'), ('6', True, 'Here\nAttached: a.pdf'),
        ])

    def test_frames_may_be_wrapped_in_result(self):
        self.assertEqual(frame_of('{"result": {"textDelta": {"text": "Hi"}}}'), {'textDelta': {'text': 'Hi'}})
        self.assertEqual(frame_of('{"runDone": {}}'), {'runDone': {}})


class Stream(io.BytesIO):
    """A run that hands out one line at a time, when the test lets it."""

    def __init__(self, lines):
        super().__init__()
        self.lines = [json.dumps(line).encode() + b'\n' for line in lines]
        self.step = threading.Semaphore(0)

    def __iter__(self):
        for line in self.lines:
            self.step.acquire(timeout=5)
            yield line


class SendTests(unittest.TestCase):
    def test_a_reply_shows_while_it_streams_then_history_takes_over(self):
        stream = Stream([{'started': {}}, {'textDelta': {'text': 'On '}}, {'textDelta': {'text': 'it.'}},
                         {'result': {'runDone': {'status': 'AGENT_RUN_STATUS_COMPLETED'}}}])
        events = {'events': [{'id': 'u0', 'author': 'user', 'text': 'Hi'}]}
        client = fo({('GET', '/v1/sessions/s-1/events'): lambda _: events})
        opener = client.open

        def open_run(method, url, **kwargs):
            if url.endswith(':run'):
                opener.calls.append({'body': json.loads(kwargs['data'])})
                return stream
            return opener(method, url, **kwargs)

        client.open = open_run
        client.history('s-1')
        client.send('s-1', 'Book it')
        self.assertEqual(opener.calls[-1]['body'], {'chatMessage': 'Book it'})
        with self.assertRaises(FoError):
            client.send('s-1', 'Again')
        for _ in range(2):
            stream.step.release()
        for _ in range(50):
            if client.runs.get('fo-s-1', {}).get('reply') == 'On ':
                break
            threading.Event().wait(0.02)
        live = client.history('s-1')
        self.assertEqual([(row['self'], row['text']) for row in live], [(True, 'Hi'), (True, 'Book it'), (False, 'On ')])
        events['events'] += [{'id': 'u1', 'author': 'user', 'text': 'Book it'},
                             {'id': 'a1', 'author': 'assistant', 'text': 'On it.'}]
        for _ in range(2):
            stream.step.release()
        for _ in range(100):
            if 'fo-s-1' not in client.runs:
                break
            threading.Event().wait(0.02)
        self.assertNotIn('fo-s-1', client.runs)
        self.assertEqual([row['id'] for row in client.history('s-1')], ['u0', 'u1', 'a1'])

    def test_a_refused_send_raises_and_leaves_no_run(self):
        client = fo({('POST', '/v1/sessions/s-1:run'): 429})
        with self.assertRaises(FoError) as raised:
            client.send('s-1', 'Hi')
        self.assertEqual(raised.exception.status, 429)
        self.assertEqual(client.runs, {})


class AgentHubTests(unittest.TestCase):
    def handler(self, inbox, method, path, headers=None):
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = method
        handler.path = path
        handler.headers = {'Host': '127.0.0.1:4391', **(headers or {})}
        return handler

    def test_fo_sign_in_needs_the_desktop_secret(self):
        fo_client = Mock()
        fo_client.begin_login.return_value = 'https://login.wajo.ai/?x=1'
        inbox = Inbox('http://127.0.0.1:4391', None, None, dot_native_key='native', fo=fo_client)
        handler = self.handler(inbox, 'POST', '/api/fo/native/start', {'X-Mossline-Native': 'wrong'})
        with patch.object(handler, 'json') as reply:
            handler.route()
            self.assertEqual(reply.call_args.args[1], 403)
            fo_client.begin_login.assert_not_called()
            handler.headers['X-Mossline-Native'] = 'native'
            handler.route()
            self.assertEqual(reply.call_args.args, ({'url': 'https://login.wajo.ai/?x=1'},))

    def test_status_lists_fo_chats_and_asks_to_sign_in_when_signed_out(self):
        fo_client = Mock()
        fo_client.state.return_value = (
            {'route': 'account', 'signedIn': True, 'account': 'Sam', 'chats': [{'id': 'fo-s1', 'name': 'Trip', 'pinned': True}]},
            {'fo-s1': {'label': 'Connected', 'detail': '', 'ready': True, 'responding': True}},
        )
        inbox = Inbox('http://127.0.0.1:4391', None, None, fo=fo_client)
        state = inbox.connections()
        self.assertTrue(state['statuses']['fo-s1']['responding'])
        self.assertEqual(state['fo']['chats'][0]['name'], 'Trip')
        fo_client.state.return_value = ({'route': 'account', 'signedIn': False, 'account': '', 'chats': []}, {})
        self.assertEqual(inbox.connections()['statuses']['fo']['label'], 'Sign in to Fo')

    def test_fo_chat_messages_go_through_the_fo_account(self):
        fo_client = Mock()
        fo_client.history.return_value = [{'id': '1', 'text': 'Hi', 'self': True, 'timestamp': None}]
        inbox = Inbox('http://127.0.0.1:4391', None, None, fo=fo_client)
        self.assertEqual(inbox.conversation('fo-Ab_c-1')[0]['text'], 'Hi')
        fo_client.history.assert_called_once_with('Ab_c-1')
        self.assertEqual(inbox.send('fo-Ab_c-1', ' Book it '), {'queued': False})
        fo_client.send.assert_called_once_with('Ab_c-1', 'Book it')


if __name__ == '__main__':
    unittest.main()
