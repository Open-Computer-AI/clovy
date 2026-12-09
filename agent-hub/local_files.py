"""Save a file a bot sent into Clovy's private folder and open it safely."""

import hashlib
import os
import re
import subprocess
import sys
import time

# Files a downloaded copy may open directly. Anything else is shown in Finder,
# so a script or app a bot sends never runs on a click.
OPENABLE = frozenset({
    'md', 'txt', 'pdf', 'csv', 'json', 'png', 'jpg', 'jpeg', 'gif', 'webp', 'heic',
    'mp3', 'm4a', 'wav', 'mp4', 'mov', 'docx', 'xlsx', 'pptx', 'pages', 'numbers', 'key',
})


def open_private_file(root, key, name, data, *, opener=subprocess.run):
    """Write the file under root, mark it downloaded, and open or reveal it."""
    safe = re.sub(r'[\x00-\x1f/\\:]', '_', name).lstrip('.')[:200] or 'file'
    folder = root / hashlib.sha256(key.encode()).hexdigest()[:24]
    folder.mkdir(parents=True, exist_ok=True, mode=0o700)
    target = folder / safe
    target.write_bytes(data)
    os.chmod(target, 0o600)
    openable = target.suffix.lower().lstrip('.') in OPENABLE
    if sys.platform == 'darwin':
        # Mark it as downloaded so macOS checks it like any other file from the internet.
        opener(['xattr', '-w', 'com.apple.quarantine', f'0081;{int(time.time()):x};Clovy;', str(target)],
               capture_output=True, timeout=10)
        opener(['open', *([] if openable else ['-R']), str(target)], capture_output=True, timeout=10)
    else:
        opener(['xdg-open', str(target if openable else folder)], capture_output=True, timeout=10)
    return {'name': safe, 'opened': openable}
