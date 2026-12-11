//! SSR catalog and data access through the normal HTTP routes (AC-003/006/103/104).

mod common;

use std::collections::BTreeSet;

use common::{HttpResponse, RunningServer, http_get, sample_paper, web_config};
use time::OffsetDateTime;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_keeps_upstream_parameters_and_get_range_pagination() {
    let temp = tempfile::tempdir().unwrap();
    let server = RunningServer::start(web_config(temp.path(), &[])).await;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    server
        .db
        .write(|tx| {
            for index in 1..=53 {
                let mut input = sample_paper(&format!("2612.{index:05}"));
                input.title = format!("Graph diffusion study {index:02}");
                input.updated_at = if index <= 2 {
                    now - 2 * 86_400
                } else {
                    now - 600 + index
                };
                input.submitted_at = input.updated_at - 600;
                tx.upsert_paper(&input)?;
            }
            Ok(())
        })
        .unwrap();

    let path = "/?rank=invalid&q=diffus%2A&time_filter=1&skip_have=yes&tags=all&pid=hep-th%2F9901001&svm_c=invalid&page_number=0";
    let page = http_get(server.addr, path).await;
    assert_eq!(page.status, 200, "{}", page.body);
    assert_eq!(paper_ids(&page).len(), 25);
    assert_eq!(paper_ids(&page)[0], "2612.00053");
    let next = pagination(&page, "next");
    for filter in [
        "rank=search",
        "q=diffus*",
        "time_filter=1",
        "skip_have=yes",
        "tags=all",
        "pid=hep-th%2F9901001",
        "svm_c=0.01",
        "page_number=2",
    ] {
        assert!(next.contains(filter), "missing {filter} from {next}");
    }
    assert!(!page.body.contains("rel=\"prev\""));
    let second = http_get(server.addr, &next).await;
    assert_eq!(paper_ids(&second).len(), 25);
    let last = http_get(server.addr, &pagination(&second, "next")).await;
    assert_eq!(paper_ids(&last), ["2612.00003"]);
    assert!(last.body.contains("rel=\"prev\""));
    assert!(!last.body.contains("rel=\"next\""));

    let time = http_get(server.addr, "/?rank=time&page_number=bad").await;
    assert_eq!(paper_ids(&time)[0], "2612.00053");
    let page_three = http_get(server.addr, "/?rank=time&page_number=3").await;
    assert_eq!(
        paper_ids(&page_three),
        ["2612.00003", "2612.00002", "2612.00001"]
    );
    let empty = http_get(server.addr, "/?rank=time&page_number=4").await;
    assert!(empty.body.contains("No papers on this page."));
    assert!(empty.body.contains("rel=\"prev\""));
    let no_match = http_get(server.addr, "/?q=nomatchingwords").await;
    assert!(no_match.body.contains("No papers match this search."));
    assert!(
        http_get(server.addr, "/?rank=search")
            .await
            .body
            .contains("No papers on this page.")
    );
    for path in [
        "/?rank=bad",
        "/?time_filter=1.2",
        "/?rank=pid&pid=2401.00001v2",
    ] {
        assert_eq!(http_get(server.addr, path).await.status, 400, "path {path}");
    }
    let overlong = format!("/?q={}", "a".repeat(257));
    assert_eq!(http_get(server.addr, &overlong).await.status, 400);
    let pending = http_get(server.addr, "/?rank=tags&tags=all&svm_c=0.2").await;
    assert!(
        pending
            .body
            .contains("Sign in to use your tags for recommendations.")
    );
    assert!(pending.body.contains("value=\"0.2\""));
    let similar = http_get(server.addr, "/?rank=pid&pid=2612.00001").await;
    assert_eq!(similar.status, 200);
    assert!(similar.body.contains("current corpus"));
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn random_browse_canonicalizes_seed_and_replays_disjoint_pages() {
    let temp = tempfile::tempdir().unwrap();
    let server = RunningServer::start(web_config(temp.path(), &[])).await;
    server
        .db
        .write(|tx| {
            for index in 1..=51 {
                tx.upsert_paper(&sample_paper(&format!("2401.{index:05}")))?;
            }
            Ok(())
        })
        .unwrap();
    let redirect = http_get(server.addr, "/?rank=random&seed=bad&tags=all").await;
    assert_eq!(redirect.status, 307);
    let url = redirect.header("location").unwrap();
    let params: std::collections::HashMap<String, String> =
        serde_urlencoded::from_str(url.split_once('?').unwrap().1).unwrap();
    assert_eq!(params["rank"], "random");
    assert_eq!(params["tags"], "all");
    assert!(params["seed"].parse::<i64>().unwrap() >= 0);
    let first = http_get(server.addr, url).await;
    let next = pagination(&first, "next");
    assert!(next.contains(&format!("seed={}", params["seed"])));
    let second = http_get(server.addr, &next).await;
    assert_eq!(pagination(&second, "prev"), url);
    let first_ids = paper_ids(&first);
    let second_ids = paper_ids(&second);
    assert_eq!(first_ids, paper_ids(&http_get(server.addr, url).await));
    assert_eq!((first_ids.len(), second_ids.len()), (25, 25));
    assert_eq!(
        first_ids
            .iter()
            .chain(&second_ids)
            .collect::<BTreeSet<_>>()
            .len(),
        50
    );
    let highest_seed = format!("/?rank=random&seed={}", i64::MAX);
    assert_eq!(
        paper_ids(&http_get(server.addr, &highest_seed).await).len(),
        25
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn details_escape_stored_text_and_derive_links_for_historical_ids() {
    let temp = tempfile::tempdir().unwrap();
    let server = RunningServer::start(web_config(temp.path(), &[("LLM_ENABLED", "false")])).await;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    server
        .db
        .write(|tx| {
            let mut paper = sample_paper("hep-th/9901001");
            paper.version = 3;
            paper.title = "Éléments 文献 <em>with markup</em>".into();
            paper.authors = vec!["Étoile 文献".into()];
            paper.abstract_text = "Unsafe-looking text <script>fixture</script> & unicode é".into();
            paper.updated_at = now - 60;
            paper.submitted_at = paper.updated_at - 60;
            paper.abs_url = "https://not-arxiv.invalid/abs/9901001".into();
            paper.pdf_url = "javascript:alert(1)".into();
            tx.upsert_paper(&paper)?;
            for (index, secs) in [7200, 30_000, 100_000, 300_000, 350_000]
                .into_iter()
                .enumerate()
            {
                let mut sample = sample_paper(&format!("2401.{index:05}"));
                sample.updated_at = now - secs;
                sample.submitted_at = sample.updated_at - 60;
                tx.upsert_paper(&sample)?;
            }
            Ok(())
        })
        .unwrap();
    let page = http_get(server.addr, "/inspect?pid=hep-th%2F9901001").await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("<h1>Éléments 文献"));
    assert!(page.body.contains("Étoile 文献"));
    assert!(!page.body.contains("<em>with markup</em>"));
    assert!(!page.body.contains("<script"));
    assert!(!page.body.contains("javascript:") && !page.body.contains("not-arxiv.invalid"));
    assert!(page.body.contains("https://arxiv.org/abs/hep-th/9901001v3"));
    assert!(page.body.contains("https://arxiv.org/pdf/hep-th/9901001v3"));
    assert!(page.body.contains("class=\"primary-category\">cs.CV"));
    assert!(page.body.contains("id=\"weights\""));
    assert!(page.body.contains("id=\"ai-summary\""));
    assert!(
        page.body
            .contains("AI reading is disabled on this instance.")
    );
    assert_eq!(page.header("cache-control"), Some("no-store"));
    assert!(
        page.header("content-security-policy")
            .unwrap()
            .contains("form-action 'self'")
    );
    assert_eq!(http_get(server.addr, "/?q=etoile").await.status, 200);
    assert_eq!(
        paper_ids(&http_get(server.addr, "/?q=etoile").await),
        ["hep-th/9901001"]
    );
    assert_eq!(
        http_get(server.addr, "/inspect?pid=2401.90009")
            .await
            .status,
        404
    );
    assert_eq!(
        http_get(server.addr, "/inspect?pid=hep-th%2F9901001v3")
            .await
            .status,
        400
    );
    assert_eq!(http_get(server.addr, "/inspect").await.status, 400);

    let stats = http_get(server.addr, "/stats").await;
    assert_eq!(stats.status, 200);
    assert!(stats.body.contains("<dt>Papers</dt><dd>6</dd>"));
    for (hours, papers) in [(1, 1), (6, 2), (12, 3), (24, 3), (48, 4), (72, 4), (96, 5)] {
        let unit = if hours == 1 { "hour" } else { "hours" };
        assert!(
            stats
                .body
                .contains(&format!("Last {hours} {unit}</th><td>{papers}</td>")),
            "{hours} hour window"
        );
    }
    assert!(stats.body.contains("Earliest update"));
    assert!(stats.body.contains("Latest update"));
    let about = http_get(server.addr, "/about").await;
    assert_eq!(about.status, 200);
    assert!(
        about.body.contains("TF-IDF")
            && about.body.contains("Search")
            && about.body.contains("AI reading")
    );
    let css = http_get(server.addr, "/static/style.css").await;
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    assert!(css.body.contains("Instrument Serif"));
    assert!(
        about
            .body
            .contains(r#"rel="icon" type="image/png" href="/static/arxide.png""#)
    );
    let logo = http_get(server.addr, "/static/arxide.png").await;
    assert_eq!(logo.status, 200);
    assert_eq!(logo.header("content-type"), Some("image/png"));
    let font = http_get(server.addr, "/static/fonts/instrument-serif-latin.woff2").await;
    assert_eq!(font.header("content-type"), Some("font/woff2"));
    assert!(font.body.starts_with("wOF2"));
    server.stop().await;
}

fn paper_ids(page: &HttpResponse) -> Vec<&str> {
    page.body
        .match_indices("data-paper-id=\"")
        .map(|(pos, field)| page.body[pos + field.len()..].split('"').next().unwrap())
        .collect()
}

fn pagination(page: &HttpResponse, rel: &str) -> String {
    let before_rel = page
        .body
        .split_once(&format!(" rel=\"{rel}\""))
        .expect("pagination link")
        .0;
    let href = before_rel
        .rsplit_once("href=\"")
        .unwrap()
        .1
        .trim_end_matches('"');
    href.replace("&amp;", "&")
        .replace("&#38;", "&")
        .replace("&#x26;", "&")
}
