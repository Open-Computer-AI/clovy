import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch
from urllib.parse import parse_qs, urlsplit

from bug_report import MAX_URL, REPO, agent_summary, details, issue_url, scrub
from inbox_server import Handler, Inbox


def body_of(url):
    return parse_qs(urlsplit(url).query)['body'][0]


class ScrubTests(unittest.TestCase):
    def test_removes_secrets_emails_and_quoted_text_even_mid_line(self):
        secrets = [
            'Authorization: Bearer abc.def-ghi',
            'key sk-' + 'a' * 30 + ' rejected',
            'slack xoxb-123-456-abcDEF failed',
            'jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_part-1 expired',
            'hash ' + 'ab12' * 10 + ' end',
            'from me@example.com to you',
            'sent "see you at 5 tomorrow" ok',
        ]
        for line in secrets:
            cleaned = scrub(line)
            self.assertIn('[removed]', cleaned, line)
        self.assertNotIn('abc.def', scrub(secrets[0]))
        self.assertNotIn('see you', scrub(secrets[6]))
        self.assertTrue(scrub(secrets[1]).endswith('rejected'))
        self.assertEqual(scrub('GET /api/status 500'), 'GET /api/status 500')

    def test_removes_any_secret_looking_key_and_url_queries_and_logins(self):
        for line, leaked in [
            ('refresh access_token=Ab12cd failed', 'Ab12cd'),
            ('x-api-key: k_live_77 rejected', 'k_live_77'),
            ('session_id=s3ss1on ok', 's3ss1on'),
            ('client_secret=shh ok', 'shh'),
            ('auth=abc123 ok', 'abc123'),
            ('GET https://login.wajo.ai/cb?code=xyz789&state=st8 302', 'xyz789'),
            ('GET https://user:pa55@host.example/path 500', 'pa55'),
        ]:
            self.assertNotIn(leaked, scrub(line), line)
        self.assertIn('https://login.wajo.ai/cb?[removed]', scrub('GET https://login.wajo.ai/cb?code=xyz789 302'))
        self.assertEqual(scrub('KeyError: route'), 'KeyError: route')

    def test_a_secret_pair_after_another_key_is_still_removed(self):
        for line in ('request: password=hunter2', 'user=bob token=t0k3n', 'a:b:c key=k3y'):
            self.assertNotIn(line.split('=')[-1], scrub(line), line)
        self.assertEqual(scrub('status=500 path=/api/x'), 'status=500 path=/api/x')

    def test_a_quote_cut_off_by_the_length_limit_is_still_removed(self):
        line = 'sent "' + 'private words ' * 100
        self.assertNotIn('private', scrub(line))

    def test_removes_other_auth_schemes_bare_secrets_and_cloud_keys(self):
        for line, leaked in [
            ('Authorization: Basic dXNlcjpwYXNzd29yZA', 'dXNlcjpwYXNzd29yZA'),
            ('Token ghs_abcd1234 rejected', 'ghs_abcd1234'),
            ('Digest abc999 failed', 'abc999'),
            ('Authorization: Basic abcdefXYZ', 'abcdefXYZ'),
            ('password letmein rejected', 'letmein'),
            ('api-key opensesame bad', 'opensesame'),
            ('token abc123def expired', 'abc123def'),
            ('password hunter2 wrong', 'hunter2'),
            ('aws AKIAIOSFODNN7EXAMPLE denied', 'AKIAIOSFODNN7EXAMPLE'),
            ('github ghp_' + 'x' * 20 + ' bad', 'ghp_'),
        ]:
            self.assertNotIn(leaked, scrub(line), line)
        self.assertEqual(scrub('Token refresh failed'), 'Token refresh failed')

    def test_removes_the_account_name_from_home_paths(self):
        home = str(Path.home())
        for line in (f'OSError: {home}/Library/x.db locked', 'at /Users/alice/proj/a.py line 3',
                     'File "/home/bob/app/x.py", line 9'):
            cleaned = scrub(line)
            self.assertNotIn('/Users/alice', cleaned)
            self.assertNotIn('/home/bob', cleaned)
            self.assertNotIn(home, cleaned)
        self.assertIn('~/proj/a.py', scrub('at /Users/alice/proj/a.py line 3'))

    def test_keeps_log_timestamps(self):
        self.assertEqual(scrub('2026-12-12 15:02:03,123 ERROR boom'), '2026-12-12 15:02:03,123 ERROR boom')

    def test_removes_phone_numbers_and_imessage_handles(self):
        line = 'Error sending to +14155551234 chat iMessage;-;+14155551234 (415) 555-1234'
        cleaned = scrub(line)
        self.assertNotIn('5551234', cleaned)
        self.assertNotIn('555-1234', cleaned)
        self.assertEqual(scrub('GET /api/status 500 in 1234 ms'), 'GET /api/status 500 in 1234 ms')

    def test_a_huge_log_line_is_scrubbed_quickly(self):
        import time
        started = time.monotonic()
        for line in ('a' * 200_000, 'token' * 40_000, 'x-' * 100_000 + 'key'):
            self.assertLessEqual(len(scrub(line)), 1000)
        self.assertLess(time.monotonic() - started, 1.0)


class SummaryTests(unittest.TestCase):
    def test_counts_dot_and_grok_and_lists_the_rest_without_names(self):
        ready = {'label': 'Ready', 'detail': '', 'ready': True}
        off = {'label': 'Connect', 'detail': '', 'ready': False}
        statuses = {
            'dot': ready, 'dot-abc': ready, 'dot-def': off,
            'grok': ready, 'instinct': ready, 'boardy': off,
            'fo-chat1': ready, 'fo-chat2': ready, 'slack': ready,
        }
        self.assertEqual(agent_summary({'statuses': statuses}),
                         ['Dot ×2', 'Grok ×1', 'Fo', 'Instinct (iMessage)', 'Slack'])
        self.assertEqual(agent_summary({}), [])


class UrlTests(unittest.TestCase):
    info = {'version': '0.2.0', 'commit': 'f2d4030', 'os': 'macOS 27.0', 'arch': 'arm64',
            'agents': ['Dot ×6', 'Grok ×1'], 'errors': ['15:02 GET /api/grok/inspector 500']}

    def test_points_at_the_fixed_repo_with_labels_and_an_agent_title(self):
        url = issue_url('Inspector is blank\nafter switching account', 'Grok', self.info)
        self.assertTrue(url.startswith(f'https://github.com/{REPO}/issues/new?'))
        query = parse_qs(urlsplit(url).query)
        self.assertEqual(query['labels'], ['bug,from-app'])
        self.assertEqual(query['title'], ['[Grok] Inspector is blank'])
        body = query['body'][0]
        self.assertIn('Clovy 0.2.0 (commit f2d4030)', body)
        self.assertIn('Dot ×6, Grok ×1', body)
        self.assertIn('/api/grok/inspector 500', body)

    def test_title_is_cut_to_80_characters_and_any_agent_has_no_tag(self):
        url = issue_url('x' * 200, '', None)
        title = parse_qs(urlsplit(url).query)['title'][0]
        self.assertEqual(len(title), 80)
        self.assertFalse(title.startswith('['))

    def test_without_details_the_body_is_only_the_text(self):
        self.assertEqual(body_of(issue_url('Just this', 'Dot', None)), 'Just this')

    def test_long_logs_and_non_ascii_text_stay_under_the_limit_newest_first(self):
        errors = [f'{n:05d} Traceback line ' + 'e' * 60 for n in range(300)]
        url = issue_url('नमस्ते 👋 ' * 500, 'Dot', {**self.info, 'errors': errors})
        self.assertLess(len(url), MAX_URL)
        body = body_of(url)
        self.assertIn('00299 Traceback', body)
        self.assertNotIn('00000 Traceback', body)


class DetailsTests(unittest.TestCase):
    def test_version_and_commit_keep_only_safe_characters(self):
        info = details({}, Path('/nonexistent'), '0.2.0 <script>', 'abc1234\nInjected')
        self.assertEqual((info['version'], info['commit']), ('unknown', 'unknown'))
        self.assertEqual(details({}, Path('/nonexistent'), '0.2.0', 'f2d4030')['version'], '0.2.0')

    def test_reads_only_error_lines_scrubbed_and_survives_a_missing_log(self):
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / 'agent-hub.log'
            log.write_text('started fine\nTraceback (most recent call last)\n'
                           'GET /api/x 502 Bearer secret-token\nall good\n')
            info = details({'statuses': {}}, log, '0.2.0', 'abc1234')
            self.assertEqual(info['errors'], ['Traceback (most recent call last)', 'GET /api/x 502 Bearer [removed]'])
            self.assertEqual(info['version'], '0.2.0')
            self.assertEqual(details({}, Path(scratch) / 'missing.log', '0.2.0', 'x')['errors'], [])


class RouteTests(unittest.TestCase):
    def handler(self, inbox, method, path, body=None):
        handler = Handler.__new__(Handler)
        handler.server = type('Server', (), {'inbox': inbox})()
        handler.command = method
        handler.path = path
        handler.headers = {'Host': '127.0.0.1:4391', 'Origin': 'http://127.0.0.1:4391',
                           'Cookie': f'inbox_session={inbox.session}'}
        return handler

    def post(self, inbox, body):
        handler = self.handler(inbox, 'POST', '/api/report-bug')
        with patch.object(handler, 'json') as reply, patch.object(handler, 'read_body', return_value=body), \
                patch.object(Inbox, 'connections', return_value={'statuses': {}}):
            handler.route()
        return reply

    def test_rejects_blank_text_and_bad_types_without_dropping_the_connection(self):
        opened = MagicMock()
        inbox = Inbox('http://127.0.0.1:4391', open_url=opened)
        for body in ({'text': '   ', 'agent': 'Dot'}, {'text': 'Hi', 'agent': 5}, {'text': 7},
                     {'text': 'Hi', 'agent': 'Anything I like'}, {'text': 'Hi', 'agent': ['Dot']}):
            reply = self.post(inbox, body)
            self.assertEqual(reply.call_args.args[1], 400, body)
        opened.assert_not_called()

    def test_opens_the_fixed_repo_and_ignores_a_url_in_the_request(self):
        opened = MagicMock()
        inbox = Inbox('http://127.0.0.1:4391', open_url=opened)
        reply = self.post(inbox, {'text': 'Broken', 'agent': 'Dot', 'details': True, 'version': '0.2.0',
                                  'commit': 'abc', 'url': 'https://evil.example/', 'repo': 'someone/else'})
        self.assertEqual(reply.call_args.args, ({'opened': True},))
        opened.assert_called_once()
        self.assertTrue(opened.call_args.args[0].startswith(f'https://github.com/{REPO}/issues/new?'))

    def test_details_route_previews_what_would_be_sent(self):
        inbox = Inbox('http://127.0.0.1:4391')
        handler = self.handler(inbox, 'GET', '/api/report-bug/details?version=0.2.0&commit=abc')
        with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value={'statuses': {}}):
            handler.route()
        info = reply.call_args.args[0]
        self.assertEqual((info['version'], info['commit']), ('0.2.0', 'abc'))
        self.assertIn('errors', info)


    def test_the_report_counts_the_dots_clovy_core_names(self):
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'instinct': {'ready': True}}}
        for header, agents in (('2', ['Dot ×2', 'Instinct (iMessage)']), ('0', ['Instinct (iMessage)']),
                               ('x', ['Instinct (iMessage)']), ('65', ['Instinct (iMessage)']),
                               (None, ['Instinct (iMessage)'])):
            handler = self.handler(inbox, 'GET', '/api/report-bug/details')
            handler.headers['X-Clovy-Messages-Ready'] = 'instinct'
            if header is not None:
                handler.headers['X-Clovy-Dot-Ready'] = header
            with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
                handler.route()
            self.assertEqual(reply.call_args.args[0]['agents'], agents, header)

    def test_the_report_counts_the_grok_bots_clovy_core_names(self):
        # The core serves Grok and names its ready bots: its header is the only source, and a
        # Grok entry from anywhere else is not counted.
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'grok': {'ready': True}, 'grok-abc': {'ready': True}, 'instinct': {'ready': True}}}
        for header, agents in (('3', ['Grok ×3', 'Instinct (iMessage)']), ('0', ['Instinct (iMessage)']),
                               ('x', ['Instinct (iMessage)']), (None, ['Instinct (iMessage)'])):
            handler = self.handler(inbox, 'GET', '/api/report-bug/details')
            handler.headers['X-Clovy-Messages-Ready'] = 'instinct'
            if header is not None:
                handler.headers['X-Clovy-Grok-Ready'] = header
            with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
                handler.route()
            self.assertEqual(reply.call_args.args[0]['agents'], agents, header)

    def test_the_report_lists_fo_when_clovy_core_names_ready_fo_chats(self):
        # The core serves Fo's account chats and names the ready ones; its header is the only
        # source for them.
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'fo-abc': {'ready': True}, 'instinct': {'ready': True}}}
        for header, agents in (('2', ['Fo', 'Instinct (iMessage)']), ('0', ['Instinct (iMessage)']),
                               ('x', ['Instinct (iMessage)']), (None, ['Instinct (iMessage)'])):
            handler = self.handler(inbox, 'GET', '/api/report-bug/details')
            handler.headers['X-Clovy-Messages-Ready'] = 'instinct'
            if header is not None:
                handler.headers['X-Clovy-Fo-Ready'] = header
            with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
                handler.route()
            self.assertEqual(reply.call_args.args[0]['agents'], agents, header)
        # An iMessage Fo status from anywhere but the core's header is not counted.
        imessage = {'statuses': {'fo': {'ready': True}}}
        handler = self.handler(inbox, 'GET', '/api/report-bug/details')
        handler.headers['X-Clovy-Fo-Ready'] = '0'
        with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=imessage):
            handler.route()
        self.assertEqual(reply.call_args.args[0]['agents'], [])

    def test_the_report_takes_apple_messages_from_clovy_core_when_it_serves_them(self):
        # Clovy's core serves Instinct, Fo and Boardy over iMessage and names the ready ones; its
        # header, even an empty one, is the only source for those three. Without the header none
        # of them counts, whatever this service's own statuses say.
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'instinct': {'ready': True}, 'fo': {'ready': True}, 'slack': {'ready': True}}}
        for header, agents in (('instinct,boardy', ['Instinct (iMessage)', 'Boardy (iMessage)', 'Slack']),
                               ('fo', ['Fo', 'Slack']), ('', ['Slack']), ('nobody, fo ', ['Fo', 'Slack']),
                               (None, ['Slack'])):
            handler = self.handler(inbox, 'GET', '/api/report-bug/details')
            if header is not None:
                handler.headers['X-Clovy-Messages-Ready'] = header
            with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
                handler.route()
            self.assertEqual(reply.call_args.args[0]['agents'], agents, header)

    def test_the_messages_header_does_not_touch_the_account_fo_the_core_serves(self):
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'fo-abc': {'ready': True}, 'instinct': {'ready': True}}}
        handler = self.handler(inbox, 'GET', '/api/report-bug/details')
        handler.headers['X-Clovy-Messages-Ready'] = ''
        handler.headers['X-Clovy-Fo-Ready'] = '1'
        with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
            handler.route()
        self.assertEqual(reply.call_args.args[0]['agents'], ['Fo'])

    def test_only_the_cores_header_counts_dots(self):
        # A Dot entry from anywhere else is not counted: the core's header is the only source.
        inbox = Inbox('http://127.0.0.1:4391')
        found = {'statuses': {'dot': {'ready': True}, 'dot-abc': {'ready': True}}}
        handler = self.handler(inbox, 'GET', '/api/report-bug/details')
        with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value=found):
            handler.route()
        self.assertEqual(reply.call_args.args[0]['agents'], [])


if __name__ == '__main__':
    unittest.main()
