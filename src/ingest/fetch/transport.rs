use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderValue, RETRY_AFTER};
use reqwest::{Client, StatusCode, Url};
use tokio::time::Instant;

use crate::{AppError, Result};

use super::{Cancellation, PAGE_SIZE, RoundResult, Stop, Window, utc_time};

const ARXIV_ENDPOINT: &str = "https://export.arxiv.org/api/query";
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(120);
const FLOOR_INTERVAL_MS: u64 = 3_000;
const MAX_RETRY_SECONDS: u64 = 300;
const DEFAULT_RETRY_SECONDS: u64 = 30;
const BACKOFF_SECONDS: [u64; 3] = [5, 15, 45];

pub(super) struct Request<'a> {
    pub categories: &'a [String],
    pub window: Window,
    pub start: u64,
}

pub(super) struct Response {
    pub status: StatusCode,
    pub retry_after: Option<HeaderValue>,
    pub body: Vec<u8>,
}

pub(super) trait Transport {
    async fn send(&mut self, request: &Request<'_>) -> std::result::Result<Response, String>;
}

pub(super) struct HttpTransport {
    client: Client,
    endpoint: Url,
}

impl HttpTransport {
    pub fn new() -> Result<Self> {
        Self::with_endpoint(ARXIV_ENDPOINT, ATTEMPT_TIMEOUT, true)
    }

    // Production uses a constant HTTPS origin. Network tests run the same
    // reqwest configuration against a loopback listener.
    pub(super) fn with_endpoint(
        endpoint: &str,
        timeout: Duration,
        https_only: bool,
    ) -> Result<Self> {
        let endpoint = Url::parse(endpoint)
            .map_err(|_| AppError::internal("invalid arXiv endpoint constant"))?;
        let mut builder = Client::builder()
            .https_only(https_only)
            .pool_max_idle_per_host(1)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(concat!("Arxide/", env!("CARGO_PKG_VERSION")));
        if !https_only {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|err| {
            AppError::internal(format!("build arXiv HTTP client: {}", err.without_url()))
        })?;
        Ok(Self { client, endpoint })
    }

    fn request_url(&self, request: &Request<'_>) -> Url {
        let categories = request
            .categories
            .iter()
            .map(|code| format!("cat:{code}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let query = format!(
            "({categories}) AND lastUpdatedDate:[{} TO {}]",
            query_minute(request.window.from),
            query_minute(request.window.to),
        );
        let mut url = self.endpoint.clone();
        url.query_pairs_mut()
            .append_pair("search_query", &query)
            .append_pair("start", &request.start.to_string())
            .append_pair("max_results", &PAGE_SIZE.to_string())
            .append_pair("sortBy", "lastUpdatedDate")
            .append_pair("sortOrder", "descending");
        url
    }
}

fn query_minute(timestamp: i64) -> String {
    let time = utc_time(timestamp);
    format!(
        "{:04}{:02}{:02}{:02}{:02}",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute()
    )
}

impl Transport for HttpTransport {
    async fn send(&mut self, request: &Request<'_>) -> std::result::Result<Response, String> {
        let response = self
            .client
            .get(self.request_url(request))
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        let status = response.status();
        let retry_after = response.headers().get(RETRY_AFTER).cloned();
        let body = if status == StatusCode::OK {
            response
                .bytes()
                .await
                .map_err(|err| err.without_url().to_string())?
                .to_vec()
        } else {
            Vec::new()
        };
        Ok(Response {
            status,
            retry_after,
            body,
        })
    }
}

pub(super) struct Requester<T> {
    transport: T,
    interval: Duration,
    last_start: Instant,
}

impl<T: Transport> Requester<T> {
    pub fn new(transport: T, min_interval_ms: u64, lock_acquired_at: Instant) -> Self {
        Self {
            transport,
            interval: Duration::from_millis(min_interval_ms.max(FLOOR_INTERVAL_MS)),
            last_start: lock_acquired_at,
        }
    }

    pub async fn page(
        &mut self,
        request: &Request<'_>,
        cancel: &Cancellation,
        now: impl Fn() -> SystemTime,
    ) -> RoundResult<Vec<u8>> {
        for attempt in 0..=BACKOFF_SECONDS.len() {
            let throttle = self.interval.saturating_sub(self.last_start.elapsed());
            cancel.wait(throttle).await?;
            self.last_start = Instant::now();
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Stop::Cancelled),
                response = self.transport.send(request) => response,
            };
            let backoff = BACKOFF_SECONDS.get(attempt).copied();
            let (delay, retry_after, detail) = match response {
                Ok(response) if response.status == StatusCode::OK => return Ok(response.body),
                Ok(response) if response.status == StatusCode::TOO_MANY_REQUESTS => {
                    let delay = retry_after_seconds(response.retry_after.as_ref(), now());
                    if delay > MAX_RETRY_SECONDS {
                        return Err(Stop::page_failure(
                            "retry_after_too_long",
                            request,
                            Some(delay),
                            "arXiv requested a wait longer than 300 seconds",
                        ));
                    }
                    (
                        backoff.map(|_| delay),
                        Some(delay),
                        "arXiv returned HTTP 429".to_owned(),
                    )
                }
                Ok(response) => {
                    let delay = backoff.filter(|_| response.status.is_server_error());
                    (
                        delay,
                        None,
                        format!("arXiv returned HTTP {}", response.status.as_u16()),
                    )
                }
                Err(detail) => (backoff, None, detail),
            };
            let Some(delay) = delay else {
                return Err(Stop::page_failure(
                    "arxiv_request_failed",
                    request,
                    retry_after,
                    detail,
                ));
            };
            tracing::warn!(
                attempt = attempt + 1,
                delay_seconds = delay,
                page_start = request.start,
                "retrying arXiv request"
            );
            cancel.wait(Duration::from_secs(delay)).await?;
        }
        unreachable!("last arXiv attempt has no retry budget")
    }
}

fn retry_after_seconds(value: Option<&HeaderValue>, now: SystemTime) -> u64 {
    let Some(value) = value.and_then(|value| value.to_str().ok()).map(str::trim) else {
        return DEFAULT_RETRY_SECONDS;
    };
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().unwrap_or(u64::MAX);
    }
    match httpdate::parse_http_date(value) {
        Ok(date) => date.duration_since(now).map_or(0, |wait| {
            wait.as_secs()
                .saturating_add(u64::from(wait.subsec_nanos() != 0))
        }),
        Err(_) => DEFAULT_RETRY_SECONDS,
    }
}
