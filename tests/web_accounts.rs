//! Real TCP provenance, legacy ownership and private POST flows (AC-007/103).

mod common;

use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use arxide::config::{Config, ConfigOverrides, MapEnv};
use arxide::domain::identity::{
    IdentityAdapter, IdentityOutcome, RequestContext, Role, TrustedProxyAdapter,
};
use arxide::ingest::import::{self, ExportPackage, IdentityMap, ImportMode};
use common::{HttpResponse, RunningServer, http_request, web_config};
use rusqlite::params;

const ISSUER: &str = "arxide-test-proxy";
const SUBJECT: &str = "x-arxide-subject";
const USERNAME: &str = "x-arxide-username";
const EMAIL: &str = "x-arxide-email";
const ALICE: &str = "alice-stable-id";
const BOB: &str = "bob-stable-id";

fn proxy_config(dir: &Path, admin: &str) -> Config {
    web_config(
        dir,
        &[
            ("ARXIDE_ENV", "production"),
            ("TRUSTED_PROXY_CIDRS", "127.0.0.1/32"),
            ("TRUSTED_PROXY_ISSUER", ISSUER),
            ("TRUSTED_PROXY_ADMIN_SUBJECTS", admin),
        ],
    )
}

#[test]
fn configuration_gates_development_login_and_validates_the_proxy_pair_and_headers() {
    let base = MapEnv::new().with("SESSION_SECRET", common::session_key_ring(&[("test", 1)]));
    let parse = |env: &MapEnv| Config::from_sources(&ConfigOverrides::default(), env, None);
    for env in [
        base.clone()
            .with("ARXIDE_ENV", "production")
            .with("ENABLE_DEV_LOGIN", "true"),
        base.clone().with("TRUSTED_PROXY_CIDRS", "127.0.0.1/32"),
        base.clone().with("TRUSTED_PROXY_ISSUER", ISSUER),
        base.clone()
            .with("TRUSTED_PROXY_ISSUER", ISSUER)
            .with("TRUSTED_PROXY_CIDRS", "bad/99"),
        base.clone()
            .with("TRUSTED_PROXY_ISSUER", ISSUER)
            .with("TRUSTED_PROXY_CIDRS", "127.0.0.1/32")
            .with("TRUSTED_PROXY_USERNAME_HEADER", SUBJECT),
        base.clone()
            .with(
                "TRUSTED_PROXY_ISSUER",
                arxide::domain::identity::DEV_LOGIN_ISSUER,
            )
            .with("TRUSTED_PROXY_CIDRS", "127.0.0.1/32"),
    ] {
        assert!(parse(&env).is_err());
    }
    assert!(parse(&base).unwrap().trusted_proxy.is_none());
    let trusted = parse(
        &base
            .with("TRUSTED_PROXY_ISSUER", ISSUER)
            .with("TRUSTED_PROXY_CIDRS", "127.0.0.1/32, ::1/128")
            .with("TRUSTED_PROXY_SUBJECT_HEADER", "X-Replaced-Subject")
            .with("TRUSTED_PROXY_ADMIN_SUBJECTS", ALICE),
    )
    .unwrap()
    .trusted_proxy
    .unwrap();
    let trusted = TrustedProxyAdapter(trusted);
    for (source, is_trusted) in [
        ("::ffff:127.0.0.1", true),
        ("::1", true),
        ("::ffff:127.0.0.2", false),
    ] {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-replaced-subject", ALICE.parse().unwrap());
        let result = trusted.identify(&RequestContext {
            peer_addr: source.parse().unwrap(),
            headers,
        });
        if is_trusted {
            let IdentityOutcome::Identified(identity) = result else {
                panic!("trusted source {source}")
            };
            assert_eq!(identity.subject, ALICE);
            assert_eq!(identity.username, ALICE);
            assert!(identity.roles.contains(&Role::Admin));
        } else {
            assert_eq!(result, IdentityOutcome::Anonymous);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_peer_and_scrubbing_proxy_own_identity_and_restore_the_legacy_claim() {
    let dir = tempfile::tempdir().unwrap();
    let server = RunningServer::start(proxy_config(dir.path(), ALICE)).await;
    seed_import(&server);
    let original_alice = user_id(&server, ALICE);
    let untrusted: IpAddr = "127.0.0.2".parse().unwrap();
    let trusted: IpAddr = "127.0.0.1".parse().unwrap();

    let (cookie, token) = anonymous_form(server.addr, Some(untrusted)).await;
    let spoofed = [
        (SUBJECT, ALICE),
        (USERNAME, "Forged name"),
        (EMAIL, "wrong@example.org"),
        ("x-forwarded-for", "127.0.0.1"),
        ("forwarded", "for=127.0.0.1"),
    ];
    let direct = post(
        server.addr,
        Some(untrusted),
        "/login",
        Some(&cookie),
        &spoofed,
        &[("csrf", &token)],
    )
    .await;
    assert_eq!(direct.status, 401);
    let unauthenticated = get(
        server.addr,
        Some(trusted),
        "/profile",
        Some(&cookie),
        &spoofed,
    )
    .await;
    assert!(!unauthenticated.body.contains("legacy-alice"));
    assert!(!unauthenticated.body.contains("wrong@example.org"));

    let (unauth_proxy, proxy_task) = test_proxy(server.addr, None).await;
    let stripped = post(
        unauth_proxy,
        Some(untrusted),
        "/login",
        Some(&cookie),
        &spoofed,
        &[("csrf", &token)],
    )
    .await;
    assert_eq!(
        stripped.status, 401,
        "proxy must remove all client identity headers"
    );
    proxy_task.abort();

    for bad in [
        vec![(SUBJECT, ALICE), (SUBJECT, BOB)],
        vec![(SUBJECT, "alice-stable-id,bob-stable-id")],
        vec![
            (SUBJECT, ALICE),
            (USERNAME, "name"),
            (USERNAME, "second name"),
        ],
        vec![(SUBJECT, ALICE), (EMAIL, "a@example.org,b@example.org")],
    ] {
        assert_eq!(
            post(
                server.addr,
                Some(trusted),
                "/login",
                Some(&cookie),
                &bad,
                &[("csrf", &token)]
            )
            .await
            .status,
            401
        );
    }
    let (another_cookie, another_token) = anonymous_form(server.addr, Some(trusted)).await;
    assert_eq!(
        post(
            server.addr,
            Some(trusted),
            "/login",
            Some(&another_cookie),
            &[(SUBJECT, ALICE)],
            &[("csrf", &token)]
        )
        .await
        .status,
        403
    );
    assert_eq!(
        post(
            server.addr,
            Some(trusted),
            "/login",
            Some(&another_cookie),
            &[(SUBJECT, ALICE)],
            &[("csrf", &another_token), ("username", ALICE)]
        )
        .await
        .status,
        401
    );
    assert_eq!(common::count_rows(&server.db, "users"), 2);

    let (authenticated_proxy, proxy_task) = test_proxy(server.addr, Some(ALICE)).await;
    let started = post(
        authenticated_proxy,
        Some(untrusted),
        "/login",
        Some(&cookie),
        &[
            (SUBJECT, BOB),
            (EMAIL, "fake@example.org"),
            (USERNAME, "Forged name"),
        ],
        &[("csrf", &token)],
    )
    .await;
    assert_eq!(started.status, 303);
    assert_eq!(started.header("location"), Some("/profile"));
    let alice_cookie = cookie_value(&started);
    assert_ne!(alice_cookie, cookie);
    let cookie_header = started.header("set-cookie").unwrap();
    for attribute in ["HttpOnly", "SameSite=Lax", "Secure", "Path=/"] {
        assert!(cookie_header.contains(attribute), "missing {attribute}");
    }
    let profile = get(
        server.addr,
        Some(untrusted),
        "/profile",
        Some(&alice_cookie),
        &[(SUBJECT, BOB)],
    )
    .await;
    assert!(profile.body.contains("legacy-alice"));
    assert!(profile.body.contains("alice@example.org"));
    assert!(profile.body.contains("Administrator"));
    assert!(profile.body.contains("todo") && profile.body.contains("empty"));
    assert!(!profile.body.contains("legacy-bob") && !profile.body.contains("Forged name"));
    assert_eq!(user_id(&server, ALICE), original_alice);
    let last_active_at = server
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT last_active_at FROM users WHERE user_id = ?1",
                [original_alice],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert!(last_active_at > 1_700_000_000);
    // The original anonymous session was revoked by the login transaction.
    assert_eq!(
        post(
            authenticated_proxy,
            Some(untrusted),
            "/login",
            Some(&cookie),
            &[],
            &[("csrf", &token)]
        )
        .await
        .status,
        403
    );
    proxy_task.abort();

    let impostor = login_issuer_user(server.addr, "legacy-alice").await;
    let profile = get(server.addr, Some(trusted), "/profile", Some(&impostor), &[]).await;
    assert!(
        profile.body.contains("legacy-alice"),
        "this is a distinct external subject with the same display name"
    );
    assert!(!profile.body.contains("alice@example.org"));
    assert!(!profile.body.contains("todo"));
    assert_ne!(user_id(&server, "legacy-alice"), original_alice);
    server.stop().await;

    let downgraded = RunningServer::start(proxy_config(dir.path(), "")).await;
    let profile = get(
        downgraded.addr,
        Some(untrusted),
        "/profile",
        Some(&alice_cookie),
        &[],
    )
    .await;
    assert!(profile.body.contains("alice@example.org"));
    assert!(!profile.body.contains("Administrator"));
    downgraded.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tags_and_email_are_user_scoped_and_logout_revokes_the_original_cookie() {
    let dir = tempfile::tempdir().unwrap();
    let server = RunningServer::start(proxy_config(dir.path(), ALICE)).await;
    seed_import(&server);
    let alice = login_issuer_user(server.addr, ALICE).await;
    let bob = login_issuer_user(server.addr, BOB).await;
    let alice_profile = get(server.addr, None, "/profile", Some(&alice), &[]).await;
    let bob_profile = get(server.addr, None, "/profile", Some(&bob), &[]).await;
    let alice_csrf = csrf(&alice_profile);
    let bob_csrf = csrf(&bob_profile);
    assert_ne!(alice_csrf, bob_csrf);
    assert!(!bob_profile.body.contains("todo") && !bob_profile.body.contains("alice@example.org"));
    assert!(bob_profile.body.contains("reading"));
    let default = get(server.addr, None, "/?q=retrieval", Some(&alice), &[]).await;
    assert!(default.body.contains("data-paper-id=\"2401.00001\""));
    let excluded = get(
        server.addr,
        None,
        "/?skip_have=yes&q=retrieval",
        Some(&alice),
        &[],
    )
    .await;
    assert!(!excluded.body.contains("data-paper-id=\"2401.00001\""));
    let bobs = get(
        server.addr,
        None,
        "/?skip_have=yes&q=retrieval",
        Some(&bob),
        &[],
    )
    .await;
    assert!(bobs.body.contains("data-paper-id=\"2401.00001\""));
    let tag_rank = get(
        server.addr,
        None,
        "/?rank=tags&tags=all,reading",
        Some(&bob),
        &[],
    )
    .await;
    assert!(
        tag_rank.body.contains("Unavailable tags:") && tag_rank.body.contains("current corpus")
    );

    let strange_tag = "笔记 / \"<mark>lit</mark>\" & science";
    let overlong_tag = "x".repeat(129);
    let detail_path = "/inspect?pid=hep-th%2F9901001";
    let do_tag = |route, cookie, csrf, tag, return_to| {
        historical_tag_action(server.addr, route, cookie, csrf, tag, return_to)
    };
    assert_eq!(
        do_tag("/add", &alice, &bob_csrf, strange_tag, detail_path)
            .await
            .status,
        403
    );
    let baseline = common::count_rows(&server.db, "tagged_papers");
    assert_eq!(
        do_tag("/add", &alice, &alice_csrf, "all", detail_path)
            .await
            .status,
        400
    );
    assert_eq!(
        do_tag("/add", &alice, &alice_csrf, "null", detail_path)
            .await
            .status,
        400
    );
    assert_eq!(
        do_tag("/add", &alice, &alice_csrf, &overlong_tag, detail_path)
            .await
            .status,
        400
    );
    let no_user = post(
        server.addr,
        None,
        "/add",
        None,
        &[],
        &[
            ("csrf", &alice_csrf),
            ("pid", "hep-th/9901001"),
            ("tag", strange_tag),
        ],
    )
    .await;
    assert_eq!(no_user.status, 401);
    assert_eq!(common::count_rows(&server.db, "tagged_papers"), baseline);
    let added = do_tag("/add", &alice, &alice_csrf, strange_tag, detail_path).await;
    assert_eq!(added.status, 303);
    assert_eq!(added.header("location"), Some(detail_path));
    let duplicate = do_tag(
        "/add",
        &alice,
        &alice_csrf,
        strange_tag,
        "//outside.invalid",
    )
    .await;
    assert_eq!(duplicate.header("location"), Some("/"));
    assert_eq!(
        common::count_rows(&server.db, "tagged_papers"),
        baseline + 1
    );
    let rendered_tag_suffix = "&#38; science";
    let detail = get(server.addr, None, detail_path, Some(&alice), &[]).await;
    assert!(detail.body.contains("笔记 / ") && detail.body.contains(rendered_tag_suffix));
    assert!(!detail.body.contains("<mark>lit</mark>"));
    let bobs_detail = get(server.addr, None, detail_path, Some(&bob), &[]).await;
    assert!(
        !bobs_detail.body.contains(rendered_tag_suffix)
            && bobs_detail.body.contains("<li>reading</li>")
    );
    let foreign_tag = do_tag("/sub", &bob, &bob_csrf, strange_tag, detail_path).await;
    assert_eq!(foreign_tag.status, 303);
    assert_eq!(
        common::count_rows(&server.db, "tagged_papers"),
        baseline + 1
    );
    let own_remove = do_tag("/sub", &alice, &alice_csrf, strange_tag, detail_path).await;
    assert_eq!(own_remove.status, 303);
    assert_eq!(common::count_rows(&server.db, "tagged_papers"), baseline);
    let profile = get(server.addr, None, "/profile", Some(&alice), &[]).await;
    assert!(
        !profile.body.contains("science"),
        "the last removal deletes the empty tag"
    );

    let alice_id = user_id(&server, ALICE);
    let imported_long_tag = format!("Archive {}", "图".repeat(145));
    server
        .db
        .write_tx(|conn| {
            conn.execute(
                "INSERT INTO tags(user_id, name, created_at) VALUES (?1, ?2, 0)",
                params![alice_id, imported_long_tag],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        do_tag("/add", &alice, &alice_csrf, &imported_long_tag, detail_path)
            .await
            .status,
        303
    );
    assert_eq!(
        do_tag("/sub", &alice, &alice_csrf, &imported_long_tag, detail_path)
            .await
            .status,
        303
    );
    let remove_absent_paper = do_tag("/sub", &alice, &alice_csrf, "empty", detail_path).await;
    assert_eq!(remove_absent_paper.status, 303);
    let profile = get(server.addr, None, "/profile", Some(&alice), &[]).await;
    assert!(profile.body.contains("name=\"tag\" value=\"empty\""));
    let remove_migrated_empty = post(
        server.addr,
        None,
        "/del",
        Some(&alice),
        &[],
        &[("csrf", &alice_csrf), ("tag", "empty")],
    )
    .await;
    assert_eq!(remove_migrated_empty.status, 303);
    let other_whole = post(
        server.addr,
        None,
        "/del",
        Some(&bob),
        &[],
        &[("csrf", &bob_csrf), ("tag", "todo")],
    )
    .await;
    assert_eq!(other_whole.status, 303);
    let profile = get(server.addr, None, "/profile", Some(&alice), &[]).await;
    assert!(!profile.body.contains("name=\"tag\" value=\"empty\""));
    assert!(profile.body.contains("name=\"tag\" value=\"todo\""));
    let removed = post(
        server.addr,
        None,
        "/del",
        Some(&alice),
        &[],
        &[
            ("csrf", &alice_csrf),
            ("tag", "todo"),
            ("return_to", "https://outside.invalid"),
        ],
    )
    .await;
    assert_eq!(removed.header("location"), Some("/profile"));
    assert_eq!(
        common::count_rows(&server.db, "tagged_papers"),
        baseline - 2
    );

    let bad_email = post(
        server.addr,
        None,
        "/register_email",
        Some(&alice),
        &[],
        &[("csrf", &alice_csrf), ("email", "bad address")],
    )
    .await;
    assert_eq!(bad_email.status, 400);
    let wrong_token = post(
        server.addr,
        None,
        "/register_email",
        Some(&bob),
        &[],
        &[("csrf", &alice_csrf), ("email", "alice-attack@example.org")],
    )
    .await;
    assert_eq!(wrong_token.status, 403);
    let saved = post(
        server.addr,
        None,
        "/register_email",
        Some(&alice),
        &[],
        &[("csrf", &alice_csrf), ("email", "reader+lab@example.org")],
    )
    .await;
    assert_eq!(saved.status, 303);
    let settings = get(
        server.addr,
        None,
        saved.header("location").unwrap(),
        Some(&alice),
        &[],
    )
    .await;
    assert!(
        settings.body.contains("Email settings saved.")
            && settings.body.contains("reader+lab@example.org")
    );
    assert!(
        !get(server.addr, None, "/profile", Some(&bob), &[])
            .await
            .body
            .contains("reader+lab@example.org")
    );
    let cleared = post(
        server.addr,
        None,
        "/register_email",
        Some(&alice),
        &[],
        &[("csrf", &alice_csrf), ("email", "")],
    )
    .await;
    assert_eq!(cleared.status, 303);
    assert!(
        !get(server.addr, None, "/profile", Some(&alice), &[])
            .await
            .body
            .contains("reader+lab@example.org")
    );

    for route in [
        "/add",
        "/sub",
        "/del",
        "/logout",
        "/register_email",
        "/login",
    ] {
        assert_eq!(
            get(server.addr, None, route, Some(&alice), &[])
                .await
                .status,
            405,
            "route {route}"
        );
    }
    assert_eq!(
        get(
            server.addr,
            None,
            "/add/hep-th/9901001/tag",
            Some(&alice),
            &[]
        )
        .await
        .status,
        404
    );
    let logout = post(
        server.addr,
        None,
        "/logout",
        Some(&alice),
        &[],
        &[("csrf", &alice_csrf)],
    )
    .await;
    assert_eq!(logout.status, 303);
    let clear_cookie = logout.header("set-cookie").unwrap();
    for attribute in [
        "arxide_session=;",
        "Max-Age=0",
        "HttpOnly",
        "SameSite=Lax",
        "Secure",
    ] {
        assert!(clear_cookie.contains(attribute));
    }
    let replay = do_tag("/add", &alice, &alice_csrf, strange_tag, detail_path).await;
    assert_eq!(replay.status, 401);
    let old = get(server.addr, None, "/profile", Some(&alice), &[]).await;
    assert!(!old.body.contains("legacy-alice"));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn development_session_is_unusable_after_disabling_the_option_or_switching_to_production() {
    let dir = tempfile::tempdir().unwrap();
    let dev = RunningServer::start(web_config(dir.path(), &[("ENABLE_DEV_LOGIN", "true")])).await;
    let (anonymous, token) = anonymous_form(dev.addr, None).await;
    let login = post(
        dev.addr,
        None,
        "/login",
        Some(&anonymous),
        &[],
        &[("csrf", &token), ("username", "<b>开发用户</b>")],
    )
    .await;
    assert_eq!(login.status, 303);
    let cookie = cookie_value(&login);
    assert!(!login.header("set-cookie").unwrap().contains("Secure"));
    let profile = get(dev.addr, None, "/profile", Some(&cookie), &[]).await;
    assert!(profile.body.contains("开发用户") && !profile.body.contains("<b>开发用户</b>"));
    let csrf = csrf(&profile);
    dev.stop().await;

    for env in ["development", "production"] {
        let disabled = RunningServer::start(web_config(dir.path(), &[("ARXIDE_ENV", env)])).await;
        let profile = get(disabled.addr, None, "/profile", Some(&cookie), &[]).await;
        assert!(!profile.body.contains("开发用户"));
        assert!(!profile.body.contains("Development username"));
        assert_eq!(
            post(
                disabled.addr,
                None,
                "/register_email",
                Some(&cookie),
                &[],
                &[
                    ("csrf", &csrf),
                    ("email", "invalid-private-write@example.org")
                ]
            )
            .await
            .status,
            401
        );
        disabled.stop().await;
    }
}

fn seed_import(server: &RunningServer) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy/baseline");
    let package = ExportPackage::load(&folder.join("export")).unwrap();
    let identity = IdentityMap::load(&folder.join("identity-map.jsonl")).unwrap();
    let result = import::run(&server.db, &package, &identity, ImportMode::Import).unwrap();
    assert!(!result.failed());
}

fn user_id(server: &RunningServer, subject: &str) -> i64 {
    server
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT user_id FROM users WHERE issuer = ?1 AND subject = ?2",
                params![ISSUER, subject],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

async fn get(
    addr: SocketAddr,
    source: Option<IpAddr>,
    path: &str,
    cookie: Option<&str>,
    extra: &[(&str, &str)],
) -> HttpResponse {
    let mut headers = extra.to_vec();
    if let Some(cookie) = cookie {
        headers.push(("Cookie", cookie));
    }
    http_request(addr, source, "GET", path, &headers, "").await
}

async fn post(
    addr: SocketAddr,
    source: Option<IpAddr>,
    path: &str,
    cookie: Option<&str>,
    extra: &[(&str, &str)],
    fields: &[(&str, &str)],
) -> HttpResponse {
    let mut headers = extra.to_vec();
    headers.push(("Content-Type", "application/x-www-form-urlencoded"));
    if let Some(cookie) = cookie {
        headers.push(("Cookie", cookie));
    }
    let body = serde_urlencoded::to_string(fields).unwrap();
    http_request(addr, source, "POST", path, &headers, &body).await
}

async fn historical_tag_action(
    addr: SocketAddr,
    route: &str,
    cookie: &str,
    csrf: &str,
    tag: &str,
    return_to: &str,
) -> HttpResponse {
    post(
        addr,
        None,
        route,
        Some(cookie),
        &[],
        &[
            ("csrf", csrf),
            ("pid", "hep-th/9901001"),
            ("tag", tag),
            ("return_to", return_to),
        ],
    )
    .await
}

async fn anonymous_form(addr: SocketAddr, source: Option<IpAddr>) -> (String, String) {
    let response = get(addr, source, "/profile", None, &[]).await;
    assert_eq!(response.status, 200);
    (cookie_value(&response), csrf(&response))
}

async fn login_issuer_user(addr: SocketAddr, subject: &str) -> String {
    let (cookie, csrf) = anonymous_form(addr, None).await;
    let response = post(
        addr,
        None,
        "/login",
        Some(&cookie),
        &[(SUBJECT, subject)],
        &[("csrf", &csrf)],
    )
    .await;
    assert_eq!(response.status, 303, "{}", response.body);
    cookie_value(&response)
}

fn cookie_value(response: &HttpResponse) -> String {
    response
        .header("set-cookie")
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn csrf(response: &HttpResponse) -> String {
    response
        .body
        .split_once("name=\"csrf\" value=\"")
        .expect("CSRF control")
        .1
        .split('"')
        .next()
        .unwrap()
        .to_owned()
}

async fn test_proxy(
    target: SocketAddr,
    authenticated_subject: Option<&'static str>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::header;
    use axum::response::Response;

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .local_address("127.0.0.1".parse::<IpAddr>().unwrap())
        .build()
        .unwrap();
    let proxy = axum::Router::new().fallback(move |request: Request| {
        let client = client.clone();
        async move {
            let (mut parts, body) = request.into_parts();
            for name in [SUBJECT, USERNAME, EMAIL] {
                parts.headers.remove(name);
            }
            if let Some(subject) = authenticated_subject {
                parts.headers.insert(SUBJECT, subject.parse().unwrap());
                parts
                    .headers
                    .insert(USERNAME, "Authenticated proxy name".parse().unwrap());
            }
            for name in [header::HOST, header::CONNECTION, header::CONTENT_LENGTH] {
                parts.headers.remove(name);
            }
            let bytes = to_bytes(body, 32 * 1024).await.unwrap();
            let response = client
                .request(parts.method, format!("http://{target}{}", parts.uri))
                .headers(parts.headers)
                .body(bytes)
                .send()
                .await
                .unwrap();
            let status = response.status();
            let mut headers = response.headers().clone();
            for name in [
                header::CONTENT_LENGTH,
                header::CONNECTION,
                header::TRANSFER_ENCODING,
            ] {
                headers.remove(name);
            }
            let mut forwarded = Response::new(Body::from(response.bytes().await.unwrap()));
            *forwarded.status_mut() = status;
            *forwarded.headers_mut() = headers;
            forwarded
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, proxy).await.unwrap() });
    (addr, task)
}
