# AC-005 live model verification and quality spot check

[简体中文](../zh-CN/verification/ac005-live-prompt-v2.md)

On 2026-12-11 UTC, verification at commit `e42d4b05addab2b76bcb591b0f37f66f7cfdf1f5` used `gpt-6.2-sol` at `https://mdkj.lol/v1` with English prompt v2, the `paper_summary` Schema v1, and topic table v1. Of the 20 requests, 18 generated summaries and 2 verified Schema constraints. The test sent each request independently and recorded zero automatic application retries. [Requests and per-paper results](ac005-live-prompt-v2.json) · [API contract](../adr/0006-llm-provider-schema.md)

## Strict Schema verification

All 18 papers used public titles and abstracts from fixed versions. The test called Arxide's `input::prepare`, `HttpProvider`, and `provider::interpret`. It verified that requests set `response_format.type` to `json_schema` and `strict` to `true`, and that the seven required fields and topic enum matched the contract. All 18 responses returned HTTP 200, identified the model as `gpt-6.2-sol`, set `finish_reason` to `stop`, and passed local application validation.

Two further requests sent the same prompt asking for `arxide_prompt_only`. With `strict: true` and `arxide_schema_only` as the sole allowed enum value, the API returned `arxide_schema_only`. With `response_format` omitted, it returned `arxide_prompt_only`. Both requests returned HTTP 200.

## Quality spot check

The test selected the first three papers by review ID in each of the six primary categories from the `arxide-rc-eval-v1` faithfulness sample. The 30,000-paper Phase 8 source corpus and frozen sample manifest matched the SHA-256 values in the test report. Each paper's version and the checksum of its title and abstract were verified. Two subagents independently read the original abstracts and topic definitions and agreed on the label sets for 16 papers. The remaining two were reviewed against their abstracts before any model requests were sent. Reviewers scored faithfulness paper by paper against the titles and abstracts supplied to the model.

| Item | Spot-check results |
| --- | --- |
| Factual faithfulness | 13 papers scored 5 and 5 papers scored 4. The source supports key figures, comparison baselines, and scope. The per-paper records document wording issues or omissions in the samples that scored 4 |
| English text and keywords | 16/18 papers passed the language checks. The short description for `2611.14171v1` ended with three stray Cyrillic letters, and the one for `2612.10774v1` ended with one stray Arabic letter |
| Missing-value marker | 8 fields used `Not stated in the source` as their complete value. Across all 18 papers, the checks found zero uses of the earlier Chinese marker or of the new marker embedded in a sentence |
| Topic classification | The label sets matched the agents' reference labels exactly for 6/18 papers. Macro-F1 was 0.419 across the fixed set of 25 topic IDs, assigning 0 to IDs with zero support. It was 0.617 across the 17 IDs represented in the reference labels |

The sample covered 17 reference topics, so the maximum possible score across the full table was 0.680.

Classification disagreements included the `unclassified` label on the multiagent optimization paper `2612.02477v1` and a single optimization and generalization label on `2611.12675v1`, a paper on transferring interpretability tools across language models. The per-paper records show predictions and reference labels for image generation, medical image segmentation, looped language model layers, and the other topics in the sample. [Labels and scores](ac005-live-prompt-v2.json)

## Release status and evidence

The specified model passed the strict Schema smoke test with the English prompt v2 source. All 18 papers scored 4 or 5 for factual faithfulness, meeting the 90% threshold in the current AC-005 independent agent spot check. The evidence includes the language results and classification disagreements for each paper. The JSON field `human_quality_gate` records the acceptance requirements in effect when the test ran. [Current AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification) · [Release record](../RELEASE_RECORD.md)

The machine-readable report retains hashes for inputs, requests, and responses, predicted topics, agent reference labels, per-paper review notes, and checksums for the original evidence. The local archive at `%LOCALAPPDATA%/Arxide/verification/ac005-live-prompt-v2-20261211/` contains the original abstracts, validated outputs, independent reference labels, call logs, and retest scripts. [Machine-readable report](ac005-live-prompt-v2.json)
