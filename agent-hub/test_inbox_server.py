from contextlib import closing
from email.message import Message
from io import BytesIO
from pathlib import Path
import plistlib
import sqlite3
import tempfile
import unittest
import unittest.mock
from unittest.mock import MagicMock, patch
from urllib.parse import parse_qs, urlsplit

from inbox_server import Handler, Inbox, InboxError
from messages_mac import URL_BALLOON, MacMessages, MessagesError, attributed_text, rich_link


def chat(identifier, name, *, account='imessage', phone=None):
    return {'id': identifier, 'accountID': account, 'type': 'single', 'title': name,
            'participants': {'items': [{'fullName': name, 'phoneNumber': phone, 'isSelf': False}]}}


class InboxTests(unittest.TestCase):
    def setUp(self):
        self.inbox = Inbox('http://127.0.0.1:4391')
        self.inbox.token = 'test-only'
        self.calls = []

    def beeper(self, url, **kwargs):
        self.calls.append((url, kwargs))
        path = urlsplit(url).path
        if path == '/v1/accounts':
            # A ChatGPT Dots account in Beeper is ignored: Clovy's core serves Dot.
            return [{'accountID': 'imessage', 'network': 'iMessage', 'status': 'connected'},
                    {'accountID': 'dots', 'network': 'ChatGPT Dots', 'status': 'connected'}]
        if path == '/v1/chats/search':
            needle = parse_qs(urlsplit(url).query)['query'][0]
            results = {
                'instinct': [chat('safe-instinct', 'Instinct'), chat('other-network', 'Instinct', account='slack')],
                'fo': [chat('someone-else', 'Foobar')],
                '+15555550123': [chat('safe-fo', 'Fo', phone='+1 (555) 555-0123')],
            }
            return {'items': results.get(needle, [])}
        if path.endswith('/messages'):
            return {'items': [
                {'id': 'reply', 'text': 'Accepted', 'timestamp': '2026-12-02T00:01:00Z'},
                {'id': 'out', 'text': 'Hello', 'isSender': True, 'timestamp': '2026-12-02T00:00:00Z'},
                {'id': 'deleted', 'text': 'hidden', 'isDeleted': True},
            ]}
        raise AssertionError(path)

    def test_routes_unique_chat_and_filters_history(self):
        with patch('inbox_server.beeper', self.beeper):
            statuses = self.inbox.connections()['statuses']
            self.assertTrue(statuses['instinct']['ready'])
            self.assertNotIn('dot', statuses)
            self.assertFalse(statuses['fo']['ready'])
            self.assertEqual([m['id'] for m in self.inbox.conversation('instinct')], ['out', 'reply'])
            self.inbox.send('instinct', ' Test only ')
            self.assertEqual(self.calls[-1], ('/v1/chats/safe-instinct/messages', {'token': 'test-only', 'data': {'text': 'Test only'}}))
            with self.assertRaises(InboxError):
                self.inbox.send('fo', 'Do not send')

    def test_fo_phone_matches_only_the_exact_existing_chat(self):
        self.inbox.fo_contact = '+15555550123'
        with patch('inbox_server.beeper', self.beeper):
            self.assertTrue(self.inbox.connections()['statuses']['fo']['ready'])
            self.inbox.send('fo', 'Fo only')
            self.assertEqual(self.calls[-1][0], '/v1/chats/safe-fo/messages')

    def test_duplicates_are_never_routed(self):
        duplicate = {'items': [chat('a', 'Instinct'), chat('b', 'Instinct')]}
        with patch('inbox_server.beeper', return_value=duplicate):
            self.assertIsNone(self.inbox.search_imessage('instinct', ['imessage']))

    def test_invalid_oauth_state_never_exchanges_a_code(self):
        with patch('inbox_server.beeper') as request:
            with self.assertRaises(InboxError):
                self.inbox.finish_connection({'code': ['invalid'], 'state': ['wrong']})
            request.assert_not_called()

    def test_preview_assets_serve_without_provider_access(self):
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': self.inbox})()
        handler.command = 'GET'
        handler.headers = {'Host': '127.0.0.1:4391'}
        with patch.object(handler, 'respond') as response, patch('inbox_server.beeper') as provider:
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
            provider.assert_not_called()

    def test_the_built_window_is_served_from_the_static_dir(self):
        # Every packaged build passes --static-dir; loading / must serve dist/index.html.
        import tempfile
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

    def test_every_fo_account_route_is_left_to_clovys_core_and_the_imessage_fo_stays(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        for command, path in [('GET', '/api/fo/history'), ('POST', '/api/fo/chats'),
                              ('POST', '/api/fo/chats/fo-Ab_c-1/pin'), ('POST', '/api/fo/route'),
                              ('POST', '/api/fo/signout'), ('POST', '/api/fo/accounts/primary/remove'),
                              ('GET', '/api/fo/inspector'), ('POST', '/api/fo/native/start'),
                              ('POST', '/api/fo/native/finish'), ('GET', '/api/messages/fo-Ab_c-1'),
                              ('POST', '/api/messages/fo-Ab_c-1')]:
            with self.subTest(path=path):
                handler.command, handler.path = command, path
                handler.headers = {'Host': '127.0.0.1:4393', 'X-Mossline-Native': 'native',
                                   'Cookie': f'inbox_session={inbox.session}', 'Origin': 'http://127.0.0.1:4391'}
                with patch.object(handler, 'json') as reply:
                    handler.route()
                self.assertEqual(reply.call_args.args, ({'error': 'This inbox route does not exist.'}, 404))
        # The iMessage Fo is still served here.
        inbox.mac_messages = MagicMock()
        inbox.mac_messages.history.return_value = [{'id': '1', 'text': 'Hi', 'self': True, 'timestamp': None}]
        handler.command, handler.path = 'GET', '/api/messages/fo'
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertEqual(reply.call_args.args[0][0]['text'], 'Hi')
        # /api/bridges has no Fo entry.
        self.assertNotIn('fo', inbox.hub.snapshot()['bridges'])

    def test_no_slack_leaves_every_slack_route_to_clovys_core_and_changes_nothing_else(self):
        import inbox_server
        with patch.object(inbox_server, 'SlackDirect') as direct:
            self.assertIsNone(inbox_server.make_slack('native', '127.0.0.1:4391', no_slack=True))
            direct.assert_not_called()
            self.assertIs(inbox_server.make_slack('native', '127.0.0.1:4391'), direct.return_value)
            direct.assert_called_once_with(core='127.0.0.1:4391', key='native')
            self.assertIsNone(inbox_server.make_slack(None, None))
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native', slack=None)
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
        # Nothing else changes: the session route and the Instinct and Fo chats are still here.
        handler.command, handler.path = 'GET', '/api/session'
        handler.headers = {'Host': '127.0.0.1:4393'}
        with patch.object(handler, 'respond') as response:
            handler.route()
        self.assertEqual(response.call_args.args[0], 200)
        inbox.mac_messages = MagicMock()
        inbox.mac_messages.history.return_value = [{'id': '1', 'text': 'Hi', 'self': True, 'timestamp': None}]
        handler.command, handler.path = 'GET', '/api/messages/fo'
        handler.headers = {'Host': '127.0.0.1:4393', 'X-Mossline-Native': 'native',
                           'Cookie': f'inbox_session={inbox.session}', 'Origin': 'http://127.0.0.1:4391'}
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertEqual(reply.call_args.args[0][0]['text'], 'Hi')
        # Without the flag, a Slack connector exists and its status is on /api/bridges.
        with_slack = Inbox('http://127.0.0.1:4391', slack=MagicMock())
        self.assertIn('slack', with_slack.hub.snapshot()['bridges'])
        self.assertNotIn('slack', inbox.hub.snapshot()['bridges'])

    def test_every_dot_route_and_status_is_left_to_clovys_core(self):
        inbox = Inbox('http://127.0.0.1:4391', internal_host='127.0.0.1:4393',
                      native_key='native')
        inbox.token = 'test-only'
        with patch('inbox_server.beeper', side_effect=self.beeper):
            statuses = inbox.connections(force=True)['statuses']
        self.assertFalse([agent for agent in statuses if agent.startswith('dot')])
        inbox.token = None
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
        handler.path = '/api/messages/fo'
        handler.headers.update(Cookie=f'inbox_session={inbox.session}')
        with patch.object(handler, 'read_body', return_value={'text': 'Test only'}), \
                patch.object(inbox, 'send', return_value={'queued': False}) as send, \
                patch.object(handler, 'json') as response:
            handler.headers['Origin'] = 'http://127.0.0.1:1422'
            handler.route()
            self.assertEqual(response.call_args.args[1], 403)
            send.assert_not_called()
            handler.headers['Origin'] = frontend
            handler.route()
            send.assert_called_once_with('fo', 'Test only')
            self.assertEqual(response.call_args.args, ({'queued': False},))


class MacMessagesTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.database = root / 'chat.db'
        self.targets = root / 'targets.json'
        with closing(sqlite3.connect(self.database)) as db, db:
            db.executescript("""
                CREATE TABLE chat (guid TEXT, style INTEGER, service_name TEXT);
                CREATE TABLE handle (id TEXT);
                CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
                CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, date INTEGER,
                    is_from_me INTEGER, cache_has_attachments INTEGER, service TEXT,
                    associated_message_type INTEGER, item_type INTEGER);
                INSERT INTO chat VALUES ('fo-chat',45,'iMessage'), ('private',45,'iMessage'),
                    ('sms',45,'SMS'), ('group',43,'iMessage');
                INSERT INTO handle VALUES ('+15555550123'), ('+15555550124');
                INSERT INTO chat_handle_join VALUES (1,1), (2,2), (3,1), (4,1), (4,2);
                INSERT INTO message VALUES ('test', 'Recent Fo message',NULL,1000000000,1,0,'iMessage',0,0),
                    ('unrelated','Unrelated message',NULL,2000000000,0,0,'iMessage',0,0),
                    ('reaction','Reaction',NULL,4000000000,0,0,'iMessage',2000,0);
                INSERT INTO chat_message_join VALUES (1,1), (2,2), (1,3);
            """)
        self.connector = MacMessages(self.database, self.targets)

    def test_linked_chat_survives_restart_and_syncs_new_rows(self):
        self.connector.link('fo', '+15555550123')
        reopened = MacMessages(self.database, self.targets)
        self.assertIsNone(reopened.check(('fo',))['fo'])
        self.assertEqual([row['id'] for row in reopened.history('fo')], ['test'])
        with closing(sqlite3.connect(self.database)) as db, db:
            db.execute("INSERT INTO message VALUES ('reply',NULL,?,3000000000,0,1,'iMessage',0,0)",
                       (b'\x04\x0bstreamtyped\x81\x84\x08NSString\x01+\x05Hello',))
            db.execute('INSERT INTO chat_message_join VALUES (1,4)')
        newest = reopened.history('fo')[-1]
        self.assertEqual(newest, {'id': 'reply', 'text': 'Hello', 'self': False,
                                 'timestamp': '2001-01-01T00:00:03+00:00', 'attachment': True})
        with self.assertRaises(MessagesError):
            reopened.history('instinct')
        with self.assertRaises(MessagesError):
            reopened.link('instinct', '+15555550123')

    def test_tapbacks_attach_to_their_message_and_removals_take_them_off(self):
        self.connector.link('fo', '+15555550123')
        with closing(sqlite3.connect(self.database)) as db, db:
            db.executescript("""
                ALTER TABLE message ADD COLUMN associated_message_guid TEXT;
                ALTER TABLE message ADD COLUMN associated_message_emoji TEXT;
                INSERT INTO message VALUES ('second','Second',NULL,1500000000,1,0,'iMessage',0,0,NULL,NULL),
                    ('eyes',NULL,NULL,1600000000,0,0,'iMessage',2006,0,'p:0/test','👀'),
                    ('check',NULL,NULL,1700000000,0,0,'iMessage',2006,0,'p:0/test','✅'),
                    ('liked',NULL,NULL,1800000000,0,0,'iMessage',2001,0,'p:0/second',NULL),
                    ('mine',NULL,NULL,1810000000,1,0,'iMessage',2000,0,'p:0/second',NULL),
                    ('unliked',NULL,NULL,1900000000,0,0,'iMessage',3001,0,'p:0/second',NULL),
                    ('sticker',NULL,NULL,1950000000,0,0,'iMessage',2007,0,'p:0/test',NULL);
                INSERT INTO chat_message_join VALUES (1,4), (1,5), (1,6), (1,7), (1,8), (1,9), (1,10);
            """)
        history = self.connector.history('fo')
        self.assertEqual([row['id'] for row in history], ['test', 'second'])
        self.assertEqual(history[0]['reactions'], [{'emoji': '✅', 'self': False}])
        self.assertEqual(history[1]['reactions'], [{'emoji': '❤️', 'self': True}])

    def test_link_previews_and_attachments_come_with_their_message(self):
        self.connector.link('fo', '+15555550123')
        folder = self.database.parent / 'Attachments'
        folder.mkdir()
        (folder / 'deck.pdf').write_bytes(b'%PDF-1.4')
        (folder / 'photo.png').write_bytes(b'\x89PNG\r\n\x1a\n' + b'0' * 16)
        outside = self.database.parent / 'secret.png'
        outside.write_bytes(b'\x89PNG\r\n\x1a\n')
        UID = plistlib.UID
        payload = plistlib.dumps({
            '$archiver': 'NSKeyedArchiver', '$version': 100000, '$top': {'root': UID(1)},
            '$objects': [
                '$null',
                {'richLinkMetadata': UID(2), 'richLinkIsPlaceholder': False},
                {'URL': UID(3), 'title': UID(5), 'siteName': UID(6), 'image': UID(7)},
                {'NS.relative': UID(4)}, 'https://example.com/talk', 'Talk structure', 'Gemini',
                {'richLinkImageAttachmentSubstituteIndex': 0},
            ],
        }, fmt=plistlib.FMT_BINARY)
        with closing(sqlite3.connect(self.database)) as db, db:
            db.executescript(f"""
                ALTER TABLE message ADD COLUMN balloon_bundle_id TEXT;
                ALTER TABLE message ADD COLUMN payload_data BLOB;
                CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT,
                    total_bytes INTEGER, uti TEXT, hide_attachment INTEGER);
                CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
                INSERT INTO attachment VALUES
                    ('{folder}/deck.pdf','application/pdf','deck.pdf',8,'com.adobe.pdf',0),
                    ('{folder}/photo.png','image/png','photo.png',24,'public.png',0),
                    ('{folder}/x.pluginPayloadAttachment',NULL,'x.pluginPayloadAttachment',0,'dyn.abc',0),
                    ('{outside}','image/png','secret.png',8,'public.png',0);
                INSERT INTO message_attachment_join VALUES (4,1), (5,2), (6,3), (7,4);
            """)
            db.execute("INSERT INTO message VALUES ('deck','',NULL,1100000000,0,1,'iMessage',0,0,NULL,NULL),"
                       "('photo','',NULL,1200000000,0,1,'iMessage',0,0,NULL,NULL),"
                       "('link','https://example.com/t',NULL,1300000000,1,1,'iMessage',0,0,?,?),"
                       "('escape','',NULL,1400000000,0,1,'iMessage',0,0,NULL,NULL)",
                       (URL_BALLOON, payload))
            db.execute('INSERT INTO chat_message_join VALUES (1,4), (1,5), (1,6), (1,7), (2,2)')
        history = {row['id']: row for row in self.connector.history('fo')}
        self.assertEqual(history['deck']['attachments'],
                         [{'id': '1', 'name': 'deck.pdf', 'mime': 'application/pdf', 'size': 8}])
        self.assertEqual(history['link']['link'], {'url': 'https://example.com/talk', 'title': 'Talk structure',
                                                   'site': 'Gemini', 'image': '3'})
        self.assertNotIn('attachment', history['link'])
        self.assertNotIn('attachments', history['link'])
        self.assertEqual(self.connector.attachment_image('fo', '2')[0], 'image/png')
        self.assertEqual(self.connector.attachment_path('fo', '1')[0].name, 'deck.pdf')
        for agent, attachment in (('fo', '4'), ('fo', '99'), ('fo', '1; rm'), ('boardy', '1')):
            with self.assertRaises(MessagesError):
                self.connector.attachment_path(agent, attachment)
        with patch('messages_mac.subprocess.run', return_value=MagicMock(returncode=0)) as run:
            self.assertEqual(self.connector.open_attachment('fo', '1'), {'opened': True})
            self.assertEqual(run.call_args.args[0], ['/usr/bin/open', str((folder / 'deck.pdf').resolve())])
        self.assertIsNone(rich_link(b'not a plist'))

    def test_inline_replies_carry_the_message_they_answer_from_the_same_chat_only(self):
        self.connector.link('fo', '+15555550123')
        with closing(sqlite3.connect(self.database)) as db, db:
            db.executescript("""
                ALTER TABLE message ADD COLUMN thread_originator_guid TEXT;
                INSERT INTO message VALUES ('answer','Here you go',NULL,1100000000,0,0,'iMessage',0,0,'test'),
                    ('sneaky','Reply',NULL,1200000000,0,0,'iMessage',0,0,'unrelated');
                INSERT INTO chat_message_join VALUES (1,4), (1,5);
            """)
        history = {row['id']: row for row in self.connector.history('fo')}
        self.assertEqual(history['answer']['replyTo'],
                         {'id': 'test', 'self': True, 'text': 'Recent Fo message'})
        self.assertNotIn('replyTo', history['sneaky'])

    def test_messages_without_disk_access_say_needs_access(self):
        connector = MagicMock()
        connector.check.side_effect = MessagesError('Allow Full Disk Access.', needs_access=True)
        inbox = Inbox('http://127.0.0.1:4391', mac_messages=connector)
        instinct = inbox.connections()['statuses']['instinct']
        self.assertIs(instinct['needsAccess'], True)
        self.assertFalse(instinct['ready'])

    def test_unreadable_messages_database_says_needs_access(self):
        with patch('messages_mac.sqlite3.connect',
                   side_effect=sqlite3.OperationalError('authorization denied')):
            with self.assertRaises(MessagesError) as raised:
                self.connector.check(['fo'])
        self.assertTrue(raised.exception.needs_access)

    def test_unlinked_messages_chat_does_not_say_needs_access(self):
        inbox = Inbox('http://127.0.0.1:4391', mac_messages=self.connector)
        boardy = inbox.connections()['statuses']['boardy']
        self.assertTrue(boardy['canLink'])
        self.assertNotIn('needsAccess', boardy)

    def test_full_disk_access_route_needs_session_and_origin(self):
        opened = []
        inbox = Inbox('http://127.0.0.1:4391', mac_messages=self.connector,
                      open_url=opened.append)
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/system/full-disk-access'
        handler.headers = Message()
        for key, value in {'Host': '127.0.0.1:4391', 'Origin': 'http://evil.example',
                           'Cookie': f'inbox_session={inbox.session}',
                           'Content-Type': 'application/json', 'Content-Length': '2'}.items():
            handler.headers[key] = value
        handler.rfile = BytesIO(b'{}')
        with patch.object(handler, 'json') as reply:
            handler.route()
            self.assertEqual(reply.call_args.args[1], 403)
            self.assertEqual(opened, [])
            handler.rfile = BytesIO(b'{}')
            handler.headers.replace_header('Origin', inbox.origin)
            handler.route()
            reply.assert_called_with({'ok': True})
        self.assertEqual(opened, ['x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'])

    def test_boardy_links_and_routes_to_its_own_direct_imessage_chat(self):
        with closing(sqlite3.connect(self.database)) as db, db:
            db.executescript("""
                INSERT INTO chat VALUES ('boardy-chat',45,'iMessage');
                INSERT INTO handle VALUES ('+15555550125');
                INSERT INTO chat_handle_join VALUES (5,3);
                INSERT INTO message VALUES ('boardy-reply','Boardy reply',NULL,5000000000,0,0,'iMessage',0,0);
                INSERT INTO chat_message_join VALUES (5,4);
            """)
        self.connector.link('fo', '+15555550123')
        inbox = Inbox('http://127.0.0.1:4391', mac_messages=self.connector)
        self.assertTrue(inbox.connections()['statuses']['boardy']['canLink'])
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.path = '/api/target/boardy'
        handler.command = 'POST'
        handler.headers = {'Host': '127.0.0.1:4391', 'Origin': inbox.origin,
                           'Cookie': f'inbox_session={inbox.session}'}
        with patch.object(handler, 'read_body', return_value={'contact': '+1 (555) 555-0125'}), \
                patch.object(handler, 'json') as response:
            handler.route()
            response.assert_called_once_with({'saved': True})
        self.assertTrue(inbox.connections()['statuses']['boardy']['ready'])
        self.assertEqual([item['id'] for item in inbox.conversation('boardy')], ['boardy-reply'])
        self.assertEqual([item['id'] for item in inbox.conversation('fo')], ['test'])
        with patch('messages_mac.subprocess.run', return_value=MagicMock(returncode=0)) as run:
            self.assertEqual(inbox.send('boardy', 'Hello'), {'queued': False})
            self.assertEqual(run.call_args.args[0][-2:], ['Hello', 'boardy-chat'])
            script = run.call_args.kwargs['input']
            self.assertIn('if not (application id "com.apple.MobileSMS" is running)', script)
            self.assertLess(script.index('/usr/bin/open -g -j -b'), script.index(' to send '))

    def test_ambiguous_chat_blocks_delivery(self):
        self.connector.link('fo', '+15555550123')
        with closing(sqlite3.connect(self.database)) as db, db:
            db.execute("INSERT INTO chat VALUES ('duplicate',45,'iMessage')")
            db.execute('INSERT INTO chat_handle_join VALUES (5,1)')
        with patch('messages_mac.subprocess.run') as send, self.assertRaises(MessagesError):
            self.connector.send('fo', 'Never sent')
        send.assert_not_called()

    def test_attributed_text_accepts_long_utf8_and_invalid_data(self):
        sample = 'A fresh reply 🌿' * 24
        encoded = sample.encode()
        header = b'\x04\x0bstreamtyped\x81\x84\x08NSString\x01+'
        # Real macOS NSArchiver streamtyped uses 0x81 + uint16 LE for 128..65535 bytes, 0x82 + uint32 LE above.
        self.assertEqual(attributed_text(header + b'\x81' + len(encoded).to_bytes(2, 'little') + encoded),
                         sample)
        self.assertEqual(attributed_text(header + b'\x82' + len(encoded).to_bytes(4, 'little') + encoded),
                         sample)
        self.assertEqual(attributed_text(header + b'\x81\x01'), '')
        self.assertEqual(attributed_text(header + b'\x82\x01\x00'), '')


if __name__ == '__main__':
    unittest.main()
