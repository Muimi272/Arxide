-- Arxide phase 1 full text index.
--
-- Standalone FTS5 table (not contentless, not external content) so that
-- documents can be read back for auditing. `rowid` equals `papers.paper_id`.
-- Forward-only migration: never edit a released file.

CREATE VIRTUAL TABLE paper_fts USING fts5(
    title,
    authors,
    abstract,
    categories,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);
