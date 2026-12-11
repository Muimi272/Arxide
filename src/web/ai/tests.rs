//! Exercise the public routes with an in-process provider and PDF source.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Client;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::ai::pdf::PaperText;
use crate::ai::provider::{NetworkFuture, ProviderTransport, Reply, Request as ProviderRequest};
use crate::config::{Config, ConfigOverrides, MapEnv};
use crate::db::{BlockingGate, Db};
use crate::domain::PaperInput;
use crate::domain::identity::AnonymousAdapter;
use crate::recommend::RecommendationService;
use crate::web::router_with_ai;
use crate::web::session::{SESSION_COOKIE_NAME, SessionKeyRing, SessionStore};
use crate::worker::{Failure, PaperSnapshot};

use super::*;

const PAPER: &str = "2401.00001";
const HOST: &str = "preview-provider.example";
const URL: &str = "https://preview-provider.example/v1";
const KEY: &str = "synthetic-preview-token-abcd";
const MASTER: &str = "1111111111111111111111111111111111111111111111111111111111111111";

enum MockReply {
    Response(Reply),
    Timeout,
}

#[derive(Default)]
struct MockProvider {
    lookups: AtomicUsize,
    calls: Mutex<Vec<ProviderRequest>>,
    replies: Mutex<VecDeque<MockReply>>,
}

impl MockProvider {
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn push(&self, status: u16, retry_after: Option<u64>, body: impl Into<Vec<u8>>) {
        self.replies
            .lock()
            .unwrap()
            .push_back(MockReply::Response(Reply {
                status,
                retry_after,
                body: body.into(),
            }));
    }
}

impl ProviderTransport for MockProvider {
    fn lookup<'a>(
        &'a self,
        _host: &'a str,
    ) -> NetworkFuture<'a, std::result::Result<Vec<SocketAddr>, Failure>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec!["8.8.8.8:443".parse().unwrap()]) })
    }

    fn send(
        &self,
        request: ProviderRequest,
        _timeout: Duration,
    ) -> NetworkFuture<'_, std::result::Result<Reply, Failure>> {
        self.calls.lock().unwrap().push(request);
        let reply = self.replies.lock().unwrap().pop_front();
        Box::pin(async move {
            match reply {
                Some(MockReply::Response(reply)) => Ok(reply),
                Some(MockReply::Timeout) => std::future::pending().await,
                None => Ok(Reply {
                    status: 200,
                    retry_after: None,
                    body: summary_reply("Synthesized summary"),
                }),
            }
        })
    }
}

#[derive(Default)]
struct MockPdf {
    calls: AtomicUsize,
    text: Mutex<Option<String>>,
    hold: Mutex<Option<Arc<Notify>>>,
}

impl PaperText for MockPdf {
    fn body<'a>(
        &'a self,
        _paper: &'a PaperSnapshot,
        _version: i64,
        _deadline: Instant,
    ) -> NetworkFuture<'a, Option<String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            let hold = self.hold.lock().unwrap().clone();
            if let Some(hold) = hold {
                hold.notified().await;
            }
            self.text.lock().unwrap().clone()
        })
    }
}

fn summary_reply(summary: &str) -> Vec<u8> {
    let content = json!({
        "tl_dr": summary, "research_question": "How does the method perform?",
        "method": "A public comparison.", "key_findings": "Evidence from the abstract.",
        "limitations": schema::MISSING_EVIDENCE, "keywords": ["evaluation"], "labels": ["unclassified"],
    });
    serde_json::to_vec(&json!({"choices":[{"message":{"content":content.to_string()}}]})).unwrap()
}

struct TestSession {
    id: SessionId,
    cookie: String,
    csrf: String,
}

struct Fixture {
    dir: tempfile::TempDir,
    web: AppState,
    service: AiService,
    provider: Arc<MockProvider>,
    pdf: Arc<MockPdf>,
    client: Client,
    addr: SocketAddr,
    server: JoinHandle<()>,
}

impl Fixture {
    async fn new(preview: bool, extra: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut env = MapEnv::new()
            .with("DATA_DIR", dir.path().display().to_string())
            .with("ENABLE_PREVIEW_MODE", preview.to_string())
            .with("PREVIEW_ALLOWED_HOSTS", HOST)
            .with("LLM_ALLOWED_HOSTS", HOST)
            .with("LLM_MASTER_KEY", MASTER)
            .with("TRUSTED_PROXY_CIDRS", "127.0.0.1/32")
            .with("TRUSTED_PROXY_ISSUER", "mock-issuer")
            .with("TRUSTED_PROXY_ADMIN_SUBJECTS", "first")
            .with("LLM_PROVIDER_TIMEOUT_MS", "30")
            .with("LLM_REQUEST_TIMEOUT_MS", "1000");
        for (key, value) in extra {
            env = env.with(*key, *value);
        }
        let config =
            Arc::new(Config::from_sources(&ConfigOverrides::default(), &env, None).unwrap());
        let db = Arc::new(Db::open(&config).unwrap());
        db.migrate().unwrap();
        db.write(|tx| {
            tx.upsert_paper(&PaperInput {
                arxiv_id: PAPER.to_owned(),
                version: 2,
                title: "Public test paper".to_owned(),
                abstract_text: "A synthetic public abstract.".to_owned(),
                submitted_at: 1,
                updated_at: 2,
                abs_url: format!("https://arxiv.org/abs/{PAPER}"),
                pdf_url: format!("https://arxiv.org/pdf/{PAPER}v2"),
                authors: vec![],
                categories: vec![],
            })
        })
        .unwrap();
        db.write_tx(|connection| {
            connection.execute_batch(
                "INSERT INTO users (user_id, issuer, subject, username, email, created_at)
                    VALUES (1, 'mock-issuer', 'first', 'first', 'private-first@example.test', 0),
                           (2, 'mock-issuer', 'second', 'second', NULL, 0);
                 INSERT INTO tags (user_id, name, created_at) VALUES (1, 'private paper tag', 0);",
            )?;
            Ok(())
        })
        .unwrap();
        let web = AppState {
            config,
            db: db.clone(),
            gate: BlockingGate::new(2),
            sessions: SessionStore::new(db, SessionKeyRing::ephemeral().unwrap()),
            identity: Arc::new(AnonymousAdapter),
            recommendations: RecommendationService::new(dir.path()),
            instance_lock: None,
        };
        let provider = Arc::new(MockProvider::default());
        let pdf = Arc::new(MockPdf::default());
        let service = AiService::with_adapters(
            web.config.clone(),
            web.db.clone(),
            provider.clone(),
            pdf.clone(),
        );
        let (addr, server) = serve(&web, &service).await;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            dir,
            web,
            service,
            provider,
            pdf,
            client,
            addr,
            server,
        }
    }

    async fn switch_mode(&mut self, preview: bool) {
        self.server.abort();
        Arc::make_mut(&mut self.web.config).enable_preview_mode = preview;
        self.service = AiService::with_adapters(
            self.web.config.clone(),
            self.web.db.clone(),
            self.provider.clone(),
            self.pdf.clone(),
        );
        self.service.startup().await.unwrap();
        (self.addr, self.server) = serve(&self.web, &self.service).await;
    }

    fn session(&self, user: Option<i64>) -> TestSession {
        let ttl = Duration::from_secs(300);
        let id = match user {
            Some(user) => self.web.sessions.create_for_user(user, ttl),
            None => self.web.sessions.create_anonymous(ttl),
        }
        .unwrap();
        let cookie = format!(
            "{SESSION_COOKIE_NAME}={}",
            self.web.sessions.sign_cookie(&id)
        );
        let csrf = self.web.sessions.keys().csrf_token(&id);
        TestSession { id, cookie, csrf }
    }

    fn target(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    async fn call(
        &self,
        session: &TestSession,
        path: &str,
        body: Option<Value>,
        operation: &str,
    ) -> (u16, HeaderMap, Value) {
        let request = match body {
            Some(body) => self
                .client
                .post(self.target(path))
                .body(body.to_string())
                .header(header::CONTENT_TYPE, "application/json")
                .header(CSRF_HEADER, &session.csrf)
                .header(IDEMPOTENCY_HEADER, operation),
            None => self.client.get(self.target(path)),
        };
        let reply = request
            .header(header::COOKIE, &session.cookie)
            .send()
            .await
            .unwrap();
        let status = reply.status().as_u16();
        let headers = reply.headers().clone();
        let body = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
        (status, headers, body)
    }

    async fn first(&self, session: &TestSession, operation: &str) -> (u16, HeaderMap, Value) {
        self.call(
            session,
            "/api/ai/preview/advance",
            Some(preview_request()),
            operation,
        )
        .await
    }

    fn count(&self, table: &str) -> i64 {
        self.web
            .db
            .read(|connection| {
                Ok(
                    connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .unwrap()
    }

    fn assert_no_preview_credentials(&self) {
        let path = &self.web.config.database_path;
        let wal = self.dir.path().join("arxide.db-wal");
        for path in [path, &wal] {
            let bytes = std::fs::read(path).unwrap();
            for secret in [HOST, URL, KEY] {
                assert!(
                    !bytes
                        .windows(secret.len())
                        .any(|window| window == secret.as_bytes())
                );
            }
        }
    }
}

async fn serve(web: &AppState, service: &AiService) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router_with_ai(web.clone(), service.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn preview_request() -> Value {
    json!({"paper_id": PAPER, "base_url": URL, "api_key": KEY, "model": "mock-model"})
}

fn followup(id: i64, attempt: i64) -> Value {
    json!({"job_id": id, "expected_attempt": attempt, "base_url": URL, "api_key": KEY, "model": "mock-model"})
}

#[tokio::test]
async fn preview_validates_skipped_requests_and_serves_owner_scoped_results() {
    let fixture = Fixture::new(true, &[]).await;
    let anonymous = fixture.session(None);
    let other_anonymous = fixture.session(None);
    let user = fixture.session(Some(1));
    let other_user = fixture.session(Some(2));
    for key in [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!("  \t ")),
    ] {
        let mut body = preview_request();
        match key {
            Some(key) => body["api_key"] = key,
            None => {
                body.as_object_mut().unwrap().remove("api_key");
            }
        }
        let (status, _, reply) = fixture
            .call(&anonymous, "/api/ai/preview/advance", Some(body), "skipped")
            .await;
        assert_eq!(status, 200);
        assert_eq!(reply["error"]["code"], "llm_skipped_no_key");
    }
    assert_eq!(fixture.count("jobs"), 0);
    assert_eq!(fixture.pdf.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.provider.lookups.load(Ordering::SeqCst), 0);

    let (status, headers, reply) = fixture.first(&anonymous, "first").await;
    assert_eq!(status, 200);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply["result"]["input_source"], "original_abstract");
    assert_eq!(reply["result"]["paper_version"], 2);
    let id = reply["job_id"].as_i64().unwrap();
    let path = format!("/api/ai/jobs/{id}");
    assert_eq!(fixture.first(&anonymous, "first").await.2, reply);
    assert_eq!(fixture.call(&anonymous, &path, None, "").await.2, reply);
    assert_eq!(fixture.call(&other_anonymous, &path, None, "").await.0, 404);
    assert_eq!(fixture.call(&user, &path, None, "").await.0, 404);
    assert_eq!(fixture.provider.count(), 1);
    assert_eq!(fixture.count("ai_job_attempts"), 1);

    *fixture.pdf.text.lock().unwrap() =
        Some("Public full text from the submitted version.".to_owned());
    let (status, _, reading) = fixture.first(&user, "first").await;
    assert_eq!(status, 200);
    assert_eq!(reading["result"]["input_source"], "full_text");
    let user_id = reading["job_id"].as_i64().unwrap();
    let edit = format!("/api/ai/jobs/{user_id}/labels");
    let labels = json!({"labels": [schema::topics()[0].id]});
    assert_eq!(
        fixture
            .call(&other_user, &edit, Some(labels.clone()), "")
            .await
            .0,
        404
    );
    let (status, _, edited) = fixture.call(&user, &edit, Some(labels), "").await;
    assert_eq!(status, 200);
    assert_eq!(edited["result"]["edited_labels"][0], schema::topics()[0].id);
    assert_eq!(edited["result"]["summary"]["labels"][0], "unclassified");
    assert_eq!(fixture.count("paper_ai_label_edits"), 1);
    assert_eq!(fixture.provider.count(), 2);
    {
        let calls = fixture.provider.calls.lock().unwrap();
        for call in calls.iter() {
            assert_eq!(call.url.as_str(), format!("{URL}/chat/completions"));
            assert!(call.auth.is_sensitive());
            assert_eq!(call.auth, format!("Bearer {KEY}"));
            let body: Value = serde_json::from_slice(&call.body).unwrap();
            assert_eq!(body["response_format"]["json_schema"]["strict"], true);
            let raw = body.to_string();
            for private in [
                "private-first@example.test",
                "private paper tag",
                user.id.as_str(),
                KEY,
                HOST,
            ] {
                assert!(!raw.contains(private));
            }
        }
    }
    fixture.assert_no_preview_credentials();
}

#[tokio::test]
async fn preview_rate_limit_and_unknown_results_follow_the_http_contract() {
    let fixture = Fixture::new(true, &[]).await;
    let session = fixture.session(None);
    for attempt in 1..=3 {
        fixture.provider.push(429, Some(0), format!("{KEY} {URL}"));
        let (status, headers, body) = if attempt == 1 {
            fixture.first(&session, "rate-limited").await
        } else {
            let history = fixture
                .call(
                    &session,
                    &format!("/api/ai/jobs?paper_id={PAPER}"),
                    None,
                    "",
                )
                .await
                .2;
            let id = history["jobs"][0]["job_id"].as_i64().unwrap();
            let stale = fixture
                .call(
                    &session,
                    "/api/ai/preview/advance",
                    Some(followup(id, attempt - 1)),
                    "",
                )
                .await;
            assert_eq!(stale.2["next_attempt"], attempt);
            assert_eq!(fixture.provider.count(), attempt as usize - 1);
            fixture
                .call(
                    &session,
                    "/api/ai/preview/advance",
                    Some(followup(id, attempt)),
                    "",
                )
                .await
        };
        assert_eq!(status, 429);
        assert_eq!(headers[header::RETRY_AFTER], "0");
        assert_eq!(body["error"]["code"], "rate_limited");
        assert_eq!(body["error"]["retryable"], attempt < 3);
        assert_eq!(
            body["status"],
            if attempt < 3 { "retry_wait" } else { "failed" }
        );
        assert!(!body.to_string().contains(KEY));
    }
    fixture.provider.push(429, Some(301), Vec::new());
    let (status, headers, body) = fixture.first(&session, "long-delay").await;
    assert_eq!(status, 429);
    assert_eq!(headers[header::RETRY_AFTER], "301");
    assert_eq!(body["status"], "failed");
    assert_eq!(body["error"]["retryable"], false);
    assert!(body.get("next_attempt").is_none());

    for upstream in [401, 403, 500] {
        fixture
            .provider
            .push(upstream, None, format!("{KEY} {URL}"));
        let count = fixture.provider.count();
        let operation = format!("status-{upstream}");
        let (status, _, body) = fixture.first(&session, &operation).await;
        assert_eq!(status, 502);
        let (name, code) = if upstream == 500 {
            ("result_unknown", "provider_error")
        } else {
            ("failed_invalid_credentials", "invalid_api_key")
        };
        assert_eq!(body["status"], name);
        assert_eq!(body["error"]["code"], code);
        assert_eq!(body["error"]["upstream_status"], upstream);
        assert_eq!(body["error"]["retryable"], false);
        assert!(!body.to_string().contains(HOST));
        assert_eq!(fixture.first(&session, &operation).await.2, body);
        assert_eq!(fixture.provider.count(), count + 1);
    }

    fixture
        .provider
        .replies
        .lock()
        .unwrap()
        .push_back(MockReply::Timeout);
    let count = fixture.provider.count();
    let (status, _, body) = fixture.first(&session, "timeout").await;
    assert_eq!(status, 504);
    assert_eq!(body["status"], "result_unknown");
    assert_eq!(body["error"]["code"], "provider_timeout");
    assert_eq!(fixture.first(&session, "timeout").await.2, body);
    assert_eq!(fixture.provider.count(), count + 1);

    fixture.provider.push(200, None, "{invalid JSON");
    let (status, _, body) = fixture.first(&session, "invalid-json").await;
    assert_eq!(status, 502);
    assert_eq!(body["error"]["code"], "invalid_output_malformed_json");
    let reply = String::from_utf8(summary_reply(KEY))
        .unwrap()
        .replace(KEY, &format!("\\\\u0073{}", &KEY[1..]));
    fixture.provider.push(200, None, reply);
    let (status, _, body) = fixture.first(&session, "escaped-echo").await;
    assert_eq!(status, 502);
    assert_eq!(body["error"]["code"], "invalid_output_credential_echo");
    assert_eq!(fixture.count("paper_ai_results"), 0);
    fixture.assert_no_preview_credentials();
}

#[tokio::test]
async fn preview_rejects_inputs_limits_calls_and_recovers_leases_without_dispatch() {
    let fixture = Fixture::new(true, &[("LLM_OWNER_DAILY_CALL_LIMIT", "1")]).await;
    let session = fixture.session(None);
    for (field, invalid, code) in [
        (
            "base_url",
            json!("http://preview-provider.example/v1"),
            "invalid_base_url",
        ),
        (
            "base_url",
            json!("https://preview-provider.example:444/v1"),
            "invalid_base_url",
        ),
        (
            "base_url",
            json!("https://preview-provider.example.evil.test/v1"),
            "invalid_base_url",
        ),
        (
            "base_url",
            json!(format!("{URL}?token=synthetic")),
            "invalid_base_url",
        ),
        (
            "base_url",
            json!(format!("{URL}/{}", "q".repeat(2048))),
            "invalid_base_url",
        ),
        ("api_key", json!("synthetic\r\nkey"), "invalid_api_key"),
        ("api_key", json!("k".repeat(1025)), "invalid_api_key"),
        ("model", json!(""), "invalid_model"),
    ] {
        let mut body = preview_request();
        body[field] = invalid;
        let (status, _, reply) = fixture
            .call(&session, "/api/ai/preview/advance", Some(body), "invalid")
            .await;
        assert_eq!(status, 400);
        assert_eq!(reply["error"]["code"], code);
    }
    let mut oversized = preview_request();
    oversized["model"] = json!("m".repeat(33 * 1024));
    assert_eq!(
        fixture
            .call(
                &session,
                "/api/ai/preview/advance",
                Some(oversized),
                "too-big"
            )
            .await
            .0,
        413
    );
    assert_eq!(fixture.count("jobs"), 0);
    assert_eq!(fixture.pdf.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.provider.count(), 0);

    let hold = Arc::new(Notify::new());
    *fixture.pdf.hold.lock().unwrap() = Some(hold.clone());
    let first = fixture.first(&session, "lease");
    let expired = async {
        tokio::time::timeout(Duration::from_millis(500), async {
            while fixture.pdf.calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        let (status, _, body) = fixture.first(&session, "lease").await;
        assert_eq!(status, 202);
        assert_eq!(body["status"], "running");
        let id = body["job_id"].as_i64().unwrap();
        let duplicate = fixture
            .call(
                &session,
                "/api/ai/preview/advance",
                Some(followup(id, 1)),
                "",
            )
            .await;
        assert_eq!(duplicate.0, 202);
        fixture
            .service
            .write(move |connection| {
                worker::maintenance(connection, Mode::Preview, unix_now() + 5, false)
            })
            .await
            .unwrap();
        assert_eq!(fixture.provider.count(), 0);
        hold.notify_one();
    };
    let ((_, _, body), ()) = tokio::join!(first, expired);
    assert_eq!(body["status"], "retry_wait");
    assert_eq!(body["next_attempt"], 2);
    assert_eq!(fixture.provider.count(), 0);
    assert_eq!(fixture.count("paper_ai_results"), 0);

    let id = body["job_id"].as_i64().unwrap();
    let path = format!("/api/ai/jobs/{id}");
    let mut missing = followup(id, 2);
    missing["api_key"] = Value::Null;
    assert_eq!(
        fixture
            .call(&session, "/api/ai/preview/advance", Some(missing), "")
            .await
            .2["status"],
        "skipped"
    );
    assert_eq!(
        fixture.call(&session, &path, None, "").await.2["next_attempt"],
        2
    );
    assert_eq!(fixture.count("ai_job_attempts"), 1);
    assert_eq!(
        fixture
            .call(&session, &format!("{path}/cancel"), Some(json!({})), "")
            .await
            .2["status"],
        "cancelled"
    );
    assert_eq!(
        fixture
            .call(
                &session,
                "/api/ai/preview/advance",
                Some(followup(id, 2)),
                ""
            )
            .await
            .2["status"],
        "cancelled"
    );
    assert_eq!(fixture.provider.count(), 0);

    *fixture.pdf.hold.lock().unwrap() = None;
    assert_eq!(
        fixture.first(&session, "allowed").await.2["status"],
        "succeeded"
    );
    let (status, _, limited) = fixture.first(&session, "quota").await;
    assert_eq!(status, 429);
    assert_eq!(limited["error"]["code"], "quota_exceeded");
    assert_eq!(fixture.provider.count(), 1);
}

#[tokio::test]
async fn backend_settings_usage_and_preview_are_isolated_across_restarts() {
    let mut fixture = Fixture::new(false, &[]).await;
    let admin = fixture.session(Some(1));
    let reader = fixture.session(Some(2));
    let anonymous = fixture.session(None);
    assert_eq!(fixture.first(&reader, "wrong-mode").await.0, 404);
    let submit =
        |extra| json!({"paper_id":PAPER,"base_url":extra,"api_key":"ignore-this-synthetic-key"});
    let job = fixture
        .call(&reader, "/api/ai/jobs", Some(submit(URL)), "missing")
        .await;
    assert_eq!(job.0, 200);
    assert_eq!(job.2["error"]["code"], "llm_skipped_no_key");
    assert_eq!(fixture.count("jobs"), 0);

    let backend_key = "synthetic-backend-key-12345";
    let backend_url = format!("https://{HOST}/backend");
    let set = |session: &TestSession| {
        let body = serde_urlencoded::to_string([
            ("csrf", session.csrf.as_str()),
            ("api_key", backend_key),
            ("base_url", backend_url.as_str()),
            ("model", "backend-model"),
            ("output_mode", "json_schema"),
        ])
        .unwrap();
        fixture
            .client
            .post(fixture.target("/settings/llm"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, &session.cookie)
            .body(body)
    };
    assert_eq!(
        set(&reader).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        set(&admin).send().await.unwrap().status(),
        StatusCode::SEE_OTHER
    );
    let page = fixture
        .client
        .get(fixture.target("/settings/llm"))
        .header(header::COOKIE, &admin.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = page.text().await.unwrap();
    assert!(html.contains("backend-model") && html.contains("<time datetime="));
    assert!(!html.contains(backend_key) && !html.contains(&backend_url));
    let cipher = |db: &Db| {
        db.read(|connection| {
        Ok(connection.query_row("SELECT base_url_ciphertext, api_key_ciphertext FROM llm_provider_settings WHERE is_active = 1", [],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)))?)
    }).unwrap()
    };
    let saved = cipher(&fixture.web.db);
    let jobs = "/api/ai/jobs";
    let (status, _, queued) = fixture
        .call(&reader, jobs, Some(submit(URL)), "backend-before-preview")
        .await;
    assert_eq!(status, 202);
    assert_eq!(queued["status"], "queued");
    let old_path = format!("{jobs}/{}", queued["job_id"]);
    assert_eq!(fixture.call(&reader, &old_path, None, "").await.2, queued);
    assert_eq!(fixture.provider.count(), 0);
    assert_eq!(fixture.count("ai_job_attempts"), 0);

    fixture.switch_mode(true).await;
    assert_eq!(fixture.call(&reader, &old_path, None, "").await.0, 404);
    assert_eq!(
        fixture
            .call(&reader, jobs, Some(submit(URL)), "wrong-mode")
            .await
            .0,
        404
    );
    let settings = fixture
        .client
        .get(fixture.target("/settings/llm"))
        .header(header::COOKIE, &admin.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::NOT_FOUND);
    let (stop, receiver) = watch::channel(false);
    let preview_worker = tokio::spawn(fixture.service.clone().run(receiver));
    let (_, _, preview) = fixture.first(&anonymous, "during-preview").await;
    assert_eq!(preview["status"], "succeeded");
    assert_eq!(fixture.provider.count(), 1);
    assert_eq!(
        fixture.provider.calls.lock().unwrap()[0].auth,
        format!("Bearer {KEY}")
    );
    assert_eq!(cipher(&fixture.web.db), saved);
    stop.send(true).unwrap();
    preview_worker.await.unwrap();

    fixture.switch_mode(false).await;
    assert_eq!(
        fixture.call(&reader, &old_path, None, "").await.2["status"],
        "cancelled"
    );
    let preview_path = format!("{jobs}/{}", preview["job_id"]);
    assert_eq!(
        fixture.call(&anonymous, &preview_path, None, "").await.0,
        404
    );
    let first = fixture
        .call(&reader, jobs, Some(submit(URL)), "backend-fresh")
        .await
        .2;
    let second = fixture
        .call(&admin, jobs, Some(submit(URL)), "backend-duplicate")
        .await
        .2;
    assert_eq!(first["status"], "queued");
    assert_eq!(second["status"], "queued");
    let (stop, receiver) = watch::channel(false);
    let backend_worker = tokio::spawn(fixture.service.clone().run(receiver));
    for (session, job) in [(&reader, first), (&admin, second)] {
        tokio::time::timeout(Duration::from_secs(3), async {
            let path = format!("{jobs}/{}", job["job_id"]);
            loop {
                let state = fixture.call(session, &path, None, "").await.2;
                if state["status"] == "succeeded" {
                    assert_eq!(state["result"]["model"], "backend-model");
                    break;
                }
                assert!(matches!(
                    state["status"].as_str(),
                    Some("queued" | "running")
                ));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    stop.send(true).unwrap();
    backend_worker.await.unwrap();
    assert_eq!(fixture.provider.count(), 2);
    assert_eq!(fixture.count("paper_ai_results"), 2);
    let calls = fixture.provider.calls.lock().unwrap();
    assert_eq!(calls[1].auth, format!("Bearer {backend_key}"));
    assert_eq!(
        calls[1].url.as_str(),
        format!("{backend_url}/chat/completions")
    );
    assert_eq!(cipher(&fixture.web.db), saved);
}

#[tokio::test]
async fn cancelled_dispatch_fences_followers_and_does_not_block_a_new_job_after_preview_expiry() {
    use crate::ai::InputSource;
    use crate::worker::{InputIdentity, Limits, Reservation};

    let fixture = Fixture::new(false, &[]).await;
    let admin = Owner::User(1);
    let reader = Owner::User(2);
    let credentials = provider::Credentials::validate(
        URL,
        KEY,
        "mock-model",
        OutputMode::JsonSchema,
        &[HOST.to_owned()],
    )
    .unwrap();
    let now = unix_now();
    let input = InputIdentity {
        source: InputSource::OriginalAbstract,
        sha256: "a".repeat(64),
        model: "mock-model".to_owned(),
    };
    let limits = Limits {
        instance_daily: 100,
        owner_daily: 100,
    };
    fixture
        .web
        .db
        .write_tx(|connection| {
            settings::save(connection, &fixture.web.config, 1, &credentials, now)?;
            let submit = |mode, owner, idempotency_key, expires_at| -> crate::Result<i64> {
                let request = Submission {
                    arxiv_id: PAPER,
                    idempotency_key,
                    output_mode: OutputMode::JsonSchema,
                };
                let Submitted::Created(id) =
                    worker::submit(connection, mode, owner, &request, now, expires_at)?
                else {
                    panic!("expected a new job")
                };
                Ok(id)
            };
            let first = submit(Mode::Backend, &admin, "leader", None)?;
            let second = submit(Mode::Backend, &reader, "follower", None)?;
            let preview = submit(Mode::Preview, &reader, "expiring-preview", Some(now + 1))?;
            let job = worker::claim_backend(connection, now, now + 60)?.unwrap();
            assert_eq!(job.id, first);
            assert_eq!(
                worker::reserve(connection, &job, &input, limits, now)?,
                Reservation::Dispatch
            );
            assert_eq!(
                worker::reserve(connection, &job, &input, limits, now)?,
                Reservation::Stale
            );
            let follower = worker::claim_backend(connection, now, now + 60)?.unwrap();
            assert_eq!(follower.id, second);
            assert_eq!(
                worker::reserve(connection, &follower, &input, limits, now)?,
                Reservation::Settled
            );
            assert!(worker::cancel(
                connection,
                Mode::Backend,
                &admin,
                first,
                now
            )?);
            assert!(!worker::fail(
                connection,
                &job,
                provider::unknown_timeout(),
                now
            )?);
            assert_eq!(
                worker::status(connection, Mode::Backend, &reader, second, now)?
                    .unwrap()
                    .status,
                State::ResultUnknown
            );
            assert_eq!(
                worker::metrics(connection, Mode::Backend, now)?.utc_day_calls,
                1
            );
            worker::maintenance(connection, Mode::Backend, now + 2, false)?;
            let count: i64 = connection.query_row(
                "SELECT count(*) FROM jobs WHERE mode = 'preview'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
            let third = submit(Mode::Backend, &reader, "explicit-restart", None)?;
            assert!(third > preview);
            let job = worker::claim_backend(connection, now + 2, now + 60)?.unwrap();
            assert_eq!(job.id, third);
            assert_eq!(
                worker::reserve(connection, &job, &input, limits, now + 2)?,
                Reservation::Dispatch
            );
            worker::maintenance(connection, Mode::Backend, now + 61, false)?;
            assert_eq!(
                worker::status(connection, Mode::Backend, &reader, third, now + 61)?
                    .unwrap()
                    .status,
                State::ResultUnknown
            );
            assert_eq!(
                worker::reserve(connection, &job, &input, limits, now + 61)?,
                Reservation::Stale
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(fixture.provider.count(), 0);
}

#[tokio::test]
async fn backend_settings_authenticate_fields_instances_and_key_versions() {
    let fixture = Fixture::new(false, &[]).await;
    let other = Fixture::new(false, &[]).await;
    let credentials = provider::Credentials::validate(
        URL,
        KEY,
        "mock-model",
        OutputMode::JsonPrompt,
        &[HOST.to_owned()],
    )
    .unwrap();
    let stored = |db: &Db, version| -> (Vec<u8>, Vec<u8>, u16) {
        db.read(|connection| {
            Ok(connection.query_row("SELECT base_url_ciphertext, api_key_ciphertext, key_version FROM llm_provider_settings WHERE config_version = ?1", [version],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?)
        }).unwrap()
    };
    let (first, second) = fixture
        .web
        .db
        .write_tx(|connection| {
            let first = settings::save(connection, &fixture.web.config, 1, &credentials, 1)?;
            let second = settings::save(connection, &fixture.web.config, 1, &credentials, 2)?;
            Ok((first, second))
        })
        .unwrap();
    let (url_1, key_1, _) = stored(&fixture.web.db, first);
    let (url_2, key_2, _) = stored(&fixture.web.db, second);
    for (one, two) in [
        (&url_1, &url_2),
        (&key_1, &key_2),
        (&url_1, &key_1),
        (&url_2, &key_2),
    ] {
        assert_ne!(one[2..14], two[2..14]);
    }
    fixture.assert_no_preview_credentials();

    let current = fixture.web.config.clone();
    let old_env = MapEnv::new()
        .with("LLM_MASTER_KEY_VERSION", "2")
        .with("LLM_MASTER_KEY", "22".repeat(32))
        .with("LLM_ALLOWED_HOSTS", HOST);
    let missing_history =
        Config::from_sources(&ConfigOverrides::default(), &old_env, None).unwrap();
    let rotated_env = old_env.with("LLM_MASTER_KEY_HISTORY", format!("1={MASTER}"));
    let rotated = Config::from_sources(&ConfigOverrides::default(), &rotated_env, None).unwrap();
    let wrong_key = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new()
            .with("LLM_MASTER_KEY", "33".repeat(32))
            .with("LLM_ALLOWED_HOSTS", HOST),
        None,
    )
    .unwrap();
    fixture.web.db.write_tx(|connection| {
        assert_eq!(settings::load(connection, &rotated, second)?.unwrap().key(), KEY);
        assert!(matches!(settings::load(connection, &missing_history, second)?, Err(Code::LlmConfigError)));
        assert!(matches!(settings::load(connection, &wrong_key, second)?, Err(Code::LlmConfigError)));
        let third = settings::save(connection, &rotated, 1, &credentials, 3)?;
        assert_eq!(settings::load(connection, &rotated, third)?.unwrap().key(), KEY);
        assert!(matches!(settings::load(connection, &current, third)?, Err(Code::LlmConfigError)));
        connection.execute("UPDATE llm_provider_settings SET base_url_ciphertext = ?1, api_key_ciphertext = ?2 WHERE config_version = ?3", rusqlite::params![key_1, url_1, first])?;
        assert!(matches!(settings::load(connection, &current, first)?, Err(Code::LlmConfigError)));
        let mut tampered = key_2.clone();
        *tampered.last_mut().unwrap() ^= 1;
        connection.execute("UPDATE llm_provider_settings SET api_key_ciphertext = ?1 WHERE config_version = ?2", rusqlite::params![tampered, second])?;
        assert!(matches!(settings::load(connection, &current, second)?, Err(Code::LlmConfigError)));
        Ok(())
    }).unwrap();
    assert_eq!(stored(&fixture.web.db, second + 1).2, 2);
    other.web.db.write_tx(|connection| {
        let copied = settings::save(connection, &other.web.config, 1, &credentials, 1)?;
        connection.execute("UPDATE llm_provider_settings SET base_url_ciphertext = ?1, api_key_ciphertext = ?2 WHERE config_version = ?3", rusqlite::params![url_2, key_2, copied])?;
        assert!(matches!(settings::load(connection, &other.web.config, copied)?, Err(Code::LlmConfigError)));
        Ok(())
    }).unwrap();
}
