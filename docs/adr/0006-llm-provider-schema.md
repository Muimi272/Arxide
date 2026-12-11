# ADR-0006 — LLM Provider, Structured Output, and Topic Table

[简体中文](../zh-CN/adr/0006-llm-provider-schema.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan requires a versioned JSON Schema with `tl_dr`, `research_question`, `method`, `key_findings`, `limitations`, `keywords`, and `labels`. Fields may explicitly signal that the source lacks supporting evidence. `labels` contains topic IDs from a versioned table, allowing multiple labels and the reserved `unclassified`. The default adapter uses OpenAI-compatible Chat Completions. Models with structured output use Schema constraints, while other models use a JSON prompt and the same validator. Store content only after it passes validation for structure, length, and topic IDs. Treat paper text as model input data and run model calls without tool access. AC-005 requires the database to retain an input hash, text source, non-sensitive provider adapter ID defined by the server, model, prompt version, Schema version, and generation time. Provider IDs must be independent of Base URL, host, and key hashes.

## Decision

- **OpenAI is the reference provider.** The server-side constant `openai_chat_completions` identifies the interface protocol alone. It contains no values derived from the Base URL, host, or key. Select the model before enabling it in a phase 6 deployment and record it in the release report.
- **Schema v1** uses `tests/fixtures/ai/summary_schema_v1.json`, `schema_version = 1`, and `schema_id = paper_summary`. All seven fields are required. The root object and all child objects use `additionalProperties: false` and only keywords supported by strict structured output (`type`, `properties`, `required`, `additionalProperties`, `items`, `enum`, `description`). The local validator enforces length limits. When sending a request to the provider, the application adds English `description` values to the v1 structure that match prompt v2. These descriptions ship with the prompt version. Types, fields, and topic ID enumerations in the historical fixture still define Schema v1.
- **Topic table v1** is `tests/fixtures/ai/topic_table_v1.json`, with `topic_table_version = 1` and 25 entries, comprising 24 topics and the reserved `unclassified`. The entries have `id`, `display_name`, `categories`, and `description` fields and cover the main research areas across the six ingested categories.
- **Prompt v2** is entirely in English and requests English for the five text fields and `keywords`. Model names, technical terms, proper names, and formulas can keep their original forms. When a field has partial evidence, include only supported information. Use `Not stated in the source` for a field with no evidence and the one-element array `["Not stated in the source"]` if the source supports no keywords. The prompt describes every topic table v1 ID in English, and the interface uses the table's Chinese display names. `labels` uses only topic table IDs, with `["unclassified"]` when no topic matches.
- **Request format.** Send `POST {base_url}/chat/completions` with `Authorization: Bearer <key>`. The body contains `model`, `messages` (the system prompt and a user message carrying the paper text), `response_format: {"type": "json_schema", "json_schema": {"name": ..., "strict": true, "schema": <Schema v1>}}`, and `temperature = 0`. Omit tool definitions. The paper text appears only as data in the user message.
- **Local validation** must pass before storage. Require parseable JSON, all required fields, only recognized fields, correct types, nonempty and non-whitespace values for required fields, and `labels` from topic table v1. `tl_dr` is limited to ≤ 400 characters. `research_question`, `method`, `key_findings`, and `limitations` are each limited to ≤ 1200 characters. `keywords` is limited to ≤ 12 entries, each ≤ 40 characters. `labels` is limited to ≤ 8 entries. `Not stated in the source` must occupy an entire text field or be the sole keyword. Surrounding text, punctuation, whitespace, or changes in case are structural errors. The validator also rejects the legacy Chinese marker `原文未提及` in newly generated results. Failed validation returns a fixed error code and prevents a successful result from being stored.
- **Models without structured output** use a JSON prompt and go through the same validation with all constraints enforced.
- **Result metadata** includes the paper version, input source and hash, provider adapter ID, model, prompt version, Schema version, topic table version, and generation time. Store human corrections separately.

## Alternatives

- **A provider SDK** adds vendor lock-in and dependencies, and preview mode needs to change the Base URL per request.
- **JSON mode alone without Schema** provides weaker structural guarantees for the default path.
- **Length limits in the Schema** would use keywords such as `maxLength` that strict mode does not support. Those keywords cause the request to be rejected, so the local validator enforces these limits.

## Consequences

- Any change to the Schema, prompt, or topic table must increment the corresponding version. Existing results retain their original version labels.
- The backend AI reading cache matches by prompt version. Tasks dispatched with prompt v2 reuse v2 results only. Results from existing tasks are still read from their original records.
- Release acceptance under AC-005 includes strict Schema verification with a real model and an independent-agent quality review of a fixed paper sample. Record factual faithfulness, language and missing-evidence marker checks, and topic label disagreements for each paper. [AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification)

## Verification

Phase 0 used an in-process mock to verify the `response_format` request structure and local validation for both valid and invalid output. Later verification of prompt v2 with a real model and its quality review are recorded separately. [Mock verification](0007-preview-credentials.md) · [Live model verification](../verification/ac005-live-prompt-v2.md)
