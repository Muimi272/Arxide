# Arxide

[English](README.md)

![Arxide 标志](static/arxide.png)

Arxide 是一个可自托管的 arXiv 论文发现与推荐服务。用它追踪研究方向、检索论文、管理个人标签，并根据读过的论文发现相似工作。服务使用 Rust 和内置 FTS5 的 SQLite，网页适配桌面与手机。

- **采集与检索**支持按 arXiv 分类增量更新、回填历史论文，以及按标题、作者和摘要全文检索。
- **标签与推荐**支持按时间或随机浏览，使用个人标签或单篇论文生成 TF-IDF + 线性 SVM 推荐，并查看影响排序的词项权重。
- **AI 速读**按需生成结构化摘要与主题分类，显示使用的论文版本及输入来源，支持保存个人主题修订。
- **部署与运维**提供健康探针与管理员诊断，可按需启用推荐邮件和 PDF 首页缩略图。

## 快速开始

Windows 和 Linux x64 用户可下载预编译发行包，并按发行包启动说明配置。[GitHub Releases](https://github.com/Muimi272/Arxide/releases) · [使用发行包](docs/zh-CN/OPERATIONS.md#使用候选包)

### 1. 准备源码和配置

安装 Git、通过 Rustup 安装稳定版 Rust，并准备本机 C 编译工具链。Windows 可用带 C++ 桌面开发组件的 Visual Studio Build Tools，Linux 可用发行版的标准构建工具（例如 Debian 和 Ubuntu 的 `build-essential`）。

```sh
git clone https://github.com/Muimi272/Arxide.git
cd Arxide
```

在仓库根目录复制配置并创建数据目录。

Windows PowerShell

```powershell
Copy-Item .env.example .env
New-Item -ItemType Directory -Path data -Force | Out-Null
```

Linux shell

```sh
cp .env.example .env
mkdir -p data
```

### 2. 初始化数据并启动

```sh
cargo run --locked -- db migrate
cargo run --locked -- fetch
cargo run --locked -- features build
cargo run --locked -- serve
```

打开 [http://127.0.0.1:8080](http://127.0.0.1:8080) 浏览论文。`/health/ready` 可检查数据库和索引是否就绪。初次 `fetch` 通过 arXiv API 拉取所选分类近 7 天的更新，后续执行会从已保存的进度继续。定期更新可交给系统调度器。`features build` 用于提前生成推荐工件，省略时服务会按需构建，构建期间仍可浏览和搜索。

Cargo 依赖已下载时，可用 `cargo run --locked -- db import --input tests/fixtures/legacy/baseline/export` 代替 `fetch`，导入仓库自带的 10 篇合成论文来离线体验浏览和搜索。体验推荐时，先用 `fetch` 采集论文，扩充语料以满足推荐的词频阈值。

已有二进制包时可直接从解包目录运行 `arxide` 命令。[候选包启动步骤](docs/zh-CN/OPERATIONS.md#使用候选包)

## 使用网页

| 页面 | 功能 |
| --- | --- |
| `/` | 浏览与搜索，按更新时间筛选，切换排序或查看推荐 |
| `/inspect?pid=…` | 查看论文详情、原文和 PDF 链接、推荐词项，以及已启用的 AI 速读和缩略图入口 |
| `/profile` | 登录、管理邮箱和个人标签 |
| `/stats` | 查看论文库统计 |

本地体验标签功能时，在 `.env` 设置 `ENABLE_DEV_LOGIN=true`，重启后到 `/profile` 用开发用户名登录。给论文加标签后，在首页 **Filters and sorting** 中选择 **Saved tags**，填入标签名、用逗号分隔的多个标签或 `all`。也可以从任意论文的 **Similar papers** 查看单篇相似推荐。**SVM term weights** 展示推荐模型的词项权重。

## 常用配置

| 配置 | 用途 |
| --- | --- |
| `BIND_ADDR` | HTTP 监听地址，默认 `127.0.0.1:8080` |
| `DATA_DIR`、`DATABASE_PATH` | 数据目录和 SQLite 文件，样例为 `./data` 与 `./data/arxide.db` |
| `ARXIV_CATEGORIES` | 逗号分隔的 arXiv 分类，样例为 `cs.CV,cs.LG,cs.CL,cs.AI,cs.NE,cs.RO` |
| `ARXIDE_ENV`、`SESSION_SECRET` | 本地使用 `development`。生产使用 `production`，并配置会话签名密钥 |
| `TRUSTED_PROXY_CIDRS`、`TRUSTED_PROXY_ISSUER` | 配置生产登录使用的认证代理 |
| `LLM_ENABLED`、`ENABLE_PREVIEW_MODE` | 控制 AI 入口和凭据模式。设 `LLM_ENABLED=false` 可关闭 AI，浏览、标签、搜索与推荐仍可用 |
| `MAIL_ENABLED`、`MAIL_SMTP_*`、`MAIL_FROM` | 启用选填的 SMTP STARTTLS 推荐邮件 |
| `THUMBS_ENABLED`、`THUMBS_PDFTOPPM` | 启用按需缩略图，并指定本机 Poppler `pdftoppm` 的绝对路径 |

配置优先级为命令行参数、环境变量、配置文件、内置默认值。完整变量、代理登录要求和 `/health/live`、`/health/ready`、`/health/diagnostics` 的用途见配置和运维文档。[配置样例](.env.example) · [部署配置](docs/zh-CN/OPERATIONS.md#部署配置) · [诊断](docs/zh-CN/OPERATIONS.md#诊断日志与故障排查)

### 启用 AI 速读

两种模式均使用 OpenAI 兼容的 Chat Completions 接口，默认要求严格 JSON Schema，也可选 **JSON prompt**。提示词要求生成英文速读，字段缺少原文依据时使用固定值 `Not stated in the source`。论文详情的 **AI reading** 会标明使用的是全文、节选还是原始摘要。

- **后端模式**使用默认的 `ENABLE_PREVIEW_MODE=false`。部署方设置 `LLM_MASTER_KEY` 与 `LLM_ALLOWED_HOSTS`。管理员登录后在 `/settings/llm` 保存 Base URL、API key 和模型，登录用户可在论文详情发起速读。[凭据存储与轮换](docs/zh-CN/adr/0008-aead-credential-storage.md)
- **预览模式**设置 `ENABLE_PREVIEW_MODE=true` 和 `PREVIEW_ALLOWED_HOSTS`。访客或登录用户可在论文详情填写允许的 HTTPS Base URL、API key 和模型。刷新后可查看历史任务，继续推进时需重新填写凭据。[预览模式](docs/zh-CN/adr/0007-preview-credentials.md)

## 常用命令

表中是 `arxide` 的子命令。从源码运行时，在子命令前加 `cargo run --locked --`。

| 子命令 | 用途 |
| --- | --- |
| `serve` | 启动 Web 服务和进程内 worker |
| `db migrate` / `db migrate --check` | 应用迁移 / 核对 schema 版本和校验值 |
| `db import --input <目录> --dry-run` | 预审旧库 JSONL 导出包及对账结果 |
| `fetch` / `fetch --from <UTC> --to <UTC>` | 增量抓取 / 回填指定的 UTC 整分钟范围 |
| `index audit` / `index rebuild` | 审计 / 重建 FTS 索引。可用 `index rebuild --paper <无版本 arXiv ID>` 修复单篇 |
| `features build` | 从当前语料构建 TF-IDF 推荐工件 |
| `mail digest --dry-run` | 在本地生成推荐邮件预览，无需 SMTP |
| `thumbs build --paper <ID>` / `thumbs rebuild --paper <ID>` / `thumbs clean --paper <ID>` | 为无版本 arXiv ID 排队生成、重建或清理缩略图 |

升级或导入前用 SQLite Backup API 创建一致快照。恢复后核对 schema、外键与 FTS，并按需重建索引和推荐工件。[数据、迁移与恢复](docs/zh-CN/OPERATIONS.md#数据迁移与恢复) · [导入和快照步骤](docs/zh-CN/WORKFLOW.md#7-sqlite-migration-与数据导入)

## 开发与文档

```sh
cargo build --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

- 本地开发、接口契约及架构决策见文档索引。[文档导航](docs/zh-CN/README.md)
- 发布候选 `0.1.0-rc.1` 已通过工程验收。后续英文提示词 v2 已完成指定模型的严格 Schema 验证和独立代理质量抽检。[发布记录](docs/zh-CN/RELEASE_RECORD.md) · [阶段验收](docs/zh-CN/verification/README.md) · [性能基准](docs/zh-CN/benchmarks/README.md)

## 许可证

Arxide 使用 MIT 许可证。[LICENSE](LICENSE)
