import threading
import unittest
from pathlib import Path

from grok_signin import GrokSignIn

URL = 'https://cursor.com/loginDeepControl?challenge=abc&uuid=123&mode=login'


class FakeProcess:
    """A `grokbot login` that prints its link, then waits until the test lets it end."""

    def __init__(self, lines=(f'Opening your browser. If it does not open, use this link to sign in:\n',
                              '\n', f'  {URL}\n', '\n'), code=0):
        self.stderr = iter(lines)
        self.code = code
        self.ended = threading.Event()
        self.terminated = False
        self.returncode = None

    def wait(self, timeout=None):
        self.ended.wait(timeout)
        self.returncode = self.code
        return self.code

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated = True
        self.code = -15
        self.ended.set()

    def finish(self, code=0):
        self.code = code
        self.ended.set()


class GrokSignInTest(unittest.TestCase):
    def setUp(self):
        self.processes = []
        self.spawned = []
        self.opened = []
        self.signed_in = 0
        self.work = []
        self.now = 1000.0

        def spawn(argv, cwd):
            self.spawned.append((argv, cwd))
            process = FakeProcess()
            self.processes.append(process)
            return process

        def on_change():
            self.signed_in += 1

        self.logouts = []
        self.logout_answer = (0, '{"removed": true}')

        def run(argv, cwd):
            self.logouts.append((argv, cwd))
            return self.logout_answer

        self.signin = GrokSignIn('/runtime/grokbot/node_modules/.bin/grokbot', on_change=on_change,
                                 spawn=spawn, open_url=self.opened.append, clock=lambda: self.now,
                                 background=self.work.append, run=run)

    def read_link(self):
        """Run the reader the sign-in started, up to the point the CLI is still waiting."""
        reader = self.work.pop(0)
        thread = threading.Thread(target=reader, daemon=True)
        thread.start()
        return thread

    def test_start_runs_grokbot_login_which_opens_the_browser_itself(self):
        state = self.signin.start()
        self.assertEqual(state, {'state': 'pending', 'canReopen': False})
        argv, cwd = self.spawned[0]
        self.assertEqual(argv, ['/runtime/grokbot/node_modules/.bin/grokbot', 'login', '--json'])
        self.assertEqual(cwd, Path('/runtime/grokbot/node_modules/.bin'))
        self.assertEqual(self.opened, [], 'grokbot opens the page itself; Clovy does not open it twice')

    def test_finishing_the_sign_in_reconnects_grok(self):
        self.signin.start()
        thread = self.read_link()
        self.processes[0].finish(0)
        thread.join(2)
        self.assertEqual(self.signin.status(), {'state': 'linked', 'canReopen': False})
        self.assertEqual(self.signed_in, 1)

    def test_a_failed_sign_in_says_so_without_the_link(self):
        self.signin.start()
        thread = self.read_link()
        self.processes[0].finish(1)
        thread.join(2)
        state = self.signin.status()
        self.assertEqual(state['state'], 'failed')
        self.assertEqual(state['detail'], 'Grok sign-in did not finish. Try again.')
        self.assertNotIn('cursor.com', str(state))
        self.assertEqual(self.signed_in, 0)

    def test_open_again_uses_the_link_grokbot_printed_only_while_waiting(self):
        self.signin.start()
        self.assertEqual(self.signin.reopen(), {'state': 'pending', 'canReopen': False})
        self.assertEqual(self.opened, [])
        thread = self.read_link()
        for _ in range(200):
            if self.signin.status()['canReopen']:
                break
            threading.Event().wait(0.01)
        self.assertEqual(self.signin.reopen(), {'state': 'pending', 'canReopen': True})
        self.assertEqual(self.opened, [URL])
        self.assertNotIn('cursor.com', str(self.signin.status()))
        self.processes[0].finish(0)
        thread.join(2)
        self.signin.reopen()
        self.assertEqual(self.opened, [URL])

    def test_start_while_waiting_does_not_run_a_second_login(self):
        self.signin.start()
        self.signin.start()
        self.assertEqual(len(self.spawned), 1)

    def test_cancel_stops_the_login_and_its_late_end_changes_nothing(self):
        self.signin.start()
        thread = self.read_link()
        self.assertEqual(self.signin.cancel(), {'state': 'idle', 'canReopen': False})
        self.assertTrue(self.processes[0].terminated)
        thread.join(2)
        self.assertEqual(self.signin.status(), {'state': 'idle', 'canReopen': False})
        self.assertEqual(self.signed_in, 0)

    def test_a_new_start_after_cancel_is_not_ended_by_the_old_one(self):
        self.signin.start()
        old = self.read_link()
        self.signin.cancel()
        self.signin.start()
        old.join(2)
        self.assertEqual(self.signin.status()['state'], 'pending')
        self.assertEqual(len(self.spawned), 2)

    def test_a_sign_in_left_open_too_long_ends(self):
        self.signin.start()
        self.now += 15 * 60 + 1
        state = self.signin.status()
        self.assertEqual(state, {'state': 'failed', 'canReopen': False,
                                 'detail': 'The Grok sign-in page timed out. Start again.'})
        self.assertTrue(self.processes[0].terminated)

    def test_sign_out_runs_grokbot_logout_and_checks_grok_again(self):
        self.assertEqual(self.signin.sign_out(), {'state': 'idle', 'canReopen': False, 'removed': True})
        self.assertEqual(self.logouts, [(['/runtime/grokbot/node_modules/.bin/grokbot', 'logout', '--json'],
                                         Path('/runtime/grokbot/node_modules/.bin'))])
        self.assertEqual(self.signed_in, 1)

    def test_sign_out_says_when_grok_uses_the_grok_bot_apps_sign_in(self):
        self.logout_answer = (0, '{"removed": false}')
        self.assertEqual(self.signin.sign_out(), {'state': 'idle', 'canReopen': False, 'removed': False})

    def test_sign_out_stops_a_waiting_sign_in_first(self):
        self.signin.start()
        self.signin.sign_out()
        self.assertTrue(self.processes[0].terminated)
        self.assertEqual(self.signin.status()['state'], 'idle')

    def test_a_failed_sign_out_says_so(self):
        for answer in ((1, ''), (0, 'not json'), OSError('gone')):
            self.logout_answer = answer
            if isinstance(answer, OSError):
                def run(argv, cwd):
                    raise answer
                self.signin.run = run
            self.assertEqual(self.signin.sign_out(), {'state': 'failed', 'canReopen': False,
                                                      'detail': 'Could not sign out of Grok. Try again.'})
        self.assertEqual(self.signed_in, 0)

    def test_account_looks_only_at_names_never_reading_a_secret(self):
        """No grokbot run and no `security -w`: either can show a Keychain prompt."""
        asked = []
        for has_item, has_app, source in ((True, True, 'cli'), (False, True, 'app'), (False, False, 'none')):
            signin = GrokSignIn('/g/grokbot', on_change=lambda: None, spawn=None, open_url=None,
                                background=None, run=lambda *a: self.fail('ran grokbot'),
                                security=lambda args, has=has_item: asked.append(args) or (0 if has else 44),
                                app_login=type('P', (), {'is_file': lambda self, a=has_app: a})())
            self.assertEqual(signin.account(), {'source': source})
        self.assertEqual(asked[0], ['find-generic-password', '-s', 'grokbot-cli'])
        self.assertTrue(all('-w' not in args and '-g' not in args for args in asked))

    def test_check_asks_grok_again(self):
        self.assertEqual(self.signin.check(), {'ok': True})
        self.assertEqual(self.signed_in, 1)

    def test_a_missing_cli_fails_plainly(self):
        def spawn(argv, cwd):
            raise FileNotFoundError(argv[0])

        signin = GrokSignIn('/missing/grokbot', on_change=lambda: None, spawn=spawn,
                            open_url=self.opened.append, background=self.work.append)
        self.assertEqual(signin.start(), {'state': 'failed', 'canReopen': False,
                                          'detail': 'Grok sign-in could not start. Restart Clovy and try again.'})


if __name__ == '__main__':
    unittest.main()
