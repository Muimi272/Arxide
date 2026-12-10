//! Production TF-IDF publication and cold single-tag model measurements.

use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use arxide::db::Db;
use arxide::db::migrations;
use arxide::recommend::{self, BuildReport, BuildStatus, TagEvaluation};
use clap::{Parser, ValueEnum};
use serde::Serialize;

type BenchResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, ValueEnum)]
enum Operation {
    Build,
    Train,
}

#[derive(Parser)]
struct Args {
    #[arg(long, hide = true)]
    bench: bool,
    #[arg(long, value_enum)]
    operation: Operation,
    /// A migrated corpus database, such as a copy of the FTS benchmark database.
    #[arg(long)]
    db: PathBuf,
    /// Existing scratch directory for the Features lock and feature files.
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    report: PathBuf,
    #[arg(long, required_if_eq("operation", "train"))]
    user_id: Option<i64>,
    #[arg(long, required_if_eq("operation", "train"))]
    tag: Option<String>,
    #[arg(long, default_value_t = 0.01)]
    svm_c: f64,
    /// Optional raw `(arxiv_id, decision score)` pairs ordered by arXiv ID.
    #[arg(long)]
    scores: Option<PathBuf>,
    /// SHA-256 of the source corpus used to prepare the SQLite database.
    #[arg(long)]
    corpus_sha256: Option<String>,
    /// Describe SSD, VM/container limits and the database preparation.
    #[arg(long)]
    environment: Option<String>,
}

#[derive(Serialize)]
struct Environment<'a> {
    description: Option<&'a str>,
    os: &'static str,
    arch: &'static str,
    logical_cpus: Option<usize>,
    memory_total_kib: Option<u64>,
}

#[derive(Serialize)]
#[serde(tag = "operation", content = "result", rename_all = "snake_case")]
enum Measurement {
    Build(BuildReport),
    Train(TagEvaluation),
}

#[derive(Serialize)]
struct Report<'a> {
    report_version: u32,
    command: Vec<String>,
    commit: Option<String>,
    worktree_dirty: Option<bool>,
    measured_at_utc_unix_seconds: u64,
    environment: Environment<'a>,
    sqlite_version: &'static str,
    schema_version: i64,
    corpus_sha256: Option<&'a str>,
    operation_seconds: f64,
    peak_rss_kib: Option<u64>,
    completed: bool,
    #[serde(flatten)]
    measurement: Measurement,
}

fn main() -> BenchResult<()> {
    let args = Args::parse();
    let schema = migrations::check_path(&args.db, &migrations::default_set()?)?;
    if !schema.is_clean() {
        return Err("benchmark requires a migrated SQLite database".into());
    }
    if !args.data_dir.is_dir() {
        return Err("benchmark requires an existing data directory".into());
    }
    let db = Db::open_path(&args.db, 1)?;
    let start = Instant::now();
    let measurement = match args.operation {
        Operation::Build => Measurement::Build(recommend::build_features(&db, &args.data_dir)?),
        Operation::Train => Measurement::Train(recommend::score_tag(
            &db,
            &args.data_dir,
            args.user_id.expect("required for train"),
            args.tag.as_deref().expect("required for train"),
            args.svm_c,
            args.scores.is_some(),
        )?),
    };
    let operation_seconds = start.elapsed().as_secs_f64();
    let peak_rss_kib = proc_kib("/proc/self/status", "VmHWM:");
    let completed = match &measurement {
        Measurement::Build(report) => report.status == BuildStatus::Built,
        Measurement::Train(report) => {
            if let (Some(path), Some(scores)) = (&args.scores, &report.scores) {
                json_file(path, scores)?;
            }
            report.converged
        }
    };
    let status = git(&["status", "--porcelain"]);
    json_file(
        &args.report,
        &Report {
            report_version: 1,
            command: std::env::args().collect(),
            commit: git(&["rev-parse", "HEAD"]),
            worktree_dirty: status.map(|status| !status.is_empty()),
            measured_at_utc_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            environment: Environment {
                description: args.environment.as_deref(),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                logical_cpus: std::thread::available_parallelism().ok().map(usize::from),
                memory_total_kib: proc_kib("/proc/meminfo", "MemTotal:"),
            },
            sqlite_version: rusqlite::version(),
            schema_version: schema.current_version,
            corpus_sha256: args.corpus_sha256.as_deref(),
            operation_seconds,
            peak_rss_kib,
            completed,
            measurement,
        },
    )?;
    if completed {
        Ok(())
    } else {
        Err("benchmark did not build features or converge; see the report".into())
    }
}

fn proc_kib(path: &str, field: &str) -> Option<u64> {
    fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if output.status.success() {
        Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
    } else {
        None
    }
}

fn json_file(path: &Path, value: &impl Serialize) -> BenchResult<()> {
    let mut writer = BufWriter::new(File::create(path)?);
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}
