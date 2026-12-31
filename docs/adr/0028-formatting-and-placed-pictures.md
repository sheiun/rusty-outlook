---
status: Accepted
date: 2026-12-28
---

# Format typed text and place pictures in it

## Context

[ADR 0023](0023-responses-keep-the-original-format.md) keeps only plain typed text in the
marked block of a formatted message.

## Decision

- Keep bold, italic, underline and strikethrough beside the text as ranges. Write them
  as `b`, `i`, `u` and `s`, and read their usual equivalents. Any other element in the
  block still means that another program edited it.
- A pasted picture is an inline attachment. Its name in brackets stands for it in the
  editor and is one unit for the caret, deletion and undo. Only names this app makes
  become pictures.
- Save the text first, then add missing pictures and remove those no longer in the text.
  Sending waits until both agree, so that no hidden file is sent.
- Prefer text when the clipboard has text and a picture, as with a copied table.
- Dropped or pasted files become attachments. Folders and links are refused.
- On macOS, every new message in a live mailbox is formatted. This extends
  [ADR 0026](0026-outlook-signatures.md). Plain-text responses attach a pasted picture.

## Consequences

The editor shows small copies of pictures above the text, not inside it. A pasted
picture is stored unencrypted in the private viewing directory until the next start.
