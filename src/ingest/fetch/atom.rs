use std::collections::BTreeSet;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use quick_xml::{XmlVersion, escape::resolve_predefined_entity};
use reqwest::Url;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::domain::{CategoryInput, PaperInput, paper::is_canonical_arxiv_id};

use super::valid_category;

const ATOM: &str = "http://www.w3.org/2005/Atom";
const ARXIV: &str = "http://arxiv.org/schemas/atom";
const OPENSEARCH: &str = "http://a9.com/-/spec/opensearch/1.1/";

#[derive(Debug)]
pub(super) struct Fault {
    pub code: &'static str,
    pub detail: String,
}

impl Fault {
    fn xml(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_atom_xml",
            detail: message.into(),
        }
    }

    pub fn pagination(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_pagination",
            detail: message.into(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Page {
    pub total: u64,
    pub start: u64,
    pub items_per_page: u64,
    pub papers: Vec<PaperInput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    Feed,
    Entry,
    Author,
    Id,
    Title,
    Summary,
    Published,
    Updated,
    Name,
    Category,
    PrimaryCategory,
    TotalResults,
    StartIndex,
    ItemsPerPage,
    Other,
}

impl Element {
    fn stores_text(self) -> bool {
        matches!(
            self,
            Self::Id
                | Self::Title
                | Self::Summary
                | Self::Published
                | Self::Updated
                | Self::Name
                | Self::TotalResults
                | Self::StartIndex
                | Self::ItemsPerPage
        )
    }
}

#[derive(Default)]
struct Text {
    value: String,
    has_nested_element: bool,
}

struct Frame {
    element: Element,
    text: Text,
    term: Option<String>,
}

#[derive(Default)]
struct RawEntry {
    id: Vec<Text>,
    title: Vec<Text>,
    summary: Vec<Text>,
    published: Vec<Text>,
    updated: Vec<Text>,
    authors: Vec<Vec<Text>>,
    categories: Vec<Option<String>>,
    primary_categories: Vec<Option<String>>,
}

#[derive(Default)]
struct Document {
    entries: Vec<RawEntry>,
    entry: RawEntry,
    author: Vec<Text>,
    stack: Vec<Frame>,
    total_results: Vec<Text>,
    start_index: Vec<Text>,
    items_per_page: Vec<Text>,
    saw_root: bool,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Page, Fault> {
    let input = std::str::from_utf8(bytes).map_err(|_| Fault::xml("Atom feed is not UTF-8"))?;
    if !input.chars().all(valid_xml_character) {
        return Err(Fault::xml("Atom feed contains a disallowed XML character"));
    }
    let mut reader = NsReader::from_str(input);
    reader.config_mut().enable_all_checks(true);
    let mut document = Document::default();
    let mut version = XmlVersion::Implicit1_0;
    let mut saw_event = false;
    let mut saw_doctype = false;
    loop {
        let event = reader.read_event().map_err(|_| {
            Fault::xml(format!(
                "invalid Atom XML near byte {}",
                reader.error_position()
            ))
        })?;
        match event {
            Event::Start(start) => document.open(&reader, start, version)?,
            Event::Empty(start) => {
                document.open(&reader, start, version)?;
                document.close()?;
            }
            Event::End(_) => document.close()?,
            Event::Text(text) => {
                let value = text.xml_content(version);
                if value.contains("]]>") {
                    return Err(Fault::xml("unexpected CDATA delimiter in Atom text"));
                }
                if document.stack.is_empty() {
                    if !value
                        .chars()
                        .all(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n'))
                    {
                        return Err(Fault::xml("unexpected character data outside Atom feed"));
                    }
                } else {
                    document.push_text(&value);
                }
            }
            Event::CData(text) if !document.stack.is_empty() => {
                document.push_text(&text.xml_content(version));
            }
            Event::GeneralRef(reference) if !document.stack.is_empty() => {
                let character = reference
                    .resolve_char_ref()
                    .map_err(|_| Fault::xml("invalid XML character reference"))?;
                if let Some(character) = character {
                    if !valid_xml_character(character) {
                        return Err(Fault::xml("disallowed XML character reference"));
                    }
                    document.push_text(character.encode_utf8(&mut [0; 4]));
                } else {
                    let entity = reference.xml_content(version);
                    let decoded = resolve_predefined_entity(&entity)
                        .ok_or_else(|| Fault::xml("unsupported XML entity"))?;
                    document.push_text(decoded);
                }
            }
            Event::Decl(declaration) if !saw_event => {
                version = declaration
                    .xml_version()
                    .map_err(|_| Fault::xml("invalid XML declaration"))?;
            }
            Event::DocType(_) if !document.saw_root && !saw_doctype => saw_doctype = true,
            Event::Comment(_) | Event::PI(_) => {}
            Event::Eof => break,
            _ => return Err(Fault::xml("unexpected XML event in Atom document")),
        }
        saw_event = true;
    }
    document.finish()
}

fn valid_xml_character(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

impl Document {
    fn open(
        &mut self,
        reader: &NsReader<&[u8]>,
        start: BytesStart<'_>,
        version: XmlVersion,
    ) -> Result<(), Fault> {
        let (namespace, local_name) = reader.resolver().resolve_element(start.name());
        let namespace = match namespace {
            ResolveResult::Bound(namespace) => namespace.into_inner(),
            ResolveResult::Unbound => "",
            ResolveResult::Unknown(_) => {
                return Err(Fault::xml("undeclared Atom element namespace"));
            }
        };
        let parent = self.stack.last().map(|frame| frame.element);
        let element = match (parent, namespace, local_name.as_ref()) {
            (None, ATOM, "feed") if !self.saw_root => {
                self.saw_root = true;
                Element::Feed
            }
            (None, _, _) => return Err(Fault::xml("expected a single Atom feed root")),
            (Some(Element::Feed), ATOM, "entry") => Element::Entry,
            (Some(Element::Feed), OPENSEARCH, "totalResults") => Element::TotalResults,
            (Some(Element::Feed), OPENSEARCH, "startIndex") => Element::StartIndex,
            (Some(Element::Feed), OPENSEARCH, "itemsPerPage") => Element::ItemsPerPage,
            (Some(Element::Entry), ATOM, "author") => Element::Author,
            (Some(Element::Author), ATOM, "name") => Element::Name,
            (Some(Element::Entry), ATOM, "id") => Element::Id,
            (Some(Element::Entry), ATOM, "title") => Element::Title,
            (Some(Element::Entry), ATOM, "summary") => Element::Summary,
            (Some(Element::Entry), ATOM, "published") => Element::Published,
            (Some(Element::Entry), ATOM, "updated") => Element::Updated,
            (Some(Element::Entry), ATOM, "category") => Element::Category,
            (Some(Element::Entry), ARXIV, "primary_category") => Element::PrimaryCategory,
            _ => Element::Other,
        };
        if let Some(text) = self.current_text() {
            text.has_nested_element = true;
        }
        let mut term = None;
        for attribute in start.attributes() {
            let attribute = attribute.map_err(|_| Fault::xml("invalid XML attribute syntax"))?;
            let (namespace, _) = reader.resolver().resolve_attribute(attribute.key);
            if matches!(namespace, ResolveResult::Unknown(_)) {
                return Err(Fault::xml("undeclared Atom attribute namespace"));
            }
            let value = attribute
                .normalized_value(version)
                .map_err(|_| Fault::xml("invalid XML attribute value"))?;
            if !value.chars().all(valid_xml_character) {
                return Err(Fault::xml("disallowed XML attribute character"));
            }
            if attribute.key.as_ref() == "term"
                && matches!(element, Element::Category | Element::PrimaryCategory)
            {
                term = Some(value.into_owned());
            }
        }
        self.stack.push(Frame {
            element,
            text: Text::default(),
            term,
        });
        Ok(())
    }

    fn close(&mut self) -> Result<(), Fault> {
        let Frame {
            element,
            text,
            term,
        } = self
            .stack
            .pop()
            .ok_or_else(|| Fault::xml("unexpected end tag"))?;
        match element {
            Element::Entry => self.entries.push(std::mem::take(&mut self.entry)),
            Element::Author => self.entry.authors.push(std::mem::take(&mut self.author)),
            Element::Id => self.entry.id.push(text),
            Element::Title => self.entry.title.push(text),
            Element::Summary => self.entry.summary.push(text),
            Element::Published => self.entry.published.push(text),
            Element::Updated => self.entry.updated.push(text),
            Element::Name => self.author.push(text),
            Element::Category => self.entry.categories.push(term),
            Element::PrimaryCategory => self.entry.primary_categories.push(term),
            Element::TotalResults => self.total_results.push(text),
            Element::StartIndex => self.start_index.push(text),
            Element::ItemsPerPage => self.items_per_page.push(text),
            Element::Feed | Element::Other => {}
        }
        Ok(())
    }

    fn current_text(&mut self) -> Option<&mut Text> {
        self.stack
            .iter_mut()
            .rev()
            .find(|frame| frame.element.stores_text())
            .map(|frame| &mut frame.text)
    }

    fn push_text(&mut self, text: &str) {
        if let Some(field) = self.current_text() {
            field.value.push_str(text);
        }
    }

    fn finish(self) -> Result<Page, Fault> {
        if !self.saw_root || !self.stack.is_empty() {
            return Err(Fault::xml("missing or truncated Atom feed"));
        }
        let papers = self
            .entries
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                entry.validate().map_err(|field| Fault {
                    code: "invalid_atom_entry",
                    detail: format!("invalid Atom entry {} field {field}", index + 1),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Page {
            total: open_search_number(&self.total_results, "totalResults")?,
            start: open_search_number(&self.start_index, "startIndex")?,
            items_per_page: open_search_number(&self.items_per_page, "itemsPerPage")?,
            papers,
        })
    }
}

fn open_search_number(field: &[Text], name: &str) -> Result<u64, Fault> {
    single(field, false)
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(|| Fault::pagination(format!("invalid OpenSearch {name}")))
}

fn single(fields: &[Text], allow_nested: bool) -> Option<&str> {
    match fields {
        [field] if allow_nested || !field.has_nested_element => Some(&field.value),
        _ => None,
    }
}

fn folded_text(fields: &[Text], allow_nested: bool) -> Option<String> {
    let text = single(fields, allow_nested)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

impl RawEntry {
    fn validate(self) -> Result<PaperInput, &'static str> {
        let (arxiv_id, version) = single(&self.id, false).and_then(parse_id).ok_or("id")?;
        let title = folded_text(&self.title, true).ok_or("title")?;
        let abstract_text = folded_text(&self.summary, true).ok_or("summary")?;
        let submitted_at = single(&self.published, false)
            .and_then(|value| OffsetDateTime::parse(value.trim(), &Rfc3339).ok())
            .ok_or("published")?;
        let updated_at = single(&self.updated, false)
            .and_then(|value| OffsetDateTime::parse(value.trim(), &Rfc3339).ok())
            .ok_or("updated")?;
        if updated_at < submitted_at {
            return Err("updated");
        }
        let authors = self
            .authors
            .iter()
            .map(|name| folded_text(name, false).ok_or("author.name"))
            .collect::<Result<Vec<_>, _>>()?;
        let categories: BTreeSet<String> = self
            .categories
            .into_iter()
            .map(|term| {
                term.filter(|code| valid_category(code))
                    .ok_or("category.term")
            })
            .collect::<Result<_, _>>()?;
        let primary = match self.primary_categories.as_slice() {
            [] => categories.first(),
            [Some(category)] if valid_category(category) && categories.contains(category) => {
                Some(category)
            }
            _ => return Err("primary_category.term"),
        };
        let categories = categories
            .iter()
            .map(|code| CategoryInput {
                code: code.clone(),
                name: None,
                is_primary: Some(code) == primary,
            })
            .collect();
        Ok(PaperInput {
            abs_url: format!("https://arxiv.org/abs/{arxiv_id}v{version}"),
            pdf_url: format!("https://arxiv.org/pdf/{arxiv_id}v{version}"),
            arxiv_id: arxiv_id.to_owned(),
            version,
            title,
            abstract_text,
            submitted_at: submitted_at.unix_timestamp(),
            updated_at: updated_at.unix_timestamp(),
            authors,
            categories,
        })
    }
}

fn parse_id(value: &str) -> Option<(&str, i64)> {
    let value = value.trim();
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
    {
        return None;
    }
    let (_, authority_and_path) = value.split_once("://")?;
    let (authority, path) = authority_and_path.split_once('/')?;
    let raw_id = path.strip_prefix("abs/")?;
    let url = Url::parse(value).ok()?;
    if authority.contains('@')
        || !matches!(url.scheme(), "http" | "https")
        || !matches!(url.host_str(), Some("arxiv.org" | "export.arxiv.org"))
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path().strip_prefix('/')? != path
    {
        return None;
    }
    if is_canonical_arxiv_id(raw_id) {
        return Some((raw_id, 1));
    }
    let (canonical_id, version) = raw_id.rsplit_once('v')?;
    if !is_canonical_arxiv_id(canonical_id) || !version.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let version = version.parse::<i64>().ok()?;
    (version > 0).then_some((canonical_id, version))
}
