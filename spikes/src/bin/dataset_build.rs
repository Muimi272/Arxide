//! Phase 0 spike: build a reproducible arXiv benchmark corpus.
//!
//! Fetches papers from the official Atom API (HTTPS, single connection, minimum
//! request interval, `Retry-After` aware) and writes one JSON object per line
//! plus a manifest with a SHA-256 of the corpus. The corpus is benchmark input
//! only; it is never committed.
//!
//! Usage:
//!   dataset_build --out <file.jsonl> [--count 30000] [--page-size 2000]
//!                 [--categories cs.CV,cs.LG,...] [--min-interval-ms 3000]
//!                 [--start 0] [--max-pages 1000]

use anyhow::{Context, Result, bail};
use quick_xml::events::Event;
use quick_xml::reader::Reader;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://export.arxiv.org/api/query";
const DEFAULT_CATEGORIES: &str = "cs.CV,cs.LG,cs.CL,cs.AI,cs.NE,cs.RO";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Paper {
    /// Versionless canonical arXiv id, e.g. `2301.00001` or `hep-th/9901001`.
    id: String,
    version: u32,
    /// id with version suffix, e.g. `2301.00001v2`.
    idv: String,
    title: String,
    summary: String,
    authors: Vec<String>,
    categories: Vec<String>,
    primary_category: String,
    published: String,
    updated: String,
    published_ts: i64,
    updated_ts: i64,
    abs_url: String,
    pdf_url: String,
}

#[derive(Debug, Serialize)]
struct Manifest {
    corpus_file: String,
    paper_count: usize,
    categories: Vec<String>,
    search_query: String,
    page_size: usize,
    min_interval_ms: u64,
    window_days: u32,
    max_start: usize,
    windows: usize,
    requests: usize,
    oldest_window_start: String,
    newest_window_end: String,
    fetched_at_unix: i64,
    sha256: String,
    api_base: String,
    notes: &'static str,
}

struct Args {
    out: PathBuf,
    count: usize,
    page_size: usize,
    categories: Vec<String>,
    min_interval_ms: u64,
    window_days: u32,
    max_start: usize,
    from: Option<i64>,
    to: Option<i64>,
}

fn parse_args() -> Result<Args> {
    let mut out = None;
    let mut count = 30_000usize;
    let mut page_size = 2_000usize;
    let mut categories: Vec<String> = DEFAULT_CATEGORIES
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    let mut min_interval_ms = 3_000u64;
    let mut window_days = 7u32;
    let mut max_start = 9_000usize;
    let mut from = None;
    let mut to = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut next = || it.next().context("missing value for argument");
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(next()?)),
            "--count" => count = next()?.parse().context("--count")?,
            "--page-size" => page_size = next()?.parse().context("--page-size")?,
            "--categories" => {
                categories = next()?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "--min-interval-ms" => {
                min_interval_ms = next()?.parse().context("--min-interval-ms")?
            }
            "--window-days" => window_days = next()?.parse().context("--window-days")?,
            "--max-start" => max_start = next()?.parse().context("--max-start")?,
            "--from" => from = Some(parse_day(&next()?)?),
            "--to" => to = Some(parse_day(&next()?)?),
            other => bail!("unknown argument: {other}"),
        }
    }
    let out = out.context("--out is required")?;
    if categories.is_empty() {
        bail!("--categories must not be empty");
    }
    if page_size == 0 || page_size > 2_000 {
        bail!("--page-size must be within 1..=2000");
    }
    if window_days == 0 {
        bail!("--window-days must be positive");
    }
    Ok(Args {
        out,
        count,
        page_size,
        categories,
        min_interval_ms,
        window_days,
        max_start,
        from,
        to,
    })
}

struct Fetcher {
    client: reqwest::blocking::Client,
    min_interval: Duration,
    last: Instant,
}

impl Fetcher {
    fn new(min_interval: Duration) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .user_agent("arxide-phase0-spike/0.1 (benchmark corpus builder)")
            .redirect(reqwest::redirect::Policy::limited(2))
            .build()?;
        Ok(Self {
            client,
            min_interval,
            last: Instant::now() - min_interval,
        })
    }

    fn get(&mut self, url: &str) -> Result<String> {
        const BACKOFF_SECS: [u64; 3] = [5, 15, 45];
        let mut attempt = 0usize;
        loop {
            let waited = self.last.elapsed();
            if waited < self.min_interval {
                sleep(self.min_interval - waited);
            }
            self.last = Instant::now();

            let response = self.client.get(url).send();
            match response {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp.text()?);
                    }
                    if status.as_u16() == 429 {
                        let retry_after = resp
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<u64>().ok())
                            .unwrap_or(30);
                        eprintln!("arxiv rate limited, Retry-After={retry_after}s");
                        sleep(Duration::from_secs(retry_after.min(300)));
                        attempt += 1;
                        if attempt > BACKOFF_SECS.len() {
                            bail!("arxiv kept rate limiting after {attempt} attempts");
                        }
                        continue;
                    }
                    if status.is_server_error() && attempt < BACKOFF_SECS.len() {
                        let wait = BACKOFF_SECS[attempt];
                        eprintln!("arxiv status {status}, retrying in {wait}s");
                        sleep(Duration::from_secs(wait));
                        attempt += 1;
                        continue;
                    }
                    bail!("arxiv returned unexpected status {status}");
                }
                Err(err) => {
                    if attempt < BACKOFF_SECS.len() {
                        let wait = BACKOFF_SECS[attempt];
                        eprintln!("arxiv transport error ({err}), retrying in {wait}s");
                        sleep(Duration::from_secs(wait));
                        attempt += 1;
                        continue;
                    }
                    return Err(err).context("arxiv request failed");
                }
            }
        }
    }
}

#[derive(Default)]
struct EntryAcc {
    id: String,
    title: String,
    summary: String,
    authors: Vec<String>,
    categories: Vec<String>,
    primary_category: String,
    published: String,
    updated: String,
    in_author: bool,
    current_author: String,
}

fn local_name(e: &quick_xml::events::BytesStart<'_>) -> String {
    e.local_name().as_ref().to_string()
}

/// Resolve an entity reference event. arXiv feeds only use the five predefined
/// XML entities and numeric character references.
fn resolve_entity(r: &quick_xml::events::BytesRef<'_>) -> Result<String> {
    if let Some(c) = r.resolve_char_ref()? {
        return Ok(c.to_string());
    }
    let resolved = match r.as_ref() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        other => bail!("unsupported entity reference &{other};"),
    };
    Ok(resolved.to_string())
}

fn attr_value(e: &quick_xml::events::BytesStart<'_>, wanted: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.local_name().as_ref() == wanted {
            return attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned());
        }
    }
    None
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse `.../abs/<id>v<n>` into (versionless id, version).
fn parse_arxiv_id(url: &str) -> Result<(String, u32)> {
    let rest = url
        .split("/abs/")
        .nth(1)
        .map(|s| s.trim().to_string())
        .with_context(|| format!("no /abs/ segment in {url}"))?;
    if rest.is_empty() {
        bail!("empty arXiv id in {url}");
    }
    if let Some(ix) = rest.rfind('v') {
        let (raw, ver) = rest.split_at(ix);
        let digits = &ver[1..];
        if ix > 0 && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            return Ok((raw.to_string(), digits.parse::<u32>()?));
        }
    }
    Ok((rest, 1))
}

/// Parse `YYYY-MM-DDTHH:MM:SSZ` into a UTC unix timestamp.
fn parse_utc(ts: &str) -> Result<i64> {
    let ts = ts.trim();
    let body = ts.strip_suffix('Z').unwrap_or(ts);
    let (date, time) = body.split_once('T').context("missing T separator")?;
    let mut d = date.split('-');
    let year: i64 = d.next().context("year")?.parse()?;
    let month: i64 = d.next().context("month")?.parse()?;
    let day: i64 = d.next().context("day")?.parse()?;
    let mut t = time.split(':');
    let hour: i64 = t.next().context("hour")?.parse()?;
    let minute: i64 = t.next().context("minute")?.parse()?;
    let second: i64 = t.next().unwrap_or("0").parse()?;
    // days_from_civil, Howard Hinnant's algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Format a UTC timestamp as `YYYYMMDDHHMM`, the arXiv date range granularity.
fn format_minute(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// Accept `YYYY-MM-DD` or `YYYYMMDD` and return midnight UTC.
fn parse_day(s: &str) -> Result<i64> {
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 8 {
        bail!("expected YYYY-MM-DD or YYYYMMDD, got {s}");
    }
    parse_utc(&format!(
        "{}-{}-{}T00:00:00Z",
        &digits[0..4],
        &digits[4..6],
        &digits[6..8]
    ))
}

fn parse_total_results(xml: &str) -> Option<usize> {
    let start = xml.find("<opensearch:totalResults")?;
    let rest = &xml[start..];
    let open = rest.find('>')? + 1;
    let close = rest[open..].find('<')?;
    rest[open..open + close].trim().parse().ok()
}

fn push_text(acc: &mut EntryAcc, stack: &[String], text: &str) {
    match stack.last().map(String::as_str) {
        Some("title") => acc.title.push_str(text),
        Some("summary") => acc.summary.push_str(text),
        Some("id") => acc.id.push_str(text),
        Some("published") => acc.published.push_str(text),
        Some("updated") => acc.updated.push_str(text),
        Some("name") if acc.in_author => acc.current_author.push_str(text),
        _ => {}
    }
}

fn parse_feed(xml: &str) -> Result<Vec<Paper>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = false;
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut acc: Option<EntryAcc> = None;
    let mut out = Vec::new();

    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) => {
                let name = local_name(&e);
                if name == "entry" {
                    acc = Some(EntryAcc::default());
                } else if let Some(a) = acc.as_mut() {
                    match name.as_str() {
                        "author" => {
                            a.in_author = true;
                            a.current_author.clear();
                        }
                        "category" => {
                            if let Some(term) = attr_value(&e, "term") {
                                a.categories.push(term);
                            }
                        }
                        "primary_category" => {
                            if let Some(term) = attr_value(&e, "term") {
                                a.primary_category = term;
                            }
                        }
                        _ => {}
                    }
                }
                stack.push(name);
            }
            Event::Empty(e) => {
                let name = local_name(&e);
                if let Some(a) = acc.as_mut() {
                    match name.as_str() {
                        "category" => {
                            if let Some(term) = attr_value(&e, "term") {
                                a.categories.push(term);
                            }
                        }
                        "primary_category" => {
                            if let Some(term) = attr_value(&e, "term") {
                                a.primary_category = term;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Text(t) => {
                if let Some(a) = acc.as_mut() {
                    let text = t.xml10_content();
                    push_text(a, &stack, &text);
                }
            }
            Event::CData(t) => {
                if let Some(a) = acc.as_mut() {
                    push_text(a, &stack, &t);
                }
            }
            Event::GeneralRef(r) => {
                if let Some(a) = acc.as_mut() {
                    let text = resolve_entity(&r)?;
                    push_text(a, &stack, &text);
                }
            }
            Event::End(e) => {
                let name = e.local_name().as_ref().to_string();
                if name == "author" {
                    if let Some(a) = acc.as_mut() {
                        let author = collapse_ws(&a.current_author);
                        if !author.is_empty() {
                            a.authors.push(author);
                        }
                        a.in_author = false;
                    }
                } else if name == "entry" {
                    if let Some(a) = acc.take() {
                        out.push(finish_entry(a)?);
                    }
                }
                stack.pop();
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

fn finish_entry(a: EntryAcc) -> Result<Paper> {
    let (id, version) = parse_arxiv_id(&a.id)?;
    let idv = format!("{id}v{version}");
    let published_ts = parse_utc(&a.published)?;
    let updated_ts = parse_utc(&a.updated)?;
    let mut categories = a.categories;
    categories.sort();
    categories.dedup();
    let primary_category = if a.primary_category.is_empty() {
        categories.first().cloned().unwrap_or_default()
    } else {
        a.primary_category
    };
    Ok(Paper {
        abs_url: format!("https://arxiv.org/abs/{idv}"),
        pdf_url: format!("https://arxiv.org/pdf/{idv}"),
        id,
        version,
        idv,
        title: collapse_ws(&a.title),
        summary: collapse_ws(&a.summary),
        authors: a.authors,
        categories,
        primary_category,
        published: a.published.trim().to_string(),
        updated: a.updated.trim().to_string(),
        published_ts,
        updated_ts,
    })
}

fn upsert(map: &mut HashMap<String, Paper>, paper: Paper) {
    match map.get(&paper.id) {
        Some(existing) if existing.version > paper.version => {}
        Some(existing)
            if existing.version == paper.version && existing.updated_ts >= paper.updated_ts => {}
        _ => {
            map.insert(paper.id.clone(), paper);
        }
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let search_query = args
        .categories
        .iter()
        .map(|c| format!("cat:{c}"))
        .collect::<Vec<_>>()
        .join("+OR+");

    let mut fetcher = Fetcher::new(Duration::from_millis(args.min_interval_ms))?;
    let mut by_id: HashMap<String, Paper> = HashMap::new();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let mut window_end = args.to.unwrap_or(now);
    let window_span = i64::from(args.window_days) * 86_400;
    let mut requests = 0usize;
    let mut windows = 0usize;
    let mut oldest_window_start = window_end;

    // arXiv rejects deep paging (start >= 10000 returned HTTP 500 in every
    // probe), so the corpus is built from explicit lastUpdatedDate windows.
    while by_id.len() < args.count {
        if let Some(floor) = args.from {
            if window_end <= floor {
                eprintln!("reached --from bound, stopping");
                break;
            }
        }
        let mut window_start = window_end - window_span + 60;
        if let Some(floor) = args.from {
            window_start = window_start.max(floor);
        }
        oldest_window_start = window_start;
        let query = format!(
            "({search_query})+AND+lastUpdatedDate:%5B{}+TO+{}%5D",
            format_minute(window_start),
            format_minute(window_end)
        );

        let mut start = 0usize;
        loop {
            let url = format!(
                "{API_BASE}?search_query={query}&sortBy=lastUpdatedDate&sortOrder=descending&start={start}&max_results={}",
                args.page_size
            );
            let xml = fetcher.get(&url)?;
            requests += 1;
            if start == 0 {
                if let Some(total) = parse_total_results(&xml) {
                    if total > args.max_start + args.page_size {
                        eprintln!(
                            "warning: window {}..{} reports {total} results, deeper than max_start={}",
                            format_minute(window_start),
                            format_minute(window_end),
                            args.max_start
                        );
                    }
                }
            }
            let papers = parse_feed(&xml)?;
            let got = papers.len();
            for paper in papers {
                upsert(&mut by_id, paper);
            }
            if got < args.page_size {
                break;
            }
            start += args.page_size;
            if start > args.max_start {
                eprintln!(
                    "window hit max_start={}, shrinking window is required",
                    args.max_start
                );
                break;
            }
            if by_id.len() >= args.count {
                break;
            }
        }
        windows += 1;
        eprintln!(
            "window {windows}: {}..{} unique={} requests={requests}",
            format_minute(window_start),
            format_minute(window_end),
            by_id.len()
        );
        // keep a one minute overlap; duplicates are removed by upsert
        window_end = window_start;
    }

    let mut papers: Vec<Paper> = by_id.into_values().collect();
    papers.sort_by(|a, b| {
        b.updated_ts
            .cmp(&a.updated_ts)
            .then_with(|| a.id.cmp(&b.id))
    });
    papers.truncate(args.count);

    if let Some(parent) = args.out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = File::create(&args.out).with_context(|| format!("create {:?}", args.out))?;
    let mut writer = BufWriter::new(file);
    for paper in &papers {
        serde_json::to_writer(&mut writer, paper)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;

    let manifest = Manifest {
        corpus_file: args
            .out
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        paper_count: papers.len(),
        categories: args.categories.clone(),
        search_query: search_query.clone(),
        page_size: args.page_size,
        min_interval_ms: args.min_interval_ms,
        window_days: args.window_days,
        max_start: args.max_start,
        windows,
        requests,
        oldest_window_start: format_minute(oldest_window_start),
        newest_window_end: format_minute(args.to.unwrap_or(now)),
        fetched_at_unix: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64,
        sha256: sha256_file(&args.out)?,
        api_base: API_BASE.to_string(),
        notes: "whitespace collapsed in title/summary; abs/pdf urls canonicalised to https://arxiv.org",
    };
    let manifest_path = args.out.with_extension("manifest.json");
    let mut mf = File::create(&manifest_path)?;
    serde_json::to_writer_pretty(&mut mf, &manifest)?;
    mf.write_all(b"\n")?;

    println!(
        "wrote {} papers to {:?} (manifest {:?}, sha256 {})",
        papers.len(),
        args.out,
        manifest_path,
        manifest.sha256
    );
    Ok(())
}
