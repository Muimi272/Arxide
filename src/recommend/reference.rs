//! Compare the current production pipeline to the fixed Python outputs.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::db::Db;
use crate::domain::{CategoryInput, PaperInput};

use super::svm;
use super::tfidf::{self, FeatureParameters};

#[derive(Deserialize)]
struct FixturePaper {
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

impl From<FixturePaper> for PaperInput {
    fn from(paper: FixturePaper) -> Self {
        let categories = paper.categories.into_iter().map(|code| CategoryInput {
            is_primary: code == paper.primary_category,
            code,
            name: None,
        });
        Self {
            arxiv_id: paper.id,
            version: paper.version,
            title: paper.title,
            abstract_text: paper.summary,
            authors: paper.authors,
            categories: categories.collect(),
            submitted_at: paper.published_ts,
            updated_at: paper.updated_ts,
            abs_url: paper.abs_url,
            pdf_url: paper.pdf_url,
        }
    }
}

#[derive(Deserialize)]
struct Reference {
    pids: Vec<String>,
    vocabulary: HashMap<String, usize>,
    idf: Vec<f64>,
    docs: Vec<ReferenceRow>,
    queries: Vec<ReferenceQuery>,
}

#[derive(Deserialize)]
struct ReferenceRow {
    pid: String,
    indices: Vec<u32>,
    values: Vec<f64>,
    norm: f64,
}

#[derive(Deserialize)]
struct ReferenceQuery {
    name: String,
    positives: Vec<String>,
    scores: Vec<f64>,
    top20: Vec<String>,
}

#[test]
fn production_features_and_svm_match_pinned_python() {
    let reference: Reference =
        serde_json::from_str(include_str!("../../tests/fixtures/tfidf/reference.json")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let db = Db::open_path(&directory.path().join("reference.db"), 1).unwrap();
    db.migrate().unwrap();
    db.write(|transaction| {
        for line in include_str!("../../tests/fixtures/tfidf/corpus.jsonl").lines() {
            let paper: FixturePaper = serde_json::from_str(line).unwrap();
            transaction.upsert_paper(&paper.into())?;
        }
        Ok(())
    })
    .unwrap();

    let (pids, builder) = db
        .read_dedicated_snapshot(|connection| {
            let mut papers = connection.prepare("SELECT arxiv_id FROM papers ORDER BY paper_id")?;
            let pids = papers
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((pids, tfidf::read_counts(connection)?))
        })
        .unwrap();
    let features = builder.finish(FeatureParameters::default());
    assert_eq!(pids.len(), 300);
    assert_eq!(pids, reference.pids);
    assert_eq!(features.terms.len(), reference.vocabulary.len());
    assert_eq!(features.paper_ids.len(), reference.docs.len());
    let mut idf_error = 0.0f64;
    for (index, term) in features.terms.iter().enumerate() {
        assert_eq!(reference.vocabulary.get(&term.text), Some(&index));
        idf_error = idf_error.max((term.idf - reference.idf[index]).abs());
    }
    let mut value_error = 0.0f64;
    let mut norm_error = 0.0f64;
    for (index, row) in reference.docs.iter().enumerate() {
        let (columns, values) = features.row(index);
        assert_eq!(pids[index], row.pid);
        assert_eq!(columns, row.indices, "{}", row.pid);
        assert_eq!(values.len(), row.values.len());
        for (&actual, &expected) in values.iter().zip(&row.values) {
            value_error = value_error.max((f64::from(actual) - expected).abs());
        }
        let norm = values
            .iter()
            .map(|&v| f64::from(v).powi(2))
            .sum::<f64>()
            .sqrt();
        norm_error = norm_error.max((norm - row.norm).abs());
        if !values.is_empty() {
            assert!((norm - 1.0).abs() <= 1e-5, "{}: {norm}", row.pid);
        }
    }
    assert!(idf_error <= 1e-5 && value_error <= 1e-5 && norm_error <= 1e-5);

    let by_arxiv_id: HashMap<_, _> = pids.iter().zip(&features.paper_ids).collect();
    assert_eq!(reference.queries.len(), 13);
    let mut qualifying = 0;
    let mut minimum_spearman = 1.0f64;
    let mut jaccard_sum = 0.0;
    for query in &reference.queries {
        let mut positives: Vec<_> = query.positives.iter().map(|id| *by_arxiv_id[id]).collect();
        positives.sort_unstable();
        let model = svm::fit(&features, &positives, svm::DEFAULT_C)
            .unwrap_or_else(|status| panic!("{}: {status:?}", query.name));
        let mut scores = vec![0.0; pids.len()];
        let mut top20 = HashSet::with_capacity(20);
        for (rank, paper) in model.ranked.iter().enumerate() {
            let index = features.paper_ids.binary_search(&paper.paper_id).unwrap();
            scores[index] = paper.score;
            if rank < 20 {
                top20.insert(&pids[index]);
            }
        }
        let expected: HashSet<_> = query.top20.iter().collect();
        let jaccard =
            top20.intersection(&expected).count() as f64 / top20.union(&expected).count() as f64;
        let spearman = spearman(&scores, &query.scores);
        qualifying += usize::from(spearman >= 0.90);
        minimum_spearman = minimum_spearman.min(spearman);
        jaccard_sum += jaccard;
        eprintln!(
            "{}: Spearman {spearman:.6}, Jaccard {jaccard:.6}, {} iterations",
            query.name, model.iterations
        );
    }
    let mean_jaccard = jaccard_sum / reference.queries.len() as f64;
    eprintln!(
        "max IDF error {idf_error:.3e}, nonzero error {value_error:.3e}, row norm error {norm_error:.3e}. Spearman min {minimum_spearman:.6}, mean Top 20 Jaccard {mean_jaccard:.6}"
    );
    assert!(qualifying >= 10, "qualifying comparisons: {qualifying}");
    assert!(mean_jaccard >= 0.75, "mean Jaccard: {mean_jaccard}");
}

fn spearman(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    let center = (a.len() as f64 - 1.0) / 2.0;
    let ranks_a = ranks(a);
    let ranks_b = ranks(b);
    let (mut covariance, mut variance_a, mut variance_b) = (0.0, 0.0, 0.0);
    for (a, b) in ranks_a.into_iter().zip(ranks_b) {
        let centered_a = a - center;
        let centered_b = b - center;
        covariance += centered_a * centered_b;
        variance_a += centered_a * centered_a;
        variance_b += centered_b * centered_b;
    }
    covariance / (variance_a * variance_b).sqrt()
}

fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<_> = (0..values.len()).collect();
    order.sort_unstable_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut ranks = vec![0.0; values.len()];
    let mut start = 0;
    while start < order.len() {
        let end =
            start + order[start..].partition_point(|&index| values[index] == values[order[start]]);
        let rank = (start + end - 1) as f64 / 2.0;
        for &index in &order[start..end] {
            ranks[index] = rank;
        }
        start = end;
    }
    ranks
}
