# ADR-0005 — PDF Text Extraction

[简体中文](../zh-CN/adr/0005-pdf-extraction.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

AI reading fetches the arXiv PDF for the paper version bound to the task on demand. The prototype found considerable variation in real papers' section headings and extracted text. The application needs to retain usable body text within the input budget and accurately distinguish full text, excerpts, and the original abstract.

## Decision

- Use the pure-Rust `pdf-extract` 0.12.1, based on lopdf 0.42, to avoid a native binary dependency. Extract text with `pdf_extract::extract_text_from_mem(&[u8])` and read the page count with `pdf_extract::Document::load_mem(bytes)?.get_pages().len()`.
- Download over HTTPS from `arxiv.org` or `export.arxiv.org` only. Allow at most 2 same-host redirects. Check `Content-Length` before streaming, then count bytes while reading, up to a limit of 25 MiB. Downloads have a total timeout of at most 60 seconds, with at least 3 seconds between requests.
- Read the page count with lopdf first and accept up to 40 pages. Extract body text from eligible PDFs and wait at most 5 seconds for the result. Synchronous extraction runs in a bounded thread pool. A timed-out task holds its concurrency slot until it exits, and its result is discarded.
- **Wrap extraction in `catch_unwind`.** The CMap parser used by `pdf-extract` can panic on some PDFs. The prototype reproduced one panic in 8 papers. Convert a panic to a fixed error code and fall back to the title and abstract.
- Preview mode shares the advance request's deadline. The time available for PDF preparation is the lesser of its own limit and the remaining request time minus the provider timeout limit for that call. If preparation runs out of time, use the title and abstract in the task snapshot. The provider still follows the overall request deadline.

### Text Selection and Source Labels

1. Reserve capacity for the prompt, request envelope, and model output. Use the paper title and arXiv abstract from the task snapshot. If the title and abstract already exceed the available input budget, report an input-budget error and end the task.
2. Use the title and abstract and label the source “Original abstract” if the PDF cannot be fetched, exceeds the byte or page limits, fails extraction, times out, or yields unusable body text. Label the source “Full text” if all usable body text fits alongside the title and abstract.
3. If usable body text exceeds the budget, split it into paragraphs in order and split overlong paragraphs into sentences. By default, divide the remaining body-text budget equally among the opening, methods, and results. Take the opening from the start of the body. Prefer text near loosely matched methods and results headings, allowing section numbers, case differences, and additional heading text. When matching headings are absent, take methods passages from the midpoint of the body and results passages from three-quarters of the way through.
4. Deduplicate selected paragraphs, assemble them in source order, and check the input budget for the full request again. Label the source “Full text excerpt” if it includes at least one usable body passage. Label it “Original abstract” if only the title and abstract from the snapshot fit. Both modes use the same local selection procedure.

## Alternatives

- **pdfium-render** would require shipping a native pdfium binary and violate the pure-Rust constraint. Reconsider it only if the panic rate becomes unacceptable.
- **An in-house lopdf extractor** would require rewriting the font and CMap code that can panic, with limited benefit.
- **A fixed vocabulary for selecting sections** failed in the prototype.

## Consequences

- Extraction can fail, as it did for 1 in 8 prototype papers. AI reading must show the actual source and avoid presenting an incorrect result when extraction fails.
- PDFs longer than 40 pages use the original abstract. Full-text excerpts come from PDFs within the download and extraction limits.
- In phase 6, use long-paper fixtures with standard section headings and without them to verify passage selection, input budgets, and source labels. Recheck fallbacks when PDFs exceed the page limit, time out, or fail extraction.

## Verification

The prototype `spikes/src/bin/pdf_spike.rs` with `--features pdf` used 8 real arXiv PDFs and 1 invalid ID.

- `pdf-extract` 0.12.1 built with Windows MSVC. Memory-based and file-based extraction produced identical bytes in all 7 successful cases.
- Files were 0.37–5.8 MB. Downloads took 199–1506 ms, extraction took 55–666 ms (median 165 ms), and lopdf parsing took 1–6 ms. PDFs ranged from 3 to 44 pages.
- Extracted text contained the title in 7/7 cases and the first 60 abstract characters in 6/7 cases. Characters other than letters, digits, or whitespace made up 4.7%–7.0% of the text.
- One paper triggered `extract_panic` (adobe-cmap-parser's `bad length of hexstring`), which was reproducible from a file. lopdf could still read the page count. The invalid ID returned HTTP 404. Probing a 1 MB limit produced 5 typed `byte_cap_exceeded` errors before reading the response body.
- The section vocabulary produced 0 usable excerpts out of 7. The prototype required an excerpt to cover the abstract, methods, and results. Selected passages made up 49%–83% of the full text. Actual headings included `3 Methodology` and `6 EXPERIMENTS ON SHIFT CIPHERS`. One paper had no Abstract heading that the prototype recognized, so the abstract was dropped.

Remaining prototype checks cover redirect and cross-host policies because the run encountered no redirects, timeout behavior, the streaming byte limit, and encrypted PDFs.

## Phase 6 Implementation

- Parse once with `Document::load_mem`, check the page count, then use `PlainTextOutput` to write up to 4 MiB of body text to a buffer. Two slots are available for extraction. If an extraction times out, the running task retains its slot.
- Serialize the prompt, structured-output constraints, model field, and paper text together, and enforce a 48 KiB request limit. Model output has a separate limit of 2048 tokens. Fallback and excerpt selection use the same snapshot of the paper version.
