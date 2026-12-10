"""Local Apple Messages transport for explicitly linked direct conversations."""

from contextlib import closing, contextmanager
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import plistlib
import re
import sqlite3
import subprocess
import sys
import tempfile

from local_files import OPENABLE


APPLE_EPOCH = datetime(2001, 1, 1, tzinfo=timezone.utc)
DIRECT_CHATS = """
    SELECT DISTINCT c.ROWID, c.guid, h.id
    FROM chat c
    JOIN chat_handle_join ch ON ch.chat_id = c.ROWID
    JOIN handle h ON h.ROWID = ch.handle_id
    WHERE c.style = 45 AND c.service_name = 'iMessage'
      AND (SELECT count(*) FROM chat_handle_join WHERE chat_id = c.ROWID) = 1
"""
SEND_SCRIPT = """on run arguments
    if not (application id "com.apple.MobileSMS" is running) then
        do shell script "/usr/bin/open -g -j -b com.apple.MobileSMS"
        repeat 20 times
            if application id "com.apple.MobileSMS" is running then exit repeat
            delay 0.1
        end repeat
        delay 0.3
    end if
    tell application id "com.apple.MobileSMS" to send (item 1 of arguments) to chat id (item 2 of arguments)
end run"""


URL_BALLOON = 'com.apple.messages.URLBalloonProvider'
# Pictures a browser can draw as they are; anything else (HEIC, TIFF) or a very
# large photo is turned into a JPEG first.
WEB_IMAGES = {'image/png', 'image/jpeg', 'image/gif', 'image/webp'}
MAX_DIRECT_IMAGE = 4 * 1024 * 1024
MAX_PREVIEW_IMAGE = 10 * 1024 * 1024
MAX_CACHE_FILES = 128
PREVIEW_EDGE = '1600'
STREAMTYPED_LENGTH_BYTES = {0x81: 2, 0x82: 4, 0x83: 8}


def image_type(head):
    if head.startswith(b'\x89PNG\r\n\x1a\n'):
        return 'image/png'
    if head.startswith(b'\xff\xd8\xff'):
        return 'image/jpeg'
    if head[:6] in (b'GIF87a', b'GIF89a'):
        return 'image/gif'
    if head[:4] == b'RIFF' and head[8:12] == b'WEBP':
        return 'image/webp'
    return None


def rich_link(payload):
    """The link preview Messages saved with a message: its address, title,
    summary and site, plus which of the message's preview files hold its
    picture and icon."""
    try:
        archive = plistlib.loads(payload)
    except (plistlib.InvalidFileException, ValueError, TypeError, OverflowError):
        return None
    if not isinstance(archive, dict):
        return None
    objects = archive.get('$objects')
    if not isinstance(objects, list):
        return None

    def get(value, depth=0):
        while isinstance(value, plistlib.UID) and depth < 8:
            if value.data >= len(objects):
                return None
            value, depth = objects[value.data], depth + 1
        return value

    root = get((archive.get('$top') or {}).get('root'))
    if not isinstance(root, dict) or get(root.get('richLinkIsPlaceholder')) is True:
        return None
    meta = get(root.get('richLinkMetadata'))
    if not isinstance(meta, dict):
        return None

    def address(key):
        value = get(meta.get(key))
        relative = get(value.get('NS.relative')) if isinstance(value, dict) else None
        return relative if isinstance(relative, str) else None

    def words(key):
        value = get(meta.get(key))
        return value.strip()[:300] if isinstance(value, str) and value.strip() else None

    def picture(key):
        value = get(meta.get(key))
        index = get(value.get('richLinkImageAttachmentSubstituteIndex')) if isinstance(value, dict) else None
        return index if isinstance(index, int) and not isinstance(index, bool) else None

    url = address('URL') or address('originalURL')
    if not url or not url.startswith(('https://', 'http://')):
        return None
    return {'url': url, 'title': words('title'), 'summary': words('summary'), 'site': words('siteName'),
            'image': picture('image'), 'icon': picture('icon')}


# Tapbacks: 2000-2006 add a reaction, 3000-3006 take the same kind back off.
# 2006 carries any emoji (iOS 18). Stickers (2007) sit beside a reaction
# rather than replacing it, and have no emoji to show, so they are skipped.
TAPBACKS = {0: '❤️', 1: '👍', 2: '👎', 3: '😂', 4: '‼️', 5: '❓'}
REACTION_TARGET = re.compile(r'^(?:p:\d+/|bp:)')


def fold_reactions(rows):
    """Each sender's current reaction per message, from tapback rows in order."""
    current = {}
    for kind, target, emoji, outgoing in rows:
        kind = kind or 0
        if not target or not (2000 <= kind <= 2006 or 3000 <= kind <= 3006):
            continue
        key = (REACTION_TARGET.sub('', target), bool(outgoing))
        face = TAPBACKS.get(kind % 1000) or (emoji if kind % 1000 == 6 else None)
        if kind < 3000:
            if face:
                current[key] = face
            else:
                current.pop(key, None)
        elif current.get(key) == face or not face:
            current.pop(key, None)
    reactions = {}
    for (guid, outgoing), face in current.items():
        reactions.setdefault(guid, []).append({'emoji': face, 'self': outgoing})
    for faces in reactions.values():
        faces.sort(key=lambda reaction: reaction['self'])
    return reactions


class MessagesError(Exception):
    """A local connection or delivery error safe to show in the inbox."""

    def __init__(self, message, *, can_link=False, needs_access=False):
        super().__init__(message)
        self.can_link = can_link
        # True when macOS keeps Messages history from Clovy (Full Disk Access).
        self.needs_access = needs_access


def attributed_text(body):
    if not body or b'streamtyped' not in body[:20]:
        return ''
    marker = body.find(b'NSString')
    if marker < 0:
        return ''
    prefix = body.find(b'+', marker + len(b'NSString'), marker + 40) + 1
    if not prefix or prefix >= len(body):
        return ''
    length = body[prefix]
    start = prefix + 1
    size_bytes = STREAMTYPED_LENGTH_BYTES.get(length)
    if size_bytes is not None:
        end = start + size_bytes
        if end > len(body):
            return ''
        length = int.from_bytes(body[start:end], 'little')
        start = end
    elif length >= 0x80:
        return ''
    if length < 0 or start + length > len(body):
        return ''
    try:
        return body[start:start + length].decode('utf-8')
    except UnicodeDecodeError:
        return ''


class MacMessages:
    def __init__(self, database=None, targets=None):
        self.database = Path(database or Path.home() / 'Library/Messages/chat.db')
        self.targets = Path(targets or Path.home() / 'Library/Application Support/Mossline/imessage.json')

    @contextmanager
    def open_database(self):
        if not self.database.exists():
            if sys.platform != 'darwin':
                raise MessagesError('Apple Messages is only available on macOS.')
            raise MessagesError(
                'Messages history was not found on this Mac. Open Messages once and check again.'
            )
        try:
            uri = self.database.resolve().as_uri() + '?mode=ro'
            with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
                yield db
        except sqlite3.DatabaseError as error:
            if 'open database' in str(error) or 'authorization denied' in str(error):
                raise MessagesError(
                    'Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.',
                    needs_access=True,
                ) from error
            raise MessagesError('Messages history is temporarily unavailable. Check again shortly.') from error

    def linked(self):
        try:
            data = json.loads(self.targets.read_text())
        except FileNotFoundError:
            return {}
        except (OSError, ValueError) as error:
            raise MessagesError('Clovy could not read its linked Messages chats.') from error
        if not isinstance(data, dict):
            return {}
        return {
            key: value for key, value in data.items()
            if isinstance(key, str) and isinstance(value, dict)
            and isinstance(value.get('contact'), str) and isinstance(value.get('guid'), str)
        }

    def resolve(self, db, contact):
        rows = db.execute(DIRECT_CHATS + ' AND lower(h.id) = ?', (contact,)).fetchall()
        if len(rows) != 1:
            raise MessagesError(
                'Open the existing direct chat in Messages and enter its exact phone number or email.',
                can_link=True,
            )
        return rows[0]

    def selected(self, db, agent):
        target = self.linked().get(agent)
        if not target:
            raise MessagesError('Link the existing iMessage chat in Connections.', can_link=True)
        row = self.resolve(db, target['contact'])
        if row[1] != target['guid']:
            raise MessagesError('The Messages chat changed. Link it again in Connections.', can_link=True)
        return row

    def check(self, agents):
        with self.open_database() as db:
            db.execute('SELECT ROWID FROM chat LIMIT 1').fetchone()
            result = {}
            for agent in agents:
                try:
                    self.selected(db, agent)
                except MessagesError as error:
                    result[agent] = error
                else:
                    result[agent] = None
            return result

    def link(self, agent, contact):
        with self.open_database() as db:
            _, guid, _ = self.resolve(db, contact)
        linked = self.linked()
        if any(value['guid'] == guid for key, value in linked.items() if key != agent):
            raise MessagesError('This iMessage chat is already linked to the other agent.')
        linked[agent] = {'contact': contact, 'guid': guid}
        self.targets.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(mode='w', dir=self.targets.parent, delete=False) as file:
            temporary = Path(file.name)
            try:
                json.dump(linked, file)
                file.close()
                temporary.replace(self.targets)
            finally:
                temporary.unlink(missing_ok=True)

    def history(self, agent):
        with self.open_database() as db:
            chat, _, _ = self.selected(db, agent)
            columns = {row[1] for row in db.execute('PRAGMA table_info(message)')}
            balloon = 'm.balloon_bundle_id' if 'balloon_bundle_id' in columns else 'NULL'
            payload = 'm.payload_data' if 'payload_data' in columns else 'NULL'
            thread = 'm.thread_originator_guid' if 'thread_originator_guid' in columns else 'NULL'
            rows = db.execute(
                f"""
                SELECT m.guid, m.text, m.attributedBody, m.date, m.is_from_me,
                       m.cache_has_attachments, m.ROWID, {balloon}, {payload}, {thread}
                FROM chat_message_join j
                JOIN message m ON m.ROWID = j.message_id
                WHERE j.chat_id = ? AND m.service = 'iMessage'
                  AND coalesce(m.associated_message_type, 0) = 0
                  AND coalesce(m.item_type, 0) = 0
                ORDER BY m.date DESC, m.ROWID DESC LIMIT 100
                """, (chat,),
            ).fetchall()
            reactions = self.reactions(db, chat, rows[-1][3] if rows else None)
            files = self.attachments(db, [row[6] for row in rows if row[5]])
            originals = self.originals(db, chat, {row[9] for row in rows if row[9]}, balloon, payload)
        messages = []
        for guid, plain, rich, date, outgoing, attachment, rowid, kind, data, original in reversed(rows):
            text = (plain or attributed_text(rich)).replace('\ufffc', '').strip()
            shown, previews = files.get(rowid, ([], []))
            link = rich_link(data) if kind == URL_BALLOON and data else None
            if link:
                for key in ('image', 'icon'):
                    index = link.pop(key)
                    if index is not None and 0 <= index < len(previews):
                        link[key] = previews[index]
                link = {key: value for key, value in link.items() if value is not None}
            if text or attachment or link:
                if date:
                    # macOS High Sierra+ stores nanoseconds since 2001-01-01 (>= 1e9); legacy rows store seconds.
                    delta = timedelta(microseconds=date // 1000) if abs(date) >= 1_000_000_000 else timedelta(seconds=date)
                    timestamp = (APPLE_EPOCH + delta).isoformat()
                else:
                    timestamp = None
                messages.append({
                    'id': guid, 'text': text, 'self': bool(outgoing), 'timestamp': timestamp,
                    **({'attachment': True} if attachment and not link else {}),
                    **({'attachments': shown} if shown else {}),
                    **({'link': link} if link else {}),
                    **({'replyTo': originals[original]} if original in originals else {}),
                    **({'reactions': reactions[guid]} if guid in reactions else {}),
                })
        return messages

    def originals(self, db, chat, guids, balloon, payload):
        """The messages that inline replies answer, from this chat only, as a
        short quote: who wrote it and its words, or what it carried."""
        if not guids:
            return {}
        marks = ','.join('?' * len(guids))
        rows = db.execute(
            f"""
            SELECT m.guid, m.text, m.attributedBody, m.is_from_me, m.cache_has_attachments,
                   m.ROWID, {balloon}, {payload}
            FROM chat_message_join j
            JOIN message m ON m.ROWID = j.message_id
            WHERE j.chat_id = ? AND m.guid IN ({marks})
            """, (chat, *guids),
        ).fetchall()
        files = self.attachments(db, [row[5] for row in rows if row[4]])
        found = {}
        for guid, plain, rich, outgoing, attachment, rowid, kind, data in rows:
            text = (plain or attributed_text(rich)).replace('\ufffc', '').strip()
            link = rich_link(data) if kind == URL_BALLOON and data else None
            shown = files.get(rowid, ([], []))[0]
            if link:
                text = link.get('title') or text
            if not text and shown:
                first = shown[0]
                text = 'Photo' if first['mime'].startswith('image/') else first['name']
            found[guid] = {'id': guid, 'self': bool(outgoing), 'text': text[:280] or 'Attachment'}
        return found

    def attachments(self, db, rowids):
        """Each message's files: the ones it shows (photos, PDFs, contact cards)
        and, kept apart, the preview pictures Messages saved for a link."""
        tables = {row[0] for row in db.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
        if not rowids or not {'attachment', 'message_attachment_join'} <= tables:
            return {}
        columns = {row[1] for row in db.execute('PRAGMA table_info(attachment)')}
        hidden = 'coalesce(a.hide_attachment, 0)' if 'hide_attachment' in columns else '0'
        sticker = 'coalesce(a.is_sticker, 0)' if 'is_sticker' in columns else '0'
        marks = ','.join('?' * len(rowids))
        rows = db.execute(
            f"""
            SELECT ma.message_id, a.ROWID, a.filename, a.mime_type, a.transfer_name, a.total_bytes, a.uti
            FROM message_attachment_join ma
            JOIN attachment a ON a.ROWID = ma.attachment_id
            WHERE ma.message_id IN ({marks}) AND {hidden} = 0 AND {sticker} = 0
            ORDER BY ma.message_id, a.ROWID
            """, rowids,
        ).fetchall()
        found = {}
        for message, rowid, filename, mime, name, size, uti in rows:
            if not filename:
                continue
            shown, previews = found.setdefault(message, ([], []))
            label = name or Path(filename).name
            if label.endswith('.pluginPayloadAttachment') or (uti or '').startswith('dyn.'):
                previews.append(str(rowid))
                continue
            shown.append({'id': str(rowid), 'name': label[:255], 'mime': mime or '',
                          **({'size': size} if isinstance(size, int) and size > 0 else {})})
        return found

    def attachment_path(self, agent, attachment):
        """The file behind one attachment, only if it belongs to this agent's chat
        and lives in Messages' own attachments folder."""
        if not re.fullmatch(r'[0-9]{1,12}', attachment):
            raise MessagesError('That attachment is not in this chat.')
        with self.open_database() as db:
            chat, _, _ = self.selected(db, agent)
            row = db.execute(
                """
                SELECT a.filename, a.mime_type, a.transfer_name
                FROM attachment a
                JOIN message_attachment_join ma ON ma.attachment_id = a.ROWID
                JOIN chat_message_join j ON j.message_id = ma.message_id
                WHERE a.ROWID = ? AND j.chat_id = ?
                LIMIT 1
                """, (int(attachment), chat),
            ).fetchone()
        if not row or not row[0]:
            raise MessagesError('That attachment is not in this chat.')
        folder = (self.database.parent / 'Attachments').resolve()
        path = Path(row[0]).expanduser().resolve()
        if folder not in path.parents or not path.is_file():
            raise MessagesError('Messages no longer has that attachment on this Mac.')
        return path, row[1] or '', row[2] or path.name

    def attachment_image(self, agent, attachment):
        """An attachment as a picture the inbox can draw: as it is when it already
        is one, otherwise a JPEG made with sips."""
        path, _, _ = self.attachment_path(agent, attachment)
        try:
            with path.open('rb') as file:
                head = file.read(16)
            stat = path.stat()
            kind = image_type(head)
            if kind in WEB_IMAGES and stat.st_size <= MAX_DIRECT_IMAGE:
                return kind, path.read_bytes()
        except OSError as error:
            raise MessagesError('Messages no longer has that attachment on this Mac.') from error
        cache = self.targets.parent / 'attachment-cache'
        cache.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            os.chmod(cache, 0o700)
        except OSError:
            pass
        out = cache / f'{attachment}-{int(stat.st_mtime)}-{stat.st_size}.jpg'
        if not out.is_file():
            fd, tmp_name = tempfile.mkstemp(prefix=f'.{attachment}-', suffix='.jpg', dir=cache)
            os.close(fd)
            tmp = Path(tmp_name)
            try:
                subprocess.run(
                    ['/usr/bin/sips', '-s', 'format', 'jpeg', '-Z', PREVIEW_EDGE, str(path), '--out', str(tmp)],
                    capture_output=True, timeout=20, check=True,
                )
                os.chmod(tmp, 0o600)
                os.replace(tmp, out)
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as error:
                tmp.unlink(missing_ok=True)
                raise MessagesError('That attachment is not a picture Clovy can show.') from error
            self._prune_preview_cache(cache)
        try:
            if out.stat().st_size > MAX_PREVIEW_IMAGE:
                raise MessagesError('That attachment is too large for Clovy to preview.')
            return 'image/jpeg', out.read_bytes()
        except OSError as error:
            raise MessagesError('That attachment is not a picture Clovy can show.') from error

    def _prune_preview_cache(self, cache):
        try:
            entries = sorted(
                (entry for entry in cache.iterdir() if entry.is_file() and not entry.name.startswith('.')),
                key=lambda entry: entry.stat().st_mtime,
                reverse=True,
            )
            for stale in entries[MAX_CACHE_FILES:]:
                stale.unlink(missing_ok=True)
        except OSError:
            pass

    def open_attachment(self, agent, attachment):
        path, _, _ = self.attachment_path(agent, attachment)
        openable = path.suffix.lower().lstrip('.') in OPENABLE
        cmd = ['/usr/bin/open', *([] if openable else ['-R']), str(path)]
        try:
            subprocess.run(cmd, capture_output=True, timeout=10, check=True)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError) as error:
            raise MessagesError('macOS could not open that attachment.') from error
        return {'opened': openable}

    def reactions(self, db, chat, since):
        columns = {row[1] for row in db.execute('PRAGMA table_info(message)')}
        if since is None or 'associated_message_guid' not in columns:
            return {}
        emoji = 'm.associated_message_emoji' if 'associated_message_emoji' in columns else 'NULL'
        rows = db.execute(
            f"""
            SELECT m.associated_message_type, m.associated_message_guid, {emoji}, m.is_from_me
            FROM chat_message_join j
            JOIN message m ON m.ROWID = j.message_id
            WHERE j.chat_id = ? AND m.associated_message_type BETWEEN 2000 AND 3006
              AND m.date >= ?
            ORDER BY m.date, m.ROWID
            """, (chat, since),
        ).fetchall()
        return fold_reactions(rows)

    def send(self, agent, text):
        if '\x00' in text:
            raise MessagesError('Messages cannot send text containing NUL bytes.')
        with self.open_database() as db:
            _, guid, _ = self.selected(db, agent)
        try:
            result = subprocess.run(
                ['/usr/bin/osascript', '-', text, guid], input=SEND_SCRIPT,
                capture_output=True, text=True, timeout=30,
            )
        except subprocess.TimeoutExpired as error:
            raise MessagesError('Messages did not confirm the send. Check the chat before retrying.') from error
        except (OSError, ValueError) as error:
            raise MessagesError('Messages could not be reached on this Mac.') from error
        if result.returncode:
            if '-1743' in result.stderr:
                raise MessagesError('Allow the launcher to control Messages in System Settings → Privacy & Security → Automation.')
            raise MessagesError('Messages did not confirm the send. Check your Apple account and chat before retrying.')
