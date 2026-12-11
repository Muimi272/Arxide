# ADR-0007 — Preview-Mode Credential Handling

[简体中文](../zh-CN/adr/0007-preview-credentials.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

In preview mode, the development plan requires the frontend to collect the Base URL and API key in page memory and send them with each polling POST that advances an AI task. The backend uses the credentials solely for the current request without storing or logging them. A missing key skips AI reading. If the provider rejects the key, the current advance request returns `invalid_api_key` and the browser stops polling automatically. Public preview deployments must configure a provider hostname allowlist. AC-008 requires preview mode to load no third-party scripts and to omit the API key and Base URL from responses, logs, metrics, and results.

## Decision

- **Scope credentials to the request.** Once validated, credentials are used only to construct the current provider request and are discarded when that request ends. Keep them out of SQLite, logs, metrics, error messages, and response bodies.
- **Validate the API key before the Base URL.**
  - A missing API key, `null`, an empty string, or whitespace-only content returns the fixed code `llm_skipped_no_key` with **zero provider calls**.
  - An API key with invalid HTTP header characters (whitespace, control characters, or non-ASCII characters) returns `invalid_api_key` before any provider call.
  - A valid Base URL uses HTTPS, has a hostname that exactly matches `PREVIEW_ALLOWED_HOSTS`, and contains no userinfo, query string, fragment, or IP literal. Otherwise the request returns `invalid_base_url` before any provider call.
- **Fixed error codes and retry behavior**

  | Scenario | Error code | Retryable |
  | --- | --- | --- |
  | Missing key | `llm_skipped_no_key` | No |
  | Invalid key characters or provider returns 401/403 | `invalid_api_key` | No (browser polling stops) |
  | Invalid Base URL | `invalid_base_url` | No |
  | Provider returns 429 | `rate_limited` (with `Retry-After`) | Yes, if attempts remain and the wait is at most 300 seconds |
  | Provider returns 5xx | `provider_error` | No |
  | Provider times out | `provider_timeout` | No |
  | Malformed JSON output | `invalid_output_malformed_json` | No |
  | Output violates the Schema | `invalid_output_schema` | No |
  | Output exceeds length limits | `invalid_output_length` | No |
  | Output uses unknown topic ID | `invalid_output_label` | No |
  | Output echoes credentials | `invalid_output_credential_echo` | No (rejected before storage) |

- **Credential echo checks.** Check the model name, raw response, parsed JSON, and validated text fields for this request's API key, Base URL, normalized URL, and hostname. If any matches, reject the model result before saving or returning it.
- **Public responses** contain only the status, fixed error code, `retryable`, `retry_after`, and fixed public text. Provider response bodies stay internal.
- **Phase 6 metrics.** Logs at the end of each attempt record the fixed mode, adapter ID, state commit outcome, and error code. Once per minute, read queue counts for the active mode and the instance-wide call count for the current UTC day without modifying state.
- **Phase 6 networking and authorization.** After DNS resolution, require every address to be public, connect to a validated address, and verify TLS against the original hostname. Disable redirects and automatic outbound retries. Signed-in users and anonymous sessions both require signed sessions and CSRF tokens. The instance and each owner have separate limits for the UTC day. `LLM_REQUEST_TIMEOUT_MS` bounds the entire preview advance request. A timeout after dispatch returns `provider_timeout`. If the HTTP request hits its deadline first, it returns `request_timeout`, and the browser checks the task state before proceeding.

## Alternatives

- **Store preview credentials in a session or database.** This violates the requirement to use credentials only for the current request.
- **Log a hash of the key.** The specification excludes key-derived values from both logs and provider IDs.
- **Allow HTTP or IP literal hosts.** This undermines TLS and SSRF protections.

## Consequences

- Public preview deployments must configure `PREVIEW_ALLOWED_HOSTS`. An empty allowlist disables the preview model endpoint while other functions remain available.
- Preview requests and saved backend instance credentials are isolated from each other.

## Verification

The prototype `spikes/src/bin/llm_schema_spike.rs` used an in-process mock without network access and wrote its report to `C:\Users\lenovo\AppData\Local\Temp\arxide-phase0\llm\llm-report.json`.

- The Schema fixture used `schema_version = 1` and `schema_id = paper_summary`. The prototype stripped Arxide metadata and `$schema` before sending the request and found 0 strict-mode violations. The `labels` enumeration matched topic table v1 exactly, with `unclassified` as the sole reserved topic.
- The request used `POST {base_url}/chat/completions`, `Authorization: Bearer <key>`, `response_format.type = json_schema`, `strict = true`, and `temperature = 0`. It omitted `tools`.
- All 11 scenarios behaved as expected. `valid_output` succeeded. `malformed_json`, `unknown_label`, `empty_required_field`, `unknown_field`, `http_401`, `http_403`, `http_429` (`retry_after = 7`), `http_500`, `timeout`, and `credential_echo` returned their corresponding error codes. Only 429 was retryable.
- All 12 credential branches behaved as expected. Three missing-key cases, two invalid-key cases, and five invalid Base URL cases made **0 provider calls**. Valid credentials made 1 call.
- `invalid_output_credential_echo` rejected output containing the canary key and Base URL before a record was stored.
- The canary scan checked 92 strings across logs, error strings, persisted records, HTTP response bodies, and metric labels. It found 0 leaks.

The phase 0 prototype left live-provider 401, 429, and timeout checks for phase 6. DNS and address validation were also scheduled for phase 6 implementation.
