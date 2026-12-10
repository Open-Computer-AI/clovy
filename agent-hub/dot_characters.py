"""ChatGPT's preset Dot characters, read from the ChatGPT app installed on this Mac.

ChatGPT's character editor offers ready-made characters (Alfred, Jojo, Todd, …). Each
has an appearance, which ChatGPT's apps draw in 3D, and a portrait. Clovy reads both
from the installed app instead of shipping copies, so it offers exactly the characters
that ChatGPT version knows, and the portrait becomes the character's saved picture.
"""

import json
import os
from pathlib import Path
import re
import struct
import threading


ASAR = Path('/Applications/ChatGPT.app/Contents/Resources/webview.asar')
ASAR_CANDIDATES = (
    ASAR,
    Path('/usr/lib/chatgpt/resources/webview.asar'),
    Path('/opt/chatgpt/resources/webview.asar'),
    Path('/usr/share/chatgpt/resources/webview.asar'),
)


def resolve_asar(explicit=None):
    """Find ChatGPT's webview.asar across macOS, Linux, or CHATGPT_WEBVIEW_ASAR."""
    if explicit is not None:
        return Path(explicit)
    override = os.environ.get('CHATGPT_WEBVIEW_ASAR', '').strip()
    if override:
        return Path(override)
    for candidate in ASAR_CANDIDATES:
        if candidate.is_file():
            return candidate
    return ASAR
CATALOG = re.compile(r'webview/assets/orbit-character-[0-9a-f]+/runtime/orbit-characters\.data')
ENGINE_FILE = re.compile(r'webview/assets/orbit-character-[0-9a-f]+/(.+)')
ENGINE_FRAME = re.compile(r'[0-9a-f]+/frame\.html')
PORTRAIT = re.compile(r'webview/assets/([a-z0-9_]+)\.[0-9a-f]{10}\.png')
SCRIPT = re.compile(r'webview/assets/async/[0-9]+\.[0-9a-f]+\.js')
BUNDLE_ID = re.compile(rb'"([0-9a-f]{64})"')
SCRIPT_LIMIT = 256 << 10
CATALOG_START = b'{"schemaVersion":1,"characters":'
HEADER_LIMIT = 64 << 20
DATA_LIMIT = 16 << 20
ENGINE_LIMIT = 32 << 20
PORTRAIT_LIMIT = 2 << 20
ENGINE_MIME = {
    '.html': 'text/html; charset=utf-8',
    '.mjs': 'text/javascript; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.wasm': 'application/wasm',
    '.data': 'application/octet-stream',
    '.txt': 'text/plain; charset=utf-8',
    '.png': 'image/png',
    '.json': 'application/json; charset=utf-8',
}


def _files(header, prefix=''):
    if not isinstance(header, dict):
        return
    files = header.get('files')
    if not isinstance(files, dict):
        return
    for name, entry in files.items():
        if not isinstance(name, str) or not isinstance(entry, dict):
            continue
        path = f'{prefix}/{name}' if prefix else name
        if 'files' in entry:
            yield from _files(entry, path)
        elif 'offset' in entry and 'size' in entry and not entry.get('unpacked'):
            offset = int(entry['offset'])
            size = int(entry['size'])
            if offset < 0 or size < 0:
                continue
            yield path, offset, size


def _open_asar_header(archive):
    prefix = archive.read(16)
    if len(prefix) != 16:
        raise ValueError('ChatGPT app bundle is truncated')
    data_start = 8 + struct.unpack('<I', prefix[4:8])[0]
    header_size = struct.unpack('<I', prefix[12:16])[0]
    if header_size > HEADER_LIMIT:
        raise ValueError('ChatGPT app bundle header is too large')
    return data_start, json.loads(archive.read(header_size))


def read_engine_index(asar=ASAR):
    """Return (data_start, frame_path, {rel_path: (offset, size)}) for orbit-character-*."""
    with open(asar, 'rb') as archive:
        data_start, header = _open_asar_header(archive)
        files = {}
        frame = None
        for path, offset, size in _files(header):
            match = ENGINE_FILE.fullmatch(path)
            if not match or size > ENGINE_LIMIT:
                continue
            rel = match[1]
            files[rel] = (offset, size)
            if frame is None and ENGINE_FRAME.fullmatch(rel):
                frame = rel
        return data_start, frame, files


def read_catalog(asar=ASAR):
    """Return ([{id, title, appearance}], {id: portrait PNG}, bundle) from ChatGPT's app.

    bundle is the character resource bundle ChatGPT's editor stamps on characters it
    saves, read from the small script that uploads them, or None."""
    with open(asar, 'rb') as archive:
        data_start, header = _open_asar_header(archive)

        def read(offset, size, limit):
            if offset < 0 or size < 0 or size > limit:
                raise ValueError('ChatGPT app bundle entry is too large')
            archive.seek(data_start + offset)
            data = archive.read(size)
            if len(data) != size:
                raise ValueError('ChatGPT app bundle entry is truncated')
            return data

        catalog, portraits, bundles = None, {}, set()
        for path, offset, size in _files(header):
            if CATALOG.fullmatch(path):
                catalog = read(offset, size, DATA_LIMIT)
            elif (match := PORTRAIT.fullmatch(path)) and size <= PORTRAIT_LIMIT:
                portraits[match[1]] = (offset, size)
            elif SCRIPT.fullmatch(path) and size <= SCRIPT_LIMIT:
                script = read(offset, size, SCRIPT_LIMIT)
                if b'/cloud-aeons/avatar-snapshots' in script and b'resource_bundle_id' in script:
                    bundles.update(BUNDLE_ID.findall(script))
        if catalog is None:
            raise ValueError('ChatGPT app has no character catalog')
        start = catalog.find(CATALOG_START)
        if start < 0:
            raise ValueError('ChatGPT app has no character catalog')
        document, _ = json.JSONDecoder().raw_decode(catalog[start:].decode('utf-8', 'replace'))
        # The characters ChatGPT's editor shows first, in its order, that have a portrait.
        gallery = [name for name in document.get('studioGallery') or [] if name in portraits]
        entries = {entry.get('id'): entry for entry in document.get('characters') or [] if isinstance(entry, dict)}
        characters, pictures = [], {}
        for name in gallery:
            entry = entries.get(name) or {}
            appearance = entry.get('appearance')
            if not isinstance(appearance, dict) or not isinstance(appearance.get('shape'), str):
                continue
            characters.append({'id': name, 'title': str(entry.get('title') or name), 'appearance': appearance})
            pictures[name] = read(*portraits[name], PORTRAIT_LIMIT)
    bundle = bundles.pop().decode() if len(bundles) == 1 else None
    return characters, pictures, bundle


class Characters:
    """Caches the catalog and 3D engine index until the ChatGPT app is updated."""

    def __init__(self, asar=None):
        self.asar = Path(asar) if asar is not None else None
        self.lock = threading.Lock()
        self.stamp = None
        self.active_asar = None
        self.catalog = ([], {}, None)
        self.engine = (0, None, {})

    def _refresh(self):
        path = resolve_asar(self.asar)
        try:
            stat = path.stat()
        except OSError:
            return ([], {}, None), (0, None, {}), None
        stamp = (str(path), stat.st_mtime_ns, stat.st_size)
        with self.lock:
            if self.stamp != stamp:
                try:
                    self.catalog = read_catalog(path)
                except (OSError, ValueError, KeyError, TypeError, AttributeError, struct.error):
                    self.catalog = ([], {}, None)
                try:
                    self.engine = read_engine_index(path)
                except (OSError, ValueError, KeyError, TypeError, AttributeError, struct.error):
                    self.engine = (0, None, {})
                self.active_asar = path
                self.stamp = stamp
            return self.catalog, self.engine, self.active_asar

    def load(self):
        return self._refresh()[0]

    def list(self):
        return [{'id': item['id'], 'title': item['title']} for item in self.load()[0]]

    def appearances(self):
        return {item['id']: item['appearance'] for item in self.load()[0]}

    def bundle(self):
        return self.load()[2]

    def get(self, name):
        characters, portraits, _ = self.load()
        for item in characters:
            if item['id'] == name:
                return item, portraits[name]
        return None, None

    def portrait(self, name):
        return self.load()[1].get(name)

    def engine_entry(self):
        return self._refresh()[1][1]

    def engine_file(self, rel):
        if not isinstance(rel, str) or not rel or rel.startswith('/') or '..' in rel.split('/'):
            return None
        _, (data_start, _, files), path = self._refresh()
        entry = files.get(rel)
        if not entry or not path:
            return None
        offset, size = entry
        suffix = Path(rel).suffix.lower()
        kind = ENGINE_MIME.get(suffix)
        if not kind or size > ENGINE_LIMIT:
            return None
        try:
            with open(path, 'rb') as archive:
                archive.seek(data_start + offset)
                data = archive.read(size)
        except OSError:
            return None
        if len(data) != size:
            return None
        return kind, data


CHARACTERS = Characters()
