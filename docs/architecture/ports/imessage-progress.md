# iMessage port progress (batch A)

One dated line per slice, newest last. Batch A = contract section 7, M1 and M2 (pure modules in
`desktop/src/imessage/`, nothing claimed or served). Build copy: `desktop-build-imessage` in the
session scratchpad; never cargo in `desktop/`.

- 2026-12-14 slice 1 done: `error.rs`, `decode.rs` (attributed_text, clean_text, image_type, apple_timestamp, contact_id, valid_contact, fold_reactions, rich_link via `plist =1.9.0`, quote_text), `links.rs` (read rules, atomic 0600 write), `mod imessage;` in main.rs, `plist` in desktop/Cargo.toml. 20 tests pass. Next: `db.rs` tests (fake `Run` + macOS fixture DB through real /usr/bin/sqlite3), then the full gate (test, clippy --all-targets, fmt --check).
- 2026-12-14 slice 2 done (batch A complete): `db.rs` (sqlite3 probe + history scripts with `.print @@` markers, hex() BLOBs, hex text literals, stamp cache over chat.db / chat.db-wal / imessage.json, check/link/history/selected_guid/attachment_row, error mapping incl. EPERM) with canned-`Run` tests plus macOS fixture tests against the real /usr/bin/sqlite3. Gate in the build copy: cargo test 344 pass (39 imessage), clippy --all-targets only the existing unneeded-return warning, fmt --check clean. Next (batch B, not started): service/routes, status merge + Linux constants, GET/POST /api/messages, attachment path rules + sips cache + open, /api/target, full-disk-access, osascript send, D5 header, claim in core.rs, CLOVY_IMESSAGE_CORE switch.
