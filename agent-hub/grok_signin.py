"""Grok sign-in from inside Clovy.

Runs the bundled `grokbot login`, which opens the sign-in page in the browser itself,
waits for the person to finish there, and keeps the sign-in in grokbot's own Keychain
item. Clovy never sees a token: it only watches the CLI and, when it ends signed in,
asks Nuncio to check the connection again.

A sign-in already on this Mac (grokbot's own, or the Grok Bot app's) needs none of
this: grokbot uses it on its own, so Grok connects without a step.
"""

import json
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

LIFE = 15 * 60
# grokbot's own Keychain item, and the account file the Grok Bot app leaves behind.
CLI_ITEM = 'grokbot-cli'
APP_LOGIN = Path.home() / 'Library/Application Support/Grok Bot/sand-secrets.json'
LINUX_APP_LOGIN = Path.home() / '.config/Grok Bot/sand-secrets.json'
LINUX_CLI_LOGIN = Path.home() / '.grokbot/credentials.json'
ANSI_ESCAPE = re.compile(r'\x1b\[[0-9;]*[A-Za-z]')
LINK = re.compile(r'https://[^\s\x1b<>"\')]+')
FAILED = 'Grok sign-in did not finish. Try again.'
TIMED_OUT = 'The Grok sign-in page timed out. Start again.'
NO_START = 'Grok sign-in could not start. Restart Clovy and try again.'
NO_SIGN_OUT = 'Could not sign out of Grok. Try again.'


def _spawn(argv, cwd):
    return subprocess.Popen(argv, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                            stderr=subprocess.PIPE, text=True, errors='replace')


def _run(argv, cwd):
    done = subprocess.run(argv, cwd=cwd, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                          timeout=20, check=False)
    return done.returncode, done.stdout


def _security(args):
    if sys.platform != 'darwin':
        return 44
    return subprocess.run(['security', *args], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, timeout=10, check=False).returncode


def _open(url):
    opener = 'open' if sys.platform == 'darwin' else 'xdg-open'
    subprocess.run([opener, url], check=False, timeout=10)


def _background(work):
    threading.Thread(target=work, daemon=True).start()


class GrokSignIn:
    def __init__(self, executable, *, on_change, spawn=_spawn, open_url=_open,
                 clock=time.monotonic, background=_background, life=LIFE, run=_run,
                 security=_security, app_login=APP_LOGIN):
        self.executable = str(executable)
        self.on_change = on_change
        self.spawn = spawn
        self.open_url = open_url
        self.clock = clock
        self.background = background
        self.life = life
        self.run = run
        self.security = security
        self.app_login = app_login
        self.lock = threading.Lock()
        self.turn = 0
        self.state = {'state': 'idle'}
        self.process = None
        self.link = None
        self.since = 0.0

    def _shown(self):
        state = dict(self.state)
        state['canReopen'] = state['state'] == 'pending' and self.link is not None
        return state

    @staticmethod
    def _reap(process):
        if process is None:
            return
        if process.poll() is None:
            try:
                process.terminate()
            except OSError:
                return
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            try:
                process.kill()
                process.wait(timeout=2)
            except (OSError, subprocess.TimeoutExpired):
                pass

    def _stop(self):
        """End the running login, if any. Called with the lock held."""
        process, self.process, self.link = self.process, None, None
        self.turn += 1
        if process and process.poll() is None:
            try:
                process.terminate()
            except OSError:
                pass
        return process

    def _expire(self):
        if self.state['state'] == 'pending' and self.clock() - self.since > self.life:
            process = self._stop()
            self.state = {'state': 'failed', 'detail': TIMED_OUT}
            return process
        return None

    def start(self):
        stale = None
        with self.lock:
            stale = self._expire()
            if self.state['state'] == 'pending':
                shown = self._shown()
                process = None
            else:
                prev = self._stop()
                stale = prev or stale
                try:
                    process = self.spawn([self.executable, 'login', '--json'], Path(self.executable).parent)
                except OSError:
                    self.state = {'state': 'failed', 'detail': NO_START}
                    shown = self._shown()
                    process = None
                else:
                    self.process, self.since = process, self.clock()
                    self.state = {'state': 'pending'}
                    turn = self.turn
                    shown = self._shown()
        self._reap(stale)
        if process is not None:
            self.background(lambda: self._watch(turn, process))
            return self.status()
        return shown

    def _watch(self, turn, process):
        code = 1
        try:
            # grokbot prints the page's link on stderr; keep it to open the page again.
            if process.stderr is not None:
                for line in process.stderr:
                    cleaned = ANSI_ESCAPE.sub('', line)
                    found = LINK.search(cleaned)
                    if found:
                        url = found.group(0).rstrip('.,;:]')
                        with self.lock:
                            if turn == self.turn:
                                self.link = url
            code = process.wait()
        except Exception:
            self._reap(process)
            code = 1
        finally:
            close = getattr(process.stderr, 'close', None)
            if callable(close):
                try:
                    close()
                except OSError:
                    pass
        notify = False
        with self.lock:
            if turn == self.turn:
                self.process, self.link = None, None
                self.state = {'state': 'linked'} if code == 0 else {'state': 'failed', 'detail': FAILED}
                notify = code == 0
        if notify:
            self.on_change()

    def status(self):
        with self.lock:
            stale = self._expire()
            shown = self._shown()
        self._reap(stale)
        return shown

    def reopen(self):
        with self.lock:
            stale = self._expire()
            link = self.link if self.state['state'] == 'pending' else None
            shown = self._shown()
        self._reap(stale)
        if link:
            self.open_url(link)
        return shown

    def cancel(self):
        with self.lock:
            stale = self._stop()
            self.state = {'state': 'idle'}
            shown = self._shown()
        self._reap(stale)
        return shown

    def sign_out(self):
        """Remove grokbot's own sign-in. A Grok Bot app login on this Mac is left alone,
        and grokbot keeps using it: `removed` false says so."""
        with self.lock:
            stale = self._stop()
            self.state = {'state': 'idle'}
        self._reap(stale)
        try:
            code, output = self.run([self.executable, 'logout', '--json'], Path(self.executable).parent)
            removed = json.loads(output)['removed'] if code == 0 else None
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
            removed = None
        if not isinstance(removed, bool):
            with self.lock:
                return {'state': 'failed', 'canReopen': False, 'detail': NO_SIGN_OUT}
        self.on_change()
        with self.lock:
            return {**self._shown(), 'removed': removed}

    def account(self):
        """Which login grokbot would use: its own ('cli'), the Grok Bot app's ('app') or
        none. Looks only at names: running grokbot or reading a secret can show a
        Keychain prompt, and this runs every time Settings shows Grok."""
        try:
            if sys.platform == 'darwin':
                if self.security(['find-generic-password', '-s', CLI_ITEM]) == 0:
                    return {'source': 'cli'}
                return {'source': 'app' if self.app_login.is_file() else 'none'}
            if LINUX_CLI_LOGIN.is_file():
                return {'source': 'cli'}
            if self.app_login.is_file() or LINUX_APP_LOGIN.is_file():
                return {'source': 'app'}
            return {'source': 'none'}
        except (OSError, subprocess.SubprocessError):
            return {'source': 'unknown'}

    def check(self):
        """Someone asked to check Grok again."""
        self.on_change()
        return {'ok': True}
