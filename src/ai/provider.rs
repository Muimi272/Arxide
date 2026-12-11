//! OpenAI-compatible requests with a bounded response and a pinned DNS result.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use ipnet::IpNet;
use reqwest::{
    Url,
    header::{self, HeaderValue},
};
use serde_json::{Value, json};

use crate::worker::{Code, Effect, Failure};

use super::{
    OutputMode,
    schema::{self, Summary},
};

pub(crate) const MAX_REQUEST_BYTES: usize = 48 * 1024;
pub(crate) const MAX_URL_BYTES: usize = 2048;
pub(crate) const MAX_KEY_BYTES: usize = 1024;
pub(crate) const MAX_MODEL_BYTES: usize = 128;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_TOKENS: u32 = 2048;

pub(crate) struct Credentials {
    raw_url: String,
    pub base_url: Url,
    key: String,
    pub model: String,
    pub output_mode: OutputMode,
}

impl Credentials {
    pub fn validate(
        raw_url: &str,
        key: &str,
        model: &str,
        output_mode: OutputMode,
        allowed: &[String],
    ) -> Result<Self, Code> {
        validate_key(key)?;
        let base_url = validate_url(raw_url, allowed)?;
        if model.is_empty()
            || model.len() > MAX_MODEL_BYTES
            || !model.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(Code::InvalidModel);
        }
        let credentials = Self {
            raw_url: raw_url.to_owned(),
            base_url,
            key: key.to_owned(),
            model: model.to_owned(),
            output_mode,
        };
        if credentials.echoes(&credentials.model) {
            return Err(Code::InvalidOutputCredentialEcho);
        }
        Ok(credentials)
    }

    pub fn host(&self) -> &str {
        self.base_url.host_str().expect("validated DNS host")
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn echoes(&self, text: &str) -> bool {
        if text.contains(&self.key)
            || text.contains(&self.raw_url)
            || text.contains(self.base_url.as_str())
        {
            return true;
        }
        text.to_ascii_lowercase().contains(self.host())
    }

    fn auth(&self) -> HeaderValue {
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {}", self.key)).expect("validated API key");
        auth.set_sensitive(true);
        auth
    }

    fn endpoint(&self) -> Url {
        let mut url = self.base_url.clone();
        let path = format!("{}/chat/completions", url.path().trim_end_matches('/'));
        url.set_path(&path);
        url
    }
}

pub(crate) fn validate_key(key: &str) -> Result<(), Code> {
    if key.trim().is_empty() {
        return Err(Code::LlmSkippedNoKey);
    }
    if key.len() > MAX_KEY_BYTES || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Code::InvalidApiKey);
    }
    Ok(())
}

fn validate_url(raw: &str, allowed: &[String]) -> Result<Url, Code> {
    if raw.len() > MAX_URL_BYTES
        || raw.is_empty()
        || raw
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b' ' || byte == b'\\')
    {
        return Err(Code::InvalidBaseUrl);
    }
    let (_, rest) = raw.split_once("://").ok_or(Code::InvalidBaseUrl)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let url = Url::parse(raw).map_err(|_| Code::InvalidBaseUrl)?;
    let host = url.domain().ok_or(Code::InvalidBaseUrl)?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || authority.is_empty()
        || authority.contains('@')
        || url.query().is_some()
        || url.fragment().is_some()
        || !allowed.iter().any(|allowed| allowed == host)
    {
        return Err(Code::InvalidBaseUrl);
    }
    Ok(url)
}

static NON_PUBLIC: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
    [
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.0.2.0/24",
        "192.88.99.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "198.51.100.0/24",
        "203.0.113.0/24",
        "224.0.0.0/3",
        "2001::/23",
        "2001:db8::/32",
        "2002::/16",
        "3fff::/20",
    ]
    .into_iter()
    .map(|range| range.parse().expect("reserved IP range"))
    .collect()
});

fn public_ip(ip: IpAddr) -> bool {
    if let IpAddr::V6(v6) = ip
        && v6.segments()[0] & 0xe000 != 0x2000
    {
        return false;
    }
    !NON_PUBLIC.iter().any(|network| network.contains(&ip))
}

pub(crate) async fn resolve(
    transport: &dyn ProviderTransport,
    credentials: &Credentials,
) -> Result<Vec<SocketAddr>, Failure> {
    let addresses = transport.lookup(credentials.host()).await?;
    if addresses.is_empty() {
        return Err(retry_unavailable());
    }
    if addresses.len() > 64
        || addresses
            .iter()
            .any(|address| address.port() != 443 || !public_ip(address.ip()))
    {
        return Err(Failure::permanent(Code::InvalidBaseUrl));
    }
    Ok(addresses)
}

pub(crate) fn encode_request(credentials: &Credentials, paper_data: &str) -> Vec<u8> {
    let mut request = json!({
        "model": credentials.model,
        "temperature": 0,
        "max_tokens": MAX_OUTPUT_TOKENS,
        "messages": [
            {"role": "system", "content": schema::system_prompt()},
            {"role": "user", "content": paper_data},
        ],
    });
    if credentials.output_mode == OutputMode::JsonSchema {
        let (name, schema) = schema::schema();
        request["response_format"] = json!({"type":"json_schema", "json_schema": {
            "name": name, "strict": true, "schema": schema,
        }});
    }
    serde_json::to_vec(&request)
        .expect("JSON request composed of strings, integers and a valid Schema")
}

pub(crate) struct Request {
    pub url: Url,
    pub addresses: Vec<SocketAddr>,
    pub auth: HeaderValue,
    pub body: Vec<u8>,
}

impl Request {
    pub fn new(credentials: &Credentials, addresses: Vec<SocketAddr>, body: Vec<u8>) -> Self {
        Self {
            url: credentials.endpoint(),
            addresses,
            auth: credentials.auth(),
            body,
        }
    }
}

pub(crate) struct Reply {
    pub status: u16,
    pub retry_after: Option<u64>,
    pub body: Vec<u8>,
}

pub(crate) type NetworkFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) trait ProviderTransport: Send + Sync {
    fn lookup<'a>(&'a self, host: &'a str) -> NetworkFuture<'a, Result<Vec<SocketAddr>, Failure>>;
    fn send(
        &self,
        request: Request,
        timeout: Duration,
    ) -> NetworkFuture<'_, Result<Reply, Failure>>;
}

pub(crate) struct HttpProvider;

impl ProviderTransport for HttpProvider {
    fn lookup<'a>(&'a self, host: &'a str) -> NetworkFuture<'a, Result<Vec<SocketAddr>, Failure>> {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host, 443))
                .await
                .map_err(|_| retry_unavailable())?;
            Ok(addresses.take(65).collect())
        })
    }

    fn send(
        &self,
        request: Request,
        timeout: Duration,
    ) -> NetworkFuture<'_, Result<Reply, Failure>> {
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .no_proxy()
                .https_only(true)
                .resolve_to_addrs(
                    request.url.domain().expect("validated provider host"),
                    &request.addresses,
                )
                .timeout(timeout)
                .build()
                .map_err(|_| retry_unavailable())?;
            let mut response = client
                .post(request.url)
                .header(header::AUTHORIZATION, request.auth)
                .header(header::CONTENT_TYPE, "application/json")
                .body(request.body)
                .send()
                .await
                .map_err(transport_failure)?;
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(retry_delay);
            let mut body = Vec::new();
            if (200..300).contains(&status) {
                if response
                    .content_length()
                    .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
                {
                    return Err(Failure::permanent(Code::InvalidOutputLength));
                }
                while let Some(chunk) = response.chunk().await.map_err(transport_failure)? {
                    if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                        return Err(Failure::permanent(Code::InvalidOutputLength));
                    }
                    body.extend_from_slice(&chunk);
                }
            }
            Ok(Reply {
                status,
                retry_after,
                body,
            })
        })
    }
}

fn retry_delay(value: &HeaderValue) -> Option<u64> {
    let value = value.to_str().ok()?.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(value.parse().unwrap_or(u64::MAX));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    let duration = date.duration_since(SystemTime::now()).unwrap_or_default();
    Some(duration.as_secs() + u64::from(duration.subsec_nanos() > 0))
}

pub(crate) fn retry_unavailable() -> Failure {
    Failure {
        code: Code::ProviderUnavailable,
        effect: Effect::Retry { delay: None },
        upstream_status: None,
    }
}

pub(crate) fn unknown_timeout() -> Failure {
    Failure {
        code: Code::ProviderTimeout,
        effect: Effect::Unknown,
        upstream_status: None,
    }
}

fn transport_failure(error: reqwest::Error) -> Failure {
    if error.is_timeout() {
        unknown_timeout()
    } else if error.is_connect() {
        retry_unavailable()
    } else {
        Failure {
            code: Code::ProviderError,
            effect: Effect::Unknown,
            upstream_status: None,
        }
    }
}

pub(crate) fn interpret(reply: Reply, credentials: &Credentials) -> Result<Summary, Failure> {
    let upstream = Some(reply.status);
    let failure = |code, effect| Failure {
        code,
        effect,
        upstream_status: upstream,
    };
    match reply.status {
        200..=299 => {}
        401 | 403 => return Err(failure(Code::InvalidApiKey, Effect::Authentication)),
        429 => {
            return Err(failure(
                Code::RateLimited,
                Effect::Retry {
                    delay: reply.retry_after,
                },
            ));
        }
        500..=599 => return Err(failure(Code::ProviderError, Effect::Unknown)),
        _ => return Err(failure(Code::ProviderError, Effect::Fail)),
    }
    if reply.body.len() > MAX_RESPONSE_BYTES {
        return Err(Failure::permanent(Code::InvalidOutputLength));
    }
    let raw = std::str::from_utf8(&reply.body)
        .map_err(|_| Failure::permanent(Code::InvalidOutputMalformedJson))?;
    if credentials.echoes(raw) {
        return Err(Failure::permanent(Code::InvalidOutputCredentialEcho));
    }
    let envelope: Value = serde_json::from_str(raw)
        .map_err(|_| Failure::permanent(Code::InvalidOutputMalformedJson))?;
    if echoes_value(&envelope, credentials) {
        return Err(Failure::permanent(Code::InvalidOutputCredentialEcho));
    }
    let text = envelope
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::permanent(Code::InvalidOutputSchema))?;
    let summary = Summary::parse(text).map_err(|error| Failure::permanent(error.into()))?;
    if summary.text_values().any(|value| credentials.echoes(value)) {
        return Err(Failure::permanent(Code::InvalidOutputCredentialEcho));
    }
    Ok(summary)
}

fn echoes_value(value: &Value, credentials: &Credentials) -> bool {
    match value {
        Value::String(text) => credentials.echoes(text),
        Value::Array(values) => values.iter().any(|value| echoes_value(value, credentials)),
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| credentials.echoes(key) || echoes_value(value, credentials)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dns(Vec<SocketAddr>);

    impl ProviderTransport for Dns {
        fn lookup<'a>(
            &'a self,
            _host: &'a str,
        ) -> NetworkFuture<'a, Result<Vec<SocketAddr>, Failure>> {
            Box::pin(async { Ok(self.0.clone()) })
        }

        fn send(
            &self,
            _request: Request,
            _timeout: Duration,
        ) -> NetworkFuture<'_, Result<Reply, Failure>> {
            panic!("DNS validation must not send a request")
        }
    }

    #[tokio::test]
    async fn dns_validation_requires_every_address_to_be_public_and_bound_to_https() {
        let credentials = Credentials::validate(
            "https://provider.example/v1",
            "synthetic-test-key",
            "test-model",
            OutputMode::JsonSchema,
            &["provider.example".to_owned()],
        )
        .unwrap();
        let public = "8.8.8.8:443".parse().unwrap();
        assert_eq!(
            resolve(&Dns(vec![public]), &credentials).await.unwrap(),
            [public]
        );
        for addr in [
            "127.0.0.1:443",
            "192.168.1.1:443",
            "[::1]:443",
            "[::ffff:127.0.0.1]:443",
            "[fc00::1]:443",
            "8.8.8.8:80",
        ] {
            let error = resolve(&Dns(vec![public, addr.parse().unwrap()]), &credentials)
                .await
                .unwrap_err();
            assert_eq!(error.code, Code::InvalidBaseUrl);
        }
        assert_eq!(
            resolve(&Dns(Vec::new()), &credentials)
                .await
                .unwrap_err()
                .code,
            Code::ProviderUnavailable
        );
    }
}
