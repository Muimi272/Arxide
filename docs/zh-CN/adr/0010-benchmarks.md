# ADR-0010：基准数据、基准命令与性能阈值

[English](../../adr/0010-benchmarks.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求建立 30,000 篇基准数据构造方式、100,000 篇增长集和可重复的基准命令，并为各基准记录输入、硬件与阈值。验收标准给出性能门槛表，并要求阶段 0 根据原型与目标部署规格校正数值，变更记录在 ADR。部署方确认按 2 vCPU / 4 GiB RAM / SSD 校准，本机原生结果只作开发对照。

## 决定

- **阈值**：阶段 0 沿用验收标准中的现有阈值，不做调整。
- **数据集构造**：真实 arXiv 论文，通过时间窗口抓取（见 [ADR-0003](0003-arxiv-ingest-constraints.md)），数据集与 manifest 放在仓库之外，仓库只记录构造命令、参数与 SHA-256。
  - 30,000 篇：`corpus-30k.jsonl`，sha256 `dbce16a3581adcfbbeae70db28453467dbae513b175446db1840748815ac5ced`，9 个窗口、18 次请求。
  - 100,000 篇：`corpus-100k.jsonl`，sha256 `0134544164eca499bd934167bdfffb3a1ab4d2eb64861265c2d1cd229166bb1b`，31 个窗口、65 次请求。
- **正确性夹具**：`tests/fixtures/tfidf/`（300 篇 + 13 组查询 + 参考输出）随仓库提交，用于词表与数值对齐，不用于性能结论。
- **基准命令**（release 构建，热缓存，进程内直连 SQLite，不含 HTTP）：
  - 构造语料：`cargo run --release -p arxide-spikes --bin dataset_build -- --out <path> --count 30000 --page-size 2000 --window-days 7`
  - FTS：`cargo run --release -p arxide-spikes --bin fts5_spike -- --input <corpus> --db <db> --report <json>`
  - TF-IDF/SVM：`cargo run --release -p arxide-spikes --bin tfidf_svm_spike -- --input <corpus> --tags <tags> --params <params> --stop-words <words> --reference <ref> --report <json>`
  - PDF：`cargo run --release -p arxide-spikes --bin pdf_spike --features pdf`
- **硬件记录**：开发机为 Intel i9-14900HX（24 核 32 线程）、31.7 GiB 内存、NVMe SSD、Windows 11、rustc 1.99.1；目标参考机为 2 vCPU / 4 GiB RAM / SSD 的 Linux 环境。
- **校准计划**：在分配 2 vCPU、4 GiB 内存的 Linux 虚拟机上复测，数据库与工件放在 SSD。阶段 3 复测 FTS，阶段 5 复测 TF-IDF 构建与 SVM 训练，阶段 8 与发布候选复测完整矩阵。有实测依据需要调整阈值时，在本 ADR 记录原值、新值与原因。

## 替代方案

- **合成语料**：构造快，但词项分布与真实摘要差异大，FTS 与 TF-IDF 结论不可靠，放弃。
- **一次性下载并提交数据集**：体积过大且含大量外部内容，改为只提交构造方式与校验值。

## 后果

- 基准语料不可提交，第三方复现需要重新抓取；抓取结果随时间变化，因此必须以 SHA-256 标识具体数据集版本。
- 开发机与目标规格差距大，本机数字只能作为上限参考，不能作为发布结论。

## 验证

开发机实测（release，热缓存，进程内，每条查询重复 20 次，报告 p95）：

| 指标 | 数据规模 | 实测 | 门槛 |
| --- | --- | --- | --- |
| 首屏关键词查询（10 条） | 30,000 | 0.24–11.0 ms | ≤ 300 ms |
| 首屏关键词查询（10 条） | 100,000 | 1.59–94.0 ms | ≤ 300 ms |
| 时间排序与翻页 | 100,000 | 0.01 ms | ≤ 150 ms |
| 论文详情加载 | 100,000 | 0.02 ms | ≤ 100 ms |
| 全量 TF-IDF 构建 | 30,000 | 3.07–3.50 s，峰值 451.5 MiB | ≤ 60 s，≤ 1.5 GiB |
| 单标签 SVM 训练 | 30,000 | 0.21–0.31 s | ≤ 10 s，≤ 1.5 GiB |

补充数据：30,000 篇导入论文、作者、分类与 FTS 文档共 5.46 秒，数据库约 222 MB；100,000 篇导入 40.25 秒，数据库约 857 MB，Rust 侧全量重建 FTS 61.78 秒。两种规模的执行计划均为 `SCAN paper_fts VIRTUAL TABLE INDEX 0:M4`。

阶段 0 原型记录仅包含开发机实测。目标规格上的阶段 3 实测见下文，并发可靠性（20 读 + 2 写）和完整 HTTP 性能矩阵在阶段 8 与发布候选验证。

## 阶段 3 FTS 基准交付

1. 提交 `benches/fts.rs`，在 Cargo 中声明 `fts` bench target 和 `harness = false`。分别以 `cargo bench --locked --bench fts -- --input <语料.jsonl> --db <新测试库.db> --report <报告.json>` 运行 30,000 篇和 100,000 篇两组。优先复用上文数据集，重建语料时记录实际 manifest 和 SHA-256。
2. 用生产迁移初始化测试库，通过共享论文写入接口装载，运行生产索引审计与重建。查询调用 `src/search/` 的生产数据访问入口，计时包括输入编译、受控 `MATCH`、BM25、过滤、分页和返回行的关联加载。查询页为首页，每页 25 条。[开发计划](../DEVELOPMENT_PLAN.md#检索与排序设计)
3. 复用阶段 0 的 10 条固定查询及筛选场景，截止时间以语料的最大 `updated_at` 减 7 天计算，固定演示标签和用户。每条查询预热后测量至少 20 次，报告 p50、p95、返回条数、错误数和同一生产查询的 `EXPLAIN QUERY PLAN`。通过条件为每条 p95 ≤ 300 ms、至多返回 25 条、无错误且计划包含 FTS5 `MATCH` 索引路径。
4. 提交命令、查询定义和可复核报告。报告注明目标 Linux 2 vCPU、4 GiB RAM、SSD、代码提交、SQLite 版本、语料 SHA-256、装载及重建耗时、主库与 WAL 大小。索引大小使用 bundled SQLite 的 `dbstat` 汇总 `paper_fts` 及其影子表。原始语料和数据库按现有约定存放在仓库外。开发机测量作为对照，目标规格报告用于阶段验收。[验收标准](../ACCEPTANCE_CRITERIA.md#性能容量与稳定性门槛)

### 阶段 3 验收结果

2026-12-10 UTC 在干净检出的 `f43d2d5b102633b50dcf2c3c9e516cf3e27e15cb` 上运行。验收机为 Ubuntu 24.04.5 WSL2，配置 2 vCPU 和 4 GiB RAM，数据库位于 NVMe SSD 上的 ext4 虚拟磁盘。使用 Rust 1.100.1 和 bundled SQLite 3.54.1。两份语料的 SHA-256 与本 ADR 记录相符。

| 篇数 | 10 条查询最高 p95 | 导入 | 全量重建 | FTS 索引大小（字节） | 主库大小（字节） | WAL 大小（字节） | 原始结果 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 30,000 | 6.29 ms | 6.997 s | 6.712 s | 131,592,192 | 212,250,624 | 134,443,872 | [JSON](../../benchmarks/phase3-fts-30k.json) |
| 100,000 | 19.01 ms | 25.961 s | 24.322 s | 427,298,816 | 794,009,600 | 507,909,512 | [JSON](../../benchmarks/phase3-fts-100k.json) |

每条查询预热一次后测量 20 次，均在 300 ms 门槛内，返回至多 25 条、错误数为 0，执行计划均包含 FTS5 `MATCH`。两组导入后和重建后审计均为 `clean`，源表与 FTS 行数相同。

阶段 3 在 Windows 和 Linux 通过格式、Clippy、构建和 workspace 测试，分别通过 96 和 97 项测试。Linux 额外通过真实进程的 `SIGTERM` 取消测试。目标规格验收还执行 `db migrate`、`db migrate --check` 与 `index audit`，验证空库升级到 schema v4 后可用。用旧版按 CRLF 校验值建库并导入合成数据后，在新版本按 LF 迁移升级，10 篇论文的 FTS 审计通过。Windows 的 502 条导入故障注入和一致快照恢复演练通过。实际 HTTPS 回填 `cs.AI` 的一分钟窗口，第一次新增 1 篇，第二次跳过 1 篇，索引审计为 `clean`。[抓取与迁移契约](../DEVELOPMENT_PLAN.md#arxiv-数据采集与更新)

## 阶段 5 生产推荐基准

在 Linux 2 vCPU、4 GiB RAM、SSD 上复用具有上述 SHA-256 的两组真实语料。用生产 FTS 基准创建库，或使用已经导入该语料的 SQLite 一致快照。取副本并通过 `DATABASE_PATH=<副本.db> cargo run --locked -- db migrate` 升级到当前 schema。在两组数据中为合成用户准备同一 `tag_llm` 及固定的正样本集合。每次发布计时从独立的测试库或未关联有效特征文件的副本开始，先准备一个空的工件目录。

```sh
cargo bench --locked --bench recommend -- --operation build --db <副本.db> --data-dir <工件目录> --report <构建报告.json> --corpus-sha256 <SHA-256> --environment 'Linux 2 vCPU / 4 GiB / SSD'
cargo bench --locked --bench recommend -- --operation train --db <副本.db> --data-dir <工件目录> --user-id <合成用户ID> --tag tag_llm --report <训练报告.json> --corpus-sha256 <SHA-256> --environment 'Linux 2 vCPU / 4 GiB / SSD'
```

- 两次命令分别在新的 release 基准进程执行。`peak_rss_kib` 来自各进程的 Linux `/proc/self/status` `VmHWM`，包含加载的 SQLite 与工件内存。构建报告要求 `built`，`operation_seconds` 包含生产 SQLite 快照读取、特征构建、写入、校验、发布和清理。
- 训练使用空模型缓存。`load_seconds` 是工件的读取和验证时间，`fit_seconds` 从 SQLite 标签及正样本集合解析后开始，包含 SVM 拟合、全语料打分、排序及权重抽取。`operation_seconds` 包含这些阶段、SQLite 标签解析，以及显式请求分数导出时的结果整理。报告记录收敛状态、迭代次数、语料代次和正样本数。
- 验收 30,000 篇构建 ≤ 60 秒，单标签训练 ≤ 10 秒，两进程各 ≤ 1.5 GiB。100,000 篇记录扩展数据。对照分数时可加 `--scores <文件.json>`，输出按 arXiv ID 排列的 `[arxiv_id, decision_score]` 原始分数对。单篇对照可用只包含该论文的标签，复用同一训练入口。
- 固定 300 篇对照运行 `cargo test --locked --lib production_features_and_svm_match_pinned_python -- --nocapture`，检查完整词表、IDF、非零分量和行范数，报告 13 组 Spearman 与 Top 20 Jaccard。[AC-004](../ACCEPTANCE_CRITERIA.md#ac-004-tf-idf-与-svm-推荐)

### 阶段 5 验收结果

2026-12-10 UTC 在干净检出的 `a3a5118815a99ed1cb91723aa4ebd5e2339063d0` 上复测。验收机为 Ubuntu 24.04.5 WSL2，分配 2 vCPU、4 GiB RAM 与 NVMe SSD 上的 ext4 虚拟磁盘。使用 Rust 1.100.1、bundled SQLite 3.54.1、schema v5 和 TF-IDF 工件格式 v1。两组语料的 SHA-256 与本 ADR 相符，均通过 v4 到 v5 升级和 FTS 索引审计。

| 论文数 | 语料代次 | 完整构建与发布 | 构建峰值 RSS | 单标签训练 | 训练峰值 RSS | 从工件加载到排序 | 原始报告 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 30,000 | 60 | 3.092 s | 332.8 MiB | 0.113 s，15 轮收敛 | 32.2 MiB | 0.157 s | [构建](../../benchmarks/phase5-30k-build.json) · [训练](../../benchmarks/phase5-30k-train.json) |
| 100,000 | 200 | 11.897 s | 779.2 MiB | 0.646 s，20 轮收敛 | 89.1 MiB | 0.783 s | [构建](../../benchmarks/phase5-100k-build.json) · [训练](../../benchmarks/phase5-100k-train.json) |

两组单标签训练均使用 `C=0.01` 和同一组 1,500 篇正样本。复现时，在固定 Python 环境用 `tools/reference/make_fixture.py --corpus corpus-30k.jsonl --out-dir <临时目录> --extra-corpus corpus-30k.jsonl --extra-tags tags-30k.json` 生成正样本集合，再按 `positives` 中的 arXiv ID 在两份测试库为合成账号建立 `tag_llm`。`tags-30k.json` 的 SHA-256 为 `21eca1aea0bf85076598c438bb749641e070fef7dafe232e13926ee66d78df74`。

用 `tools/reference/gen_reference.py` 和相同 30,000 篇语料、标签、固定参数生成 Python 参考。将生产决策分数按 arXiv ID 对齐，对相同分数取平均秩计算 Spearman，并取各查询的前 20 篇计算 Jaccard。13 组中最低 Spearman 为 `0.999265`，平均 Top 20 Jaccard 为 `0.964036`。单篇基准使用仅包含该篇的合成测试标签，网页单篇路径另通过 HTTP 和浏览器验证。[30,000 篇排序对照](../../benchmarks/phase5-reference-30k.json)
