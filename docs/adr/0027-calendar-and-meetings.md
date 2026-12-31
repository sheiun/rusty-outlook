---
status: Accepted
date: 2026-12-28
---

# Plan and answer meetings in local time

## Context

The calendar showed UTC and could only create private events. An invitation in the
Inbox looked like ordinary mail. Choosing a room meant leaving the app.

## Decision

- Show and accept local times. Send the Exchange name of the local time zone, or UTC
  when the zone has none.
- Read meeting fields of invitations, cancellations and answers with the conversation.
  An invitation can be answered there. The answer goes to the organizer, as in the
  calendar.
- Look up people, rooms, availability and event details on a second queue. These reads
  never replace displayed work, and a refusal does not end the session. Names are sent
  after a pause in typing. Results stay in memory.
- Take rooms from the organization's "All Rooms" address list, because the room list
  service failed for this tenant.
- Anything that reaches other people is shown for a last look before it is sent. A
  private event is created directly.
- Open Teams links in Rusty Teams when it is installed, by starting it with `--join`.
  It joins at once with its last microphone and camera settings, so the button says so.
  The browser stays available. There is no other coupling between the two apps.
- Remind of events with a system notification at the time set in Outlook. Closing the
  window hides a connected app, so that reminders and new mail continue. Quit ends it.

## Consequences

A meeting cannot be changed or cancelled here yet, and series are not created. An
unfinished answer or invitation is uncertain when the connection fails and is not
repeated.
