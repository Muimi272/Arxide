# Arxide 开发与发布工作流

[English](../WORKFLOW.md)

本流程用于个人开发、多人协作和公开部署。路线图阶段与具体 issue 关联，验收以 [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md) 为准。PR 和发布记录必须指出执行过的验收项及尚未通过的门槛。

查找配置、运维命令或某个阶段的实测结果，可从文档索引进入。[文档导航](README.md)

## 1. 项目初始化

### 首次检出

1. 按快速开始安装系统构建依赖，复制配置、建立可丢弃的本地数据库并启动服务。`rust-toolchain.toml` 声明稳定 Rust、`rustfmt` 和 `clippy`。[快速开始](../../README.zh-CN.md#快速开始)
2. 执行 `cargo build --workspace --locked` 和 `cargo test --workspace --locked`。运行 `cargo run --locked -- serve --help` 查看服务参数。后台 worker 随 Web 进程启动，使用同一运行模式。
3. 确认 `/health/ready` 成功、列表可以打开、已抓取或导入的论文可以通过 FTS 查到。

### 本地配置约定

- 应用模式默认为 `EnablePreviewMode=false`。本地需要验证前端凭据轮询时，通过 CLI 或环境变量显式启用 preview，不修改共享配置文件。
- CI 使用进程内模拟 provider、合成凭据和可丢弃的 SQLite 库。
- 连接真实 provider 前，核对 provider host 命中开发允许名单，并在测试结束后移除本地临时密钥。
- 运行模式、SQLite 文件路径、外部 host 白名单、LLM 限额、加密主密钥和 session secret 都来自配置层。启动日志只显示是否已设置，不显示值。

## 2. 需求拆分与计划更新

1. 每个功能 issue 关联路线图阶段和一个或多个验收编号，例如 `AC-003`、`AC-008`。
2. 描述用户行为、存储影响、失败状态、权限边界和可复现验证方法。
3. 实施中发现模式语义、SQLite schema、API 契约、缓存键、部署配置或性能门槛需要调整时，向规划负责人报告对应条款、复现证据和影响。开发计划与对应验收标准由规划负责人修订，相关实现按修订版执行。
4. 需要更换关键 crate、数据库策略、模式行为、加密格式或迁移方式时，添加 ADR，写明上下文、决定、替代方案和后续影响。
5. issue 范围应能在一个 PR 内独立验收。跨阶段功能先定义模块契约与可合并的垂直切片。

## 3. 分支与提交

- 从默认主分支创建短期分支，命名使用 `feat/`、`fix/`、`docs/`、`refactor/` 或 `test/` 加简短主题。
- 提交聚焦单一变化，使用可读的命令式摘要。schema migration、Rust 代码、测试夹具与用户文档在同一逻辑变化中提交。
- 不提交真实数据目录、生成的个人论文数据库、secret、API payload、真实邮箱清单或模型响应中的敏感内容。
- 不在功能实现中混入与任务无关的格式化、依赖升级或 UI 改版。

## 4. 每个改动的本地验证

按变更适用项运行以下检查，并把实际命令与结果附在 PR 描述中。

```text
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo run --locked -- db migrate --check
```

按受影响的模块执行专项验证。

| 改动 | 必须执行的专项验证 |
| --- | --- |
| SQL 或数据模型 | 从空库迁移、从当前 release 数据库升级、语料与代次原子提交及失败回滚、外键和约束测试 |
| arXiv 抓取 | 用模拟 transport 和固定时钟测试分类水位、回填、分页与缩窗、限流及取消后恢复，核对 CLI 的 JSON、退出码和已提交统计。见 [AC-101](ACCEPTANCE_CRITERIA.md#ac-101-arxiv-数据更新) |
| FTS 查询 | 文本解析单元测试、Unicode/短语/前缀集成测试、`EXPLAIN QUERY PLAN`、审计和重建 CLI 的 JSON、退出码与事务回滚 |
| TF-IDF 或 SVM | 固定参考语料测试、旧版输出对照、正负样本和空语料边界测试、30k 数据基准 |
| Web/API | handler 集成测试、权限/CSRF/输入校验测试、错误响应、分页与过滤组合测试 |
| 身份/会话 | 受信任代理接入、客户端身份头清理、登录、会话撤销及跨用户隔离 |
| 前端/CSS | 浏览器 smoke test、360/390/768/1280 视口截图、键盘焦点与无水平溢出检查 |
| LLM/provider/任务 | provider mock 测试、Schema 与主题表 ID 一致性、PDF 全文与节选和摘要回退、任务恢复、限流与去重测试 |
| `EnablePreviewMode` | 两种启动模式独立运行、后端加密往返与篡改检测、canary secret 泄漏扫描、缺 key 跳过和错误 key 快速失败测试 |
| 邮件 | 只用 dry-run 或 fake sender 测试，不连接生产发送服务 |

变更涉及持久化、网络请求或失败恢复时，检查现有集成测试是否覆盖成功路径和受影响的失败路径，按缺口补充用例。

## 5. PR 审查与合并

PR 描述记录交付范围和验证证据。

- 关联 issue、路线图阶段和验收编号。
- 用户可观察的行为及需要的配置变化。
- SQLite migration、数据兼容和回滚影响。
- 实际执行的检查与测试结果。
- UI 变更的桌面/手机截图或 Playwright 结果。
- LLM 变更的 provider mock、任务状态和敏感值扫描结果。
- 未完成验收项、已知限制和后续 issue。

合并前核对变更适用的 CI 门禁和验收证据。数据库变更提供升级测试，模型、提示词或 AI Schema 改动记录版本变更。审查涉及权限、凭据或跨用户隔离时核对请求和存储边界。

## 6. 两种 LLM 模式的验证

### 启动隔离

使用可丢弃数据库分别启动两个模式。进程内注入 DNS 解析器和模拟 transport，校验白名单、目标地址和请求组装，并通过模拟响应验证 provider 行为。测试替身仅在测试编译中注入。真实网络验证使用白名单内的 HTTPS 测试 provider。

### 预览轮询检查

1. 用合成凭据在浏览器验证 `POST /api/ai/preview/advance`。首次 POST 提交 `paper_id` 和 `Idempotency-Key`。后续 POST 提交 `job_id`，把最近响应中的 `next_attempt` 作为 `expected_attempt`。每次推进都在请求体中提交 Base URL、key 和模型。状态 GET 只读取当前会话或用户的任务。
2. 分别在界面和推进 API 测试缺失、`null`、空字符串和全空白 key。确认浏览、标签、FTS 检索和 TF-IDF + SVM 仍可用。直接请求返回 HTTP 200 与 `llm_skipped_no_key`。用任务表、下载和模拟调用计数验证跳过行为。
3. 让模拟 provider 返回 401 或 403，检查本次推进返回 HTTP 502 与 `invalid_api_key`，并终止自动轮询。用非法认证头值验证 HTTP 400 分支。修正输入后显式发起任务并验证成功路径。
4. 模拟并发推进、网络重发和 429，核对调用次数、所有者隔离、`next_attempt` 与 `Retry-After`。分别在派发前和派发后模拟中断，验证启动和定期维护回收过期租约。用只读 GET 读取可重试状态或 `result_unknown`，验证读请求和维护的外部调用计数为零。
5. 模拟 provider 5xx 和派发后超时，分别检查本次推进返回 HTTP 502 与 `provider_error`、HTTP 504 与 `provider_timeout`。两种情况均验证任务处于 `result_unknown` 且自动轮询结束。人工再次发起时使用新的幂等键。
6. 用响应回显测试和合成值扫描检查 SQLite 主库、WAL、应用与代理日志、tracing、指标、浏览器存储、HTML 和错误响应。检查测试报告只保留断言结果。
7. 在模拟解析器中验证 HTTPS、规范化主机、DNS 公网限制和 TLS 目标选择。分别验证超长输入、配额与重定向的错误结果，重定向用例应只看到一次出站请求。网络限制仍使用生产规则。

### 后端配置模式检查

1. 用测试管理员配置 Base URL、key 和模型，核对持久化密文、字段级 nonce 与权限。用合成的错误主密钥或缺失历史密钥版本的配置启动，确认 AI 设置报告 `llm_config_error`，核心功能可用。[ADR-0008](adr/0008-aead-credential-storage.md)
2. 用普通用户发起任务并附带不同的凭据，验证 worker 使用 SQLite 生效配置。请求预览推进路由应返回 404。用状态 GET 验证调用计数保持稳定。
3. 更新设置，确认未领取的任务使用新版本，已发出的调用可完成，旧配置待重试的任务报告 `config_changed`。模拟 401/403 后验证状态 GET 返回 `invalid_api_key`，管理员页面显示出错的配置版本。
4. 模拟 provider 5xx 和派发后超时，检查 GET 报告 `result_unknown` 和对应错误码。验证 worker 不再领取该任务。
5. 用未配置 provider 的数据库复测 `llm_skipped_no_key` 与 SVM。对同一数据库执行两次模式切换，检查后端密文和运行模式隔离。

在两种模式中各暂停一次派发前的文本准备，推进测试时钟并执行过期租约回收。继续旧尝试，确认状态更新被拒绝，模拟 provider 的调用计数保持原值。随后按该模式发起合法的新尝试，验证任务可继续。

## 7. SQLite Migration 与数据导入

### 生成夹具与导入

1. 每项 schema 变化新增单调递增 migration，不修改已发布 migration 文件。
2. 在空库和上一可用 schema 的备份副本测试升级。全新部署在临时目录离线生成合成旧库，用 `papers.db` 和 `dict.db` 测试完整链路。将合成 JSONL 与 `manifest.json` 连同测试映射和预期结果提交到 `tests/fixtures/legacy/`。日常 `cargo test --workspace --locked` 只读取提交的夹具，更新生成器、导出器或合成输入时另用 Python 重生成并核对。接管旧实例时，暂停旧服务和后台写入后，为两份源库分别创建一致快照并记录校验值。[阶段 2 开发计划](DEVELOPMENT_PLAN.md#阶段-2--数据导入与兼容迁移)
3. 只读导出器读取可信的合成夹具或源库快照，输出 JSONL 和校验清单。部署管理员另行准备 UTF-8 的 `identity-map.jsonl`，每行填写一组旧用户名与外部身份。以下示例使用测试代理的 issuer 和稳定 subject。

   ```json
   {"legacy_username":"legacy-alice","issuer":"arxide-test-proxy","subject":"alice-stable-id"}
   ```

4. 用 `arxide db import --input ./data/legacy-export --identity-map ./data/identity-map.jsonl --dry-run` 预审论文、账号归属、未映射账号与异常记录。省略 `--identity-map` 时只导入论文与公共元数据。
5. 停止目标库的 Web 与后台写入后，按下文为已初始化的目标库创建一致快照。去掉 `--dry-run` 执行导入，按 AC-102 核对 ID、版本、时间、作者顺序、分类和个人数据归属。计划补迁时，先用原导出包和更新后的映射重新 dry-run，再走同样的快照及导入流程。
6. 用 `arxide index audit` 核对 FTS，发现差异时执行 `arxide index rebuild` 后再审计。用固定词验证 `MATCH` 和语料代次，再运行 `arxide features build` 从已导入论文重建 TF-IDF 特征。

### 复现第二批写入失败

1. 在 Rust 测试的临时目录中生成 502 条合法且未入库的论文 JSONL 记录，按行排列。例如第 501 条和第 502 条为 `2401.00501` 与 `2401.00502`。包含至少一个有效映射用户，并更新临时包的记录数及 SHA-256。用 dry-run 确认预检通过。
2. 用 `rusqlite` 在临时目标库建立一个跨连接可见的 `BEFORE INSERT ON papers` 触发器，仅匹配第 502 条的 `NEW.arxiv_id`，执行 `RAISE(ABORT, 'injected import failure')`。从正常 CLI 入口正式导入。默认批大小为 500，第二批写到第二条时收到 SQLite 错误。
3. 断言退出码 1，报告指出论文批次 2。确认前 500 条已提交，语料代次只增加 1，第 501、502 条的论文、关联与 FTS 均未写入，用户批次未开始。移除测试触发器后用原包重跑，核对前批保留、后批补齐。再重跑验证无变更，测试过程只用 Rust 与临时 SQLite。

### 创建和恢复一致快照

SQLite Backup API 将主库和 WAL 中已提交的数据读入同一个快照。阶段 2 使用 Python 标准库 `sqlite3.Connection.backup()`，安装了 SQLite 命令行时也可用 `.backup`。下面的 PowerShell 示例以默认目标库路径为例。实际部署将源路径替换为 `DATABASE_PATH`，每次使用新的快照文件。

```powershell
$arxideSnapshotSource = './data/arxide.db'
$arxideSnapshotFile = './data/snapshots/pre-import.db'
New-Item -ItemType Directory -Force -Path './data/snapshots' | Out-Null
@'
import hashlib
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

source = Path(sys.argv[1]).resolve(strict=True)
snapshot = Path(sys.argv[2]).resolve()
if any(Path(f"{snapshot}{suffix}").exists() for suffix in ("-wal", "-shm", "-journal")):
    raise SystemExit("Snapshot destination has SQLite sidecar files")

with closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as reader:
    snapshot.touch(exist_ok=False)
    with closing(sqlite3.connect(snapshot)) as writer:
        reader.backup(writer)
        if writer.execute("PRAGMA journal_mode=DELETE").fetchone() != ("delete",):
            raise SystemExit("Snapshot could not switch to standalone journal mode")
        if writer.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise SystemExit("Snapshot integrity check failed")
        if writer.execute("PRAGMA foreign_key_check").fetchone() is not None:
            raise SystemExit("Snapshot foreign key check failed")

sha256 = hashlib.sha256()
with snapshot.open("rb") as snapshot_file:
    while chunk := snapshot_file.read(1024 * 1024):
        sha256.update(chunk)
print(f"SHA-256 {sha256.hexdigest()}  {snapshot}")
'@ | python - $arxideSnapshotSource $arxideSnapshotFile
if ($LASTEXITCODE -ne 0) { throw 'SQLite snapshot failed' }
```

1. 在安装测试触发器之前创建快照，记录 SHA-256 和 schema 版本。阶段 2 演练在含有导入前记录的临时库上执行，额外验证 WAL 中已提交的记录能被快照恢复。
2. 在同一临时目标库按上一节完成首次故障运行与失败断言。确认当前批回滚和第一批提交。保留原故障库用于对账，在下文恢复出的独立库中重新导入。
3. 复核快照 SHA-256 后，将快照复制为新数据目录中的 `arxide.db`。在独立终端设置 `DATA_DIR` 和 `DATABASE_PATH` 指向该目录及数据库。运行 `arxide db migrate --check` 确认 schema，并核对外键、论文、用户、标签、FTS 和语料代次均等同导入前。原库保留用于故障对账。
4. 在恢复库重新导入并验证 AC-102。实际发布回滚按第 10 节处理已开放的用户写入，使用恢复库时一并恢复匹配版本的部署主密钥，并在派生功能交付后重建索引或特征。

导入和发布操作使用互斥锁防止两个管理员并发执行。可恢复步骤记录应用级进度或使用幂等键。无法安全重试时先按已验证的快照恢复。

## 8. FTS 基准与发布候选验收

### 阶段 3 数据访问层基准

在 Linux 2 vCPU、4 GiB RAM、SSD 上，对 30,000 篇和 100,000 篇语料各执行一次 `cargo bench --locked --bench fts`。沿用 ADR-0010 的语料与固定用例，结果附 JSON 报告、实际命令、环境及数据集校验。逐条核对 10 个首屏查询的 p95、错误数和 FTS5 执行计划，同时检查导入、索引重建与审计结果。小型正确性夹具继续通过 `cargo test --workspace --locked` 执行。[基准命令与报告字段](adr/0010-benchmarks.md#阶段-3-fts-基准交付)

### 发布候选验收

发布负责人从目标提交创建候选版本，在干净环境完成：

1. 确认所有 P0、P1 验收项对应状态和证据，启用的 P2 功能也已通过。
2. 从干净检出用 `python tools/release/package.py --commit <完整Git-SHA> --out <输出目录>` 分别构建 Windows x64 和 Linux x64 候选包。核对版本、配置样例、包与 migration 校验值和 CycloneDX 依赖图。 [候选构建与验证](OPERATIONS.md#候选构建与验证)
3. 执行验收标准中的完整性能矩阵。按各行的数据规模运行检索、列表、详情、推荐、AI 请求和并发基准。
4. 执行 desktop/phone 页面回归、身份与 CSRF 回归、依赖检查及敏感信息扫描。
5. 使用合成旧版夹具进行数据迁移 dry-run、正式导入、对账、索引与特征重建和回滚演练。接管旧实例时，再对该实例的脱敏快照复验。
6. 执行一次 LLM provider mock 的限流、无 key、无效 key、超时、无效 Schema 和恢复测试。
7. 用真实 provider 和公开论文摘要验证严格 `json_schema` 请求及本地校验，按下文的流程执行质量抽检。 [AC-005](ACCEPTANCE_CRITERIA.md#ac-005-llm-速读与分类)
8. 在发布、迁移和回滚记录模板中填写运行模式、数据库备份位置及校验值、加密主密钥恢复方式、preview host 白名单、健康检查、回滚步骤和当班责任人。 [发布记录模板](RELEASE_RECORD.md#发布迁移与回滚模板)

验收报告注明代码提交、数据库 schema 版本、运行模式、基准硬件、测试数据代次、测试时间和未解决问题。未满足 P0/P1 的 release candidate 不可切换生产流量。

### LLM 质量抽检

1. 在生成前固定样本，记录样本版本、选择规则、各主分类的篇数、论文 ID 与版本以及模型输入的哈希。可选用 `arxide-rc-eval-v1` 中六个主分类各三篇的既有回归样本。[样本与输入校验值](../verification/ac005-live-prompt-v2.json)
2. 让独立评审代理依据实际输入的论文文本和主题定义给出参考标签，再提供模型输出逐篇对照。按 AC-005 记录忠实度评分与原文依据、语言及缺省标记检查、主题标签分歧。汇总分类指标时注明纳入的主题 ID 范围和零支持主题的计分方式。[逐篇记录示例](verification/ac005-live-prompt-v2.md)
3. 在发布记录登记实测提交、provider 适配器 ID、模型、提示词、Schema、主题表和样本版本，以及原始输入、输出、评分和标签记录的归档位置与校验值。引用既有结果时，核对 provider 与模型组合及实测生成链路与拟部署候选相符。

## 9. 部署与模式切换

两种模式的首版生产登录均使用受信任前置认证。由代理清除客户端身份头并写入认证结果，只允许受信任代理访问应用端口。上线前核对应用用实际 TCP 对端校验代理地址，验证匿名浏览、受信任代理登录、登出及旧会话撤销。公开预览保留匿名浏览与按会话授权的速读入口。[ADR-0009](adr/0009-identity.md)

### 部署后端配置模式

1. 将 `EnablePreviewMode=false` 明确写入部署配置。
2. 配置会话密钥。启用后端 AI 时从部署密钥系统注入加密主密钥，确认已有密文可恢复。
3. 备份并完成需要的 migration，启动 `arxide serve --enable-preview-mode false`。检查 readiness、FTS 查询和 provider 设置页。
4. 管理员通过设置页保存 provider 配置，用一篇测试论文确认提交、worker 调用和状态读取。检查脱敏的错误率、队列和数据库锁等待指标。

### 从旧版切换

1. 用快照建立候选实例和可写的隔离数据库，访问仅开放给核对人员。设置 `LLM_ENABLED=false`，暂停候选的抓取与邮件调度。对照旧版论文详情、用户标签、链接与推荐结果，搜索使用 Arxide 的 FTS 验收规则检查查询能力和相关性。
2. 暂停旧服务写入及其抓取、邮件等后台作业，留存最终一致快照。在干净的候选库上执行导出、导入、对账和特征构建。保留旧库及候选库的独立备份与校验值。
3. 确认 readiness、对账与核心流程后切换流量。先以只读流量验证公开页面，再开启标签和设置写入，按部署设置恢复抓取、邮件和 AI。记录开放写入的时间点。

### 部署公开预览模式

1. 为对外展示实例准备独立的数据目录，导入公开论文和需要的演示标签。复用原实例时先停止 `serve`，留存数据库备份，再调整启动配置。
2. 用 `arxide serve --enable-preview-mode true` 启动，设置会话密钥与实际需要的 `PREVIEW_ALLOWED_HOSTS`。已有后端配置密文留在原 SQLite 中，预览实例使用请求中的凭据。
3. 核对 HTTPS、请求体日志、缓存与限流配置。代理与客户端的请求超时应留出完成服务端推进响应的余量。
4. 按预览测试流程验证无 key、有效 key、无效 key 和限流。发布候选使用进程内模拟验证，部署后使用白名单内的测试 provider 做连通性检查，然后开放公开访问。

### 从预览切回后端配置模式

1. 停止 `serve` 并备份 SQLite，然后以 `EnablePreviewMode=false` 重启。检查属于另一模式的未完成任务已取消。
2. 使用原主密钥恢复已保存的后端配置，或由管理员保存新的配置。暂缺配置时验证 SVM 模式可用。
3. 核对预览推进入口返回 404、后台任务使用 SQLite 配置、用户只能读取当前模式授权的数据，然后恢复访问。

迁移失败时按下节恢复。配置错误先停用相应的 AI 入口，核心浏览、检索与推荐仍可提供。

## 10. 回滚、监控与事件处理

- 回滚前暂停流量写入与后台写任务，记录停写点并创建当前库的一致快照。旧构建只有在副本上验证当前 schema 的读取、写入和约束兼容后，才可直接接管当前库。其余情况恢复该构建支持的发布前快照。
- 回滚涉及快照恢复时，从当前库快照对账并转移切换后新增、更新或删除的标签、邮箱和设置。用原论文及用户映射验证转移结果，记录需要人工处理的差异。验证恢复实例的核心流程及写入一致性后再开放流量。
- 保留当前 release artifact、migration 清单、数据备份校验值、索引和模型工件代次。
- 告警覆盖 arXiv 抓取错误、FTS 审计差异、SQLite busy 超时、job 堆积、worker 心跳、provider 错误率、无效 key 数、任务重试数和邮件失败。
- 指标使用状态码、错误类别和脱敏模式作为标签。不得用用户输入、Base URL、key、邮箱或完整 arXiv 文本作为指标维度。
- 发生凭据泄露疑似事件时，先关闭对应 LLM 调用入口，轮换受影响密钥，保存脱敏日志与数据库检查报告，再评估通知和清理范围。
- 发生论文库或标签数据异常时，冻结写入，生成数据库副本和诊断报告，按最近验证过的备份恢复，再运行外键、计数、FTS 和派生工件审计。
