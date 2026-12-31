---
status: Accepted
date: 2026-12-28
---

# Show formatted mail in an isolated system web view

## Context

[ADR 0009](0009-inert-message-text.md) shows live mail as plain text. Tables,
colors, embedded pictures and labeled links are lost, which makes ordinary work
mail hard to read. The native renderer from
[ADR 0019](0019-inert-rich-mail-showcase.md) covers only a few structures.

## Decision

On macOS, amend ADR 0003 and ADR 0009 for the reading pane:

- Keep requesting plain text first. Search, replies, drafts, the mailbox model
  and both local stores use only that text. Read formatted bodies afterwards with
  a separate `GetItem`, in memory, for the open conversation.
- Rebuild each body in the Rust web adapter without active elements, event
  handlers, link hints or unknown addresses. Display it in a `WKWebView` with
  content JavaScript off, a nonpersistent data store and a policy allowing only
  inline styles and embedded pictures. Refuse every navigation.
- Load embedded pictures through the attachment service, only when the body
  references them. Detect the type from the content and exclude vector images.
- Contact a sender's server only after **Load remote pictures** for one message.
- Send clicked links to the existing destination prompt. A label can hide its
  destination, so also accept HTTP, ports and local hosts there for intranet
  links. Reject credentials.
- Drafts, protected messages, failures and other platforms keep the text view.
  A refused formatted read never ends the session.

## Consequences

Sender markup now reaches WebKit in its sandboxed content process. A content
policy does not stop connection hints, so removing `link` elements is part of the
network boundary. WebKit also connects to a clicked address before asking whether
to follow it, so pages carry destinations under a private scheme. The [web view test](../../crates/app/tests/webmail.rs) counts
real connections for cleaned and uncleaned mail. Dark mode reverses light mail,
and **Original colors** restores it. Linux needs its own isolated renderer.
