---
status: Accepted
date: 2026-12-28
---

# Use the signatures kept by Outlook

## Context

New messages and responses had no signature. Outlook keeps signatures and the
default for each kind of message with the account, not on the device.

## Decision

- After the Inbox is shown, read the default names for new messages and responses,
  then each named signature. Never write them. Without a readable default, compose
  without a signature. Changes made in Outlook appear after the next connection.
- On macOS, in a verified live mailbox, keep the signature's markup in its own marked
  `div` between the typed text and the original. This extends
  [ADR 0023](0023-responses-keep-the-original-format.md) to new messages that have a
  signature. Elsewhere, insert its plain text into the message.
- Remove active elements and event attributes, and balance the markup, before use.
  A signature with a picture that is not on the web uses its plain text, since the
  picture would have to be uploaded with each message.
- After each write, require the same signature text, in addition to the checks of
  ADR 0023. A signature never counts as the original. One inside a quoted message
  belongs to that message.
- **Remove signature** and **Add signature** apply to the open draft only. Votes
  start without a signature.

## Consequences

The signature can be edited only in Outlook. Its `div` identifier is visible in the
source of sent mail. New messages with a signature are stored as HTML.
