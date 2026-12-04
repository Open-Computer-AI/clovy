"""Local Apple Messages transport for explicitly linked direct conversations."""

from contextlib import closing, contextmanager
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile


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
    end if
    tell application id "com.apple.MobileSMS" to send (item 1 of arguments) to chat id (item 2 of arguments)
end run"""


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

    def __init__(self, message, *, can_link=False):
        super().__init__(message)
        self.can_link = can_link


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
    if 0x81 <= length <= 0x83:
        end = start + length - 0x80
        if end > len(body):
            return ''
        length = int.from_bytes(body[start:end], 'little')
        start = end
    if start + length > len(body):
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
        try:
            with closing(sqlite3.connect(self.database.as_uri() + '?mode=ro', uri=True, timeout=1)) as db:
                yield db
        except sqlite3.OperationalError as error:
            if 'open database' in str(error) or 'authorization denied' in str(error):
                raise MessagesError(
                    'Allow Full Disk Access for the app that launched Clovy in System Settings, then check again.'
                ) from error
            raise MessagesError('Messages history is temporarily unavailable. Check again shortly.') from error

    def linked(self):
        try:
            return json.loads(self.targets.read_text())
        except FileNotFoundError:
            return {}
        except (OSError, ValueError) as error:
            raise MessagesError('Clovy could not read its linked Messages chats.') from error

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
            rows = db.execute(
                """
                SELECT m.guid, m.text, m.attributedBody, m.date, m.is_from_me,
                       m.cache_has_attachments
                FROM chat_message_join j
                JOIN message m ON m.ROWID = j.message_id
                WHERE j.chat_id = ? AND m.service = 'iMessage'
                  AND coalesce(m.associated_message_type, 0) = 0
                  AND coalesce(m.item_type, 0) = 0
                ORDER BY m.date DESC, m.ROWID DESC LIMIT 100
                """, (chat,),
            ).fetchall()
            reactions = self.reactions(db, chat, rows[-1][3] if rows else None)
        messages = []
        for guid, plain, rich, date, outgoing, attachment in reversed(rows):
            text = (plain or attributed_text(rich)).replace('\ufffc', '').strip()
            if text or attachment:
                timestamp = (APPLE_EPOCH + timedelta(microseconds=date // 1000)).isoformat() if date else None
                messages.append({
                    'id': guid, 'text': text, 'self': bool(outgoing), 'timestamp': timestamp,
                    **({'attachment': True} if attachment else {}),
                    **({'reactions': reactions[guid]} if guid in reactions else {}),
                })
        return messages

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
        with self.open_database() as db:
            _, guid, _ = self.selected(db, agent)
        try:
            result = subprocess.run(
                ['/usr/bin/osascript', '-', text, guid], input=SEND_SCRIPT,
                capture_output=True, text=True, timeout=30,
            )
        except subprocess.TimeoutExpired as error:
            raise MessagesError('Messages did not confirm the send. Check the chat before retrying.') from error
        if result.returncode:
            if '-1743' in result.stderr:
                raise MessagesError('Allow the launcher to control Messages in System Settings → Privacy & Security → Automation.')
            raise MessagesError('Messages did not confirm the send. Check your Apple account and chat before retrying.')
