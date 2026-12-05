"""Agent Hub's own Dot features against a fake ChatGPT and a bridge.db like the bridge's."""

import base64
from email.message import Message
from io import BytesIO
import json
from pathlib import Path
import sqlite3
import struct
import tempfile
import time
import unittest
import unittest.mock
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
import zlib

from dot_chatgpt import (DotChatGPT, Refusal, choices, decode_png, elicitation_summary, encode_png, history_card,
                         instant, premultiply, scale, snapshot_png)

OWNER = '@mossline:mossline.localhost'
MATRIX_ROOM = '!dot:mossline.localhost'
ROOM = 'room-1'
DOT = 'tbo-1'
THREAD = 'thread-1'
DOT_MEMBER = 'dot-member'
HUMAN = 'user-1'


def token(user=HUMAN, account='account-1', expires=None):
    claims = {'exp': expires or int(time.time()) + 86400, 'iat': int(time.time()),
              'https://api.openai.com/auth': {'chatgpt_account_id': account, 'chatgpt_user_id': user}}
    body = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip('=')
    return f'header.{body}.signature-{user}-{expires}'


def bridge_db(path, access, *, owner=OWNER, linked='2026-12-02T15:31:43.268017Z'):
    db = sqlite3.connect(path)
    db.execute('CREATE TABLE portal (bridge_id TEXT, id TEXT, receiver TEXT, mxid TEXT)')
    db.execute('CREATE TABLE user_login (bridge_id TEXT, user_mxid TEXT, id TEXT, metadata TEXT)')
    db.execute("INSERT INTO portal VALUES ('', ?, 'login-1', ?)", (ROOM, MATRIX_ROOM))
    state = {'profile': {'status': 'active', 'id': DOT, 'display_name': 'Dot', 'messaging_room_id': ROOM,
                         'active_root_thread_id': THREAD},
             'dot_member': DOT_MEMBER, 'human_member': HUMAN, 'linked': linked, 'baseline': 'base'}
    metadata = {'credentials': {'access_token': access, 'session_token': 'test-only'}, 'rooms': {ROOM: state}}
    db.execute("INSERT INTO user_login VALUES ('', ?, 'login-1', ?)", (owner, json.dumps(metadata)))
    db.commit()
    db.close()


def renew(path, access):
    db = sqlite3.connect(path)
    metadata = json.loads(db.execute('SELECT metadata FROM user_login').fetchone()[0])
    metadata['credentials']['access_token'] = access
    db.execute('UPDATE user_login SET metadata = ?', (json.dumps(metadata),))
    db.commit()
    db.close()


class Response:
    def __init__(self, body=b'', kind='application/json', headers=None):
        self.body = BytesIO(body if isinstance(body, bytes) else json.dumps(body).encode())
        self.headers = Message()
        self.headers['Content-Type'] = kind
        for key, value in (headers or {}).items():
            self.headers[key] = value

    def read(self, limit=-1):
        return self.body.read(limit)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        return False


def room_reply(members=None):
    return {'type': 'DM', 'app_source': 'chatgpt:messaging', 'id': ROOM, 'aeon_id': DOT, 'members': members or [
        {'account_user_id': DOT_MEMBER, 'aeon_id': DOT, 'name': 'Moss',
         'avatar_url': 'https://files.oaiusercontent.com/pic.png?sig=1'},
        {'account_user_id': HUMAN, 'aeon_id': '', 'name': 'Me'}]}


class FakeChatGPT:
    """Answers requests from a list of (method, path prefix, reply) rules."""

    def __init__(self, rules):
        self.rules = rules
        self.calls = []

    def open(self, request, timeout):
        url = urlsplit(request.full_url)
        self.calls.append((request.get_method(), url.path, url.query, request.data, dict(request.header_items())))
        for method, prefix, reply in self.rules:
            if request.get_method() == method and (url.path + ('?' + url.query if url.query else '')).startswith(prefix):
                reply = reply(request) if callable(reply) else reply
                if isinstance(reply, HTTPError):
                    raise reply
                return reply
        raise AssertionError(f'unexpected {request.get_method()} {url.path}')


def refused(status, body):
    return HTTPError('https://chatgpt.com/backend-api/x', status, 'no', Message(), BytesIO(json.dumps(body).encode()))


def room_rule():
    return ('GET', f'/backend-api/messaging/rooms/{ROOM}', lambda _: Response(room_reply()))


class DotChatGPTTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.db = Path(self.scratch.name) / 'bridge.db'
        self.access = token()
        bridge_db(self.db, self.access)

    def tearDown(self):
        self.scratch.cleanup()

    def api(self, *rules):
        fake = FakeChatGPT([*rules, room_rule()])
        return DotChatGPT(self.db, OWNER, opener=fake, sleep=lambda _: None), fake

    def test_only_a_dot_room_of_the_owners_signed_in_account_is_used(self):
        api, fake = self.api()
        with self.assertRaises(Refusal) as unknown:
            api.activity('!other:mossline.localhost')
        self.assertEqual((unknown.exception.code, unknown.exception.detail), (404, 'Dot room not found'))
        stranger = DotChatGPT(self.db, '@someone:mossline.localhost', opener=fake)
        with self.assertRaises(Refusal) as other:
            stranger.activity(MATRIX_ROOM)
        self.assertEqual(other.exception.code, 404)
        self.assertEqual(fake.calls, [])
        # ChatGPT no longer says the room is this Dot's one-to-one room with the user.
        api, fake = self.api()
        fake.rules = [('GET', f'/backend-api/messaging/rooms/{ROOM}', lambda _: Response(room_reply(
            [{'account_user_id': DOT_MEMBER, 'aeon_id': DOT}, {'account_user_id': 'someone', 'aeon_id': ''}])))]
        with self.assertRaises(Refusal) as changed:
            api.activity(MATRIX_ROOM)
        self.assertEqual((changed.exception.code, changed.exception.detail),
                         (502, 'The Dot room could not be verified'))

    def test_requests_carry_the_bridges_sign_in_and_never_renew_it(self):
        api, fake = self.api(('GET', f'/backend-api/tbo/{DOT}/activity/header', Response(
            {'room_id': ROOM, 'revision': 4, 'text': '🔍 Searching the web', 'short_text': 'Searching',
             'should_shimmer_dot_name': True})))
        self.assertEqual(api.activity(MATRIX_ROOM), {'text': '🔍 Searching the web', 'shortText': 'Searching',
                                                    'shimmer': True, 'revision': 4})
        headers = fake.calls[-1][4]
        self.assertEqual(headers['Authorization'], 'Bearer ' + self.access)
        self.assertEqual((headers['Chatgpt-account-id'], headers['X-openai-expected-account-id']),
                         ('account-1', 'account-1'))
        self.assertEqual(headers['User-agent'], 'BeeperDotsBridge/0.1')
        self.assertFalse(any('/auth/' in call[1] or 'session' in call[1] for call in fake.calls))

    def test_an_expired_sign_in_is_retried_only_with_the_bridges_renewal(self):
        renewed = token(expires=int(time.time()) + 7200)
        seen = []

        def header(request):
            seen.append(request.get_header('Authorization'))
            if len(seen) == 1:
                renew(self.db, renewed)
                return refused(401, {'detail': 'expired'})
            return Response({'text': None, 'short_text': None})

        api, _ = self.api(('GET', f'/backend-api/tbo/{DOT}/activity/header', header))
        self.assertEqual(api.activity(MATRIX_ROOM)['text'], '')
        self.assertEqual(seen, ['Bearer ' + self.access, 'Bearer ' + renewed])
        # Without a renewal there is no second try.
        seen.clear()
        api, fake = self.api(('GET', f'/backend-api/tbo/{DOT}/activity/header', refused(401, {'detail': 'expired'})))
        with self.assertRaises(Refusal):
            api.activity(MATRIX_ROOM)
        self.assertEqual(sum(1 for call in fake.calls if 'activity' in call[1]), 1)

    def test_a_read_that_meets_a_gateway_error_is_tried_once_more(self):
        replies = [refused(503, {}), Response({'text': 'Thinking'})]
        api, fake = self.api(('GET', f'/backend-api/tbo/{DOT}/activity/header', lambda _: replies.pop(0)))
        self.assertEqual(api.activity(MATRIX_ROOM)['text'], 'Thinking')

    def test_voice_start_attach_and_stop(self):
        answer = 'v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\n'
        offer = ('v=0\r\na=group:BUNDLE 0 1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=sendrecv\r\n'
                 'm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n')
        calls = f'/backend-api/tbo/{DOT}/voice/calls'
        api, fake = self.api(
            ('POST', calls + '/rtc_abcdefgh12/stop', Response(b'')),
            ('POST', calls + '/rtc_abcdefgh12/attach', Response(b'')),
            ('POST', calls, Response(answer.encode(), 'application/sdp', {
                'Location': '/v1/realtime/calls/rtc_abcdefgh12', 'OpenAI-Voice-Attachment-Owner': 'voice-backend'})))
        self.assertEqual(api.voice(MATRIX_ROOM, 'start', {'offer': offer}),
                         {'answer': answer, 'callId': 'rtc_abcdefgh12', 'attachmentOwner': 'voice-backend'})
        self.assertEqual(json.loads(fake.calls[-1][3]), {'sdp': offer})
        self.assertEqual(api.voice(MATRIX_ROOM, 'attach', {'callId': 'rtc_abcdefgh12'}), {'attached': True})
        self.assertIsNone(fake.calls[-1][3])
        self.assertEqual(api.voice(MATRIX_ROOM, 'stop', {'callId': 'rtc_abcdefgh12', 'durationMs': 1500}),
                         {'stopped': True})
        self.assertEqual(json.loads(fake.calls[-1][3]), {'client_duration_ms': 1500})
        api.voice(MATRIX_ROOM, 'stop', {'callId': 'rtc_abcdefgh12', 'durationMs': 0})
        self.assertIsNone(fake.calls[-1][3])
        for action, body, detail in (
                ('start', {'offer': offer, 'callId': 'rtc_abcdefgh12'}, 'A WebRTC audio offer is required'),
                ('stop', {}, 'A Dot voice call ID is required'),
                ('stop', {'callId': 'rtc_abcdefgh12', 'extra': 1}, 'Invalid Dot voice request')):
            with self.assertRaises(Refusal) as bad:
                api.voice(MATRIX_ROOM, action, body)
            self.assertEqual((bad.exception.code, bad.exception.detail), (400, detail))
        with self.assertRaises(Refusal) as video:
            api.voice(MATRIX_ROOM, 'start', {'offer': offer.replace('a=sendrecv', 'a=recvonly')})
        self.assertEqual(video.exception.detail,
                         'ChatGPT could not complete the Dot voice start request (a two-way audio offer is required)')

    def test_voice_refusals_read_as_the_bridge_wrote_them(self):
        offer = 'v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n'
        api, _ = self.api(('POST', f'/backend-api/tbo/{DOT}/voice/calls',
                           refused(403, {'detail': 'Voice tuning is <internal> only'})))
        with self.assertRaises(Refusal) as error:
            api.voice(MATRIX_ROOM, 'start', {'offer': offer})
        self.assertEqual((error.exception.code, error.exception.detail),
                         (502, 'ChatGPT rejected the Dot voice start request (HTTP 403: Voice tuning is internal only)'))

    def test_the_cloud_browser_wakes_the_computer_and_waits_for_it(self):
        statuses = ['offline', 'starting', 'connected']
        offer = 'v=0\r\nm=audio 9 UDP 0\r\na=inactive\r\nm=video 9 UDP 96\r\na=recvonly\r\n'
        environment = f'/backend-api/tbo/{DOT}/environment'
        api, fake = self.api(
            ('GET', environment + '/status', lambda _: Response({'status': statuses.pop(0)})),
            ('POST', environment + '/wake', Response(b'')),
            ('POST', '/realtime/cua', Response(b'v=0\r\nanswer', 'application/sdp')))
        self.assertEqual(api.computer(MATRIX_ROOM, offer), {'answer': 'v=0\r\nanswer'})
        method, path, query, data, headers = fake.calls[-1]
        self.assertEqual((method, path, headers['Content-type'], data), ('POST', '/realtime/cua', 'application/sdp',
                                                                         offer.encode()))
        self.assertEqual(parse_qs(query), {'source': ['aeon'], 'thread_id': [THREAD], 'aeon_id': [DOT]})
        with self.assertRaises(Refusal) as microphone:
            api.computer(MATRIX_ROOM, offer.replace('a=inactive', 'a=sendrecv'))
        self.assertEqual((microphone.exception.code, microphone.exception.detail),
                         (400, 'A view-only WebRTC offer is required'))

    def test_profile_reads_and_renames(self):
        current = {'id': DOT, 'display_name': 'Dot', 'avatar': 'pirate', 'avatar_type': 'preset'}
        patched = []

        def patch(request):
            patched.append(json.loads(request.data))
            return Response({**current, 'display_name': 'Moss Bot'})

        api, _ = self.api(('GET', f'/backend-api/tbo/{DOT}', lambda _: Response(current)),
                          ('PATCH', f'/backend-api/tbo/{DOT}', patch))
        self.assertEqual(api.profile(MATRIX_ROOM), {
            'name': 'Dot', 'avatar': 'pirate', 'avatars': ['sunglasses', 'bow-tie', 'balancing-ball', 'cowboy',
                                                         'beanie', 'mustache', 'pirate', 'feather', 'monocle',
                                                         'party-hat', 'bowler', 'headphones'],
            'rendered': False, 'restorable': False})
        self.assertEqual(api.profile(MATRIX_ROOM, {'name': '  Moss   Bot '})['name'], 'Moss Bot')
        self.assertEqual(patched, [{'display_name': 'Moss Bot'}])
        api.profile(MATRIX_ROOM, {'avatar': 'cowboy'})
        self.assertEqual(patched[-1], {'avatar': 'cowboy', 'only_if_default_avatar': False})
        for edit, detail in (({}, 'A name or avatar is required'), ({'name': 'x' * 41}, 'Use a name of 1 to 40 characters'),
                             ({'name': 'a\x1fb'}, 'Use a name of 1 to 40 characters'),
                             ({'avatar': 'crown'}, 'Unknown Dot avatar')):
            with self.assertRaises(Refusal) as bad:
                api.profile(MATRIX_ROOM, edit)
            self.assertEqual((bad.exception.code, bad.exception.detail), (400, detail))

    def test_a_character_uploads_its_picture_scaled_to_512(self):
        appearance = {'schemaVersion': 3, 'shape': 'rounded_triangle', 'hereCharacter': {'id': 'alfred'}}
        current = {'id': DOT, 'display_name': 'Dot', 'avatar_type': 'rendered-interactive',
                   'avatar_manifest': {'appearance': {'schemaVersion': 2, 'shape': 'circle'}, 'resource_bundle_id': 'b' * 64}}
        uploads, patched = [], []

        def upload(request):
            uploads.append((request.get_header('Content-type'), request.data))
            return Response({'snapshot': {'file_id': 'file-1'}})

        def patch(request):
            patched.append(json.loads(request.data))
            return Response({**current, 'avatar_manifest': {**patched[-1]['avatar_manifest']}})

        api, _ = self.api(('GET', f'/backend-api/tbo/{DOT}', lambda _: Response(current)),
                          ('PATCH', f'/backend-api/tbo/{DOT}', patch),
                          ('POST', '/backend-api/cloud-aeons/avatar-snapshots', upload))
        picture = encode_png(64, bytes([200, 100, 50, 255]) * 64 * 64)
        result = api.profile(MATRIX_ROOM, {'character': {'appearance': appearance,
                                                         'picture': base64.b64encode(picture).decode()}})
        self.assertEqual((result['character'], result['restorable'], result['appearance']), ('alfred', True, appearance))
        kind, body = uploads[0]
        self.assertTrue(kind.startswith('multipart/form-data; boundary='))
        png = body[body.index(b'\x89PNG'):]
        self.assertEqual(struct.unpack('>II', png[16:24]), (512, 512))
        self.assertIn(b'name="avatar_manifest"', body)
        self.assertEqual(patched[0]['avatar_type'], 'rendered-interactive')
        self.assertEqual(patched[0]['avatar_manifest'], {
            'schema_version': 1, 'resource_bundle_id': 'b0c8e5cd46036005caeb910fb296863b7f9d79761438d95e0828e06522dcc614',
            'appearance': appearance, 'snapshot': {'file_id': 'file-1'}})
        with self.assertRaises(Refusal) as preset:
            api.profile(MATRIX_ROOM, {'avatar': 'cowboy'})
        self.assertEqual(preset.exception.detail, 'This Dot uses a character from ChatGPT; pick a character instead')

    def test_scaling_matches_the_bridge(self):
        # A 2 pixel image doubled: bilinear on premultiplied colors with clamped edges.
        source = premultiply(bytearray([255, 0, 0, 255, 0, 0, 255, 128] * 2))
        out = scale(source, 2, 4)
        self.assertEqual(list(out[0:4]), [255, 0, 0, 255])
        self.assertEqual(list(out[4:8]), [191, 0, 32, 223])
        self.assertEqual(list(out[12:16]), list(source[4:8]))
        width, height, pixels = decode_png(encode_png(4, out))
        self.assertEqual((width, height, len(pixels)), (4, 4, 64))
        self.assertEqual(snapshot_png(encode_png(512, bytearray(512 * 512 * 4)))[:8], b'\x89PNG\r\n\x1a\n')

    def test_history_keeps_what_older_questions_asked(self):
        def row(key, created, sender=DOT_MEMBER, **content):
            return {'id': key, 'created_at': created, 'account_user_id': sender, 'content': {'text': '', **content}}

        choice = {'request_id': 'r', 'thread_id': 't', 'turn_id': 'u', 'params': {
            'threadId': 't', 'message': 'Pick one', 'requestedSchema': {
                'type': 'object', 'properties': {'pick': {'type': 'string', 'enum': ['a', 'b'],
                                                          'enumNames': ['Apples', 'Bananas']}}}}}
        approval = {'request_id': 'r', 'thread_id': 't', 'status': 'Declined', 'params': {
            'threadId': 't', 'message': 'Send it?', 'requestedSchema': {'type': 'object', 'properties': {}}}}
        picker = row('p', '2026-12-01T10:00:03Z', text='Which?')
        picker['message_metadata'] = {'option_picker': {'options': ['One', 'Two'], 'selected': 1}}
        rows = [
            row('late', '2026-12-03T00:00:00Z', text='after linking'),
            row('a', '2026-12-01T10:00:02.500Z', elicitation=approval),
            row('c', '2026-12-01T10:00:01.120000Z', elicitation=choice),
            {**row('gone', '2026-12-01T10:00:00Z', text='deleted'), 'deleted_at': '2026-12-01T11:00:00Z'},
            row('stranger', '2026-12-01T10:00:00Z', sender='someone', text='not here'),
            row('file', '2026-12-01T09:00:00+00:00', sender=HUMAN, attachments=[{'id': 'f'}]),
            picker,
        ]
        pages = {'before=base': {'items': rows, 'prev_cursor': 'older-1'}}

        def messages(request):
            query = urlsplit(request.full_url).query
            if 'around=base' in query:
                return refused(404, {'detail': 'Not Found'})
            return Response(pages[next(key for key in pages if key in query)])

        api, _ = self.api(('GET', f'/backend-api/messaging/rooms/{ROOM}/messages', messages))
        page = api.history(MATRIX_ROOM)
        self.assertEqual(page['before'], 'older-1')
        self.assertEqual(page['messages'], [
            {'id': 'dot-history:file', 'text': 'Attachment in ChatGPT', 'self': True,
             'timestamp': '2026-12-01T09:00:00Z', 'attachment': True},
            {'id': 'dot-history:c', 'text': 'Pick one', 'self': False, 'timestamp': '2026-12-01T10:00:01.12Z',
             'event': {'type': 'choice', 'prompt': 'Pick one', 'options': ['Apples', 'Bananas']}},
            {'id': 'dot-history:a', 'text': 'Send it?', 'self': False, 'timestamp': '2026-12-01T10:00:02.5Z',
             'event': {'type': 'approval', 'title': 'Send it?', 'status': 'declined'}},
            {'id': 'dot-history:p', 'text': 'Which?', 'self': False, 'timestamp': '2026-12-01T10:00:03Z',
             'event': {'type': 'choice', 'prompt': 'Which?', 'options': ['One', 'Two'], 'answer': 'Two'}},
        ])

    def test_history_cursor_rules(self):
        full = [{'id': f'm{i}', 'created_at': f'2026-12-01T10:{i:02d}:00Z', 'account_user_id': DOT_MEMBER,
                 'content': {'text': 'x'}} for i in range(32)]
        replies = {'before=base': refused(404, {'detail': 'Not Found'}), 'limit=32&': None}

        def messages(request):
            query = urlsplit(request.full_url).query
            if 'around' in query:
                return refused(404, {'detail': 'Not Found'})
            if 'before=base' in query:
                return replies['before=base']
            if 'before=m0' in query:
                return Response({'items': full[:1], 'prev_cursor': 'm0'})
            return Response({'items': full})

        api, _ = self.api(('GET', f'/backend-api/messaging/rooms/{ROOM}/messages', messages))
        # The linked message is gone: start from the newest page; a full page without
        # prev_cursor continues from its oldest message.
        self.assertEqual(api.history(MATRIX_ROOM)['before'], 'm0')
        self.assertEqual(api.history(MATRIX_ROOM, 'm0')['before'], '')
        with self.assertRaises(Refusal) as long:
            api.history(MATRIX_ROOM, 'x' * 513)
        self.assertEqual(long.exception.code, 400)

    def test_look_reads_dots_name_and_picture(self):
        picture = encode_png(4, bytearray(64))
        api, _ = self.api(('GET', '/pic.png', Response(picture, 'image/png')))
        look = api.look(MATRIX_ROOM)
        self.assertEqual(look, {'name': 'Moss', 'avatarUrl': 'https://files.oaiusercontent.com/pic.png?sig=1',
                                'avatarId': 'https://files.oaiusercontent.com/pic.png'})
        self.assertEqual(api.picture(look['avatarUrl']), ('image/png', picture))
        with self.assertRaises(Exception):
            api.picture('https://example.com/pic.png')


class ParsingTest(unittest.TestCase):
    def test_timestamps_are_written_as_go_writes_them(self):
        self.assertEqual(instant('2026-12-01T10:00:00.120000Z')[2], '2026-12-01T10:00:00.12Z')
        self.assertEqual(instant('2026-12-01T10:00:00+00:00')[2], '2026-12-01T10:00:00Z')
        self.assertEqual(instant('2026-12-01T15:30:00+05:30')[:2], instant('2026-12-01T10:00:00Z')[:2])
        self.assertIsNone(instant(None))

    def test_choices_follow_the_bridge(self):
        def asking(field, **extra):
            return {'request_id': 'r', 'thread_id': 't', 'params': {
                'threadId': 't', 'message': 'Q', 'requestedSchema': {'type': 'object', 'properties': {'f': field}},
                **extra}}

        # Without ChatGPT's confirmation marker a yes/no field is a question with two answers.
        self.assertEqual(choices(asking({'type': 'boolean'})), [('Yes', True), ('No', False)])
        self.assertEqual(choices(asking({'type': 'string', 'oneOf': [{'const': 'a', 'title': 'A'}, {'const': 'b'}]})),
                         [('A', 'a'), ('b', 'b')])
        self.assertIsNone(choices(asking({'type': 'string', 'enum': ['a'], 'enumNames': []})))
        self.assertIsNone(choices(asking({'type': 'string', 'enum': ['a'], 'pattern': 'x'})))
        self.assertIsNone(choices(asking({'type': 'string', 'enum': ['a']}, serverName='browser')))

    def test_summaries_add_reasons_fields_and_tool_parameters(self):
        elicitation = {'request_id': 'r', 'thread_id': 't', 'params': {
            'threadId': 't', 'message': 'Run the tool?', 'requestedSchema': {'type': 'object', 'properties': {}},
            '_meta': {'codex_approval_kind': 'mcp_tool_call', 'reason': 'It needs files',
                      'tool_params': {'b': 2, 'a': 'one'}}}}
        self.assertEqual(elicitation_summary(elicitation), 'Run the tool?\n\nIt needs files\n\na: one\n\nb: 2')
        self.assertEqual(history_card({'content': {'text': 'Run the tool?', 'elicitation': elicitation}}),
                         {'type': 'approval', 'title': 'Run the tool?\n\nRun the tool?\n\nIt needs files\n\na: one\n\nb: 2',
                          'status': 'pending'})



class ReviewFixesTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.db = Path(self.scratch.name) / 'bridge.db'
        bridge_db(self.db, token())

    def tearDown(self):
        self.scratch.cleanup()

    def test_a_dropped_connection_mid_body_is_a_refusal_not_a_crash(self):
        from http.client import IncompleteRead

        class Dropped(Response):
            def read(self, limit=-1):
                raise IncompleteRead(b'{"te')

        fake = FakeChatGPT([('GET', f'/backend-api/tbo/{DOT}/activity/header', lambda _: Dropped()), room_rule()])
        api = DotChatGPT(self.db, OWNER, opener=fake, sleep=lambda _: None)
        with self.assertRaises(Refusal) as error:
            api.activity(MATRIX_ROOM)
        self.assertEqual(error.exception.code, 502)

    def test_upstream_detail_keeps_chatgpts_own_text(self):
        body = b'{"detail": {"code": "voice_internal", "message": "Internal only"}}'
        error = HTTPError('https://chatgpt.com/backend-api/x', 403, 'no', Message(), BytesIO(body))
        from dot_chatgpt import upstream_error
        found = upstream_error(error)
        self.assertEqual((found.detail, found.body),
                         ('Internal only', '{"code": "voice_internal", "message": "Internal only"}'))

    def test_bad_pictures_and_characters_are_refused_cleanly(self):
        from dot_chatgpt import Failure, appearance_character, manifest_appearance
        broken = b'\x89PNG\r\n\x1a\n' + struct.pack('>I', 2) + b'IHDR' + b'\0\0' + b'\0' * 4
        with self.assertRaises(Failure):
            decode_png(broken)
        # A tiny IDAT that inflates far past the picture's size is cut off, not expanded.
        header = struct.pack('>IIBBBBB', 64, 64, 8, 6, 0, 0, 0)
        bomb = (b'\x89PNG\r\n\x1a\n' + struct.pack('>I', 13) + b'IHDR' + header + b'\0' * 4
                + struct.pack('>I', 0) + b'IDAT' + b'\0' * 4)
        payload = zlib.compress(b'\0' * (50 << 20))
        bomb = bomb[:-12] + struct.pack('>I', len(payload)) + b'IDAT' + payload + b'\0' * 4
        width, height, pixels = decode_png(bomb)
        self.assertEqual((width, height, len(pixels)), (64, 64, 64 * 64 * 4))
        with self.assertRaises(Failure):
            appearance_character({'schemaVersion': 1, 'shape': 's', 'hereCharacter': {'id': 'a'}, 'sourceCharacter': 'x'})
        self.assertEqual(appearance_character({'schemaVersion': 1, 'shape': 's', 'sourceCharacter': {'id': 'b'}}), 'b')
        self.assertEqual(manifest_appearance({'appearance': {'shape': 's'}, 'resource_bundle_id': 7}), (None, ''))

    def test_timestamps_with_long_fractions_or_bad_dates(self):
        from dot_chatgpt import Failure
        self.assertEqual(instant('2026-12-01T10:00:00.1234567891Z')[1:], (123456789, '2026-12-01T10:00:00.123456789Z'))
        with self.assertRaises(Failure):
            instant('2026-13-01T10:00:00Z')

    def test_a_read_that_started_before_an_edit_is_ignored(self):
        from dot_matrix import DotConversation
        with tempfile.TemporaryDirectory() as data:
            dot = DotConversation(Path(data))
            dot.select_account('one')
            dot.room = MATRIX_ROOM
            generation = dot.generation
            dot.stale_look()
            with unittest.mock.patch.object(dot.chatgpt, 'look', return_value={'name': 'Old'}):
                dot._fetch_look('one', MATRIX_ROOM, None, generation)
            self.assertIsNone(dot.look_cache)
            with unittest.mock.patch.object(dot.chatgpt, 'look', return_value={'name': 'New'}):
                dot._fetch_look('one', MATRIX_ROOM, None, dot.generation)
            self.assertEqual(dot.look_cache[3], {'name': 'New'})


if __name__ == '__main__':
    unittest.main()
