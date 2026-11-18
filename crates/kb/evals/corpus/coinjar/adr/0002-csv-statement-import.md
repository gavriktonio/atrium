# Coinjar ADR 0002: Import bank statements from CSV exports

Status: Superseded by [ADR 0003](0003-psd2-aggregator.md) (2026-03-22)

## Context
We need the transactions from two current accounts and a credit card.

## Decision
- Once a month, download a CSV export from each bank's website and drop it
  into the inbox folder.
- One parser per bank maps columns to the ledger.

## Consequences
- Every bank changed its CSV layout at least once a year and the parser
  broke.
- Nobody remembered to download the exports, so the budget was always a
  month behind.
