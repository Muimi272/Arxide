# ADR-0008 — Encrypted Storage for Backend Provider Credentials

[简体中文](../zh-CN/adr/0008-aead-credential-storage.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan requires a standard AEAD library to encrypt the Base URL and API key in `llm_provider_settings`. Each write generates a new nonce, ciphertext records the encryption key version, and associated data binds the instance ID and field name. The deployment injects the master key through a channel separate from SQLite. The audit log records only settings changes and key versions. This phase 0 ADR selects the library and ciphertext format.

## Decision

- Use RustCrypto `aes-gcm` 0.11 (AES-256-GCM).
- The deployment secret store injects the master key through `LLM_MASTER_KEY`. Accept 64 hexadecimal characters or standard Base64 that decodes to exactly 32 bytes. Invalid input disables backend AI configuration while core services continue running. The deployment secret store is the sole repository for the master key.
- Encrypt the Base URL and API key independently. Generate a fresh 96-bit nonce from the operating system's CSPRNG each time a field is encrypted.
- Encode the associated data (AAD) `arxide|{instance_id}|{field_name}|{key_version}` in UTF-8. `field_name` is `base_url` or `api_key`. `instance_id` comes from `instance_settings.instance_id`, a random value of 32 hexadecimal digits generated during migration.
- Store ciphertext as `key_version` (big-endian u16) ‖ `nonce` (12 bytes) ‖ ciphertext ‖ GCM tag. The table also stores a `key_version` column for auditing and rotation.
- For rotation, write using the current master key version and read using the key version in the row. If the corresponding key is missing or decryption fails, return `llm_config_error` and leave the request without a task. Core functionality remains available.
- Audit events record only the configuration version, key version, time of the change, and operator.

Phase 6 uses `LLM_MASTER_KEY_VERSION` to select the current u16 version, defaulting to `1`. `LLM_MASTER_KEY_HISTORY` is a comma-separated list of `version=key` entries, where the key encoding matches `LLM_MASTER_KEY`. Saving a new configuration writes the current version and generates a separate nonce for each field. Administrators can check the active version and credential status at `/settings/llm`. When settings change, older tasks awaiting retry enter `config_changed`.

## Alternatives

- **chacha20poly1305** also meets the requirements and works independently of AES hardware instructions. AES-GCM offers hardware acceleration on x86 and ARM servers and has the broadest deployment support.
- **AEAD from aws-lc-rs** is already in the dependency tree through reqwest's rustls backend. Using it here would add an unnecessary FFI layer for one feature.

## Consequences

- Backup and recovery must restore master keys in the matching versions. Decrypting restored database ciphertext requires the separate master-key recovery specified in section 7 of the workflow.
- Field-level AAD ensures that moving ciphertext across instances or fields fails decryption.

## Verification

Phase 0 recorded the design. Phase 6 implemented storage for the default backend mode and covered encryption and decryption round trips, swapped fields, mismatched instance IDs, incorrect master keys, ciphertext tampering, nonce independence across both fields and repeated saves, and `llm_config_error` for a missing key version. It also scanned logs and audit events for copies of plaintext and ciphertext. Preview credentials live temporarily in the request and are subject to the AC-008 preview isolation checks.
