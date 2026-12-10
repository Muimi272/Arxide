//! User-scoped profile and tag queries.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{AppError, Result};

use super::{Db, unix_now};

pub(crate) struct AccountProfile {
    pub username: String,
    pub email: Option<String>,
    pub tags: Vec<TagCount>,
}

pub(crate) struct TagCount {
    pub name: String,
    pub count: i64,
}

pub(crate) fn profile(db: &Db, user_id: i64) -> Result<Option<AccountProfile>> {
    db.read_snapshot(|connection| {
        let user = connection
            .query_row(
                "SELECT username, email FROM users WHERE user_id = ?1",
                [user_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((username, email)) = user else {
            return Ok(None);
        };
        Ok(Some(AccountProfile {
            username,
            email,
            tags: tags_for_user(connection, user_id)?,
        }))
    })
}

pub(crate) fn tags_for_user(connection: &Connection, user_id: i64) -> Result<Vec<TagCount>> {
    let mut query = connection.prepare_cached(
        "SELECT t.name, count(tp.paper_id) FROM tags t LEFT JOIN tagged_papers tp ON tp.tag_id = t.tag_id
         WHERE t.user_id = ?1 GROUP BY t.tag_id ORDER BY t.name",
    )?;
    Ok(query
        .query_map([user_id], |row| {
            Ok(TagCount {
                name: row.get(0)?,
                count: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn add_tag(connection: &Connection, user_id: i64, id: &str, tag: &str) -> Result<()> {
    let paper_id = paper_id(connection, id)?;
    let now = unix_now();
    let tag_id: i64 = match find_tag(connection, user_id, tag)? {
        Some(tag_id) => tag_id,
        None => connection.query_row(
            "INSERT INTO tags (user_id, name, created_at) VALUES (?1, ?2, ?3) RETURNING tag_id",
            params![user_id, tag, now],
            |row| row.get(0),
        )?,
    };
    connection.execute(
        "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(tag_id, paper_id) DO NOTHING",
        params![tag_id, paper_id, now],
    )?;
    Ok(())
}

pub(crate) fn remove_tagged_paper(
    connection: &Connection,
    user_id: i64,
    id: &str,
    tag: &str,
) -> Result<()> {
    let paper_id = paper_id(connection, id)?;
    let Some(tag_id) = find_tag(connection, user_id, tag)? else {
        return Ok(());
    };
    let removed = connection.execute(
        "DELETE FROM tagged_papers WHERE tag_id = ?1 AND paper_id = ?2",
        [tag_id, paper_id],
    )?;
    if removed == 0 {
        return Ok(());
    }
    connection.execute(
        "DELETE FROM tags WHERE tag_id = ?1 AND user_id = ?2
         AND NOT EXISTS (SELECT 1 FROM tagged_papers WHERE tag_id = ?1)",
        [tag_id, user_id],
    )?;
    Ok(())
}

pub(crate) fn remove_tag(connection: &Connection, user_id: i64, tag: &str) -> Result<()> {
    connection.execute(
        "DELETE FROM tags WHERE user_id = ?1 AND name = ?2",
        params![user_id, tag],
    )?;
    Ok(())
}

pub(crate) fn save_email(connection: &Connection, user_id: i64, email: Option<&str>) -> Result<()> {
    connection.execute(
        "UPDATE users SET email = ?2, last_active_at = ?3 WHERE user_id = ?1",
        params![user_id, email, unix_now()],
    )?;
    Ok(())
}

fn find_tag(connection: &Connection, user_id: i64, tag: &str) -> Result<Option<i64>> {
    Ok(connection
        .query_row(
            "SELECT tag_id FROM tags WHERE user_id = ?1 AND name = ?2",
            params![user_id, tag],
            |row| row.get(0),
        )
        .optional()?)
}

fn paper_id(connection: &Connection, id: &str) -> Result<i64> {
    connection
        .query_row(
            "SELECT paper_id FROM papers WHERE arxiv_id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::not_found("That arXiv paper is unavailable."))
}
