//! Phase 0 spike: Rust TF-IDF + linear SVM vs a pinned scikit-learn 1.0.1 reference.
//!
//! Reproduces the upstream `compute.py` feature pipeline (TfidfVectorizer with
//! `strip_accents='unicode'`, `stop_words='english'`, n-grams (1, 2),
//! `sublinear_tf`, `smooth_idf`, L2 norm) and the upstream `serve.py` ranking
//! model (`LinearSVC(class_weight='balanced', max_iter=10000, tol=1e-6,
//! C=svm_c, random_state=0)` trained on the float32-cast matrix), then compares
//! everything against `reference.json`.
//!
//! Usage:
//!   tfidf_svm_spike --input <corpus.jsonl> --tags <tags.json> --params <params.json> \
//!       --stop-words <english_stop_words.txt> --reference <reference.json> \
//!       --report <out.json> [--max-features N]
//!
//! The SVM reproduces liblinear's dual coordinate descent solver for
//! L2-regularized squared hinge (solver type 1), including its seeded example
//! shuffle, shrinking and projected-gradient stopping rule, with a regularized
//! synthetic bias feature of value `intercept_scaling`.

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

const SCORE_DISPLAY_FACTOR: f64 = 100.0;
const TOP_K: usize = 20;
const N_TOP_TERMS: usize = 40;
const N_BOTTOM_TERMS: usize = 20;
/// Fallback for `tol` when params.json has none. liblinear stops once the
/// range of the projected gradient over the full example set is `<= eps`.
const SVM_EPS_FALLBACK: f64 = 1e-6;
const MAX_SVM_ITER: usize = 10_000;
/// liblinear only applies a coordinate update when `|PG| > 1e-12`.
const PG_UPDATE_EPS: f64 = 1e-12;
const VOCAB_DIFF_EXAMPLES: usize = 10;

#[derive(Debug, Deserialize)]
struct Paper {
    id: String,
    title: String,
    summary: String,
    authors: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct Params {
    #[serde(default)]
    max_features: Option<u64>,
    max_df: Value,
    min_df: Value,
    svm_c: f64,
    #[serde(default)]
    max_iter: Option<u64>,
    #[serde(default)]
    tol: Option<f64>,
    #[serde(default)]
    random_state: Option<u64>,
    #[serde(default)]
    intercept_scaling: Option<f64>,
    #[serde(default)]
    score_display_factor: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct QuerySpec {
    name: String,
    kind: String,
    positives: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RefMeta {
    python: String,
    numpy: String,
    sklearn: String,
    scipy: String,
    n_docs: usize,
    n_features: usize,
    nnz: usize,
}

#[derive(Debug, Deserialize)]
struct RefDoc {
    pid: String,
    indices: Vec<u32>,
    values: Vec<f64>,
    norm: f64,
}

#[derive(Debug, Deserialize)]
struct RefTerm {
    word: String,
    weight: f64,
}

#[derive(Debug, Deserialize)]
struct RefQuery {
    name: String,
    kind: String,
    positives: Vec<String>,
    n_iter: u64,
    intercept: f64,
    scores: Vec<f64>,
    top20: Vec<String>,
    top20_pid_desc: Vec<String>,
    top_terms: Vec<RefTerm>,
    bottom_terms: Vec<RefTerm>,
}

#[derive(Debug, Deserialize)]
struct Reference {
    meta: RefMeta,
    pids: Vec<String>,
    vocabulary: HashMap<String, u32>,
    idf: Vec<f64>,
    docs: Vec<RefDoc>,
    queries: Vec<RefQuery>,
}

struct Args {
    input: PathBuf,
    tags: PathBuf,
    params: PathBuf,
    stop_words: PathBuf,
    reference: PathBuf,
    report: PathBuf,
    max_features: Option<usize>,
}

fn parse_args() -> Result<Args> {
    let mut input = None;
    let mut tags = None;
    let mut params = None;
    let mut stop_words = None;
    let mut reference = None;
    let mut report = None;
    let mut max_features = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut next = || it.next().context("missing value");
        match arg.as_str() {
            "--input" => input = Some(PathBuf::from(next()?)),
            "--tags" => tags = Some(PathBuf::from(next()?)),
            "--params" => params = Some(PathBuf::from(next()?)),
            "--stop-words" => stop_words = Some(PathBuf::from(next()?)),
            "--reference" => reference = Some(PathBuf::from(next()?)),
            "--report" => report = Some(PathBuf::from(next()?)),
            "--max-features" => {
                let raw = next()?;
                max_features = Some(raw.parse::<usize>().context("bad --max-features")?);
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(Args {
        input: input.context("--input is required")?,
        tags: tags.context("--tags is required")?,
        params: params.context("--params is required")?,
        stop_words: stop_words.context("--stop-words is required")?,
        reference: reference.context("--reference is required")?,
        report: report.context("--report is required")?,
        max_features,
    })
}

/// Python's `str.lower()`, done per character and context free.
///
/// Rust's `str::to_lowercase` implements the Greek final-sigma context rule
/// (`Σ` becomes `ς` at the end of a word); Python's `str.lower()` maps every
/// `Σ` to `σ`, so the mapping has to be applied char by char.
fn py_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        for lower in c.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// sklearn's `strip_accents_unicode`: pure ASCII is returned unchanged,
/// otherwise NFKD followed by dropping every character whose canonical
/// combining class is non-zero (note: class, not category `Mn`).
fn strip_accents_unicode(s: String) -> String {
    if s.is_ascii() {
        return s;
    }
    s.nfkd()
        .filter(|c| canonical_combining_class(*c) == 0)
        .collect()
}

fn preprocess(doc: &str) -> String {
    strip_accents_unicode(py_lower(doc))
}

struct Tokenizer {
    run: Regex,
    word: Regex,
    word_cache: HashMap<char, bool>,
}

impl Tokenizer {
    fn new() -> Result<Self> {
        Ok(Self {
            run: Regex::new(r"[a-zA-Z0-9_]+")?,
            // Python's `(?u)\w` is `_` plus the general categories L* and N*.
            // The regex crate's own `\w` also contains `\p{M}`, `\p{Pc}` and
            // `\p{Join_Control}`, which would make `\b` fire differently, so
            // the word class is spelled out explicitly.
            word: Regex::new(r"\A[\p{L}\p{N}_]\z")?,
            word_cache: HashMap::new(),
        })
    }

    fn is_py_word(&mut self, c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphanumeric() || c == '_';
        }
        if let Some(known) = self.word_cache.get(&c) {
            return *known;
        }
        let mut buf = [0u8; 4];
        let is_word = self.word.is_match(c.encode_utf8(&mut buf));
        self.word_cache.insert(c, is_word);
        is_word
    }

    /// `re.compile(r"(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b").findall(text)`.
    ///
    /// The token body is ASCII only, so a match is exactly a maximal run of
    /// `[a-zA-Z0-9_]` that is at least two characters long, starts with
    /// `[a-zA-Z_]` and is delimited by non-word characters (or the string
    /// ends) on both sides: inside a run every prefix is followed by a word
    /// character, so backtracking can never produce a shorter match.
    fn tokenize<'a>(&mut self, text: &'a str) -> Vec<&'a str> {
        let spans: Vec<(usize, usize)> = self
            .run
            .find_iter(text)
            .map(|m| (m.start(), m.end()))
            .collect();
        let mut out = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            let first = text.as_bytes()[start];
            if !(first.is_ascii_alphabetic() || first == b'_') || end - start < 2 {
                continue;
            }
            let before_ok = match text[..start].chars().next_back() {
                None => true,
                Some(c) => !self.is_py_word(c),
            };
            let after_ok = match text[end..].chars().next() {
                None => true,
                Some(c) => !self.is_py_word(c),
            };
            if before_ok && after_ok {
                out.push(&text[start..end]);
            }
        }
        out
    }
}

/// Per-document term counts over the *candidate* vocabulary, CSR shaped.
struct RawCounts {
    indptr: Vec<usize>,
    indices: Vec<u32>,
    counts: Vec<u32>,
}

fn build_raw_counts(
    texts: &[String],
    stop_words: &HashSet<String>,
) -> Result<(HashMap<String, u32>, RawCounts)> {
    let mut tokenizer = Tokenizer::new()?;
    let mut vocab: HashMap<String, u32> = HashMap::new();
    let mut raw = RawCounts {
        indptr: vec![0],
        indices: Vec::new(),
        counts: Vec::new(),
    };
    let mut per_doc: HashMap<u32, u32> = HashMap::new();
    let mut bigram = String::new();
    for text in texts {
        per_doc.clear();
        let preprocessed = preprocess(text);
        let tokens = tokenizer.tokenize(&preprocessed);
        // stop words are removed before n-grams are built
        let kept: Vec<&str> = tokens
            .iter()
            .copied()
            .filter(|t| !stop_words.contains(*t))
            .collect();

        // unigrams first, then bigrams, in `_word_ngrams` order
        for token in &kept {
            let index = match vocab.get(*token) {
                Some(index) => *index,
                None => {
                    let index = vocab.len() as u32;
                    vocab.insert((*token).to_string(), index);
                    index
                }
            };
            *per_doc.entry(index).or_insert(0) += 1;
        }
        for pair in kept.windows(2) {
            bigram.clear();
            bigram.push_str(pair[0]);
            bigram.push(' ');
            bigram.push_str(pair[1]);
            let index = match vocab.get(bigram.as_str()) {
                Some(index) => *index,
                None => {
                    let index = vocab.len() as u32;
                    vocab.insert(bigram.clone(), index);
                    index
                }
            };
            *per_doc.entry(index).or_insert(0) += 1;
        }

        let mut row: Vec<(u32, u32)> = per_doc.iter().map(|(i, c)| (*i, *c)).collect();
        row.sort_unstable_by_key(|(index, _)| *index);
        for (index, count) in row {
            raw.indices.push(index);
            raw.counts.push(count);
        }
        raw.indptr.push(raw.indices.len());
    }
    Ok((vocab, raw))
}

struct Features {
    terms: Vec<String>,
    vocab: HashMap<String, u32>,
    indptr: Vec<usize>,
    indices: Vec<u32>,
    counts: Vec<u32>,
}

/// `_sort_features` -> `_limit_features`.
///
/// Candidates are ordered alphabetically (Python string order, which for these
/// ASCII terms is byte order), then the document-frequency mask is applied and,
/// when `max_features` binds, the `limit` highest total-term-count features are
/// kept. sklearn picks those with `(-tfs[mask]).argsort()[:limit]`, i.e. numpy's
/// default quicksort, which is UNSTABLE for equal counts and may therefore keep
/// a different set at the tie boundary than the deterministic rule used here
/// (descending total count, ties broken by ascending term order).
fn select_features(
    vocab: HashMap<String, u32>,
    raw: RawCounts,
    n_docs: usize,
    min_doc_count: f64,
    max_doc_count: f64,
    limit: Option<usize>,
) -> Result<Features> {
    let n_candidates = vocab.len();
    let mut pairs: Vec<(String, u32)> = vocab.into_iter().collect();
    pairs.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut old_to_sorted = vec![0u32; n_candidates];
    for (sorted, (_, old)) in pairs.iter().enumerate() {
        old_to_sorted[*old as usize] = sorted as u32;
    }

    let mut dfs = vec![0u32; n_candidates];
    let mut tfs = vec![0u64; n_candidates];
    for row in 0..n_docs {
        for k in raw.indptr[row]..raw.indptr[row + 1] {
            let feature = old_to_sorted[raw.indices[k] as usize] as usize;
            dfs[feature] += 1;
            tfs[feature] += u64::from(raw.counts[k]);
        }
    }

    let mut mask = vec![false; n_candidates];
    let mut n_kept = 0usize;
    for feature in 0..n_candidates {
        let df = f64::from(dfs[feature]);
        mask[feature] = df <= max_doc_count && df >= min_doc_count;
        if mask[feature] {
            n_kept += 1;
        }
    }
    if let Some(limit) = limit {
        if n_kept > limit {
            let mut kept: Vec<usize> = (0..n_candidates).filter(|f| mask[*f]).collect();
            kept.sort_by(|a, b| tfs[*b].cmp(&tfs[*a]).then(a.cmp(b)));
            kept.truncate(limit);
            mask.iter_mut().for_each(|m| *m = false);
            for feature in kept {
                mask[feature] = true;
            }
            n_kept = limit;
        }
    }
    if n_kept == 0 {
        bail!("after pruning, no terms remain");
    }

    let mut old_to_new = vec![u32::MAX; n_candidates];
    let mut terms = Vec::with_capacity(n_kept);
    let mut new_vocab = HashMap::with_capacity(n_kept);
    for (feature, (term, _)) in pairs.iter().enumerate() {
        if mask[feature] {
            let new_index = terms.len() as u32;
            old_to_new[feature] = new_index;
            new_vocab.insert(term.clone(), new_index);
            terms.push(term.clone());
        }
    }

    let mut indices = Vec::with_capacity(raw.indices.len());
    let mut counts = Vec::with_capacity(raw.counts.len());
    let mut indptr = Vec::with_capacity(n_docs + 1);
    indptr.push(0);
    let mut row_buf: Vec<(u32, u32)> = Vec::new();
    for row in 0..n_docs {
        row_buf.clear();
        for k in raw.indptr[row]..raw.indptr[row + 1] {
            let feature = old_to_sorted[raw.indices[k] as usize] as usize;
            let new_index = old_to_new[feature];
            if new_index != u32::MAX {
                row_buf.push((new_index, raw.counts[k]));
            }
        }
        row_buf.sort_unstable_by_key(|(index, _)| *index);
        for (index, count) in &row_buf {
            indices.push(*index);
            counts.push(*count);
        }
        indptr.push(indices.len());
    }

    Ok(Features {
        terms,
        vocab: new_vocab,
        indptr,
        indices,
        counts,
    })
}

struct Tfidf {
    idf: Vec<f64>,
    /// float64 transform result, kept for the reference comparison
    values: Vec<f64>,
    /// float32 cast, which is what the SVM trains on (upstream `compute.py`)
    values_f32: Vec<f32>,
    norms: Vec<f64>,
}

/// `TfidfTransformer`: `1 + ln(tf)` (sublinear_tf), times idf, then L2 rows.
fn build_tfidf(features: &Features, n_docs: usize) -> Tfidf {
    let n_features = features.terms.len();
    let mut dfs = vec![0u32; n_features];
    for index in &features.indices {
        dfs[*index as usize] += 1;
    }
    let mut idf = vec![0.0f64; n_features];
    let n_samples = n_docs as f64 + 1.0;
    for (feature, idf_value) in idf.iter_mut().enumerate() {
        *idf_value = (n_samples / (f64::from(dfs[feature]) + 1.0)).ln() + 1.0;
    }

    let mut values = vec![0.0f64; features.indices.len()];
    let mut values_f32 = vec![0.0f32; features.indices.len()];
    let mut norms = Vec::with_capacity(n_docs);
    for row in 0..n_docs {
        let lo = features.indptr[row];
        let hi = features.indptr[row + 1];
        let mut sum = 0.0f64;
        for k in lo..hi {
            let value =
                (1.0 + f64::from(features.counts[k]).ln()) * idf[features.indices[k] as usize];
            values[k] = value;
            sum += value * value;
        }
        let norm = sum.sqrt();
        if norm > 0.0 {
            for value in &mut values[lo..hi] {
                *value /= norm;
            }
        }
        // norm of the normalized row, which is what the reference dumps
        let mut normalized_sum = 0.0f64;
        for value in &values[lo..hi] {
            normalized_sum += value * value;
        }
        norms.push(normalized_sum.sqrt());
        for k in lo..hi {
            values_f32[k] = values[k] as f32;
        }
    }

    Tfidf {
        idf,
        values,
        values_f32,
        norms,
    }
}

struct SvmModel {
    coef: Vec<f64>,
    intercept: f64,
    n_iter: usize,
    pg_sum: f64,
    pg_max: f64,
    pg_range: f64,
    converged: bool,
}

/// `std::mt19937`, the generator liblinear draws from through scikit-learn's
/// `newrand.h` (`std::mt19937 mt_rand`), and the one numpy's legacy
/// `RandomState` uses as well.
struct Mt19937 {
    state: [u32; 624],
    index: usize,
}

impl Mt19937 {
    fn new(seed: u32) -> Self {
        let mut state = [0u32; 624];
        state[0] = seed;
        for i in 1..624 {
            let previous = state[i - 1];
            state[i] = 1812433253u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, index: 624 }
    }

    fn next_u32(&mut self) -> u32 {
        if self.index >= 624 {
            self.generate();
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    fn generate(&mut self) {
        for i in 0..624 {
            let y = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
            let mut next = self.state[(i + 397) % 624] ^ (y >> 1);
            if y & 1 != 0 {
                next ^= 0x9908_b0df;
            }
            self.state[i] = next;
        }
        self.index = 0;
    }
}

/// `bounded_rand_int` from scikit-learn's `newrand.h`: Lemire's
/// multiply-and-shift with rejection, driven by the MT19937 stream.
fn bounded_rand_int(rng: &mut Mt19937, range: u32) -> u32 {
    let mut product = u64::from(rng.next_u32()) * u64::from(range);
    let mut low = product as u32;
    if low < range {
        let mut threshold = range.wrapping_neg();
        if threshold >= range {
            threshold -= range;
            if threshold >= range {
                threshold %= range;
            }
        }
        while low < threshold {
            product = u64::from(rng.next_u32()) * u64::from(range);
            low = product as u32;
        }
    }
    (product >> 32) as u32
}

/// `np.random.RandomState(random_state).randint(np.iinfo("i").max)`, the seed
/// scikit-learn hands to liblinear for a fit: masked rejection sampling over
/// `[0, 2^31 - 2]` on the same MT19937 stream. `_fit_liblinear` builds a fresh
/// `RandomState` per fit, so every query uses the same seed.
fn next_fit_seed(random_state: u64) -> u32 {
    const RANGE: u32 = 2_147_483_646;
    const MASK: u32 = 2_147_483_647;
    let mut rng = Mt19937::new(random_state as u32);
    loop {
        let value = rng.next_u32() & MASK;
        if value <= RANGE {
            return value;
        }
    }
}

/// liblinear's `solve_l2r_l1l2_svc` for solver type 1
/// (`penalty='l2', loss='squared_hinge', dual=True`, L2R_L2LOSS_SVC_DUAL),
/// which is what `LinearSVC` runs upstream.
///
/// Primal: `0.5 * ||w||^2 + sum_i C_i * max(0, 1 - y_i * w.x_i)^2`, where
/// `y_i` is +1 for a positive and -1 otherwise, `C_i = C * class_weight` and
/// `x_i` carries the synthetic bias feature of value `intercept_scaling`
/// (which is regularised like any other feature).
///
/// Dual: `min_{alpha >= 0} 0.5 * alpha^T (Q + D) alpha - 1^T alpha` with
/// `Q_ij = y_i y_j x_i.x_j` and `D_ii = 1 / (2 C_i)`; `w = sum_i alpha_i y_i x_i`.
///
/// The pass structure is liblinear's: the active set is shuffled with the
/// seeded generator before every pass, examples that cannot violate the KKT
/// conditions before the next rebuild are dropped (shrinking), and the fit
/// stops once the range of the projected gradient over the full example set
/// is at most `eps` (= `tol`). The visiting order is therefore a
/// deterministic function of `random_state`.
#[allow(clippy::too_many_arguments)]
fn train_svm(
    indptr: &[usize],
    indices: &[u32],
    values: &[f32],
    n_docs: usize,
    n_features: usize,
    positives: &[bool],
    c: f64,
    bias: f64,
    max_iter: usize,
    eps: f64,
    seed: u32,
) -> Result<SvmModel> {
    let n_pos = positives.iter().filter(|p| **p).count();
    if n_pos == 0 || n_pos == n_docs {
        bail!("svm needs at least one positive and one negative document");
    }
    let n_pos_f = n_pos as f64;
    let n_neg_f = (n_docs - n_pos) as f64;
    // class_weight='balanced': n / (2 * n_class) per class
    let c_pos = c * (n_docs as f64) / (2.0 * n_pos_f);
    let c_neg = c * (n_docs as f64) / (2.0 * n_neg_f);

    let mut y = vec![1.0f64; n_docs];
    let mut diag = vec![0.0f64; n_docs];
    let mut qd = vec![0.0f64; n_docs];
    for i in 0..n_docs {
        if positives[i] {
            diag[i] = 0.5 / c_pos;
        } else {
            diag[i] = 0.5 / c_neg;
            y[i] = -1.0;
        }
        // QD[i] = diag[i] + x_i.x_i, bias node last like liblinear's node order
        let mut sum = diag[i];
        for value in &values[indptr[i]..indptr[i + 1]] {
            let v = f64::from(*value);
            sum += v * v;
        }
        qd[i] = sum + bias * bias;
    }

    let mut w = vec![0.0f64; n_features + 1];
    let mut alpha = vec![0.0f64; n_docs];
    let mut index: Vec<u32> = (0..n_docs as u32).collect();
    let mut active_size = n_docs;
    // `pg_min_old` is only read by liblinear's `alpha[i] == C` branch, which the
    // L2 dual never takes (its upper bound is infinite)
    let mut pg_max_old = f64::INFINITY;
    let mut rng = Mt19937::new(seed);

    let mut pg_sum = f64::INFINITY;
    let mut pg_max = f64::INFINITY;
    let mut pg_range = f64::INFINITY;
    let mut converged = false;
    let mut iter = 0usize;
    while iter < max_iter {
        let mut pg_max_new = f64::NEG_INFINITY;
        let mut pg_min_new = f64::INFINITY;
        let mut pass_sum = 0.0f64;
        let mut pass_max = 0.0f64;

        for i in 0..active_size {
            let j = i + bounded_rand_int(&mut rng, (active_size - i) as u32) as usize;
            index.swap(i, j);
        }

        let mut s = 0usize;
        while s < active_size {
            let i = index[s] as usize;
            let lo = indptr[i];
            let hi = indptr[i + 1];
            let mut dot = 0.0f64;
            for k in lo..hi {
                dot += f64::from(values[k]) * w[indices[k] as usize];
            }
            dot += bias * w[n_features];
            let g = y[i] * dot - 1.0 + alpha[i] * diag[i];

            let pg = if alpha[i] == 0.0 {
                if g > pg_max_old {
                    // shrinking: this example cannot violate the KKT
                    // conditions before the active set is rebuilt
                    active_size -= 1;
                    index.swap(s, active_size);
                    continue;
                } else if g < 0.0 {
                    g
                } else {
                    0.0
                }
            } else {
                // the L2 dual has no upper bound, so alpha[i] == C never holds
                g
            };

            if pg > pg_max_new {
                pg_max_new = pg;
            }
            if pg < pg_min_new {
                pg_min_new = pg;
            }
            let abs_pg = pg.abs();
            pass_sum += abs_pg;
            if abs_pg > pass_max {
                pass_max = abs_pg;
            }

            if abs_pg > PG_UPDATE_EPS {
                let alpha_old = alpha[i];
                let alpha_new = (alpha_old - g / qd[i]).max(0.0);
                alpha[i] = alpha_new;
                let delta = (alpha_new - alpha_old) * y[i];
                for k in lo..hi {
                    w[indices[k] as usize] += delta * f64::from(values[k]);
                }
                w[n_features] += delta * bias;
            }
            s += 1;
        }

        iter += 1;
        pg_sum = pass_sum;
        pg_max = pass_max;
        pg_range = pg_max_new - pg_min_new;

        if pg_range <= eps {
            if active_size == n_docs {
                converged = true;
                break;
            }
            // the criterion only held on a shrunken set: verify on all examples
            active_size = n_docs;
            pg_max_old = f64::INFINITY;
            continue;
        }
        pg_max_old = if pg_max_new <= 0.0 {
            f64::INFINITY
        } else {
            pg_max_new
        };
    }

    Ok(SvmModel {
        coef: w[..n_features].to_vec(),
        intercept: bias * w[n_features],
        n_iter: iter,
        pg_sum,
        pg_max,
        pg_range,
        converged,
    })
}

/// `decision_function`: `X @ coef_.T + intercept_`. scipy upcasts the float32
/// matrix to float64 for the product, so the accumulation is float64 over
/// float32-rounded values.
fn decision_scores(
    indptr: &[usize],
    indices: &[u32],
    values: &[f32],
    n_docs: usize,
    model: &SvmModel,
) -> Vec<f64> {
    let mut scores = Vec::with_capacity(n_docs);
    for i in 0..n_docs {
        let mut dot = model.intercept;
        for k in indptr[i]..indptr[i + 1] {
            dot += f64::from(values[k]) * model.coef[indices[k] as usize];
        }
        scores.push(dot);
    }
    scores
}

fn rank_indices(scores: &[f64], pids: &[String], pid_desc: bool) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    if pid_desc {
        order.sort_by(|a, b| {
            scores[*b]
                .total_cmp(&scores[*a])
                .then(pids[*b].cmp(&pids[*a]))
        });
    } else {
        order.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]).then(a.cmp(b)));
    }
    order
}

type TermWeights = Vec<(String, f64)>;

fn weight_terms(coef: &[f64], terms: &[String]) -> (TermWeights, TermWeights) {
    let mut order: Vec<usize> = (0..coef.len()).collect();
    order.sort_by(|a, b| coef[*b].total_cmp(&coef[*a]).then(a.cmp(b)));
    let top = order[..N_TOP_TERMS.min(order.len())]
        .iter()
        .map(|i| (terms[*i].clone(), coef[*i]))
        .collect();
    let bottom = order[order.len().saturating_sub(N_BOTTOM_TERMS)..]
        .iter()
        .map(|i| (terms[*i].clone(), coef[*i]))
        .collect();
    (top, bottom)
}

#[derive(Serialize)]
struct VocabComparison {
    identical: bool,
    reference_terms: usize,
    rust_terms: usize,
    shared_terms: usize,
    only_in_reference: usize,
    only_in_rust: usize,
    index_mismatches: usize,
    only_in_reference_examples: Vec<String>,
    only_in_rust_examples: Vec<String>,
    index_mismatch_examples: Vec<String>,
}

#[derive(Serialize)]
struct MatrixComparison {
    idf_max_abs_error: f64,
    component_max_abs_error: f64,
    compared_components: usize,
    structural_mismatches: usize,
    skipped_reference_terms: usize,
    row_norm_max_abs_error: f64,
    row_norm_max_deviation_from_one: f64,
    pid_mismatches: usize,
}

#[derive(Serialize)]
struct TermWeight {
    word: String,
    weight: f64,
}

#[derive(Serialize)]
struct QueryReport {
    name: String,
    kind: String,
    positives: usize,
    svm_c: f64,
    train_seconds: f64,
    n_iter: usize,
    reference_n_iter: u64,
    converged: bool,
    pg_sum: f64,
    pg_max: f64,
    pg_range: f64,
    intercept: f64,
    reference_intercept: f64,
    spearman: f64,
    top20_jaccard: f64,
    top20_order_match: bool,
    top20_order_match_ref_pid_desc: bool,
    top20: Vec<String>,
    reference_top20: Vec<String>,
    top20_display_scores: Vec<f64>,
    top_terms: Vec<TermWeight>,
    bottom_terms: Vec<TermWeight>,
    term_weight_max_abs_error: f64,
    term_weight_terms_compared: usize,
    term_weight_terms_missing: usize,
}

#[derive(Serialize)]
struct Thresholds {
    vocabulary_identical: bool,
    idf_error_ok: bool,
    component_error_ok: bool,
    row_norm_error_ok: bool,
    spearman_ok: bool,
    top20_jaccard_ok: bool,
    all_passed: bool,
}

#[derive(Serialize)]
struct Report {
    input: String,
    reference: String,
    reference_versions: Vec<String>,
    n_docs: usize,
    n_features: usize,
    nnz: usize,
    reference_n_features: usize,
    reference_nnz: usize,
    candidate_features: usize,
    max_features: Option<usize>,
    min_doc_count: f64,
    max_doc_count: f64,
    corpus_load_seconds: f64,
    tfidf_build_seconds: f64,
    reference_load_seconds: f64,
    vocabulary: VocabComparison,
    matrix: MatrixComparison,
    queries: Vec<QueryReport>,
    spearman_min: f64,
    spearman_mean: f64,
    top20_jaccard_min: f64,
    top20_jaccard_mean: f64,
    queries_with_spearman_ge_090: usize,
    thresholds: Thresholds,
}

fn ranks(x: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..x.len()).collect();
    order.sort_by(|a, b| x[*a].total_cmp(&x[*b]).then(a.cmp(b)));
    let mut out = vec![0.0f64; x.len()];
    let mut i = 0usize;
    while i < order.len() {
        let mut j = i + 1;
        while j < order.len() && x[order[j]] == x[order[i]] {
            j += 1;
        }
        let average = (i + 1 + j) as f64 / 2.0;
        for k in i..j {
            out[order[k]] = average;
        }
        i = j;
    }
    out
}

fn spearman(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return f64::NAN;
    }
    let ra = ranks(a);
    let rb = ranks(b);
    let n = ra.len() as f64;
    let mean_a = ra.iter().sum::<f64>() / n;
    let mean_b = rb.iter().sum::<f64>() / n;
    let mut num = 0.0f64;
    let mut da = 0.0f64;
    let mut db = 0.0f64;
    for (x, y) in ra.iter().zip(&rb) {
        num += (x - mean_a) * (y - mean_b);
        da += (x - mean_a) * (x - mean_a);
        db += (y - mean_b) * (y - mean_b);
    }
    let denom = da.sqrt() * db.sqrt();
    if denom == 0.0 { 0.0 } else { num / denom }
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    let sa: HashSet<&str> = a.iter().map(String::as_str).collect();
    let sb: HashSet<&str> = b.iter().map(String::as_str).collect();
    let union = sa.union(&sb).count();
    if union == 0 {
        return 1.0;
    }
    sa.intersection(&sb).count() as f64 / union as f64
}

fn compare_vocabulary(rust_vocab: &HashMap<String, u32>, reference: &Reference) -> VocabComparison {
    let mut only_in_reference: Vec<String> = Vec::new();
    let mut only_in_rust: Vec<String> = Vec::new();
    let mut index_mismatch_examples: Vec<String> = Vec::new();
    let mut shared_terms = 0usize;
    let mut index_mismatches = 0usize;
    for (term, ref_index) in &reference.vocabulary {
        match rust_vocab.get(term) {
            None => only_in_reference.push(term.clone()),
            Some(rust_index) => {
                shared_terms += 1;
                if rust_index != ref_index {
                    index_mismatches += 1;
                    index_mismatch_examples
                        .push(format!("{term}: reference {ref_index}, rust {rust_index}"));
                }
            }
        }
    }
    for term in rust_vocab.keys() {
        if !reference.vocabulary.contains_key(term) {
            only_in_rust.push(term.clone());
        }
    }
    only_in_reference.sort();
    only_in_rust.sort();
    index_mismatch_examples.sort();
    only_in_reference.truncate(VOCAB_DIFF_EXAMPLES);
    only_in_rust.truncate(VOCAB_DIFF_EXAMPLES);
    index_mismatch_examples.truncate(VOCAB_DIFF_EXAMPLES);
    VocabComparison {
        identical: only_in_reference.is_empty() && only_in_rust.is_empty() && index_mismatches == 0,
        reference_terms: reference.vocabulary.len(),
        rust_terms: rust_vocab.len(),
        shared_terms,
        only_in_reference: reference.vocabulary.len() - shared_terms,
        only_in_rust: rust_vocab.len() - shared_terms,
        index_mismatches,
        only_in_reference_examples: only_in_reference,
        only_in_rust_examples: only_in_rust,
        index_mismatch_examples,
    }
}

fn compare_matrix(
    features: &Features,
    tfidf: &Tfidf,
    pids: &[String],
    reference: &Reference,
) -> MatrixComparison {
    let n_features = features.terms.len();
    let mut ref_terms: Vec<String> = vec![String::new(); reference.idf.len()];
    for (term, index) in &reference.vocabulary {
        if let Some(slot) = ref_terms.get_mut(*index as usize) {
            *slot = term.clone();
        }
    }

    let mut idf_max_abs_error = 0.0f64;
    for (term, ref_index) in &reference.vocabulary {
        if let Some(rust_index) = features.vocab.get(term) {
            let error =
                (tfidf.idf[*rust_index as usize] - reference.idf[*ref_index as usize]).abs();
            idf_max_abs_error = idf_max_abs_error.max(error);
        }
    }

    // 0 = empty, 1 = rust value present, 2 = matched against the reference
    let mut value_at = vec![0.0f64; n_features];
    let mut state = vec![0u8; n_features];
    let mut component_max_abs_error = 0.0f64;
    let mut compared_components = 0usize;
    let mut structural_mismatches = 0usize;
    let mut skipped_reference_terms = 0usize;
    let mut row_norm_max_abs_error = 0.0f64;
    let mut row_norm_max_deviation_from_one = 0.0f64;
    let mut pid_mismatches = 0usize;

    for (doc, ref_doc) in reference.docs.iter().enumerate() {
        if ref_doc.pid != pids[doc] {
            pid_mismatches += 1;
        }
        let lo = features.indptr[doc];
        let hi = features.indptr[doc + 1];
        for k in lo..hi {
            let index = features.indices[k] as usize;
            value_at[index] = tfidf.values[k];
            state[index] = 1;
        }
        for (ref_index, ref_value) in ref_doc.indices.iter().zip(&ref_doc.values) {
            let Some(term) = ref_terms.get(*ref_index as usize) else {
                skipped_reference_terms += 1;
                continue;
            };
            match features.vocab.get(term) {
                None => skipped_reference_terms += 1,
                Some(rust_index) => {
                    let rust_index = *rust_index as usize;
                    if state[rust_index] == 0 {
                        structural_mismatches += 1;
                    } else {
                        let error = (value_at[rust_index] - ref_value).abs();
                        component_max_abs_error = component_max_abs_error.max(error);
                        compared_components += 1;
                        state[rust_index] = 2;
                    }
                }
            }
        }
        for k in lo..hi {
            let index = features.indices[k] as usize;
            if state[index] == 1 {
                structural_mismatches += 1;
            }
            state[index] = 0;
        }
        row_norm_max_abs_error =
            row_norm_max_abs_error.max((tfidf.norms[doc] - ref_doc.norm).abs());
        row_norm_max_deviation_from_one =
            row_norm_max_deviation_from_one.max((tfidf.norms[doc] - 1.0).abs());
    }

    MatrixComparison {
        idf_max_abs_error,
        component_max_abs_error,
        compared_components,
        structural_mismatches,
        skipped_reference_terms,
        row_norm_max_abs_error,
        row_norm_max_deviation_from_one,
        pid_mismatches,
    }
}

fn read_stop_words(path: &Path) -> Result<HashSet<String>> {
    let reader =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    let mut set = HashSet::new();
    for line in reader.lines() {
        let line = line.with_context(|| format!("read {}", path.display()))?;
        if !line.is_empty() {
            set.insert(line);
        }
    }
    Ok(set)
}

fn read_corpus(path: &Path) -> Result<(Vec<String>, Vec<String>)> {
    let reader =
        BufReader::new(File::open(path).with_context(|| format!("open {}", path.display()))?);
    let mut pids = Vec::new();
    let mut texts = Vec::new();
    for (lineno, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("read line {lineno}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let paper: Paper =
            serde_json::from_str(&line).with_context(|| format!("parse line {lineno}"))?;
        // upstream compute.py: ' '.join([title, summary, ' '.join(author names)])
        let authors = paper.authors.join(" ");
        texts.push(format!("{} {} {}", paper.title, paper.summary, authors));
        pids.push(paper.id);
    }
    Ok((pids, texts))
}

/// sklearn multiplies a float `min_df` / `max_df` by the number of fit
/// documents and uses an integral one as a document count.
fn resolve_doc_count(value: &Value, n_docs: usize) -> Result<f64> {
    let Some(number) = value.as_number() else {
        bail!("min_df/max_df must be a number, got {value}");
    };
    if let Some(int) = number.as_i64() {
        return Ok(int as f64);
    }
    if let Some(uint) = number.as_u64() {
        return Ok(uint as f64);
    }
    Ok(number.as_f64().context("non-finite min_df/max_df")? * n_docs as f64)
}

fn main() -> Result<()> {
    let args = parse_args()?;

    let params: Params = serde_json::from_reader(BufReader::new(
        File::open(&args.params).with_context(|| format!("open {}", args.params.display()))?,
    ))
    .context("parse params")?;
    let tags: Vec<QuerySpec> = serde_json::from_reader(BufReader::new(
        File::open(&args.tags).with_context(|| format!("open {}", args.tags.display()))?,
    ))
    .context("parse tags")?;
    let stop_words = read_stop_words(&args.stop_words)?;

    // ---- TF-IDF build (timed) ----
    let build_start = Instant::now();
    let (pids, texts) = read_corpus(&args.input)?;
    let corpus_load_seconds = build_start.elapsed().as_secs_f64();
    let n_docs = pids.len();
    let min_doc_count = resolve_doc_count(&params.min_df, n_docs)?;
    let max_doc_count = resolve_doc_count(&params.max_df, n_docs)?;
    let max_features = args
        .max_features
        .or_else(|| params.max_features.map(|v| v as usize));
    let (raw_vocab, raw) = build_raw_counts(&texts, &stop_words)?;
    let candidate_features = raw_vocab.len();
    let features = select_features(
        raw_vocab,
        raw,
        n_docs,
        min_doc_count,
        max_doc_count,
        max_features,
    )?;
    let tfidf = build_tfidf(&features, n_docs);
    let tfidf_build_seconds = build_start.elapsed().as_secs_f64();
    drop(texts);

    // ---- reference ----
    let reference_start = Instant::now();
    let reference: Reference = serde_json::from_reader(BufReader::new(
        File::open(&args.reference)
            .with_context(|| format!("open {}", args.reference.display()))?,
    ))
    .context("parse reference")?;
    let reference_load_seconds = reference_start.elapsed().as_secs_f64();

    if reference.pids != pids {
        bail!("reference pid order does not match the corpus");
    }
    if reference.docs.len() != n_docs {
        bail!(
            "reference has {} documents, corpus has {n_docs}",
            reference.docs.len()
        );
    }
    if reference.meta.n_docs != n_docs
        || reference.meta.n_features != reference.idf.len()
        || reference.meta.n_features != reference.vocabulary.len()
    {
        bail!("reference meta is inconsistent with its own payload");
    }

    let vocabulary = compare_vocabulary(&features.vocab, &reference);
    let matrix = compare_matrix(&features, &tfidf, &pids, &reference);

    // ---- queries ----
    let ptoi: HashMap<&str, usize> = pids
        .iter()
        .enumerate()
        .map(|(index, pid)| (pid.as_str(), index))
        .collect();
    let ref_queries: HashMap<&str, &RefQuery> = reference
        .queries
        .iter()
        .map(|query| (query.name.as_str(), query))
        .collect();
    let bias = params.intercept_scaling.unwrap_or(1.0);
    let max_iter = params
        .max_iter
        .map(|v| v as usize)
        .unwrap_or(MAX_SVM_ITER)
        .min(MAX_SVM_ITER);
    let eps = params.tol.unwrap_or(SVM_EPS_FALLBACK);
    let fit_seed = next_fit_seed(params.random_state.unwrap_or(0));
    let display_factor = params.score_display_factor.unwrap_or(SCORE_DISPLAY_FACTOR);

    let mut queries = Vec::with_capacity(tags.len());
    for spec in &tags {
        let ref_query = ref_queries
            .get(spec.name.as_str())
            .with_context(|| format!("reference has no query named {}", spec.name))?;
        if ref_query.kind != spec.kind || ref_query.positives != spec.positives {
            bail!("reference query {} does not match tags.json", spec.name);
        }
        let mut positives = vec![false; n_docs];
        for pid in &spec.positives {
            let index = *ptoi
                .get(pid.as_str())
                .with_context(|| format!("positive {pid} of {} is not in the corpus", spec.name))?;
            positives[index] = true;
        }

        let train_start = Instant::now();
        let model = train_svm(
            &features.indptr,
            &features.indices,
            &tfidf.values_f32,
            n_docs,
            features.terms.len(),
            &positives,
            params.svm_c,
            bias,
            max_iter,
            eps,
            fit_seed,
        )?;
        let train_seconds = train_start.elapsed().as_secs_f64();

        let scores = decision_scores(
            &features.indptr,
            &features.indices,
            &tfidf.values_f32,
            n_docs,
            &model,
        );
        let order = rank_indices(&scores, &pids, true);
        let top20: Vec<String> = order
            .iter()
            .take(TOP_K)
            .map(|index| pids[*index].clone())
            .collect();
        let top20_display_scores: Vec<f64> = order
            .iter()
            .take(TOP_K)
            .map(|index| display_factor * scores[*index])
            .collect();

        let (top_terms_raw, bottom_terms_raw) = weight_terms(&model.coef, &features.terms);
        let mut term_weight_max_abs_error = 0.0f64;
        let mut term_weight_terms_compared = 0usize;
        let mut term_weight_terms_missing = 0usize;
        for term in ref_query
            .top_terms
            .iter()
            .chain(ref_query.bottom_terms.iter())
        {
            match features.vocab.get(&term.word) {
                None => term_weight_terms_missing += 1,
                Some(index) => {
                    let error = (model.coef[*index as usize] - term.weight).abs();
                    term_weight_max_abs_error = term_weight_max_abs_error.max(error);
                    term_weight_terms_compared += 1;
                }
            }
        }

        let spearman_value = spearman(&scores, &ref_query.scores);
        let top20_jaccard = jaccard(&top20, &ref_query.top20);
        queries.push(QueryReport {
            name: spec.name.clone(),
            kind: spec.kind.clone(),
            positives: spec.positives.len(),
            svm_c: params.svm_c,
            train_seconds,
            n_iter: model.n_iter,
            reference_n_iter: ref_query.n_iter,
            converged: model.converged,
            pg_sum: model.pg_sum,
            pg_max: model.pg_max,
            pg_range: model.pg_range,
            intercept: model.intercept,
            reference_intercept: ref_query.intercept,
            spearman: spearman_value,
            top20_jaccard,
            top20_order_match: top20 == ref_query.top20,
            top20_order_match_ref_pid_desc: top20 == ref_query.top20_pid_desc,
            top20,
            reference_top20: ref_query.top20.clone(),
            top20_display_scores,
            top_terms: top_terms_raw
                .into_iter()
                .map(|(word, weight)| TermWeight { word, weight })
                .collect(),
            bottom_terms: bottom_terms_raw
                .into_iter()
                .map(|(word, weight)| TermWeight { word, weight })
                .collect(),
            term_weight_max_abs_error,
            term_weight_terms_compared,
            term_weight_terms_missing,
        });
    }

    let n_queries = queries.len().max(1) as f64;
    let spearman_min = queries
        .iter()
        .map(|q| q.spearman)
        .fold(f64::INFINITY, f64::min);
    let spearman_mean = queries.iter().map(|q| q.spearman).sum::<f64>() / n_queries;
    let top20_jaccard_min = queries
        .iter()
        .map(|q| q.top20_jaccard)
        .fold(f64::INFINITY, f64::min);
    let top20_jaccard_mean = queries.iter().map(|q| q.top20_jaccard).sum::<f64>() / n_queries;
    let queries_with_spearman_ge_090 = queries.iter().filter(|q| q.spearman >= 0.90).count();

    let thresholds = Thresholds {
        vocabulary_identical: vocabulary.identical,
        idf_error_ok: matrix.idf_max_abs_error <= 1e-5,
        component_error_ok: matrix.component_max_abs_error <= 1e-5,
        row_norm_error_ok: matrix.row_norm_max_abs_error <= 1e-5,
        spearman_ok: queries_with_spearman_ge_090 >= 10,
        top20_jaccard_ok: top20_jaccard_mean >= 0.75,
        all_passed: false,
    };
    let thresholds = Thresholds {
        all_passed: thresholds.vocabulary_identical
            && thresholds.idf_error_ok
            && thresholds.component_error_ok
            && thresholds.row_norm_error_ok
            && thresholds.spearman_ok
            && thresholds.top20_jaccard_ok,
        ..thresholds
    };

    let report = Report {
        input: args.input.display().to_string(),
        reference: args.reference.display().to_string(),
        reference_versions: vec![
            format!("python {}", reference.meta.python),
            format!("numpy {}", reference.meta.numpy),
            format!("sklearn {}", reference.meta.sklearn),
            format!("scipy {}", reference.meta.scipy),
        ],
        n_docs,
        n_features: features.terms.len(),
        nnz: features.indices.len(),
        reference_n_features: reference.meta.n_features,
        reference_nnz: reference.meta.nnz,
        candidate_features,
        max_features,
        min_doc_count,
        max_doc_count,
        corpus_load_seconds,
        tfidf_build_seconds,
        reference_load_seconds,
        vocabulary,
        matrix,
        queries,
        spearman_min,
        spearman_mean,
        top20_jaccard_min,
        top20_jaccard_mean,
        queries_with_spearman_ge_090,
        thresholds,
    };

    let mut writer = BufWriter::new(
        File::create(&args.report).with_context(|| format!("create {}", args.report.display()))?,
    );
    serde_json::to_writer_pretty(&mut writer, &report).context("serialize report")?;
    writer.write_all(b"\n")?;
    writer.flush()?;

    println!(
        "docs={} candidates={} features={} nnz={}",
        n_docs, candidate_features, report.n_features, report.nnz
    );
    println!(
        "tfidf_build={:.3}s (corpus load {:.3}s) reference_load={:.3}s",
        tfidf_build_seconds, corpus_load_seconds, reference_load_seconds
    );
    println!(
        "vocab identical={} shared={} only_ref={} only_rust={} index_mismatches={}",
        report.vocabulary.identical,
        report.vocabulary.shared_terms,
        report.vocabulary.only_in_reference,
        report.vocabulary.only_in_rust,
        report.vocabulary.index_mismatches
    );
    println!(
        "idf_err={:.3e} component_err={:.3e} norm_err={:.3e} norm_dev_from_one={:.3e} structural={} skipped_terms={}",
        report.matrix.idf_max_abs_error,
        report.matrix.component_max_abs_error,
        report.matrix.row_norm_max_abs_error,
        report.matrix.row_norm_max_deviation_from_one,
        report.matrix.structural_mismatches,
        report.matrix.skipped_reference_terms
    );
    for query in &report.queries {
        println!(
            "  {:<24} train={:.3}s iter={} ref_iter={} spearman={:.6} jaccard={:.3} order={} weight_err={:.3e}",
            query.name,
            query.train_seconds,
            query.n_iter,
            query.reference_n_iter,
            query.spearman,
            query.top20_jaccard,
            query.top20_order_match,
            query.term_weight_max_abs_error
        );
    }
    println!(
        "spearman min={:.6} mean={:.6} (>=0.90: {}/{})",
        spearman_min,
        spearman_mean,
        queries_with_spearman_ge_090,
        report.queries.len()
    );
    println!(
        "top20 jaccard min={:.3} mean={:.3}",
        top20_jaccard_min, top20_jaccard_mean
    );
    println!("thresholds all_passed={}", report.thresholds.all_passed);

    Ok(())
}
