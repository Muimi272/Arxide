//! Bounded arXiv PDF retrieval, page validation, and text extraction.

use std::cell::Cell;
use std::fmt::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Once};
use std::time::Duration;

use reqwest::{Client, Url};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::domain::paper::is_canonical_arxiv_id;
use crate::worker::PaperSnapshot;

use super::provider::NetworkFuture;

const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);
const DOWNLOAD_INTERVAL: Duration = Duration::from_secs(3);
const PROCESSING_LIMIT: Duration = Duration::from_secs(5);
const MAX_BYTES: usize = 25 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGES: usize = 40;

pub(crate) trait PaperText: Send + Sync {
    fn body<'a>(
        &'a self,
        paper: &'a PaperSnapshot,
        version: i64,
        deadline: Instant,
    ) -> NetworkFuture<'a, Option<String>>;
}

pub(crate) struct ArxivPdf {
    next_download: Mutex<Instant>,
    processing: Arc<Semaphore>,
}

impl Default for ArxivPdf {
    fn default() -> Self {
        Self {
            next_download: Mutex::new(Instant::now()),
            processing: Arc::new(Semaphore::new(2)),
        }
    }
}

impl PaperText for ArxivPdf {
    fn body<'a>(
        &'a self,
        paper: &'a PaperSnapshot,
        version: i64,
        deadline: Instant,
    ) -> NetworkFuture<'a, Option<String>> {
        Box::pin(async move {
            let bytes = self.load(&paper.arxiv_id, version, deadline).await?;
            self.process(deadline, move || extract(&bytes)).await.ok()
        })
    }
}

impl ArxivPdf {
    pub(crate) async fn load(
        &self,
        arxiv_id: &str,
        version: i64,
        deadline: Instant,
    ) -> Option<Vec<u8>> {
        let url = paper_url(arxiv_id, version)?;
        let deadline = deadline.min(Instant::now() + DOWNLOAD_LIMIT);
        timeout_at(deadline, self.download(url)).await.ok()?
    }

    pub(crate) async fn validate_pages(&self, bytes: Vec<u8>) -> Result<Vec<u8>, &'static str> {
        self.process(Instant::now() + PROCESSING_LIMIT, move || {
            load_document(&bytes)?;
            Ok(bytes)
        })
        .await
        .map_err(|error| match error {
            PdfError::PageLimit => "pdf_page_limit",
            PdfError::Timeout => "pdf_validation_timeout",
            _ => "pdf_invalid_document",
        })
    }

    async fn process<T: Send + 'static>(
        &self,
        deadline: Instant,
        operation: impl FnOnce() -> Result<T, PdfError> + Send + 'static,
    ) -> Result<T, PdfError> {
        let deadline = deadline.min(Instant::now() + PROCESSING_LIMIT);
        let permit = timeout_at(deadline, self.processing.clone().acquire_owned())
            .await
            .map_err(|_| PdfError::Timeout)?
            .map_err(|_| PdfError::InvalidDocument)?;
        if Instant::now() >= deadline {
            return Err(PdfError::Timeout);
        }
        let mut processing = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            guarded(operation)
        });
        match timeout_at(deadline, &mut processing).await {
            Ok(result) => result.map_err(|_| PdfError::InvalidDocument)?,
            Err(_) => {
                // Running work retains its slot until it exits.
                processing.abort();
                Err(PdfError::Timeout)
            }
        }
    }

    async fn download(&self, mut url: Url) -> Option<Vec<u8>> {
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .ok()?;
        for hops in 0..=2 {
            {
                let mut next = self.next_download.lock().await;
                sleep_until(*next).await;
                *next = Instant::now() + DOWNLOAD_INTERVAL;
            }
            let mut response = client.get(url.clone()).send().await.ok()?;
            if response.status().is_redirection() {
                if hops == 2 {
                    return None;
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)?
                    .to_str()
                    .ok()?;
                url = redirect(&url, location)?;
                continue;
            }
            if !response.status().is_success()
                || response
                    .content_length()
                    .is_some_and(|len| len > MAX_BYTES as u64)
            {
                return None;
            }
            let mut pdf = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if chunk.len() > MAX_BYTES - pdf.len() {
                    return None;
                }
                pdf.extend_from_slice(&chunk);
            }
            return Some(pdf);
        }
        None
    }
}

fn paper_url(id: &str, version: i64) -> Option<Url> {
    if !is_canonical_arxiv_id(id) || version <= 0 {
        return None;
    }
    Url::parse(&format!("https://arxiv.org/pdf/{id}v{version}")).ok()
}

fn redirect(current: &Url, location: &str) -> Option<Url> {
    let url = current.join(location).ok()?;
    (url.scheme() == "https"
        && url.host_str() == current.host_str()
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

#[derive(Debug, PartialEq, Eq)]
enum PdfError {
    InvalidDocument,
    PageLimit,
    NoText,
    Panic,
    Timeout,
}

thread_local! { static EXTRACTING: Cell<bool> = const { Cell::new(false) }; }
static PANIC_HOOK: Once = Once::new();

fn guarded<T>(operation: impl FnOnce() -> Result<T, PdfError>) -> Result<T, PdfError> {
    PANIC_HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !EXTRACTING.with(Cell::get) {
                previous(info);
            }
        }));
    });
    let result = EXTRACTING.with(|flag| {
        let previous = flag.replace(true);
        let result = panic::catch_unwind(AssertUnwindSafe(operation));
        flag.set(previous);
        result
    });
    result.unwrap_or(Err(PdfError::Panic))
}

fn load_document(bytes: &[u8]) -> Result<pdf_extract::Document, PdfError> {
    let document = pdf_extract::Document::load_mem(bytes).map_err(|_| PdfError::InvalidDocument)?;
    match document.page_iter().take(MAX_PAGES + 1).count() {
        0 => Err(PdfError::InvalidDocument),
        1..=MAX_PAGES => Ok(document),
        _ => Err(PdfError::PageLimit),
    }
}

fn extract(bytes: &[u8]) -> Result<String, PdfError> {
    let document = load_document(bytes)?;
    let mut text = BoundedText(String::new());
    {
        let mut output = pdf_extract::PlainTextOutput::new(&mut text);
        pdf_extract::output_doc(&document, &mut output).map_err(|_| PdfError::InvalidDocument)?;
    }
    if text.0.chars().any(char::is_alphabetic) {
        Ok(text.0)
    } else {
        Err(PdfError::NoText)
    }
}

struct BoundedText(String);

impl pdf_extract::ConvertToFmt for &mut BoundedText {
    type Writer = Self;

    fn convert(self) -> Self::Writer {
        self
    }
}

impl Write for BoundedText {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if value.len() > MAX_TEXT_BYTES - self.0.len() {
            return Err(fmt::Error);
        }
        self.0.push_str(value);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) use self::tests::test_pdf;

#[cfg(test)]
mod tests {
    use pdf_extract::{Document, Object, Stream, dictionary};

    use super::*;

    pub(crate) fn test_pdf(pages: usize) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let root_pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let content = document.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf 72 700 Td (Public PDF text) Tj ET".to_vec(),
        ));
        let children = (0..pages)
            .map(|_| {
                Object::Reference(document.add_object(dictionary! {
                    "Type" => "Page", "Parent" => root_pages, "Contents" => content,
                    "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                }))
            })
            .collect::<Vec<_>>();
        document.objects.insert(
            root_pages,
            dictionary! {"Type" => "Pages", "Count" => pages as i64, "Kids" => children}.into(),
        );
        let catalog = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => root_pages});
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn extracts_public_pdf_text_and_handles_limits_and_panics() {
        assert!(
            guarded(|| extract(&test_pdf(1)))
                .unwrap()
                .contains("Public PDF text")
        );
        assert_eq!(
            guarded(|| extract(&test_pdf(MAX_PAGES + 1))),
            Err(PdfError::PageLimit)
        );
        assert_eq!(
            guarded(|| extract(b"not a PDF")),
            Err(PdfError::InvalidDocument)
        );
        assert_eq!(
            guarded(|| -> Result<(), _> { panic!("synthetic PDF parser panic") }),
            Err(PdfError::Panic)
        );
        let url = paper_url("2401.00001", 2).unwrap();
        assert_eq!(url.as_str(), "https://arxiv.org/pdf/2401.00001v2");
        assert!(redirect(&url, "/pdf/2401.00001v2").is_some());
        assert!(redirect(&url, "https://example.test/pdf/2401.00001v2").is_none());
        assert!(paper_url("2401.00001v1", 2).is_none());
    }
}
