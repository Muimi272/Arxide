//! Phase 5 recommendations through the ordinary HTTP entry points.

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use arxide::db::{Db, TaskLock, TaskLockKind};
use common::{HttpResponse, RunningServer, http_get, http_request, sample_paper, web_config};
use time::OffsetDateTime;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_unions_single_paper_filters_and_keyword_weights() {
    let temp = tempfile::tempdir().unwrap();
    let config = web_config(temp.path(), &[("ENABLE_DEV_LOGIN", "true")]);
    common::migrate_database(&config);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    seed_corpus(&Db::open(&config).unwrap(), now);
    let server = RunningServer::start(config).await;
    let (cookie, csrf) = login(&server, "phase5-reader").await;
    server
        .db
        .write_tx(|connection| {
            connection.execute_batch(
                "INSERT INTO tags (tag_id, user_id, name, created_at)
              SELECT 1, user_id, 'reading', 0 FROM users WHERE username = 'phase5-reader';
             INSERT INTO tags VALUES (2, 1, 'ideas', 0), (3, 1, 'empty', 0);
             INSERT INTO tagged_papers VALUES (1, 1, 0), (1, 2, 0), (2, 2, 0), (2, 6, 0);",
            )?;
            Ok(())
        })
        .unwrap();

    let representative = "/?rank=pid&pid=2612.00001";
    let similar = wait_for(&server, representative, None, |response| {
        response.body.contains("recommendation-score")
    })
    .await;
    let similar_ranking = scored(&similar);
    assert_eq!(similar_ranking.len(), 25);
    assert_eq!(similar_ranking[0].0, "2612.00005");
    assert!(
        similar_ranking
            .iter()
            .take(5)
            .all(|(id, _)| id.as_str() <= "2612.00005")
    );
    assert!(similar.body.contains("Positive weights") && similar.body.contains("Negative weights"));

    let tag_query = "/?rank=tags&tags=reading%2Cideas";
    let tags = get(&server, tag_query, Some(&cookie)).await;
    let union = scored(&tags);
    assert_eq!(union.len(), 25);
    let all = get(&server, "/?rank=tags&tags=all", Some(&cookie)).await;
    assert_eq!(union, scored(&all));
    let reading = get(&server, "/?rank=tags&tags=reading", Some(&cookie)).await;
    assert_ne!(union, scored(&reading));
    for raw in ["reading%2C%3Cb%3Emissing%3C%2Fb%3E", "reading%2C%20ideas"] {
        let partial = get(&server, &format!("/?rank=tags&tags={raw}"), Some(&cookie)).await;
        assert!(partial.body.contains("Unavailable tags:"));
        assert!(!partial.body.contains("<b>missing</b>"));
        assert_eq!(scored(&partial), scored(&reading));
    }

    let filtered_path = format!("{tag_query}&time_filter=1&skip_have=yes");
    let filtered = get(&server, &filtered_path, Some(&cookie)).await;
    let next = next_link(&filtered).expect("next page of filtered recommendations");
    assert!(
        next.contains("tags=reading%2Cideas")
            && next.contains("time_filter=1")
            && next.contains("skip_have=yes")
    );
    let first = scored(&filtered);
    let second = scored(&get(&server, &next, Some(&cookie)).await);
    assert_eq!((first.len(), second.len()), (25, 25));
    let all_filtered: BTreeSet<_> = first
        .iter()
        .chain(&second)
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(all_filtered.len(), 50);
    for excluded in ["2612.00001", "2612.00002", "2612.00006", "2612.00060"] {
        assert!(!all_filtered.contains(excluded));
    }
    // Candidate filtering leaves the already-trained decision scores unchanged.
    for (id, score) in first.iter().chain(&second) {
        if let Some((_, unfiltered_score)) = union.iter().find(|(unfiltered, _)| unfiltered == id) {
            assert_eq!(score, unfiltered_score);
        }
    }

    let own_similar = get(
        &server,
        &format!("{representative}&skip_have=yes"),
        Some(&cookie),
    )
    .await;
    assert!(
        scored(&own_similar)
            .iter()
            .all(|(id, _)| !["2612.00001", "2612.00002", "2612.00006"].contains(&id.as_str()))
    );
    let anonymous_similar = http_get(server.addr, &format!("{representative}&skip_have=yes")).await;
    assert_eq!(scored(&anonymous_similar), similar_ranking);

    let detail = http_get(server.addr, "/inspect?pid=2612.00001").await;
    for element in [
        "<th scope=\"col\">TF-IDF</th>",
        "<th scope=\"col\">IDF</th>",
        "<th scope=\"row\">zephyr</th>",
        "<th scope=\"row\">aurora sable</th>",
    ] {
        assert!(detail.body.contains(element), "missing {element}");
    }
    let zero = http_get(server.addr, "/inspect?pid=2612.00011").await;
    assert!(zero.body.contains("This paper has no nonzero features"));
    let stale = http_get(server.addr, "/?rank=pid&pid=2612.99999").await;
    assert!(stale.body.contains("That arXiv paper is unavailable"));
    let empty = get(&server, "/?rank=tags&tags=empty", Some(&cookie)).await;
    assert!(empty.body.contains("selected tags contain no papers"));
    let extreme = http_get(server.addr, &format!("{representative}&svm_c=1.7e308")).await;
    assert!(extreme.body.contains("SVM C is too small or too large"));
    let no_convergence = http_get(server.addr, &format!("{representative}&svm_c=1e120")).await;
    assert!(
        no_convergence
            .body
            .contains("SVM training did not converge")
    );
    let better = http_get(server.addr, &format!("{representative}&svm_c=0.05")).await;
    assert_ne!(similar_ranking, scored(&better));

    let gone = post(
        &server,
        "/del",
        &cookie,
        &[("csrf", &csrf), ("tag", "ideas")],
    )
    .await;
    assert_eq!(gone.status, 303);
    let changed = get(&server, tag_query, Some(&cookie)).await;
    assert!(changed.body.contains("Unavailable tags:") && changed.body.contains("ideas"));
    assert_eq!(scored(&changed), scored(&reading));
    let only_deleted = get(&server, "/?rank=tags&tags=ideas", Some(&cookie)).await;
    assert!(
        only_deleted
            .body
            .contains("None of the selected tags is available")
    );

    server.db.write_tx(|connection| {
        connection.execute("INSERT INTO tagged_papers SELECT 1, paper_id, 0 FROM papers WHERE 1 ON CONFLICT DO NOTHING", [])?;
        Ok(())
    }).unwrap();
    let popular = get(&server, "/?rank=tags&tags=reading", Some(&cookie)).await;
    assert!(popular.body.contains("selection covers the entire corpus"));

    let search = get(&server, "/?rank=tags&tags=missing&q=zephyr", Some(&cookie)).await;
    assert!(search.body.contains("data-paper-id=\"2612.00001\""));
    assert!(!search.body.contains("Unavailable tags:"));
    assert!(scored(&search).is_empty());
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serving_recovers_features_and_keeps_public_routes_available_during_lock_contention() {
    let temp = tempfile::tempdir().unwrap();
    let config = web_config(temp.path(), &[("ARXIDE_DB_POOL_SIZE", "1")]);
    assert_eq!(config.db_pool_size, 1);
    common::migrate_database(&config);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    seed_corpus(&Db::open(&config).unwrap(), now);
    let held = TaskLock::acquire(temp.path(), TaskLockKind::Features).unwrap();
    let server = RunningServer::start(config.clone()).await;
    let path = "/?rank=pid&pid=2612.00001";
    let pending = http_get(server.addr, path).await;
    assert!(
        pending
            .body
            .contains("being prepared for the current corpus")
    );
    for public_route in ["/", "/?q=zephyr", "/health/live", "/health/ready"] {
        assert_eq!(http_get(server.addr, public_route).await.status, 200);
    }
    drop(held);
    let ready = |response: &HttpResponse| response.body.contains("recommendation-score");
    wait_for(&server, path, None, ready).await;
    let (first_generation, first_file) = artifact(&server, temp.path());
    let held = acquire_feature_lock(temp.path()).await;
    server
        .db
        .write(|transaction| {
            let mut paper = sample_paper("2612.00061");
            paper.updated_at = now;
            transaction.upsert_paper(&paper)?;
            Ok(())
        })
        .unwrap();
    assert!(
        http_get(server.addr, path)
            .await
            .body
            .contains("being prepared for the current corpus")
    );
    assert!(first_file.exists());
    assert_eq!(http_get(server.addr, "/health/ready").await.status, 200);
    server.stop().await;
    drop(held);

    let restarted = RunningServer::start(config).await;
    wait_for(&restarted, path, None, ready).await;
    let (next_generation, next_file) = artifact(&restarted, temp.path());
    assert_eq!(next_generation, first_generation + 1);
    assert!(!first_file.exists());
    std::fs::remove_file(&next_file).unwrap();
    let (_, restored_file) = wait_for_replacement(&restarted, temp.path(), &next_file).await;
    std::fs::write(&restored_file, b"damaged").unwrap();
    let (same_generation, repaired_file) =
        wait_for_replacement(&restarted, temp.path(), &restored_file).await;
    assert_eq!(same_generation, next_generation);
    wait_for(&restarted, path, None, ready).await;
    assert!(!restored_file.exists());
    assert!(repaired_file.is_file());
    restarted.stop().await;
}

fn seed_corpus(db: &Db, now: i64) {
    db.write(|transaction| {
        for number in 1..=60 {
            let mut paper = sample_paper(&format!("2612.{number:05}"));
            match number {
                1..=5 => {
                    paper.title = "Zephyr dynamics".to_owned();
                    paper.authors = vec!["Aurora".to_owned(), "Sable".to_owned()];
                }
                6..=10 => paper.title = "Quantum lattice".to_owned(),
                _ => paper.title = "Consistent methods".to_owned(),
            }
            paper.abstract_text = "Common corpus prose".to_owned();
            paper.updated_at = if number == 60 { now - 2 * 86_400 } else { now };
            transaction.upsert_paper(&paper)?;
        }
        Ok(())
    })
    .unwrap();
}

fn artifact(server: &RunningServer, dir: &Path) -> (i64, std::path::PathBuf) {
    let (generation, name) = server
        .db
        .read(|connection| {
            Ok(connection.query_row(
                "SELECT generation, path FROM derived_artifacts WHERE kind = 'tfidf'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?)
        })
        .unwrap();
    (generation, dir.join("features").join(name))
}

async fn acquire_feature_lock(dir: &Path) -> TaskLock {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match TaskLock::acquire(dir, TaskLockKind::Features) {
                Ok(lock) => return lock,
                Err(arxide::AppError::Lock { .. }) => {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .expect("feature lock")
}

async fn wait_for_replacement(
    server: &RunningServer,
    directory: &Path,
    previous: &Path,
) -> (i64, std::path::PathBuf) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let (generation, file) = artifact(server, directory);
            if file != previous && file.is_file() {
                return (generation, file);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("replacement feature file")
}

async fn wait_for(
    server: &RunningServer,
    path: &str,
    cookie: Option<&str>,
    ready: impl Fn(&HttpResponse) -> bool,
) -> HttpResponse {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let response = get(server, path, cookie).await;
            assert_eq!(response.status, 200);
            if ready(&response) {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("recommendation is ready")
}

async fn get(server: &RunningServer, path: &str, cookie: Option<&str>) -> HttpResponse {
    match cookie {
        Some(cookie) => {
            http_request(server.addr, None, "GET", path, &[("Cookie", cookie)], "").await
        }
        None => http_get(server.addr, path).await,
    }
}

async fn post(
    server: &RunningServer,
    path: &str,
    cookie: &str,
    fields: &[(&str, &str)],
) -> HttpResponse {
    let body = serde_urlencoded::to_string(fields).unwrap();
    http_request(
        server.addr,
        None,
        "POST",
        path,
        &[
            ("Cookie", cookie),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
        &body,
    )
    .await
}

async fn login(server: &RunningServer, username: &str) -> (String, String) {
    let form = get(server, "/profile", None).await;
    let signed = |response: &HttpResponse| {
        response
            .header("set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    };
    let csrf = |response: &HttpResponse| {
        response
            .body
            .split_once("name=\"csrf\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    };
    let response = post(
        server,
        "/login",
        &signed(&form),
        &[("csrf", &csrf(&form)), ("username", username)],
    )
    .await;
    assert_eq!(response.status, 303);
    let cookie = signed(&response);
    let profile = get(server, "/profile", Some(&cookie)).await;
    (cookie, csrf(&profile))
}

fn scored(response: &HttpResponse) -> Vec<(String, String)> {
    response
        .body
        .split("data-paper-id=\"")
        .skip(1)
        .filter_map(|paper| {
            let id = paper.split('"').next()?;
            let score = paper
                .split_once("class=\"recommendation-score\">Score ")?
                .1
                .split('<')
                .next()?;
            Some((id.to_owned(), score.to_owned()))
        })
        .collect()
}

fn next_link(response: &HttpResponse) -> Option<String> {
    let anchor = response.body.split_once("\" rel=\"next\"")?.0;
    Some(
        anchor
            .rsplit_once("href=\"")?
            .1
            .replace("&amp;", "&")
            .replace("&#38;", "&"),
    )
}
