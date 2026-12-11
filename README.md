# Arxide

Arxide 是一个以 Rust 重写 arXiv Sanity Lite 的论文发现与推荐项目。目标能力包括 arXiv 论文更新、FTS5 倒排检索、用户标签、TF-IDF + 线性 SVM 推荐、移动端界面，以及可选的 LLM 速读与主题分类。

详细阶段拆解、默认架构和技术选择见 [开发计划](docs/DEVELOPMENT_PLAN.md)。可量化的功能与发布门槛见 [验收标准](docs/ACCEPTANCE_CRITERIA.md)。日常开发、数据迁移、预览模式检查与发布切换步骤见 [工作流](docs/WORKFLOW.md)。

## 当前状态

阶段 1 建立 Rust 服务、SQLite 和签名会话基础。阶段 2 提供旧库导入与对账。阶段 3 提供 arXiv 增量抓取、历史回填和 FTS5 索引维护。

阶段 4 提供论文浏览、搜索、统计、移动端表单、个人标签及邮箱设置。

阶段 5 提供按标签和单篇论文的推荐、词项权重解释、TF-IDF 工件维护和生产基准。

- 技术决策与实测结果：[docs/adr/](docs/adr/README.md)
- 上游功能基线：[docs/reference/UPSTREAM_BASELINE.md](docs/reference/UPSTREAM_BASELINE.md)
- 阶段 0 原型：`spikes/`（不进入生产二进制）
- 配置样例：[.env.example](.env.example)
- 正确性夹具：`tests/fixtures/tfidf/`（论文、标签、参考输出）与 `tests/fixtures/ai/`（Schema v1、主题表 v1）

阶段 0 原型命令（release 构建）：

```powershell
cargo run --release -p arxide-spikes --bin dataset_build -- --out <corpus.jsonl> --count 30000 --page-size 2000 --window-days 7
cargo run --release -p arxide-spikes --bin fts5_spike -- --input <corpus.jsonl> --db <spike.db> --report <report.json>
cargo run --release -p arxide-spikes --bin tfidf_svm_spike -- --input <corpus.jsonl> --tags tests/fixtures/tfidf/tags.json --params tests/fixtures/tfidf/params.json --stop-words tests/fixtures/tfidf/english_stop_words.txt --reference tests/fixtures/tfidf/reference.json --report <report.json>
cargo run --release -p arxide-spikes --bin llm_schema_spike
cargo run --release -p arxide-spikes --bin pdf_spike --features pdf
```

TF-IDF 与 SVM 参考输出由 `tools/reference/gen_reference.py` 在固定参考环境（CPython 3.9.13 + numpy 1.21.4 + scikit-learn 1.0.1 + scipy 1.7.3 + joblib 1.1.0 + threadpoolctl 3.0.0）生成，重复生成结果逐字节一致。

## 初始化与采集

```sh
cargo run --locked -- db migrate
cargo run --locked -- fetch
cargo run --locked -- fetch --from 2026-11-01T00:00:00Z --to 2026-11-08T00:00:00Z
cargo run --locked -- index audit
cargo run --locked -- features build
cargo run --locked -- serve
```

增量抓取按分类集合保存水位，失败后从待处理窗口首页恢复。指定 `--from` 和 `--to` 时只处理给定范围。索引审计发现差异时，可在维护窗口运行 `arxide index rebuild`，或用 `--paper <无版本 arXiv ID>` 修复指定论文。抓取与索引命令的报告和退出码见[开发计划](docs/DEVELOPMENT_PLAN.md#抓取-cli-报告与退出码)。

`features build` 可在导入后预建推荐工件。`serve` 启动后检查工件，并在缺失、损坏或语料更新时自动重建。构建期间仍可浏览和搜索论文。[构建状态](docs/adr/0004-tfidf-svm.md#阶段-5-生产工件与缓存) · [生产基准命令](docs/adr/0010-benchmarks.md#阶段-5-生产推荐基准)

## 网页和登录

启动服务后访问 `/` 浏览论文，在 `/profile` 登录并管理邮箱与标签。开发环境可用 `ENABLE_DEV_LOGIN=true` 启用本地测试账号，关闭后先前的开发会话按匿名处理。

登录后在筛选面板选择 **Saved tags**，输入单个标签、逗号分隔的多个标签或 `all`。打开任意论文的 **Similar papers** 可用这一篇作为正样本。调整 **SVM C** 可改变正则化强度，列表中的 **SVM term weights** 显示模型权重，论文详情显示单篇的 TF-IDF 和 IDF。

生产环境同时配置 `TRUSTED_PROXY_CIDRS` 与 `TRUSTED_PROXY_ISSUER`。限制应用端口仅供指定代理访问，由代理先剥离 `X-Arxide-Subject`、`X-Arxide-Username` 和 `X-Arxide-Email`，再按认证结果写入配置的头。主体使用稳定标识，用户名和邮箱可省略。应用在登录入口按实际 TCP 对端校验代理，管理员名单使用同一主体标识。 [配置样例](.env.example) · [身份设计](docs/adr/0009-identity.md)

## LLM 运行模式（阶段 6）

从阶段 5 升级时，先在维护窗口执行 `arxide db migrate` 应用迁移。`serve` 持有数据目录和数据库的两个实例锁。给同一数据库切换模式时，先停服，再用新配置启动。启动时取消另一模式的未完成任务，各模式的已有结果仍由原所有者在对应模式下读取。

- `EnablePreviewMode=false` 为默认值。设置 `LLM_MASTER_KEY` 和 `LLM_ALLOWED_HOSTS` 后，管理员从 `/profile` 打开 `/settings/llm`，填写 Base URL、API key 和模型。保存会生成一版 AES-256-GCM 加密配置。使用 `LLM_MASTER_KEY_VERSION` 和 `LLM_MASTER_KEY_HISTORY` 轮换主密钥，保留已保存配置所需的版本。登录用户可从论文详情提交任务并查看进度。相同输入和配置版本的任务复用通过校验的结果。[加密存储](docs/adr/0008-aead-credential-storage.md)
- `EnablePreviewMode=true` 时，部署方通过 `PREVIEW_ALLOWED_HOSTS` 配置允许的 HTTPS 主机。访客或登录用户在论文详情填写 Base URL、API key 和模型。每次推进使用本次请求的凭据。浏览器刷新后可通过历史任务恢复进度，需重新填入凭据才能继续。默认预览任务及结果在创建后 24 小时过期。公开部署使用 HTTPS，代理、应用和 APM 禁用推进请求体及出站凭据采集。[预览模式](docs/adr/0007-preview-credentials.md)

默认输出格式为严格 JSON Schema。可在设置或预览表单显式选择 **JSON prompt**，两种格式共用输出校验。界面显示论文版本和实际使用的全文、节选或原始摘要。登录用户可保存自己的主题修订。浏览器按 `Retry-After` 继续允许重试的任务。认证失败终止任务，结果未知时页面会提示重新发起可能重复计费。每日调用与并发上限见配置样例。[接口契约](docs/DEVELOPMENT_PLAN.md#api-契约) · [配置样例](.env.example)

使用 `LLM_ENABLED=false` 可关闭 AI 入口。LLM 缺少凭据、禁用或故障时，论文浏览、用户标签、FTS 搜索与 TF-IDF + SVM 推荐照常可用。

## 邮件、缩略图与诊断

默认关闭的邮件使用 SMTP STARTTLS。配置 `MAIL_ENABLED`、`MAIL_SMTP_HOST`、`MAIL_SMTP_USERNAME`、`MAIL_SMTP_PASSWORD` 和 `MAIL_FROM` 后，web worker 会从持久队列投递。`arxide mail digest --dry-run` 不需 SMTP 且不会发送或入队。默认邮件窗是最近三个完整 UTC 日。SMTP 结果不明时不会盲目重试。完整的密钥保护、schema v7 迁移、快照恢复和故障排查步骤见[运维说明](docs/OPERATIONS.md)。

按需缩略图需要 `THUMBS_ENABLED=true` 及 `THUMBS_PDFTOPPM` 指向受控 Poppler 可执行文件。登录用户可从论文详情明确排入首页面缩略图。服务检查当前论文版本的缓存，缺失或损坏图片不会影响论文文本。管理员的运营视图位于 `/health/diagnostics`。

## 发布候选 `0.1.0-rc.1`

在干净的 Git 检出上运行打包工具。使用原生 Windows x64 MSVC 或 Linux x64 GNU Rust 工具链、Git 和 Python 3.11 或更新版本。把 `--out` 指向检出之外的目录，并将 `--commit` 替换为该候选 HEAD 的完整 SHA。 [运维说明](docs/OPERATIONS.md#候选构建与验证)

```text
python tools/release/package.py --commit <完整Git-SHA> --out <输出目录>
```

工具生成 `arxide-<版本>-<Rust-target>-<SHA前12位>.zip` 与同名的 `.zip.sha256`。核对 ZIP 的校验值后解包。Linux 用 `unzip` 保留 `arxide` 的执行权限，从解包目录运行 `./arxide --version` 及命令。Windows 可用 PowerShell `Expand-Archive`，再在解包目录运行 `./arxide.exe --version`。复制 `.env.example` 为本地 `.env` 后按运维说明准备数据目录并迁移。 [运维说明](docs/OPERATIONS.md) · [发布记录模板](docs/RELEASE_RECORD.md)

真实 provider 的严格 Schema 冒烟和人工质量抽检仍是 AC-005 的待验门槛。生产切换须通过 P0、P1 及已启用的 P2，并完成适用的迁移和回滚演练。 [阶段 8 候选验收](docs/verification/phase8.md) · [验收标准](docs/ACCEPTANCE_CRITERIA.md) · [发布工作流](docs/WORKFLOW.md#发布候选验收)

## 上游项目

本项目以 [karpathy/arxiv-sanity-lite](https://github.com/karpathy/arxiv-sanity-lite) 为功能参考，并计划保留其 MIT 许可证要求。
