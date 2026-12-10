"""Save a file a bot sent into Clovy's private folder and open it safely."""

import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

# Files a downloaded copy may open directly. Anything else is shown in Finder,
# so a script or app a bot sends never runs on a click.
OPENABLE = frozenset({
    'md', 'txt', 'pdf', 'csv', 'json', 'png', 'jpg', 'jpeg', 'gif', 'webp', 'heic',
    'mp3', 'm4a', 'wav', 'mp4', 'mov', 'docx', 'xlsx', 'pptx', 'pages', 'numbers', 'key',
})


def _safe_filename(name):
    """Sanitize a filename while preserving its real final extension."""
    cleaned = re.sub(r'[\x00-\x1f\x7f/\\:]', '_', str(name or '')).strip().lstrip('.')
    if not cleaned:
        return 'file'
    path = Path(cleaned)
    suffix = path.suffix
    if suffix and len(suffix) <= 32:
        stem = cleaned[:-len(suffix)]
        budget = max(1, 200 - len(suffix))
        safe = (stem[:budget] or 'file') + suffix
    else:
        safe = cleaned[:200]
    return safe.lstrip('.') or 'file'


def open_private_file(root, key, name, data, *, opener=subprocess.run):
    """Write the file under root, mark it downloaded, and open or reveal it."""
    safe = _safe_filename(name)
    root_path = Path(root)
    root_path.mkdir(parents=True, exist_ok=True, mode=0o700)
    try:
        os.chmod(root_path, 0o700)
    except OSError:
        pass
    folder = root_path / hashlib.sha256(key.encode()).hexdigest()[:24]
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)
    try:
        os.chmod(folder, 0o700)
    except OSError:
        pass
    target = folder / safe
    fd, tmp_name = tempfile.mkstemp(prefix=f'.{safe[:40]}.', suffix='.tmp', dir=folder)
    tmp = Path(tmp_name)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, 'wb') as handle:
            handle.write(data)
        os.replace(tmp, target)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise
    openable = target.suffix.lower().lstrip('.') in OPENABLE
    if sys.platform == 'darwin':
        # Mark it as downloaded so macOS checks it like any other file from the internet.
        quarantine = opener(
            ['xattr', '-w', 'com.apple.quarantine', f'0081;{int(time.time()):x};Clovy;', str(target)],
            capture_output=True, timeout=10,
        )
        rc = getattr(quarantine, 'returncode', 0)
        if isinstance(rc, int) and rc != 0:
            openable = False
        opener(['open', *([] if openable else ['-R']), str(target)], capture_output=True, timeout=10)
    else:
        opener(['xdg-open', str(target if openable else folder)], capture_output=True, timeout=10)
    return {'name': safe, 'opened': openable}
