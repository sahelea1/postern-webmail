# Changelog

## 0.3.0

- Search that works. Type and the list follows. Several words must all appear, in any order; `"quotes"` keep a phrase together; `-word` excludes. Operators narrow it down: `from:`, `to:`, `cc:`, `subject:`, `body:`, `is:unread`, `is:starred`, `has:attachment`, `before:`, `after:`, `on:`, `older_than:`, `newer_than:`, `larger:`, `smaller:` (German words work too). The hits are marked in the list, a help panel under the search field lists the operators, and "All folders" searches every folder at once.
- Fixed: a search the mail server refused looked like "no results". Text with umlauts or quotes was sent in a form many IMAP servers reject; it now goes as a literal with `CHARSET UTF-8`. A refusal is reported as an error.
- Fixed: two or more words were searched as one exact phrase, so `invoice march` found nothing unless the words stood next to each other.
- Sorting. Lists are newest first by the time of arrival; before, they followed the storage order of the folder, which in imported or moved folders (Spam, Archive) could put the oldest mail on top. The sort button above the list orders a folder by date, sender, subject or size, in either direction. The default for all folders is a setting, and any folder can have its own order. Servers with `SORT` sort themselves; for the others Postern does it.
- Quick filters above the list: unread, starred, with attachments.
- The list is grouped by day (Today, Yesterday, Earlier this week, ...), which can be switched off, as can the preview line.
- Look and feel: the refresh button turns while it works; rows, the reading pane, dialogs and menus come in with small, quick movements; loading shows placeholder rows instead of a spinner. An optional background glow drifts and changes colour very slowly behind the folder list: in the theme colour, as Aurora, Sunset or Lagoon, or off. Animations can be switched off, and the system setting for reduced motion is respected.
- Keyboard: `Shift+R` refreshes. "Select all" in the selection bar.
- A connection the mail server closed in the meantime no longer fails the next request with an error: reading is tried once more on a new connection.
- A published container image: `ghcr.io/sahelea1/postern-webmail` for amd64 and arm64, so `docker compose pull` is enough to update. Building from source works as before.
- Tests: the end-to-end suite grew from 107 to 177 checks and also runs against Dovecot 2.3 in CI.

## 0.2.0

- S/MIME: sign, encrypt, or both; verify and decrypt incoming mail. Your key is imported from a .p12/.pfx file and kept sealed in the browser; certificates of other people are collected from verified signatures or imported by hand. Signatures are checked against Mozilla's roots for e-mail. Tested against OpenSSL in both directions.
- Columns: drag the edges of the folder list and the message list; arrow keys work too, a double click resets. The widths are kept per browser.
- Colour themes: eight to choose from, each in light and dark.
- Privacy: remote images ask, always or never, with a per-sender allow list; an option to prefer plain text over HTML. Decrypted mail always asks.
- Notifications: desktop notification and sound for new mail in the inbox, unread count in the tab title. The list now also refreshes while the tab is in the background.
- Settings are organised in tabs.
- Fixed: signing out took seconds. The sign-out response asked the browser to clear its cache and storage (`Clear-Site-Data`), which browsers do before going on, and which also erased the settings kept in the browser. The header is gone, the screen changes at once, and the IMAP connection is closed in the background.

## 0.1.2

- Fixed: a first start on a full disk left an empty `secret.key` behind, and every later start refused it. The key is now written to a temporary file and renamed into place, and an empty key file is replaced.

## 0.1.1

- Added `POSTERN_SERVERS_SEED`: a starter server list that is copied into the data directory on the first start only.

## 0.1.0

- First version: IMAP + SMTP and JMAP backends, web client, admin console, Docker Compose file for Traefik, Helm chart.
