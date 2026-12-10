//! Balanced, squared-hinge linear SVM with liblinear-style dual optimization.

use super::tfidf::Features;

pub(crate) const DEFAULT_C: f64 = 0.01;
pub(super) const DISPLAY_FACTOR: f64 = 100.0;
const MAX_ITERATIONS: usize = 10_000;
const TOLERANCE: f64 = 1e-6;
const UPDATE_TOLERANCE: f64 = 1e-12;
// `np.random.RandomState(0).randint(np.iinfo("i").max)`, passed to liblinear.
const FIT_SEED: u32 = 209_652_396;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FitStatus {
    EmptyCorpus,
    EmptyVocabulary,
    NoPositiveSamples,
    NoNegativeSamples,
    InvalidC,
    DidNotConverge { iterations: usize },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ScoredPaper {
    pub paper_id: i64,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct TermWeight {
    pub text: String,
    pub weight: f64,
}

#[derive(Debug)]
pub(super) struct Model {
    pub ranked: Vec<ScoredPaper>,
    pub positive_weights: Vec<TermWeight>,
    pub negative_weights: Vec<TermWeight>,
    pub iterations: usize,
}

pub(super) type Fit = std::result::Result<Model, FitStatus>;

/// `positive_ids` is sorted by paper ID, as it is in the SQLite snapshot.
pub(super) fn fit(features: &Features, positive_ids: &[i64], c: f64) -> Fit {
    fit_with_limit(features, positive_ids, c, MAX_ITERATIONS)
}

fn fit_with_limit(features: &Features, positive_ids: &[i64], c: f64, max_iterations: usize) -> Fit {
    let samples = features.paper_ids.len();
    if samples == 0 {
        return Err(FitStatus::EmptyCorpus);
    }
    if features.terms.is_empty() {
        return Err(FitStatus::EmptyVocabulary);
    }
    let positives: Vec<bool> = features
        .paper_ids
        .iter()
        .map(|id| positive_ids.binary_search(id).is_ok())
        .collect();
    let positive_count = positives.iter().filter(|&&positive| positive).count();
    if positive_count == 0 {
        return Err(FitStatus::NoPositiveSamples);
    }
    if positive_count == samples {
        return Err(FitStatus::NoNegativeSamples);
    }
    let negative_diagonal = class_diagonal(c, samples, samples - positive_count)?;
    let positive_diagonal = class_diagonal(c, samples, positive_count)?;
    let diagonal: Vec<_> = positives
        .iter()
        .map(|&positive| {
            if positive {
                positive_diagonal
            } else {
                negative_diagonal
            }
        })
        .collect();

    let (weights, iterations) = optimize(features, &positives, &diagonal, max_iterations)?;
    score(features, weights, iterations)
}

fn class_diagonal(
    c: f64,
    samples: usize,
    class_size: usize,
) -> std::result::Result<f64, FitStatus> {
    // class_weight='balanced': n / (2 * n_class)
    let class_c = c * (samples as f64 / (2.0 * class_size as f64));
    let diagonal = 0.5 / class_c;
    if class_c.is_finite() && diagonal.is_finite() && diagonal > 0.0 {
        Ok(diagonal)
    } else {
        Err(FitStatus::InvalidC)
    }
}

/// Minimize `0.5 * alpha^T (Q + D) alpha - sum(alpha)` for nonnegative alpha.
/// `Q_ij = y_i y_j x_i.x_j` and `D_ii = 1 / (2 C_i)`. The unit bias is
/// appended to each row implicitly and is regularized along with its weights.
fn optimize(
    features: &Features,
    positives: &[bool],
    diagonal: &[f64],
    max_iterations: usize,
) -> std::result::Result<(Vec<f64>, usize), FitStatus> {
    let samples = positives.len();
    let bias_column = features.terms.len();
    let squared_norms: Vec<_> = diagonal
        .iter()
        .enumerate()
        .map(|(row, &diagonal)| {
            features
                .row(row)
                .1
                .iter()
                .fold(diagonal, |sum, &value| sum + f64::from(value).powi(2))
                + 1.0
        })
        .collect();
    let mut weights = vec![0.0; bias_column + 1];
    let mut alpha = vec![0.0; samples];
    let mut order: Vec<_> = (0..samples).collect();
    let mut active = samples;
    let mut previous_max = f64::INFINITY;
    let mut random = Mt19937::new(FIT_SEED);

    for iteration in 1..=max_iterations {
        for i in 0..active {
            let j = i + random.bounded((active - i) as u32) as usize;
            order.swap(i, j);
        }
        let mut projected_max = f64::NEG_INFINITY;
        let mut projected_min = f64::INFINITY;
        let mut cursor = 0;
        while cursor < active {
            let index = order[cursor];
            let (columns, values) = features.row(index);
            let label = if positives[index] { 1.0 } else { -1.0 };
            let prediction = dot(columns, values, &weights) + weights[bias_column];
            let gradient = label * prediction - 1.0 + alpha[index] * diagonal[index];
            if !gradient.is_finite() {
                return Err(FitStatus::DidNotConverge {
                    iterations: iteration,
                });
            }
            let projected = if alpha[index] == 0.0 {
                if gradient > previous_max {
                    active -= 1;
                    order.swap(cursor, active);
                    continue;
                }
                gradient.min(0.0)
            } else {
                gradient
            };
            projected_max = projected_max.max(projected);
            projected_min = projected_min.min(projected);

            if projected.abs() > UPDATE_TOLERANCE {
                let new_alpha = (alpha[index] - gradient / squared_norms[index]).max(0.0);
                if !new_alpha.is_finite() {
                    return Err(FitStatus::DidNotConverge {
                        iterations: iteration,
                    });
                }
                let delta = (new_alpha - alpha[index]) * label;
                alpha[index] = new_alpha;
                for (&column, &value) in columns.iter().zip(values) {
                    weights[column as usize] += delta * f64::from(value);
                }
                weights[bias_column] += delta;
            }
            cursor += 1;
        }

        if projected_max - projected_min <= TOLERANCE {
            if active == samples {
                return Ok((weights, iteration));
            }
            // The shrunken set satisfied the rule. Recheck the full set.
            active = samples;
            previous_max = f64::INFINITY;
        } else if projected_max > 0.0 {
            previous_max = projected_max;
        } else {
            previous_max = f64::INFINITY;
        }
    }
    Err(FitStatus::DidNotConverge {
        iterations: max_iterations,
    })
}

fn score(features: &Features, weights: Vec<f64>, iterations: usize) -> Fit {
    let bias = weights[features.terms.len()];
    let mut ranked = Vec::with_capacity(features.paper_ids.len());
    for (index, &paper_id) in features.paper_ids.iter().enumerate() {
        let (columns, values) = features.row(index);
        let score = dot(columns, values, &weights) + bias;
        if !score.is_finite() || !(score * DISPLAY_FACTOR).is_finite() {
            return Err(FitStatus::DidNotConverge { iterations });
        }
        ranked.push(ScoredPaper { paper_id, score });
    }
    ranked.sort_unstable_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .expect("validated finite scores")
            .then(b.paper_id.cmp(&a.paper_id))
    });

    let mut columns: Vec<_> = (0..features.terms.len()).collect();
    columns.sort_unstable_by(|&a, &b| weights[b].total_cmp(&weights[a]).then(a.cmp(&b)));
    let weight = |index: usize| TermWeight {
        text: features.terms[index].text.clone(),
        weight: weights[index],
    };
    let positive_weights = columns
        .iter()
        .copied()
        .take_while(|&index| weights[index] > 0.0)
        .take(40)
        .map(weight)
        .collect();
    let negative_weights = columns
        .into_iter()
        .rev()
        .take_while(|&index| weights[index] < 0.0)
        .take(20)
        .map(weight)
        .collect();
    Ok(Model {
        ranked,
        positive_weights,
        negative_weights,
        iterations,
    })
}

fn dot(columns: &[u32], values: &[f32], weights: &[f64]) -> f64 {
    columns
        .iter()
        .zip(values)
        .fold(0.0, |sum, (&column, &value)| {
            sum + weights[column as usize] * f64::from(value)
        })
}

/// `std::mt19937` and Lemire's bounded draw used by the reference solver.
struct Mt19937 {
    state: [u32; 624],
    index: usize,
}

impl Mt19937 {
    fn new(seed: u32) -> Self {
        let mut state = [0; 624];
        state[0] = seed;
        for i in 1..state.len() {
            let previous = state[i - 1];
            state[i] = 1812433253u32
                .wrapping_mul(previous ^ (previous >> 30))
                .wrapping_add(i as u32);
        }
        Self { state, index: 624 }
    }

    fn next(&mut self) -> u32 {
        if self.index == self.state.len() {
            for i in 0..624 {
                let joined =
                    (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
                let mut next = self.state[(i + 397) % 624] ^ (joined >> 1);
                if joined & 1 != 0 {
                    next ^= 0x9908_b0df;
                }
                self.state[i] = next;
            }
            self.index = 0;
        }
        let mut value = self.state[self.index];
        self.index += 1;
        value ^= value >> 11;
        value ^= (value << 7) & 0x9d2c_5680;
        value ^= (value << 15) & 0xefc6_0000;
        value ^ (value >> 18)
    }

    fn bounded(&mut self, upper: u32) -> u32 {
        let threshold = upper.wrapping_neg() % upper;
        loop {
            let product = u64::from(self.next()) * u64::from(upper);
            if product as u32 >= threshold {
                return (product >> 32) as u32;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recommend::tfidf::{FeatureBuilder, FeatureParameters};

    #[test]
    fn validates_sample_sets_and_extreme_regularization() {
        let mut builder = FeatureBuilder::new();
        assert_eq!(
            fit(
                &builder.finish(FeatureParameters::default()),
                &[],
                DEFAULT_C
            )
            .unwrap_err(),
            FitStatus::EmptyCorpus
        );
        builder = FeatureBuilder::new();
        builder.push(1, "the and").unwrap();
        assert_eq!(
            fit(
                &builder.finish(FeatureParameters::default()),
                &[1],
                DEFAULT_C
            )
            .unwrap_err(),
            FitStatus::EmptyVocabulary
        );
        builder = FeatureBuilder::new();
        builder.push(1, "cats").unwrap();
        builder.push(2, "dogs").unwrap();
        builder.push(3, "the").unwrap();
        builder.push(4, "and").unwrap();
        let features = builder.finish(FeatureParameters {
            min_documents: 1,
            max_document_fraction: 1.0,
            ..FeatureParameters::default()
        });
        assert_eq!(
            fit(&features, &[], DEFAULT_C).unwrap_err(),
            FitStatus::NoPositiveSamples
        );
        assert_eq!(
            fit(&features, &[1, 2, 3, 4], DEFAULT_C).unwrap_err(),
            FitStatus::NoNegativeSamples
        );
        for c in [f64::MIN_POSITIVE / 8.0, f64::MAX, f64::INFINITY] {
            assert_eq!(fit(&features, &[1], c).unwrap_err(), FitStatus::InvalidC);
        }
        assert_eq!(
            fit_with_limit(&features, &[1], DEFAULT_C, 1).unwrap_err(),
            FitStatus::DidNotConverge { iterations: 1 }
        );
        let model = fit(&features, &[1], DEFAULT_C).unwrap();
        assert_eq!(model.ranked[0].paper_id, 1);
        assert!(model.iterations > 1);
        assert_eq!(model.positive_weights[0].text, "cats");
        assert_eq!(model.negative_weights[0].text, "dogs");
        assert!(model.positive_weights[0].weight > 0.0);
        assert!(model.negative_weights[0].weight < 0.0);
        let tied: Vec<_> = model
            .ranked
            .iter()
            .filter(|paper| paper.paper_id >= 3)
            .collect();
        assert_eq!(tied[0].score, tied[1].score);
        assert_eq!((tied[0].paper_id, tied[1].paper_id), (4, 3));
    }
}
