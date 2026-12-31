---
status: Accepted
date: 2026-12-28
---

# Keep the original format in responses

## Context

Replies quoted the original as plain text. Tables, colors and embedded pictures
were lost for every later reader of the conversation, unlike replies from Outlook.

## Decision

On macOS, amend [ADR 0022](0022-formatted-mail-in-system-web-view.md) for replies
and forwards in a verified live mailbox:

- Create the draft with `NewBodyContent` as HTML and let Exchange add the original
  below it. The editor stays plain text. Its escaped text lives in one marked `div`.
- Read the draft back complete and unfiltered. Each save replaces only the contents
  of that block and returns every other byte.
- After each write, require the same typed text, the same text and embedded pictures
  in the original, and the same attachments. Otherwise the draft is blocked.
- Accept the block only when nothing visible comes before it and it holds only text
  and line breaks. Quoted blocks from earlier replies and drafts formatted elsewhere
  use the text editor.
- Sending submits the verified stored body and does not write a body again.
- Pictures inside the original need no review. Regular inherited files still do.
- Above 1.5 MB, write nothing and quote the original as text. **Edit as text** makes
  the same change before the first save.

## Consequences

The original is untrusted markup that passes through unchanged, as in Outlook. It is
displayed only through the page builder of ADR 0022. The `div` identifier is visible
in the source of sent mail. New messages, other platforms and the demo keep plain
text. The typed text has no rich formatting.
