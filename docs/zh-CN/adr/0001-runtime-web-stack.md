# ADR-0001：运行时与 Web 技术栈

[English](../../adr/0001-runtime-web-stack.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求稳定版 Rust、Cargo workspace、Axum + Tokio + Askama 服务端渲染、rusqlite 与内置 FTS5 的 SQLite，生产运行时不依赖 Python。阶段 0 需要确认这些 crate 在目标平台上可构建，并确定 HTTP 客户端与 TLS 后端，因为预览模式要求按原始主机校验证书、绑定已校验地址并禁止重定向。

## 决定

- 工具链采用 Rust `stable` 通道，由 `rust-toolchain.toml` 加载 `rustfmt` 和 `clippy`，使用 edition 2024。阶段 3 将根包与 workspace 默认的 `rust-version` 声明为 `1.89`，与当前锁定的 `rusqlite 0.43.0` 要求一致。`quick-xml 0.42.0` 声明的最低版本为 Rust 1.86。
- Workspace：根包 `arxide`（`src/lib.rs` + `src/main.rs`）加 `spikes` 成员；`resolver = "3"`。`spikes` 只承载阶段 0 原型，不进入生产二进制。
- Web：Axum 0.8、Tokio、Askama 0.16，模板放 `templates/`，静态资源放 `static/`。
- SQLite：rusqlite 0.43，启用 `bundled`（见 [ADR-0002](0002-sqlite-fts5.md)）。
- HTTP 客户端选用 reqwest 0.13。阶段 3 将其作为根包的直接依赖，使用 Tokio 异步客户端，设置 `default-features = false`，启用 `rustls`、`http2`。根包在 provider 接入时启用 `json`。`spikes` 中的同步原型使用 `blocking`。TLS 由 rustls 和 aws-lc-rs 提供，根证书校验使用 `rustls-platform-verifier`。
- 阶段 3 在根包直接依赖 quick-xml 0.42，通过事件流解析 Atom。`reqwest` 与 `quick-xml` 沿用阶段 0 原型已锁定的 0.13.5 和 0.42.0，根包依赖与 `Cargo.lock` 同次提交。[ADR-0003](0003-arxiv-ingest-constraints.md)
- 阶段 3 使用 `time` 0.3 解析 RFC3339 日期并统一换算至 UTC，显式启用所需的解析与格式化特性。`Retry-After` 的 HTTP 日期使用 workspace 已锁定的 `httpdate`。两种解析各自遵循对应协议的时间格式。[RustSec 关于 chrono 的维护状态](https://rustsec.org/advisories/RUSTSEC-2026-0543)
- 序列化与工具（根包）包括 `serde`、`serde_json`、`clap 4.6`（CLI）、`tracing 0.1` + `tracing-subscriber 0.3`（结构化日志）、`thiserror 2`（错误类型）、`sha2 0.10`（迁移校验和）、`fs2 0.4`（实例锁）。dev 依赖 `tempfile 3`。`anyhow` 和 `regex` 由 `spikes` 原型使用。
- 会话签名（根包，阶段 1 引入）：`getrandom 0.4`（会话标识与临时密钥的 CSPRNG）、`base64 0.23`（会话标识、签名与密钥的 base64url 编解码）、`hmac 0.12` + `subtle 2`（Cookie 的 HMAC-SHA256 签名与常量时间比较），见 [ADR-0009](0009-identity.md)。

## 替代方案

- **native-tls**：Linux 部署需要 OpenSSL，容器与交叉编译成本更高，放弃。
- **reqwest 0.12**：API 稳定但不是当前主线版本；0.13 已在本机验证构建通过，采用 0.13。
- **Askama 以外的模板引擎**：计划已固定 Askama，不再比较。

## 后果

- 预览模式的出站连接可以用 reqwest 的地址绑定能力固定到已校验的公网地址，同时保留原始主机名用于 SNI 与证书校验。
- aws-lc-rs 需要 C 工具链；本机 Windows MSVC 构建通过，Linux 发布镜像需包含标准构建依赖。
- Axum、Tokio 在阶段 0 只做了版本与 MSRV 核对，已在阶段 1 的服务骨架中验证（Axum 0.8.9、Tokio 1.54.1）。Askama 随阶段 4 的第一个页面引入。

## 验证

- `cargo build --workspace`、`cargo build --release -p arxide-spikes` 在 Windows x64 MSVC（rustc 1.99.1）通过。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- 阶段 3 依赖核对使用锁定的 Cargo 元数据。Windows x64 MSVC 与 Linux x64 GNU 的已解析依赖中，`rusqlite 0.43.0` 声明 Rust 1.89，`libsqlite3-sys 0.40.0` 声明 Rust 1.88，`quick-xml 0.42.0` 声明 Rust 1.86。引入根包依赖后，用 `cargo build --locked -p arxide` 验证根包单独构建，并执行现有 workspace 门禁。
