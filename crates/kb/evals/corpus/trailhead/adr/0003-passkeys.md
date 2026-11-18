# Trailhead ADR 0003: Passkeys and email links for accounts

Status: Accepted (2025-11-02)

## Context
Hikers sign up at the trailhead with cold fingers and bad reception. Typing
and remembering yet another secret is the main reason people abandon the
sign-up screen.

## Decision
- Accounts use passkeys (WebAuthn) as the main credential.
- A one-time link sent by email is the fallback on devices without passkey
  support.
- There is no password field anywhere.

## Consequences
- Support has to explain passkeys to some users.
