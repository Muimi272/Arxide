use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::{StatusCode, header};
use reqwest::Client;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use crate::ai::pdf::test_pdf;
use crate::config::{ConfigOverrides, MapEnv};
use crate::domain::PaperInput;
use crate::domain::identity::AnonymousAdapter;
use crate::recommend::RecommendationService;
use crate::web::session::{SESSION_COOKIE_NAME, SessionKeyRing, SessionStore};
use crate::web::{self, AppState};

use super::render::RenderFuture;
use super::*;

const ARXIV_ID: &str = "hep-th/9901001";

fn png_fixture() -> Vec<u8> {
    png_fixture_with(231)
}

fn png_fixture_with(pixel: u8) -> Vec<u8> {
    let mut png = Vec::new();
    {
        let mut writer = png::Encoder::new(&mut png, 1, 1).write_header().unwrap();
        writer.write_image_data(&[pixel]).unwrap();
    }
    png
}

#[test]
fn publishing_a_replacement_preserves_one_complete_png_at_the_target() {
    let directory = tempfile::tempdir().unwrap();
    let cache = Cache::new(directory.path());
    cache
        .publish(ARXIV_ID, 1, cache.stage(ARXIV_ID, &png_fixture()).unwrap())
        .unwrap();
    assert_eq!(cache.read(ARXIV_ID, 1).unwrap(), png_fixture());

    let replacement = png_fixture_with(17);
    cache
        .publish(ARXIV_ID, 1, cache.stage(ARXIV_ID, &replacement).unwrap())
        .unwrap();
    let published = cache.read(ARXIV_ID, 1).unwrap();
    assert_eq!(published, replacement);
    assert_ne!(published, png_fixture());
}

struct FakeRenderer {
    calls: AtomicUsize,
    reply: std::result::Result<Vec<u8>, &'static str>,
}

impl FakeRenderer {
    fn new(reply: std::result::Result<Vec<u8>, &'static str>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            reply,
        }
    }
}

impl Renderer for FakeRenderer {
    fn render<'a>(&'a self, _pdf: &'a [u8]) -> RenderFuture<'a> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(std::future::ready(self.reply.clone()))
    }
}

fn test_paper(version: i64) -> PaperInput {
    PaperInput {
        arxiv_id: ARXIV_ID.to_owned(),
        version,
        title: "A public paper about geometry".to_owned(),
        abstract_text: "The full abstract stays readable.".to_owned(),
        submitted_at: 1,
        updated_at: version + 1,
        abs_url: format!("https://arxiv.org/abs/{ARXIV_ID}"),
        pdf_url: format!("https://arxiv.org/pdf/{ARXIV_ID}"),
        authors: vec![],
        categories: vec![],
    }
}

#[cfg(unix)]
#[test]
fn poppler_requires_an_executable_file() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("pdftoppm");
    std::fs::write(&executable, b"").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Poppler::configure(&executable).is_none());
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Poppler::configure(&executable).is_some());
}

#[tokio::test]
async fn thumbnail_attempts_validate_pdfs_record_errors_and_fence_expired_leases() {
    let directory = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_path(&directory.path().join("test.db"), 1).unwrap());
    db.migrate().unwrap();
    let paper_id = db.write(|tx| tx.upsert_paper(&test_paper(1))).unwrap();
    let cache = Arc::new(Cache::new(directory.path()));
    let gate = BlockingGate::new(1);
    let pdf = ArxivPdf::default();
    let claim_new = |now| {
        db.write_tx(|connection| {
            let paper = paper_for_arxiv_id(connection, ARXIV_ID)?.unwrap();
            assert_eq!(enqueue(connection, &cache, &paper, now)?, "queued");
            Ok(claim(connection, now)?.unwrap())
        })
        .unwrap()
    };
    let assert_failed = |code: &str| {
        let (state, error, lease_released): (String, String, bool) = db
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT state, error_code, attempt IS NULL AND lease_until IS NULL
                     FROM thumbnail_jobs WHERE paper_id = ?1 AND version = 1",
                    [paper_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .unwrap();
        assert_eq!((state.as_str(), error.as_str()), ("failed", code));
        assert!(lease_released);
        assert!(cache.read(ARXIV_ID, 1).is_none());
    };
    let fake = FakeRenderer::new(Ok(png_fixture()));
    for (bytes, code) in [
        (None, "pdf_unavailable"),
        (Some(b"not a PDF".to_vec()), "pdf_invalid_document"),
        (Some(test_pdf(0)), "pdf_invalid_document"),
        (Some(test_pdf(41)), "pdf_page_limit"),
    ] {
        execute(
            claim_new(unix_now()),
            bytes,
            cache.clone(),
            db.clone(),
            &gate,
            &pdf,
            &fake,
        )
        .await
        .unwrap();
        assert_failed(code);
    }
    assert_eq!(fake.calls.load(Ordering::Relaxed), 0);

    for code in ["renderer_failed", "renderer_timeout"] {
        let failing = FakeRenderer::new(Err(code));
        execute(
            claim_new(unix_now()),
            Some(test_pdf(1)),
            cache.clone(),
            db.clone(),
            &gate,
            &pdf,
            &failing,
        )
        .await
        .unwrap();
        assert_failed(code);
        assert_eq!(failing.calls.load(Ordering::Relaxed), 1);
    }

    let expired = claim_new(unix_now() - LEASE_SECONDS);
    assert!(
        db.write_tx(|conn| claim(conn, unix_now()))
            .unwrap()
            .is_none()
    );
    assert_failed("lease_expired");
    let current = claim_new(unix_now());
    for (job, bytes, expected_state) in [
        (expired, test_pdf(1), "running"),
        (current, test_pdf(40), "ready"),
    ] {
        execute(
            job,
            Some(bytes),
            cache.clone(),
            db.clone(),
            &gate,
            &pdf,
            &fake,
        )
        .await
        .unwrap();
        assert_eq!(
            db.read(|conn| status(conn, paper_id, 1)).unwrap(),
            expected_state
        );
        assert_eq!(cache.read(ARXIV_ID, 1).is_some(), expected_state == "ready");
    }
    assert_eq!(fake.calls.load(Ordering::Relaxed), 2);
    assert_eq!(cache.read(ARXIV_ID, 1).unwrap(), png_fixture());
}

#[tokio::test]
async fn thumbnails_render_retry_and_rebuild_through_version_scoped_cache() {
    let directory = tempfile::tempdir().unwrap();
    let env = MapEnv::new()
        .with("DATA_DIR", directory.path().display().to_string())
        .with("LLM_ENABLED", "false")
        .with("ENABLE_PREVIEW_MODE", "true")
        .with("THUMBS_ENABLED", "true")
        .with(
            "THUMBS_PDFTOPPM",
            std::env::current_exe().unwrap().display().to_string(),
        );
    let config = Arc::new(Config::from_sources(&ConfigOverrides::default(), &env, None).unwrap());
    let db = Arc::new(Db::open(&config).unwrap());
    db.migrate().unwrap();
    let paper_id = db.write(|tx| tx.upsert_paper(&test_paper(1))).unwrap();
    db.write_tx(|connection| {
        connection.execute("INSERT INTO users (user_id, issuer, subject, username, created_at) VALUES (1, 'test', 'one', 'one', 0)", [])?;
        Ok(())
    }).unwrap();
    let state = AppState {
        config: config.clone(),
        db: db.clone(),
        gate: BlockingGate::new(2),
        sessions: SessionStore::new(db.clone(), SessionKeyRing::ephemeral().unwrap()),
        identity: Arc::new(AnonymousAdapter),
        recommendations: RecommendationService::new(directory.path()),
        instance_lock: None,
    };
    let session = state
        .sessions
        .create_for_user(1, Duration::from_secs(60))
        .unwrap();
    let cookie = format!(
        "{SESSION_COOKIE_NAME}={}",
        state.sessions.sign_cookie(&session)
    );
    let csrf = state.sessions.keys().csrf_token(&session);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let http =
        tokio::spawn(async move { axum::serve(listener, web::router(state)).await.unwrap() });
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let image = format!("{base}/thumbnails/{paper_id}/1.png");
    let post = |csrf: &str| {
        client
            .post(format!("{base}/thumbnails"))
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(serde_urlencoded::to_string([("csrf", csrf), ("paper_id", ARXIV_ID)]).unwrap())
    };
    let detail = || {
        client
            .get(format!("{base}/inspect?pid={ARXIV_ID}"))
            .header(header::COOKIE, &cookie)
    };
    assert!(
        detail()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("Generate thumbnail")
    );
    let missing = client.get(&image).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let missing_body = missing.text().await.unwrap();
    assert!(missing_body.contains("This thumbnail is unavailable."));
    for path in [
        "/thumbnails/private-looking-id/1.png",
        "/thumbnails/0/0.png",
    ] {
        let missing = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(missing.text().await.unwrap(), missing_body);
    }
    assert_eq!(db.read(counts).unwrap().queued, 0);
    assert_eq!(
        post("invalid").send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&csrf).send().await.unwrap().status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        post(&csrf).send().await.unwrap().status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(db.read(counts).unwrap().queued, 1);

    let cache = Arc::new(Cache::new(directory.path()));
    let gate = BlockingGate::new(1);
    let pdf = ArxivPdf::default();
    let one_page = test_pdf(1);
    let fake = FakeRenderer::new(Ok(png_fixture()));
    let claim = || {
        db.write_tx(|connection| super::claim(connection, unix_now()))
            .unwrap()
            .unwrap()
    };
    execute(
        claim(),
        Some(one_page.clone()),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &FakeRenderer::new(Ok(b"not an image".to_vec())),
    )
    .await
    .unwrap();
    assert_eq!(db.read(counts).unwrap().failed, 1);
    assert!(
        detail()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("Retry thumbnail")
    );
    assert_eq!(
        post(&csrf).send().await.unwrap().status(),
        StatusCode::SEE_OTHER
    );
    execute(
        claim(),
        Some(one_page.clone()),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &fake,
    )
    .await
    .unwrap();
    let response = client.get(&image).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(response.bytes().await.unwrap().as_ref(), png_fixture());
    let catalog = client
        .get(&base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(catalog.contains(&format!("/thumbnails/{paper_id}/1.png")));

    let paper_directory = directory
        .path()
        .join("thumbs")
        .join(format!("{:x}", Sha256::digest(ARXIV_ID.as_bytes())));
    let file = paper_directory.join("1.png");
    std::fs::write(&file, b"synthetic broken image").unwrap();
    let response = client.get(&image).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.text().await.unwrap(), missing_body);
    assert!(
        detail()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("The full abstract stays readable.")
    );
    assert!(
        detail()
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("Thumbnail generation failed.")
    );
    assert_eq!(db.read(counts).unwrap().ready, 1);
    assert_eq!(
        post(&csrf).send().await.unwrap().status(),
        StatusCode::SEE_OTHER
    );

    let retired = claim();
    db.write(|tx| tx.upsert_paper(&test_paper(2))).unwrap();
    execute(
        retired,
        Some(one_page.clone()),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &fake,
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"synthetic broken image");
    assert_eq!(
        client.get(&image).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let rebuilt = manage(&config, Action::Rebuild, ARXIV_ID).unwrap();
    assert_eq!(
        (rebuilt.status, rebuilt.version, rebuilt.removed),
        ("queued", Some(2), 1)
    );
    let cancelled = claim();
    manage(&config, Action::Clean, ARXIV_ID).unwrap();
    manage(&config, Action::Build, ARXIV_ID).unwrap();
    let current = claim();
    execute(
        cancelled,
        Some(one_page.clone()),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &fake,
    )
    .await
    .unwrap();
    assert!(cache.read(ARXIV_ID, 2).is_none());
    execute(
        current,
        Some(one_page.clone()),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &fake,
    )
    .await
    .unwrap();
    assert_eq!(cache.read(ARXIV_ID, 2).unwrap(), png_fixture());
    let rebuilt = manage(&config, Action::Rebuild, ARXIV_ID).unwrap();
    assert_eq!(rebuilt.removed, 1);
    let rebuilt_job = claim();
    execute(
        rebuilt_job,
        Some(one_page),
        cache.clone(),
        db.clone(),
        &gate,
        &pdf,
        &fake,
    )
    .await
    .unwrap();
    assert_eq!(cache.read(ARXIV_ID, 2).unwrap(), png_fixture());
    assert_eq!(fake.calls.load(Ordering::Relaxed), 5);
    #[cfg(unix)]
    {
        let outside = directory.path().join("unrelated.png");
        std::fs::write(&outside, png_fixture()).unwrap();
        std::fs::remove_file(paper_directory.join("2.png")).unwrap();
        std::os::unix::fs::symlink(&outside, paper_directory.join("2.png")).unwrap();
        let response = client
            .get(format!("{base}/thumbnails/{paper_id}/2.png"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.text().await.unwrap(), missing_body);
        assert_eq!(manage(&config, Action::Clean, ARXIV_ID).unwrap().removed, 1);
        assert_eq!(std::fs::read(outside).unwrap(), png_fixture());
    }
    http.abort();
}
