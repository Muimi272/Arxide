-- Support deterministic reuse of an existing author during corpus writes.
-- Shared display values do not identify an author, so the index is non-unique.
CREATE INDEX authors_display_search_idx ON authors (display_name, search_name);
