import json
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

from dot_characters import Characters, read_catalog, resolve_asar


def asar(path, files):
    """Write a minimal asar archive: {path: bytes}."""
    tree, blobs, offset = {'files': {}}, b'', 0
    for name, data in files.items():
        node = tree
        *folders, leaf = name.split('/')
        for folder in folders:
            node = node['files'].setdefault(folder, {'files': {}})
        node['files'][leaf] = {'offset': str(offset), 'size': len(data)}
        blobs += data
        offset += len(data)
    header = json.dumps(tree).encode()
    padded = header + b'\0' * (-len(header) % 4)
    prefix = struct.pack('<IIII', 4, len(padded) + 8, len(padded) + 4, len(header))
    Path(path).write_bytes(prefix + padded + blobs)


CATALOG = {'schemaVersion': 1, 'characters': [
    {'id': 'alfred', 'title': 'Alfred', 'appearance': {'schemaVersion': 3, 'shape': 'rounded_triangle',
                                                       'hereCharacter': {'id': 'alfred', 'name': 'Alfred'}}},
    {'id': 'purple_heart', 'title': 'Jojo', 'appearance': {'schemaVersion': 3, 'shape': 'heart',
                                                           'hereCharacter': {'id': 'purple_heart', 'name': 'Jojo'}}},
    {'id': 'blue_spectacles', 'title': 'Josh', 'appearance': {'schemaVersion': 3,
                                                              'hereCharacter': {'id': 'blue_spectacles', 'name': 'Josh'}}},
    {'id': 'blossie', 'title': 'Blossie', 'appearance': {'schemaVersion': 5, 'shape': 'blossie',
                                                         'sourceCharacter': {'id': 'blossie'}}},
    {'id': 'studio_dot', 'title': 'Dot', 'appearance': {'schemaVersion': 5, 'shape': 'circle'}},
    {'id': 'otto', 'title': 'Otto', 'appearance': {'schemaVersion': 2, 'shape': 'circle', 'model': {}}},
], 'studioGallery': ['blossie', 'purple_heart', 'alfred', 'studio_dot']}


class CharacterCatalogTest(unittest.TestCase):
    def test_reads_the_gallery_characters_that_have_portraits_in_order(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'webview.asar'
            asar(path, {
                'webview/assets/orbit-character-0abc/runtime/orbit-characters.data':
                    b'\x89binary' + json.dumps(CATALOG, separators=(',', ':')).encode() + b'\x89PNG trailing',
                'webview/assets/alfred.0123456789.png': b'alfred-png',
                'webview/assets/purple_heart.abcdef0123.png': b'jojo-png',
                'webview/assets/blossie.0123456789.png': b'blossie-png',
                'webview/assets/async/432225.3fb83f393d.js':
                    b'p=JSON.parse(\'{"aq":{"Gii":{"s":"' + b'c' * 64 + b'"}}}\');resource_bundle_id:p;'
                    b'Request.safePost("/cloud-aeons/avatar-snapshots")',
                'webview/assets/async/1.0abc.js': b'"' + b'd' * 64 + b'" unrelated',
            })
            characters, portraits, bundle = read_catalog(path)
            self.assertEqual(bundle, 'c' * 64)
            # Otto is not in the gallery and the gallery's Dot has no portrait.
            self.assertEqual([item['id'] for item in characters], ['blossie', 'purple_heart', 'alfred'])
            self.assertEqual(portraits, {'blossie': b'blossie-png', 'purple_heart': b'jojo-png', 'alfred': b'alfred-png'})
            cache = Characters(path)
            self.assertEqual(cache.list(), [{'id': 'blossie', 'title': 'Blossie'}, {'id': 'purple_heart', 'title': 'Jojo'},
                                            {'id': 'alfred', 'title': 'Alfred'}])
            self.assertEqual(cache.get('alfred')[1], b'alfred-png')
            self.assertEqual(cache.bundle(), 'c' * 64)
            self.assertEqual(cache.get('otto'), (None, None))
            self.assertEqual(cache.appearances()['blossie']['shape'], 'blossie')
            self.assertIsNone(cache.portrait('../alfred'))

    def test_indexes_and_reads_orbit_character_engine_files_on_demand(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'webview.asar'
            asar(path, {
                'webview/assets/orbit-character-deadbeef/42e522c5060a7341/frame.html': b'<!doctype html>',
                'webview/assets/orbit-character-deadbeef/runtime/orbit-characters.wasm': b'\x00asm',
                'webview/assets/orbit-character-deadbeef/runtime/orbit-characters.mjs': b'export default 1;',
            })
            cache = Characters(path)
            self.assertEqual(cache.engine_entry(), '42e522c5060a7341/frame.html')
            self.assertEqual(cache.engine_file('42e522c5060a7341/frame.html'), ('text/html; charset=utf-8', b'<!doctype html>'))
            self.assertEqual(cache.engine_file('runtime/orbit-characters.wasm'), ('application/wasm', b'\x00asm'))
            self.assertEqual(cache.engine_file('runtime/orbit-characters.mjs'), ('text/javascript; charset=utf-8', b'export default 1;'))
            self.assertIsNone(cache.engine_file('../secret.txt'))
            self.assertIsNone(cache.engine_file('/etc/passwd'))
            self.assertIsNone(cache.engine_file('missing.js'))

    def test_missing_or_broken_app_offers_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(Characters(Path(directory) / 'missing.asar').list(), [])
            broken = Path(directory) / 'broken.asar'
            broken.write_bytes(b'not an archive')
            self.assertEqual(Characters(broken).list(), [])

    def test_resolves_linux_or_env_override_asar_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            linux_asar = Path(directory) / 'webview.asar'
            asar(linux_asar, {
                'webview/assets/orbit-character-abc/42e522c5060a7341/frame.html': b'<!doctype html>',
            })
            with patch.dict(os.environ, {'CHATGPT_WEBVIEW_ASAR': str(linux_asar)}):
                self.assertEqual(resolve_asar(), linux_asar)
                self.assertEqual(Characters().engine_entry(), '42e522c5060a7341/frame.html')
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop('CHATGPT_WEBVIEW_ASAR', None)
                with patch('dot_characters.ASAR_CANDIDATES', (Path(directory) / 'nope.asar', linux_asar)):
                    self.assertEqual(resolve_asar(), linux_asar)
                    self.assertEqual(Characters().engine_entry(), '42e522c5060a7341/frame.html')


if __name__ == '__main__':
    unittest.main()
