# Arxide 运维

[English](../OPERATIONS.md)

从源码进行本地试用时，先按快速开始准备配置和论文库。[快速开始](../../README.zh-CN.md#快速开始) · [文档导航](README.md)

## 部署配置

- 从 `.env.example` 创建 `.env`。使用其他位置时，通过环境变量 `ARXIDE_CONFIG_FILE` 指定文件。命令行参数优先于环境变量，其次是配置文件和内置默认值。默认监听 `127.0.0.1:8080`，可设置 `BIND_ADDR` 或运行 `arxide serve --bind 127.0.0.1:8081`。
- `DATA_DIR` 和 `DATABASE_PATH` 分别指向服务数据目录与 SQLite 数据库。调整目录时同步修改 `DATABASE_PATH`，或留空使用 `<DATA_DIR>/arxide.db`。预先创建数据目录并赋予服务账号读写权限。迁移、抓取和启动使用同一份配置。
- 生产实例设为 `ARXIDE_ENV=production`，由部署环境注入 `SESSION_SECRET`。密钥格式为 `kid=<base64url 密钥>`，无填充且解码后至少 32 字节。轮换时第一项签发新 Cookie，保留旧项可继续验签。生产环境的会话 Cookie 要求 HTTPS。
- 有登录需求时同时配置 `TRUSTED_PROXY_CIDRS` 和 `TRUSTED_PROXY_ISSUER`，限制应用端口仅供受信任代理访问。代理清除客户端身份头，并按认证结果写入稳定主体标识以及可选用户名、邮箱。`TRUSTED_PROXY_ADMIN_SUBJECTS` 填写同一来源的管理员主体标识。[身份与会话](adr/0009-identity.md) · [部署与模式切换](WORKFLOW.md#9-部署与模式切换)

完整配置名、默认值和取值格式见仓库配置样例。[.env.example](../../.env.example)

## 候选构建与验证

在对应原生平台用 Git、Python 3.11 或更新版本及 Rust 工具链运行 `python tools/release/package.py --commit <完整Git-SHA> --out <输出目录>`。工具从干净候选 HEAD 创建源码快照，执行 `cargo build --locked --release --package arxide --bin arxide`，核对 `arxide --version`，再在空的临时库比对嵌入 migration 与包内 SQL 的字节校验值。可用 `--target-dir` 复用同平台的 Cargo 缓存，默认取 `CARGO_TARGET_DIR` 或检出的 `target`。

每个平台产生一个 ZIP 及 `.zip.sha256`。Linux 在输出目录用 `sha256sum -c <归档名>.zip.sha256` 核对，再用 `unzip <归档名>.zip` 保留执行位。在解包目录用 `sha256sum -c SHA256SUMS` 复核文件。Windows 用 `Get-FileHash -Algorithm SHA256 <ZIP路径>` 与 sidecar 比较，再用 `Expand-Archive` 解包。归档根目录与 ZIP 同名，包含二进制、配置、文档、许可、逐文件 `SHA256SUMS`、带提交与工具链的 `VERSION.json`、带 schema 与各 SQL 校验值的 `MIGRATIONS.json` 以及 CycloneDX 1.6 `SBOM.cdx.json`。SBOM 列出该平台实际构建且从产品包可达的 Cargo 依赖和内嵌字体，crate 校验值来自 `Cargo.lock`。

发行包内附英文和中文文档。此前候选的工程验收与模型实测可查阅发布记录。[GitHub Releases](https://github.com/Muimi272/Arxide/releases) · [发布记录](RELEASE_RECORD.md) · [发布候选验收](WORKFLOW.md#发布候选验收)

## 使用候选包

核对 ZIP 的校验值后，从解包目录执行下列命令进行首次启动。升级既有实例时，先按迁移流程建立一致快照，并沿用已有部署配置。[数据、迁移与恢复](#数据迁移与恢复)

Linux shell

```sh
cp .env.example .env
mkdir -p data
./arxide --version
./arxide db migrate
./arxide db migrate --check
./arxide fetch
./arxide index audit
./arxide serve
```

Windows PowerShell

```powershell
Copy-Item .env.example .env
New-Item -ItemType Directory -Path data -Force | Out-Null
.\arxide.exe --version
.\arxide.exe db migrate
.\arxide.exe db migrate --check
.\arxide.exe fetch
.\arxide.exe index audit
.\arxide.exe serve
```

如已导入所需论文，可跳过 `fetch`。按部署修改 `.env` 后重启服务。启动后检查 `/health/live` 与 `/health/ready`，再用受信任管理员账号查看 `/health/diagnostics`。[诊断与故障排查](#诊断日志与故障排查)

## AI 运行模式

在 `LLM_ENABLED=true` 时，后端模式由管理员保存 provider 配置。设置 `ENABLE_PREVIEW_MODE=false`、`LLM_MASTER_KEY` 和 `LLM_ALLOWED_HOSTS`，再从 `/profile` 打开 `/settings/llm`，配置允许的 HTTPS Base URL、API key 和模型。轮换时设置新的 `LLM_MASTER_KEY_VERSION`，通过 `LLM_MASTER_KEY_HISTORY` 保留旧配置需要的密钥版本。[加密存储与轮换](adr/0008-aead-credential-storage.md)

预览模式设 `ENABLE_PREVIEW_MODE=true` 和 `PREVIEW_ALLOWED_HOSTS`，访客可用本次请求提供的凭据发起速读。预览任务及结果默认在创建 24 小时后过期。公开实例使用 HTTPS，并关闭代理、应用和监控系统对推进请求体及出站凭据的采集。调整模式前停止 `serve`，备份后用新配置启动。[预览凭据](adr/0007-preview-credentials.md) · [模式切换](WORKFLOW.md#9-部署与模式切换)

## 可选服务配置

完整环境变量列在仓库根目录的 [.env.example](../../.env.example)。改动配置前保留已经存在的密钥和白名单设置。邮件与缩略图默认停用。

| 配置 | 默认值 | 用途 |
| --- | --- | --- |
| `MAIL_ENABLED` | `false` | 关闭邮件领取与投递，不影响 Web、抓取或推荐 |
| `MAIL_SMTP_HOST` / `MAIL_SMTP_PORT` | 空 / `587` | SMTP 主机与端口。连接必须支持 STARTTLS，证书按操作系统 webpki 公共根验证 |
| `MAIL_SMTP_USERNAME` / `MAIL_SMTP_PASSWORD` | 空 | STARTTLS 后认证 |
| `MAIL_FROM` | 空 | 可通过既有邮箱校验的发件人 |
| `THUMBS_ENABLED` | `false` | 启用明确触发的缩略图任务 |
| `THUMBS_PDFTOPPM` | 空 | 本机 Poppler `pdftoppm` 可执行文件的绝对路径 |

邮件设置缺少任一必要字段时，core 仍启动，诊断及队列命令报告 `smtp_unconfigured`。`arxide mail digest --dry-run` 可在未配置 SMTP 时读取本机推荐工件并渲染 Askama HTML。它不入队、不建立网络连接，不在报告中写入收件人地址。渲染需要已构建且与语料代次一致的 `data/features/` 工件。无效或缺失工件可运行 `arxide features build` 重建。

SMTP 运维凭据由部署环境注入，`.env` 文件只存于受控主机。Web worker 仅在 `MAIL_ENABLED=true` 且设置完整时领取任务。`arxide mail digest --retry <job_id>` 只接受构造邮件、连接、STARTTLS 或认证阶段的确定失败。收到最终 SMTP `250` 才记为 `sent`。`lettre::send` 无法区分拒绝发生在正文传输之前还是之后，因此传输拒绝、断线、非预期响应和超时均记为 `unknown`。遇到 `unknown` 时查阅 SMTP 提供方的投递审计，确认投递状态后再安排后续窗口。

缩略图生成依赖通过绝对路径配置的本机 `pdftoppm`。Windows 使用受管理员控制的 `.exe`，Unix 文件需要设置执行位。下载边界为 25 MiB，进入 renderer 前与 AI 正文抽取共享解析并发槽，解析等待最多 5 秒。非法、零页或超 40 页的文档以固定错误码结束任务。子进程使用清理后的环境渲染第一页，上限为最长边 320 px、图像 1 MiB 和渲染 10 秒。

版本化 PNG 位于 `DATA_DIR/thumbs/<arxiv-id-sha256>/<version>.png`。启用 `THUMBS_ENABLED` 后，后端和预览模式共享公开论文的缩略图任务及缓存。生成请求由已登录用户在论文详情发起并进行 CSRF 验证。任何访问者可读取已验证的当前版本缩略图，缺失或无效的缓存返回固定 404。

```text
arxide thumbs build --paper 2401.00001
arxide thumbs rebuild --paper hep-th/9901001
arxide thumbs clean --paper hep-th/9901001
```

`build` 与 `rebuild` 仅入队，web worker 执行下载和渲染。`clean` 同时移除该规范 ID 的所有版本。缓存损坏时论文文本仍可浏览，详情提供明确重试按钮。数据目录只包含应用管理的功能子目录，不要把未校验的文件链接进缓存。

## 数据、迁移与恢复

候选 `0.1.0-rc.1` 的数据库 schema 为 v7。升级先暂停服务写入，再运行 `arxide db migrate`，以 `arxide db migrate --check` 核对。`serve` 持有 `DATA_DIR/arxide.lock` 和 SQLite 同目录的 `<数据库文件名>.serve.lock`，确保两个不同数据目录指向同一 SQLite 文件时也只能启动一个写服务。

同一个实例通常会有以下数据。

| 位置 | 内容 | 备份与恢复行为 |
| --- | --- | --- |
| `DATABASE_PATH` 与其 SQLite WAL | 论文、会话、邮箱、任务、投稿与摘要快照、AI 结果及加密 provider 密文 | 使用 SQLite Backup API 建立一致快照。不要单独复制活动数据库文件 |
| `DATA_DIR/features/` | 按语料代次校验的 TF-IDF 工件 | 可由论文和标签输入重建，建议记录校验值与代次 |
| `DATA_DIR/thumbs/` | PDF 派生 PNG | 可删除或按论文重建 |
| `SESSION_SECRET` | 签名会话密钥 | 通过部署 secret 管理恢复 |
| `LLM_MASTER_KEY` 与历史密钥版本 | AES-256-GCM 后端 Base URL 和 API key 密文 | 与数据库快照一同恢复，并保留密文中每个 `LLM_MASTER_KEY_VERSION`。历史 key 使用 `LLM_MASTER_KEY_HISTORY=版本=密钥,...` |
| SMTP 环境密钥 | 邮件认证 | 独立于数据库，单独备份并按部署策略轮换 |

备份必须使用 WORKFLOW 第 7 节的 SQLite Backup API 快照步骤，并记录快照 SHA-256、schema 版本和派生工件代次。恢复时将数据库放入新目录，保留原库副本，运行 `arxide db migrate --check`，逐步检查 `PRAGMA foreign_key_check`、论文和用户/标签计数、FTS 审计，然后执行 `arxide features build` 重建当前特征工件。标签与论文数据仍在数据库，因此 SVM 模型可重拟合。缩略图按需求重建。恢复后确认所需 LLM 历史密钥版本可解密设置，并检查受信任管理员页面 `/health/diagnostics`。

两个数据库实例的恢复目录不要同时启用写服务。备份恢复和主密钥回滚流程遵循 [WORKFLOW 第 7 节](WORKFLOW.md#7-sqlite-migration-与数据导入) 和 [回滚及事件处理](WORKFLOW.md#10-回滚监控与事件处理)。

## 邮件与 API 配额

默认邮件窗从今天 UTC 零点向前取三个完整日，写作半开 `[from,to)`。调度系统每天调用 `arxide mail digest` 时任务键为用户和 UTC 窗口，重跑相同日期不重复排队。自定义日期须一起提供且使用整秒 UTC RFC3339。

```text
arxide mail digest --from 2026-12-01T00:00:00Z --to 2026-12-04T00:00:00Z
arxide mail digest --retry 42
```

后端 LLM 使用 `LLM_DAILY_CALL_LIMIT`、`LLM_OWNER_DAILY_CALL_LIMIT` 和 `LLM_MAX_CONCURRENCY` 控制实例、用户与并发上限，默认为每日 200 次、每用户 20 次和并发 2。过度长的 PDF、节选及请求有各自固定体积上限。仅成功到达 provider 派发阶段的调用计入用量表。缩略图并发上限为 1，不对全文请求调用模型。

## 诊断、日志与故障排查

健康探针 `/health/live` 适合进程存活检查，`/health/ready` 检查数据库和 FTS 启动条件。受信任实例管理员登录后可用 `GET /health/diagnostics` 查看当前模式下的抓取状态和最后成功时间、FTS 审计/重建状态、SQLite busy/locked 次数、TF-IDF 工件和拟合状态、过去 24 小时 AI 尝试与队列、mail 队列及 thumbnail 队列。该端点只读，匿名用户和非管理员得到一致的 not-found 响应。结果不包含文件路径、上游分类完整来源、用户名、邮箱、论文内容或部署密钥。

用 `RUST_LOG=info,arxide=info` 保留固定状态与错误类别，使用 `ARXIDE_LOG_FORMAT=json` 得到结构化日志。抓取报告仍包含 CLI 需要的分页统计，但错误日志不会写 HTTP 原始响应、请求 URL、邮箱、AI 输入或 provider secret。不要为了调试直接提升 `reqwest`、SMTP、hyper、rustls 和 PDF parser 依赖的 trace 日志。

| 现象 | 检查 |
| --- | --- |
| 邮件报告 `disabled` | 检查 `MAIL_ENABLED` |
| 邮件报告 `smtp_unconfigured` | 核对 host、端口、认证账号、密码和 sender 地址。不能提供 STARTTLS 的服务器不可使用 |
| 投递 `unknown` | 不重复排队，先在 SMTP 服务查收件人与时间，再决定是否发起新业务窗口 |
| 预览提示 `features_pending` 或 `invalid_artifact` | 用当前论文库执行 `arxide features build`，确认 `DATA_DIR/features` 由服务账号读写 |
| 缩略图 `renderer_unconfigured` | 确认开关开启并设置可执行的绝对 `THUMBS_PDFTOPPM` 路径 |
| 缩略图 `pdf_page_limit` / `pdf_invalid_document` / `pdf_validation_timeout` | 查看论文版本的原始 PDF 是否可解析且有 1 至 40 页。若解析超时，可从详情显式重试 |
| 缩略图持续失败或图片 404 | 检查 `GET /health/diagnostics` 的固定状态与数据目录空间，再用 `arxide thumbs rebuild --paper <ID>` 重建 |
| AI 队列增长、provider 错误或无效 key | 检查管理员诊断的固定模式计数、尝试错误类别与实例 heartbeat。在管理员设置页验证配置版本。用量计数按 UTC 日期滚动 |
| SQLite busy/locked 增长 | 检查并发运维写入和队列积压。保留 WAL、busy timeout 和实例锁，避免在运行中直接操作数据库 |
| FTS 诊断存在 differences | 留存一致快照，再运行 `arxide index rebuild` 并使用 `arxide index audit` 验证 |

故障处置先保留原始库一致快照和发布 artifact，确认诊断与日志不包含凭据后再修复。发生密钥暴露疑虑时关闭相应入口并轮换独立部署密钥。需要恢复旧版时使用与旧版支持的 schema 一致快照，不要在被更新 schema 改写的库上直接降级二进制。
