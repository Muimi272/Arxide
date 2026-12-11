# ADR-0002：SQLite 构建与 FTS5 检索

[English](../../adr/0002-sqlite-fts5.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

验收标准 AC-003 要求 FTS5 倒排索引覆盖标题、作者、摘要和分类，支持多词、短语、前缀与 BM25 排序，查询必须参数绑定且执行计划走 FTS5 索引，索引可审计与重建。风险表指出 FTS5 编译选项可能因部署环境缺失。

## 决定

- 使用 rusqlite 0.43 的 `bundled` 特性，由 libsqlite3-sys 编译固定版本 SQLite，不使用系统 SQLite。
- `paper_fts` 为独立 FTS5 虚拟表（非 contentless、非 external content），`rowid` 等于 `papers.paper_id`，列为 `title`、`authors`、`abstract`、`categories`（列名与 `papers.abstract` 一致）；作者按 `paper_authors.position` 顺序拼接，分类按代码排序拼接。
- 分词器 `unicode61 remove_diacritics 2`，前缀索引 `prefix = '2 3'`。
- BM25 权重依次为 `8.0`、`4.0`、`1.0`、`2.0`，按 `bm25()` 升序、`updated_at` 降序、`paper_id` 降序分页。
- 用户输入不直接作为 MATCH 表达式：先限长（256 字符，超长返回 400），再由自有编译器把每个词项或短语包成双引号字面量（内部引号加倍），词末 `*` 转为前缀查询，词项之间用 `AND` 连接，最后以绑定参数传入。FTS 运算符（`OR`、`NEAR`、`^`、`title:`）因此按字面量匹配，不会注入。
- 论文、作者或分类变化时在同一事务内 `DELETE` 再 `INSERT` 对应 FTS 文档；FTS 文档内容在 Rust 侧拼接，不依赖 `group_concat` 的隐式顺序。
- 审计在会回滚的写事务中比较源表与 FTS 的行数、缺失、多余和逐行内容，并执行 `INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')`。全量及单篇重建分别在一个事务内重写和校验。JSON 报告与退出码见索引 CLI 契约。[索引审计与重建](../DEVELOPMENT_PLAN.md#索引审计与重建)
- 阶段 3 通过新迁移为作者的 `(display_name, search_name)` 查询增加非唯一索引。作者复用仍按匹配行中最早的 `author_id` 选择，导入大语料时可用索引定位候选行。
- SQL 迁移在 Git 中固定为 LF。为升级以前从 Windows 的 CRLF 检出初始化的数据库，版本 1 至 3 接受已发布文件的 LF 和 CRLF 两组已知校验值，SQLite 中已有的校验记录原样保留。版本 4 起校验文件原始字节。

## 替代方案

- **contentless FTS5**：无法直接读回文档内容做审计，放弃。
- **external content FTS5**：内容分散在多张表，维护触发器复杂，放弃。
- **系统 SQLite**：FTS5 编译选项不可控，放弃。

## 后果

- 30,000 篇规模的索引体积约 222 MB（含关系表），100,000 篇约 857 MB，需要关注磁盘预算与 WAL checkpoint 策略。
- Rust 侧全量重建 30,000 篇约 8.4 秒、100,000 篇约 62 秒，可接受但应在阶段 3 优化为批量写入。
- 排序需要临时 B-Tree（`USE TEMP B-TREE FOR ORDER BY`），这是 BM25 与附加排序键的固有代价。

## 验证

原型 `spikes/src/bin/fts5_spike.rs`，30,000 篇语料（`corpus-30k.jsonl`）：

- `PRAGMA compile_options` 含 `ENABLE_FTS5`（同时含 `ENABLE_FTS3`、`ENABLE_FTS3_PARENTHESIS`）。
- 导入论文、作者、分类与 FTS 文档共 5.46 秒。
- 10 个查询热缓存、进程内、每条重复 20 次：p95 最高 11.0 ms（`diffusion model*`），其余 0.24–10.8 ms；门槛为 300 ms。
- 时间排序分页 p95 0.015 ms，详情三查询 p95 0.009 ms。
- `EXPLAIN QUERY PLAN`：`SCAN paper_fts VIRTUAL TABLE INDEX 0:M4`；时间查询 `SCAN papers USING INDEX papers_updated_idx`；详情 `SEARCH papers USING INDEX sqlite_autoindex_papers_1 (arxiv_id=?)`。
- 恶意与边界输入（空、空白、未闭合引号、`" OR 1=1 --`、`title:foo OR bar`、`NEAR(a b)`、`^start`、`***`、超长查询）全部编译为字面量或被拒绝，无错误与注入。
- 审计：人为删除一行后 `missing_in_fts = 1`，重建后归零；`integrity-check` 通过；删除论文时 `paper_authors` 级联清理为 0 行。
- 100,000 篇语料：导入 40.25 秒，10 条查询 p95 为 1.59–94.0 ms，时间分页 p95 0.01 ms，详情 p95 0.02 ms，数据库约 857 MB；审计与重建后 `missing_in_fts = 0`、`content_mismatch = 0`。

尚未验证：2 vCPU / 4 GiB 环境下的延迟、WAL checkpoint 策略与长期写入后的索引体积（阶段 3 正式基准）。
