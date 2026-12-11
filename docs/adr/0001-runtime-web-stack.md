# ADR-0001 — Runtime and Web Stack

[简体中文](../zh-CN/adr/0001-runtime-web-stack.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan specifies stable Rust, a Cargo workspace, server-side rendering with Axum, Tokio, and Askama, and rusqlite with bundled FTS5. The production runtime is independent of Python. Phase 0 needs to confirm that these crates build on the target platforms and select an HTTP client and TLS backend. In preview mode, outbound connections must use validated addresses, verify certificates against the original hostname, and reject redirects.

## Decision

- Use the Rust `stable` toolchain with the 2024 edition. Load `rustfmt` and `clippy` through `rust-toolchain.toml`. Phase 3 sets `rust-version` to `1.89` for the root package and as the workspace default, matching the requirement of the pinned `rusqlite 0.43.0`. `quick-xml 0.42.0` declares Rust 1.86 as its minimum supported version.
- The workspace contains the root package `arxide` (`src/lib.rs` and `src/main.rs`) and the `spikes` member, with `resolver = "3"`. `spikes` contains phase 0 prototypes only and stays outside the production binary.
- Use Axum 0.8, Tokio, and Askama 0.16 for the web application. Keep templates in `templates/` and static assets in `static/`.
- Use rusqlite 0.43 with the `bundled` feature. [ADR-0002](0002-sqlite-fts5.md)
- Use reqwest 0.13 for HTTP. Phase 3 adds it as a direct dependency of the root package and uses its asynchronous Tokio client with `default-features = false` and the `rustls` and `http2` features. The root package enables `json` when integrating the provider. The synchronous prototype in `spikes` uses `blocking`. rustls and aws-lc-rs provide TLS, and `rustls-platform-verifier` verifies root certificates.
- Phase 3 adds quick-xml 0.42 as a direct root dependency and parses Atom as an event stream. `reqwest` and `quick-xml` retain versions 0.13.5 and 0.42.0, respectively, from the phase 0 prototype lockfile. The root dependencies and `Cargo.lock` land in the same commit. [ADR-0003](0003-arxiv-ingest-constraints.md)
- Phase 3 uses `time` 0.3 to parse RFC3339 timestamps and normalize them to UTC. Enable the required parsing and formatting features explicitly. `Retry-After` HTTP dates use the existing workspace-pinned `httpdate`. Each parser follows its protocol's date format. [RustSec advisory on chrono's maintenance status](https://rustsec.org/advisories/RUSTSEC-2026-0543)
- The root package uses `serde` and `serde_json` for serialization, `clap 4.6` for the CLI, `tracing 0.1` and `tracing-subscriber 0.3` for structured logging, `thiserror 2` for error types, `sha2 0.10` for migration checksums, and `fs2 0.4` for instance locking. `tempfile 3` is a development dependency. The `spikes` prototypes use `anyhow` and `regex`.
- Session signing in the root package starts in phase 1. `getrandom 0.4` provides a CSPRNG for session identifiers and temporary keys. `base64 0.23` encodes and decodes base64url session identifiers, signatures, and keys. `hmac 0.12` and `subtle 2` provide HMAC-SHA256 signing and constant-time comparison for cookies. [ADR-0009](0009-identity.md)

## Alternatives

- **native-tls** requires OpenSSL on Linux, adding complexity to containers and cross-compilation.
- **reqwest 0.12** has a stable API. The project selects the current 0.13 series, which built successfully on the development machine.
- **Other template engines** are outside this comparison because the development plan already specifies Askama.

## Consequences

- Preview mode can use reqwest's address binding to connect to a validated public IP address while retaining the original hostname for SNI and certificate verification.
- aws-lc-rs requires a C toolchain. The Windows MSVC build passed on the development machine, and Linux release images need the standard build dependencies.
- Phase 0 checked versions and MSRV for Axum and Tokio. The phase 1 service skeleton verified Axum 0.8.9 and Tokio 1.54.1. Askama was introduced with the first page in phase 4.

## Verification

- `cargo build --workspace` and `cargo build --release -p arxide-spikes` passed on Windows x64 MSVC with rustc 1.99.1.
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed.
- Phase 3 used locked Cargo metadata to verify dependencies. For Windows x64 MSVC and Linux x64 GNU, the resolved `rusqlite 0.43.0` declares Rust 1.89, `libsqlite3-sys 0.40.0` declares Rust 1.88, and `quick-xml 0.42.0` declares Rust 1.86. After adding the root dependencies, `cargo build --locked -p arxide` verified the standalone root-package build, and the existing workspace checks ran as well.
