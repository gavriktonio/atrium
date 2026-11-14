//! The suggestions table from before inbox items (ADR 0030). Its rows were
//! copied into `inbox_items` by `inbox/0002_from_suggestions`; it stays,
//! unused, until the `suggestions.*` aliases go and a later migration drops
//! it.

use atrium_store::Migration;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "suggestions/0001_init",
        sql: "CREATE TABLE suggestions (
              id TEXT PRIMARY KEY,
              client_id TEXT UNIQUE,
              status TEXT NOT NULL,
              body TEXT NOT NULL,
              guess TEXT,
              accepted_draft TEXT,
              outbox_id INTEGER REFERENCES outbox (id),
              result TEXT,
              created_at TEXT NOT NULL,
              decided_at TEXT
          );
          CREATE INDEX suggestions_status ON suggestions (status, created_at);",
    },
    // Who accepted or dismissed it: an API token's name.
    Migration {
        name: "suggestions/0002_decided_by",
        sql: "ALTER TABLE suggestions ADD COLUMN decided_by TEXT;",
    },
];
