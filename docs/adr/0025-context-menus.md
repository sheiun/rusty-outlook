---
status: Accepted
date: 2026-12-28
---

# Offer commands in system context menus

## Context

Right-clicking did nothing in the reader. Over a formatted message the page's own
menu was usually empty, because its navigation commands are removed.

## Decision

- On macOS, open an `NSMenu` for conversations, messages, attachments, folders,
  draft fields, search and calendar events. A menu drawn by GPUI would be hidden
  behind web views.
- Add the message commands to a web view's menu below Copy, Look Up and Translate.
- Repeat only commands the window already has, and copying text. A right-click does
  not open, select or mark a conversation. Its row is outlined while the menu is open.
- Bind commands to identifiers. Drop them if the session changed meanwhile. A write
  replaces a read in progress, never another write.
- **Move to** names its destination, so choosing it is the confirmation. **Move…** in
  the toolbar still asks.
- Calendar menus show and copy. They never answer an invitation.

## Consequences

Linux keeps the visible buttons only. Window updates pause while a menu is open.
