# 阶段 8 独立验收与发布记录

[English](../../verification/phase8.md)

2026-12-11 UTC，发布候选 `0.1.0-rc.1` 冻结在 `6dfb09595bed570ae392c195c680557c71cecc39`，SQLite schema 为 v7。子代理实施修复并执行浏览器和性能复验，主代理裁决、冻结源码、校验原生包及执行迁移恢复。候选通过本轮工程验收，下表记录冻结时的验收结果。 [机器可读证据](../../verification/phase8.json) · [发布记录与后续验证](../RELEASE_RECORD.md)

## 构建及打包

| 平台 | 工具链 | workspace 测试 | ZIP SHA-256 |
| --- | --- | ---: | --- |
| Windows x64 MSVC | Rust 1.99.1 | 143 | `d90c56bf13323a97a94704bb555477831531c817deaf8b914a92576a3402c0e8` |
| Linux x64 GNU | Rust 1.100.1 | 145 | `417fed29b80086dcd14f024f8541508215d8707c3232ac7e22eedcec7cf8250e` |

两平台从冻结源码通过 `cargo fmt --all -- --check`、`cargo build --workspace --locked`、`cargo clippy --workspace --locked --all-targets -- -D warnings`、`cargo test --workspace --locked` 及六项 Python 打包单测。独立校验核对 ZIP 与逐文件校验值、版本、七份迁移、内嵌字体和 CycloneDX 1.6 SBOM。依赖边与原生目标的 `cargo tree` 逐项相符，Windows 为 236 个依赖、545 条 Cargo 边，Linux 为 237 个依赖、550 条 Cargo 边。归档验证对 Windows 文本的源码比较做 LF 规范化，ZIP、文件清单及迁移仍按原始字节核对。 [运维与打包命令](../OPERATIONS.md#候选构建与验证) · [机器可读证据](../../verification/phase8.json)

候选迭代修复了 Cargo 原生目标选择、WebKit 键盘跳转和 SBOM 的 workspace 特性误报。旧版 SBOM 在 Windows 和 Linux 分别多报 12 和 14 条依赖边。WebKit 修复前四个默认视口的首个 Tab 均跳过跳转链接，最终 Windows 包在 Chromium 和 WebKit 的八个组合中均沿 `Tab → Enter → Tab` 聚焦链接、主内容和搜索框。 [机器可读证据](../../verification/phase8.json)

## 验收门槛

| 项目 | 状态 | 证据 |
| --- | --- | --- |
| AC-001 | 通过 | 双平台干净源码门禁。最终原生包从空库完成迁移、`--check` 和 FTS 审计。缺 SMTP 和 renderer 时 readiness 与核心页面通过。 |
| AC-002、AC-102 | 通过 | 双平台测试从空库及 v1–v7 到 v7，保留历史校验值及夹具数据。正常及异常旧库夹具的 dry-run、导入和幂等重跑均符合对账。故障注入、FTS 和特征重建及快照恢复见下文。 |
| AC-003、AC-004 | 通过 | FTS 查询、执行计划、审计、重建和回滚测试通过。300 篇固定参考语料的 13 组推荐最低 Spearman 为 1.000000，平均 Top 20 Jaccard 为 1.000000。 |
| AC-005 任务与输出 | 通过 | 两种模式的 provider mock 复验成功、无 key、401/403、429、5xx、超时、无效 JSON、重复、取消、租约及 PDF 回退。关闭 LLM 后的核心流程在基准和浏览器中复验。 |
| AC-005 真实模型严格 Schema | 待验 | 本轮环境缺少可用的参考模型测试凭据。 |
| AC-005 人工质量（冻结时的标准） | 待验 | `arxide-rc-eval-v1` 已固定 210 篇分类与 108 篇忠实度样本，人工标注与盲审表在冻结时均为空。 [现行 AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-速读与分类) |
| AC-006 | 通过 | Chromium 159 与 WebKit 27.2 共四个视口，覆盖搜索、筛选、翻页、标签、详情及速读状态。原生 Chromium 200% 有效宽度为 640 CSS px，所测页面无横向溢出。61 张截图复核 SHA-256，其中 8 张目检。 |
| AC-007、AC-008 | 通过 | 合成代理的 HTTPS 会话、身份隔离、CSRF、两模式重启、凭据和状态回归通过。RustSec 零已知漏洞，`ttf-parser` 0.25.1 有停止维护提示 `RUSTSEC-2026-0192`。Gitleaks 扫描阶段 8 无发现，全历史两条记录指向同一条已核对的无效密钥单测夹具。 |
| AC-101、AC-103、AC-104 | 通过 | 抓取、增量水位、回填、取消、排序、筛选、资料和统计回归通过。Linux 全量测试覆盖实际进程取消。 |
| AC-201、AC-202 | 通过 | 最终包的本地邮件预览生成两份各 20 篇，重复队列为零。合成 SMTP 响应和 renderer 覆盖失败、重试及租约，浏览器复验缓存缩略图。阶段 7 留存实际 Poppler 渲染证据。 |

预览外发默认限时 45 秒，总请求默认限时 60 秒。HTTP mock 通过缩短超时的配置验证同一次推进返回 504 和 `result_unknown`。GitHub 同步的候选保留邮件及缩略图默认停用设置，真实模型结果和生产部署配置在实际发布记录中补齐。 [验收标准](../ACCEPTANCE_CRITERIA.md) · [阶段 6](phase6.md) · [阶段 7](phase7.md)

## 性能与容量

使用 NVMe SSD 上的 Ubuntu 24.04.5 WSL2，在 cgroup v2 中限制为 2 CPU 与 4 GiB 内存。两组语料校验值与 ADR-0010 一致。每项固定 HTTP 请求预热 3 次，计时 20 次。`6402b77` Linux 样本与最终包的 Linux 二进制经 `cmp` 及 SHA-256 确认逐字节相同。发布构建链接的 SQLite 3.54.1 复查了全部关键词、分页、详情及 AI 状态查询的执行计划。 [基准契约](../adr/0010-benchmarks.md) · [逐项数据及执行计划](../../verification/phase8.json)

| 指标 | 30,000 篇 | 100,000 篇 | 门槛 |
| --- | ---: | ---: | --- |
| 10 条固定关键词最高 HTTP p95 | 8.411 ms | 21.221 ms | ≤ 300 ms |
| 第 1、2、100 页时间排序最高 HTTP p95 | — | 1.752 ms | ≤ 150 ms |
| 论文详情 HTTP p95 | — | 0.390 ms | ≤ 100 ms |
| TF-IDF 构建及峰值 RSS | 3.041 s / 340,708 KiB | 11.303 s / 797,660 KiB | 30k ≤ 60 s / 1.5 GiB |
| 单标签 SVM 从加载工件到排序及峰值 RSS | 0.134 s / 33,236 KiB | 0.708 s / 91,392 KiB | 30k ≤ 10 s / 1.5 GiB |
| 后端提交与后端、预览状态 GET 的 p95 | 0.479 / 0.277 / 0.300 ms | — | ≤ 500 ms |

100k 并发演练在 20 个读任务与 2 个写任务下完成 100 次读取和 40 次标签写入。关联逐条一致，HTTP 5xx 为零，SQLite 完整性和外键检查通过。AI 延迟使用合成配置，23 个后端任务全部持久化并由 worker 异步处理，测试地址在出站前被拒。两个状态接口的前后数据库快照一致。实际模型响应耗时由部署环境验证。 [机器可读证据](../../verification/phase8.json)

## 迁移与回滚演练

- 正常与异常旧库夹具各导入 10 篇论文，分别报告 0 和 19 条源问题。两者均通过 dry-run 不写入、正式对账和幂等重跑，并用导入库重建 FTS 和 TF-IDF。两份 30k/100k 性能库也分别完成审计和生产特征构建。 [机器可读证据](../../verification/phase8.json)
- Windows 和 Linux 分别在第 502 条制造事务失败。已提交的第一批保留，第二批整批回滚。SQLite Backup API 的快照包含已提交 WAL，恢复至独立目录后重导得到 505 篇论文及对应 FTS 行，完整性及外键通过。两份快照及校验值均已归档。 [机器可读证据](../../verification/phase8.json)
- Linux 从阶段 5 二进制升级，核对 v5 到 v7 的业务数据、语料代次和原迁移校验值。旧构建拒绝升级后的库。恢复 v5 快照后，旧构建的 `--check`、FTS 审计和特征重建通过。快照 SHA-256 为 `8a47c5544b13cb0329e1fdfcb0a42604d46e2187f1807ebdc2f2fdc76bbf49dc`。 [机器可读证据](../../verification/phase8.json)

演练使用隔离的合成数据目录和候选包。既有实例的最终源库快照、切换后写入对账、部署密钥引用和当班责任人由真实部署流程登记。 [发布、迁移与回滚模板](../RELEASE_RECORD.md)

## 复核位置

`%LOCALAPPDATA%/Arxide/verification/phase8-6dfb095/` 保留双平台 ZIP 与 sidecar、冻结源码及 bundle、命令脚本、构建和扫描日志、迁移快照、浏览器报告与截图。性能报告原件保存在同级 `phase8-6402b77/performance/`，样本及旧版评审表保存在 `quality-arxide-rc-eval-v1/`。本轮验收原始文件的相对路径及 SHA-256 列于 `phase8-6dfb095/evidence.sha256`。 [可公开的机器可读证据](../../verification/phase8.json)
