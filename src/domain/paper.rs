//! Canonical arXiv identifiers shared by import, fetch and index maintenance.

/// Whether `value` is a canonical arXiv identifier without a version suffix.
///
/// Modern identifiers are `YYMM.NNNN` or `YYMM.NNNNN`, historical ones are
/// `archive[.subject]/YYMMNNN`.
pub fn is_canonical_arxiv_id(value: &str) -> bool {
    if let Some((prefix, digits)) = value.split_once('/') {
        if digits.len() != 7 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        let mut parts = prefix.split('.');
        let Some(archive) = parts.next() else {
            return false;
        };
        let subject = parts.next();
        if parts.next().is_some() {
            return false;
        }
        if !is_identifier_part(archive) {
            return false;
        }
        match subject {
            Some(subject) => is_identifier_part(subject),
            None => true,
        }
    } else {
        let Some((year_month, number)) = value.split_once('.') else {
            return false;
        };
        year_month.len() == 4
            && year_month.bytes().all(|byte| byte.is_ascii_digit())
            && (number.len() == 4 || number.len() == 5)
            && number.bytes().all(|byte| byte.is_ascii_digit())
    }
}

fn is_identifier_part(value: &str) -> bool {
    let mut bytes = value.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}
