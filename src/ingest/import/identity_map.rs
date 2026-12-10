//! Identity map of legacy accounts.
//!
//! The map is a UTF-8 JSONL file; every line is a JSON object with the
//! non-empty strings `legacy_username`, `issuer` and `subject`. It is provided
//! by the deployment administrator and must match the identity the trusted
//! front-end authentication uses. Omitting the file is the same as an empty
//! map.

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

use crate::error::{AppError, Result};

#[derive(Debug, Deserialize)]
struct RawMapping {
    legacy_username: String,
    issuer: String,
    subject: String,
}

/// One `legacy_username` to `(issuer, subject)` binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityMapping {
    /// Account name as stored in the legacy tables.
    pub legacy_username: String,
    /// External identity issuer.
    pub issuer: String,
    /// External identity subject.
    pub subject: String,
}

/// A validated identity map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityMap {
    mappings: Vec<IdentityMapping>,
}

impl IdentityMap {
    /// An empty map: only papers and public metadata are imported.
    pub fn empty() -> Self {
        Self {
            mappings: Vec::new(),
        }
    }

    /// Read and validate the map in `path`.
    ///
    /// Empty fields, a repeated legacy account and a repeated target identity
    /// are validation errors, so the import refuses to write anything.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.is_file() {
            return Err(AppError::validation(format!(
                "identity map file does not exist: {}",
                path.display()
            )));
        }
        let bytes = std::fs::read(path)
            .map_err(|err| AppError::io(format!("read identity map {}", path.display()), err))?;
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            return Err(AppError::validation(
                "identity map must not start with a byte order mark",
            ));
        }
        let text = std::str::from_utf8(&bytes).map_err(|err| {
            AppError::validation(format!("identity map is not valid UTF-8: {err}"))
        })?;

        let body = text.strip_suffix('\n').unwrap_or(text);
        let mut mappings: Vec<IdentityMapping> = Vec::new();
        let mut usernames = HashSet::new();
        let mut identities = HashSet::new();
        if !body.is_empty() {
            for (index, raw_line) in body.split('\n').enumerate() {
                let line_number = index + 1;
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if line.is_empty() {
                    return Err(AppError::validation(format!(
                        "identity map line {line_number} is empty"
                    )));
                }
                let raw: RawMapping = serde_json::from_str(line).map_err(|err| {
                    AppError::validation(format!(
                        "identity map line {line_number} is invalid: {err}"
                    ))
                })?;
                for (field, value) in [
                    ("legacy_username", &raw.legacy_username),
                    ("issuer", &raw.issuer),
                    ("subject", &raw.subject),
                ] {
                    if value.is_empty() || value.trim() != value {
                        return Err(AppError::validation(format!(
                            "identity map line {line_number}: {field} must be a non-empty string without surrounding whitespace"
                        )));
                    }
                }
                if !usernames.insert(raw.legacy_username.clone()) {
                    return Err(AppError::validation(format!(
                        "identity map line {line_number}: legacy_username `{}` appears more than once",
                        raw.legacy_username
                    )));
                }
                if !identities.insert((raw.issuer.clone(), raw.subject.clone())) {
                    return Err(AppError::validation(format!(
                        "identity map line {line_number}: identity ({}, {}) appears more than once",
                        raw.issuer, raw.subject
                    )));
                }
                mappings.push(IdentityMapping {
                    legacy_username: raw.legacy_username,
                    issuer: raw.issuer,
                    subject: raw.subject,
                });
            }
        }

        Ok(Self { mappings })
    }

    /// All mappings in file order.
    pub fn mappings(&self) -> &[IdentityMapping] {
        &self.mappings
    }

    /// Mapping of one legacy account.
    pub fn get(&self, legacy_username: &str) -> Option<&IdentityMapping> {
        self.mappings
            .iter()
            .find(|mapping| mapping.legacy_username == legacy_username)
    }
}
