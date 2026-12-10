//! The feature pipeline validated in ADR-0004.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::Connection;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

use crate::{AppError, Result};

pub(super) const MAX_TERMS: usize = 20_000;

static TOKEN_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9_]+").expect("constant token pattern"));
static WORD_CHARACTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\p{L}\p{N}_]\z").expect("constant word pattern"));
static ENGLISH_STOP_WORDS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    include_str!("../../tests/fixtures/tfidf/english_stop_words.txt")
        .lines()
        .collect()
});

#[derive(Clone, Copy)]
pub(super) struct FeatureParameters {
    pub min_documents: usize,
    pub max_document_fraction: f64,
    pub max_terms: usize,
}

impl Default for FeatureParameters {
    fn default() -> Self {
        Self {
            min_documents: 5,
            max_document_fraction: 0.1,
            max_terms: MAX_TERMS,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Term {
    pub text: String,
    pub idf: f64,
}

/// A CSR matrix with strictly increasing paper IDs and sorted columns per row.
#[derive(Debug, PartialEq)]
pub(super) struct Features {
    pub paper_ids: Vec<i64>,
    pub terms: Vec<Term>,
    pub offsets: Vec<u32>,
    pub columns: Vec<u32>,
    pub values: Vec<f32>,
}

impl Features {
    pub fn row(&self, index: usize) -> (&[u32], &[f32]) {
        let range = self.offsets[index] as usize..self.offsets[index + 1] as usize;
        (&self.columns[range.clone()], &self.values[range])
    }
}

pub(super) fn read_counts(connection: &Connection) -> Result<FeatureBuilder> {
    let mut statement = connection.prepare(
        "SELECT p.paper_id, p.title, p.abstract, coalesce((
             SELECT group_concat(a.display_name, ' ' ORDER BY pa.position)
             FROM paper_authors pa JOIN authors a ON a.author_id = pa.author_id
             WHERE pa.paper_id = p.paper_id
         ), '') FROM papers p ORDER BY p.paper_id",
    )?;
    let mut rows = statement.query([])?;
    let mut builder = FeatureBuilder::new();
    while let Some(row) = rows.next()? {
        let title: String = row.get(1)?;
        let abstract_text: String = row.get(2)?;
        let authors: String = row.get(3)?;
        builder.push(row.get(0)?, &format!("{title} {abstract_text} {authors}"))?;
    }
    Ok(builder)
}

#[derive(Default)]
struct Tokenizer {
    non_ascii_word: HashMap<char, bool>,
}

impl Tokenizer {
    fn is_word(&mut self, c: char) -> bool {
        if c.is_ascii() {
            return c.is_ascii_alphanumeric() || c == '_';
        }
        *self
            .non_ascii_word
            .entry(c)
            .or_insert_with(|| WORD_CHARACTER.is_match(c.encode_utf8(&mut [0; 4])))
    }

    fn tokens<'a>(&mut self, text: &'a str) -> Vec<&'a str> {
        // Python's `\w` uses Unicode letters, numbers and `_`. Check the
        // boundaries of each ASCII run explicitly to match `findall`.
        TOKEN_RUN
            .find_iter(text)
            .filter_map(|span| {
                let token = span.as_str();
                let first = token.as_bytes()[0];
                (token.len() >= 2
                    && (first.is_ascii_alphabetic() || first == b'_')
                    && !ENGLISH_STOP_WORDS.contains(token)
                    && !text[..span.start()]
                        .chars()
                        .next_back()
                        .is_some_and(|c| self.is_word(c))
                    && !text[span.end()..]
                        .chars()
                        .next()
                        .is_some_and(|c| self.is_word(c)))
                .then_some(token)
            })
            .collect()
    }
}

fn preprocess(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.chars()
        .flat_map(char::to_lowercase)
        .nfkd()
        .filter(|&c| canonical_combining_class(c) == 0)
        .collect()
}

#[derive(Default)]
struct Frequency {
    documents: usize,
    total: u64,
}

/// Keep only the current paper's text while collecting counts for all rows.
pub(super) struct FeatureBuilder {
    tokenizer: Tokenizer,
    paper_ids: Vec<i64>,
    vocabulary: HashMap<String, u32>,
    frequencies: Vec<Frequency>,
    counts: Vec<(u32, u32)>,
    offsets: Vec<u32>,
    document_counts: HashMap<u32, u32>,
}

impl FeatureBuilder {
    pub fn new() -> Self {
        Self {
            tokenizer: Tokenizer::default(),
            paper_ids: Vec::new(),
            vocabulary: HashMap::new(),
            frequencies: Vec::new(),
            counts: Vec::new(),
            offsets: vec![0],
            document_counts: HashMap::new(),
        }
    }

    pub fn push(&mut self, paper_id: i64, text: &str) -> Result<()> {
        if self.paper_ids.last().is_some_and(|&id| id >= paper_id) {
            return Err(AppError::internal("feature paper IDs must be increasing"));
        }
        let text = preprocess(text);
        let tokens = self.tokenizer.tokens(&text);
        self.document_counts.clear();
        for token in &tokens {
            self.count(token)?;
        }
        // Stop words have already been removed, so the surviving tokens form
        // bigrams even where a stop word separated them in the input.
        let mut bigram = String::new();
        for tokens in tokens.windows(2) {
            bigram.clear();
            bigram.push_str(tokens[0]);
            bigram.push(' ');
            bigram.push_str(tokens[1]);
            self.count(&bigram)?;
        }
        for (&index, &count) in &self.document_counts {
            let frequency = &mut self.frequencies[index as usize];
            frequency.documents += 1;
            frequency.total += u64::from(count);
            self.counts.push((index, count));
        }
        self.offsets.push(to_index(self.counts.len())?);
        self.paper_ids.push(paper_id);
        Ok(())
    }

    fn count(&mut self, term: &str) -> Result<()> {
        let index = match self.vocabulary.get(term) {
            Some(&index) => index,
            None => {
                let index = to_index(self.vocabulary.len())?;
                self.vocabulary.insert(term.to_owned(), index);
                self.frequencies.push(Frequency::default());
                index
            }
        };
        let count = self.document_counts.entry(index).or_default();
        *count = count
            .checked_add(1)
            .ok_or_else(|| AppError::internal("document term count exceeds the supported range"))?;
        Ok(())
    }

    pub fn finish(self, parameters: FeatureParameters) -> Features {
        let max_documents = self.paper_ids.len() as f64 * parameters.max_document_fraction;
        let mut selected: Vec<_> = self
            .vocabulary
            .into_iter()
            .filter(|&(_, index)| {
                let documents = self.frequencies[index as usize].documents;
                documents >= parameters.min_documents && documents as f64 <= max_documents
            })
            .collect();
        if selected.len() > parameters.max_terms {
            // Frequency ties are resolved alphabetically before truncation.
            selected.select_nth_unstable_by(parameters.max_terms, |a, b| {
                self.frequencies[b.1 as usize]
                    .total
                    .cmp(&self.frequencies[a.1 as usize].total)
                    .then(a.0.cmp(&b.0))
            });
            selected.truncate(parameters.max_terms);
        }
        selected.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let mut mapping = vec![u32::MAX; self.frequencies.len()];
        let mut terms = Vec::with_capacity(selected.len());
        let mut nonzero = 0;
        let documents = self.paper_ids.len() as f64;
        for (text, old) in selected {
            let frequency = self.frequencies[old as usize].documents;
            nonzero += frequency;
            let idf = ((1.0 + documents) / (1.0 + frequency as f64)).ln() + 1.0;
            mapping[old as usize] = terms.len() as u32;
            terms.push(Term { text, idf });
        }

        let mut offsets = Vec::with_capacity(self.offsets.len());
        let mut columns = Vec::with_capacity(nonzero);
        let mut values = Vec::with_capacity(nonzero);
        let mut row = Vec::new();
        offsets.push(0);
        for bounds in self.offsets.windows(2) {
            row.clear();
            for &(old, count) in &self.counts[bounds[0] as usize..bounds[1] as usize] {
                let index = mapping[old as usize];
                if index != u32::MAX {
                    let value = (1.0 + f64::from(count).ln()) * terms[index as usize].idf;
                    row.push((index, value));
                }
            }
            row.sort_unstable_by_key(|&(index, _)| index);
            let norm = row
                .iter()
                .map(|&(_, value)| value * value)
                .sum::<f64>()
                .sqrt();
            for &(index, value) in &row {
                columns.push(index);
                values.push((value / norm) as f32);
            }
            // Each retained row is a subset of the bounded input counts.
            offsets.push(columns.len() as u32);
        }
        Features {
            paper_ids: self.paper_ids,
            terms,
            offsets,
            columns,
            values,
        }
    }
}

fn to_index(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| AppError::internal("feature matrix exceeds the index range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_unicode_boundaries_and_bigrams_match_the_reference_rules() {
        let text = preprocess("Café and Günther with 9bad a βdrop 𐐀wrong clip\u{200c}this _ok");
        let tokens = Tokenizer::default().tokens(&text);
        assert_eq!(tokens, ["cafe", "gunther", "clip", "_ok"]);

        let mut builder = FeatureBuilder::new();
        builder.push(1, "Café and Günther").unwrap();
        let features = builder.finish(FeatureParameters {
            min_documents: 1,
            max_document_fraction: 1.0,
            ..FeatureParameters::default()
        });
        let terms: Vec<_> = features
            .terms
            .iter()
            .map(|term| term.text.as_str())
            .collect();
        assert_eq!(terms, ["cafe", "cafe gunther", "gunther"]);
    }

    #[test]
    fn frequency_filters_and_truncation_preserve_deterministic_term_order() {
        let mut builder = FeatureBuilder::new();
        builder
            .push(1, "Café and zephyr zephyr common obsolete")
            .unwrap();
        builder.push(2, "cafe zephyr common").unwrap();
        builder.push(3, "common punctuation").unwrap();
        let features = builder.finish(FeatureParameters {
            min_documents: 2,
            max_document_fraction: 2.0 / 3.0,
            max_terms: 2,
        });
        let terms: Vec<_> = features
            .terms
            .iter()
            .map(|term| term.text.as_str())
            .collect();
        assert_eq!(terms, ["cafe", "zephyr"]);
        let expected_idf = (4.0f64 / 3.0).ln() + 1.0;
        assert_eq!(features.terms[1].idf, expected_idf);
        let tf = 1.0 + 2.0f64.ln();
        let norm = (1.0 + tf * tf).sqrt();
        assert_eq!(
            features.row(0),
            (&[0, 1][..], &[(1.0 / norm) as f32, (tf / norm) as f32][..])
        );
        assert!(features.row(2).1.is_empty());
    }
}
