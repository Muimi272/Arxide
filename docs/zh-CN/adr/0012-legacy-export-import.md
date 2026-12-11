# ADR-0012：旧版导出包与导入契约

[English](../../adr/0012-legacy-export-import.md)

- 状态：已决定（阶段 2）
- 日期：2026-12-10

## 上下文

阶段 2 要把上游旧版 `papers.db`、`dict.db` 中的论文、标签、邮箱和最近活动迁移到 Arxide 的关系表，并满足 [AC-102](../ACCEPTANCE_CRITERIA.md)。当前是全新部署，没有真实旧实例副本，因此旧库由本地合成；`cargo test --workspace --locked` 必须在没有 Python 的环境运行。

需要固定三件事：导出包的字节级格式（导入器按原始字节 SHA-256 校验）、旧账号认领映射的输入形式，以及批次边界与错误语义（决定"提交一批后失败"如何确定性复现）。

## 决定

### 工具与目录

- `tools/legacy/make_legacy_db.py`：离线生成器，用 CPython 3.9.13 与 `sqlitedict==1.7.0` 按固定上游提交的存储格式写出 `papers.db`（`papers`、`metas`）和 `dict.db`（`tags`、`email`、`last_active`）。`papers`、`tags` 的值是 zlib 压缩的 pickle，其余是普通 pickle。两份库只写入测试临时目录，不提交。
- `tools/legacy/export_legacy.py`：只读导出器，用标准库 `sqlite3` 以 `mode=ro` 打开旧库，输出导出包。
- `tools/legacy/expected_report.py`：从导出包和映射文件独立计算预期对账结果，不复用 Rust 实现。
- `tools/legacy/regen_fixtures.py`：`--check`（默认）或 `--write`，在临时目录重新生成旧库与导出包并与仓库夹具逐字节比对。
- 仓库提交 `tests/fixtures/legacy/{input,baseline,anomalies}/`：合成输入、导出包、测试身份映射与预期对账结果。真实导出包、账号映射与快照保留在受控目录。

### 导出包格式

目录包含 `papers.jsonl`、`users.jsonl`、`export_issues.jsonl`、`manifest.json`。JSONL 为 UTF-8 无 BOM、LF 换行、每行一个紧凑 JSON 对象并以换行结尾（空文件为 0 字节）。`manifest.json` 的 `format_version` 为 1，`files` 恰好列出上述三个 JSONL 文件，每项含 `name`、`records`（行数）和该文件原始字节的 `sha256`。

`papers.jsonl` 字段：`arxiv_id`（去版本号的规范 ID）、`legacy_key`、`version`、`title`、`abstract`、`submitted_at`、`updated_at`、`abs_url`、`pdf_url`、`authors`（保持原顺序）、`categories`（`code` 与 `is_primary`）。记录按 `arxiv_id` 排序且唯一。

`users.jsonl` 字段：`legacy_username`、`email`（可空）、`last_active_at`（可空）、`tags`（`name` 与 `papers`）。旧账号名取 `tags`、`email`、`last_active` 的键并集；`papers` 是规范 ID，无法解析时保留原始键。

`export_issues.jsonl` 字段：`kind`、`source`、`key`、`detail`。`detail` 是导出器写死的确定性文本，不含异常原文或路径。v1 的 `kind` 为 `corrupt_record`、`invalid_record`、`key_mismatch`、`version_mismatch`、`time_mismatch`、`missing_meta`、`orphan_meta`、`orphan_favorite`、`duplicate_canonical_id`、`duplicate_category`；`source` 为 `papers`、`metas`、`tags`、`email`、`last_active`。

导出规则：规范 ID 取记录 `/abs/` 链接中 `/abs/` 之后的部分并去掉 `v<数字>` 后缀；`updated_at`、`submitted_at` 由 `updated`、`published` 解析为 UTC；旧键、`_id` 与链接不一致时按链接导出并记 `key_mismatch`；旧时间与 `updated` 不一致时记 `time_mismatch`；两个旧键映射到同一规范 ID 时保留 `(version, updated_at)` 最大者（并列取旧键字典序最小者）并记 `duplicate_canonical_id`；`abs_url`、`pdf_url` 统一构造为 `https://arxiv.org/{abs,pdf}/{arxiv_id}v{version}`。旧 `features.p` 不在导出范围。

### 身份映射

`--identity-map <文件>` 为 UTF-8 JSONL，每行含非空字符串 `legacy_username`、`issuer`、`subject`，对应前置认证使用的身份。省略该选项等同于空映射，只导入论文和公共元数据。

预检（dry-run 与正式导入相同）拒绝：空字段、重复的 `legacy_username`、重复的目标 `(issuer, subject)`、映射文件中不存在的旧账号、已认领账号被改绑到其他身份、目标身份已被另一个旧账号认领。任一情况在写入前报错。

### 目标库变更

迁移 `0003_legacy_account_claims.sql` 新增 `legacy_account_claims`（`legacy_username` 唯一、`user_id` 引用 `users` 并唯一、`claimed_at`）。它记录旧用户名与目标 `user_id` 的绑定：重跑时复用绑定并跳过已迁个人数据，改绑在预检阶段被拒绝。

首次导入可复用目标 `(issuer, subject)` 已存在的 `user_id`：保留已有 `username` 与非空 `email`，仅在为空时补写；`last_active_at` 取较大值；标签与收藏按唯一键合并。

### 批次与错误语义

- dry-run 与正式导入都先预检整包：版本、必需文件、原始字节 SHA-256、记录数、JSONL 结构与字段值、身份映射。格式、哈希、记录数或映射非法时返回 `validation_error`（退出码 2），零批次提交。目标库的迁移与锁错误沿用现有 CLI 约定（5 与 4）。
- 论文按 `papers.jsonl` 行序每 500 条一个事务，末批可不足 500 条。目标库已有相同或更新的 `(version, updated_at)` 时跳过该记录的写入，但记录仍占原批位置。全批无变更时不开写事务。
- 每个需要写入的批次使用与后续抓取共用的语料事务，原子更新论文、关系、FTS 和语料代次。`Db::write_if_changed` 让事务内复核后确实无变更的批次不递增代次。
- 论文批次全部完成后，按 `users.jsonl` 行序处理账号，每个待认领账号一个事务写入认领记录和全部个人数据。
- `export_issues.jsonl` 中的源数据问题、未映射账号（`skipped_unmapped`）和孤立收藏逐条计入对账并继续，导入完成时退出码 0。孤立收藏指目标库与本次导入的 `papers.jsonl` 都没有的论文，dry-run 与正式导入的判定相同。
- 运行中遇到 SQLite 或文件 I/O 故障时退出码 1：当前事务回滚，已提交批次保留，报告记录失败文件、批号、行号范围（从 1 起）和已提交批数。修复后用同一包重跑，已应用的论文与已认领用户被跳过。

### dry-run

dry-run 以只读连接访问目标库（`Db::open_read_only`，所有写入入口返回错误），输出与正式导入同构的对账报告。预测值（插入、更新、跳过、差异计数、标签与收藏计数、认领动作）与正式导入一致；不同的只有尚未发生的提交：`papers.batches[].committed`、`papers.committed_batches`、`users.transactions_committed`、`corpus_generation.after`、`corpus_generation.batches_committed`，以及尚未存在用户行的 `claims[].user_id`（dry-run 为 `null`）。

### 对账报告

报告是 `db import` 唯一的 stdout 输出（结构化日志写 stderr），含 `package`、`papers`（旧论文数、插入、更新、相同跳过、更新跳过、ID/版本/时间/作者/分类差异、批次列表与已提交批数）、`users`（映射与未映射数、认领明细、`skipped_unmapped` 列表及跳过数量）、`tags`、`favorites`（含孤立收藏明细）、`emails`、`source_issues`（按 `kind` 计数）、`corpus_generation` 和 `failure`。报告不含路径、时间戳等环境相关字段，便于与预期结果逐字段比较。

### 夹具与可复现性

`.gitattributes` 为 `tests/fixtures/legacy/**` 固定 `text eol=lf`，保证检出后原始字节与清单中的 SHA-256 一致。基准场景的 `export_issues.jsonl` 为空；异常场景覆盖全部问题种类。`cargo test --workspace --locked` 直接读取夹具并用临时 SQLite 库测试导入器，不需要 Python。

### 备份恢复

备份与恢复沿用 [WORKFLOW](../WORKFLOW.md) 第 7 节的 SQLite 运维流程（`sqlite3.Connection.backup()` 快照、记录 SHA-256、恢复到新目录、`arxide db migrate --check`、核对导入前数据/外键/FTS/语料代次后重新导入），不新增 CLI 子命令。

## 替代方案

- **在 Rust 侧读取旧 pickle 库**：需要重写 pickle 与 zlib 解析并处理任意旧对象，风险高于在参考环境用 Python 只读导出。
- **导出器直接写目标库**：无法做到 dry-run 零写入与批次事务边界，也无法在导入前校验整包。
- **整包单事务导入**：失败时全部回滚，无法复现"已提交一批后失败"，备份恢复演练失去意义。
- **提交 pickle 派生的旧库夹具**：pickle 可执行，且基线文档已排除；改为提交导出包与生成器。

## 后果

- 导出包与映射文件成为长期契约，任何字段变化都必须提升 `format_version` 并同步 Rust 导入器、Python 导出器和夹具。
- 导入器的字段校验较严格（规范 ID、URL、唯一性、类型），格式漂移会在预检阶段以退出码 2 暴露，而不是产生部分写入。
- 批次大小固定为 500，夹具与故障演练都依赖这一默认值。

## 验证

- `cargo test --workspace --locked`：`legacy_import` 覆盖 dry-run 零写入、基准与异常场景的报告和状态、重跑幂等、省略映射、补迁、合并到已有身份、映射冲突与篡改预检、运行中失败回滚；`legacy_import_cli` 用 502 条合法新论文和 `BEFORE INSERT ON papers` 触发器复现第二批失败、恢复与幂等重跑。
- `tools/legacy/regen_fixtures.py --check` 重新生成旧库与导出包并逐字节比对。
- 阶段 2 另按 WORKFLOW 第 7 节执行快照恢复演练并记录结果。
