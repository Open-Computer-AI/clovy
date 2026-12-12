"""Tests for the unified bridge core, persistent Node worker, SSE EventBus, and bug regressions."""

import io
import json
from pathlib import Path
import shutil
import struct
import tempfile
import threading
import time
import unittest
from unittest.mock import MagicMock, patch

from bridge_core import BridgeHub, EventBus, HttpPool, HttpPoolError, NodeBridgeError, NodeBridgeWorker
from dot_characters import read_catalog
from inbox_server import Handler, Inbox
from local_files import open_private_file
from messages_mac import attributed_text


class _FakeResponse:
    def __init__(self, status=200, headers=None, body=b'{"ok":true}', will_close=False):
        self.status = status
        self._headers = headers or [('Content-Type', 'application/json')]
        self._stream = io.BytesIO(body)
        self.will_close = will_close

    def getheaders(self):
        return list(self._headers)

    def read(self, n=-1):
        return self._stream.read(n)


class _FakeConn:
    def __init__(self, responses):
        self._responses = list(responses)
        self.sock = MagicMock()
        self.timeout = 15.0
        self.closed = False
        self.calls = 0

    def request(self, method, target, body=None, headers=None):
        self.calls += 1
        self._last = (method, target, body, headers)

    def getresponse(self):
        return self._responses.pop(0)

    def close(self):
        self.closed = True
        self.sock = None


def _inprocess_get(inbox, path):
    """Invoke Inbox Handler.route() in-process without opening a TCP socket."""
    out = io.BytesIO()
    handler = object.__new__(Handler)
    handler.command = 'GET'
    handler.path = path
    handler.request_version = 'HTTP/1.1'
    handler.headers = {
        'Host': inbox.origin.removeprefix('http://'),
        'Cookie': f'inbox_session={inbox.session}',
    }
    handler.rfile = io.BytesIO()
    handler.wfile = out
    handler.server = type('S', (), {'inbox': inbox})()
    handler.send_response = lambda code, msg=None: out.write(f'HTTP/1.1 {code}\r\n'.encode())
    handler.send_header = lambda k, v: out.write(f'{k}: {v}\r\n'.encode())
    handler.end_headers = lambda: out.write(b'\r\n')
    handler.route()
    return out.getvalue()


def _inprocess_post(inbox, path, body):
    """Invoke Inbox Handler.route() for a JSON POST in-process."""
    from email.message import Message
    raw = json.dumps(body).encode()
    out = io.BytesIO()
    handler = object.__new__(Handler)
    handler.command = 'POST'
    handler.path = path
    handler.request_version = 'HTTP/1.1'
    hdrs = Message()
    hdrs['Host'] = inbox.origin.removeprefix('http://')
    hdrs['Origin'] = inbox.origin
    hdrs['Cookie'] = f'inbox_session={inbox.session}'
    hdrs['Content-Type'] = 'application/json'
    hdrs['Content-Length'] = str(len(raw))
    handler.headers = hdrs
    handler.rfile = io.BytesIO(raw)
    handler.wfile = out
    handler.server = type('S', (), {'inbox': inbox})()
    handler.send_response = lambda code, msg=None: out.write(f'HTTP/1.1 {code}\r\n'.encode())
    handler.send_header = lambda k, v: out.write(f'{k}: {v}\r\n'.encode())
    handler.end_headers = lambda: out.write(b'\r\n')
    handler.route()
    return out.getvalue()


def _dropping_server(idle):
    """A local HTTP/1.1 server that closes keep-alive connections after `idle` seconds."""
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    seen = []

    class Handler_(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        timeout = idle

        def do_POST(self):
            seen.append(self.rfile.read(int(self.headers.get('Content-Length', 0))))
            self.send_response(200)
            self.send_header('Content-Length', '2')
            self.end_headers()
            self.wfile.write(b'ok')

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler_)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, seen


class BridgeCoreTest(unittest.TestCase):
    def test_http_pool_sends_after_the_server_drops_an_idle_connection(self):
        server, seen = _dropping_server(0.3)
        pool = HttpPool()
        url = f'http://127.0.0.1:{server.server_address[1]}/send'
        try:
            self.assertEqual(pool.request(url, method='POST', body=b'one', timeout=5)[0], 200)
            time.sleep(0.8)
            self.assertEqual(pool.request(url, method='POST', body=b'two', timeout=5)[0], 200)
            self.assertEqual(seen, [b'one', b'two'])
        finally:
            pool.close()
            server.shutdown()
            server.server_close()

    def test_http_pool_opens_a_fresh_connection_for_a_send_after_a_long_idle(self):
        server, seen = _dropping_server(30)
        pool = HttpPool()
        pool.send_idle_max = 0.2
        url = f'http://127.0.0.1:{server.server_address[1]}/send'
        try:
            pool.request(url, method='POST', body=b'one', timeout=5)
            time.sleep(0.4)
            pool.request(url, method='POST', body=b'two', timeout=5)
            self.assertEqual(pool.stats()['reused'], 0)
            pool.request(url, method='POST', body=b'three', timeout=5)
            self.assertEqual(pool.stats()['reused'], 1)
            self.assertEqual(seen, [b'one', b'two', b'three'])
        finally:
            pool.close()
            server.shutdown()
            server.server_close()
    def test_http_pool_reuses_keepalive_and_enforces_caps(self):
        pool = HttpPool()
        fake = _FakeConn([
            _FakeResponse(200, body=b'{"n":1}'),
            _FakeResponse(200, body=b'{"n":2}'),
            _FakeResponse(302, headers=[('Location', 'https://other.example/')], body=b'moved'),
            _FakeResponse(200, body=b'x' * 512),
        ])
        created = []
        orig_acquire = pool._acquire

        def patched_acquire(scheme, host, port, timeout, **_):
            # Reuse pooled socket if present, otherwise return our fake once.
            with pool._lock:
                bucket = pool._pools.get((scheme, host, port))
                if bucket:
                    conn, _ = bucket.pop()
                    return conn, True
            created.append((scheme, host, port))
            return fake, False

        pool._acquire = patched_acquire
        try:
            s1, _, d1 = pool.request('https://api.example.com/a', timeout=5)
            s2, _, d2 = pool.request('https://api.example.com/b', timeout=5)
            self.assertEqual((s1, s2), (200, 200))
            self.assertEqual(json.loads(d1)['n'], 1)
            self.assertEqual(json.loads(d2)['n'], 2)
            self.assertEqual(len(created), 1)
            self.assertEqual(pool.stats()['reused'], 1)

            # Never follows redirects automatically.
            s3, headers, _ = pool.request('https://api.example.com/redir', timeout=5)
            self.assertEqual(s3, 302)
            self.assertEqual(headers['location'], 'https://other.example/')
            self.assertEqual(pool.stats()['reused'], 2)

            # Enforces max_bytes cap and closes connection on error.
            with self.assertRaises(HttpPoolError):
                pool.request('https://api.example.com/big', timeout=5, max_bytes=128)
            self.assertTrue(fake.closed)
        finally:
            pool._acquire = orig_acquire
            pool.close()

    def test_event_bus_delivers_realtime_and_resyncs_on_overflow(self):
        bus = EventBus(history_limit=4)
        received = []

        def waiter():
            seq, events, closed = bus.wait_since(0, timeout=5.0)
            received.append((seq, events, closed))

        t = threading.Thread(target=waiter, daemon=True)
        t.start()
        time.sleep(0.05)
        seq = bus.publish('messages', {'agent': 'dot'})
        t.join(timeout=2.0)
        self.assertEqual(len(received), 1)
        self.assertEqual(received[0][0], seq)
        self.assertFalse(received[0][2])
        self.assertEqual(received[0][1][0]['topic'], 'messages')

        for i in range(10):
            bus.publish('status', {'i': i})
        latest, events, closed = bus.wait_since(1, timeout=0.5)
        self.assertFalse(closed)
        self.assertEqual(latest, bus.sequence)
        self.assertEqual(events[0]['topic'], 'resync')
        bus.close()

    def test_node_bridge_worker_warm_rpc_multiplexing(self):
        node = shutil.which('node')
        if not node:
            self.skipTest('Node.js not available')
        worker = NodeBridgeWorker(node, Path(__file__).with_name('bridge_worker.mjs'))
        try:
            first = worker.call('ping', {}, timeout=10)
            self.assertTrue(first['ok'])
            pid = first['pid']

            # 20 back-to-back calls reuse the exact same warm Node process rapidly.
            started = time.monotonic()
            for _ in range(20):
                res = worker.call('ping', {}, timeout=5)
                self.assertEqual(res['pid'], pid)
            elapsed_ms = (time.monotonic() - started) * 1000.0
            self.assertLess(elapsed_ms, 2000.0)

            with self.assertRaises(NodeBridgeError) as ctx:
                worker.call('nonexistent.method', {}, timeout=5)
            self.assertEqual(ctx.exception.code, 'method_not_found')

            stats = worker.stats()
            self.assertTrue(stats['running'])
            self.assertEqual(stats['starts'], 1)
            self.assertEqual(stats['calls'], 22)
        finally:
            worker.stop()
            self.assertFalse(worker.stats()['running'])

    def test_unified_bridge_endpoints_and_sse_stream(self):
        inbox = Inbox('http://127.0.0.1:4391', None, None)
        try:
            raw_health = _inprocess_get(inbox, '/api/health')
            health = json.loads(raw_health.split(b'\r\n\r\n', 1)[1])
            self.assertTrue(health['unifiedBridge'])
            self.assertIsInstance(health['eventSeq'], int)

            raw_bridges = _inprocess_get(inbox, '/api/bridges')
            snapshot = json.loads(raw_bridges.split(b'\r\n\r\n', 1)[1])
            self.assertTrue(snapshot['unified'])
            self.assertIn('httpPool', snapshot)
            self.assertIn('eventBus', snapshot)

            # Verify SSE stream emits connected + live status update + exits cleanly on hub close.
            sse_out = []

            def run_sse():
                sse_out.append(_inprocess_get(inbox, '/api/events'))

            t = threading.Thread(target=run_sse, daemon=True)
            t.start()
            time.sleep(0.05)
            inbox.forget_status()
            time.sleep(0.05)
            inbox.hub.events.close()
            t.join(timeout=3.0)
            payload = sse_out[0].decode('utf-8', errors='replace')
            self.assertIn('text/event-stream', payload)
            self.assertIn('event: connected', payload)
            self.assertIn('event: update', payload)
            self.assertIn('"topic": "status"', payload)
        finally:
            inbox.hub.stop_all()

    def test_regression_streamtyped_large_lengths(self):
        # 260-byte UTF-8 message uses 0x81 + uint16 LE (macOS Foundation NSArchiver format).
        text_260 = 'Hello Clovy! ' * 20
        raw_260 = text_260.encode('utf-8')
        blob_260 = b'streamtyped\x00NSString\x01+\x81' + struct.pack('<H', len(raw_260)) + raw_260 + b'\x86\x84'
        self.assertEqual(attributed_text(blob_260), text_260)

        # 70,000-byte UTF-8 message uses 0x82 + uint32 LE.
        text_70k = 'A' * 70000
        raw_70k = text_70k.encode('utf-8')
        blob_70k = b'streamtyped\x00NSString\x01+\x82' + struct.pack('<I', len(raw_70k)) + raw_70k + b'\x86\x84'
        self.assertEqual(attributed_text(blob_70k), text_70k)

    def test_regression_local_files_blocks_long_double_extension_bypass(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            opener = MagicMock()
            opener.return_value = MagicMock(returncode=0)
            evil_name = ('report-' + 'a' * 160) + '.pdf.command'
            result = open_private_file(base, 'slot1', evil_name, b'#!/bin/sh\necho hi\n', opener=opener)
            # Must NOT execute .command — must reveal in Finder (-R) and preserve .command suffix!
            self.assertFalse(result['opened'])
            self.assertTrue(result['name'].endswith('.command'))
            open_calls = [c.args[0] for c in opener.call_args_list if c.args and c.args[0][0] == 'open']
            self.assertTrue(any('-R' in cmd for cmd in open_calls))

    def test_regression_asar_rejects_negative_size_and_offset(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / 'bad.asar'
            header = json.dumps({'files': {'evil.png': {'offset': '-5', 'size': 10}}}).encode()
            header_padded = header + b'\x00' * ((4 - len(header) % 4) % 4)
            payload = struct.pack('<IIII', 4, len(header_padded) + 8, len(header_padded) + 4, len(header)) + header_padded
            archive.write_bytes(payload)
            with self.assertRaises(ValueError):
                read_catalog(archive)

    def test_wajo_fo_unlimited_multi_account(self):
        import io
        from urllib.parse import urlsplit
        import wajo_fo

        class MemoryKeychain:
            def __init__(self):
                self.data = None

            def load(self):
                return dict(self.data) if self.data else None

            def save(self, value):
                self.data = dict(value)

            def clear(self):
                self.data = None

        class Reply(io.BytesIO):
            def __init__(self, payload):
                super().__init__(json.dumps(payload).encode())

        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            slots = {}

            def make_store(slot='primary', data_dir=None):
                return slots.setdefault(slot, MemoryKeychain())

            def fake_open(method, url, *, headers, data=None, timeout=30):
                path = urlsplit(url).path
                auth = headers.get('Authorization', '')
                body = json.loads(data) if data else {}
                if path == '/auth/native-redeem':
                    if body.get('code') == 'code-alice':
                        return Reply({
                            'wajo_token': 'tok-alice', 'refresh_token': 'ref-a',
                            'user_id': 'user-alice', 'session_expires_at': '2099-01-01T00:00:00Z',
                        })
                    if body.get('code') == 'code-bob':
                        return Reply({
                            'wajo_token': 'tok-bob', 'refresh_token': 'ref-b',
                            'user_id': 'user-bob', 'session_expires_at': '2099-01-01T00:00:00Z',
                        })
                if path == '/v1/users/me':
                    return Reply({'name': 'Alice' if 'tok-alice' in auth else 'Bob'})
                if path == '/v1/sessions:recent':
                    if 'tok-alice' in auth:
                        return Reply({'sessions': [{'sessionId': '11111111-1111-1111-1111-111111111111', 'title': 'Alice chat', 'isPinned': True}]})
                    return Reply({'sessions': [{'sessionId': '22222222-2222-2222-2222-222222222222', 'title': 'Bob chat', 'isPinned': False}]})
                if path == '/v1/sessions':
                    if 'tok-alice' in auth:
                        return Reply({'sessions': [{'sessionId': '11111111-1111-1111-1111-111111111111', 'title': 'Alice chat', 'isPinned': True}]})
                    return Reply({'sessions': [{'sessionId': '22222222-2222-2222-2222-222222222222', 'title': 'Bob chat', 'isPinned': False}]})
                if path.endswith('/events'):
                    who = 'tok-alice' if 'tok-alice' in auth else 'tok-bob'
                    return Reply({'events': [{'id': 'e1', 'author': 'assistant', 'text': f'From {who}', 'createdAt': '2026-12-10T00:00:00Z'}]})
                return Reply({})

            with patch.object(wajo_fo, 'Keychain', side_effect=make_store):
                fo = wajo_fo.WajoFo(data=data_dir, vault=make_store('primary'), opener=fake_open)
                fo.begin_login()
                r1 = fo.finish_login('wajo://auth?code=code-alice')
                self.assertFalse(r1['added'])

                fo.begin_login()
                r2 = fo.finish_login('wajo://auth?code=code-bob')
                self.assertTrue(r2['added'])

                # Metadata persisted without leaking tokens!
                meta_file = data_dir / 'accounts.json'
                self.assertTrue(meta_file.exists())
                raw_meta = meta_file.read_text()
                self.assertNotIn('tok-alice', raw_meta)
                self.assertNotIn('tok-bob', raw_meta)

                st, _statuses = fo.state()
                self.assertTrue(st['signedIn'])
                self.assertEqual(len(st['accounts']), 2)
                self.assertEqual({a['account'] for a in st['accounts']}, {'Account 1', 'Account 2'})
                self.assertEqual(len(st['chats']), 2)

                # History routes to the exact owning account.
                alice_msgs = fo.history('11111111-1111-1111-1111-111111111111')
                bob_msgs = fo.history('22222222-2222-2222-2222-222222222222')
                self.assertEqual(alice_msgs[0]['text'], 'From tok-alice')
                self.assertEqual(bob_msgs[0]['text'], 'From tok-bob')

                # Removing Account 2 leaves Account 1 untouched.
                bob_acct = next(a for a in st['accounts'] if a['id'] != 'primary')
                self.assertTrue(fo.remove_account(bob_acct['id']))
                st_after, _ = fo.state()
                self.assertEqual(len(st_after['accounts']), 1)
                self.assertEqual(st_after['accounts'][0]['id'], 'primary')

    def test_grok_nuncio_unlimited_multi_account(self):
        import grok_nuncio

        with tempfile.TemporaryDirectory() as tmp:
            extra_acct_id = 'acct-a1b2c3d4e5f6'
            accounts_file = Path(tmp) / 'accounts.json'
            accounts_file.write_text(json.dumps([{'id': extra_acct_id, 'label': 'Account 2'}]))

            mock_worker = MagicMock()

            def fake_call(method, params, timeout=20.0):
                if method == 'grok.listAgents':
                    acct = params.get('accountId') or ''
                    if acct == extra_acct_id:
                        return {'agents': [{'kind': 'agent', 'agentId': 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa', 'name': 'Grok Work'}]}
                    return {'agents': [{'kind': 'agent', 'agentId': 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb', 'name': 'Grok Main'}]}
                if method == 'grok.send':
                    return {'ok': True, 'sentAccount': params.get('accountId')}
                if method == 'grok.accountSignOut':
                    return {'removed': True}
                return {}

            mock_worker.available.return_value = True
            mock_worker.call.side_effect = fake_call

            n = grok_nuncio.Nuncio(
                executable='/fake/nuncio',
                selector='Grok Main',
                cache_path=Path(tmp) / 'cache.json',
                worker=mock_worker,
                accounts_path=accounts_file,
            )
            with patch.object(
                n, 'call',
                return_value={'agents': [{'kind': 'agent', 'agentId': 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb', 'name': 'Grok Main'}]},
            ):
                n.probe()
                summary = n.accounts_summary()
                self.assertEqual(len(summary), 2)
                self.assertEqual(summary[0]['id'], 'default')
                self.assertEqual(summary[1]['id'], extra_acct_id)
                self.assertEqual(summary[1]['botsCount'], 1)

                # Bot from extra account routes sends with accountId through the unified worker!
                extra_bot_id = 'grok-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'
                self.assertEqual(n.bot_accounts['aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'], extra_acct_id)
                n.run('send', 'Hello second Grok', route=extra_bot_id)
                send_calls = [c for c in mock_worker.call.call_args_list if c.args[0] == 'grok.send']
                self.assertEqual(len(send_calls), 1)
                self.assertEqual(send_calls[0].args[1]['accountId'], extra_acct_id)

                # Removing extra account leaves primary intact.
                self.assertTrue(n.remove_account(extra_acct_id))
                self.assertEqual([a['id'] for a in n.accounts_summary()], ['default'])

    def test_microphone_access_and_unified_transcribe_router(self):
        import base64
        import inbox_server

        opened = []
        inbox = Inbox('http://127.0.0.1:4391', None, None)
        inbox.open_url = lambda url: opened.append(url)
        inbox.dot = MagicMock()
        inbox.dot.transcribe.return_value = {'text': 'Hello from ChatGPT Whisper', 'provider': 'chatgpt'}
        inbox.nuncio = MagicMock()
        inbox.nuncio.transcribe.return_value = {'text': 'Hello from Grok Transcribe', 'provider': 'grok'}

        try:
            # 1. Microphone settings opener calls Privacy_Microphone URL on macOS.
            with patch.object(inbox_server.sys, 'platform', 'darwin'):
                raw = _inprocess_post(inbox, '/api/system/microphone-access', {})
                self.assertIn(b'200', raw.split(b'\r\n', 1)[0])
                self.assertEqual(opened, ['x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'])

            # 2. Grok route prefers Grok transcribe; Dot / Fo / Instinct / Boardy prefer ChatGPT Whisper.
            wav_b64 = base64.b64encode(b'RIFFxxxxWAVEfmt ').decode()
            pcm_b64 = base64.b64encode(b'\x00\x00' * 100).decode()

            r_grok = inbox.transcribe({'agent': 'grok', 'wavBase64': wav_b64, 'pcmBase64': pcm_b64})
            self.assertEqual(r_grok, {'text': 'Hello from Grok Transcribe', 'provider': 'grok'})

            r_dot = inbox.transcribe({'agent': 'dot', 'wavBase64': wav_b64, 'pcmBase64': pcm_b64})
            self.assertEqual(r_dot, {'text': 'Hello from ChatGPT Whisper', 'provider': 'chatgpt'})

            r_fo = inbox.transcribe({'agent': 'fo', 'wavBase64': wav_b64, 'pcmBase64': pcm_b64})
            self.assertEqual(r_fo, {'text': 'Hello from ChatGPT Whisper', 'provider': 'chatgpt'})

            # 3. Fallback: if ChatGPT fails on Boardy, automatically falls back to Grok!
            inbox.dot.transcribe.side_effect = inbox_server.DotError('Dot signed out')
            r_boardy = inbox.transcribe({'agent': 'boardy', 'wavBase64': wav_b64, 'pcmBase64': pcm_b64})
            self.assertEqual(r_boardy, {'text': 'Hello from Grok Transcribe', 'provider': 'grok'})
        finally:
            inbox.hub.stop_all()


if __name__ == '__main__':
    unittest.main()
