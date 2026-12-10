//! Phase 0 spike: can Arxide extract usable full text from arXiv PDFs in pure Rust?
//!
//! Downloads a deterministic sample of PDFs from the phase 0 corpus with
//! production-shaped limits (single connection, at least 3 s between requests,
//! 25 MB byte cap, 60 s total timeout, at most 2 redirects and only to arxiv
//! hosts), extracts text with `pdf-extract` and records quality metrics plus
//! the heading-based excerpt strategy the design requires.
//!
//! Every failure is a typed `SpikeError`; extraction is additionally wrapped in
//! `catch_unwind` because `pdf-extract` panics on malformed input.
//!
//! Usage: `pdf_spike` (no arguments; paths are fixed to the phase 0 scratch dir).

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

const CORPUS: &str = r"C:\Users\lenovo\AppData\Local\Temp\arxide-phase0\data\corpus-30k.jsonl";
const OUT_DIR: &str = r"C:\Users\lenovo\AppData\Local\Temp\arxide-phase0\pdf";
const REPORT_NAME: &str = "pdf-report.json";
const SAMPLE_INDICES: [usize; 8] = [0, 4000, 8000, 12000, 16000, 20000, 24000, 28000];
const INVALID_ID: &str = "0000.00000v1";
const USER_AGENT: &str = "arxide-phase0-spike/0.1 (pdf extraction spike)";
const PDF_EXTRACT_VERSION: &str = "0.12.1";
const BYTE_CAP: u64 = 25 * 1024 * 1024;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MIN_INTERVAL: Duration = Duration::from_secs(3);
const MAX_REDIRECTS: usize = 2;
const ALLOWED_HOSTS: [&str; 2] = ["arxiv.org", "export.arxiv.org"];
const ABSTRACT_PREFIX_CHARS: usize = 60;
const READ_CHUNK: usize = 64 * 1024;
const PDF_MAGIC: &[u8] = b"%PDF-";
const PDF_MAGIC_WINDOW: usize = 1024;

/// Canonical heading name plus the regex fragment that matches it.
const HEADINGS: [(&str, &str); 10] = [
    ("abstract", "abstract"),
    ("introduction", "introduction"),
    ("methods", "methods?"),
    ("approach", "approach"),
    ("experiments", "experiments?"),
    ("results", "results?"),
    ("discussion", "discussion"),
    ("conclusion", "conclusions?"),
    ("limitations", "limitations?"),
    ("references", "references?"),
];

/// The sections the excerpt strategy must keep.
const EXCERPT_GROUPS: [&[&str]; 5] = [
    &["abstract"],
    &["introduction"],
    &["methods", "approach"],
    &["results", "experiments"],
    &["conclusion"],
];

type SpikeResult<T> = std::result::Result<T, SpikeError>;

#[derive(Debug)]
enum SpikeError {
    Transport {
        detail: String,
    },
    Timeout {
        phase: &'static str,
        elapsed_ms: u64,
    },
    HttpStatus {
        status: u16,
        url: String,
    },
    RedirectBlocked {
        status: u16,
        reason: String,
        location: Option<String>,
    },
    ByteCapExceeded {
        source: &'static str,
        limit: u64,
        seen: u64,
    },
    NotPdf {
        content_type: Option<String>,
        head: String,
    },
    Extract {
        api: &'static str,
        detail: String,
    },
    ExtractPanic {
        api: &'static str,
        detail: String,
    },
    Io {
        detail: String,
    },
}

impl SpikeError {
    fn kind(&self) -> &'static str {
        match self {
            Self::Transport { .. } => "transport",
            Self::Timeout { .. } => "timeout",
            Self::HttpStatus { .. } => "http_status",
            Self::RedirectBlocked { .. } => "redirect_blocked",
            Self::ByteCapExceeded { .. } => "byte_cap_exceeded",
            Self::NotPdf { .. } => "not_pdf",
            Self::Extract { .. } => "extract_error",
            Self::ExtractPanic { .. } => "extract_panic",
            Self::Io { .. } => "io",
        }
    }
}

impl std::fmt::Display for SpikeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport { detail } => write!(f, "transport error: {detail}"),
            Self::Timeout { phase, elapsed_ms } => {
                write!(f, "timeout after {elapsed_ms} ms in phase {phase}")
            }
            Self::HttpStatus { status, url } => write!(f, "HTTP {status} for {url}"),
            Self::RedirectBlocked {
                status,
                reason,
                location,
            } => write!(
                f,
                "HTTP {status} redirect not followed: {reason} (location: {})",
                location.as_deref().unwrap_or("-")
            ),
            Self::ByteCapExceeded {
                source,
                limit,
                seen,
            } => write!(f, "byte cap exceeded via {source}: {seen} > {limit}"),
            Self::NotPdf { content_type, head } => write!(
                f,
                "response is not a PDF (content-type {}, head {head:?})",
                content_type.as_deref().unwrap_or("-")
            ),
            Self::Extract { api, detail } => write!(f, "{api} failed: {detail}"),
            Self::ExtractPanic { api, detail } => write!(f, "{api} panicked: {detail}"),
            Self::Io { detail } => write!(f, "io error: {detail}"),
        }
    }
}

impl std::error::Error for SpikeError {}

#[derive(Debug, Serialize, Clone)]
struct ErrorRecord {
    kind: &'static str,
    message: String,
}

fn error_record(err: &SpikeError) -> ErrorRecord {
    ErrorRecord {
        kind: err.kind(),
        message: err.to_string(),
    }
}

#[derive(Debug, Deserialize)]
struct Paper {
    idv: String,
    title: String,
    summary: String,
    pdf_url: String,
}

struct Target {
    label: String,
    corpus_index: Option<usize>,
    expected_invalid: bool,
    pdf_url: String,
    title: String,
    summary: String,
}

struct Downloaded {
    status: u16,
    final_url: String,
    content_type: Option<String>,
    bytes: Vec<u8>,
    elapsed_ms: u64,
}

struct Fetcher {
    client: reqwest::blocking::Client,
    last: Option<Instant>,
    violation: Arc<Mutex<Option<String>>>,
}

fn record_violation(slot: &Mutex<Option<String>>, message: String) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(message);
    }
}

fn header_str(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn classify_reqwest(err: &reqwest::Error, started: Instant) -> SpikeError {
    if err.is_timeout() {
        SpikeError::Timeout {
            phase: "request",
            elapsed_ms: elapsed_ms(started),
        }
    } else if err.is_redirect() {
        SpikeError::RedirectBlocked {
            status: err.status().map_or(0, |status| status.as_u16()),
            reason: err.to_string(),
            location: None,
        }
    } else {
        SpikeError::Transport {
            detail: err.to_string(),
        }
    }
}

fn classify_io(err: &std::io::Error, started: Instant) -> SpikeError {
    if let Some(inner) = err
        .get_ref()
        .and_then(|source| source.downcast_ref::<reqwest::Error>())
    {
        return classify_reqwest(inner, started);
    }
    if err.kind() == std::io::ErrorKind::TimedOut {
        return SpikeError::Timeout {
            phase: "body",
            elapsed_ms: elapsed_ms(started),
        };
    }
    SpikeError::Transport {
        detail: err.to_string(),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn find_pdf_magic(bytes: &[u8]) -> Option<usize> {
    let window = &bytes[..bytes.len().min(PDF_MAGIC_WINDOW)];
    window
        .windows(PDF_MAGIC.len())
        .position(|candidate| candidate == PDF_MAGIC)
}

fn head_preview(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(32)
        .map(|byte| {
            if byte.is_ascii_graphic() || *byte == b' ' {
                *byte as char
            } else {
                '.'
            }
        })
        .collect()
}

fn safe_name(label: &str) -> String {
    label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

impl Fetcher {
    fn new() -> Result<Self> {
        let violation = Arc::new(Mutex::new(None::<String>));
        let recorder = Arc::clone(&violation);
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > MAX_REDIRECTS {
                record_violation(&recorder, format!("more than {MAX_REDIRECTS} redirects"));
                return attempt.stop();
            }
            let url = attempt.url();
            let host = url.host_str().unwrap_or_default();
            if url.scheme() != "https" || !ALLOWED_HOSTS.contains(&host) {
                record_violation(&recorder, format!("disallowed redirect target {url}"));
                return attempt.stop();
            }
            attempt.follow()
        });

        let client = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .https_only(true)
            .timeout(TOTAL_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(1)
            .redirect(policy)
            .build()
            .context("build reqwest blocking client")?;

        Ok(Self {
            client,
            last: None,
            violation,
        })
    }

    fn take_violation(&self) -> Option<String> {
        self.violation
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }

    fn download(&mut self, url: &str) -> SpikeResult<Downloaded> {
        if let Some(last) = self.last {
            let waited = last.elapsed();
            if waited < MIN_INTERVAL {
                sleep(MIN_INTERVAL - waited);
            }
        }
        self.last = Some(Instant::now());
        let started = Instant::now();

        let mut response = self
            .client
            .get(url)
            .send()
            .map_err(|err| classify_reqwest(&err, started))?;

        let status = response.status();
        let final_url = response.url().to_string();
        if status.is_redirection() {
            let reason = self
                .take_violation()
                .unwrap_or_else(|| "redirect not followed".to_string());
            return Err(SpikeError::RedirectBlocked {
                status: status.as_u16(),
                reason,
                location: header_str(response.headers(), reqwest::header::LOCATION),
            });
        }
        if !status.is_success() {
            return Err(SpikeError::HttpStatus {
                status: status.as_u16(),
                url: final_url,
            });
        }

        let content_type = header_str(response.headers(), reqwest::header::CONTENT_TYPE);
        if let Some(declared) = response.content_length()
            && declared > BYTE_CAP
        {
            return Err(SpikeError::ByteCapExceeded {
                source: "content-length",
                limit: BYTE_CAP,
                seen: declared,
            });
        }

        let mut bytes = Vec::new();
        let mut seen: u64 = 0;
        let mut chunk = vec![0u8; READ_CHUNK];
        loop {
            if started.elapsed() > TOTAL_TIMEOUT {
                return Err(SpikeError::Timeout {
                    phase: "download",
                    elapsed_ms: elapsed_ms(started),
                });
            }
            let read = response
                .read(&mut chunk)
                .map_err(|err| classify_io(&err, started))?;
            if read == 0 {
                break;
            }
            seen += read as u64;
            if seen > BYTE_CAP {
                return Err(SpikeError::ByteCapExceeded {
                    source: "stream",
                    limit: BYTE_CAP,
                    seen,
                });
            }
            bytes.extend_from_slice(&chunk[..read]);
        }

        if find_pdf_magic(&bytes).is_none() {
            return Err(SpikeError::NotPdf {
                content_type,
                head: head_preview(&bytes),
            });
        }

        Ok(Downloaded {
            status: status.as_u16(),
            final_url,
            content_type,
            bytes,
            elapsed_ms: elapsed_ms(started),
        })
    }
}

static PANIC_MESSAGE: Mutex<Option<String>> = Mutex::new(None);

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut slot) = PANIC_MESSAGE.lock() {
            *slot = Some(info.to_string());
        }
    }));
}

fn take_panic_message() -> Option<String> {
    PANIC_MESSAGE.lock().ok().and_then(|mut slot| slot.take())
}

fn panic_detail(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = take_panic_message() {
        return message;
    }
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "unknown panic payload".to_string()
}

/// Run a `pdf-extract` call, converting both errors and panics into typed errors.
fn guarded<T>(
    api: &'static str,
    call: impl FnOnce() -> std::result::Result<T, pdf_extract::OutputError>,
) -> SpikeResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(SpikeError::Extract {
            api,
            detail: err.to_string(),
        }),
        Err(payload) => Err(SpikeError::ExtractPanic {
            api,
            detail: panic_detail(payload.as_ref()),
        }),
    }
}

struct HeadingSpec {
    name: &'static str,
    regex: Regex,
}

struct HeadingMatcher {
    specs: Vec<HeadingSpec>,
}

impl HeadingMatcher {
    fn new() -> Result<Self> {
        let alternation = HEADINGS
            .iter()
            .map(|(_, pattern)| *pattern)
            .collect::<Vec<_>>()
            .join("|");
        let mut specs = Vec::with_capacity(HEADINGS.len());
        for (name, pattern) in HEADINGS {
            // Optional numbering prefix, the heading itself, an optional
            // "and <other heading>" continuation and an optional trailing
            // delimiter plus text, all anchored to a single line.
            let source = format!(
                r"(?im)^[ \t]*(?:[0-9ivxlcdm]+(?:\.[0-9ivxlcdm]+)*[.)]?[ \t]*|[a-z][.)][ \t]*)?{pattern}(?:[ \t]+(?:and|&)[ \t]+(?:{alternation}))?[ \t]*(?:[:.\u{{2014}}\u{{2013}}-][ \t]*.*)?\r?$"
            );
            let regex =
                Regex::new(&source).with_context(|| format!("compile heading regex for {name}"))?;
            specs.push(HeadingSpec { name, regex });
        }
        Ok(Self { specs })
    }
}

struct Section {
    start: usize,
    end: usize,
    names: Vec<&'static str>,
}

fn find_sections(text: &str, matcher: &HeadingMatcher) -> Vec<Section> {
    let mut hits: Vec<(usize, &'static str)> = Vec::new();
    for spec in &matcher.specs {
        for found in spec.regex.find_iter(text) {
            hits.push((found.start(), spec.name));
        }
    }
    hits.sort_unstable();

    let mut sections: Vec<Section> = Vec::new();
    for (start, name) in hits {
        match sections.last_mut() {
            Some(last) if last.start == start => last.names.push(name),
            _ => {
                if let Some(last) = sections.last_mut() {
                    last.end = start;
                }
                sections.push(Section {
                    start,
                    end: text.len(),
                    names: vec![name],
                });
            }
        }
    }
    sections
}

fn is_selected(name: &str) -> bool {
    EXCERPT_GROUPS.iter().any(|group| group.contains(&name))
}

fn normalise(text: &str, nfkc: bool) -> String {
    let folded: String = if nfkc {
        text.nfkc().collect()
    } else {
        text.to_string()
    };
    let mut out = String::with_capacity(folded.len());
    for word in folded.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word.to_lowercase());
    }
    out
}

fn abstract_prefix(summary: &str) -> String {
    summary.chars().take(ABSTRACT_PREFIX_CHARS).collect()
}

fn noise_ratio(text: &str) -> f64 {
    let mut total = 0u64;
    let mut noisy = 0u64;
    for ch in text.chars() {
        total += 1;
        if !ch.is_alphanumeric() && !ch.is_whitespace() {
            noisy += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        noisy as f64 / total as f64
    }
}

#[derive(Debug, Serialize)]
struct ExcerptReport {
    selected_chars: usize,
    full_chars: usize,
    selected_ratio: f64,
    selected_headings: Vec<&'static str>,
    detected_sections: usize,
    contains_abstract_prefix: bool,
    contains_method: bool,
    contains_results: bool,
    usable: bool,
    evidence: String,
}

#[derive(Debug, Serialize)]
struct ItemReport {
    label: String,
    corpus_index: Option<usize>,
    expected_invalid: bool,
    pdf_url: String,
    title: String,
    http_status: Option<u16>,
    final_url: Option<String>,
    content_type: Option<String>,
    downloaded_bytes: Option<u64>,
    download_ms: Option<u64>,
    saved_path: Option<String>,
    page_count: Option<usize>,
    parse_ms: Option<u64>,
    extract_mem_ok: bool,
    extract_mem_ms: Option<u64>,
    extract_file_ok: bool,
    extract_file_ms: Option<u64>,
    file_matches_mem: Option<bool>,
    extracted_chars: Option<usize>,
    title_found: Option<bool>,
    title_found_nfkc: Option<bool>,
    abstract_prefix_found: Option<bool>,
    abstract_prefix_found_nfkc: Option<bool>,
    noise_ratio: Option<f64>,
    headings_found: Vec<&'static str>,
    headings_missing: Vec<&'static str>,
    excerpt: Option<ExcerptReport>,
    error: Option<ErrorRecord>,
    warnings: Vec<ErrorRecord>,
}

impl ItemReport {
    fn new(target: &Target) -> Self {
        Self {
            label: target.label.clone(),
            corpus_index: target.corpus_index,
            expected_invalid: target.expected_invalid,
            pdf_url: target.pdf_url.clone(),
            title: target.title.clone(),
            http_status: None,
            final_url: None,
            content_type: None,
            downloaded_bytes: None,
            download_ms: None,
            saved_path: None,
            page_count: None,
            parse_ms: None,
            extract_mem_ok: false,
            extract_mem_ms: None,
            extract_file_ok: false,
            extract_file_ms: None,
            file_matches_mem: None,
            extracted_chars: None,
            title_found: None,
            title_found_nfkc: None,
            abstract_prefix_found: None,
            abstract_prefix_found_nfkc: None,
            noise_ratio: None,
            headings_found: Vec::new(),
            headings_missing: Vec::new(),
            excerpt: None,
            error: None,
            warnings: Vec::new(),
        }
    }

    fn fail(&mut self, err: SpikeError) {
        match &err {
            SpikeError::HttpStatus { status, .. } | SpikeError::RedirectBlocked { status, .. } => {
                self.http_status = Some(*status);
            }
            _ => {}
        }
        self.error = Some(error_record(&err));
    }
}

fn analyse(target: &Target, text: &str, matcher: &HeadingMatcher, item: &mut ItemReport) {
    let sections = find_sections(text, matcher);

    let mut headings_found = Vec::new();
    for spec in &matcher.specs {
        if sections
            .iter()
            .any(|section| section.names.contains(&spec.name))
        {
            headings_found.push(spec.name);
        }
    }
    let headings_missing: Vec<&'static str> = HEADINGS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !headings_found.contains(name))
        .collect();

    let mut selected = String::new();
    let mut selected_headings: Vec<&'static str> = Vec::new();
    for section in &sections {
        let picked: Vec<&'static str> = section
            .names
            .iter()
            .copied()
            .filter(|name| is_selected(name))
            .collect();
        if picked.is_empty() {
            continue;
        }
        selected.push_str(&text[section.start..section.end]);
        selected.push('\n');
        for name in picked {
            if !selected_headings.contains(&name) {
                selected_headings.push(name);
            }
        }
    }

    let full_chars = text.chars().count();
    let selected_chars = selected.chars().count();
    let selected_ratio = if full_chars == 0 {
        0.0
    } else {
        selected_chars as f64 / full_chars as f64
    };

    let prefix = abstract_prefix(&target.summary);
    let title = normalise(&target.title, false);
    let title_nfkc = normalise(&target.title, true);
    let prefix_norm = normalise(&prefix, false);
    let prefix_nfkc = normalise(&prefix, true);

    let full_norm = normalise(text, false);
    let full_norm_nfkc = normalise(text, true);
    let selected_norm = normalise(&selected, false);

    let contains_abstract_prefix = !prefix_norm.is_empty() && selected_norm.contains(&prefix_norm);
    let contains_method = selected_headings
        .iter()
        .any(|name| *name == "methods" || *name == "approach");
    let contains_results = selected_headings
        .iter()
        .any(|name| *name == "results" || *name == "experiments");
    let usable = contains_abstract_prefix && contains_method && contains_results;

    let evidence = format!(
        "abstract-prefix={}, method-section={}, results-section={}, {selected_chars}/{full_chars} chars ({:.1}%), sections kept: {}",
        contains_abstract_prefix,
        contains_method,
        contains_results,
        selected_ratio * 100.0,
        selected_headings.join("+")
    );

    let excerpt = ExcerptReport {
        selected_chars,
        full_chars,
        selected_ratio,
        selected_headings,
        detected_sections: sections.len(),
        contains_abstract_prefix,
        contains_method,
        contains_results,
        usable,
        evidence,
    };

    item.extracted_chars = Some(full_chars);
    item.title_found = (!title.is_empty()).then(|| full_norm.contains(&title));
    item.title_found_nfkc = (!title_nfkc.is_empty()).then(|| full_norm_nfkc.contains(&title_nfkc));
    item.abstract_prefix_found =
        (!prefix_norm.is_empty()).then(|| full_norm.contains(&prefix_norm));
    item.abstract_prefix_found_nfkc =
        (!prefix_nfkc.is_empty()).then(|| full_norm_nfkc.contains(&prefix_nfkc));
    item.noise_ratio = Some(noise_ratio(text));
    item.headings_found = headings_found;
    item.headings_missing = headings_missing;
    item.excerpt = Some(excerpt);
}

fn run_one(
    target: &Target,
    fetcher: &mut Fetcher,
    matcher: &HeadingMatcher,
    out_dir: &Path,
) -> ItemReport {
    let downloaded = match fetcher.download(&target.pdf_url) {
        Ok(downloaded) => downloaded,
        Err(err) => {
            let mut item = ItemReport::new(target);
            item.fail(err);
            return item;
        }
    };

    let mut item = ItemReport::new(target);
    item.http_status = Some(downloaded.status);
    item.final_url = Some(downloaded.final_url.clone());
    item.content_type = downloaded.content_type.clone();
    item.downloaded_bytes = Some(downloaded.bytes.len() as u64);
    item.download_ms = Some(downloaded.elapsed_ms);

    let path = out_dir.join(format!("{}.pdf", safe_name(&target.label)));
    if let Err(err) = fs::write(&path, &downloaded.bytes) {
        item.fail(SpikeError::Io {
            detail: format!("write {}: {err}", path.display()),
        });
        return item;
    }
    item.saved_path = Some(path.display().to_string());

    let started = Instant::now();
    match guarded("Document::load_mem + get_pages", || {
        let doc = pdf_extract::Document::load_mem(&downloaded.bytes)
            .map_err(pdf_extract::OutputError::PdfError)?;
        Ok(doc.get_pages().len())
    }) {
        Ok(pages) => {
            item.page_count = Some(pages);
            item.parse_ms = Some(elapsed_ms(started));
        }
        Err(err) => item.warnings.push(error_record(&err)),
    }

    let started = Instant::now();
    let mem_text = match guarded("extract_text_from_mem", || {
        pdf_extract::extract_text_from_mem(&downloaded.bytes)
    }) {
        Ok(text) => {
            item.extract_mem_ok = true;
            item.extract_mem_ms = Some(elapsed_ms(started));
            text
        }
        Err(err) => {
            item.fail(err);
            return item;
        }
    };

    let started = Instant::now();
    match guarded("extract_text(path)", || pdf_extract::extract_text(&path)) {
        Ok(file_text) => {
            item.extract_file_ok = true;
            item.extract_file_ms = Some(elapsed_ms(started));
            item.file_matches_mem = Some(file_text == mem_text);
        }
        Err(err) => item.warnings.push(error_record(&err)),
    }

    analyse(target, &mem_text, matcher, &mut item);
    item
}

fn load_targets(corpus: &Path) -> Result<Vec<Target>> {
    let file = File::open(corpus).with_context(|| format!("open corpus {}", corpus.display()))?;
    let reader = BufReader::new(file);
    let mut papers: BTreeMap<usize, Paper> = BTreeMap::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("read corpus line {index}"))?;
        if !SAMPLE_INDICES.contains(&index) {
            continue;
        }
        let paper: Paper =
            serde_json::from_str(&line).with_context(|| format!("parse corpus line {index}"))?;
        papers.insert(index, paper);
    }

    let mut targets = Vec::with_capacity(SAMPLE_INDICES.len() + 1);
    for index in SAMPLE_INDICES {
        let paper = papers
            .remove(&index)
            .with_context(|| format!("corpus has no line {index}"))?;
        targets.push(Target {
            label: paper.idv,
            corpus_index: Some(index),
            expected_invalid: false,
            pdf_url: paper.pdf_url,
            title: paper.title,
            summary: paper.summary,
        });
    }
    targets.push(Target {
        label: INVALID_ID.to_string(),
        corpus_index: None,
        expected_invalid: true,
        pdf_url: format!("https://arxiv.org/pdf/{INVALID_ID}"),
        title: String::new(),
        summary: String::new(),
    });
    Ok(targets)
}

#[derive(Debug, Serialize)]
struct Limits {
    byte_cap: u64,
    total_timeout_ms: u64,
    connect_timeout_ms: u64,
    min_interval_ms: u64,
    max_redirects: usize,
    allowed_hosts: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct Summary {
    attempted: usize,
    downloaded: usize,
    extracted: usize,
    failed: usize,
    error_kinds: BTreeMap<String, usize>,
    titles_found: usize,
    abstract_prefixes_found: usize,
    excerpts_usable: usize,
    file_matches_mem: usize,
    max_download_bytes: u64,
    max_extract_ms: u64,
    median_extract_ms: u64,
}

#[derive(Debug, Serialize)]
struct Report {
    generated_at_unix: i64,
    pdf_extract_version: &'static str,
    corpus: &'static str,
    out_dir: &'static str,
    limits: Limits,
    items: Vec<ItemReport>,
    summary: Summary,
}

fn summarise(items: &[ItemReport]) -> Summary {
    let mut error_kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut extract_times: Vec<u64> = Vec::new();
    let mut summary = Summary {
        attempted: items.len(),
        downloaded: 0,
        extracted: 0,
        failed: 0,
        error_kinds: BTreeMap::new(),
        titles_found: 0,
        abstract_prefixes_found: 0,
        excerpts_usable: 0,
        file_matches_mem: 0,
        max_download_bytes: 0,
        max_extract_ms: 0,
        median_extract_ms: 0,
    };
    for item in items {
        if let Some(bytes) = item.downloaded_bytes {
            summary.downloaded += 1;
            summary.max_download_bytes = summary.max_download_bytes.max(bytes);
        }
        if let Some(err) = &item.error {
            summary.failed += 1;
            *error_kinds.entry(err.kind.to_string()).or_insert(0) += 1;
        }
        if item.extract_mem_ok {
            summary.extracted += 1;
            if let Some(ms) = item.extract_mem_ms {
                extract_times.push(ms);
                summary.max_extract_ms = summary.max_extract_ms.max(ms);
            }
        }
        if item.title_found == Some(true) {
            summary.titles_found += 1;
        }
        if item.abstract_prefix_found == Some(true) {
            summary.abstract_prefixes_found += 1;
        }
        if item.excerpt.as_ref().is_some_and(|excerpt| excerpt.usable) {
            summary.excerpts_usable += 1;
        }
        if item.file_matches_mem == Some(true) {
            summary.file_matches_mem += 1;
        }
    }
    extract_times.sort_unstable();
    summary.median_extract_ms = extract_times
        .get(extract_times.len() / 2)
        .copied()
        .unwrap_or(0);
    summary.error_kinds = error_kinds;
    summary
}

fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "-".to_string(), |v| v.to_string())
}

fn yn(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "y",
        Some(false) => "n",
        None => "-",
    }
}

fn print_header() {
    println!(
        "{:<18} {:>6} {:>10} {:>7} {:>5} {:>8} {:>8} {:>5} {:>4} {:>6} {:>5} {:>9} {:>6} error",
        "label",
        "status",
        "bytes",
        "dl_ms",
        "pages",
        "ext_ms",
        "chars",
        "title",
        "abs",
        "noise",
        "head",
        "sel_ch",
        "usable"
    );
}

fn print_row(item: &ItemReport) {
    println!(
        "{:<18} {:>6} {:>10} {:>7} {:>5} {:>8} {:>8} {:>5} {:>4} {:>6} {:>5} {:>9} {:>6} {}",
        item.label,
        opt(item.http_status),
        opt(item.downloaded_bytes),
        opt(item.download_ms),
        opt(item.page_count),
        opt(item.extract_mem_ms),
        opt(item.extracted_chars),
        yn(item.title_found),
        yn(item.abstract_prefix_found),
        item.noise_ratio
            .map_or_else(|| "-".to_string(), |ratio| format!("{ratio:.3}")),
        item.headings_found.len(),
        item.excerpt.as_ref().map_or_else(
            || "-".to_string(),
            |excerpt| excerpt.selected_chars.to_string()
        ),
        yn(item.excerpt.as_ref().map(|excerpt| excerpt.usable)),
        item.error.as_ref().map_or("", |err| err.kind),
    );
}

fn print_details(item: &ItemReport) {
    let headings = if item.headings_found.is_empty() {
        "-".to_string()
    } else {
        item.headings_found.join(",")
    };
    let excerpt = item.excerpt.as_ref().map_or_else(
        || "excerpt: n/a".to_string(),
        |excerpt| format!("excerpt: {}", excerpt.evidence),
    );
    let warnings = item
        .warnings
        .iter()
        .map(|warning| format!("{}: {}", warning.kind, warning.message))
        .collect::<Vec<_>>()
        .join("; ");
    println!(
        "  {} | headings: {headings} | {excerpt}{}",
        item.label,
        if warnings.is_empty() {
            String::new()
        } else {
            format!(" | warnings: {warnings}")
        }
    );
}

fn main() -> Result<()> {
    install_panic_hook();

    let out_dir = PathBuf::from(OUT_DIR);
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("create scratch dir {}", out_dir.display()))?;

    let targets = load_targets(Path::new(CORPUS))?;
    let matcher = HeadingMatcher::new()?;
    let mut fetcher = Fetcher::new()?;

    print_header();
    let mut items = Vec::with_capacity(targets.len());
    for target in &targets {
        let item = run_one(target, &mut fetcher, &matcher, &out_dir);
        print_row(&item);
        items.push(item);
    }
    println!();
    for item in &items {
        print_details(item);
    }

    let summary = summarise(&items);
    let report = Report {
        generated_at_unix: i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before unix epoch")?
                .as_secs(),
        )
        .unwrap_or(i64::MAX),
        pdf_extract_version: PDF_EXTRACT_VERSION,
        corpus: CORPUS,
        out_dir: OUT_DIR,
        limits: Limits {
            byte_cap: BYTE_CAP,
            total_timeout_ms: u64::try_from(TOTAL_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
            connect_timeout_ms: u64::try_from(CONNECT_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
            min_interval_ms: u64::try_from(MIN_INTERVAL.as_millis()).unwrap_or(u64::MAX),
            max_redirects: MAX_REDIRECTS,
            allowed_hosts: ALLOWED_HOSTS.to_vec(),
        },
        items,
        summary,
    };

    let report_path = out_dir.join(REPORT_NAME);
    let file = File::create(&report_path)
        .with_context(|| format!("create report {}", report_path.display()))?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &report)?;
    writer.write_all(b"\n")?;
    writer.flush()?;

    println!();
    println!(
        "attempted={} downloaded={} extracted={} failed={} titles={} abstracts={} usable-excerpts={}",
        report.summary.attempted,
        report.summary.downloaded,
        report.summary.extracted,
        report.summary.failed,
        report.summary.titles_found,
        report.summary.abstract_prefixes_found,
        report.summary.excerpts_usable
    );
    println!(
        "max_bytes={} max_extract_ms={} median_extract_ms={} error_kinds={:?}",
        report.summary.max_download_bytes,
        report.summary.max_extract_ms,
        report.summary.median_extract_ms,
        report.summary.error_kinds
    );
    println!("report: {}", report_path.display());
    Ok(())
}
