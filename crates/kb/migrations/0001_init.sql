-- Knowledge base: documents, chunks, FTS5 index and an embedding cache.
-- Vector tables (vec0) are per embedding space and created at runtime,
-- because their dimension depends on the configured model (kb_spaces).

CREATE TABLE kb_documents (
    id          TEXT PRIMARY KEY,
    source      TEXT NOT NULL,
    title       TEXT NOT NULL,
    url         TEXT,
    project     TEXT,
    updated_at  TEXT NOT NULL,
    metadata    TEXT NOT NULL DEFAULT '{}',
    -- sha256 of source, title, project and body: skip re-chunking when equal.
    body_hash   TEXT NOT NULL,
    indexed_at  TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX kb_documents_source ON kb_documents (source);
CREATE INDEX kb_documents_project ON kb_documents (project);

CREATE TABLE kb_chunks (
    id            INTEGER PRIMARY KEY,
    document_id   TEXT NOT NULL REFERENCES kb_documents (id) ON DELETE CASCADE,
    ord           INTEGER NOT NULL,
    heading       TEXT NOT NULL DEFAULT '',
    text          TEXT NOT NULL,
    -- sha256 of the embedded text (title, heading, chunk text).
    content_hash  TEXT NOT NULL,
    UNIQUE (document_id, ord)
);
CREATE INDEX kb_chunks_hash ON kb_chunks (content_hash);

-- rowid = kb_chunks.id
CREATE VIRTUAL TABLE kb_fts USING fts5 (
    title, heading, text,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TABLE kb_spaces (
    space       TEXT PRIMARY KEY,
    dimensions  INTEGER NOT NULL,
    vec_table   TEXT NOT NULL UNIQUE,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Vectors by (space, content hash): unchanged text is never re-embedded.
CREATE TABLE kb_embeddings (
    space         TEXT NOT NULL,
    content_hash  TEXT NOT NULL,
    vector        BLOB NOT NULL,
    PRIMARY KEY (space, content_hash)
);
