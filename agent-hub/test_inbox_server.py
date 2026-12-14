from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from inbox_server import Handler, Inbox


class InboxTests(unittest.TestCase):
    def setUp(self):
        self.inbox = Inbox('http://127.0.0.1:4391')

    def test_preview_assets_serve_without_provider_access(self):
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': self.inbox})()
        handler.command = 'GET'
        handler.headers = {'Host': '127.0.0.1:4391'}
        with patch.object(handler, 'respond') as response:
            for path, content in [
                ('/?preview=1', b'vendor/thinking-orbs/engine.js'),
                ('/orb.js', b'function waitMotion'),
                ('/grok_voice.js', b'input_audio_buffer.append'),
                ('/grok_voice_worklet.js', b'grok-voice-capture'),
                ('/vendor/thinking-orbs/engine.js', b'exports.resolvePreset'),
            ]:
                with self.subTest(path=path):
                    handler.path = path
                    handler.route()
                    code, kind, body = response.call_args.args
                    self.assertEqual(code, 200)
                    self.assertIn(content, body)
                    self.assertIn('utf-8', kind)
                    if path.startswith('/') and '?' in path:
                        self.assertIn("connect-src 'self' wss://api.x.ai", response.call_args.kwargs['csp'])

    def test_the_built_window_is_served_from_the_static_dir(self):
        # Every packaged build passes --static-dir; loading / must serve dist/index.html.
        with tempfile.TemporaryDirectory() as folder:
            Path(folder, 'index.html').write_text('<!doctype html><div id="root"></div>')
            inbox = Inbox('http://127.0.0.1:4391', static_dir=folder)
            handler = Handler.__new__(Handler)
            handler.server = type('Server', (), {'inbox': inbox})()
            handler.command = 'GET'
            handler.headers = {'Host': '127.0.0.1:4391'}
            handler.path = '/'
            with patch.object(handler, 'respond') as response:
                handler.route()
            code, kind, body = response.call_args.args
            self.assertEqual(code, 200)
            self.assertIn(b'id="root"', body)
            self.assertIn("frame-src 'self' http://localhost:4391;", response.call_args.kwargs['csp'])

    def test_behind_clovys_core_it_also_answers_its_own_private_address(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'GET'
        handler.path = '/api/session'
        for host, code in [('127.0.0.1:4391', 200), ('127.0.0.1:4393', 200), ('127.0.0.1:4394', 403)]:
            with self.subTest(host=host):
                handler.headers = {'Host': host}
                with patch.object(handler, 'respond') as response, patch.object(handler, 'json') as refused:
                    handler.route()
                    if code == 200:
                        self.assertEqual(response.call_args.args[0], 200)
                    else:
                        self.assertEqual(refused.call_args.args[1], 403)

    def test_every_grok_route_and_status_is_left_to_clovys_core(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393', native_key='native')
        self.assertNotIn('grok', inbox.connections(force=True)['statuses'])
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        uuid = 'grok-0123abcd-0123-4567-89ab-0123456789ab'
        for command, path in [('GET', '/api/messages/grok'), ('POST', f'/api/messages/{uuid}'),
                              ('GET', '/api/grok/updates'), ('GET', '/api/grok/accounts'),
                              ('POST', '/api/grok/accounts/add/start'),
                              ('POST', '/api/grok/accounts/acct-0123456789ab/remove'),
                              ('GET', '/api/grok/signin/status'), ('POST', '/api/grok/signin/signout'),
                              ('GET', f'/api/{uuid}/history'), ('POST', '/api/grok/card'),
                              ('POST', '/api/grok/file'), ('GET', f'/api/{uuid}/profile'),
                              ('GET', '/api/grok/inspector'), ('POST', '/api/grok/routines/toggle'),
                              ('POST', '/api/grok/files/delete'), ('POST', '/api/grok/interrupt'),
                              ('POST', '/api/grok/voice/session'), ('POST', '/api/grok/voice/tool'),
                              ('POST', '/api/grok/voice/end'), ('POST', '/api/grok/voice/set'),
                              ('POST', '/api/grok/computer')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                handler.headers = {'Host': '127.0.0.1:4393', 'X-Mossline-Native': 'native',
                                   'Cookie': f'inbox_session={inbox.session}', 'Origin': 'http://127.0.0.1:4391'}
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        # The viewer's own host is not this service's.
        handler.command, handler.path = 'GET', '/grok-viewer/' + 'a' * 32 + '/index.html'
        handler.headers = {'Host': 'localhost:4391'}
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertEqual(reply.call_args.args[1], 403)
        # The rest of the service still answers.
        handler.command, handler.path = 'GET', '/api/session'
        handler.headers = {'Host': '127.0.0.1:4393'}
        with patch.object(handler, 'respond') as response:
            handler.route()
        self.assertEqual(response.call_args.args[0], 200)

    def test_every_fo_route_is_left_to_clovys_core(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        for command, path in [('GET', '/api/fo/history'), ('POST', '/api/fo/chats'),
                              ('POST', '/api/fo/chats/fo-Ab_c-1/pin'), ('POST', '/api/fo/route'),
                              ('POST', '/api/fo/signout'), ('POST', '/api/fo/accounts/primary/remove'),
                              ('GET', '/api/fo/inspector'), ('POST', '/api/fo/native/start'),
                              ('POST', '/api/fo/native/finish'), ('GET', '/api/messages/fo-Ab_c-1'),
                              ('POST', '/api/messages/fo-Ab_c-1'),
                              ('GET', '/api/messages/fo'), ('POST', '/api/messages/fo')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                handler.headers = {'Host': '127.0.0.1:4393', 'X-Mossline-Native': 'native',
                                   'Cookie': f'inbox_session={inbox.session}', 'Origin': 'http://127.0.0.1:4391'}
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        # /api/bridges has no Fo entry.
        self.assertNotIn('fo', inbox.hub.snapshot()['bridges'])

    def test_every_slack_route_is_left_to_clovys_core_and_changes_nothing_else(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        for command, path in [('GET', '/api/slack/status'), ('POST', '/api/slack/connect'),
                              ('GET', '/api/slack/threads'), ('GET', '/api/slack/updates?after=0'),
                              ('GET', '/api/slack/threads/1769767200.000001'),
                              ('POST', '/api/slack/threads/1769767200.000001'),
                              ('GET', '/api/slack/threads/1769767200.000001/composer')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                handler.headers = {'Host': '127.0.0.1:4393', 'Cookie': f'inbox_session={inbox.session}',
                                   'Origin': 'http://127.0.0.1:4391'}
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        # Nothing else changes: the session route is still here.
        handler.command, handler.path = 'GET', '/api/session'
        handler.headers = {'Host': '127.0.0.1:4393'}
        with patch.object(handler, 'respond') as response:
            handler.route()
        self.assertEqual(response.call_args.args[0], 200)
        # /api/bridges has no Slack entry.
        self.assertNotIn('slack', inbox.hub.snapshot()['bridges'])

    def test_every_dot_route_and_status_is_left_to_clovys_core(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native')
        self.assertNotIn('dot', inbox.connections(force=True)['statuses'])
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        for command, path in [('GET', '/api/messages/dot'), ('POST', '/api/messages/dot-' + 'a' * 24),
                              ('GET', '/api/dot/updates'), ('POST', '/api/dot/accounts/dot/remove'),
                              ('POST', '/api/dot/native/start'), ('POST', '/api/dot/native/device/start'),
                              ('GET', '/api/dot/activity'), ('GET', '/api/dot/archive'),
                              ('GET', '/api/dot-' + 'b' * 24 + '/older'), ('POST', '/api/dot/card'),
                              ('POST', '/api/dot/file'), ('GET', '/api/dot/profile'), ('GET', '/api/dot/inspector'),
                              ('POST', '/api/dot/computer/wake'), ('POST', '/api/dot/voice/start'),
                              ('GET', '/api/dot/avatar/' + 'c' * 64), ('GET', '/api/dot/working-status'),
                              ('GET', '/api/dot-character/entry'), ('GET', '/api/dot-character/9f/frame.html'),
                              ('GET', '/api/dot-characters/alfred.png')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                handler.headers = {'Host': '127.0.0.1:4393', 'X-Mossline-Native': 'native',
                                   'Cookie': f'inbox_session={inbox.session}', 'Origin': 'http://127.0.0.1:4391'}
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        # The rest of the service still answers.
        handler.command, handler.path = 'GET', '/api/session'
        with patch.object(handler, 'respond') as response:
            handler.route()
        self.assertEqual(response.call_args.args[0], 200)
        handler.command, handler.path = 'GET', '/api/status'
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertNotIn('dot', reply.call_args.args[0]['statuses'])

    def test_second_loopback_frontend_gets_a_session_and_requires_exact_write_origin(self):
        frontend = 'http://127.0.0.1:1421'
        inbox = Inbox('http://127.0.0.1:4391', frontend)
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'GET'
        handler.path = '/api/session'
        handler.headers = {'Host': '127.0.0.1:4391'}
        with patch.object(handler, 'respond') as response:
            handler.route()
            self.assertEqual(response.call_args.args[0], 200)
            self.assertIn(inbox.session, response.call_args.kwargs['Set_Cookie'])
            self.assertIn('HttpOnly', response.call_args.kwargs['Set_Cookie'])
        handler.command = 'POST'
        handler.path = '/api/system/microphone-access'
        handler.headers.update(Cookie=f'inbox_session={inbox.session}')
        opened = []
        inbox.open_url = opened.append
        with patch.object(handler, 'read_body', return_value={}), \
                patch('inbox_server.sys.platform', 'darwin'), \
                patch.object(handler, 'json') as response:
            handler.headers['Origin'] = 'http://127.0.0.1:1422'
            handler.route()
            self.assertEqual(response.call_args.args[1], 403)
            self.assertEqual(opened, [])
            handler.headers['Origin'] = frontend
            handler.route()
            self.assertEqual(len(opened), 1)
            self.assertEqual(response.call_args.args, ({'ok': True},))

    def test_apple_messages_and_beeper_are_not_served_here_and_status_keeps_its_base_shape(self):
        inbox = Inbox('http://127.0.0.1:4391')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.headers = {'Host': '127.0.0.1:4391', 'Cookie': f'inbox_session={inbox.session}',
                           'Origin': 'http://127.0.0.1:4391'}
        for command, path in [('GET', '/api/messages/instinct'), ('POST', '/api/messages/fo'),
                              ('GET', '/api/messages/boardy/attachments/1'),
                              ('POST', '/api/messages/boardy/attachments/1/open'),
                              ('POST', '/api/target/fo'), ('POST', '/api/system/full-disk-access'),
                              ('GET', '/oauth/callback'), ('GET', '/connect/beeper'),
                              ('POST', '/api/disconnect/beeper')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        handler.command, handler.path = 'GET', '/api/status?refresh=1'
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertEqual(reply.call_args.args, ({'statuses': {}, 'beeper': 'unauthorized'},))


if __name__ == '__main__':
    unittest.main()
