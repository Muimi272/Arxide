//! LLM provider adapters, prompts, structure validation and result storage.

pub(crate) mod input;
pub(crate) mod pdf;
pub(crate) mod provider;
pub(crate) mod schema;
pub(crate) mod service;
pub(crate) mod settings;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OutputMode {
    #[default]
    JsonSchema,
    JsonPrompt,
}

impl OutputMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::JsonSchema => "json_schema",
            Self::JsonPrompt => "json_prompt",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "json_schema" => Some(Self::JsonSchema),
            "json_prompt" => Some(Self::JsonPrompt),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputSource {
    FullText,
    FullTextExcerpt,
    OriginalAbstract,
}

impl InputSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::FullText => "full_text",
            Self::FullTextExcerpt => "full_text_excerpt",
            Self::OriginalAbstract => "original_abstract",
        }
    }
}
