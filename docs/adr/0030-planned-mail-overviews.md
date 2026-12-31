---
status: Accepted
date: 2026-12-29
---

# Make overviews of new mail at planned times

## Context

An overview of all new mail twice a day saves reading it piece by piece. ADR 0029 lets text leave the
app only after a click, which a planned overview cannot wait for.

## Decision

- Overviews are off until they are turned on. The switch says that new mail then goes to
  the chosen program and its AI service without asking each time. Signing out turns them off.
- Make one at 08:30 and 17:30 local time while the app runs, hidden or not. A missed time
  is made up once, at the next start. It covers mail since the previous one, at most 14 days.
- Read all folders except Sent, Drafts, Deleted, Junk and system folders. Pass on the new
  messages of Inbox conversations, and only sender, subject and preview from other folders.
  Reading does not mark mail as read.
- Run the program as in ADR 0029, without tools. It answers in lines that refer to numbered
  mail. The app drops invented numbers, shows the real sender and subject below each line,
  and lists what the answer left out.
- Keep the last ten in the encrypted store, which is cleared with the mailbox. Settings
  hold only the time covered. A notification has counts and no mail content.

## Consequences

The app has to be running and connected at the planned time. An expired session clears
earlier overviews together with the cached mailbox. Limits on size are reported below the
overview instead of being silent.
