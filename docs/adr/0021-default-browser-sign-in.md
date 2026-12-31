---
status: Accepted
date: 2026-12-23
---

# Sign in with the default browser program

## Context

[ADR 0016](0016-native-rust-http-and-token-vault.md) uses a temporary browser to
capture the OAuth callback and session cookies. Only Chrome and Chromium were
supported, so a Firefox-family default browser was ignored.

## Decision

- On macOS ask Launch Services for the default browser. Use it when it is a
  known Chromium or Firefox-family app, else the first supported one in
  `/Applications`. On Linux, Firefox is a fallback after Chrome and Chromium.
- Drive the Firefox family over WebDriver BiDi on a random loopback port.
  Chromium keeps its inherited DevTools pipe.
- Share only the program. Both engines use a disposable profile and the same
  document policy. The callback is captured before it reaches Outlook.

## Consequences

Existing sign-ins, extensions and saved passwords are not available. Unlike the
pipe, the BiDi port is visible to other local processes until the app claims the
browser's only session. Safari cannot be used and falls back.
