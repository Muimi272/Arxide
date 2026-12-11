//! A single authenticated STARTTLS connection per delivery.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use lettre::message::{Mailbox, Message, header::ContentType};
use lettre::transport::smtp::{
    Error,
    authentication::{Credentials, DEFAULT_MECHANISMS},
    client::{AsyncSmtpConnection, TlsParameters},
    extension::ClientId,
    response::Response,
};
use tokio::time::timeout;

use crate::config::Config;
use crate::domain::user::valid_email;

use super::DIGEST_SUBJECT;

const CONNECT_LIMIT: Duration = Duration::from_secs(15);
const TRANSFER_LIMIT: Duration = Duration::from_secs(20);
pub(super) const DELIVERY_LIMIT_SECONDS: i64 =
    (CONNECT_LIMIT.as_secs() + TRANSFER_LIMIT.as_secs()) as i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Sent,
    Failed(&'static str),
    Unknown(&'static str),
}

pub(super) trait Sender: Send + Sync {
    fn send<'a>(
        &'a self,
        to: &'a str,
        html: String,
    ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>>;
}

pub(super) struct Smtp {
    host: String,
    port: u16,
    account: Credentials,
    sender: Mailbox,
    tls: TlsParameters,
}

pub(crate) fn availability(config: &Config) -> &'static str {
    if !config.mail_enabled {
        return "disabled";
    }
    if config.mail_smtp_port > 0
        && config.mail_smtp_host.as_deref().is_some_and(valid_host)
        && config.mail_smtp_username.is_some()
        && config.mail_smtp_password.is_some()
        && config.mail_from.as_deref().and_then(mailbox).is_some()
    {
        "ready"
    } else {
        "smtp_unconfigured"
    }
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn mailbox(email: &str) -> Option<Mailbox> {
    valid_email(email).then(|| email.parse().ok()).flatten()
}

impl Smtp {
    pub(super) fn configure(config: &Config) -> Option<Self> {
        if availability(config) != "ready" {
            return None;
        }
        let host = config.mail_smtp_host.clone()?;
        let account = Credentials::new(
            config.mail_smtp_username.clone()?,
            config
                .mail_smtp_password
                .as_ref()?
                .expose_secret()
                .to_owned(),
        );
        let sender = mailbox(config.mail_from.as_deref()?)?;
        let tls = TlsParameters::builder(host.clone()).build_rustls().ok()?;
        Some(Self {
            host,
            port: config.mail_smtp_port,
            account,
            sender,
            tls,
        })
    }

    async fn connect(&self) -> Result<AsyncSmtpConnection, &'static str> {
        let identity = ClientId::Domain("arxide.local".to_owned());
        let mut connection = AsyncSmtpConnection::connect_tokio1(
            (self.host.as_str(), self.port),
            Some(CONNECT_LIMIT),
            &identity,
            None,
            None,
        )
        .await
        .map_err(|_| "smtp_connection_failed")?;
        connection
            .starttls(self.tls.clone(), &identity)
            .await
            .map_err(|_| "smtp_tls_failed")?;
        let authorized = connection
            .auth(DEFAULT_MECHANISMS, &self.account)
            .await
            .map_err(|_| "smtp_auth_failed")?;
        if !authorized.has_code(235) {
            return Err("smtp_auth_failed");
        }
        Ok(connection)
    }
}

impl Sender for Smtp {
    fn send<'a>(
        &'a self,
        to: &'a str,
        html: String,
    ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>> {
        Box::pin(async move {
            let Some(to) = mailbox(to) else {
                return Delivery::Failed("invalid_recipient");
            };
            let message = Message::builder()
                .from(self.sender.clone())
                .to(to)
                .subject(DIGEST_SUBJECT)
                .header(ContentType::TEXT_HTML)
                .body(html);
            let Ok(message) = message else {
                return Delivery::Failed("invalid_message");
            };
            let (envelope, bytes) = (message.envelope(), message.formatted());
            let mut connection = match timeout(CONNECT_LIMIT, self.connect()).await {
                Ok(Ok(connection)) => connection,
                Ok(Err(code)) => return Delivery::Failed(code),
                Err(_) => return Delivery::Failed("smtp_connection_timeout"),
            };
            transfer(connection.send(envelope, &bytes)).await
        })
    }
}

async fn transfer(send: impl Future<Output = Result<Response, Error>>) -> Delivery {
    match timeout(TRANSFER_LIMIT, send).await {
        Ok(Ok(response)) if response.has_code(250) => Delivery::Sent,
        // `send` does not identify the stage that produced an SMTP rejection.
        Ok(_) => Delivery::Unknown("smtp_transfer_unknown"),
        Err(_) => Delivery::Unknown("smtp_transfer_timeout"),
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_the_final_250_response_confirms_delivery() {
        assert_eq!(
            transfer(ready("250 accepted\r\n".parse())).await,
            Delivery::Sent
        );
        for response in ["251 forwarded\r\n", "invalid SMTP response"] {
            assert_eq!(
                transfer(ready(response.parse())).await,
                Delivery::Unknown("smtp_transfer_unknown")
            );
        }
        assert_eq!(
            transfer(pending()).await,
            Delivery::Unknown("smtp_transfer_timeout")
        );
    }
}
