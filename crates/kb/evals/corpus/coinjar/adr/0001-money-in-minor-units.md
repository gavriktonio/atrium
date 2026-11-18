# Coinjar ADR 0001: Amounts are integers in minor units

Status: Accepted (2025-01-05)

## Context
Coinjar is the household budget. Summing thousands of transactions as
binary floating point numbers drifted by cents, and the monthly totals did
not match the bank statements.

## Decision
- Every amount is a signed 64-bit integer of minor units (cents), with an
  ISO 4217 currency code next to it.
- Conversion between currencies happens only at reporting time, with the
  rate of the transaction day.

## Consequences
- Display code must format cents itself; no `f64` anywhere in the ledger.
