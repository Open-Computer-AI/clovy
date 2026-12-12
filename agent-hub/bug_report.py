"""Build a pre-filled GitHub new-issue link for "Report a bug" in Clovy.

Nothing is filed here: Agent Hub opens the link in the browser and the
reporter presses Create on GitHub. The repository is fixed, reports carry no
account names or chat text, and log lines are scrubbed of anything secret.
"""
from __future__ import annotations

import platform
import re
import sys
from pathlib import Path
from urllib.parse import urlencode

REPO = 'Open-Computer-AI/clovy'
MAX_URL = 7500
TITLE_MAX = 80
ERROR_LINES = 20
KEEP_ERRORS = 5
LOG_TAIL_BYTES = 256 * 1024

_SOURCE_FILE = re.compile(r'^[\w./~ -]+\.(py|mjs|js|ts|tsx|rs)$')
_SECRETS = [
    (re.compile(r'(?i)\b(bearer)\s+\S+'), r'\1 [removed]'),
    # The word after these is always the secret.
    (re.compile(r'(?i)\b(basic|digest|negotiate|password|passwd|secret|api[-_]?key)\s+(?!\[removed\])\S+'),
     r'\1 [removed]'),
    # "token" is also an ordinary word (Token refresh failed): only a value
    # with a digit or underscore is taken as the secret.
    (re.compile(r'(?i)\b(token)\s+(?=[^\s\d_]{0,200}[\d_])\S+'), r'\1 [removed]'),
    (re.compile(r'\b(?:AKIA|ASIA)[A-Z0-9]{12,}\b'), '[removed]'),
    (re.compile(r'\bgh[pousr]_[A-Za-z0-9]{16,}'), '[removed]'),
    (re.compile(r'\+\d{7,15}\b'), '[removed]'),
    (re.compile(r'\(\d{3}\)\s?\d{3}-\d{4}\b|\b\d{3}-\d{3}-\d{4}\b'), '[removed]'),
    (re.compile(r'(https?://)[^/\s@]+@'), r'\1[removed]@'),
    (re.compile(r'(https?://[^\s?#]+)\?\S+'), r'\1?[removed]'),
    (re.compile(r'\bsk-[A-Za-z0-9_-]{16,}'), '[removed]'),
    (re.compile(r'\bxox[a-z]-[A-Za-z0-9-]+'), '[removed]'),
    (re.compile(r'\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)?'), '[removed]'),
    (re.compile(r'[\w.+-]+@[\w-]+\.[\w.-]+'), '[removed]'),
    (re.compile(r'\b[A-Fa-f0-9]{32,}\b'), '[removed]'),
    (re.compile(r'[A-Za-z0-9+/_-]{40,}={0,2}'), '[removed]'),
]
_KEY = re.compile(r'(?<![\w-])([\w-]{1,60})\s{0,3}[:=]\s{0,3}')
_VALUE = re.compile(r'\S+')
_SECRET_KEY = re.compile(r'(?i)token|key|secret|code|session|sig|password|passwd|auth|cookie|credential')
_NOT_SECRET = re.compile(r'(?i)error$|exception$')
MAX_LINE = 1000
# Auth scheme words: the secret is the word after them, removed by _SECRETS.
_SCHEMES = {'bearer', 'basic', 'digest', 'negotiate', 'token'}
_HOME = re.compile(r'/(?:Users|home)/[^/\s"\']+')
_QUOTED = re.compile(r'"([^"]*)(?:"|$)|\'([^\']*)(?:\'|$)')
_ERROR = re.compile(r'Error|Exception|Traceback| 5\d\d\b')
_KINDS = {'dot': 'Dot', 'grok': 'Grok', 'fo': 'Fo', 'instinct': 'Instinct (iMessage)',
          'boardy': 'Boardy (iMessage)', 'slack': 'Slack'}
_COUNTED = ('dot', 'grok')


def scrub(line: str) -> str:
    """Remove tokens, emails and quoted text (other than source file paths)."""
    def quoted(match):
        inner = match.group(1) if match.group(1) is not None else match.group(2)
        return match.group(0) if _SOURCE_FILE.match(inner) else '[removed]'

    def secret_pairs(text):
        # Only the key and its separator are consumed when the key is not
        # secret-looking, so a later pair (request: password=x) is still seen.
        out, pos = [], 0
        while (match := _KEY.search(text, pos)):
            key = match.group(1)
            value = _VALUE.match(text, match.end())
            secret = (_SECRET_KEY.search(key) and not _NOT_SECRET.search(key) and value
                      and value.group(0).lower() not in _SCHEMES and not value.group(0).startswith('[removed]'))
            if secret:
                out.append(text[pos:match.end()] + '[removed]')
                pos = value.end()
            else:
                out.append(text[pos:match.end()])
                pos = match.end()
        out.append(text[pos:])
        return ''.join(out)

    line = line[:MAX_LINE]
    # Home folders carry the account name: /Users/<name> becomes ~.
    home = str(Path.home())
    if len(home) > 1:
        line = line.replace(home, '~')
    line = _HOME.sub('~', line)
    line = _QUOTED.sub(quoted, line)
    line = secret_pairs(line)
    for pattern, replacement in _SECRETS:
        line = pattern.sub(replacement, line)
    return line


def agent_summary(connections: dict) -> list[str]:
    """Connected agents by kind: Dot and Grok counted, the rest just listed."""
    counts: dict[str, int] = {}
    for route, state in (connections.get('statuses') or {}).items():
        if isinstance(state, dict) and state.get('ready'):
            kind = route.split('-', 1)[0]
            if kind in _KINDS:
                counts[kind] = counts.get(kind, 0) + 1
    return [f'{_KINDS[kind]} ×{counts[kind]}' if kind in _COUNTED else _KINDS[kind]
            for kind in _KINDS if kind in counts]


def log_path() -> Path:
    if sys.platform == 'darwin':
        return Path.home() / 'Library/Logs/Clovy/agent-hub.log'
    return Path.home() / '.local/share/mossline/logs/agent-hub.log'


def recent_errors(path: Path) -> list[str]:
    try:
        with path.open('rb') as log:
            log.seek(0, 2)
            log.seek(max(0, log.tell() - LOG_TAIL_BYTES))
            lines = log.read().decode('utf-8', 'replace').splitlines()
    except OSError:
        return []
    return [scrub(line.strip())[:300] for line in lines if _ERROR.search(line)][-ERROR_LINES:]


def system_name() -> str:
    if sys.platform == 'darwin':
        return f'macOS {platform.mac_ver()[0]}'.strip()
    return f'{platform.system()} {platform.release()}'.strip()


REPORT_AGENTS = {'', 'Dot', 'Grok', 'Fo', 'Instinct', 'Boardy', 'Slack'}
_ID = re.compile(r'[\w.-]{1,40}')


def _safe_id(value) -> str:
    return value if isinstance(value, str) and _ID.fullmatch(value) else 'unknown'


def details(connections: dict, path: Path, version: str, commit: str) -> dict:
    return {
        'version': _safe_id(version),
        'commit': _safe_id(commit),
        'os': system_name(),
        'arch': platform.machine(),
        'agents': agent_summary(connections),
        'errors': recent_errors(path),
    }


def _title(text: str, agent: str) -> str:
    first = next((line.strip() for line in text.splitlines() if line.strip()), 'Bug report')
    title = f'[{agent}] {first}' if agent else first
    return title[:TITLE_MAX]


def _body(text: str, info: dict | None, errors: list[str]) -> str:
    if info is None:
        return text
    lines = [text, '', '### Details',
             f"- Clovy {info['version']} (commit {info['commit']})",
             f"- {info['os']}, {info['arch']}",
             f"- Connected: {', '.join(info['agents']) or 'none'}"]
    if errors:
        lines += ['', '<details><summary>Recent Agent Hub errors</summary>', '', '```',
                  *errors, '```', '', '</details>']
    return '\n'.join(lines)


def issue_url(text: str, agent: str, info: dict | None) -> str:
    """The new-issue link, trimmed under MAX_URL: oldest log lines go first, then text."""
    text = text.strip()
    errors = list((info or {}).get('errors') or [])

    def build(body_text, kept):
        query = urlencode({'title': _title(text, agent), 'body': _body(body_text, info, kept),
                           'labels': 'bug,from-app'})
        return f'https://github.com/{REPO}/issues/new?{query}'

    url = build(text, errors)
    # Older error lines go first, then the text is shortened; the newest few
    # error lines are the last thing dropped.
    while len(url) >= MAX_URL and len(errors) > KEEP_ERRORS:
        errors.pop(0)
        url = build(text, errors)
    cut = text
    while len(url) >= MAX_URL and len(cut) > 200:
        cut = cut[: int(len(cut) * 0.9)]
        url = build(cut + '…', errors)
    while len(url) >= MAX_URL and errors:
        errors.pop(0)
        url = build(cut + '…', errors)
    while len(url) >= MAX_URL and cut:
        cut = cut[: int(len(cut) * 0.9)]
        url = build(cut + '…', errors)
    return url
