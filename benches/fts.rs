//! Phase 3 FTS benchmark using the production migration, writer and query.

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use arxide::db::{Db, fts};
use arxide::domain::{CategoryInput, PaperInput, paper::is_canonical_arxiv_id};
use arxide::search::{self, SearchOptions};
use clap::Parser;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type BenchResult<T> = Result<T, Box<dyn Error>>;

const REPEATS: usize = 20;
const LOAD_BATCH_SIZE: usize = 500;
const SAMPLE_QUERIES: [&str; 10] = [
    "transformer",
    "vision transformer",
    "\"self supervised\"",
    "reinforcement learning",
    "diffusion model*",
    "graph neural network",
    "large language model",
    "robot manipulation",
    "contrastive learning",
    "neural machine translation",
];

#[derive(Parser)]
struct Args {
    #[arg(long, hide = true)]
    bench: bool,
    #[arg(long)]
    input: PathBuf,
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    report: PathBuf,
    /// Describe the run environment, including SSD and VM/container limits.
    #[arg(long)]
    environment: Option<String>,
}

#[derive(Deserialize)]
struct CorpusPaper {
    id: String,
    version: i64,
    title: String,
    summary: String,
    authors: Vec<String>,
    categories: Vec<String>,
    primary_category: String,
    published_ts: i64,
    updated_ts: i64,
    abs_url: String,
    pdf_url: String,
}

impl From<CorpusPaper> for PaperInput {
    fn from(paper: CorpusPaper) -> Self {
        Self {
            arxiv_id: paper.id,
            version: paper.version,
            title: paper.title,
            abstract_text: paper.summary,
            authors: paper.authors,
            categories: paper
                .categories
                .into_iter()
                .map(|code| CategoryInput {
                    is_primary: paper.primary_category == code,
                    code,
                    name: None,
                })
                .collect(),
            submitted_at: paper.published_ts,
            updated_at: paper.updated_ts,
            abs_url: paper.abs_url,
            pdf_url: paper.pdf_url,
        }
    }
}

#[derive(Serialize)]
struct Environment<'a> {
    description: Option<&'a str>,
    os: &'static str,
    arch: &'static str,
    os_version: Option<String>,
    cpu: Option<String>,
    available_parallelism: Option<usize>,
    memory_total_kib: Option<u64>,
    cgroup_cpu_max: Option<String>,
    cgroup_memory_max: Option<String>,
    database_filesystem: Option<String>,
}

#[derive(Serialize)]
struct Report<'a> {
    report_version: u32,
    command: Vec<String>,
    commit: String,
    worktree_dirty: bool,
    measured_at_utc_unix_seconds: u64,
    environment: Environment<'a>,
    sqlite_version: &'static str,
    schema_version: i64,
    corpus_generation: i64,
    corpus_sha256: String,
    dataset_rows: u64,
    import_ms: u128,
    rebuild: fts::RebuildReport<'a>,
    audit_before_rebuild: fts::AuditReport,
    audit_after_rebuild: fts::AuditReport,
    database_bytes: u64,
    wal_bytes: u64,
    fts_index_bytes: u64,
    cache: &'static str,
    updated_since: i64,
    skip_have: bool,
    page_number: u32,
    page_size: u32,
    repeats: usize,
    queries: Vec<QueryReport>,
    passed: bool,
}

#[derive(Serialize)]
struct QueryReport {
    query: &'static str,
    match_expression: Option<String>,
    rows: usize,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    error_count: usize,
    first_error: Option<String>,
    query_plan: Vec<String>,
    plan_error: Option<String>,
    fts_match_path: bool,
}

fn main() -> BenchResult<()> {
    let args = Args::parse();
    let report_file = File::create_new(&args.report)?;
    let report = run(&args)?;
    let mut writer = std::io::BufWriter::new(report_file);
    serde_json::to_writer_pretty(&mut writer, &report)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    println!(
        "{} papers, report {}",
        report.dataset_rows,
        args.report.display()
    );
    if report.passed {
        Ok(())
    } else {
        Err("FTS benchmark did not meet its audit or query gates".into())
    }
}

fn run(args: &Args) -> BenchResult<Report<'_>> {
    let commit = command_output("git", &["rev-parse", "HEAD"])
        .ok_or("benchmark must run from a git checkout")?;
    let worktree_dirty =
        !command_output("git", &["status", "--porcelain"]).is_some_and(|status| status.is_empty());
    File::create_new(&args.db)?;
    let db = Db::open_path(&args.db, 1)?;
    db.migrate()?;

    let start = Instant::now();
    let (dataset_rows, corpus_sha256) = load_corpus(&db, &args.input)?;
    let import_ms = start.elapsed().as_millis();
    let audit_before_rebuild = fts::audit(&db)?;
    let rebuild = fts::rebuild(&db, None)?;
    let audit_after_rebuild = fts::audit(&db)?;
    let (user_id, updated_since) = setup_filters(&db)?;
    let options = SearchOptions {
        updated_since: Some(updated_since),
        user_id: Some(user_id),
        skip_have: true,
        ..SearchOptions::default()
    };
    let queries: Vec<_> = SAMPLE_QUERIES
        .into_iter()
        .map(|query| measure(&db, query, options))
        .collect();
    let passed = audit_before_rebuild.is_clean()
        && audit_after_rebuild.is_clean()
        && rebuild.rebuilt_rows == dataset_rows
        && queries.iter().all(|query| {
            query.error_count == 0
                && query.rows <= options.page_size as usize
                && query.p95_ms.is_some_and(|p95| p95 <= 300.0)
                && query.fts_match_path
        });

    let fts_index_bytes = db.read(|connection| {
        Ok(connection.query_row(
            "SELECT coalesce(sum(pgsize), 0) FROM dbstat
             WHERE name = 'paper_fts' OR name GLOB 'paper_fts_*'",
            [],
            |row| row.get::<_, i64>(0),
        )?)
    })?;
    let mut wal_path = args.db.as_os_str().to_os_string();
    wal_path.push("-wal");
    let wal_bytes = match fs::metadata(wal_path) {
        Ok(metadata) => metadata.len(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
        Err(err) => return Err(err.into()),
    };

    let mut command: Vec<String> = ["cargo", "bench", "--locked", "--bench", "fts", "--"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    command.extend(std::env::args().skip(1).filter(|arg| arg != "--bench"));
    Ok(Report {
        report_version: 1,
        command,
        commit,
        worktree_dirty,
        measured_at_utc_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        environment: environment(args),
        sqlite_version: rusqlite::version(),
        schema_version: db.schema_version()?,
        corpus_generation: db.corpus_generation()?,
        corpus_sha256,
        dataset_rows,
        import_ms,
        rebuild,
        audit_before_rebuild,
        audit_after_rebuild,
        database_bytes: fs::metadata(&args.db)?.len(),
        wal_bytes,
        fts_index_bytes: fts_index_bytes as u64,
        cache: "warm, one untimed run per query before timing",
        updated_since,
        skip_have: options.skip_have,
        page_number: options.page_number,
        page_size: options.page_size,
        repeats: REPEATS,
        queries,
        passed,
    })
}

fn load_corpus(db: &Db, input: &Path) -> BenchResult<(u64, String)> {
    let mut input = BufReader::new(File::open(input)?);
    let mut hash = Sha256::new();
    let mut count = 0;
    let mut line = Vec::new();
    let mut batch = Vec::with_capacity(LOAD_BATCH_SIZE);
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        hash.update(&line);
        count += 1;
        let record: CorpusPaper =
            serde_json::from_slice(&line).map_err(|err| format!("corpus line {count}: {err}"))?;
        if !is_canonical_arxiv_id(&record.id) || record.version < 1 {
            return Err(format!("corpus line {count}: invalid arXiv ID or version").into());
        }
        batch.push(record.into());
        if batch.len() == LOAD_BATCH_SIZE {
            load_batch(db, &batch)?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        load_batch(db, &batch)?;
    }
    let rows = db.read(|connection| {
        Ok(
            connection.query_row("SELECT count(*) FROM papers", [], |row| {
                row.get::<_, i64>(0)
            })?,
        )
    })? as u64;
    if rows == 0 || rows != count {
        return Err(format!(
            "benchmark needs a nonempty corpus of unique papers ({count} lines, {rows} papers)"
        )
        .into());
    }
    Ok((rows, format!("{:x}", hash.finalize())))
}

fn load_batch(db: &Db, batch: &[PaperInput]) -> arxide::Result<()> {
    db.write(|transaction| {
        for row in batch {
            transaction.upsert_paper(row)?;
        }
        Ok(())
    })
}

fn setup_filters(db: &Db) -> arxide::Result<(i64, i64)> {
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO users (issuer, subject, username, created_at)
             VALUES ('spike', 'spike', 'spike', 0)",
            [],
        )?;
        let user_id = connection.last_insert_rowid();
        connection.execute(
            "INSERT INTO tags (user_id, name, created_at) VALUES (?1, 'spike-a', 0), (?1, 'spike-b', 0)",
            [user_id],
        )?;
        connection.execute(
            "INSERT INTO tagged_papers (tag_id, paper_id, added_at)
             SELECT tag_id, paper_id, 0 FROM (
                SELECT (SELECT tag_id FROM tags WHERE user_id = ?1 AND name = 'spike-a') AS tag_id, paper_id
                FROM (SELECT paper_id FROM papers ORDER BY paper_id LIMIT 200)
                UNION ALL
                SELECT (SELECT tag_id FROM tags WHERE user_id = ?1 AND name = 'spike-b') AS tag_id, paper_id
                FROM (SELECT paper_id FROM papers ORDER BY paper_id DESC LIMIT 200)
             )",
            [user_id],
        )?;
        let maximum: i64 = connection.query_row("SELECT max(updated_at) FROM papers", [], |row| row.get(0))?;
        Ok((user_id, maximum - 7 * 86_400))
    })
}

fn measure(db: &Db, query: &'static str, options: SearchOptions) -> QueryReport {
    let mut report = QueryReport {
        query,
        match_expression: search::compile_match(query).ok().flatten(),
        rows: 0,
        p50_ms: None,
        p95_ms: None,
        error_count: 0,
        first_error: None,
        query_plan: Vec::new(),
        plan_error: None,
        fts_match_path: false,
    };
    let mut timings = Vec::with_capacity(REPEATS);
    for iteration in 0..=REPEATS {
        let start = Instant::now();
        match search::search(db, query, options) {
            Ok(page) => {
                report.rows = report.rows.max(page.hits.len());
                if iteration != 0 {
                    timings.push(start.elapsed().as_secs_f64() * 1_000.0);
                }
            }
            Err(err) => {
                report.error_count += 1;
                if report.first_error.is_none() {
                    report.first_error = Some(err.detail());
                }
            }
        }
    }
    timings.sort_by(f64::total_cmp);
    let percentile = |rank: usize| {
        let index = (timings.len() * rank).div_ceil(100).saturating_sub(1);
        timings.get(index).copied()
    };
    report.p50_ms = percentile(50);
    report.p95_ms = percentile(95);
    match search::explain(db, query, options) {
        Ok(plan) => report.query_plan = plan,
        Err(err) => report.plan_error = Some(err.detail()),
    }
    report.fts_match_path = report.query_plan.iter().any(|line| {
        line.split_once("paper_fts VIRTUAL TABLE INDEX")
            .is_some_and(|(_, index)| index.contains(":M"))
    });
    report
}

fn environment(args: &Args) -> Environment<'_> {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").ok();
    let meminfo = fs::read_to_string("/proc/meminfo").ok();
    let cpu = cpuinfo
        .as_deref()
        .and_then(|text| proc_field(text, "model name"))
        .map(str::to_owned)
        .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok());
    let memory_total_kib = meminfo
        .as_deref()
        .and_then(|text| proc_field(text, "MemTotal"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse().ok());
    let database_filesystem = args.db.to_str().and_then(|target| {
        command_output(
            "findmnt",
            &[
                "--target",
                target,
                "--noheadings",
                "--output",
                "SOURCE,FSTYPE",
            ],
        )
    });
    Environment {
        description: args.environment.as_deref(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        os_version: command_output("uname", &["-sr"])
            .or_else(|| command_output("cmd", &["/c", "ver"])),
        cpu,
        available_parallelism: std::thread::available_parallelism().ok().map(usize::from),
        memory_total_kib,
        cgroup_cpu_max: file_contents("/sys/fs/cgroup/cpu.max"),
        cgroup_memory_max: file_contents("/sys/fs/cgroup/memory.max"),
        database_filesystem,
    }
}

fn proc_field<'a>(text: &'a str, field: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| (key.trim() == field).then(|| value.trim()))
}

fn file_contents(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
