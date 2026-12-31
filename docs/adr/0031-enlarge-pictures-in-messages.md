---
status: Accepted
date: 2026-12-31
---

# Enlarge pictures in messages

## Context

Pictures in a message are narrowed to the reading pane, which makes screenshots hard to
read. Pages run no scripts, so they cannot react to a click themselves.

## Decision

- After a click without a drag, the app asks the page which picture is at that point. A
  linked picture stays a link, and pictures under 16 pixels are ignored.
- Write the picture to the private viewing folder of attachments, under a name chosen by
  its content, and open the existing preview over the whole window. Vector images are refused.
- A click on a preview switches between fitting the window and actual size. Attachment
  previews start in the reading pane and enlarge the same way. Escape closes them.
- A picture loaded from a sender's server is not requested again. Its address goes to the
  link prompt.

## Consequences

An enlarged picture is stored unencrypted until the next launch or sign-out, like an
attachment that was opened. Quoted mail in a draft does not enlarge pictures.
