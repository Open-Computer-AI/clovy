"""Slack's live feed, read from Clovy's core.

The core runs the Socket Mode websocket and streams one JSON event per line; these pin
what Agent Hub does with that stream: what it sends, what it publishes, and when it
reconnects or stops.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading
import time
import unittest

from slack_direct import WATCH_PATH, SlackDirect


KEY = 'a' * 64
CONNECTION = {'app': 'xapp-test', 'channel': 'D0123456789', 'team': 'T1', 'actor': 'U1',
              'user': 'xoxp-test', 'workspace': 'Test Slack'}


def wait_for(check, timeout=3.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if check():
            return True
        time.sleep(0.02)
    return check()


class FakeCore:
    """A stand-in for the core's watch route: each request takes the next script, a list of
    lines to stream; `'hold'` keeps the stream open until the client hangs up."""

    def __init__(self, scripts, status=200):
        self.scripts = list(scripts)
        self.status = status
        self.requests = []
        self.hung_up = threading.Event()
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = 'HTTP/1.1'

            def log_message(self, *_):
                pass

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get('Content-Length') or 0))
                fake.requests.append({'path': self.path, 'host': self.headers.get('Host'),
                                      'key': self.headers.get('X-Mossline-Native'),
                                      'body': json.loads(body)})
                if fake.status != 200:
                    self.send_response(fake.status)
                    self.send_header('Content-Length', '0')
                    self.end_headers()
                    return
                script = fake.scripts.pop(0) if fake.scripts else ['hold']
                self.send_response(200)
                self.send_header('Content-Type', 'application/x-ndjson')
                self.send_header('Transfer-Encoding', 'chunked')
                self.end_headers()
                try:
                    for line in script:
                        if line == 'hold':
                            while not fake.closing.is_set():
                                self.chunk(b'\n')
                                time.sleep(0.05)
                            return
                        self.chunk((line if isinstance(line, str) else json.dumps(line)).encode() + b'\n')
                    self.wfile.write(b'0\r\n\r\n')
                    self.wfile.flush()
                except OSError:
                    fake.hung_up.set()
                self.close_connection = True

            def chunk(self, data):
                self.wfile.write(f'{len(data):x}\r\n'.encode() + data + b'\r\n')
                self.wfile.flush()

        self.closing = threading.Event()
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.address = f'127.0.0.1:{self.server.server_port}'

    def close(self):
        self.closing.set()
        self.server.shutdown()
        self.server.server_close()


class SlackCoreFeedTests(unittest.TestCase):
    def slack(self, core):
        self.addCleanup(core.close)
        slack = SlackDirect(core=core.address, key=KEY)
        slack.retry_min = 0.05
        slack.retry_max = 0.2
        self.addCleanup(slack.stop)
        return slack

    def test_the_watch_sends_the_connection_and_publishes_the_cores_lines(self):
        event = {'thread': '1700000000.000100', 'ts': '1700000000.000200', 'incoming': True}
        core = FakeCore([[{'live': True, 'reset': True}, '', 'not json', '[1]', event, 'hold']])
        slack = self.slack(core)
        slack.use(CONNECTION)
        self.assertTrue(wait_for(lambda: slack.status()['live']))
        self.assertTrue(wait_for(lambda: event in slack.updates(0)['events']))
        sent = core.requests[0]
        self.assertEqual(sent['path'], WATCH_PATH)
        self.assertEqual(sent['host'], core.address)
        self.assertEqual(sent['key'], KEY)
        # Only what the socket needs: never the user token.
        self.assertEqual(sent['body'], {'app': 'xapp-test', 'channel': 'D0123456789', 'team': 'T1', 'actor': 'U1'})
        self.assertEqual([e for e in slack.updates(0)['events']],
                         [{'reset': True}, {'live': True, 'reset': True}, event])

    def test_an_ended_stream_is_reported_and_reopened(self):
        core = FakeCore([[{'live': True, 'reset': True}], [{'live': True, 'reset': True}, 'hold']])
        slack = self.slack(core)
        slack.use(CONNECTION)
        self.assertTrue(wait_for(lambda: len(core.requests) == 2))
        self.assertTrue(wait_for(lambda: slack.status()['live']))
        self.assertIn({'live': False}, slack.updates(0)['events'])

    def test_a_rejected_app_token_stops_the_watch(self):
        core = FakeCore([[{'live': True, 'reset': True}, {'live': False, 'authError': True}]])
        slack = self.slack(core)
        slack.use(CONNECTION)
        self.assertTrue(wait_for(lambda: {'live': False} in slack.updates(0)['events']))
        time.sleep(0.4)
        self.assertEqual(len(core.requests), 1)
        self.assertFalse(slack.status()['live'])
        self.assertNotIn({'live': False, 'authError': True}, slack.updates(0)['events'])

    def test_a_refused_watch_is_retried_with_backoff(self):
        core = FakeCore([], status=403)
        slack = self.slack(core)
        slack.use(CONNECTION)
        self.assertTrue(wait_for(lambda: len(core.requests) >= 3))
        self.assertFalse(slack.status()['live'])

    def test_stopping_or_replacing_the_connection_hangs_up(self):
        core = FakeCore([[{'live': True, 'reset': True}, 'hold'], [{'live': True, 'reset': True}, 'hold']])
        slack = self.slack(core)
        slack.use(CONNECTION)
        self.assertTrue(wait_for(lambda: slack.status()['live']))
        slack.use({**CONNECTION, 'channel': 'D9876543210'})
        self.assertTrue(wait_for(core.hung_up.is_set))
        self.assertTrue(wait_for(lambda: len(core.requests) == 2))
        self.assertEqual(core.requests[1]['body']['channel'], 'D9876543210')
        core.hung_up.clear()
        slack.stop()
        self.assertTrue(wait_for(core.hung_up.is_set))
        time.sleep(0.3)
        self.assertEqual(len(core.requests), 2)

    def test_without_the_core_there_is_no_watch(self):
        slack = SlackDirect()
        slack.use(CONNECTION)
        self.assertEqual(slack.status(), {'ready': True, 'live': False, 'workspace': 'Test Slack'})
        self.assertIsNone(slack.process)


if __name__ == '__main__':
    unittest.main()
