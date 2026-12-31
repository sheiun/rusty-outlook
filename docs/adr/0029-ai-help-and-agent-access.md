---
status: Accepted
date: 2026-12-28
---

# Offer AI help without giving AI control

## Context

Mail is written by strangers and can contain instructions for a model. A model that
reads mail and can also act could be made to leak or send it.

## Decision

- Help in the window runs a program that is already signed in on this computer: Claude
  Code, directly or through CCS. The user chooses it once. Text goes to it only after a
  click on a command, and the choice explains where the text goes.
  [ADR 0030](0030-planned-mail-overviews.md) adds planned overviews as an exception.
- Run it without tools, MCP servers, hooks, saved sessions or a project directory. Its
  first message has to confirm that. Otherwise stop it and show nothing. Codex is left
  out until the same can be confirmed for it.
- Mail is passed as marked data on standard input. An answer is only shown. Using it as
  a reply or as new wording is another click, and sending stays separate.
- Local agents can connect over MCP. Access is off until it is turned on under Account,
  the title bar shows it, and signing out turns it off.
- `--mcp` is a small process that translates between MCP and a socket in the private
  runtime directory. No network port and no token exist. The app answers.
- Agents can read mail, calendar, people, rooms and availability. They can open a draft
  or fill in a meeting. There is no tool that sends, deletes, moves, marks or answers,
  and no setting that adds one. Reading does not mark mail as read.

## Consequences

Any program of the same user can connect while access is on. What an agent reads leaves
the computer under that agent's own terms. An unfinished draft or form blocks a new
proposal instead of being replaced.
