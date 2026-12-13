import unittest
from unittest.mock import MagicMock, patch

from inbox_server import Handler, Inbox
from slack_direct import SlackDirect, SlackError, dm_id


DM = 'D0123456789'
ROOT = '1796109100.846839'
REPLY = '1796109101.846839'


class SlackDirectTests(unittest.TestCase):
    def setUp(self):
        self.slack = SlackDirect()
        self.slack.connection = {
            'user': 'user-test-token', 'app': 'app-test-token', 'actor': 'U123',
            'team': 'T123', 'channel': DM, 'workspace': 'Test Slack',
        }

    def test_read_and_send_share_the_original_thread_root(self):
        parent = {'ts': ROOT, 'text': 'Thread root', 'user': 'U999', 'thread_ts': ROOT}
        reply = {'ts': REPLY, 'text': 'A threaded reply', 'user': 'U123'}
        with patch('slack_direct.slack_api', side_effect=[
            {'messages': [{**parent, 'reply_count': 2, 'latest_reply': REPLY}]},
            {'messages': [parent, reply]},
            {'messages': [parent]},
            {'message': reply},
        ]) as api:
            self.assertEqual(self.slack.threads()['threads'][0]['id'], ROOT)
            self.assertEqual(self.slack.thread(ROOT)['messages'][0]['text'], 'Thread root')
            self.assertEqual(self.slack.send(ROOT, 'A threaded reply')['id'], REPLY)
        history, send = api.call_args_list[2:]
        self.assertEqual(history.kwargs['channel'], DM)
        self.assertEqual(history.kwargs['ts'], ROOT)
        self.assertEqual(send.args[1], 'chat.postMessage')
        self.assertEqual(send.kwargs['channel'], DM)
        self.assertEqual(send.kwargs['thread_ts'], ROOT)
        self.assertEqual(self.slack.updates(0)['events'], [
            {'thread': ROOT, 'incoming': False, 'ts': REPLY},
        ])

    def test_thread_list_carries_slack_title_and_latest_line(self):
        parent = {'ts': ROOT, 'text': 'New Assistant Thread', 'user': 'U999', 'thread_ts': ROOT,
                  'reply_count': 3, 'latest_reply': REPLY,
                  'assistant_app_thread': {'title': 'Plan the launch'}}
        latest = {'ts': REPLY, 'text': 'Ship it *today*', 'user': 'U123'}

        def api(token, method, **fields):
            if method == 'conversations.history':
                return {'messages': [parent]}
            self.assertEqual(method, 'conversations.replies')
            self.assertEqual(fields['oldest'], REPLY)
            self.assertEqual(fields['inclusive'], 'true')
            return {'messages': [parent, latest]}

        with patch('slack_direct.slack_api', side_effect=api) as calls:
            item = self.slack.threads()['threads'][0]
            self.slack.threads()
        self.assertEqual(item['title'], 'Plan the launch')
        self.assertEqual(item['preview'], 'Ship it *today*')
        self.assertTrue(item['previewSelf'])
        # The latest line is fetched once per new reply, not on every refresh.
        self.assertEqual([c.args[1] for c in calls.call_args_list].count('conversations.replies'), 1)

    def test_thread_list_survives_a_failed_latest_line(self):
        parent = {'ts': ROOT, 'text': 'Root', 'user': 'U999', 'thread_ts': ROOT,
                  'reply_count': 1, 'latest_reply': REPLY}

        def api(token, method, **fields):
            if method == 'conversations.history':
                return {'messages': [parent]}
            raise SlackError('Slack is limiting history requests. Try again shortly.', 429)

        with patch('slack_direct.slack_api', side_effect=api):
            item = self.slack.threads()['threads'][0]
        self.assertEqual(item['id'], ROOT)
        self.assertNotIn('preview', item)

    def test_files_arrive_as_attachments_not_text(self):
        parent = {'ts': ROOT, 'text': 'See these', 'user': 'U999',
                  'files': [{'name': 'tv-desktop.png'}, {'title': 'Receptionist page'}]}
        with patch('slack_direct.slack_api', return_value={'messages': [parent]}):
            message = self.slack.thread(ROOT)['messages'][0]
        self.assertEqual(message['text'], 'See these')
        self.assertEqual(message['attachmentNames'], ['tv-desktop.png', 'Receptionist page'])

    def test_only_authenticated_inbox_origin_can_post_to_a_thread(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None, 'http://127.0.0.1:1421',
                      slack=self.slack)
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = 'POST'
        handler.path = '/api/slack/threads/' + ROOT
        handler.headers = {
            'Host': '127.0.0.1:4391', 'Cookie': f'inbox_session={inbox.session}',
            'Origin': 'http://127.0.0.1:1422',
        }
        with patch.object(handler, 'read_body', return_value={'text': 'Test reply'}), \
                patch.object(handler, 'json') as respond, \
                patch.object(self.slack, 'send', return_value={'id': REPLY}) as send:
            handler.route()
            self.assertEqual(respond.call_args.args[1], 403)
            send.assert_not_called()
            handler.headers['Origin'] = 'http://127.0.0.1:1421'
            handler.route()
            send.assert_called_once_with(ROOT, 'Test reply')

    def test_slack_permalink_must_resolve_to_a_direct_conversation(self):
        self.assertEqual(dm_id(f'https://example.slack.com/archives/{DM}/p1796109100846839'), DM)
        self.assertIsNone(dm_id(f'https://example.net/archives/{DM}/p1796109100846839'))
        self.assertIsNone(dm_id('C0123456789'))

    def test_signed_in_composer_opens_the_verified_thread_root(self):
        message_path = f'/{DM}/p{ROOT.replace(".", "")}'
        with patch('slack_direct.slack_api', return_value={
            'channel': DM, 'permalink': 'https://example.slack.com/archives' + message_path
            + f'?thread_ts={ROOT}&cid={DM}',
        }) as api:
            self.assertEqual(self.slack.composer(ROOT), {
                'url': f'https://example.slack.com/messages{message_path}?thread_ts={ROOT}',
                'channel': DM, 'root': ROOT, 'team': 'T123',
            })
        api.assert_called_once_with('user-test-token', 'chat.getPermalink',
                                    http_method='GET', channel=DM, message_ts=ROOT)

        with patch('slack_direct.slack_api', return_value={
            'channel': DM, 'permalink': 'https://example.slack.com/archives' + message_path
            + f'?thread_ts={REPLY}&cid={DM}',
        }):
            with self.assertRaises(SlackError):
                self.slack.composer(ROOT)
