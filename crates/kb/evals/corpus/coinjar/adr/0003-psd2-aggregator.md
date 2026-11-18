# Coinjar ADR 0003: Pull transactions daily through a PSD2 aggregator

Status: Accepted (2026-03-22). Supersedes [ADR 0002](0002-csv-statement-import.md).

## Context
Manual statement downloads were forgotten and the per-bank parsers broke
whenever a layout changed.

## Decision
- Connect each account once through a PSD2 account-information aggregator.
  Coinjar fetches new transactions every morning over its API.
- Consent has to be renewed every 180 days; Coinjar reminds us two weeks
  ahead.
- The aggregator gets read-only access; it can never initiate payments.

## Consequences
- Transactions are at most a day old.
- Older history (before consent) is still imported once from files.
