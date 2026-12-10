# ADR-0001：运行时与 Web 技术栈

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求稳定版 Rust、Cargo workspace、Axum + Tokio + Askama 服务端渲染、rusqlite 与内置 FTS5 的 SQLite，生产运行时不依赖 Python。阶段 0 需要确认这些 crate 在目标平台上可构建，并确定 HTTP 客户端与 TLS 后端，因为预览模式要求按原始主机校验证书、绑定已校验地址并禁止重定向。

## 决定

- 工具链：稳定版 Rust，通过 `rust-toolchain.toml` 锁定 `stable` 通道并要求 `rustfmt`、`clippy` 组件；edition 2024，`rust-version = 1.85`。
- Workspace：根包 `arxide`（`src/lib.rs` + `src/main.rs`）加 `spikes` 成员；`resolver = "3"`。`spikes` 只承载阶段 0 原型，不进入生产二进制。
- Web：Axum 0.8、Tokio、Askama 0.16，模板放 `templates/`，静态资源放 `static/`。
- SQLite：rusqlite 0.43，启用 `bundled`（见 [ADR-0002](0002-sqlite-fts5.md)）。
- HTTP 客户端：reqwest 0.13，`default-features = false`，启用 `rustls`、`http2`、`json`（需要时启用 `blocking`）。TLS 由 rustls + aws-lc-rs 提供，根证书校验走 `rustls-platform-verifier`，不依赖 OpenSSL。
- 序列化与工具：`serde`、`serde_json`、`anyhow`、`regex`、`sha2`、`quick-xml`。

## 替代方案

- **native-tls**：Linux 部署需要 OpenSSL，容器与交叉编译成本更高，放弃。
- **reqwest 0.12**：API 稳定但不是当前主线版本；0.13 已在本机验证构建通过，采用 0.13。
- **Askama 以外的模板引擎**：计划已固定 Askama，不再比较。

## 后果

- 预览模式的出站连接可以用 reqwest 的地址绑定能力固定到已校验的公网地址，同时保留原始主机名用于 SNI 与证书校验。
- aws-lc-rs 需要 C 工具链；本机 Windows MSVC 构建通过，Linux 发布镜像需包含标准构建依赖。
- Axum、Tokio、Askama 在阶段 0 只做了版本与 MSRV 核对，尚未在原型中验证，阶段 1 落地时补验证。

## 验证

- `cargo build --workspace`、`cargo build --release -p arxide-spikes` 在 Windows x64 MSVC（rustc 1.99.1）通过。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
