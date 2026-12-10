ALTER TABLE users ADD COLUMN tag_revision INTEGER NOT NULL DEFAULT 0 CHECK (tag_revision >= 0);
ALTER TABLE derived_artifacts ADD COLUMN format_version INTEGER NOT NULL DEFAULT 0 CHECK (format_version >= 0);

CREATE TRIGGER tags_revision_insert AFTER INSERT ON tags
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1 WHERE user_id = NEW.user_id;
END;

CREATE TRIGGER tags_revision_update AFTER UPDATE ON tags
WHEN OLD.tag_id IS NOT NEW.tag_id OR OLD.user_id IS NOT NEW.user_id
     OR OLD.name IS NOT NEW.name OR OLD.created_at IS NOT NEW.created_at
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1 WHERE user_id IN (OLD.user_id, NEW.user_id);
END;

CREATE TRIGGER tags_revision_delete AFTER DELETE ON tags
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1 WHERE user_id = OLD.user_id;
END;

CREATE TRIGGER tagged_papers_revision_insert AFTER INSERT ON tagged_papers
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1
    WHERE user_id = (SELECT user_id FROM tags WHERE tag_id = NEW.tag_id);
END;

CREATE TRIGGER tagged_papers_revision_update AFTER UPDATE ON tagged_papers
WHEN OLD.tag_id IS NOT NEW.tag_id OR OLD.paper_id IS NOT NEW.paper_id OR OLD.added_at IS NOT NEW.added_at
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1 WHERE user_id IN (
        SELECT user_id FROM tags WHERE tag_id IN (OLD.tag_id, NEW.tag_id)
    );
END;

-- On tag deletion the owner is recorded by the tags trigger. On paper deletion
-- the tag row is still present and its owner is recorded here.
CREATE TRIGGER tagged_papers_revision_delete AFTER DELETE ON tagged_papers
BEGIN
    UPDATE users SET tag_revision = tag_revision + 1
    WHERE user_id = (SELECT user_id FROM tags WHERE tag_id = OLD.tag_id);
END;
