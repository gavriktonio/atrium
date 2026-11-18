-- Knowledge documents' structure (ADR 0040): where a document sits (its
-- source, breadcrumb path and parent), what it is (a page or a database
-- row) and its database properties, so documents can be filtered and
-- listed without parsing `kb_documents.metadata`; and the document's own
-- body, so it can be read back whole (chunks overlap and carry no body).
--
-- Both tables are written by `Kb::upsert` from well-known keys of the
-- document's metadata (see `meta.rs`).

CREATE TABLE kb_document_meta (
    document_id    TEXT PRIMARY KEY,
    account        TEXT,
    page_id        TEXT,
    source_id      TEXT,
    source_name    TEXT,
    -- `page` or `row`; NULL for documents that are neither.
    kind           TEXT,
    parent_id      TEXT,
    -- JSON array of titles, from the source's root down to the document.
    path           TEXT NOT NULL DEFAULT '[]',
    -- The path lower-cased and joined with U+001F, for prefix matches and
    -- ordering (a parent sorts before its children).
    path_key       TEXT NOT NULL DEFAULT '',
    database_id    TEXT,
    database_name  TEXT,
    -- The path and a compact property header: embedded and keyword-
    -- searched with every chunk, never shown as the body.
    context        TEXT NOT NULL DEFAULT '',
    -- The document's body as upserted; NULL for documents indexed before
    -- this migration (they are rendered again).
    body           TEXT
);
CREATE INDEX kb_document_meta_source ON kb_document_meta (source_id, path_key);
CREATE INDEX kb_document_meta_parent ON kb_document_meta (parent_id);
CREATE INDEX kb_document_meta_page ON kb_document_meta (page_id);
CREATE INDEX kb_document_meta_path ON kb_document_meta (path_key);

-- One row per property value (a multi-select has several).
CREATE TABLE kb_properties (
    document_id  TEXT NOT NULL,
    ord          INTEGER NOT NULL,
    name         TEXT NOT NULL,
    name_key     TEXT NOT NULL,
    value        TEXT NOT NULL,
    value_key    TEXT NOT NULL,
    PRIMARY KEY (document_id, ord)
);
CREATE INDEX kb_properties_lookup ON kb_properties (name_key, value_key);

INSERT INTO kb_document_meta (document_id, account, page_id)
SELECT id, json_extract(metadata, '$.account'), json_extract(metadata, '$.page_id')
FROM kb_documents;
