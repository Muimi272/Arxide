//! Versioned backend settings. Network credentials are encrypted separately.

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::config::{Config, LlmMasterKey, decode_llm_key};
use crate::worker::Code;
use crate::{AppError, Result};

use super::OutputMode;
use super::provider::Credentials;

pub(crate) struct SettingsView {
    pub version: i64,
    pub model: String,
    pub updated_at: i64,
    pub output_mode: OutputMode,
    pub auth_failed: bool,
}

pub(crate) fn view(connection: &Connection) -> Result<Option<SettingsView>> {
    connection
        .query_row(
            "SELECT config_version, model, updated_at, output_mode, auth_failed_at IS NOT NULL
         FROM llm_provider_settings WHERE is_active = 1 ORDER BY config_version DESC LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, String>(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .map(|(version, model, updated_at, output_mode, auth_failed)| {
            let output_mode = OutputMode::from_db(&output_mode)
                .ok_or_else(|| AppError::internal("invalid stored provider output mode"))?;
            Ok(SettingsView {
                version,
                model,
                updated_at,
                output_mode,
                auth_failed,
            })
        })
        .transpose()
}

pub(crate) fn load(
    connection: &Connection,
    config: &Config,
    version: i64,
) -> Result<std::result::Result<Credentials, Code>> {
    let record = connection
        .query_row(
            "SELECT base_url_ciphertext, api_key_ciphertext, key_version, model, output_mode
         FROM llm_provider_settings WHERE config_version = ?1",
            [version],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, u16>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((base_url, api_key, key_version, model, output_mode)) = record else {
        return Ok(Err(Code::LlmConfigError));
    };
    let instance = instance_id(connection)?;
    let credentials = (|| {
        let encryptor = cipher(config, key_version)?;
        let base_url = decrypt(&encryptor, &instance, "base_url", key_version, &base_url)?;
        let key = decrypt(&encryptor, &instance, "api_key", key_version, &api_key)?;
        let mode = OutputMode::from_db(&output_mode)?;
        Credentials::validate(&base_url, &key, &model, mode, &config.llm_allowed_hosts).ok()
    })()
    .ok_or(Code::LlmConfigError);
    Ok(credentials)
}

pub(crate) fn save(
    connection: &Connection,
    config: &Config,
    admin: i64,
    credentials: &Credentials,
    now: i64,
) -> Result<i64> {
    let version = config.llm_master_key_version;
    let encryptor = cipher(config, version)
        .ok_or_else(|| AppError::validation("provider master key is unavailable"))?;
    let instance = instance_id(connection)?;
    let base_url = encrypt(
        &encryptor,
        &instance,
        "base_url",
        version,
        credentials.base_url.as_str(),
    )?;
    let api_key = encrypt(&encryptor, &instance, "api_key", version, credentials.key())?;
    connection.execute(
        "UPDATE llm_provider_settings SET is_active = 0 WHERE is_active = 1",
        [],
    )?;
    let config_version = connection.query_row(
        "INSERT INTO llm_provider_settings (base_url_ciphertext, api_key_ciphertext, key_version,
             model, created_at, updated_at, is_active, output_mode)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, 1, ?6) RETURNING config_version",
        params![
            base_url,
            api_key,
            version,
            credentials.model,
            now,
            credentials.output_mode.as_str()
        ],
        |row| row.get(0),
    )?;
    connection.execute(
        "INSERT INTO llm_provider_settings_audit (config_version, key_version, operator_id, changed_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![config_version, version, admin, now],
    )?;
    connection.execute(
        "UPDATE jobs SET state = 'config_changed', error_code = 'config_changed', upstream_status = NULL,
                next_attempt_at = NULL, rate_limit_delay = NULL, updated_at = ?1
         WHERE kind = 'ai_reading' AND mode = 'backend' AND state = 'retry_wait'
            AND config_version IS NOT NULL AND config_version <> ?2",
        params![now, config_version],
    )?;
    Ok(config_version)
}

fn instance_id(connection: &Connection) -> Result<String> {
    Ok(connection.query_row(
        "SELECT instance_id FROM instance_settings WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?)
}

fn cipher(config: &Config, version: u16) -> Option<Aes256Gcm> {
    if !config.llm_master_key.is_valid() || config.enable_preview_mode {
        return None;
    }
    let secret = if version == config.llm_master_key_version {
        config.llm_master_key.secret()?
    } else {
        config.llm_master_key_history.get(&version)?
    };
    let bytes = decode_llm_key(secret.expose_secret())?;
    Aes256Gcm::new_from_slice(&bytes).ok()
}

fn associated_data(instance: &str, field: &str, version: u16) -> String {
    format!("arxide|{instance}|{field}|{version}")
}

fn encrypt(
    cipher: &Aes256Gcm,
    instance: &str,
    field: &str,
    version: u16,
    value: &str,
) -> Result<Vec<u8>> {
    let mut nonce = [0; 12];
    getrandom::fill(&mut nonce)
        .map_err(|_| AppError::internal("could not generate an encryption nonce"))?;
    let aad = associated_data(instance, field, version);
    let encrypted = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: value.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| AppError::internal("provider setting encryption failed"))?;
    let mut packed = Vec::with_capacity(14 + encrypted.len());
    packed.extend(version.to_be_bytes());
    packed.extend(nonce);
    packed.extend(encrypted);
    Ok(packed)
}

fn decrypt(
    cipher: &Aes256Gcm,
    instance: &str,
    field: &str,
    version: u16,
    packed: &[u8],
) -> Option<String> {
    let (prefix, ciphertext) = packed.split_at_checked(14)?;
    if prefix[..2] != version.to_be_bytes() {
        return None;
    }
    let nonce: [u8; 12] = prefix[2..].try_into().ok()?;
    let aad = associated_data(instance, field, version);
    let clear = cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    String::from_utf8(clear).ok()
}

pub(crate) fn writable(config: &Config) -> bool {
    config.llm_enabled
        && !config.enable_preview_mode
        && matches!(config.llm_master_key, LlmMasterKey::Valid(_))
}
