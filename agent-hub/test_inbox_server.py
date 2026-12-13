import base64
from contextlib import closing
from email.message import Message
from io import BytesIO
import json
from pathlib import Path
import plistlib
import sqlite3
import tempfile
import time
import unittest
import unittest.mock
from unittest.mock import MagicMock, patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit

from grok_nuncio import cached_entry
from inbox_server import Handler, Inbox, InboxError, grok_messages
from dot_chatgpt import Refusal
from dot_matrix import BOT, OWNER, DotConversation, DotError, DotMatrix, fresh_sync, message_from_event, route_of
from grok_nuncio import GrokError, Nuncio
from messages_mac import URL_BALLOON, MacMessages, MessagesError, attributed_text, rich_link


def chat(identifier, name, *, account='imessage', phone=None):
    return {'id': identifier, 'accountID': account, 'type': 'single', 'title': name,
            'participants': {'items': [{'fullName': name, 'phoneNumber': phone, 'isSelf': False}]}}


class InboxTests(unittest.TestCase):
    def setUp(self):
        self.inbox = Inbox('http://127.0.0.1:4391', None, None)
        self.inbox.token = 'test-only'
        self.calls = []

    def beeper(self, url, **kwargs):
        self.calls.append((url, kwargs))
        path = urlsplit(url).path
        if path == '/v1/accounts':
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
        if path == '/v1/chats':
            return {'items': [chat('safe-dot', 'My Dot', account='dots')]}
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
            self.assertTrue(statuses['dot']['ready'])
            self.assertFalse(statuses['fo']['ready'])
            self.assertEqual([m['id'] for m in self.inbox.conversation('instinct')], ['out', 'reply'])
            self.inbox.send('dot', ' Test only ')
            self.assertEqual(self.calls[-1], ('/v1/chats/safe-dot/messages', {'token': 'test-only', 'data': {'text': 'Test only'}}))
            with self.assertRaises(InboxError):
                self.inbox.send('fo', 'Do not send')

    def test_dot_multipart_upload_preserves_bytes_and_sends_file_with_caption_to_selected_account(self):
        alternate = 'dot-' + 'a' * 24
        target = DotConversation(Path('/unused'), route=alternate, token='test-token')
        target.account = 'second'
        target.room = '!second:mossline.localhost'
        dot = MagicMock()
        dot.conversation.return_value = target
        inbox = Inbox('http://127.0.0.1:4391', None, None, dot=dot)
        payload = b'\x00\xff\r\n\n\rfile data'
        multipart = (
            b'--test-boundary\r\nContent-Disposition: form-data; name="text"\r\n\r\nCheck this\r\n'
            b'--test-boundary\r\nContent-Disposition: form-data; name="file"; filename="report.txt"\r\n'
            b'Content-Type: text/plain\r\n\r\n' + payload + b'\r\n--test-boundary--\r\n'
        )
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/messages/' + alternate
        handler.headers = Message()
        for key, value in {
            'Host': '127.0.0.1:4391',
            'Origin': inbox.origin,
            'Cookie': f'inbox_session={inbox.session}',
            'Content-Type': 'multipart/form-data; boundary=test-boundary',
            'Content-Length': str(len(multipart)),
        }.items():
            handler.headers[key] = value
        handler.rfile = BytesIO(multipart)
        with patch('dot_matrix.request', side_effect=[{'content_uri': 'mxc://test/report'}, {}]) as api, \
                patch.object(handler, 'json') as response:
            handler.route()
            response.assert_called_once_with({'queued': False})
            dot.conversation.assert_called_once_with(alternate)
            upload, send = api.call_args_list
            self.assertTrue(upload.args[0].endswith('/_matrix/media/v3/upload?filename=report.txt'))
            self.assertEqual(upload.kwargs, {
                'token': 'test-token', 'body': payload, 'content_type': 'text/plain',
                'method': 'POST', 'timeout': 45,
            })
            self.assertIn('/rooms/%21second%3Amossline.localhost/send/m.room.message/', send.args[0])
            self.assertEqual(send.kwargs['body'], {
                'msgtype': 'm.file', 'body': 'Check this', 'filename': 'report.txt',
                'url': 'mxc://test/report', 'info': {'mimetype': 'text/plain', 'size': len(payload)},
            })

        handler.path = '/api/messages/grok'
        with patch.object(handler, 'read_attachment') as read, patch.object(handler, 'json') as response:
            handler.route()
            response.assert_called_once_with({'error': 'This connection does not support sending attachments.'}, 415)
            read.assert_not_called()

    def test_grok_inspector_route_reads_the_bot_from_the_query(self):
        nuncio = MagicMock()
        nuncio.inspector.return_value = {'routines': []}
        inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=nuncio)
        route = 'grok-22222222-2222-2222-2222-222222222222'
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'GET'
        handler.path = f'/api/grok/inspector?agent={route}'
        handler.headers = {'Host': '127.0.0.1:4391', 'Cookie': f'inbox_session={inbox.session}'}
        with patch.object(handler, 'json') as reply:
            handler.route()
        nuncio.inspector.assert_called_once_with(route)
        self.assertEqual(reply.call_args.args, ({'routines': []},))

    def test_grok_attachment_uses_the_exact_bot_and_retains_the_file_name_in_history(self):
        with tempfile.TemporaryDirectory() as scratch:
            first = '11111111-1111-1111-1111-111111111111'
            second = '22222222-2222-2222-2222-222222222222'
            connector = Nuncio('/unused', cache_path=Path(scratch) / 'cache.json')
            connector.node = 'node'
            connector.agent = first
            connector.bots = {first: 'First', second: 'Second'}
            inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=connector)
            route = f'grok-{second}'
            with patch('grok_nuncio.subprocess.run') as run:
                run.return_value = MagicMock(returncode=0, stdout=b'{"queued":false}')
                receipt = inbox.send(route, '', ('file.txt', 'text/plain', b'data'))
                header, data = run.call_args.kwargs['input'].split(b'\n', 1)
                params = json.loads(header)
                self.assertEqual(receipt, {'queued': False, 'sentMessageId': params['messageId']})
                self.assertEqual(data, b'data')
                self.assertEqual(params['agentId'], second)
            with connector.lock:
                connector.save_transcript(second, {'generation': '0'}, [{
                    'entryId': 'entry', 'seq': '1', 'kind': 'user-message',
                    'content': 'file.txt', 'clientNonce': params['messageId'],
                }])
            sent = inbox.conversation(route)[0]
            self.assertEqual(sent['attachmentName'], 'file.txt')
            self.assertEqual(sent['clientNonce'], receipt['sentMessageId'])
            self.assertFalse(any('someone-else/messages' in url for url, _ in self.calls))

    def test_grok_profile_edits_the_exact_bot_and_updates_the_roster(self):
        first = '11111111-1111-1111-1111-111111111111'
        second = '22222222-2222-2222-2222-222222222222'
        connector = Nuncio('/unused')
        connector.node = 'node'
        connector.agent = first
        connector.bots = {first: 'First', second: 'Second'}
        saved = {'name': 'Scout', 'avatarShape': 'hex', 'avatarColor': 'violet',
                 'profile': {'shape': 'hex', 'color': '#9159fe'}}
        with patch('grok_nuncio.subprocess.run') as run:
            run.return_value = MagicMock(returncode=0, stdout=json.dumps(saved).encode())
            self.assertEqual(connector.profile(f'grok-{second}', {'name': 'Scout', 'avatarShape': 'hex',
                                                                   'avatarColor': 'violet', 'other': 'x'}), saved)
            self.assertEqual(json.loads(run.call_args.kwargs['input']),
                             {'agentId': second, 'name': 'Scout', 'avatarShape': 'hex', 'avatarColor': 'violet'})
            for bad in ({}, {'name': 4}, {'other': 'x'}):
                with self.assertRaises(GrokError):
                    connector.profile('grok', bad)
            self.assertEqual(run.call_count, 1)
            run.return_value = MagicMock(returncode=1, stdout=b'{"error":"Unknown Grok avatar shape."}')
            with self.assertRaisesRegex(GrokError, 'Unknown Grok avatar shape'):
                connector.profile('grok', {'avatarShape': 'star'})
        self.assertEqual(connector.bots[second], 'Scout')
        self.assertEqual(connector.feed[second]['profile'], saved['profile'])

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

    def test_grok_transcript_and_queued_send(self):
        rows = {'entries': [
            {'kind': 'user-message', 'entryId': 'out', 'content': 'hi', 'timestampMs': 15, 'clientNonce': 'message-id'},
            {'kind': 'reply', 'entryId': 'in', 'reply': {'type': 'text', 'content': 'hello'}},
            {'kind': 'unknown', 'entryId': 'private', 'raw': {'body': 'unclassified'}},
        ]}
        receipt = {'queued': True, 'sentMessageId': 'message-id'}
        with patch.object(self.inbox, 'grok', side_effect=[rows, receipt]) as cli:
            history = self.inbox.conversation('grok')
            self.assertEqual([(m['id'], m['self']) for m in history], [('out', True), ('in', False)])
            self.assertEqual(history[0]['clientNonce'], receipt['sentMessageId'])
            self.assertEqual(self.inbox.send('grok', '--example'), receipt)
            cli.assert_called_with('send', '--', '--example', route='grok')

    def test_grok_formats_only_leading_nuncio_headers_on_outgoing_messages(self):
        caption = '[First draft] Here is the follow-up.\n\nSecond line.'
        headers = [
            '[Runtime: Codex · Session: codex:session-1 · Job: abc12345] ',
            '[Project: Agent Hub · Runtime: Codex · Job: abc12345] ',
        ]
        for header in headers:
            raw = header + caption
            outgoing, incoming = grok_messages([
                {'kind': 'user-message', 'entryId': 'sent', 'clientNonce': 'nonce', 'content': raw},
                {'kind': 'assistant-message', 'entryId': 'reply', 'content': raw},
            ])
            self.assertEqual(outgoing['text'], raw)
            self.assertEqual(outgoing['displayText'], caption)
            self.assertEqual(outgoing['clientNonce'], 'nonce')
            self.assertNotIn('displayText', incoming)

        ordinary = '[Runtime: 15 minutes] How long is left?'
        bubble, = grok_messages([{'kind': 'user-message', 'entryId': 'plain', 'content': ordinary}])
        self.assertEqual(bubble['text'], ordinary)
        self.assertNotIn('displayText', bubble)

    def test_grok_shows_calls_events_cards_files_and_bot_links_without_private_data(self):
        def entry(seq, kind, **fields):
            return {'seq': str(seq), 'entryId': f'e{seq}', 'kind': kind, 'timestampMs': 1796355782760, **fields}

        raw = [
            entry(1, 'assistant-message', content='Rule for you', toAgent={'id': 'research', 'name': 'Research Bot'}),
            entry(2, 'user-message', content='New lead', clientNonce='n2', fromAgent={'id': 'main', 'name': 'Outreach'}),
            entry(3, 'unknown', raw={'kind': 'event', 'event': {
                'type': 'automation-changed', 'action': 'disabled', 'automationId': 'x', 'automationName': 'Daily batch'}}),
            entry(4, 'card', cardType='widget', open=False, message={'type': 'widget', 'widget': {
                'prompt': 'Which first?', 'options': [{'label': 'Reply watch', 'value': 'secret value'}]}}),
            entry(5, 'card', cardType='auto-review-approval', open=False, message={'approval': {
                'cardDescription': 'Send a DM', 'cardTarget': 'Run a script', 'status': 'approved',
                'command': 'PRIVATE SCRIPT', 'fullRequest': 'PRIVATE REQUEST'}}),
            entry(6, 'unknown', raw={'kind': 'notice', 'text': 'A task was stopped.'}),
            entry(7, 'reply', reply={'type': 'attachment', 'url': 'file:///private', 'fileName': 'brief.md'}),
            entry(8, 'user-message', content='What is this?', clientNonce='n8'),
            entry(9, 'unknown', raw={'kind': 'user-attachment', 'file_name': 'photo.jpg', 'clientNonce': 'n8',
                                     'file_path': '/private/photo.jpg', 'author': {'name': 'Private'}}),
            entry(10, 'unknown', raw={'kind': 'user-attachment', 'file_name': 'alone.txt', 'clientNonce': 'n10'}),
            entry(11, 'unknown', raw={'kind': 'voice-call', 'call': {'durationMs': 99890, 'ending': 'hung-up',
                                                                     'description': 'PRIVATE'},
                                      'conversation': {'turns': [{'speaker': 'user', 'text': 'Hello', 'atMs': 1},
                                                                 {'speaker': 'tool', 'text': 'PRIVATE'}]}}),
            entry(12, 'unknown', raw={'kind': 'feedback', 'text': 'PRIVATE'}),
            entry(13, 'card', cardType='connector', open=False, message={'connector': 'PRIVATE'}),
        ]
        cached = [row for row in map(cached_entry, raw) if row]
        self.assertEqual(cached, [row for row in map(cached_entry, cached) if row])
        self.assertNotIn('PRIVATE', json.dumps(cached))
        self.assertNotIn('secret value', json.dumps(cached))
        self.assertNotIn('/private', json.dumps(cached))

        items = {item['id']: item for item in grok_messages(cached, lambda agent: f'grok-{agent}')}
        self.assertEqual(list(items), ['e1', 'e2', 'e3', 'e4', 'e5', 'e6', 'e7', 'e8', 'e10', 'e11'])
        self.assertEqual(items['e1']['to'], {'id': 'grok-research', 'name': 'Research Bot'})
        self.assertEqual(items['e2']['from'], {'id': 'grok-main', 'name': 'Outreach'})
        self.assertFalse(items['e2']['self'])
        self.assertEqual(items['e3']['event'], {'type': 'automation', 'action': 'Paused', 'name': 'Daily batch'})
        self.assertEqual(items['e4']['event'], {'type': 'choice', 'prompt': 'Which first?', 'options': ['Reply watch']})
        self.assertEqual(items['e5']['event'], {'type': 'approval', 'title': 'Send a DM',
                                                'target': 'Run a script', 'status': 'approved'})
        self.assertEqual(items['e6'], {**items['e6'], 'text': 'A task was stopped.', 'event': {'type': 'notice'}})
        self.assertEqual(items['e7']['event'], {'type': 'file', 'name': 'brief.md'})
        self.assertEqual(items['e8']['attachmentNames'], ['photo.jpg'])
        self.assertTrue(items['e10']['self'])
        self.assertEqual(items['e10']['attachmentNames'], ['alone.txt'])
        self.assertEqual(items['e11']['event'], {'type': 'call', 'durationMs': 99890, 'ending': 'hung-up',
                                                 'turns': [{'speaker': 'user', 'text': 'Hello'}]})
        self.assertTrue(all(not item['self'] for key, item in items.items() if 'event' in item))

    def test_grok_open_cards_are_answered_through_the_cli_and_only_when_clovy_may(self):
        main = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/test/grokbot')
        connector.agent = main
        connector.bots = {main: 'Grok Bot'}
        question = {'seq': '5', 'entryId': 'q', 'kind': 'card', 'cardType': 'widget', 'open': True,
                    'message': {'widget': {'prompt': 'Send it?', 'allowCustom': True,
                                           'options': [{'label': 'Send', 'value': 'Send the reply'}]}}}
        approval = {'seq': '6', 'entryId': 'a', 'kind': 'card', 'cardType': 'auto-review-approval', 'open': True,
                    'message': {'approval': {'cardDescription': 'Send a DM', 'cardTarget': 'Run a script',
                                             'command': 'PRIVATE SCRIPT'}}}
        call = {'seq': '7', 'entryId': 'c', 'kind': 'card', 'cardType': 'auto-review-approval', 'open': True,
                'message': {'approval': {'summaryCopy': {'kind': 'phone_call'}, 'command': 'PRIVATE'}}}
        link = {'seq': '8', 'entryId': 'l', 'kind': 'card', 'cardType': 'connector', 'open': True,
                'message': {'connector': 'intent-1'}}
        stepped = {'seq': '4', 'entryId': 's', 'kind': 'card', 'cardType': 'widget', 'open': True,
                   'message': {'widget': {'prompt': 'Weekly plan', 'options': [], 'steps': [
                       {'prompt': 'Cap replies?', 'options': [{'label': 'Yes', 'value': 'Cap at 3', 'style': 'primary'}]},
                       {'prompt': 'Which hooks?', 'multiSelect': True,
                        'options': [{'label': 'A', 'value': 'Hook A'}, {'label': 'B', 'value': 'Hook B'}]},
                       'not a step']}}}
        with connector.lock:
            connector.save_transcript(main, {'generation': '0'}, [question, approval, call, stepped, link])
        self.assertNotIn('PRIVATE', json.dumps(connector.transcripts))
        items = {item['id']: item for item in grok_messages(connector.ordered_entries(connector.transcripts[main]))}
        self.assertEqual(items['q']['event'], {'type': 'ask', 'ask': 'question', 'prompt': 'Send it?', 'multiSelect': False,
                                               'allowCustom': True,
                                               'options': [{'label': 'Send', 'value': 'Send the reply'}]})
        self.assertEqual(items['q']['event']['type'], 'ask')
        self.assertEqual(items['q']['event']['options'], [{'label': 'Send', 'value': 'Send the reply'}])
        self.assertEqual(items['a']['text'], 'Send a DM')
        self.assertEqual(items['c']['text'], 'Place a phone call')
        self.assertEqual(items['l']['text'], 'Connect intent-1')
        self.assertEqual(items['s']['event']['steps'], [
            {'prompt': 'Cap replies?', 'options': [{'label': 'Yes', 'value': 'Cap at 3'}], 'multiSelect': False,
             'allowCustom': False},
            {'prompt': 'Which hooks?', 'options': [{'label': 'A', 'value': 'Hook A'}, {'label': 'B', 'value': 'Hook B'}],
             'multiSelect': True, 'allowCustom': False}])
        passed = grok_messages([link, {'seq': '9', 'entryId': 'r', 'kind': 'reply', 'reply': {'content': 'Done'}}])
        self.assertEqual([item['id'] for item in passed], ['r'])

        with patch('grok_nuncio.subprocess.run') as run:
            connector.resolve_card('grok', 'q', 'answer', '--looks-like-a-flag')
            self.assertEqual(run.call_args.args[0], ['/test/grokbot', 'answer', '--json', '--agent', main,
                                                     '--card', 'q', '--', '--looks-like-a-flag'])
            connector.resolve_card('grok', 'a', 'always')
            self.assertEqual(run.call_args.args[0][1:], ['approve', '--json', '--agent', main, '--card', 'a',
                                                         '--yes', '--always'])
            connector.resolve_card('grok', 'a', 'deny')
            self.assertEqual(run.call_args.args[0][1], 'deny')
            with self.assertRaisesRegex(GrokError, 'too long'):
                connector.resolve_card('grok', 's', 'answer', 'x' * 4001)
            for entry_id, action in (('c', 'approve'), ('l', 'approve'), ('q', 'approve'), ('missing', 'answer')):
                with self.assertRaises(GrokError):
                    connector.resolve_card('grok', entry_id, action, 'x')
            self.assertEqual(run.call_count, 3)

    def test_grok_files_download_only_the_bots_own_files_and_never_run_them(self):
        main = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/test/grokbot')
        connector.node = 'node'
        connector.agent = main
        connector.bots = {main: 'Grok Bot'}
        own = f'file:///home/box/agent-data/agents/{main}/assets/brief.md'
        with connector.lock:
            connector.save_transcript(main, {'generation': '0'}, [
                {'seq': '1', 'entryId': 'md', 'kind': 'reply', 'reply': {'type': 'attachment', 'url': own,
                                                                         'fileName': 'brief.md'}},
                {'seq': '2', 'entryId': 'sh', 'kind': 'reply', 'reply': {
                    'type': 'attachment', 'url': own.replace('brief.md', 'x'), 'fileName': '../run.command'}},
                {'seq': '3', 'entryId': 'other', 'kind': 'reply', 'reply': {
                    'type': 'attachment', 'url': 'file:///home/box/agent-data/agents/someone/assets/a.md',
                    'fileName': 'a.md'}},
            ])
        with tempfile.TemporaryDirectory() as temp, patch('grok_nuncio.FILES', Path(temp)), \
                patch.object(connector, 'read', return_value=b'# Brief') as read:
            opener = MagicMock()
            self.assertEqual(connector.open_file('grok', 'md', opener=opener), {'name': 'brief.md', 'opened': True})
            self.assertEqual(read.call_args.args[0]['path'], own.removeprefix('file://'))
            saved = next(Path(temp).rglob('brief.md'))
            self.assertEqual(saved.read_bytes(), b'# Brief')
            self.assertEqual(opener.call_args_list[0].args[0][:3], ['xattr', '-w', 'com.apple.quarantine'])
            self.assertEqual(opener.call_args_list[1].args[0], ['open', str(saved)])
            self.assertEqual(connector.open_file('grok', 'sh', opener=opener), {'name': '_run.command', 'opened': False})
            self.assertEqual(opener.call_args_list[-1].args[0][:2], ['open', '-R'])
            with self.assertRaises(GrokError):
                connector.open_file('grok', 'other', opener=opener)

    def test_grok_older_history_pages_before_a_seq_and_keeps_rows_for_files(self):
        main = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/test/grokbot')
        connector.node = 'node'
        connector.agent = main
        connector.bots = {main: 'Grok Bot'}
        page = {'more': True, 'entries': [{'seq': '3', 'entryId': 'old', 'kind': 'assistant-message', 'content': 'Old'}]}
        with patch.object(connector, 'read', return_value=json.dumps(page).encode()) as read:
            self.assertEqual(connector.older('grok', '10')['more'], True)
            self.assertEqual(read.call_args.args[0], {'action': 'history', 'agentId': main, 'beforeSeq': '10'})
            with self.assertRaises(GrokError):
                connector.older('grok', '10; rm')
        self.assertEqual(connector.known_row(main, 'old')['content'], 'Old')
        self.assertEqual(grok_messages(connector.older_rows[main].values())[0]['seq'], '3')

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

    def test_behind_clovys_core_it_also_answers_its_own_private_address(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None, internal_host='127.0.0.1:4393')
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

    def test_no_dot_leaves_every_dot_route_and_status_to_clovys_core(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None, internal_host='127.0.0.1:4393',
                      dot_native_key='native', no_dot=True)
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
                              ('GET', '/api/dot/avatar/' + 'c' * 64), ('GET', '/api/dot/working-status')]:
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
        inbox = Inbox('http://127.0.0.1:4391', None, None, frontend)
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
        inbox = Inbox('http://127.0.0.1:4391', None, None, mac_messages=connector)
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
        inbox = Inbox('http://127.0.0.1:4391', None, None, mac_messages=self.connector)
        boardy = inbox.connections()['statuses']['boardy']
        self.assertTrue(boardy['canLink'])
        self.assertNotIn('needsAccess', boardy)

    def test_full_disk_access_route_needs_session_and_origin(self):
        opened = []
        inbox = Inbox('http://127.0.0.1:4391', None, None, mac_messages=self.connector,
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
        inbox = Inbox('http://127.0.0.1:4391', None, None, mac_messages=self.connector)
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


class NewConnectorTests(unittest.TestCase):
    def test_grok_feed_exposes_current_activity_and_preserves_history_on_reconnect(self):
        connector = Nuncio('/test/grokbot')
        connector.agent = 'main'
        connector.bots = {'main': 'Grok Bot', 'research': 'Research Bot'}
        entries = [{'kind': 'assistant-message', 'entryId': 'reply', 'content': 'New reply'}]
        with connector.lock:
            connector.publish('main', {'profile': {'shape': 'blob', 'color': 'black'}, 'activity': 'working'})
            connector.publish('main', {'entries': entries, 'streaming': True})
        event = connector.updates(-1, timeout=0)
        self.assertEqual(event['bots']['grok']['profile'], {'shape': 'blob', 'color': 'black'})
        self.assertEqual(event['bots']['grok']['activity'], 'working')
        self.assertEqual(connector.live_entries(), entries)
        self.assertEqual(connector.updates(event['revision'], timeout=0), {'revision': event['revision']})

        with connector.lock:
            connector.publish('main', {'streaming': False, 'activity': None})
            connector.publish('research', {'activity': 'idle'})
        self.assertEqual(connector.live_entries(), entries)
        bots = connector.updates(event['revision'], timeout=0)['bots']
        self.assertEqual(bots['grok']['entries'], entries)
        self.assertEqual(bots['grok-research'], {'activity': 'idle'})
        self.assertIsNone(connector.live_entries('grok-research'))
        connector.stop()
        self.assertEqual(connector.updates(-1, timeout=0)['bots'], {})

    def test_grok_restores_verified_bots_and_merges_transcript_updates(self):
        def cursor(agent, after, generation='1'):
            return {'agentId': agent, 'generation': generation, 'afterUpdatedSeq': after, 'sessionId': ''}

        def row(seq, content):
            return {'seq': seq, 'kind': 'assistant-message', 'entryId': 'row-' + seq, 'content': content}

        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / 'grok' / 'history.json'
            connector = Nuncio('/test/grokbot', cache_path=path)
            with connector.lock:
                connector.save_transcript('main', cursor('main', '12'), [
                    row('11', 'Original reply'), row('12', 'A second reply'),
                    {'seq': '10', 'kind': 'unknown', 'raw': 'Private tool data'},
                ])
                connector.save_transcript('research', cursor('research', '1'), [row('1', 'Different bot')])
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertNotIn('Private tool data', path.read_text())

            restarted = Nuncio('/test/grokbot', cache_path=path)
            inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=restarted)
            with patch.object(restarted, 'call', return_value={
                'agents': [{'kind': 'agent', 'agentId': 'main', 'name': 'Grok Bot'}],
            }) as provider:
                restarted.probe()
                self.assertEqual([m['text'] for m in inbox.conversation('grok')],
                                 ['Original reply', 'A second reply'])
                provider.assert_called_once_with('agents')
            self.assertNotIn('research', restarted.transcripts)
            self.assertEqual(restarted.transcripts['main']['cursor'], cursor('main', '12'))
            with restarted.lock:
                restarted.save_transcript('main', cursor('main', '15'), [
                    row('11', 'Edited reply'), row('15', 'New reply'),
                ])
            self.assertEqual([m['text'] for m in inbox.conversation('grok')],
                             ['Edited reply', 'A second reply', 'New reply'])
            self.assertEqual(json.loads(path.read_text())['transcripts']['main']['cursor'], cursor('main', '15'))
            with restarted.lock:
                restarted.save_transcript('main', cursor('main', '0', '2'), [], replace=True)
            self.assertEqual(inbox.conversation('grok'), [])

    def test_grok_only_routes_to_the_exact_resolved_bot(self):
        connector = Nuncio('/test/grokbot')
        bots = {'agents': [
            {'kind': 'room', 'name': 'Grok Bot', 'agentId': 'room'},
            {'kind': 'agent', 'name': 'Grok Bot', 'agentId': 'target'},
            {'kind': 'agent', 'name': 'More Grok Bots', 'agentId': 'different'},
        ]}
        with patch.object(connector, 'call', side_effect=[bots, {'entries': []}, {'queued': True}]) as call:
            connector.probe()
            connector.run('tail', '-n', '50')
            call.assert_called_with('tail', '--agent', 'target', '-n', '50')
            connector.run('send', '--', 'Test only', route='grok-different')
            call.assert_called_with('send', '--agent', 'different', '--', 'Test only')
            with self.assertRaises(GrokError):
                connector.run('send', 'Must not send', route='grok-room')
        bots['agents'].append({'kind': 'agent', 'name': 'Grok Bot', 'agentId': 'ambiguous'})
        with patch.object(connector, 'call', return_value=bots):
            connector.probe()
            with self.assertRaises(GrokError):
                connector.run('send', '--', 'Must not send')

    def test_grok_voice_pins_tools_to_the_started_bot_and_rejects_replays(self):
        agent = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/unused')
        connector.agent = agent
        connector.bots = {agent: 'Research'}
        inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=connector)
        prepared = {
            'agentId': agent,
            'credential': {
                'clientSecret': 'test-only-secret', 'expiresAtUnixSeconds': time.time() + 60,
                'model': 'grok-voice-latest', 'websocketUrl': 'wss://api.x.ai/v1/realtime',
            },
            'session': {
                'instructions': 'Speak naturally.',
                'greeting': 'Open the call in one short line.',
                'userFirstGraceMs': 3000,
                'tools': [
                    {'name': 'search_conversations', 'parameters': {'type': 'object'}},
                    {'name': 'end_the_call', 'parameters': {'type': 'object'}},
                    {'name': 'send_task', 'parameters': {'type': 'object'}},
                    {'name': 'unreviewed_native_tool', 'parameters': {'type': 'object'}},
                ],
            },
        }
        with patch.object(connector, 'voice_session', return_value=prepared) as start, \
                patch.object(connector, 'voice_tool', return_value={'kind': 1, 'output': {'ok': True}}) as tool:
            result = inbox.start_grok_voice('grok')
            start.assert_called_once_with('grok')
            self.assertTrue(result['session']['instructions'].startswith('Speak naturally.'))
            self.assertEqual([item['name'] for item in result['session']['tools']], [
                'search_conversations', 'end_the_call',
            ])
            self.assertEqual(result['session']['greeting'], 'Open the call in one short line.')
            self.assertEqual(result['session']['userFirstGraceMs'], 3000)
            body = {
                'callId': result['callId'], 'toolCallId': 'call_native_1',
                'name': 'search_conversations', 'input': {'query': 'earlier notes'},
            }
            self.assertEqual(inbox.grok_voice_tool(body), {'kind': 1, 'output': {'ok': True}})
            tool.assert_called_once_with(agent, result['callId'], 'search_conversations', {'query': 'earlier notes'})
            with self.assertRaises(InboxError):
                inbox.grok_voice_tool(body)
            body['toolCallId'] = 'call_native_2'
            body['name'] = 'unlisted_tool'
            with self.assertRaises(InboxError):
                inbox.grok_voice_tool(body)
            body['name'] = 'send_task'
            with self.assertRaises(InboxError):
                inbox.grok_voice_tool(body)
            self.assertEqual(tool.call_count, 1)
            inbox.end_grok_voice(result['callId'])
            body['name'] = 'search_conversations'
            body['toolCallId'] = 'call_native_3'
            with self.assertRaises(InboxError):
                inbox.grok_voice_tool(body)

    def test_grok_voice_new_call_replaces_a_stale_one(self):
        agent = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/unused')
        connector.agent = agent
        connector.bots = {agent: 'Research'}
        inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=connector)
        prepared = {
            'agentId': agent,
            'credential': {
                'clientSecret': 'test-only-secret', 'expiresAtUnixSeconds': time.time() + 300,
                'model': 'grok-voice-latest', 'websocketUrl': 'wss://api.x.ai/v1/realtime',
            },
            'session': {'instructions': 'Speak.', 'tools': [{'name': 'search_conversations'}]},
        }
        with patch.object(connector, 'voice_session', return_value=prepared), \
                patch.object(connector, 'voice_tool', return_value={'output': {'ok': True}}):
            stale = inbox.start_grok_voice('grok')
            fresh = inbox.start_grok_voice('grok')
            self.assertNotEqual(stale['callId'], fresh['callId'])
            body = {'callId': stale['callId'], 'toolCallId': 'call_1',
                    'name': 'search_conversations', 'input': {'query': 'x'}}
            with self.assertRaises(InboxError):
                inbox.grok_voice_tool(body)
            body['callId'] = fresh['callId']
            self.assertEqual(inbox.grok_voice_tool(body), {'output': {'ok': True}})
            inbox.end_grok_voice(stale['callId'])
            body['toolCallId'] = 'call_2'
            self.assertEqual(inbox.grok_voice_tool(body), {'output': {'ok': True}})

    def test_nuncio_voice_tool_normalizes_harness_outcomes(self):
        agent = '11111111-1111-1111-1111-111111111111'
        connector = Nuncio('/unused')
        connector.bots = {agent: 'Research'}
        with patch.object(connector, 'voice_request', return_value={
            'kind': 'VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_SERVED',
            'output': {'matches': [{'title': 'Earlier note'}]},
        }) as request:
            result = connector.voice_tool(agent, 'call-id', 'search_conversations', {'query': 'notes'})
            self.assertEqual(result, {'output': {'matches': [{'title': 'Earlier note'}]}})
            self.assertEqual(request.call_args.args[0]['line'], {
                'theyJustTalked': True, 'newsOwed': False, 'receiptOwed': False,
                'alreadySpokeThisTurn': False,
            })
        with patch.object(connector, 'voice_request', return_value={
            'kind': 'VOICE_CALL_HARNESS_TOOL_OUTCOME_KIND_UNKNOWN_TOOL', 'output': {'private': 'ignored'},
        }):
            self.assertEqual(connector.voice_tool(agent, 'call-id', 'search_conversations', {'query': 'notes'}), {
                'output': {'ok': False, 'error': 'Voice search failed.'},
            })
        with self.assertRaises(GrokError):
            connector.voice_tool(agent, 'call-id', 'send_task', {'request': 'not enabled'})

    def test_grok_voice_session_endpoint_requires_the_local_write_origin(self):
        connector = Nuncio('/unused')
        inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=connector)
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/grok/voice/session'
        handler.headers = {
            'Host': '127.0.0.1:4391', 'Origin': inbox.origin,
            'Cookie': f'inbox_session={inbox.session}',
        }
        with patch.object(handler, 'read_body', return_value={'agent': 'grok'}), \
                patch.object(inbox, 'start_grok_voice', return_value={'callId': 'test'}) as start, \
                patch.object(handler, 'json') as response:
            handler.route()
            start.assert_called_once_with('grok')
            response.assert_called_once_with({'callId': 'test'})
        handler.headers['Origin'] = 'http://127.0.0.1:9999'
        with patch.object(handler, 'read_body', return_value={'agent': 'grok'}), \
                patch.object(inbox, 'start_grok_voice') as start, \
                patch.object(handler, 'json') as response:
            handler.route()
            start.assert_not_called()
            self.assertEqual(response.call_args.args, ({'error': 'Send requests must come from Clovy.'}, 403))

    def test_grok_computer_uses_the_shared_viewer_and_rejects_external_sockets(self):
        connector = Nuncio('/test/grokbot')
        connector.agent = 'primary'
        connector.bots = {'primary': 'Grok Bot'}
        viewer = 'https://vm.us11.cursorvm.com/vnc.html?network_token=test-only&path=websockify'
        with patch.object(connector, 'call', return_value={'url': viewer}) as request:
            params = parse_qs(urlsplit(connector.computer()).query)
            self.assertEqual(params['path'], ['websockify'])
            self.assertEqual(params['view_only'], ['true'])
            self.assertEqual(params['autoconnect'], ['true'])
            request.assert_called_once_with('vnc', '--window', '1', '--print-url')
        with patch.object(connector, 'call', return_value={'url': viewer.replace('websockify', '//elsewhere.invalid')}):
            with self.assertRaises(GrokError):
                connector.computer()

    def test_grok_viewer_keeps_the_upstream_credential_out_of_the_chat_url(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None, nuncio=MagicMock())
        inbox.nuncio.computer.return_value = (
            'https://vm.us11.cursorvm.com/vnc.html?network_token=test-only'
            '&path=websockify%3Fnetwork_token%3Dtest-only'
        )
        url = inbox.open_grok_computer()
        parsed = urlsplit(url)
        self.assertEqual(parsed.scheme, 'http')
        self.assertEqual(parsed.netloc, 'localhost:4391')
        self.assertTrue(parsed.path.startswith('/grok-viewer/'))
        self.assertFalse(parsed.query)
        self.assertNotIn('test-only', url)
        key = parsed.path.split('/')[-2]
        mime, page = inbox.grok_computer_asset(key, 'index.html')
        self.assertTrue(mime.startswith('text/html'))
        self.assertIn(b'rfb.viewOnly = true', page)
        self.assertIn(b'wss://vm.us11.cursorvm.com/websockify', page)
        with self.assertRaises(InboxError):
            inbox.grok_computer_asset('unapproved', 'index.html')
        with patch('inbox_server.build_opener') as opener:
            opener.return_value.open.return_value.__enter__.return_value.read.return_value = b'export {};'
            kind, data = inbox.grok_computer_asset(key, 'core/rfb.js')
            self.assertTrue(kind.startswith('text/javascript'))
            self.assertEqual(data, b'export {};')
            asset_url = urlsplit(opener.return_value.open.call_args.args[0])
            self.assertEqual(asset_url.path, '/core/rfb.js')
            self.assertEqual(parse_qs(asset_url.query), {'network_token': ['test-only']})

    def test_grok_viewer_allows_framing_only_by_the_clovy_origins(self):
        handler = Handler.__new__(Handler)
        inbox = Inbox('http://127.0.0.1:4391', None, None, 'http://127.0.0.1:1421', nuncio=MagicMock())
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'GET'
        handler.headers = {'Host': 'localhost:4391'}
        handler.path = '/grok-viewer/' + 'A' * 32 + '/index.html'
        with patch.object(inbox, 'grok_computer_asset', return_value=('text/html', b'viewer')):
            with patch.object(handler, 'respond') as response:
                handler.route()
                self.assertIn("frame-ancestors 'self' http://127.0.0.1:1421 http://127.0.0.1:4391;",
                              response.call_args.kwargs['csp'])
                self.assertEqual(response.call_args.kwargs['Cross_Origin_Embedder_Policy'], 'require-corp')

    def test_dot_selects_the_conversation_and_ignores_the_bridge_space(self):
        connector = DotMatrix()
        connector.select_account('linked')
        space = '!space:mossline.localhost'
        old_chat = '!old:mossline.localhost'
        chat = '!dot:mossline.localhost'
        def bridge(receiver):
            return {'type': 'm.bridge', 'sender': BOT, 'content': {
                'protocol': {'id': 'chatgpt-dots'}, 'channel': {'fi.mau.receiver': receiver},
            }}
        def matrix(endpoint, **kwargs):
            if endpoint.startswith('/sync?'):
                params = parse_qs(urlsplit(endpoint).query)
                types = json.loads(params['filter'][0])['room']['state']['types']
                if 'm.room.member' not in types:
                    return {'rooms': {}}
                membership = {'type': 'm.room.member', 'state_key': OWNER, 'sender': BOT}
                return {'rooms': {'invite': {chat: {'invite_state': {'events': [membership]}}}}}
            if endpoint == '/joined_rooms':
                return {'joined_rooms': [space, old_chat, chat]}
            if endpoint.startswith('/join/'):
                return {}
            return states_by_room[endpoint]

        states_by_room = {
            '/rooms/%21space%3Amossline.localhost/state': [
                {'type': 'm.room.create', 'state_key': '', 'content': {'type': 'm.space'}}, bridge('linked'),
            ],
            '/rooms/%21old%3Amossline.localhost/state': [bridge('other')],
            '/rooms/%21dot%3Amossline.localhost/state': [bridge('linked')],
        }
        with patch.object(connector, 'matrix', side_effect=matrix) as api:
            self.assertEqual(connector.find_room(), chat)
            self.assertIn('/join/%21dot%3Amossline.localhost', [call.args[0] for call in api.call_args_list])

    def test_two_dot_logins_keep_the_primary_route_and_deliver_only_to_the_requested_room(self):
        first_room = '!first:mossline.localhost'
        second_room = '!second:mossline.localhost'

        def room_channel(account):
            return [{'type': 'm.bridge', 'sender': BOT, 'content': {
                'protocol': {'id': 'chatgpt-dots'}, 'channel': {'fi.mau.receiver': account},
            }}]

        rooms = {first_room: room_channel('first'), second_room: room_channel('second')}
        first, second = {'id': 'first'}, {'id': 'second'}
        with tempfile.TemporaryDirectory() as scratch:
            def connector_with(logins):
                connector = DotMatrix(data=Path(scratch))
                connector.token = 'test-only'
                with patch.object(connector, 'provision', return_value={'logins': logins}), \
                     patch.object(connector, 'joined_room_state', return_value=rooms):
                    states = connector.connections()
                return connector, states

            connector_with([first])
            connector, states = connector_with([second, first])
            alternate, = (route for route in states if route != 'dot')
            self.assertTrue(all(state[1][2] for state in states.values()))
            self.assertEqual(connector.conversation('dot').room, first_room)
            self.assertEqual(connector.conversation(alternate).room, second_room)
            self.assertNotEqual(connector.archive_path, connector.conversation(alternate).archive_path)

            inbox = Inbox('http://127.0.0.1:4391', None, None, dot=connector)
            with patch.object(DotConversation, 'matrix') as matrix:
                inbox.send(alternate, 'Second account only')
                endpoint = matrix.call_args.args[0]
                self.assertTrue(endpoint.startswith('/rooms/%21second%3Amossline.localhost/send/'))
                self.assertEqual(matrix.call_args.kwargs['body']['body'], 'Second account only')

            with patch.object(connector, 'matrix', return_value={
                'next_batch': 'cursor-2', 'rooms': {'join': {
                    second_room: {'timeline': {'events': [{'event_id': '$reply'}]}},
                    '!foreign:localhost': {'timeline': {'events': [{'event_id': '$ignore'}]}},
                }},
            }) as sync:
                self.assertEqual(connector.updates('cursor-1'), {
                    'cursor': 'cursor-2', 'changed': [alternate], 'typing': {},
                })
                sync.assert_called_once()
                params = parse_qs(urlsplit(sync.call_args.args[0]).query)
                self.assertEqual(set(json.loads(params['filter'][0])['room']['rooms']), set(rooms))
                self.assertEqual(params['since'], ['cursor-1'])

    def test_synapse_answers_every_sync_fresh(self):
        with tempfile.TemporaryDirectory() as scratch:
            homeserver = Path(scratch) / 'homeserver.json'
            homeserver.write_text(json.dumps({'server_name': 'mossline.localhost', 'caches': {'global_factor': 1}}))
            fresh_sync(homeserver)
            settings = json.loads(homeserver.read_text())
            self.assertEqual(settings['caches'], {'global_factor': 1, 'sync_response_cache_duration': 0})
            self.assertEqual(settings['server_name'], 'mossline.localhost')
            self.assertEqual(homeserver.stat().st_mode & 0o777, 0o600)
            written = homeserver.stat().st_mtime_ns
            fresh_sync(homeserver)
            self.assertEqual(homeserver.stat().st_mtime_ns, written)

    def test_a_finished_sign_in_joins_the_new_dot_without_waiting_for_clovy(self):
        connector = DotMatrix()
        connector.token = 'test-only'
        connector.login = 'first'
        with patch.object(connector, 'provision', return_value={'type': 'complete'}):
            with patch.object(connector, 'watch_for_invite') as watch:
                connector.finish_login('access', 'session')
        watch.assert_called_once_with()

        # The bridge creates the Dot's space and room a moment after the sign-in
        # finishes, so the first look finds nothing and the next finds both.
        space = '!space:mossline.localhost'
        chat = '!dot:mossline.localhost'
        stranger = '!other:mossline.localhost'
        invited = {'type': 'm.room.member', 'state_key': OWNER, 'sender': BOT}
        looks = [
            {},
            {space: {'invite_state': {'events': [invited]}},
             chat: {'invite_state': {'events': [invited]}},
             stranger: {'invite_state': {'events': [{**invited, 'sender': '@someone:else'}]}}},
            {},
        ]

        def matrix(endpoint, **kwargs):
            if endpoint.startswith('/sync?'):
                return {'rooms': {'invite': looks.pop(0) if looks else {}}}
            if endpoint.startswith('/join/'):
                return {}
            raise AssertionError(endpoint)

        linked = MagicMock()
        connector.on_linked = linked
        with patch.object(connector, 'matrix', side_effect=matrix) as api:
            connector.watch_invites(deadline=time.monotonic() + 5, every=0)
        joins = [call.args[0] for call in api.call_args_list if call.args[0].startswith('/join/')]
        self.assertEqual(joins, ['/join/%21space%3Amossline.localhost', '/join/%21dot%3Amossline.localhost'])
        linked.assert_called_once_with()
        self.assertEqual(looks, [], 'it stops after a look that finds nothing new')

    def test_the_invite_watch_gives_up_quietly(self):
        connector = DotMatrix()
        connector.token = 'test-only'
        with patch.object(connector, 'matrix', side_effect=OSError('down')) as api:
            connector.watch_invites(deadline=time.monotonic() + 0.05, every=0.01)
        self.assertGreater(api.call_count, 1)

    def test_a_linked_dot_drops_the_cached_status(self):
        dot = DotMatrix()
        inbox = Inbox('http://127.0.0.1:4391', None, None, dot=dot)
        inbox.status_cache = {'statuses': {}}
        dot.on_linked()
        self.assertIsNone(inbox.status_cache)

    def test_failed_dot_sign_in_says_why_and_can_be_tried_again(self):
        from urllib.error import HTTPError
        connector = DotMatrix()
        connector.token = 'test-only'
        connector.login = 'first'
        reason = ('No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then connect again.'
                  ': no available primary Dot; select an existing Dot in ChatGPT')
        refused = HTTPError('http://bridge', 400, 'Bad Request', Message(),
                            BytesIO(json.dumps({'errcode': 'M_UNKNOWN', 'error': reason}).encode()))
        steps = [refused, {'step_id': 'chatgpt-dots.cookies', 'login_id': 'second'}]

        def provision(endpoint, **kwargs):
            step = steps.pop(0)
            if isinstance(step, Exception):
                raise step
            return step

        with patch.object(connector, 'provision', side_effect=provision) as bridge:
            with self.assertRaises(DotError) as failure:
                connector.finish_login('access', 'session')
        self.assertEqual(str(failure.exception),
                         'No Dot is selected in ChatGPT. Pick your Dot at chatgpt.com/dots, then connect again.')
        self.assertIn('/login/step/first/', bridge.call_args_list[0].args[0])
        self.assertEqual(bridge.call_args_list[1].args[0], '/login/start/cookies')
        self.assertEqual(connector.login, 'second')

        garbled = HTTPError('http://bridge', 500, 'Error', Message(), BytesIO(b'<html>'))
        steps[:] = [garbled, OSError('down')]
        with patch.object(connector, 'provision', side_effect=provision):
            with self.assertRaises(DotError) as failure:
                connector.finish_login('access', 'session')
        self.assertIn('could not link your Dot', str(failure.exception))
        self.assertIsNone(connector.login)

    def test_dot_profile_serves_only_the_linked_conversations_local_avatar(self):
        connector = DotMatrix()
        connector.token = 'test-only'
        connector.select_account('linked')
        connector.room = '!dot:mossline.localhost'
        channel = {
            'fi.mau.receiver': 'linked', 'displayname': '  dot  ',
            'avatar_url': 'mxc://mossline.localhost/media_id',
        }
        bridge = {'type': 'm.bridge', 'sender': BOT, 'content': {
            'protocol': {'id': 'chatgpt-dots'}, 'channel': channel,
        }}
        response = MagicMock()
        response.headers.get_content_type.return_value = 'image/png'
        response.read.return_value = b'avatar'
        with patch.object(connector, 'matrix', return_value=[bridge]), patch('dot_matrix.build_opener') as opener:
            opener.return_value.open.return_value.__enter__.return_value = response
            profile = connector.profile()
            self.assertEqual(profile['name'], 'dot')
            self.assertRegex(profile['avatar'], r'^/api/dot/avatar/[a-f0-9]{64}$')
            key = profile['avatar'].rsplit('/', 1)[-1]
            self.assertEqual(connector.avatar(key), ('image/png', b'avatar'))
            request = opener.return_value.open.call_args.args[0]
            self.assertEqual(request.full_url, 'http://127.0.0.1:8396/_matrix/client/v1/media/download/mossline.localhost/media_id')
            self.assertIsNone(connector.avatar('old-key'))
            channel['avatar_url'] = 'mxc://elsewhere.invalid/media_id'
            self.assertEqual(connector.profile(), {'name': 'dot'})
            self.assertIsNone(connector.avatar(key))
            channel['avatar_url'] = 'mxc://mossline.localhost/media_id'
            self.assertEqual(connector.profile(), profile)
            connector.select_account('other')
            self.assertIsNone(connector.avatar(key))
            opener.return_value.open.assert_called_once()

    def test_dot_activity_tracks_only_its_own_typing_without_advancing_history(self):
        connector = DotMatrix()
        connector.select_account('linked')
        connector.token = 'test-only'
        connector.room = '!dot:mossline.localhost'
        connector.cursor = 'history'
        member = '@dots_dot=3aexample:mossline.localhost'
        bridge = {'type': 'm.bridge', 'sender': BOT, 'content': {
            'protocol': {'id': 'chatgpt-dots'}, 'channel': {'fi.mau.receiver': 'linked'},
        }}
        membership = {'type': 'm.room.member', 'state_key': member, 'content': {'membership': 'join'}}
        with patch.object(connector, 'matrix', return_value=[bridge, membership]):
            key = connector.profile()['activityKey']

        def result(cursor, users):
            typing = {'type': 'm.typing', 'content': {'user_ids': users}}
            return {'next_batch': cursor, 'rooms': {'join': {connector.room: {
                'ephemeral': {'events': [typing] if users is not None else []},
            }}}}

        with patch('dot_matrix.request', side_effect=[
            result('idle', [OWNER]), result('active', [member]), result('unchanged', None), result('done', []),
        ]) as sync:
            self.assertEqual(connector.activity(key, ''), {'cursor': 'idle', 'typing': False})
            self.assertEqual(connector.activity(key, 'idle'), {'cursor': 'active', 'typing': True})
            self.assertEqual(connector.activity(key, 'active'), {'cursor': 'unchanged'})
            self.assertEqual(connector.activity(key, 'unchanged'), {'cursor': 'done', 'typing': False})
            filters = parse_qs(urlsplit(sync.call_args.args[0]).query)
            self.assertEqual(filters['since'], ['unchanged'])
            self.assertEqual(json.loads(filters['filter'][0])['room']['ephemeral']['types'], ['m.typing'])
            self.assertEqual(connector.cursor, 'history')
            connector.select_account('other')
            self.assertIsNone(connector.activity(key, 'done'))

    def test_dot_computer_signals_only_for_the_linked_room(self):
        connector = DotMatrix()
        connector.select_account('linked')
        connector.room = '!dot:mossline.localhost'
        connector.computer_available = True
        offer = 'v=0\r\n'
        with patch.object(connector.chatgpt, 'computer', return_value={'answer': offer}) as provision:
            self.assertEqual(connector.computer(offer), {'answer': offer})
            provision.assert_called_once_with('!dot:mossline.localhost', offer)
            connector.select_account('other')
            with self.assertRaises(DotError):
                connector.computer(offer)
            provision.assert_called_once()

    def test_dot_voice_calls_only_the_linked_room(self):
        connector = DotMatrix()
        connector.select_account('linked')
        connector.room = '!dot:mossline.localhost'
        connector.computer_available = True
        offer = 'v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n'
        call = {'answer': 'v=0\r\n', 'callId': 'rtc_abcdefgh12', 'attachmentOwner': 'client'}
        with patch.object(connector.chatgpt, 'voice', return_value=call) as provision:
            self.assertEqual(connector.voice('start', {'offer': offer}), call)
            provision.assert_called_with('!dot:mossline.localhost', 'start', {'offer': offer})
            connector.voice('stop', {'callId': 'rtc_abcdefgh12', 'durationMs': 1500})
            provision.assert_called_with('!dot:mossline.localhost', 'stop', {'callId': 'rtc_abcdefgh12', 'durationMs': 1500})
            for action, body in (('start', {'offer': 'nope'}), ('attach', {'callId': '../x'}),
                                 ('dial', {'offer': offer}), ('stop', {'callId': 'rtc_abcdefgh12', 'durationMs': -1})):
                with self.assertRaises(DotError):
                    connector.voice(action, body)
            connector.select_account('other')
            with self.assertRaises(DotError):
                connector.voice('start', {'offer': offer})
            self.assertEqual(provision.call_count, 2)
        connector.select_account('linked')
        connector.room = '!dot:mossline.localhost'
        connector.computer_available = True
        rejected = Refusal(502, 'ChatGPT rejected the Dot voice start request (HTTP 403: Not allowed)')
        with patch.object(connector.chatgpt, 'voice', side_effect=rejected):
            with self.assertRaisesRegex(DotError, r'ChatGPT could not connect the call \(HTTP 403: Not allowed\)'):
                connector.voice('start', {'offer': offer})
        with patch.object(connector.chatgpt, 'voice', side_effect=Refusal(404, 'Dot room not found')):
            with self.assertRaisesRegex(DotError, 'Could not connect the call to Dot'):
                connector.voice('start', {'offer': offer})

    def test_dot_profile_reads_and_patches_through_the_linked_room(self):
        with tempfile.TemporaryDirectory() as directory:
            connector = DotMatrix(Path(directory))
            connector.select_account('linked')
            connector.room = '!dot:mossline.localhost'
            connector.computer_available = True
            reply = {'name': 'Moss', 'avatar': 'pirate', 'avatars': ['pirate', 'cowboy'], 'rendered': False}
            with patch.object(connector.chatgpt, 'profile', return_value=reply) as provision, \
                    patch('dot_matrix.CHARACTERS.list', return_value=[]), \
                    patch('dot_matrix.CHARACTERS.appearances', return_value={}):
                self.assertEqual(connector.editable_profile(), {**reply, 'character': None, 'characters': [],
                                                                'kept': False, 'appearance': None,
                                                                'keptAppearance': None, 'locked': False})
                provision.assert_called_with('!dot:mossline.localhost', None)
                connector.editable_profile({'name': 'Moss', 'extra': 'ignored'})
                provision.assert_called_with('!dot:mossline.localhost', {'name': 'Moss'})
                for bad in ({}, {'name': 7}, {'avatar': 'pirate'}, {'character': ['alfred']}, {'character': 'kept'}):
                    with self.assertRaises(DotError):
                        connector.editable_profile(bad)
                self.assertEqual(provision.call_count, 2)
            with patch.object(connector.chatgpt, 'profile', return_value={**reply, 'avatar': 'unknown'}):
                self.assertIsNone(connector.editable_profile()['avatar'])
            connector.computer_available = False
            with self.assertRaises(DotError):
                connector.editable_profile()

    def test_dot_character_uploads_a_preset_and_restores_the_kept_one(self):
        own = {'schemaVersion': 2, 'shape': 'circle_two_ears', 'color': 'pink'}
        alfred = {'schemaVersion': 3, 'shape': 'rounded_triangle', 'hereCharacter': {'id': 'alfred', 'name': 'Alfred'}}
        catalog = [{'id': 'alfred', 'title': 'Alfred'}]
        base = {'name': 'Dot', 'avatars': [], 'rendered': True, 'restorable': True}
        wearing_own = {**base, 'appearance': own, 'bundle': 'b' * 64}
        wearing_alfred = {**base, 'appearance': alfred, 'bundle': 'c' * 64, 'character': 'alfred'}
        # A preset as ChatGPT ships it is not the user's own design; a restyled one is.
        presets = {'alfred': alfred}
        self.assertFalse(DotConversation.own_character(wearing_alfred, presets))
        self.assertTrue(DotConversation.own_character({**wearing_alfred, 'appearance': {**alfred, 'color': 'pink'}}, presets))
        self.assertTrue(DotConversation.own_character(wearing_own, presets))
        with tempfile.TemporaryDirectory() as directory:
            connector = DotMatrix(Path(directory))
            connector.select_account('linked')
            connector.room = '!dot:mossline.localhost'
            connector.computer_available = True
            connector.profile_media = ('key', ('matrix', 'media'))
            with patch.object(connector.chatgpt, 'profile', return_value=wearing_own) as provision, \
                    patch.object(connector, 'avatar', return_value=('image/png', b'own-picture')), \
                    patch('dot_matrix.CHARACTERS.list', return_value=catalog), \
                    patch('dot_matrix.CHARACTERS.appearances', return_value={'alfred': alfred}), \
                    patch('dot_matrix.CHARACTERS.bundle', return_value='c' * 64), \
                    patch('dot_matrix.CHARACTERS.get', return_value=({'id': 'alfred', 'appearance': alfred}, b'portrait')):
                profile = connector.editable_profile()
                self.assertEqual((profile['character'], profile['kept'], profile['locked'], profile['characters']),
                                 ('kept', True, False, catalog))
                self.assertEqual(connector.kept_picture(), ('image/png', b'own-picture'))

                provision.side_effect = [wearing_own, wearing_alfred]
                profile = connector.editable_profile({'character': 'alfred'})
                body = provision.call_args.args[1]
                self.assertEqual(body['character'], {'appearance': alfred, 'picture': 'cG9ydHJhaXQ=', 'bundle': 'c' * 64})
                self.assertEqual((profile['character'], profile['kept'], profile['locked']), ('alfred', True, False))

                # Reading the preset back keeps the user's design for later.
                provision.side_effect = None
                provision.return_value = wearing_alfred
                connector.editable_profile()
                self.assertEqual(connector.kept_picture(), ('image/png', b'own-picture'))

                provision.return_value = wearing_own
                self.assertEqual(connector.editable_profile({'character': 'kept'})['character'], 'kept')
                self.assertEqual(provision.call_args.args[1], {'character': {
                    'appearance': own, 'picture': base64.b64encode(b'own-picture').decode(), 'bundle': 'b' * 64}})
            with patch('dot_matrix.CHARACTERS.get', return_value=(None, None)), \
                    patch.object(connector.chatgpt, 'profile') as provision:
                with self.assertRaises(DotError):
                    connector.editable_profile({'character': 'stranger'})
                provision.assert_not_called()

    def test_dot_character_never_replaces_a_design_it_cannot_keep(self):
        unsaveable = {'name': 'Dot', 'avatars': [], 'rendered': True, 'restorable': False}
        with tempfile.TemporaryDirectory() as directory:
            connector = DotMatrix(Path(directory))
            connector.select_account('linked')
            connector.room = '!dot:mossline.localhost'
            connector.computer_available = True
            with patch.object(connector.chatgpt, 'profile', return_value=unsaveable) as provision, \
                    patch('dot_matrix.CHARACTERS.list', return_value=[{'id': 'alfred', 'title': 'Alfred'}]), \
                    patch('dot_matrix.CHARACTERS.appearances', return_value={'alfred': {}}), \
                    patch('dot_matrix.CHARACTERS.bundle', return_value=None), \
                    patch('dot_matrix.CHARACTERS.get', return_value=({'id': 'alfred', 'appearance': {}}, b'portrait')):
                self.assertTrue(connector.editable_profile()['locked'])
                with self.assertRaises(DotError):
                    connector.editable_profile({'character': 'alfred'})
                self.assertEqual([call.args[1] for call in provision.call_args_list], [None, None])

    def test_dot_sync_uses_cursor_and_filters_unrelated_rooms(self):
        connector = DotMatrix()
        connector.room = '!dot:mossline.localhost'
        def event(key, sender, text, timestamp):
            return {'type': 'm.room.message', 'event_id': key, 'sender': sender,
                    'origin_server_ts': timestamp, 'content': {'msgtype': 'm.text', 'body': text}}

        pages = [
            {'next_batch': 'first', 'rooms': {'join': {
                connector.room: {'timeline': {'events': [event('$out', OWNER, 'Hello', 1600000000000)]}},
                '!unrelated:localhost': {'timeline': {'events': [event('$ignore', BOT, 'Ignore', 1600000000000)]}},
            }}},
            {'next_batch': 'second', 'rooms': {'join': {
                connector.room: {'timeline': {'events': [event('$reply', BOT, 'Hi', 1600000001000)]}},
            }}},
        ]
        with patch.object(connector, 'matrix', side_effect=pages) as matrix:
            self.assertEqual([row['id'] for row in connector.history()], ['$out'])
            self.assertEqual([(row['id'], row['self']) for row in connector.history()],
                             [('$out', True), ('$reply', False)])
        self.assertEqual(parse_qs(urlsplit(matrix.call_args.args[0]).query)['since'], ['first'])

    def test_dot_polls_edits_and_notices_show_as_cards_rows_and_current_text(self):
        dot = '@dots_dot=3aaccount=3adot:mossline.localhost'
        target = DotConversation(Path('/unused'), token='test-token')
        target.room = '!dot:mossline.localhost'
        def message(key, body, msgtype='m.text', sender=dot, **content):
            return {'type': 'm.room.message', 'event_id': key, 'sender': sender, 'origin_server_ts': 1600000000000,
                    'content': {'msgtype': msgtype, 'body': body, **content}}
        def poll(key, question, answers):
            return {'type': 'org.matrix.msc3381.poll.start', 'event_id': key, 'sender': dot,
                    'origin_server_ts': 1600000001000, 'content': {'msgtype': 'm.text', 'body': 'Send `!dots accept 1`',
                    'org.matrix.msc3381.poll.start': {
                        'question': {'org.matrix.msc1767.text': question},
                        'answers': [{'id': key, 'org.matrix.msc1767.text': label} for key, label in answers]}}}
        def edit(key, of, body, msgtype='m.notice', sender=dot):
            return {'type': 'm.room.message', 'event_id': key, 'sender': sender, 'origin_server_ts': 1600000002000,
                    'content': {'body': '* ' + body, 'm.new_content': {'msgtype': msgtype, 'body': body},
                                'm.relates_to': {'rel_type': 'm.replace', 'event_id': of}}}
        def end(key, of, text):
            return {'type': 'org.matrix.msc3381.poll.end', 'event_id': key, 'sender': dot,
                    'origin_server_ts': 1600000003000, 'content': {'body': text,
                    'm.relates_to': {'rel_type': 'm.reference', 'event_id': of}}}
        events = [
            message('$call', 'Summarizing your call…\n[Unsupported ChatGPT attachment]', 'm.notice'),
            message('$card', '[Unsupported ChatGPT attachment]', 'm.notice'),
            message('$voice', 'Summarizing your call…\n[Unsupported ChatGPT attachment]', 'm.notice',
                    '@dots_human=3aaccount=3auser:mossline.localhost'),
            message('$task', 'Draft the plan\nWorking…', 'm.notice'),
            message('$gone', '[Message deleted in ChatGPT]', 'm.notice'),
            message('$failed', 'ChatGPT has not confirmed this decision.', 'm.notice', BOT),
            message('$file', 'The report', 'm.file', filename='report.pdf', url='mxc://mossline.localhost/abc'),
            poll('$pick', 'Which plan?', [('choice-0', 'Small'), ('choice-1', 'Large')]),
            poll('$tool', 'Allow Gmail to send?', [('accept', 'Allow once'), ('accept-conversation', 'Allow this conversation'),
                                                   ('decline', 'Deny')]),
            poll('$done', 'Which day?', [('choice-0', 'Mon'), ('choice-1', 'Tue')]),
            poll('$denied', 'Delete the draft?', [('accept', 'Accept'), ('decline', 'Decline')]),
            edit('$e1', '$call', 'You talked about the launch.\n[Unsupported ChatGPT attachment]'),
            edit('$e2', '$task', 'Draft the plan\nCompleted'),
            edit('$forged', '$file', 'Not from Dot', 'm.text', OWNER),
            end('$x1', '$done', 'Answered: Tue'),
            end('$x2', '$denied', 'Confirmation status: declined'),
        ]
        with patch.object(target, 'matrix', return_value={'next_batch': 'one', 'rooms': {'join': {target.room: {
                'timeline': {'events': events}}}}}):
            rows = {row['id']: row for row in target.history()}
        self.assertNotIn('$gone', rows)
        self.assertEqual((rows['$call']['text'], rows['$call'].get('event')), ('You talked about the launch.', None))
        self.assertEqual(rows['$card']['event'], {'type': 'notice'})
        self.assertEqual((rows['$voice']['text'], rows['$voice']['event']), ('Summarizing your call…', {'type': 'voice'}))
        self.assertEqual(rows['$card']['text'], 'Dot sent something that opens only in ChatGPT')
        self.assertEqual(rows['$task']['text'], 'Draft the plan · Completed')
        self.assertEqual(rows['$failed']['event'], {'type': 'notice'})
        self.assertEqual((rows['$file']['text'], rows['$file']['attachmentIds']), ('The report', ['$file']))
        self.assertEqual(rows['$pick']['event'], {'type': 'ask', 'ask': 'question', 'prompt': 'Which plan?',
                                                  'options': [{'label': 'Small', 'value': 'choice-0'},
                                                              {'label': 'Large', 'value': 'choice-1'}],
                                                  'multiSelect': False, 'allowCustom': False, 'skip': False})
        self.assertEqual(rows['$tool']['event'], {'type': 'ask', 'ask': 'approval', 'title': 'Allow Gmail to send?',
                                                  'always': False, 'session': True})
        self.assertEqual(rows['$done']['event'], {'type': 'choice', 'prompt': 'Which day?', 'options': ['Mon', 'Tue'],
                                                  'answer': 'Tue'})
        self.assertEqual(rows['$denied']['event'], {'type': 'approval', 'title': 'Delete the draft?', 'status': 'declined'})
        self.assertNotIn('Send', json.dumps(rows))

        with patch.object(target, 'matrix') as matrix:
            target.answer_card('$pick', 'answer', 'choice-1')
            target.answer_card('$tool', 'session')
            target.answer_card('$tool', 'deny')
            self.assertEqual([call.kwargs['body']['org.matrix.msc3381.poll.response']['answers'] for call in matrix.call_args_list],
                             [['choice-1'], ['accept-conversation'], ['decline']])
            self.assertEqual(matrix.call_args.kwargs['body']['m.relates_to'], {'rel_type': 'm.reference', 'event_id': '$tool'})
            for entry_id, action, value in (('$pick', 'answer', 'choice-9'), ('$pick', 'dismiss', None),
                                            ('$tool', 'always', None), ('$done', 'answer', 'choice-0'),
                                            ('$file', 'answer', 'x')):
                with self.assertRaises(DotError):
                    target.answer_card(entry_id, action, value)
            self.assertEqual(matrix.call_count, 3)

        with tempfile.TemporaryDirectory() as scratch, patch('dot_matrix.FILES', Path(scratch)), \
                patch('dot_matrix.download', return_value=b'%PDF') as download:
            opener = unittest.mock.Mock()
            self.assertEqual(target.open_file('$file', opener=opener), {'name': 'report.pdf', 'opened': True})
            self.assertTrue(download.call_args.args[0].endswith('/media/download/mossline.localhost/abc'))
            self.assertEqual(opener.call_args.args[0][0], 'open')
            with self.assertRaises(DotError):
                target.open_file('$pick', opener=opener)

    def test_dot_accounts_keep_their_numbers_when_another_signs_in(self):
        with tempfile.TemporaryDirectory() as scratch:
            connector = DotMatrix(data=Path(scratch))
            self.assertEqual(connector.account_numbers(['dot', 'dot-bbb']), {'dot': 1, 'dot-bbb': 2})
            numbers = connector.account_numbers(['dot', 'dot-aaa', 'dot-bbb', 'dot-ccc'])
            self.assertEqual(numbers, {'dot': 1, 'dot-bbb': 2, 'dot-aaa': 3, 'dot-ccc': 4})
            self.assertEqual(DotMatrix(data=Path(scratch)).account_numbers(['dot', 'dot-ccc'])['dot-ccc'], 4)

    def test_removing_a_dot_account_signs_the_bridge_out_of_that_login_only(self):
        with tempfile.TemporaryDirectory() as scratch:
            connector = DotMatrix(data=Path(scratch))
            connector.token = 'test-only'
            connector.primary_path.write_text(json.dumps({'id': 'first'}))
            second = route_of('second', 'first')
            calls = []

            def provision(endpoint, **kwargs):
                calls.append((endpoint, kwargs.get('method')))
                return {'logins': [{'id': 'first'}, {'id': 'second'}]} if endpoint == '/whoami' else {}

            with patch.object(connector, 'provision', side_effect=provision):
                self.assertEqual(connector.remove_account(second), {'removed': True})
                self.assertEqual(calls[-1], ('/logout/second', 'POST'))
                with self.assertRaises(DotError):
                    connector.remove_account('dot-' + '0' * 24)

    def test_sign_in_runs_its_own_bridge_steps(self):
        from test_dot_chatgpt import token
        from dot_signin import login_id
        connector = DotMatrix()
        connector.token = 'test-only'
        connector.login = 'window-login'
        access = token(account='acct', user='usr')
        calls = []

        def provision(endpoint, **kwargs):
            calls.append((endpoint, kwargs.get('body')))
            if endpoint == '/whoami':
                return {'logins': [{'id': 'someone-else'}]}
            if endpoint == '/login/start/cookies':
                return {'step_id': 'chatgpt-dots.cookies', 'login_id': 'own-login'}
            return {'type': 'complete'}

        with patch.object(connector, 'provision', side_effect=provision), \
                patch.object(connector, 'watch_for_invite') as watch:
            self.assertEqual(connector.sign_in(access, 'session-token'), {'loginId': login_id(access), 'added': True})
        self.assertEqual([endpoint for endpoint, _ in calls],
                         ['/whoami', '/login/start/cookies', '/login/step/own-login/chatgpt-dots.cookies/cookies'])
        self.assertEqual(calls[-1][1], {'access_token': access, 'session_token': 'session-token'})
        self.assertEqual(connector.login, 'window-login')
        watch.assert_called_once_with()

        def again(endpoint, **kwargs):
            if endpoint == '/whoami':
                return {'logins': [{'id': login_id(access)}]}
            return provision(endpoint, **kwargs)

        with patch.object(connector, 'provision', side_effect=again), patch.object(connector, 'watch_for_invite'):
            self.assertFalse(connector.sign_in(access, 'session-token')['added'])

    def test_sign_in_reports_the_bridges_reason(self):
        from test_dot_chatgpt import token
        connector = DotMatrix()
        connector.token = 'test-only'

        def provision(endpoint, **kwargs):
            if endpoint == '/whoami':
                return {'logins': []}
            if endpoint == '/login/start/cookies':
                return {'step_id': 'chatgpt-dots.cookies', 'login_id': 'own-login'}
            raise HTTPError('http://bridge', 400, 'no', Message(),
                            BytesIO(json.dumps({'error': 'No Dot is chosen for this account.'}).encode()))

        with patch.object(connector, 'provision', side_effect=provision):
            with self.assertRaisesRegex(DotError, 'No Dot is chosen for this account.'):
                connector.sign_in(token(), 'session-token')
        self.assertIsNone(connector.login)

    def test_sign_in_refuses_while_the_window_is_open(self):
        from test_dot_chatgpt import token
        connector = DotMatrix()
        connector.token = 'test-only'
        now = [1000.0]
        connector.clock = lambda: now[0]

        def provision(endpoint, **kwargs):
            if endpoint == '/whoami':
                return {'logins': []}
            if endpoint == '/login/start/cookies':
                return {'step_id': 'chatgpt-dots.cookies', 'login_id': 'login-' + str(len(kwargs))}
            return {'type': 'complete'}

        with patch.object(connector, 'provision', side_effect=provision), patch.object(connector, 'watch_for_invite'):
            connector.begin_login()
            self.assertTrue(connector.window_open())
            with self.assertRaisesRegex(DotError, 'Finish or close the ChatGPT sign-in window first.'):
                connector.sign_in(token(), 'session-token')
            now[0] += 16 * 60
            self.assertFalse(connector.window_open())
            self.assertIn('loginId', connector.sign_in(token(), 'session-token'))
            now[0] = 1000.0
            connector.begin_login()
            connector.finish_login('access', 'session')
            self.assertFalse(connector.window_open())

    def test_closing_the_window_ends_its_hold(self):
        connector = DotMatrix()
        connector.token = 'test-only'
        with patch.object(connector, 'provision',
                          return_value={'step_id': 'chatgpt-dots.cookies', 'login_id': 'window-login'}):
            connector.begin_login()
        self.assertTrue(connector.window_open())
        connector.end_window()
        self.assertFalse(connector.window_open())
        self.assertIsNone(connector.login)

    def test_remove_account_calls_on_removed(self):
        with tempfile.TemporaryDirectory() as scratch:
            connector = DotMatrix(data=Path(scratch))
            connector.token = 'test-only'
            connector.primary_path.write_text(json.dumps({'id': 'first'}))
            removed = []
            connector.on_removed = removed.append

            def provision(endpoint, **kwargs):
                return {'logins': [{'id': 'first'}, {'id': 'second'}]} if endpoint == '/whoami' else {}

            with patch.object(connector, 'provision', side_effect=provision):
                connector.remove_account(route_of('second', 'first'))
            self.assertEqual(removed, ['second'])

    def test_attention_detail_is_shown_on_a_connected_account(self):
        with tempfile.TemporaryDirectory() as scratch:
            connector = DotMatrix(data=Path(scratch))
            connector.token = 'test-only'
            connector.primary_path.write_text(json.dumps({'id': 'first'}))
            detail = 'Sign in again soon. Clovy could not renew this ChatGPT sign-in.'
            connector.attention['first'] = detail
            with patch.object(connector, 'provision', return_value={'logins': [{'id': 'first'}]}), \
                    patch.object(DotConversation, 'find_room', return_value='!dot:mossline.localhost'), \
                    patch.object(connector, 'joined_room_state', return_value={}):
                status, shown, ready = connector.refresh_accounts()['dot'][1]
            self.assertEqual((status, shown, ready), ('Connected', detail, True))

    def test_dot_messages_typed_in_chatgpt_are_the_users_own(self):
        def sent_by(sender):
            event = {'type': 'm.room.message', 'event_id': '$one', 'sender': sender,
                     'origin_server_ts': 1600000000000, 'content': {'msgtype': 'm.text', 'body': 'Hi'}}
            return message_from_event(event)[1]['self']

        self.assertTrue(sent_by(OWNER))
        self.assertTrue(sent_by('@dots_human=3aaccount=3auser:mossline.localhost'))
        self.assertFalse(sent_by('@dots_dot=3aaccount=3adot:mossline.localhost'))
        self.assertFalse(sent_by('@dots_human=3aaccount=3auser:elsewhere.example'))
        self.assertFalse(sent_by(BOT))

    def test_dot_older_messages_keep_the_cursor_and_matrix_owner_separate(self):
        with tempfile.TemporaryDirectory() as scratch:
            connector = DotMatrix(data=Path(scratch))
            connector.account = 'one'
            connector.room = '!dot:mossline.localhost'
            connector.older_available = True
            expected = {'messages': [], 'before': ''}
            with patch.object(connector.chatgpt, 'history',
                              side_effect=[{'messages': [], 'before': 'page/one'}, expected]) as request:
                connector.older('')
                self.assertEqual(connector.older('page/one'), expected)
            request.assert_called_with('!dot:mossline.localhost', 'page/one')

    def test_dot_archive_survives_restart_and_is_scoped_to_the_linked_account(self):
        with tempfile.TemporaryDirectory() as scratch:
            data = Path(scratch)
            connector = DotMatrix(data=data)
            connector.account = 'one'
            connector.room = '!dot:mossline.localhost'
            connector.older_available = True
            partial = {'messages': [{'id': 'newer', 'text': 'Recent archive'}], 'before': 'next'}
            older = {'messages': [{'id': 'earlier', 'text': 'Earlier archive'}], 'before': ''}
            with patch.object(connector.chatgpt, 'history', return_value=partial):
                self.assertEqual(connector.older(''), partial)

            restored = DotMatrix(data=data)
            restored.account = connector.account
            restored.room = connector.room
            restored.older_available = True
            self.assertEqual(restored.cached_history(), partial)
            with patch.object(restored.chatgpt, 'history', return_value=older) as request:
                restored.older('next')
                self.assertEqual(restored.older('')['messages'], older['messages'] + partial['messages'])
                request.assert_called_once()
            self.assertEqual((data / 'history-cache.json').stat().st_mode & 0o777, 0o600)

            restored.account = 'another'
            self.assertEqual(restored.cached_history(), {'messages': [], 'before': None})

    def test_dot_native_route_requires_the_process_secret(self):
        dot = unittest.mock.Mock()
        inbox = Inbox('http://127.0.0.1:4391', None, None, dot=dot, dot_native_key='native')
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/dot/native/start'
        handler.headers = {'Host': '127.0.0.1:4391', 'X-Mossline-Native': 'wrong'}
        with patch.object(handler, 'json') as reply:
            handler.route()
            self.assertEqual(reply.call_args.args[1], 403)
            dot.begin_login.assert_not_called()
            handler.headers['X-Mossline-Native'] = 'native'
            handler.route()
            dot.begin_login.assert_called_once_with()
            self.assertEqual(reply.call_args.args, ({'ok': True},))


    def test_dot_sign_in_native_routes_require_the_process_secret(self):
        routes = {'local': ('local', {'email': 'me@example.com', 'linked': False}),
                  'import': ('import_local', {'loginId': 'l', 'added': True}),
                  'device/start': ('device_start', {'code': 'ABCD-1234', 'url': 'https://auth.openai.com/codex/device'}),
                  'device/status': ('device_status', {'state': 'linked', 'added': False}),
                  'device/cancel': ('device_cancel', {'state': 'idle'}),
                  'device/open': ('device_open', {'state': 'pending', 'code': 'ABCD-1234'}),
                  'window/closed': ('window_closed', {'ok': True})}
        for path, (method, answer) in routes.items():
            signin = unittest.mock.Mock()
            getattr(signin, method).return_value = answer
            inbox = Inbox('http://127.0.0.1:4391', None, None, dot=unittest.mock.Mock(), dot_native_key='native',
                          dot_signin=signin)
            inbox.status_cache = {'cached': True}
            handler = Handler.__new__(Handler)
            handler.server = type('Server', (), {'inbox': inbox})()
            handler.command = 'POST'
            handler.path = '/api/dot/native/' + path
            handler.headers = {'Host': '127.0.0.1:4391', 'X-Mossline-Native': 'wrong'}
            with patch.object(handler, 'json') as reply:
                handler.route()
                self.assertEqual(reply.call_args.args[1], 403, path)
                getattr(signin, method).assert_not_called()
                handler.headers['X-Mossline-Native'] = 'native'
                handler.route()
                getattr(signin, method).assert_called_once_with()
                self.assertEqual(reply.call_args.args, (answer,), path)
            if path in ('import', 'device/status'):
                self.assertIsNone(inbox.status_cache, path)
            else:
                self.assertEqual(inbox.status_cache, {'cached': True}, path)

    def test_dot_sign_in_errors_are_shown(self):
        from dot_signin import SignInError
        signin = unittest.mock.Mock()
        signin.import_local.side_effect = SignInError('ChatGPT did not accept this sign-in. Try Sign in another way.')
        inbox = Inbox('http://127.0.0.1:4391', None, None, dot=unittest.mock.Mock(), dot_native_key='native',
                      dot_signin=signin)
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/dot/native/import'
        handler.headers = {'Host': '127.0.0.1:4391', 'X-Mossline-Native': 'native'}
        with patch.object(handler, 'json') as reply:
            handler.route()
        self.assertEqual(reply.call_args.args,
                         ({'error': 'ChatGPT did not accept this sign-in. Try Sign in another way.'}, 400))

    def test_signed_out_grok_waits_to_be_asked_before_running_grokbot_again(self):
        """Each grokbot run while signed out can show a Keychain prompt, so the timer and
        the app's focus refreshes leave a signed-out Grok alone until someone asks."""
        connector = Nuncio('/test/grokbot')
        connector.state = ('Sign in', 'Sign in to Nuncio to reconnect Grok Bot.', False)
        connector.checked_at = time.monotonic() - 1000
        with patch('grok_nuncio.threading.Thread') as thread:
            connector.connection()
            connector.connection(force=True)
            thread.assert_not_called()
            connector.check()
            thread.assert_called_once()
        connector.state = ('Connected', 'Using your existing local Nuncio sign-in.', True)
        connector.checking = False
        with patch('grok_nuncio.threading.Thread') as thread:
            connector.connection(force=True)
            thread.assert_called_once()

    def test_grok_sign_in_routes_need_clovys_session_and_origin(self):
        routes = {('POST', 'start'): ('start', {'state': 'pending', 'canReopen': False}),
                  ('GET', 'status'): ('status', {'state': 'linked', 'canReopen': False}),
                  ('POST', 'open'): ('reopen', {'state': 'pending', 'canReopen': True}),
                  ('POST', 'cancel'): ('cancel', {'state': 'idle', 'canReopen': False}),
                  ('POST', 'signout'): ('sign_out', {'state': 'idle', 'canReopen': False, 'removed': True}),
                  ('GET', 'account'): ('account', {'source': 'app'}),
                  ('POST', 'check'): ('check', {'ok': True})}
        for (command, path), (method, answer) in routes.items():
            signin = unittest.mock.Mock()
            getattr(signin, method).return_value = answer
            inbox = Inbox('http://127.0.0.1:4391', None, None, grok_signin=signin)
            inbox.status_cache = {'cached': True}
            handler = Handler.__new__(Handler)
            handler.server = type('Server', (), {'inbox': inbox})()
            handler.command = command
            handler.path = '/api/grok/signin/' + path
            handler.headers = Message()
            for key, value in {'Host': '127.0.0.1:4391', 'Origin': 'http://evil.example',
                               'Cookie': f'inbox_session={inbox.session}',
                               'Content-Type': 'application/json', 'Content-Length': '2'}.items():
                handler.headers[key] = value
            handler.rfile = BytesIO(b'{}')
            with patch.object(handler, 'json') as reply:
                if command == 'POST':
                    handler.route()
                    self.assertEqual(reply.call_args.args[1], 403, path)
                    getattr(signin, method).assert_not_called()
                    handler.rfile = BytesIO(b'{}')
                handler.headers.replace_header('Origin', inbox.origin)
                handler.route()
                getattr(signin, method).assert_called_once_with()
                self.assertEqual(reply.call_args.args, (answer,), path)
            expected = None if path in ('status', 'signout', 'check') else {'cached': True}
            self.assertEqual(inbox.status_cache, expected, path)


if __name__ == '__main__':
    unittest.main()
