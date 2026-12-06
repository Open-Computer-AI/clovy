# Fo chat history, pins and chat types

## Why

With the Fo account route, Clovy's Fo group lists every recent Fo chat. Fo's
own apps keep the sidebar short instead: pinned chats, a few recents, then
"View all", which opens a chat history page that groups chats by date and
shows how each one reached Fo (app chat, iMessage, email, call). Clovy should
work the same way and let you pin chats from Clovy.

## Goals

- Fo group in the sidebar: New chat, then every pinned chat, then the 3 most
  recent unpinned chats, then "View all". The chat you have open stays listed
  while it is open.
- "View all" opens a Chat history page: a search box, chats grouped Today,
  This week, Last week, This month, Last month, then by month (with the year
  when it is not this year), each row with its type icon, title and date.
- Pin or unpin a chat from the sidebar's right-click menu or the history
  page. Pins are Fo's own, so they match Fo on every device.

## Non-goals

- Archive, rename, delete. Search beyond chat titles (Fo's
  `/v1/sessions:search` answers 501 today).

## What the real API returned (checked with the signed-in account)

- `/v1/sessions:recent` rows carry `channel`: `SESSION_CHANNEL_UNSPECIFIED`
  (app chat), `_SMS`, `_EMAIL`, `_VOICE`, plus `lastActivityAt`.
- Of about 530 sessions, about 490 are call sub-sessions (`parentSessionId`
  set, channel voice). Fo's apps hide them, so recents often hold only a few
  top-level chats per page.
- `/v1/sessions` pages through every session, sorted by last activity;
  the history page needs all of them to show older emails and texts.
- Pin and unpin: `POST /v1/sessions/{id}:pin` / `:unpin` with `{}`.

## Approaches

1. **Agent Hub collects the history; the sidebar keeps using status (picked).**
   Agent Hub pages `/v1/sessions` once, keeps top-level chats for 60 s, and
   serves `GET /api/fo/history`. Status keeps carrying recents, now with
   `kind` and `at`. Tokens stay in Agent Hub.
2. The frontend pages Fo's list itself through a pass-through route. Most
   pages hold only call sub-sessions, so the page would fetch many empty
   pages and could not search what it has not loaded. Rejected.

## Design

**Agent Hub (`wajo_fo.py`).** Each chat is
`{id, name, pinned, kind, at}`, `kind` one of `chat`, `sms`, `email`, `call`.
`chats()` takes pinned chats from `/v1/sessions:recent` (the only place Fo
returns pins), then pages `/v1/sessions?page_size=50` (newest first, at most
5 pages) until it has 3 unpinned chats; recents pages were too crowded with
call parts to fill 3. `all_chats()` pages `/v1/sessions?page_size=200` (at
most 20 pages; about 3.6 s for 531 sessions here), keeps top-level non-system
chats, newest first, and caches them for 60 s.
`pin(session, pinned)` calls Fo, then updates both lists. A chat opened from
history is added to status (so it has a name and a ready status) until recents
list it. Routes: `GET /api/fo/history`, `POST /api/fo/chats/<fo-id>/pin`
`{pinned}`.

**Frontend.** `foSidebarChats(chats, active)` picks pinned, then 3 recents,
then the open chat. Pinned rows show a pin where the face would be. The view
`foHistory` renders `FoHistory.tsx`. Icons from central-icons: `IconBubble2`,
`IconImessage`, `IconEmail1`, `IconCall`, `IconPin`,
`IconDotGrid1x3Horizontal`, `IconMagnifyingGlass`.

## Calls left to the builder

- Date buckets use the week starting Monday.
- Pinned chats stay in date order on the history page, marked with a pin.
