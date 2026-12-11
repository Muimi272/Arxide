//! Leased, idempotent SMTP deliveries with conservative recovery.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tokio::sync::watch;

use crate::config::Config;
use crate::db::{BlockingGate, Db, unix_now};
use crate::domain::user::valid_email;
use crate::recommend::DigestPaper;
use crate::{AppError, Result};

use super::smtp::{DELIVERY_LIMIT_SECONDS, Delivery, Sender, Smtp};
use super::{RetryReport, Window, render};

const LEASE_SECONDS: i64 = 60;

pub(super) enum Enqueue {
    Created,
    Existing,
    InvalidRecipient,
}

pub(super) fn enqueue(
    connection: &Connection,
    user_id: i64,
    window: Window,
    papers: &[DigestPaper],
    now: i64,
) -> Result<Enqueue> {
    if !recipient(connection, user_id)?
        .as_deref()
        .is_some_and(valid_email)
    {
        return Ok(Enqueue::InvalidRecipient);
    }
    let snapshot = serde_json::to_string(papers)
        .map_err(|_| AppError::internal("encode the digest snapshot"))?;
    let inserted = connection.execute(
        "INSERT INTO mail_digest_jobs (user_id, window_start, window_end, papers_json, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?5) ON CONFLICT (user_id, window_start, window_end) DO NOTHING",
        params![user_id, window.from, window.to, snapshot, now],
    )?;
    Ok(if inserted == 0 {
        Enqueue::Existing
    } else {
        Enqueue::Created
    })
}

pub(super) fn retry(connection: &Connection, job_id: i64, now: i64) -> Result<RetryReport> {
    // Earlier v7 candidates stored ambiguous transfer rejections as failures.
    let ambiguous = connection.execute(
        "UPDATE mail_digest_jobs SET state = 'unknown', error_code = 'smtp_transfer_unknown', updated_at = ?2
         WHERE job_id = ?1 AND state = 'failed' AND error_code = 'smtp_rejected'",
        params![job_id, now],
    )?;
    if ambiguous != 0 {
        return Ok(RetryReport {
            job_id,
            status: "delivery_unknown",
        });
    }
    let changed = connection.execute(
        "UPDATE mail_digest_jobs SET state = 'queued', error_code = NULL, updated_at = ?2
         WHERE job_id = ?1 AND state = 'failed'",
        params![job_id, now],
    )?;
    let status = if changed > 0 {
        "queued"
    } else {
        let state: Option<String> = connection
            .query_row(
                "SELECT state FROM mail_digest_jobs WHERE job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .optional()?;
        match state.as_deref() {
            None => "not_found",
            Some("sent") => "already_sent",
            Some("unknown") => "delivery_unknown",
            Some(_) => "already_active",
        }
    };
    Ok(RetryReport { job_id, status })
}

fn recipient(connection: &Connection, user: i64) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT email FROM users WHERE user_id = ?1",
            [user],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

struct Job {
    id: i64,
    attempt: i64,
    recipient: Option<String>,
    snapshot: String,
    window: Window,
}

fn recover(connection: &Connection, now: i64) -> Result<usize> {
    Ok(connection.execute(
        "UPDATE mail_digest_jobs SET state = 'unknown', error_code = 'lease_expired', lease_until = NULL, updated_at = ?1
         WHERE state = 'sending' AND lease_until <= ?1", [now],
    )?)
}

fn claim(connection: &Connection, now: i64) -> Result<Option<Job>> {
    let row = connection.query_row(
        "UPDATE mail_digest_jobs SET state = 'sending', attempts = attempts + 1, lease_until = ?1,
           updated_at = ?2 WHERE job_id = (SELECT job_id FROM mail_digest_jobs WHERE state = 'queued' ORDER BY job_id LIMIT 1)
         RETURNING job_id, attempts, user_id, window_start, window_end, papers_json",
        params![now.saturating_add(LEASE_SECONDS), now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    ).optional()?;
    let Some((id, attempt, user, from, to, snapshot)) = row else {
        return Ok(None);
    };
    Ok(Some(Job {
        id,
        attempt,
        recipient: recipient(connection, user)?,
        snapshot,
        window: Window { from, to },
    }))
}

fn complete(
    connection: &Connection,
    id: i64,
    attempt: i64,
    delivery: Delivery,
    now: i64,
) -> Result<bool> {
    let (state, code) = delivery_status(delivery);
    let changed = connection.execute(
        "UPDATE mail_digest_jobs SET state = ?1, error_code = ?2, lease_until = NULL, updated_at = ?3
         WHERE job_id = ?4 AND attempts = ?5 AND state = 'sending' AND lease_until > ?3",
        params![state, code, now, id, attempt],
    )?;
    Ok(changed != 0)
}

fn delivery_status(delivery: Delivery) -> (&'static str, Option<&'static str>) {
    match delivery {
        Delivery::Sent => ("sent", None),
        Delivery::Failed(code) => ("failed", Some(code)),
        Delivery::Unknown(code) => ("unknown", Some(code)),
    }
}

async fn poll(db: Arc<Db>, gate: &BlockingGate, sender: &dyn Sender) -> Result<()> {
    let lock_db = db.clone();
    let Some(job) = gate
        .run(move || {
            let queued = lock_db.read_snapshot(|connection| {
                Ok(connection.query_row(
                    "SELECT EXISTS (SELECT 1 FROM mail_digest_jobs WHERE state = 'queued')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?)
            })?;
            if queued {
                lock_db.write_tx(|conn| claim(conn, unix_now()))
            } else {
                Ok(None)
            }
        })
        .await?
    else {
        return Ok(());
    };
    let delivery = match job
        .recipient
        .as_deref()
        .filter(|address| valid_email(address))
    {
        Some(address) => {
            let html = serde_json::from_str::<Vec<DigestPaper>>(&job.snapshot)
                .ok()
                .and_then(|papers| render(job.window, &papers).ok());
            if let Some(html) = html {
                let lock_db = db.clone();
                let (id, attempt) = (job.id, job.attempt);
                let live = gate.run(move || lock_db.read_snapshot(|connection| {
                    Ok(connection.query_row("SELECT EXISTS (SELECT 1 FROM mail_digest_jobs
                        WHERE job_id = ?1 AND attempts = ?2 AND state = 'sending' AND lease_until > ?3)",
                        params![id, attempt, unix_now().saturating_add(DELIVERY_LIMIT_SECONDS + 1)], |row| row.get::<_, bool>(0))?)
                })).await?;
                if !live {
                    return Ok(());
                }
                sender.send(address, html).await
            } else {
                Delivery::Failed("invalid_message")
            }
        }
        None => Delivery::Failed("invalid_recipient"),
    };
    let (id, attempt) = (job.id, job.attempt);
    let committed = gate
        .run(move || {
            db.write_tx(|connection| complete(connection, id, attempt, delivery, unix_now()))
        })
        .await?;
    let (state, code) = delivery_status(delivery);
    tracing::info!(
        job_id = id,
        state,
        code,
        committed,
        "mail delivery finished"
    );
    Ok(())
}

pub(crate) async fn run(config: Arc<Config>, db: Arc<Db>, mut stop: watch::Receiver<bool>) {
    let sender = Smtp::configure(&config);
    let gate = BlockingGate::new(1);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let mut upkeep = tokio::time::interval(Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    upkeep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = upkeep.tick() => {
                let recovery_db = db.clone();
                match gate.run(move || {
                    let now = unix_now();
                    let expired = recovery_db.read_snapshot(|connection| Ok(connection.query_row(
                        "SELECT EXISTS (SELECT 1 FROM mail_digest_jobs WHERE state = 'sending' AND lease_until <= ?1)", [now], |row| row.get::<_, bool>(0),
                    )?))?;
                    if expired { recovery_db.write_tx(|conn| recover(conn, now)) } else { Ok(0) }
                }).await {
                    Ok(0) => {},
                    Ok(unknown) => tracing::warn!(unknown, "mail delivery leases recovered"),
                    Err(error) => tracing::warn!(code = error.code(), "mail recovery failed"),
                }
            }
            _ = tick.tick(), if sender.is_some() => {
                let sender = sender.as_ref().expect("configured sender");
                if let Err(error) = poll(db.clone(), &gate, sender).await {
                    tracing::warn!(code = error.code(), "mail worker failed");
                }
            }
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Counts {
    pub queued: i64,
    pub sending: i64,
    pub sent: i64,
    pub failed: i64,
    pub unknown: i64,
}

pub(crate) fn counts(connection: &Connection) -> Result<Counts> {
    Ok(connection.query_row(
        "SELECT count(*) FILTER (WHERE state = 'queued'), count(*) FILTER (WHERE state = 'sending'),
            count(*) FILTER (WHERE state = 'sent'), count(*) FILTER (WHERE state = 'failed'),
            count(*) FILTER (WHERE state = 'unknown') FROM mail_digest_jobs",
        [], |row| Ok(Counts { queued: row.get(0)?, sending: row.get(1)?, sent: row.get(2)?, failed: row.get(3)?, unknown: row.get(4)? }),
    )?)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;

    use super::*;

    struct Fake {
        replies: Mutex<VecDeque<Delivery>>,
        calls: Mutex<usize>,
    }

    impl Sender for Fake {
        fn send<'a>(
            &'a self,
            to: &'a str,
            html: String,
        ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>> {
            assert_eq!(to, "synthetic-recipient@example.test");
            assert!(html.contains("https://arxiv.org/abs/hep-th/9901001"));
            assert!(!html.contains(to));
            *self.calls.lock().unwrap() += 1;
            Box::pin(async { self.replies.lock().unwrap().pop_front().unwrap() })
        }
    }

    #[tokio::test]
    async fn delivery_fences_success_ambiguity_and_lease_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open_path(&dir.path().join("test.db"), 2).unwrap());
        db.migrate().unwrap();
        let document = [DigestPaper {
            arxiv_id: "hep-th/9901001".to_owned(),
            title: "Synthetic paper".to_owned(),
        }];
        let create = |number| {
            db.write_tx(|connection| {
                let window = Window {
                    from: number,
                    to: number + 1,
                };
                assert!(matches!(
                    enqueue(connection, 1, window, &document, 1)?,
                    Enqueue::Created
                ));
                assert!(matches!(
                    enqueue(connection, 1, window, &document, 1)?,
                    Enqueue::Existing
                ));
                Ok(())
            })
            .unwrap()
        };
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (user_id, issuer, subject, username, email, created_at)
               VALUES (1, 'test', 'one', 'one', 'synthetic-recipient@example.test', 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let fake = Fake {
            replies: Mutex::new(VecDeque::from([
                Delivery::Failed("smtp_auth_failed"),
                Delivery::Sent,
                Delivery::Unknown("smtp_transfer_unknown"),
            ])),
            calls: Mutex::new(0),
        };
        let gate = BlockingGate::new(1);
        create(1);
        poll(db.clone(), &gate, &fake).await.unwrap();
        assert_eq!(db.read(counts).unwrap().failed, 1);
        let retry_state = |id| {
            db.write_tx(|connection| Ok(retry(connection, id, unix_now())?.status))
                .unwrap()
        };
        let first_id: i64 = db
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT job_id FROM mail_digest_jobs WHERE window_start = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(retry_state(first_id), "queued");
        poll(db.clone(), &gate, &fake).await.unwrap();
        assert_eq!(retry_state(first_id), "already_sent");

        create(2);
        let second_id: i64 = db
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT job_id FROM mail_digest_jobs WHERE window_start = 2",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        poll(db.clone(), &gate, &fake).await.unwrap();
        assert_eq!(retry_state(second_id), "delivery_unknown");
        create(3);
        let third_id: i64 = db
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT job_id FROM mail_digest_jobs WHERE window_start = 3",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        db.write_tx(|connection| {
            let job = claim(connection, 0)?.unwrap();
            assert_eq!(job.id, third_id);
            assert!(claim(connection, 1)?.is_none());
            assert_eq!(recover(connection, LEASE_SECONDS)?, 1);
            assert!(!complete(
                connection,
                job.id,
                job.attempt,
                Delivery::Sent,
                LEASE_SECONDS
            )?);
            Ok(())
        })
        .unwrap();
        assert_eq!(retry_state(third_id), "delivery_unknown");

        create(4);
        db.write_tx(|connection| {
            connection.execute("UPDATE users SET email = NULL WHERE user_id = 1", [])?;
            Ok(())
        })
        .unwrap();
        poll(db.clone(), &gate, &fake).await.unwrap();
        db.write_tx(|connection| {
            connection.execute(
                "UPDATE mail_digest_jobs SET state = 'failed', error_code = 'smtp_rejected' WHERE job_id = ?1",
                [second_id],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(retry_state(second_id), "delivery_unknown");
        assert_eq!(retry_state(second_id), "delivery_unknown");
        let counts = db.read(counts).unwrap();
        assert_eq!(
            (
                counts.queued,
                counts.sending,
                counts.sent,
                counts.failed,
                counts.unknown
            ),
            (0, 0, 1, 1, 2)
        );
        assert_eq!(*fake.calls.lock().unwrap(), 3);
    }
}
