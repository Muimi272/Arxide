//! Prepare deterministic, version-bound input within the serialized request budget.

use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::worker::{Code, InputIdentity, PaperSnapshot};

use super::InputSource;
use super::provider::{Credentials, MAX_REQUEST_BYTES, encode_request};

pub(crate) struct Prepared {
    pub identity: InputIdentity,
    pub body: Vec<u8>,
}

pub(crate) fn prepare(
    paper: &PaperSnapshot,
    text: Option<&str>,
    credentials: &Credentials,
) -> Result<Prepared, Code> {
    prepare_with_budget(paper, text, credentials, MAX_REQUEST_BYTES)
}

fn prepare_with_budget(
    paper: &PaperSnapshot,
    text: Option<&str>,
    credentials: &Credentials,
    budget: usize,
) -> Result<Prepared, Code> {
    let abstract_text = format!(
        "Title\n{}\n\nOriginal abstract\n{}",
        paper.title, paper.abstract_text
    );
    if abstract_text.len() > budget {
        return Err(Code::InputBudgetExceeded);
    }
    let original = encode_request(credentials, &abstract_text);
    if original.len() > budget {
        return Err(Code::InputBudgetExceeded);
    }
    let use_abstract = || prepared(original, credentials, InputSource::OriginalAbstract);
    let Some(text) = text
        .map(str::trim)
        .filter(|text| text.chars().any(char::is_alphabetic))
    else {
        return Ok(use_abstract());
    };
    let prefix = format!("{abstract_text}\n\nPaper body\n");
    let base = encode_request(credentials, &prefix).len();
    let Some(remaining) = budget.checked_sub(base) else {
        return Ok(use_abstract());
    };
    if json_text_bytes(text) <= remaining {
        return Ok(prepared(
            encode_request(credentials, &format!("{prefix}{text}")),
            credentials,
            InputSource::FullText,
        ));
    }
    let segments = paragraphs(text, remaining / 3);
    if segments.is_empty() {
        return Ok(use_abstract());
    }
    let methodology = nearby(&segments, &METHOD, segments.len() / 2);
    let results = nearby(&segments, &RESULTS, segments.len() * 3 / 4);
    let mut selected = vec![false; segments.len()];
    let mut spare = 0;
    for (slot, start) in [0, methodology, results].into_iter().enumerate() {
        let share = remaining / 3 + spare + usize::from(slot == 2) * (remaining % 3);
        spare = take_segments(&segments, &mut selected, start, share);
    }
    // Fill unused space from the front while keeping every selected paragraph
    // at its original position and selecting each at most once.
    take_segments(&segments, &mut selected, 0, spare);
    let body = segments
        .iter()
        .zip(selected)
        .filter_map(|(segment, chosen)| chosen.then_some(*segment))
        .collect::<Vec<_>>()
        .join("\n\n");
    if body.is_empty() || !body.chars().any(char::is_alphabetic) {
        return Ok(use_abstract());
    }
    let encoded = encode_request(credentials, &format!("{prefix}{body}"));
    if encoded.len() > budget {
        return Ok(use_abstract());
    }
    Ok(prepared(encoded, credentials, InputSource::FullTextExcerpt))
}

fn prepared(body: Vec<u8>, credentials: &Credentials, source: InputSource) -> Prepared {
    let sha256 = format!("{:x}", Sha256::digest(&body));
    Prepared {
        identity: InputIdentity {
            source,
            sha256,
            model: credentials.model.clone(),
        },
        body,
    }
}

fn json_text_bytes(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | b'\x08' | b'\x09' | b'\x0a' | b'\x0c' | b'\x0d' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

static METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^\s*(?:\d+(?:\.\d+)*[.\s]+)?(?:methods?|methodology|approach|materials and methods|model architecture)\b",
).expect("constant methods heading pattern")
});
static RESULTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^\s*(?:\d+(?:\.\d+)*[.\s]+)?(?:results?|experiments?|evaluation|findings|empirical analysis)\b",
).expect("constant results heading pattern")
});
static PARAGRAPH_BREAK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\r?\n[ \t]*\r?\n|\x0c").expect("constant paragraph boundary pattern")
});
static SENTENCE_BREAK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[.!?。！？][ \t\r\n]+").expect("constant sentence boundary pattern")
});

fn paragraphs(text: &str, share: usize) -> Vec<&str> {
    let mut segments = Vec::new();
    for block in PARAGRAPH_BREAK.split(text) {
        let mut start = 0;
        // A section header can occupy only one line of a PDF text block.
        let mut offset = 0;
        for line in block.split_inclusive('\n') {
            if offset > start && heading(line) {
                split_long(&block[start..offset], share, &mut segments);
                start = offset;
            }
            offset += line.len();
        }
        split_long(&block[start..], share, &mut segments);
    }
    segments
}

fn heading(line: &str) -> bool {
    line.trim().len() <= 160 && (METHOD.is_match(line) || RESULTS.is_match(line))
}

fn split_long<'a>(block: &'a str, share: usize, segments: &mut Vec<&'a str>) {
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    if json_text_bytes(block) <= share {
        segments.push(block);
        return;
    }
    let mut start = 0;
    for boundary in SENTENCE_BREAK.find_iter(block) {
        segments.push(block[start..boundary.end()].trim());
        start = boundary.end();
    }
    if start < block.len() {
        segments.push(block[start..].trim());
    }
}

fn nearby(segments: &[&str], pattern: &Regex, fallback: usize) -> usize {
    segments
        .iter()
        .position(|segment| pattern.is_match(segment.lines().next().unwrap_or_default()))
        .unwrap_or(fallback)
}

fn take_segments(
    segments: &[&str],
    selected: &mut [bool],
    start: usize,
    mut budget: usize,
) -> usize {
    for (&segment, chosen) in segments.iter().zip(selected).skip(start) {
        if *chosen {
            continue;
        }
        let size = json_text_bytes(segment).saturating_add(4); // JSON-escaped double newline.
        if size <= budget {
            *chosen = true;
            budget -= size;
        }
        if budget < 5 {
            break;
        }
    }
    budget
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::OutputMode;

    #[test]
    fn chooses_full_text_excerpts_and_abstract_within_the_serialized_budget() {
        let paper = PaperSnapshot {
            arxiv_id: "2401.00001".to_owned(),
            title: "A paper title".to_owned(),
            abstract_text: "A public abstract.\nIt includes \"JSON\" escapes.".to_owned(),
        };
        let credentials = Credentials::validate(
            "https://provider.example/v1",
            "synthetic-test-key",
            "test-model",
            OutputMode::JsonSchema,
            &["provider.example".to_owned()],
        )
        .unwrap();
        let abstract_only = prepare(&paper, None, &credentials).unwrap();
        let abstract_bytes = abstract_only.body.len();
        let full = prepare(&paper, Some("All usable body text."), &credentials).unwrap();
        assert_eq!(full.identity.source, InputSource::FullText);
        assert_ne!(full.identity.sha256, abstract_only.identity.sha256);
        assert_eq!(
            prepare_with_budget(
                &paper,
                Some("Longer body text."),
                &credentials,
                abstract_bytes
            )
            .unwrap()
            .identity
            .source,
            InputSource::OriginalAbstract
        );
        assert_eq!(
            prepare_with_budget(&paper, None, &credentials, abstract_bytes - 1).err(),
            Some(Code::InputBudgetExceeded)
        );

        for with_headings in [true, false] {
            let segments = (0..40)
                .map(|index| {
                    let heading = match (with_headings, index) {
                        (true, 20) => "3. Methodology\n",
                        (true, 30) => "6 EXPERIMENTS ON PUBLIC DATA\n",
                        _ => "",
                    };
                    format!(
                        "{heading}Paragraph {index:02}. {}",
                        "Evidence from this section. ".repeat(4)
                    )
                })
                .collect::<Vec<_>>();
            let long_text = segments.join("\n\n");
            let budget = abstract_bytes + 1000;
            let selected =
                prepare_with_budget(&paper, Some(&long_text), &credentials, budget).unwrap();
            assert_eq!(selected.identity.source, InputSource::FullTextExcerpt);
            assert!(selected.body.len() <= budget);
            let repeat =
                prepare_with_budget(&paper, Some(&long_text), &credentials, budget).unwrap();
            assert_eq!(selected.body, repeat.body);
            assert_eq!(selected.identity.sha256, repeat.identity.sha256);
            let request: serde_json::Value = serde_json::from_slice(&selected.body).unwrap();
            let data = request["messages"][1]["content"].as_str().unwrap();
            let markers = ["Paragraph 00.", "Paragraph 20.", "Paragraph 30."];
            let mut previous = data.find(&paper.abstract_text).unwrap();
            for marker in markers {
                assert_eq!(data.matches(marker).count(), 1);
                let position = data.find(marker).unwrap();
                assert!(position > previous);
                previous = position;
            }
        }
    }
}
