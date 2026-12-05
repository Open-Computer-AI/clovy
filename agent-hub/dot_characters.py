"""ChatGPT's preset Dot characters, read from the ChatGPT app installed on this Mac.

ChatGPT's character editor offers ready-made characters (Alfred, Jojo, Todd, …). Each
has an appearance, which ChatGPT's apps draw in 3D, and a portrait. Clovy reads both
from the installed app instead of shipping copies, so it offers exactly the characters
that ChatGPT version knows, and the portrait becomes the character's saved picture.
"""

import json
from pathlib import Path
import re
import struct
import threading


ASAR = Path('/Applications/ChatGPT.app/Contents/Resources/webview.asar')
CATALOG = re.compile(r'webview/assets/orbit-character-[0-9a-f]+/runtime/orbit-characters\.data')
PORTRAIT = re.compile(r'webview/assets/([a-z0-9_]+)\.[0-9a-f]{10}\.png')
SCRIPT = re.compile(r'webview/assets/async/[0-9]+\.[0-9a-f]+\.js')
BUNDLE_ID = re.compile(rb'"([0-9a-f]{64})"')
SCRIPT_LIMIT = 256 << 10
CATALOG_START = b'{"schemaVersion":1,"characters":'
HEADER_LIMIT = 64 << 20
DATA_LIMIT = 16 << 20
PORTRAIT_LIMIT = 2 << 20


def _files(header, prefix=''):
    for name, entry in header.get('files', {}).items():
        path = f'{prefix}/{name}' if prefix else name
        if 'files' in entry:
            yield from _files(entry, path)
        elif 'offset' in entry and not entry.get('unpacked'):
            yield path, int(entry['offset']), int(entry['size'])


def read_catalog(asar=ASAR):
    """Return ([{id, title, appearance}], {id: portrait PNG}, bundle) from ChatGPT's app.

    bundle is the character resource bundle ChatGPT's editor stamps on characters it
    saves, read from the small script that uploads them, or None."""
    with open(asar, 'rb') as archive:
        prefix = archive.read(16)
        if len(prefix) != 16:
            raise ValueError('ChatGPT app bundle is truncated')
        data_start = 8 + struct.unpack('<I', prefix[4:8])[0]
        header_size = struct.unpack('<I', prefix[12:16])[0]
        if header_size > HEADER_LIMIT:
            raise ValueError('ChatGPT app bundle header is too large')
        header = json.loads(archive.read(header_size))

        def read(offset, size, limit):
            if size > limit:
                raise ValueError('ChatGPT app bundle entry is too large')
            archive.seek(data_start + offset)
            return archive.read(size)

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
    """Caches the catalog until the ChatGPT app is updated."""

    def __init__(self, asar=ASAR):
        self.asar = Path(asar)
        self.lock = threading.Lock()
        self.stamp = None
        self.catalog = ([], {}, None)

    def load(self):
        try:
            stat = self.asar.stat()
        except OSError:
            return [], {}, None
        stamp = (stat.st_mtime_ns, stat.st_size)
        with self.lock:
            if self.stamp != stamp:
                try:
                    self.catalog = read_catalog(self.asar)
                except (OSError, ValueError, KeyError, struct.error):
                    self.catalog = ([], {}, None)
                self.stamp = stamp
            return self.catalog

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


CHARACTERS = Characters()
