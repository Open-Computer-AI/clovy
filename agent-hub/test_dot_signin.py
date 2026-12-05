"""Dot sign-in: Codex OAuth, the website session, the account on this Mac and the Keychain."""

import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
from urllib.error import URLError
from urllib.parse import parse_qs

from test_dot_chatgpt import FakeChatGPT, Response, refused, token
from dot_matrix import DotError
from dot_signin import (ATTENTION, CLIENT_ID, DEVICE_PAGE, DEVICE_REDIRECT, KEYCHAIN_SERVICE, CodexOAuth, DotSignIn, Links,
                        Revoked, SignInError, Vault, login_id, read_local, website_session)

REFUSED = 'ChatGPT did not accept this sign-in. Try Sign in another way.'
DEVICE_OFF = 'Turn on device code sign-in for Codex in ChatGPT security settings, or sign in another way.'
NETWORK = 'Could not reach ChatGPT. Check the connection and try again.'


def jwt(claims):
    body = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip('=')
    return f'header.{body}.signature'


def body(call):
    return json.loads(call[3])


def form(call):
    return {key: values[0] for key, values in parse_qs(call[3].decode()).items()}


SECRETS = ('header.', 'refresh-1', 'refresh-secret', 'refresh-local', 'session-1', 'verifier-1', 'code-1')
SEEN = []


def catch(case, kind, fn, *args):
    """Expect a sign-in error; every one is also checked for tokens below."""
    with case.assertRaises(kind) as raised:
        fn(*args)
    SEEN.append(str(raised.exception))
    return raised.exception


class LoginIdTest(unittest.TestCase):
    def test_login_id_matches_the_bridge(self):
        self.assertEqual(login_id(token(account='A', user='U')), hashlib.sha256(b'A\x00U').hexdigest())
        self.assertIsNone(login_id('junk'))
        self.assertIsNone(login_id(None))


class CodexOAuthTest(unittest.TestCase):
    def test_device_flow_posts_codex_client_and_exchanges(self):
        waiting = [True]
        fake = FakeChatGPT([
            ('POST', '/api/accounts/deviceauth/usercode',
             Response({'device_auth_id': 'dev-1', 'user_code': 'ABCD-1234', 'interval': '5'})),
            ('POST', '/api/accounts/deviceauth/token',
             lambda _: refused(403, {'error': 'pending'}) if waiting[0] else
             Response({'authorization_code': 'code-1', 'code_verifier': 'verifier-1', 'code_challenge': 'c'})),
            ('POST', '/oauth/token', Response({'access_token': token(), 'refresh_token': 'refresh-1',
                                                'id_token': jwt({'email': 'a@example.com'})})),
        ])
        oauth = CodexOAuth(opener=fake)
        started = oauth.device_start()
        self.assertEqual(started, {'device_auth_id': 'dev-1', 'user_code': 'ABCD-1234', 'interval': 5})
        self.assertEqual(body(fake.calls[0]), {'client_id': CLIENT_ID})
        self.assertIsNone(oauth.device_poll('dev-1', 'ABCD-1234'))
        self.assertEqual(body(fake.calls[1]), {'device_auth_id': 'dev-1', 'user_code': 'ABCD-1234'})
        waiting[0] = False
        grant = oauth.device_poll('dev-1', 'ABCD-1234')
        self.assertEqual(grant['authorization_code'], 'code-1')
        tokens = oauth.exchange(grant)
        self.assertEqual(tokens['refresh_token'], 'refresh-1')
        sent = form(fake.calls[-1])
        self.assertEqual(sent, {'grant_type': 'authorization_code', 'code': 'code-1', 'redirect_uri': DEVICE_REDIRECT,
                                'client_id': CLIENT_ID, 'code_verifier': 'verifier-1'})
        self.assertEqual(fake.calls[-1][4]['Content-type'], 'application/x-www-form-urlencoded')

    def test_device_start_refused_says_turn_it_on(self):
        oauth = CodexOAuth(opener=FakeChatGPT([
            ('POST', '/api/accounts/deviceauth/usercode', lambda _: refused(404, {'error': 'not enabled'}))]))
        self.assertEqual(str(catch(self, SignInError, oauth.device_start)), DEVICE_OFF)

    def test_unreachable_says_check_the_connection(self):
        def down(_):
            raise URLError('offline')
        oauth = CodexOAuth(opener=FakeChatGPT([('POST', '/', down)]))
        self.assertEqual(str(catch(self, SignInError, oauth.device_start)), NETWORK)
        self.assertEqual(str(catch(self, SignInError, oauth.refresh, 'refresh-1')), NETWORK)

    def test_refresh_invalid_grant_is_revoked(self):
        oauth = CodexOAuth(opener=FakeChatGPT([
            ('POST', '/oauth/token', lambda _: refused(400, {'error': 'invalid_grant'}))]))
        catch(self, Revoked, oauth.refresh, 'refresh-1')
        oauth = CodexOAuth(opener=FakeChatGPT([
            ('POST', '/oauth/token', lambda _: refused(503, {'error': 'unavailable'}))]))
        error = catch(self, SignInError, oauth.refresh, 'refresh-1')
        self.assertNotIsInstance(error, Revoked)

    def test_refresh_sends_the_refresh_grant_and_keeps_an_unrotated_token(self):
        fake = FakeChatGPT([('POST', '/oauth/token', Response({'access_token': token(), 'id_token': 'id'}))])
        tokens = CodexOAuth(opener=fake).refresh('refresh-1')
        self.assertEqual(form(fake.calls[0]), {'grant_type': 'refresh_token', 'refresh_token': 'refresh-1',
                                               'client_id': CLIENT_ID})
        self.assertEqual(tokens['refresh_token'], 'refresh-1')


class WebsiteSessionTest(unittest.TestCase):
    def test_website_session_links_and_reads_session(self):
        access = token(expires=int(time.time()) + 10 * 86400)
        sessions = iter([Response({}), Response({'accessToken': access, 'sessionToken': 'session-1'})])
        fake = FakeChatGPT([
            ('GET', '/api/auth/session', lambda _: next(sessions)),
            ('POST', '/api/auth/link-session', Response({})),
        ])
        made = []
        result = website_session(access, opener_factory=lambda: made.append(1) or fake)
        self.assertEqual(result, {'access_token': access, 'session_token': 'session-1'})
        self.assertEqual(len(made), 1)
        self.assertEqual([call[:2] for call in fake.calls], [('GET', '/api/auth/session'),
                                                             ('POST', '/api/auth/link-session'),
                                                             ('GET', '/api/auth/session')])
        sent = body(fake.calls[1])
        self.assertEqual(sent['auth_token'], access)
        self.assertGreater(sent['expires_in'], 9 * 86400)
        headers = fake.calls[1][4]
        self.assertEqual(headers['X-i-am-a-browser'], 'true')
        self.assertEqual(headers['Origin'], 'https://chatgpt.com')
        self.assertEqual(headers['Content-type'], 'application/json')
        self.assertIn('Safari', headers['User-agent'])

    def test_website_session_refuses_another_account(self):
        sessions = iter([Response({}), Response({'accessToken': token(user='other'), 'sessionToken': 's'})])
        fake = FakeChatGPT([('GET', '/api/auth/session', lambda _: next(sessions)),
                            ('POST', '/api/auth/link-session', Response({}))])
        error = catch(self, SignInError, website_session, token(), lambda: fake)
        self.assertEqual(str(error), REFUSED)

    def test_website_session_refused_by_chatgpt(self):
        fake = FakeChatGPT([('GET', '/api/auth/session', Response({})),
                            ('POST', '/api/auth/link-session', lambda _: refused(403, {'detail': 'blocked'}))])
        self.assertEqual(str(catch(self, SignInError, website_session, token(), lambda: fake)), REFUSED)

    def test_website_session_without_a_session_token_is_refused(self):
        sessions = iter([Response({}), Response({})])
        fake = FakeChatGPT([('GET', '/api/auth/session', lambda _: next(sessions)),
                            ('POST', '/api/auth/link-session', Response({}))])
        self.assertEqual(str(catch(self, SignInError, website_session, token(), lambda: fake)), REFUSED)


class ReadLocalTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.path = Path(self.scratch.name) / 'auth.json'

    def tearDown(self):
        self.scratch.cleanup()

    def write(self, *, mode='chatgpt', client=CLIENT_ID, access=None, raw=None):
        if raw is not None:
            self.path.write_text(raw)
            return
        self.path.write_text(json.dumps({
            'auth_mode': mode, 'OPENAI_API_KEY': None,
            'tokens': {'id_token': jwt({'email': 'me@example.com'}), 'access_token': access or token(
                expires=int(time.time()) + 5 * 86400), 'refresh_token': 'refresh-local',
                'oauth_provenance': {'issuer': 'https://auth.openai.com', 'client_id': client},
                'account_id': 'account-1'},
            'last_refresh': '2026-12-01T00:00:00Z'}))

    def test_read_local_rules(self):
        access = token(account='A', user='U', expires=int(time.time()) + 5 * 86400)
        self.write(access=access)
        before = self.path.stat().st_mtime_ns
        found = read_local(self.path)
        self.assertEqual(found, {'access_token': access, 'email': 'me@example.com',
                                 'login_id': login_id(access), 'expires': json.loads(base64.urlsafe_b64decode(
                                     access.split('.')[1] + '==='))['exp']})
        self.assertNotIn('refresh_token', found)
        self.assertEqual(self.path.stat().st_mtime_ns, before)
        self.write(mode='apikey')
        self.assertIsNone(read_local(self.path))
        self.write(client='app_someone_else')
        self.assertIsNone(read_local(self.path))
        self.write(access=token(expires=int(time.time()) + 12 * 3600))
        self.assertIsNone(read_local(self.path))
        self.write(access='not-a-jwt')
        self.assertIsNone(read_local(self.path))
        self.write(raw='{not json')
        self.assertIsNone(read_local(self.path))
        self.write(raw='[]')
        self.assertIsNone(read_local(self.path))
        self.path.unlink()
        self.assertIsNone(read_local(self.path))

    def test_read_local_uses_the_clock(self):
        self.write(access=token(expires=int(time.time()) + 5 * 86400))
        self.assertIsNotNone(read_local(self.path, clock=time.time))
        self.assertIsNone(read_local(self.path, clock=lambda: time.time() + 4.5 * 86400))


class FakeSecurity:
    def __init__(self, stored=None, fail=False):
        self.calls = []
        self.stored = stored
        self.fail = fail

    def __call__(self, args, **kwargs):
        self.calls.append((args, kwargs))
        if self.fail:
            raise subprocess.CalledProcessError(1, args)
        if 'find-generic-password' in args:
            if self.stored is None:
                raise subprocess.CalledProcessError(44, args)
            return subprocess.CompletedProcess(args, 0, stdout=self.stored)
        return subprocess.CompletedProcess(args, 0, stdout=b'')


class VaultTest(unittest.TestCase):
    def test_vault_uses_stdin_and_per_account_items(self):
        run = FakeSecurity()
        tokens = {'access_token': token(), 'refresh_token': 'refresh-secret'}
        Vault(run=run).save('login-1', tokens)
        args, kwargs = run.calls[0]
        self.assertEqual(args, ['/usr/bin/security', '-i'])
        self.assertIn(f'-s {KEYCHAIN_SERVICE}', kwargs['input'])
        self.assertIn('-a login-1', kwargs['input'])
        self.assertIn('-U', kwargs['input'])
        self.assertNotIn('refresh-secret', ' '.join(args))
        encoded = kwargs['input'].split(' -w ')[1].strip()
        self.assertEqual(json.loads(base64.b64decode(encoded)), {'refresh_token': 'refresh-secret'})

        stored = {'refresh_token': 'refresh-secret'}
        run = FakeSecurity(stored=base64.b64encode(json.dumps(stored).encode()) + b'\n')
        self.assertEqual(Vault(run=run).load('login-1'), stored)
        self.assertEqual(run.calls[0][0], ['/usr/bin/security', 'find-generic-password', '-a', 'login-1',
                                           '-s', KEYCHAIN_SERVICE, '-w'])
        self.assertIsNone(Vault(run=FakeSecurity()).load('login-1'))

        error = catch(self, SignInError, Vault(run=FakeSecurity(fail=True)).save, 'login-1', tokens)
        self.assertNotIn('refresh-secret', str(error))

        run = FakeSecurity()
        Vault(run=run).clear('login-1')
        self.assertEqual(run.calls[0][0], ['/usr/bin/security', 'delete-generic-password', '-a', 'login-1',
                                           '-s', KEYCHAIN_SERVICE])
        Vault(run=FakeSecurity(fail=True)).clear('login-1')  # nothing to remove is fine

    def test_vault_line_fits_security_with_real_sized_tokens(self):
        # security -i reads 4096 bytes at a time; a longer line runs as several commands.
        run = FakeSecurity()
        big = 'header.' + 'a' * 2400 + '.signature'
        Vault(run=run).save('f' * 64, {'access_token': big, 'id_token': big,
                                       'refresh_token': 'rt_' + 'b' * 120})
        self.assertLess(len(run.calls[0][1]['input'].encode()), 4000)
        with self.assertRaises(SignInError):
            Vault(run=FakeSecurity()).save('login-1', {'refresh_token': 'r' * 5000})

    def test_vault_tells_missing_from_unreadable(self):
        self.assertIsNone(Vault(run=FakeSecurity()).load('login-1'))  # exit 44: no such item
        catch(self, SignInError, Vault(run=FakeSecurity(fail=True)).load, 'login-1')

        def slow(args, **kwargs):
            raise subprocess.TimeoutExpired(args, 8)
        catch(self, SignInError, Vault(run=slow).load, 'login-1')


class LinksTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.path = Path(self.scratch.name) / 'dot' / 'links.json'

    def tearDown(self):
        self.scratch.cleanup()

    def test_links_round_trip_and_mode(self):
        links = Links(self.path)
        links.put('login-1', 'device')
        saved = links.all()
        self.assertEqual(list(saved), ['login-1'])
        self.assertEqual(saved['login-1']['source'], 'device')
        self.assertIsInstance(saved['login-1']['linkedAt'], int)
        self.assertEqual(set(saved['login-1']), {'source', 'linkedAt'})
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(Links(self.path).get('login-1'), saved['login-1'])
        links.put('login-2', 'mac')
        links.remove('login-1')
        self.assertEqual(set(Links(self.path).all()), {'login-2'})
        self.assertIsNone(links.get('login-1'))
        with self.assertRaises(ValueError):
            links.put('login-3', 'window')

    def test_links_tolerates_missing_or_bad_file(self):
        self.assertEqual(Links(self.path).all(), {})
        self.path.parent.mkdir(parents=True)
        self.path.write_text('{not json')
        self.assertEqual(Links(self.path).all(), {})
        self.path.write_text('[]')
        self.assertEqual(Links(self.path).all(), {})
        Links(self.path).remove('nobody')


DAY = 86400
NOW = 1_800_000_000


def access_for(user='user-1', account='account-1', days=10.0, now=NOW):
    return token(user=user, account=account, expires=int(now + days * DAY))


class FakeMatrix:
    def __init__(self, logins=()):
        self.token = 'test-only'
        self.attention = {}
        self.logins = [{'id': login} for login in logins]
        self.window = False
        self.signed = []
        self.fail = None

    def provision(self, endpoint, **_):
        assert endpoint == '/whoami'
        return {'logins': [dict(login) for login in self.logins]}

    def window_open(self):
        return self.window

    def sign_in(self, access, session, still_wanted=None):
        if self.fail:
            raise self.fail
        if still_wanted is not None and not still_wanted():
            raise DotError('That ChatGPT account was removed from Clovy.')
        self.signed.append((access, session))
        found = login_id(access)
        added = all(login['id'] != found for login in self.logins)
        if added:
            self.logins.append({'id': found})
        return {'loginId': found, 'added': added}


class FakeOAuth:
    def __init__(self):
        self.calls = []
        self.polls = []
        self.tokens = None
        self.refreshed = None

    def device_start(self):
        self.calls.append('start')
        return {'device_auth_id': 'dev-1', 'user_code': 'ABCD-1234', 'interval': 5}

    def device_poll(self, device_auth_id, user_code):
        self.calls.append('poll')
        answer = self.polls.pop(0) if self.polls else None
        if isinstance(answer, Exception):
            raise answer
        return answer

    def exchange(self, grant):
        self.calls.append('exchange')
        return dict(self.tokens)

    def refresh(self, refresh_token):
        self.calls.append(('refresh', refresh_token))
        if isinstance(self.refreshed, Exception):
            raise self.refreshed
        return dict(self.refreshed)


class FakeVault:
    def __init__(self):
        self.items = {}
        self.fail = False
        self.fail_load = False
        self.events = []

    def load(self, login):
        if self.fail_load:
            raise SignInError('Could not read the ChatGPT sign-in from Keychain.')
        return dict(self.items[login]) if login in self.items else None

    def save(self, login, tokens):
        self.events.append(('save', login))
        if self.fail:
            raise SignInError('Could not save the ChatGPT sign-in in Keychain.')
        self.items[login] = dict(tokens)

    def clear(self, login):
        self.events.append(('clear', login))
        self.items.pop(login, None)


class DotSignInTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.now = [float(NOW)]
        self.matrix = FakeMatrix()
        self.oauth = FakeOAuth()
        self.vault = FakeVault()
        self.links = Links(Path(self.scratch.name) / 'links.json')
        self.found = None
        self.bridge = {}
        self.opened = []
        self.spawned = []
        self.websites = []

        def website(access):
            self.websites.append(access)
            return {'access_token': access, 'session_token': 'session-for-' + (login_id(access) or '')[:6]}

        self.signin = DotSignIn(self.matrix, oauth=self.oauth, vault=self.vault, links=self.links,
                                local=lambda: self.found, website=website, open_url=self.opened.append,
                                clock=lambda: self.now[0], sleep=lambda _: None, spawn=self.spawned.append,
                                bridge_token=self.bridge.get)

    def tearDown(self):
        self.scratch.cleanup()

    def mac(self, access):
        self.found = {'access_token': access, 'email': 'me@example.com', 'login_id': login_id(access),
                      'expires': identity_expires(access)}

    def linked_device(self, access, days_left):
        login = login_id(access)
        self.matrix.logins.append({'id': login})
        self.links.put(login, 'device')
        self.vault.items[login] = {'access_token': access, 'refresh_token': 'refresh-1'}
        self.bridge[login] = access_for(days=days_left)
        return login

    # Use ChatGPT on this Mac

    def test_local_offers_only_unlinked_accounts(self):
        self.assertEqual(self.signin.local(), {})
        access = access_for()
        self.mac(access)
        self.assertEqual(self.signin.local(), {'email': 'me@example.com', 'linked': False})
        self.matrix.logins.append({'id': login_id(access)})
        self.assertEqual(self.signin.local(), {'email': 'me@example.com', 'linked': True})

    def test_import_signs_in_and_records_mac(self):
        access = access_for()
        self.mac(access)
        result = self.signin.import_local()
        self.assertEqual(result, {'loginId': login_id(access), 'added': True})
        self.assertEqual(self.matrix.signed, [(access, 'session-for-' + login_id(access)[:6])])
        self.assertEqual(self.links.get(login_id(access))['source'], 'mac')
        self.assertEqual(self.oauth.calls, [])

    def test_import_without_a_mac_sign_in_says_so(self):
        error = catch(self, SignInError, self.signin.import_local)
        self.assertIn('Sign in with ChatGPT', str(error))
        self.assertEqual(self.matrix.signed, [])

    # Sign in with ChatGPT

    def finish_poll(self):
        self.assertEqual(len(self.spawned), 1)
        self.spawned.pop()()

    def test_device_flow_end_to_end(self):
        access = access_for()
        self.oauth.tokens = {'access_token': access, 'refresh_token': 'refresh-1', 'id_token': 'id'}
        self.oauth.polls = [None, None, {'authorization_code': 'code-1', 'code_verifier': 'verifier-1'}]
        self.assertEqual(self.signin.device_start(), {'code': 'ABCD-1234', 'url': DEVICE_PAGE})
        self.assertEqual(self.opened, [DEVICE_PAGE])
        self.assertEqual(self.signin.device_status(), {'state': 'pending', 'code': 'ABCD-1234'})
        self.finish_poll()
        self.assertEqual(self.signin.device_status(), {'state': 'linked', 'added': True})
        login = login_id(access)
        self.assertEqual(self.vault.items[login]['refresh_token'], 'refresh-1')
        self.assertEqual(self.links.get(login)['source'], 'device')
        self.assertEqual(self.matrix.signed[0][0], access)
        self.assertEqual(self.oauth.calls.count('poll'), 3)

    def test_device_saves_before_signing_in(self):
        access = access_for()
        self.oauth.tokens = {'access_token': access, 'refresh_token': 'refresh-1'}
        self.oauth.polls = [{'authorization_code': 'code-1', 'code_verifier': 'verifier-1'}]
        self.matrix.fail = DotError('The bridge could not link your Dot. Check the ChatGPT account and try again.')
        self.signin.device_start()
        self.finish_poll()
        status = self.signin.device_status()
        self.assertEqual(status, {'state': 'failed',
                                  'detail': 'The bridge could not link your Dot. Check the ChatGPT account and try again.'})
        self.assertEqual(self.vault.events, [('save', login_id(access))])
        self.assertIsNone(self.links.get(login_id(access)))

    def test_second_device_start_cancels_the_first(self):
        access = access_for()
        self.oauth.tokens = {'access_token': access, 'refresh_token': 'refresh-1'}
        self.signin.device_start()
        first = self.spawned.pop()
        self.signin.device_start()
        self.oauth.polls = [{'authorization_code': 'code-1', 'code_verifier': 'verifier-1'}]
        first()  # the earlier poll sees it was replaced and stops without polling
        self.assertEqual(self.oauth.calls.count('poll'), 0)
        self.assertEqual(self.signin.device_status()['state'], 'pending')
        self.finish_poll()
        self.assertEqual(self.signin.device_status()['state'], 'linked')
        self.assertEqual(len(self.matrix.signed), 1)

    def test_device_cancel_stops_the_poll(self):
        self.signin.device_start()
        self.assertEqual(self.signin.device_cancel(), {'state': 'idle'})
        self.spawned.pop()()
        self.assertEqual(self.oauth.calls.count('poll'), 0)
        self.assertEqual(self.signin.device_status(), {'state': 'idle'})

    def test_device_open_reopens_the_page_only_while_pending(self):
        self.assertEqual(self.signin.device_open(), {'state': 'idle'})
        self.assertEqual(self.opened, [])
        self.signin.device_start()
        self.assertEqual(self.signin.device_open(), {'state': 'pending', 'code': 'ABCD-1234'})
        self.assertEqual(self.opened, [DEVICE_PAGE, DEVICE_PAGE])

    def test_device_expires_after_fifteen_minutes(self):
        self.signin.device_start()
        self.now[0] += 901
        self.assertEqual(self.signin.device_status(), {'state': 'expired'})
        self.spawned.pop()()
        self.assertEqual(self.signin.device_status(), {'state': 'expired'})
        self.assertEqual(self.matrix.signed, [])

    def test_device_start_refused_is_raised(self):
        self.oauth.device_start = lambda: (_ for _ in ()).throw(SignInError('refused'))
        with self.assertRaises(SignInError):
            self.signin.device_start()
        self.assertEqual(self.opened, [])
        self.assertEqual(self.signin.device_status(), {'state': 'idle'})

    def test_device_failure_detail_is_shown(self):
        self.oauth.polls = [SignInError('Could not reach ChatGPT. Check the connection and try again.')]
        self.signin.device_start()
        self.finish_poll()
        self.assertEqual(self.signin.device_status(),
                         {'state': 'failed', 'detail': 'Could not reach ChatGPT. Check the connection and try again.'})

    # Staying linked

    def test_relink_device_refreshes_saves_then_signs_in(self):
        old = access_for(days=2)
        login = self.linked_device(old, days_left=2)
        fresh = access_for(days=10)
        self.oauth.refreshed = {'access_token': fresh, 'refresh_token': 'refresh-2'}
        order = []
        self.vault.save = (lambda real: lambda *a: (order.append('save'), real(*a)))(self.vault.save)
        self.matrix.sign_in = (lambda real: lambda *a, **k: (order.append('sign_in'), real(*a, **k))[1])(
            self.matrix.sign_in)
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls, [('refresh', 'refresh-1')])
        self.assertEqual(order, ['save', 'sign_in'])
        self.assertEqual(self.vault.items[login]['refresh_token'], 'refresh-2')
        self.assertEqual(self.matrix.signed[-1][0], fresh)
        self.assertNotIn(login, self.matrix.attention)

    def test_relink_skips_fresh_tokens(self):
        self.linked_device(access_for(), days_left=5)
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls, [])
        self.assertEqual(self.matrix.signed, [])

    def test_relink_when_the_bridge_signed_out(self):
        login = self.linked_device(access_for(), days_left=5)
        self.matrix.logins[-1]['state'] = {'state_event': 'BAD_CREDENTIALS'}
        self.oauth.refreshed = {'access_token': access_for(days=10), 'refresh_token': 'refresh-2'}
        self.signin.relink_due()
        self.assertEqual(len(self.matrix.signed), 1)
        self.assertEqual(login_id(self.matrix.signed[0][0]), login)

    def test_relink_ignores_accounts_it_did_not_link(self):
        self.matrix.logins.append({'id': 'window-login', 'state': {'state_event': 'BAD_CREDENTIALS'}})
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls, [])
        self.assertEqual(self.matrix.attention, {})

    def test_relink_mac_rereads_and_never_refreshes(self):
        old = access_for(days=2)
        login = login_id(old)
        self.matrix.logins.append({'id': login})
        self.links.put(login, 'mac')
        self.bridge[login] = old
        newer = access_for(days=9)
        self.mac(newer)
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed[0][0], newer)
        self.assertEqual(self.oauth.calls, [])
        self.assertEqual(self.vault.events, [])

    def test_relink_mac_without_a_newer_token_waits_then_asks(self):
        old = access_for(days=2)
        login = login_id(old)
        self.matrix.logins.append({'id': login})
        self.links.put(login, 'mac')
        self.bridge[login] = old
        self.mac(old)
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed, [])
        self.assertNotIn(login, self.matrix.attention)
        self.now[0] += 1.5 * DAY
        self.signin.relink_due()
        self.assertEqual(self.matrix.attention[login], ATTENTION)
        self.assertEqual(self.oauth.calls, [])

    def test_relink_mac_other_account_needs_sign_in(self):
        old = access_for(days=2)
        login = login_id(old)
        self.matrix.logins.append({'id': login})
        self.links.put(login, 'mac')
        self.bridge[login] = old
        self.mac(access_for(user='someone-else', days=9))
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed, [])
        self.assertEqual(self.matrix.attention[login], ATTENTION)

    def test_relink_invalid_grant_needs_sign_in(self):
        login = self.linked_device(access_for(), days_left=2)
        self.oauth.refreshed = Revoked('ChatGPT ended this sign-in. Sign in again.')
        self.signin.relink_due()
        self.assertEqual(self.matrix.attention[login], ATTENTION)
        self.now[0] += 2 * 3600
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 1)

    def test_relink_transient_failure_backs_off(self):
        login = self.linked_device(access_for(), days_left=2)
        self.oauth.refreshed = SignInError('Could not reach ChatGPT. Check the connection and try again.')
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 1)
        self.assertNotIn(login, self.matrix.attention)
        self.now[0] += 299
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 1)
        self.now[0] += 1
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 2)
        self.now[0] += 599
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 2)
        self.now[0] += 1
        self.signin.relink_due()
        self.assertEqual(len(self.oauth.calls), 3)
        for _ in range(6):
            self.now[0] += 3600
            self.signin.relink_due()
        self.assertEqual(self.signin.retry[login]['wait'], 3600)
        self.now[0] = NOW + 1.5 * DAY
        self.signin.relink_due()
        self.assertEqual(self.matrix.attention[login], ATTENTION)

    def test_relink_keychain_save_failure_still_links(self):
        login = self.linked_device(access_for(), days_left=2)
        fresh = access_for(days=10)
        self.oauth.refreshed = {'access_token': fresh, 'refresh_token': 'refresh-2'}
        self.vault.fail = True
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed[-1][0], fresh)
        self.assertNotIn(login, self.matrix.attention)
        saves = self.vault.events.count(('save', login))
        self.bridge[login] = fresh
        self.now[0] += 3600
        self.signin.relink_due()
        self.assertEqual(self.vault.events.count(('save', login)), saves + 1)
        # Due again with the rotated refresh token still only in memory: refresh with it, and ask.
        self.now[0] = NOW + 8 * DAY
        self.oauth.refreshed = {'access_token': access_for(days=10, now=self.now[0]), 'refresh_token': 'refresh-3'}
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls[-1], ('refresh', 'refresh-2'))
        self.assertEqual(self.matrix.attention[login], ATTENTION)
        self.vault.fail = False
        self.now[0] += 3600
        self.signin.relink_due()
        self.assertEqual(self.vault.items[login]['refresh_token'], 'refresh-3')
        self.assertNotIn(login, self.matrix.attention)

    def test_relink_waits_while_window_open(self):
        self.linked_device(access_for(), days_left=1)
        self.matrix.window = True
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls, [])
        self.assertEqual(self.matrix.signed, [])

    def test_relink_refuses_a_different_account(self):
        login = self.linked_device(access_for(), days_left=2)
        self.oauth.refreshed = {'access_token': access_for(user='someone-else'), 'refresh_token': 'refresh-2'}
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed, [])
        self.assertEqual(self.matrix.attention[login], ATTENTION)
        self.assertEqual(self.vault.items[login]['refresh_token'], 'refresh-1')

    def test_a_new_sign_in_clears_attention(self):
        access = access_for()
        login = login_id(access)
        self.matrix.attention[login] = ATTENTION
        self.mac(access)
        self.signin.import_local()
        self.assertNotIn(login, self.matrix.attention)

    def test_local_offers_signed_out_or_flagged_accounts_again(self):
        access = access_for()
        login = login_id(access)
        self.mac(access)
        self.matrix.logins.append({'id': login, 'state': {'state_event': 'BAD_CREDENTIALS'}})
        self.assertEqual(self.signin.local(), {'email': 'me@example.com', 'linked': False})
        self.matrix.logins[-1]['state'] = {}
        self.matrix.attention[login] = ATTENTION
        self.assertEqual(self.signin.local(), {'email': 'me@example.com', 'linked': False})
        del self.matrix.attention[login]
        self.assertEqual(self.signin.local(), {'email': 'me@example.com', 'linked': True})

    def test_relink_mac_without_auth_json_keeps_trying(self):
        old = access_for(days=2)
        login = login_id(old)
        self.matrix.logins.append({'id': login})
        self.links.put(login, 'mac')
        self.bridge[login] = old
        self.found = None
        self.signin.relink_due()
        self.assertNotIn(login, self.matrix.attention)
        self.assertNotEqual(self.signin.retry[login]['at'], float('inf'))
        self.now[0] += 3600
        self.mac(access_for(days=9))
        self.signin.relink_due()
        self.assertEqual(len(self.matrix.signed), 1)

    def test_relink_unreadable_keychain_retries(self):
        login = self.linked_device(access_for(), days_left=2)
        self.vault.fail_load = True
        self.signin.relink_due()
        self.assertNotIn(login, self.matrix.attention)
        self.assertNotEqual(self.signin.retry[login]['at'], float('inf'))
        self.vault.fail_load = False
        self.oauth.refreshed = {'access_token': access_for(days=10), 'refresh_token': 'refresh-2'}
        self.now[0] += 300
        self.signin.relink_due()
        self.assertEqual(len(self.matrix.signed), 1)

    def test_removing_during_a_relink_does_not_bring_it_back(self):
        login = self.linked_device(access_for(), days_left=2)
        fresh = access_for(days=10)

        def refresh(refresh_token):
            self.signin.forget(login)  # removed in Settings while the refresh is in flight
            return {'access_token': fresh, 'refresh_token': 'refresh-2'}

        self.oauth.refresh = refresh
        self.signin.relink_due()
        self.assertEqual(self.matrix.signed, [])
        self.assertIsNone(self.links.get(login))
        self.assertNotIn(login, self.vault.items)
        # Signing in to it again on purpose works.
        self.mac(fresh)
        self.signin.import_local()
        self.assertEqual(self.links.get(login)['source'], 'mac')

    def test_window_closed_ends_the_hold(self):
        self.matrix.ended = 0
        self.matrix.end_window = lambda: setattr(self.matrix, 'ended', self.matrix.ended + 1)
        self.assertEqual(self.signin.window_closed(), {'ok': True})
        self.assertEqual(self.matrix.ended, 1)

    def test_forget_clears_link_and_keychain(self):
        login = self.linked_device(access_for(), days_left=2)
        self.signin.forget(login)
        self.assertIsNone(self.links.get(login))
        self.assertNotIn(login, self.vault.items)
        self.signin.relink_due()
        self.assertEqual(self.oauth.calls, [])

    def test_run_checks_at_start_then_hourly(self):
        import threading
        stop = threading.Event()
        waits = []
        passes = []
        self.signin.relink_due = lambda: passes.append(1)

        def wait(seconds):
            waits.append(seconds)
            if len(waits) == 2:
                stop.set()
            return stop.is_set()

        stop.wait = wait
        self.signin.run(stop)
        self.assertEqual(len(passes), 2)
        self.assertEqual(waits, [3600, 3600])


def identity_expires(access):
    from dot_chatgpt import identity
    return identity(access)['expires']


class ZzNoTokenInErrorsTest(unittest.TestCase):
    """Runs last (unittest sorts classes by name) over every error the tests above saw."""

    def test_no_token_in_error_text(self):
        for text in SEEN:
            for secret in SECRETS:
                self.assertNotIn(secret, text)


if __name__ == '__main__':
    unittest.main()
