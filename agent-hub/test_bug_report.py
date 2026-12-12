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
        inbox = Inbox('http://127.0.0.1:4391', None, None, open_url=opened)
        for body in ({'text': '   ', 'agent': 'Dot'}, {'text': 'Hi', 'agent': 5}, {'text': 7}):
            reply = self.post(inbox, body)
            self.assertEqual(reply.call_args.args[1], 400, body)
        opened.assert_not_called()

    def test_opens_the_fixed_repo_and_ignores_a_url_in_the_request(self):
        opened = MagicMock()
        inbox = Inbox('http://127.0.0.1:4391', None, None, open_url=opened)
        reply = self.post(inbox, {'text': 'Broken', 'agent': 'Dot', 'details': True, 'version': '0.2.0',
                                  'commit': 'abc', 'url': 'https://evil.example/', 'repo': 'someone/else'})
        self.assertEqual(reply.call_args.args, ({'opened': True},))
        opened.assert_called_once()
        self.assertTrue(opened.call_args.args[0].startswith(f'https://github.com/{REPO}/issues/new?'))

    def test_details_route_previews_what_would_be_sent(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None)
        handler = self.handler(inbox, 'GET', '/api/report-bug/details?version=0.2.0&commit=abc')
        with patch.object(handler, 'json') as reply, patch.object(Inbox, 'connections', return_value={'statuses': {}}):
            handler.route()
        info = reply.call_args.args[0]
        self.assertEqual((info['version'], info['commit']), ('0.2.0', 'abc'))
        self.assertIn('errors', info)


if __name__ == '__main__':
    unittest.main()
