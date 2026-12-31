---
status: Accepted
date: 2026-12-28
---

# Announce new Inbox mail by polling

## Context

The reader refreshed only the displayed folder and said nothing about new mail.
Outlook's push channel is only partly understood, while the list read is verified.
A brief network loss also ended the session, so any background check would stop
after the computer slept.

## Decision

- While idle, read the first Inbox page every 60 seconds with the existing
  `FindConversation` operation and identity check, whatever folder is displayed.
- Announce a conversation when its server time is newer than everything seen before
  and it is unread. Mail present at connection, read elsewhere, moved back or sorted
  into other folders by rules stays quiet.
- Use GPUI's system notifications with sender and subject only. The
  system stores notifications outside the protected cache, so leave out message text.
  Up to three arrivals get their own notification and more share one.
- A click opens the conversation. An open draft is kept. Sign-out removes delivered
  notifications. Say so when a session ends and mail is no longer checked.
- Ask the system not to slow the hidden app. The computer still sleeps as usual.
- Amend [ADR 0007](0007-independent-read-checks.md): when an identity check cannot
  reach the server, keep the last view, marked offline, and check again. A changed
  identity, denial or expiry still clears the session.

## Consequences

Notices can be a minute late and need the app to be running. Closing the window
quits it. Two small requests per minute continue while it is hidden. Notifications
are silent. Only macOS was tested.
