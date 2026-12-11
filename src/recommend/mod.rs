//! TF-IDF feature construction and linear SVM recommendations.

mod artifact;
mod cache;
mod format;
mod service;
mod svm;
mod tfidf;

pub use artifact::{BuildReport, BuildStatus, build_features};
pub(crate) use service::{
    DigestPaper, KeywordWeight, Recommendation, RecommendationSource, Status,
};
pub use service::{RecommendationService, TagEvaluation, TagScores, score_tag};
pub(crate) use svm::{DEFAULT_C, TermWeight};

#[cfg(test)]
mod reference;
