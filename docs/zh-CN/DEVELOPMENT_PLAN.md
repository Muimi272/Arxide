# Arxide 开发计划

[English](../DEVELOPMENT_PLAN.md)

本计划记录功能范围、实现约定与阶段退出条件。已交付功能的使用方法和验证结果分别见项目首页与阶段验收。[项目首页](../../README.zh-CN.md) · [阶段验收](verification/README.md) · [文档导航](README.md)

## 项目目标

Arxide 使用 Rust 重写 arXiv Sanity Lite，保留论文采集、论文检索、用户标签和 TF-IDF + 线性 SVM 推荐。首个版本交付移动端适配、关系型 SQLite 表和倒排检索，以及按需生成的论文速读和主题分类。用户标签、arXiv 分类与 AI 分类分别管理。

本计划以 `karpathy/arxiv-sanity-lite` 上游提交 `d7a303b410b0246fbd19087e37f1885f7ca8a9dc` 的代码为功能基线。上游 README 提及约 30,000 篇论文的实例规模。路线图将 30,000 篇作为常规回归基线，并以 100,000 篇数据集验证扩展能力。

## 默认技术决策

阶段 0 用原型验证以下默认方案，并把决定与验证结果写入架构决策记录（ADR）。

| 领域 | 默认决策 |
| --- | --- |
| 运行时 | 稳定版 Rust，Cargo workspace，生产运行时不依赖 Python |
| Web | Axum、Tokio、Askama 服务端渲染，少量原生 JavaScript 增强交互 |
| SQLite | rusqlite、内置启用 FTS5 的 SQLite、版本化 SQL migration、WAL、外键约束 |
| 搜索 | SQLite FTS5 倒排索引，BM25 排序，按需组合时间与用户标签过滤 |
| 推荐 | Rust 实现与验证 TF-IDF、稀疏向量和线性 SVM，保留 `C` 参数及类别权重行为 |
| LLM | OpenAI-compatible API 适配层，`EnablePreviewMode` 启动参数控制凭据与任务执行模式 |
| PDF | 用户触发的按需 arXiv PDF 抽取，摘要文本作为失败或不可用时的回退来源 |
| 身份 | 保留旧用户标签映射，使用签名会话与 `IdentityAdapter`。首版实现受信任前置认证，内置 OIDC 适配器留待有实际部署需求时实现 |
| 运维 | 一个 `arxide` 二进制提供 Web 与运维子命令，Web 进程内运行后台 worker |

`EnablePreviewMode` 默认为 `false`。`arxide serve` 接受 `--enable-preview-mode true|false`，环境变量为 `ENABLE_PREVIEW_MODE`。按命令行、环境变量、配置文件、默认值的优先级解析。启动后的 Web 和进程内 worker 共享同一份不可变配置，修改模式通过重启生效。公开展示部署使用 `true`，可调用的 provider 域名由 `PREVIEW_ALLOWED_HOSTS` 配置。白名单为空时，普通浏览、检索和 SVM 推荐仍可启动。

技术验证重点是 FTS5 的构建可用性、稀疏线性 SVM 的质量与速度、PDF 文本提取质量、目标 LLM 的 JSON Schema 支持，以及浏览器驱动的预览任务轮询。若验证结果要求调整 crate 或调用方式，保持模块接口和验收目标不变，并在 ADR 中记录原因。

## 功能范围

### 上游能力迁移

- 定时从 arXiv API 抓取和更新论文，保留版本号、更新时间、作者、摘要、分类和 arXiv 链接。
- 展示论文列表、论文详情、作者与摘要，支持时间排序、随机排序、页码导航和时间过滤。
- 支持关键词搜索、按标签训练的论文推荐、按单篇论文寻找相似论文。
- 支持给论文增删个人标签、删除标签、按所有标签推荐和排除已标记论文。
- 保留 TF-IDF 词项权重检查和 SVM 正负权重解释。
- 保留个人资料、邮箱设置、统计、关于页面，以及可选邮件推荐流程。
- 迁移缩略图与缓存资源的目录约定。缩略图生成作为可选后台任务，不阻塞核心读写和推荐功能。

### 新增能力

- 将移动端作为第一类界面支持，筛选器在窄屏收起，论文卡片、标签操作和分页适配触屏与键盘。
- 将论文、作者、分类、用户、用户标签和元数据写入有约束的 SQLite 关系表。
- 用 FTS5 建立论文标题、作者、摘要与分类的倒排索引，支持多词、短语、前缀和 BM25 相关性排序。
- 提供论文 AI 速读结果，包含简述、研究问题、方法、主要结果、局限和关键词。
- 按版本化主题表输出多标签分类，结果带模型、主题表和提示词版本、文本来源与生成时间。
- 用计划任务运行 arXiv 抓取与特征构建。后端模式的速读和可选邮件由 SQLite 队列调度。预览模式由浏览器串行发送推进请求，界面在等待模型响应期间显示进度。

## 目标架构

```text
src/
  main.rs                  服务启动与配置装载
  lib.rs                   提供集成测试使用的应用入口
  cli.rs                   CLI 子命令
  config.rs                环境变量、默认值和密钥装载
  web/                     路由、请求校验、会话和 Askama 页面
  domain/                  paper、user、tag、recommendation、summary 类型
  db/                      SQLite 连接、查询仓储和事务
  ingest/                  arXiv API、版本更新和速率控制
  search/                  FTS5 查询构造、过滤和结果排序
  recommend/               tokenizer、TF-IDF、稀疏矩阵、线性 SVM 与缓存
  ai/                      provider、提示词、结构校验与结果存储
  worker/                  可恢复任务的领取、重试、退避与状态更新
  mail/                    可选邮件 provider 和模板
templates/                 Askama 页面模板
static/                    CSS、JavaScript、图标
migrations/                有序、只向前的 schema migration
tests/
  fixtures/                脱敏的小型论文集、标签和模型参考结果
  *.rs                     Cargo 自动发现的 SQLite、检索、迁移与 HTTP 集成测试
```

HTTP handler 验证请求后调用领域服务。SQLite 查询使用参数绑定，数据库调用和模型训练放入有界线程池。每个连接开启外键与 `busy_timeout`，数据库启用 WAL。队列领取和状态提交使用短事务，网络请求和 PDF 抽取在事务外执行。

### CLI 契约

| 命令 | 职责 |
| --- | --- |
| `arxide serve` | 启动 Web 与进程内 worker，提供 `/health/live` 和 `/health/ready` |
| `arxide db migrate` | 按序应用 schema migration，`--check` 只读检查版本与 migration 校验值，有待执行或不兼容时返回非零状态 |
| `arxide db import --input <目录>` | 从 JSONL 导入到目标库。`--identity-map <文件>` 提供旧账号归属，省略时只导入论文与公共元数据。`--dry-run` 验证同一输入并生成对账报告，目标库保持原状 |
| `arxide fetch` | 执行一轮增量抓取，或同时传 `--from <UTC>` 和 `--to <UTC>` 回填历史数据。按抓取 CLI 契约输出 JSON 与退出码 |
| `arxide index audit` | 校验 FTS 文档与关系表的一致性，输出 JSON。通过退出 `0`，发现差异退出 `7` |
| `arxide index rebuild [--paper <arXiv ID>]` | 按源表原子重建全库或指定论文的 FTS 文档，输出 JSON。成功退出 `0`，规范论文 ID 查无记录时退出 `3` |
| `arxide features build` | 为当前语料代次构建并发布 TF-IDF 工件 |
| `arxide mail digest [--dry-run] [--from <UTC> --to <UTC>]` | 预览邮件（dry-run）或为具备 SMTP 配置的用户排队。默认覆盖最近三个完整 UTC 日 |
| `arxide mail digest --retry <job_id>` | 仅为明确的传输前失败排队，不重发成功或结果未知的投递 |
| `arxide thumbs build --paper <ARXIV_ID>` | 为论文当前版本排入按需的首页面缩略图 |
| `arxide thumbs clean --paper <ARXIV_ID>` | 清理该论文所有版本的缩略图 |
| `arxide thumbs rebuild --paper <ARXIV_ID>` | 清理旧版本并为当前论文版本排队 |

`GET /health/diagnostics` 使用已签名的实例管理员会话提供只读运营诊断。未启用或缺少可选 provider 配置不会阻止核心服务启动。

备份与恢复使用 SQLite Backup API，由运维流程独立执行。[快照与恢复步骤](WORKFLOW.md#7-sqlite-migration-与数据导入)

## SQLite 数据模型

| 表 | 关键字段与职责 |
| --- | --- |
| `papers` | 整数 `paper_id` 主键、唯一的无版本 arXiv ID、版本号、标题、摘要、提交和更新时间（UTC）、摘要页和 PDF URL |
| `authors` | 作者显示名称与检索名称，名称相同只表示共享展示值 |
| `paper_authors` | 以 `(paper_id, position)` 唯一定位作者，保留原始作者顺序 |
| `categories` | arXiv 原始分类代码及名称 |
| `paper_categories` | 论文分类关系和主分类标记 |
| `users` | 稳定用户 ID、唯一的外部身份 `(issuer, subject)`、用户名、邮箱、创建和最近活动时间 |
| `legacy_user_claims` | 阶段 2 通过新 migration 添加。旧用户名为主键，唯一 `user_id` 外键指向已确认的目标账号 |
| `sessions` | 可撤销的会话标识、关联用户或匿名会话、到期时间 |
| `tags` | 用户私有标签，`(user_id, name)` 唯一 |
| `tagged_papers` | 标签与论文关系、加入时间，复合主键避免重复收藏 |
| `instance_settings` | 实例 ID、当前语料代次和迁移、运行所需的实例级元数据 |
| `ingest_state` | 抓取源、已完成时间窗口、待处理窗口、最后成功时间与运行状态 |
| `paper_ai_results` | 论文版本、运行模式、服务端定义的 provider 适配器 ID、模型、输入来源与哈希、提示词与 Schema 版本、分类表版本、速读结果和生成时间。预览结果附所有者，后端结果附配置版本 |
| `paper_ai_label_edits` | 用户对速读结果的主题标签修订，原始模型结果单独保存 |
| `llm_provider_settings` | 当前生效的 Base URL 与 API key 加密字段、模型、配置版本和加密密钥版本 |
| `jobs` | 任务类型、运行模式、所有者、幂等键、状态、论文版本与标题摘要快照、下次执行时间和租约 |
| `ai_job_attempts` | 任务 ID、尝试编号、派发状态与固定错误码 |
| `derived_artifacts` | TF-IDF 词表与矩阵版本、语料代次、文件校验值和构建状态 |

`papers.updated_at` 等列直接承接旧 `metas` 的用途。作者、分类和标签关系使用外键，删除论文时级联清理关联。抓取、导入和删除共用语料写入事务，在事务内更新论文、关联与 FTS 文档。论文成员或 TF-IDF 输入发生变化时，在该事务内递增语料代次。核心索引包括 `(updated_at DESC, paper_id DESC)`、用户标签和标签论文反向查询、任务模式与到期时间。键值迁移与导入的对账独立记录。

`llm_provider_settings` 的 Base URL 和 API key 在默认后端模式下用 RustCrypto `aes-gcm` 0.11（AES-256-GCM）分别加密。每个字段每次加密生成新的随机 nonce，关联数据绑定实例 ID、字段名与密钥版本。密文格式与轮换规则按 ADR-0008 执行，主密钥由部署系统经 SQLite 之外的渠道注入。审计只记录配置版本、密钥版本、操作者和变更时间。[ADR-0008](adr/0008-aead-credential-storage.md)

`serve` 在本地 SQLite 数据目录持有进程级实例锁，同一数据库仅由一个 `serve` 实例执行任务。抓取和特征构建可作为独立 CLI 运行，使用各自的任务锁及 SQLite 事务。速读任务读写按运行模式过滤，worker 仅在后端模式领取后端速读任务。切换模式时，同一数据库中属于另一模式的未完成 AI 任务标记为 `cancelled`，原有结果仍受模式与所有者约束。

任务查询、推进和取消校验所有者及运行模式。后端模式下可复用实例级速读结果，私有任务状态和个人修订按用户授权。预览结果以用户 ID 或服务端生成的匿名会话 ID 隔离，仅在预览模式中可读。预览记录默认保留 24 小时，部署可调整，清理时一并移除关联的中间产物。

TF-IDF 构建从同一个 SQLite 读快照读取语料与代次，生成带代次的不可变稀疏矩阵文件，SQLite 保存格式版本、语料代次和校验值。构建完成后先把校验通过的临时文件改名到同卷最终路径，再在确认代次仍为当前值的事务中切换活动指针。构建中若语料前进，已有请求可读完它们持有的旧工件，计划任务构建新代次。新推荐请求仅使用与请求代次匹配的工件。构建缺失或校验失败时界面显示准备状态，列表和 FTS 检索可用。

## arXiv 数据采集与更新

- 使用 HTTPS Atom API。默认采集上游六个分类 `cs.CV`、`cs.LG`、`cs.CL`、`cs.AI`、`cs.NE`、`cs.RO`，部署可配置。两种抓取方式共用 `Fetch` 任务锁和请求节流，单连接且请求间隔至少为 `ARXIV_MIN_INTERVAL_MS` 与 3000 毫秒中的较大值。对 429 遵循 `Retry-After`，网络瞬时错误使用有界退避。[arXiv API 使用条款](https://info.arxiv.org/help/api/tou.html) · [ADR-0003](adr/0003-arxiv-ingest-constraints.md)
- 从 `/abs/` 后的完整路径解析规范 arXiv ID 和版本后缀，覆盖序号为四位、五位以及含斜杠的历史 ID。将 Atom 日期解析为 UTC。按无版本 ID 幂等写入，版本较高时更新，版本相同时仅接受更新时刻更晚的记录。标签和用户关联以 `paper_id` 维持。

### 增量窗口与历史回填

- 从 `ARXIV_CATEGORIES` 按逗号拆分，去除首尾空白和空项，保留分类代码的大小写，去重并按 ASCII 升序排列。每项须符合 `^[a-z][a-z0-9-]*(\.[A-Za-z0-9-]+)?$` 的单一分类代码格式。集合为空或代码格式非法时退出 `2`。用 `arxiv:cat:` 加逗号连接的代码作为 `ingest_state.source`，例如 `arxiv:cat:cs.AI,cs.LG`。同一集合共用一行，添加或删除分类后使用独立水位。两种抓取方式用这组代码构建 `cat` 查询，报告使用相同的 `source` 格式。
- `arxide fetch` 启动时把当前 UTC 时间向下取整到分钟作为本轮上界。首次抓取该上界之前的近 7 天。随后从 `completed_window_end` 开始补齐至本轮上界，相邻窗口回读上一分钟。若已有待处理窗口，先使用保存的实际边界从 `start=0` 重读，再处理后续窗口。完成水位已达到或超过本轮上界且无待处理窗口时，本轮计数为零。仅当已保存的 `pending_window_end` 严格晚于本轮上界时触发 `clock_before_pending_window`，在首次网络请求前结束本轮。时钟追上待处理上界后按保存的边界恢复。
- `arxide fetch --from 2026-11-01T00:00:00Z --to 2026-11-08T00:00:00Z` 回填 `lastUpdatedDate` 位于 `[from, to)` 的论文。两个参数必须同时提供，采用整分钟 UTC RFC3339，要求 `from < to`，`to` 至多为当前整分钟。回填单独运行，读写论文与索引，增量 `ingest_state` 仅由无参数抓取更新。回填中断后用相同命令幂等重跑。
- 增量持有 `Fetch` 锁后将 `state` 置为 `running`。每个窗口首次请求前写入 `pending_window_start`（计入回读的实际下界）及 `pending_window_end`（排他的上界）。有待处理窗口时，逻辑下界取 `completed_window_end`，首次增量尚未有水位时取 `pending_window_start`。进程被强制终止留下 `running` 时，新持锁者也按已持久化边界恢复。
- 确认窗口全部页面已落库后，在同一短事务写入该逻辑窗口的 `completed_window_start` 和 `completed_window_end`、清除待处理边界并更新 `last_success_at`。经分页校验确认的空窗口也完成此提交。整轮成功（含零条的空跑）置为 `idle`，运行失败置为 `failed`，按信号取消置为 `cancelled`。即使终态写入受 SQLite 故障阻断，恢复仍以最后已提交的完成水位和待处理边界为准。`updated_at` 在每次状态行写入时更新，SQLite 中的时间字段使用 UTC Unix 秒。

### 窗口缩分与分页校验

- 两种方式都从旧到新处理跨度至多 7 天的逻辑窗口 `[L, U)`。实际下界 `A` 为 `L` 减一分钟，首次增量和回填分别以其原始起点为下限。arXiv 查询使用含端点的整分钟 `A` 和 `U`，本地按 Atom `updated` 保留 `[A, U)`。每页请求 `max_results=1000`、按 `lastUpdatedDate` 降序，`start` 从 `0` 开始，最大为 `9000`。
- 对 HTTP 200 响应先解析完整 Atom feed，再校验单条论文内容及分页。三个 OpenSearch 字段 `totalResults`、`startIndex`、`itemsPerPage` 各须出现一次且能解析为非负整数。令 `T = totalResults`、`S` 为本次请求的 `start`、`N` 为过滤和去重前的 Atom `entry` 数量。要求 `startIndex == S`、`itemsPerPage == 1000`，并且 `S < T` 或 `S == T == 0`。接着校验 `N == min(1000, T - S)`，且同一查询窗口的后续页面 `T` 与首页相同。任一条件不满足即为分页矛盾。通过全部条目校验及下述容量检查后，过滤并提交页面。`S + N == T` 时完成窗口，覆盖空首页、短末页与满末页。`S + N < T` 时以 `S + N` 为偏移请求下一页。
- 在范围过滤前检查当前窗口这次扫描见过的规范无版本 arXiv ID。同页或跨页出现重复 ID 均为分页矛盾，因为上游结果变化可能使重复条目挤掉其他条目。重新从首页扫描或切换子窗时清空本次扫描的 ID 集合。相邻窗口回读和目标库已有论文按版本与更新时间比较处理。
- 仅合法的首页可触发缩窗。当该页 `T > 10000` 时，丢弃探测页及其计数。若逻辑跨度为 `d` 个整分钟且 `d >= 2`，取 `M = L + floor(d / 2)` 分钟，先处理 `[L, M)`，再处理 `[M, U)`。较早子窗沿用 `A`，增量在请求前以 `[A, M)` 更新待处理边界。每个子窗都从 `start=0` 开始并独立验证总数，较晚子窗按原回读规则计算下界。当前逻辑跨度已是一分钟且其首页仍报告超限时，以 `window_too_large` 结束本轮。余下范围可从已完成水位继续生成。
- 增量每完成一个实际分页处理的子窗，就执行窗口完成事务。若 `[L, M)` 直接处理完毕，立即提交 `completed_window_start=L`、`completed_window_end=M`、清除该待处理窗口并更新 `last_success_at`，然后才保存及请求较晚子窗。若较早子窗继续二分，其已完成子窗各自提交水位，完成至 `M` 后再进入较晚子窗。两次窗口操作之间保持 `running`。若此时进程退出且尚未保存较晚子窗，续跑从水位 `M` 继续并回读一分钟。若较晚子窗已保存，续跑从其首页开始。取消遵循水位推进事务的提交边界。
- 在一个语料事务内处理一页已校验的条目及对应 FTS 文档。每条原始条目在正常处理的页中对应一次新增、更新或跳过。范围外条目以及因版本或更新时间比较被忽略的条目计入跳过。页面事务提交后累计计数，语料发生变化时更新特征代次。部分页面已提交的窗口从首页重读，已应用的版本通过相同比较规则跳过。

### Atom 条目校验

对 XML 合法且根元素为 Atom `feed` 的响应，逐条校验其直接子元素 Atom `entry`。任一条目违反以下规则时报告 `invalid_atom_entry`，当前页整页在写入前失败，范围外条目也参与校验。

- `id`、`title`、`summary`、`published` 和 `updated` 各恰好出现一次。标题和摘要折叠空白后须非空。
- `id` 是 HTTP(S) URL，主机为 `arxiv.org` 或 `export.arxiv.org`，使用默认端口，路径为 `/abs/<论文 ID>` 并可带版本后缀。用户信息、查询参数和片段均须为空。复用阶段 2 的规范 ID 校验规则，保留历史 ID 中的归档名与斜杠。显式版本后缀由 `v` 加十进制数字组成，值为可存入 SQLite 的正整数，缺省取 `1`。由解析结果生成 HTTPS 摘要页与 PDF 链接。arXiv 通过 Atom 条目返回的 `/api/errors` ID 在此校验中失败。
- `published` 和 `updated` 须为带时区的有效 RFC3339 时间，接受 `Z` 与数字偏移。`updated` 须等于或晚于 `published`，SQLite 保存换算后的 UTC Unix 秒。
- 作者与分类列表允许为空。出现的每个 `author` 须有一个折叠空白后非空的 `name`，保留作者顺序。`category` 和 `arxiv:primary_category` 的 `term` 须符合分类代码语法，重复分类代码合并。显式主分类最多出现一次，且须在该条目的分类中。缺省主分类时按 ASCII 升序取第一个分类，空列表保留无主分类。

XML 截断、结构解析失败和根元素错误使用 `invalid_atom_xml`。OpenSearch 数值与计数错误、同次扫描重复的规范论文 ID 使用 `invalid_pagination`。通过校验的条目再按窗口与版本规则决定是否计入 `skipped`。

### 抓取 CLI 报告与退出码

参数和配置验证、迁移检查、获取 `Fetch` 锁及打开数据库完成后进入抓取阶段。抓取结束时 stdout 输出一个 UTF-8 JSON 对象及末尾换行，日志和诊断写 stderr。启动检查失败仅在 stderr 输出诊断，参数或配置错误退出 `2`，锁冲突退出 `4`，迁移错误退出 `5`，其他启动 I/O 或数据库故障退出 `1`。

| 字段 | 值 |
| --- | --- |
| `report_version` | 整数 `1` |
| `mode` | `incremental` 或 `backfill` |
| `source` | 规范化后的分类集合键 |
| `status` | `completed`、`failed` 或 `cancelled` |
| `requested_range` | 本轮计划覆盖的逻辑范围，使用带 `from` 和 `to` 的对象表示左闭右开区间。两个时间字段均为整分钟 UTC RFC3339（`Z`）。增量取逻辑起点和本轮固定上界，回填取 CLI 参数。无待处理范围的空跑或失败时尚未确定有效范围取 `null` |
| `completed_window_end` | 本轮结束时已持久化的增量水位，单个整分钟 UTC RFC3339 字符串（`Z`）。尚无水位或回填取 `null` |
| `pending_window` | 本轮结束时已持久化的待处理实际范围，格式同 `requested_range`。无待处理窗口或回填取 `null` |
| `inserted`、`updated`、`skipped` | 本轮已提交页面累计的非负整数。空跑均为 `0` |
| `error` | `failed` 时为对象，含 `code`、`window`、`page_start`、`retry_after_seconds`。`window` 是出错的实际范围，格式同 `requested_range`。`page_start` 是整数查询偏移，从 `0` 起。`retry_after_seconds` 是终止于 429 时按 ADR-0003 计算的整数秒数，包含采用默认值的情况。后三项不适用时各取 `null`。`completed` 和 `cancelled` 时整个 `error` 取 `null` |

| 结果 | 退出码 | `error.code` |
| --- | --- | --- |
| 成功完成，含空跑 | `0` | — |
| 逻辑跨度已是一分钟且查询仍超限 | `1` | `window_too_large` |
| XML 解析失败或根元素并非 Atom feed | `1` | `invalid_atom_xml` |
| Atom 条目无效 | `1` | `invalid_atom_entry` |
| 分页矛盾 | `1` | `invalid_pagination` |
| 429 要求等待超过 300 秒 | `1` | `retry_after_too_long` |
| HTTP 错误不可重试，或 HTTP 与传输错误耗尽重试 | `1` | `arxiv_request_failed` |
| 待处理窗口上界晚于本轮上界 | `1` | `clock_before_pending_window` |
| 其他运行时错误 | `1` | 现有 CLI 运行错误码 |
| 信号取消 | `130` | — |

抓取错误报告包含截至出错前已提交的统计。增量失败保留完成水位与当前待处理窗口，续跑从该窗口首页开始。回填重跑使用原来的 CLI 时间范围。429 等待和重试按 ADR-0003 执行。[ADR-0003](adr/0003-arxiv-ingest-constraints.md)

`clock_before_pending_window` 报告使用 `mode=incremental`、`status=failed`、规范 `source` 及 `report_version=1`。`requested_range` 为 `null`，`completed_window_end` 取原水位或 `null`，`pending_window` 与 `error.window` 都取保存的实际边界。`inserted`、`updated`、`skipped` 均为 `0`，`error.page_start` 和 `error.retry_after_seconds` 均为 `null`。退出 `1`，stderr 记录本轮上界和待处理上界。增量状态写为 `failed`，保留两组窗口边界与 `last_success_at`。

### 抓取取消与恢复

- 沿用 Tokio 信号监听。Ctrl+C 和 Unix `SIGTERM` 都触发同一个取消令牌，等待限流、重试退避和请求或响应读取时通过 `select!` 响应取消。开始页面写入或水位推进事务前检查令牌。取消后，让已开始的短事务按正常结果提交或回滚，再写入取消终态并输出报告。
- 取消时报告 `cancelled` 和已提交统计，CLI 退出 `130`。末页事务已提交时将其纳入计数。若推进水位的事务尚未开始，保留待处理边界和原水位，续跑从首页开始。若该事务已提交，保留新水位并按其恢复。被强制终止后，下一次调用也以已提交的边界恢复。

## 检索与排序设计

`paper_fts` 是以 `paper_id` 为 `rowid` 的 FTS5 虚拟表，内容包含标题、按顺序拼接的作者、摘要和分类。使用 `unicode61` 去除常见重音变体，配置适合短前缀的索引。普通多词查询按 AND 匹配，支持双引号短语及词末 `*`，原始输入经限长、语法编译和绑定参数后传给 `MATCH`。BM25 初始权重依序为 `8.0`、`4.0`、`1.0`、`2.0`。SQL 对 FTS 命中组合时间过滤和 `skip_have`，再按 BM25 升序、更新时间降序和 `paper_id` 降序分页。

论文、作者或分类变化时重写对应的 FTS 文档。常规关键词查询由 `MATCH` 命中驱动，SQL 取出目标页论文，再批量加载展示用关联数据。

主页保留 `rank=time|random|search|tags|pid`、`q`、`tags`、`pid`、`time_filter`、`skip_have`、`page_number` 和 `svm_c`。非空 `q` 优先选择关键词检索，默认每页 25 篇。`time_filter` 基于更新时间按天筛选，`tags=all` 表示当前用户所有标签的并集。随机列表带分页种子，语料和筛选相同的情况下保持页间顺序。`/inspect?pid=...` 进入论文详情的权重检查区。上游子串检索的匹配与排序由上述词项、短语和 BM25 规则取代。[上游列表和排序参数](https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/serve.py)

### 索引审计与重建

| 入口 | 标准输出 | 退出码 |
| --- | --- | --- |
| `arxide index audit` | 一个 JSON 对象。`status` 为 `clean` 或 `inconsistent`，含 `papers`、`fts_rows`、`missing_in_fts`、`extra_in_fts`、`content_mismatch`、`integrity_check`（`ok` 或 `failed`）和 `samples`。`samples` 以三个差异计数字段命名，每个数组最多 20 个升序 `rowid` | `0` 全部通过，`7` 检出差异或 FTS5 虚拟表损坏 |
| `arxide index rebuild` | 成功时输出一个 JSON 对象。`status` 为 `rebuilt`，`scope` 为 `all`，并报告 `rebuilt_rows` 与 `elapsed_ms` | `0` 事务提交成功 |
| `arxide index rebuild --paper <arXiv ID>` | 同上，`scope` 为 `paper`，并报告 `arxiv_id` | `0` 事务提交成功，`2` ID 格式无效，`3` 规范 ID 查无记录 |

SQLite 或 I/O 等操作错误退出 `1`，配置、锁、schema 错误沿用现有 CLI 的 `2`、`4`、`5`。成功报告及检出审计差异的报告使用 stdout，日志与执行错误使用 stderr。FTS5 `integrity-check` 报告 `SQLITE_CORRUPT_VTAB` 时计为审计差异，其余执行错误沿用操作错误约定。

审计在同一个 SQLite `BEGIN IMMEDIATE` 事务内比较源表与 FTS 文档，并执行 `INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')`。该检查使用 SQL 写入口，审计结束时回滚事务。全量重建从关系表重写索引并在同一事务校验后提交。单篇重建接收无版本 ID，重写并核对目标文档后提交。执行失败时回滚。两条命令使用已迁移的库，在维护窗口执行。重建仅写索引表，使用普通 SQLite 写事务。语料代次由论文内容写入事务管理。[ADR-0002](adr/0002-sqlite-fts5.md)

## 页面与移动端

主页保留首屏搜索框、近期论文列表和排序入口。窄屏以单列展示论文，筛选项用带标签的折叠区域承载。时间和推荐筛选随分页保留，浏览器返回上一页时恢复 URL 中的选项。卡片支持查看原文、查看相似论文、编辑标签和进入速读。长标题、分类和公式可换行，缩略图使用受限宽度。

论文详情先展示 arXiv 原文摘要，其下展示词项权重和 AI 速读状态。缺少 key、排队、运行、错误与成功各有对应状态，提交反馈通过可访问的实时区域播报。核心搜索、分页和标签表单可用普通链接及服务端渲染表单，预览轮询用原生 JavaScript。测试覆盖 360 px 窄屏、平板、桌面、键盘与浏览器缩放。

`/profile` 承载登录、登出与邮箱设置，`/stats` 通过时间索引统计，`/about` 说明检索、推荐与速读来源。匿名访客可浏览公开论文并使用预览速读，使用实例付费凭据提交后端模式速读需要登录及配额控制。表单变更走 POST 与 CSRF 校验。

首版生产登录使用受信任前置认证。代理清除客户端传入的身份头，再根据认证结果写入身份头。应用端口仅允许受信任代理直连，应用按实际 TCP 对端地址校验配置的代理地址段。登录入口用 `(issuer, subject)` 识别账号并签发会话，管理员角色由部署映射。登出撤销 Arxide 会话并清除 Cookie，用户可从登录入口重新建立会话。阶段 1 交付 `IdentityAdapter` 与会话骨架，阶段 4 完成代理接入与登录、登出、CSRF、跨用户隔离验收。内置 OIDC 适配器可在以后通过同一接口接入。[ADR-0009](adr/0009-identity.md)

## TF-IDF 与 SVM 兼容策略

初版以标题、摘要和作者拼接为语料。复现上游小写化、Unicode 重音清理、英文停用词和 `(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b` 词项边界。使用词和二元词组、最多 20,000 个特征、`min_df=5`、`max_df=0.1`，按 `1 + ln(tf)` 和 `1 + ln((1 + N)/(1 + df))` 计算权重，再做 L2 归一化并保存稀疏向量。小语料导致阈值无交集或有效词表为空时返回显式状态。测试夹具可配置阈值，生产默认参数随工件记录版本。

线性 SVM 使用选定标签的论文并集或指定单篇作为正样本，当前特征代次中的其余论文作为负样本。保留 `class_weight=balanced`、L2 正则、平方 hinge、截距、默认 `C=0.01`、收敛阈值 `1e-6` 和最多 10,000 次迭代。按决策分数降序排序，以 `paper_id` 打破平局。显示分数按上游乘以 100，解释面板展示最多 40 个高权重和 20 个低权重词项。候选时间和已标记过滤在训练样本选择之后应用。

阶段 0 固定旧版 Python、scikit-learn、语料、标签和参考输出，阶段 5 对照验收。比较词表、IDF、非零向量值、决策分数与 Top 20 重合率。模型及分数缓存键包含特征代次、用户或单论文作用域、正样本集合、标签修订号和 `C`。时间、已标记与分页条件在每次查询时应用。标签变更刷新受影响的缓存，语料变化调度新代次构建。

## LLM 速读与分类设计

用户从论文卡片或详情页主动触发速读。任务绑定提交时的论文版本，按规范论文 ID 和版本生成 arXiv PDF 地址。两种模式共用文本准备流程，单次模型调用同时生成摘要和分类。界面显示论文版本和实际输入来源，旧结果继续标注其来源版本。

| 来源 | 输入选择 |
| --- | --- |
| 全文 | PDF 符合下载与抽取上限，完整的可用正文能放入模型输入预算 |
| 全文节选 | 正文可用但全文超出预算。保留该版本的标题、原始摘要与正文前段。宽松识别方法和结果标题，优先选取附近的正文段落。对应标题缺失时从正文中段或后段补选。选中的正文按原文顺序去重拼接，控制在输入预算内 |
| 原始摘要 | 获取失败、超过下载或页数上限、抽取失败或无可用正文，或者输入预算只能容纳该版本的标题与摘要 |

正文节选在本地完成。计算论文输入额度时，为提示词、请求封装和模型输出预留空间。标题与摘要本身超出可用额度时，任务报告输入预算错误。预览模式的 PDF 准备和模型调用共用推进请求的截止时间，PDF 准备超过其子预算时走原始摘要路径。具体段落选择与下载限制见 ADR-0005。[ADR-0005](adr/0005-pdf-extraction.md)

采用 ADR-0006 的 JSON Schema v1 和主题表 v1，阶段 6 从现有夹具接入。主题表有 24 个主题与保留项 `unclassified`。提示词、Schema 的 `labels` 枚举和服务端校验使用同一组 ID，结果保存所用主题表版本。速读字段为 `tl_dr`、`research_question`、`method`、`key_findings`、`limitations`、`keywords` 与 `labels`。提示词 v2 使用英文。字段缺少原文证据时使用独立值 `Not stated in the source`，无匹配主题时使用 `unclassified`。默认适配 OpenAI-compatible Chat Completions，支持结构化输出的模型使用 Schema 约束，其余模型用 JSON 提示并接受同一校验。只保存经过结构、长度与主题表校验的内容。论文正文作为数据交给模型，模型调用无工具权限。人工修订单独存储，搜索和推荐仍以论文原文与个人标签为输入。[ADR-0006](adr/0006-llm-provider-schema.md)

### API 契约

| 入口 | 行为 |
| --- | --- |
| `POST /api/ai/jobs` | 后端模式提交论文 ID 与速读选项并入队，正常返回 HTTP 202 与任务 ID。未配置 key 时返回 HTTP 200 与 `llm_skipped_no_key` 且不创建 job。预览模式返回 404 |
| `POST /api/ai/preview/advance` | 预览模式随请求体接收 `base_url`、`api_key` 和 `model`。首次以 `paper_id` 创建并推进，后续以 `job_id` 与 `expected_attempt` 推进。后端模式在解析请求体前返回 404 |
| `GET /api/ai/jobs?paper_id=…` | 列出当前会话或用户在当前模式下的任务，用于页面刷新和请求断开后的恢复 |
| `GET /api/ai/jobs/{id}` | 校验会话、所有者和任务模式，读取状态与可见结果。该接口只读 |
| `POST /api/ai/jobs/{id}/cancel` | 所有者停止任务后续调度。已发出的 provider 请求可能已被计费 |

首次请求使用浏览器为当前操作生成的随机 `Idempotency-Key`，以模式、所有者与该键建立唯一约束。相同操作的重发读取原任务状态，复用该键提交不同论文或公开选项返回 409。后续推进通过 SQLite 条件更新领取当前尝试，重复或过时请求返回最新状态，执行中返回 HTTP 202。状态读取接口只查询数据，跨所有者或跨模式访问返回 404。响应含 `status`、可选 `job_id` 和受控 `error.code`。可继续尝试的预览任务在推进与状态响应中返回 `next_attempt`，浏览器将它作为 `expected_attempt` 发送。等待重试或限流时附 `Retry-After`。

### `EnablePreviewMode=false` 后端配置模式

- 实例管理员在 `/settings/llm` 提交 Base URL、API key 和模型。服务端验证输入并将完整配置作为新版本原子写入 SQLite。页面只显示模型、配置版本、更新时间和凭据状态。缺少加密主密钥时拒绝保存。预览模式停用此设置入口。
- 用户从网页提交论文和任务选项。普通任务入口忽略附带的 provider 配置，预览推进入口不启用。worker 轮询 SQLite 队列，领取任务后读取和解密当前生效的设置，自行调用 provider。状态 GET 只读取结果。提交成功后网页轮询到任务的终态，包括成功、跳过、失败、取消和 `result_unknown`。
- 每个任务首次领取时确定配置版本。尚未领取的任务使用当前配置，已经发出的调用可返回，旧任务在配置变更后需要重试时标为 `config_changed`，用户可重新发起。文本准备后按论文版本、实际输入哈希、来源、配置版本、模型、提示词、Schema 和主题表版本归并生成并复用成功结果。
- 后端未配置 key 时提交接口返回 HTTP 200 与 `llm_skipped_no_key`，不创建 LLM job，页面提示联系管理员并保留 TF-IDF + SVM 推荐。配置损坏或无法解密时报告 `llm_config_error`，不创建 job，核心服务继续启动并可用。
- provider 返回 401/403 时，worker 将任务置为 `failed_invalid_credentials` 并终止该任务，后续状态 GET 返回状态及错误码 `invalid_api_key`。管理员设置页显示对应配置版本的认证失败状态。更新配置后可重新创建任务。

### `EnablePreviewMode=true` 浏览器驱动预览模式

- 登录用户或持有匿名会话的访客可使用预览表单。Base URL 和 API key 只保存在页面内存中，刷新或关闭页面后重新输入。浏览器以同源 HTTPS POST 请求体传送凭据。Arxide 只在该请求的内存中持有凭据，并用传入的 Base URL 和 key 发起该次调用。后台 worker 不领取预览速读任务，管理员的 SQLite provider 设置在该模式中停用。
- key 字段缺失、为 `null`、空字符串或全为空白时，前端显示“填写 API key 后可使用速读”。直接访问推进 API 时，在鉴权、CSRF 和请求大小检查后返回 HTTP 200 与 `llm_skipped_no_key`。本次请求跳过任务创建、状态变更、PDF 获取与模型调用。若已有任务，重新输入凭据后可继续符合条件的尝试。论文浏览、标签、FTS 搜索和 TF-IDF + SVM 推荐照常可用。
- Base URL 或模型参数无效时返回 HTTP 400 与对应输入错误。API key 按请求字段长度与认证头的合法字符校验，非法值返回 HTTP 400 与 `invalid_api_key`。provider 返回 401 或 403 时，当前推进请求立即返回 HTTP 502 与 `invalid_api_key`，任务置为 `failed_invalid_credentials`。响应提示凭据无效或缺少权限，仅带固定错误码和可选的上游状态码。前端停止轮询，用户修正后可重新发起。认证错误均为 `retryable=false`，其他推荐功能继续提供。
- 有效推进请求在短事务中创建或领取任务，在事务外准备文本并执行最多一次 provider 调用，再以相同的尝试编号提交。每次 POST 等待本次处理完成，默认总超时上限为 60 秒，provider 调用上限为 45 秒且受剩余请求预算约束。浏览器只保留一个在途推进请求，等到 `Retry-After` 指定的时间再推进可重试任务。纯状态 GET 可在等待期间独立读取。
- Base URL 仅接受精确匹配 `PREVIEW_ALLOWED_HOSTS` 的 HTTPS 主机和默认端口，允许 provider API 路径。拒绝 userinfo、query、fragment 和 IP 字面量。解析出的地址须全部为公网地址，连接绑定到已校验地址并验证原始主机的 TLS 证书。禁用 HTTP 重定向和自动请求重发。白名单为空时仅关闭预览模型入口。
- SQLite 记录任务进度、到期时间和经校验的结构化结果。provider 适配器 ID 为服务端预定义常量，仅表示接口协议。预览模式的每次新操作独立生成，只有同一次操作及其后续推进幂等。预览任务和结果均不存 Base URL、主机、API key、凭据指纹或原始请求与响应体。模型名与结构化输出在返回或持久化前检查本次 key、Base URL、主机及 URL 规范化形式的回显，命中时拒绝结果。错误只使用固定代码和安全文案。
- 禁用反向代理、应用和 APM 对凭据入口的请求体采集。预览界面不加载第三方脚本，响应使用 `Cache-Control: no-store`，页面存储、分析事件、URL 与浏览器请求头不放凭据。出站请求以 TLS 和 provider 所需的认证头传送 key，日志与指标不采集该头或出站 URL。加入会话与实例级调用、并发和输入上限。

### 重试、恢复和降级

- 明确拒绝的限流或确认尚未发送的瞬时故障进入 `retry_wait`。默认每项任务最多三次调用尝试，遵循 `Retry-After` 或退避时间。后端模式由 worker 调度，预览模式在持有凭据的浏览器发出推进请求后执行。重试次数耗尽时结束任务并显示原因。
- 租约覆盖单次执行的时间预算。只有当前处于运行中且租约仍有效的尝试，才能通过条件更新写入一次派发标记。更新提交成功后才能调用 provider，提交结果时再次核对尝试编号、状态和租约。两种模式均在启动和定期维护时处理过期租约。未派发且还有尝试额度时进入 `retry_wait`，已派发但无确定结果时进入 `result_unknown`。维护只更新 SQLite 状态。断线后浏览器先读取任务状态。
- provider 的 5xx 与派发后超时都进入 `result_unknown`。预览推进分别返回 HTTP 502 与 `provider_error`、HTTP 504 与 `provider_timeout`。后端模式由状态 GET 报告对应的错误码。两种情况均停下自动推进。页面提示重新提交可能重复计费，用户可主动发起新任务。无效 key、无效输出和永久配置错误直接结束当前任务。已取消的尝试无法发布结果。
- 两种模式只处理公开论文文本与提示词配置。`LLM_ENABLED=false` 可停用 AI 入口。全局关停、缺少凭据或 provider 故障时，论文抓取、浏览、标签、FTS 搜索和 SVM 推荐继续提供，AI 输出区显示对应状态。

## 分阶段路线图

阶段按依赖顺序推进。每个阶段满足退出条件后进入下一阶段。

### 阶段 0 — 范围与技术验证

- 固化上游功能清单、URL 查询参数、SQLite 旧表格式和数据样本。
- 建立 crate workspace、`Cargo.lock`、配置样例、ADR 模板、格式检查和 CI 最小流水线。
- 技术原型验证 SQLite FTS5 构建、主要查询计划、PDF 提取、SVM 候选实现、LLM JSON Schema 和预览凭据脱敏。JSON Schema 用进程内 mock 验证请求和本地校验路径。可用测试凭据时补做真实冒烟，目标模型在阶段 6 启用前完成真实验证。[ADR-0006](adr/0006-llm-provider-schema.md)
- 建立 30,000 篇基准数据构造方式、100,000 篇增长集和可重复的基准命令。
- 固定部署身份适配方式、第一版主题表、参考 LLM 与可选邮件 provider。为各基准记录输入、硬件与阈值。

退出条件是风险最高的技术点均有可运行原型和决策记录，项目边界与性能基准达成一致。

### 阶段 1 — Rust 骨架与 SQLite 基础

- 建立模块目录、统一配置、结构化日志、错误类型和 CLI 子命令骨架。
- 建立 schema migration、连接池或专用 SQLite 线程池、WAL、外键、busy timeout。
- 创建规范化数据表、`paper_fts` 和必要关系索引，建立包含语料代次的原子写入接口，启动时执行健康检查。
- 建立 `IdentityAdapter` 接口、签名会话及可撤销的会话存储骨架。
- 建立临时数据库测试工具、迁移升级测试和 HTTP smoke test。

退出条件是空库可由 CLI 初始化，身份与会话骨架可用于后续接入，服务启动、健康检查、关闭和并发只读测试通过。

### 阶段 2 — 数据导入与兼容迁移

#### 旧版夹具与导出

- 全新部署用本地生成的合成旧库验收。阶段 2 交付离线生成器，使用 CPython 3.9.13 与 `sqlitedict==1.7.0`，按固定上游提交的 `aslite/db.py` 生成 `papers.db` 和 `dict.db`。`papers` 与 `tags` 使用 zlib 压缩 pickle，`metas`、`email` 与 `last_active` 使用普通 pickle。生成的数据库放入临时目录。[上游旧库布局](reference/UPSTREAM_BASELINE.md#6-旧版-sqlite-与工件布局)
- 夹具覆盖现代 ID、含斜杠的历史 ID、论文版本、作者顺序、时区转换、映射与未映射账号、空标签、孤立收藏及损坏记录。使用虚构账号与邮箱，至少保留一份可正常导入的基准场景和一份含异常记录的场景。
- Python 导出器以 SQLite 只读模式处理本地夹具或管理员确认来源的旧库快照，输出 JSONL 和校验清单。旧账号名取 `tags`、`email`、`last_active` 的键并集。按原记录的 `/abs/` 链接校验旧键到规范 arXiv ID 的映射，时间、ID、孤立关系及坏记录的差异进入对账。旧 `features.p` 排除在导出范围之外，TF-IDF 特征从新库重建。
- 导出包包含 `papers.jsonl`、`users.jsonl`、`export_issues.jsonl` 和 `manifest.json`。每条论文记录含作者和分类，每条旧用户记录含邮箱、最近活动、标签及收藏。导出器将不可用的源记录写入 `export_issues.jsonl`，后者可为空。`manifest.json` 的 `format_version` 为 `1`，`files` 数组每项记录一个 JSONL 文件的 `name`、`records` 和 `sha256`。SHA-256 按文件原始字节计算。导出使用 UTF-8 和 LF，JSONL 每行一个对象。
- 仓库提交合成生成器、固定输入、导出包、测试映射与预期对账结果。导出包放在 `tests/fixtures/legacy/` 下，设置该目录的文本换行规则以保持 LF 和原始校验值。Rust importer 集成测试直接读取这些夹具，并用临时 SQLite 库运行，`cargo test --workspace --locked` 无需 Python。真实导出包、真实映射及数据库快照存放在受控目录。更新合成数据或导出器时，用 Python 重新生成夹具并核对导出和对账结果。

#### 旧账号归属

- 部署管理员通过 `--identity-map <文件>` 提供 UTF-8 JSONL。每行包含 `legacy_username`、`issuer` 和 `subject`。旧用户名按原库键精确匹配，管理员核对 `issuer` 与部署身份配置一致，`subject` 与受信任代理的稳定主体标识一致。映射文件单独保管，阶段 4 用实际登录验证归属。
- dry-run 和正式导入均先检查空字段、重复旧用户名、重复目标 `(issuer, subject)`、不存在的旧账号和已入库的绑定冲突。发现这些错误时返回非零状态并保持目标数据原状。成功的映射和该用户个人数据一起提交到 SQLite。首次导入可复用目标 `(issuer, subject)` 对应的 `user_id`，保留已有账号资料，并按唯一键合并标签及收藏。相同绑定重跑时复用认领记录，跳过已迁个人数据。账号登录和角色仍由身份适配器及部署配置决定。
- 未映射旧用户记为 `skipped_unmapped`。其标签、收藏、邮箱和活动数据留在受控的源快照及导出包，目标库只写公共论文和明确映射用户的数据。私有对账报告记录未映射账号及其跳过数据量。管理员可追加映射并用原导出包补迁。省略映射文件等同于空映射。

#### 导入批次、错误语义与恢复

- dry-run 与正式导入共用预检，验证整包的版本、必需文件、原始字节 SHA-256、记录数、JSONL 结构与字段值以及身份映射。dry-run 以只读方式访问目标库并输出对账。包格式、校验、记录或映射非法时返回 `validation_error`，退出码 2，零批次提交。目标库的迁移与锁错误沿用现有 CLI 错误约定。
- 先按 `papers.jsonl` 行序每 500 条论文记录分一批，末批可不足 500 条。目标库已有相同或更新的 `(version, updated_at)` 时跳过该记录的写入，该记录仍占原批位置。每个需要写入的批次使用后续抓取共用的语料事务，原子更新论文、关联、FTS 和所需的语料代次。全批无变更时跳过写事务。论文批次全部通过后按 `users.jsonl` 行序处理用户，每个待认领用户用一个事务写入认领记录和全部个人数据。
- `export_issues.jsonl` 中的源数据问题、未映射账号和目标库及本次导入均未找到论文的孤立收藏按条目计入对账并继续，完成时退出码为 0。运行时 SQLite 或文件 I/O 故障立即退出，退出码 1。尚未提交的当前事务回滚，保留前批已提交数据。报告记录失败文件、批号及行号范围（从 1 起）和已提交批数。修复后用同一包重跑，跳过已应用的论文及已认领用户。
- 导入前为已初始化的目标库创建一致快照。Rust 测试按实际 CLI 默认批大小构造两批合法输入，用测试库中的普通 SQLite 触发器使第二批第二条写入失败。确认第一批保留、第二批整批回滚，移除触发器后幂等重跑。阶段 2 另按工作流将导入前快照恢复到新目录，核对 schema、外键、业务数据、FTS 与语料代次，再重新导入对账。[故障复现与快照步骤](WORKFLOW.md#7-sqlite-migration-与数据导入)

退出条件是合成旧库完成从生成、只读导出、dry-run 到正式导入的对账，账号映射和补迁通过，目标库可从导入前快照恢复后重新导入。全新部署按此验收，接管已有部署时再用目标实例的数据副本复验。

### 阶段 3 — arXiv 抓取与 FTS5 索引

- 交付无参数增量抓取、`--from` 与 `--to` 回填、窗口持久化及 Tokio 信号取消，覆盖分页、版本解析、重试、JSON 报告和退出码。[抓取 CLI 契约](#抓取-cli-报告与退出码)
- 根包引入异步 HTTP 客户端 reqwest 0.13 与 Atom 解析器 quick-xml 0.42。根包与 workspace 默认的 `rust-version` 按锁定依赖声明为 `1.89`。[ADR-0001](adr/0001-runtime-web-stack.md) · [ADR-0003](adr/0003-arxiv-ingest-constraints.md)
- 新论文与版本更新以事务写入，保持标签关联不受论文更新影响。
- 交付一致性审计、单篇及全量重建，按索引 CLI 契约输出 JSON 与退出码。
- 交付 `benches/fts.rs` 和 30,000 篇、100,000 篇基准报告。基准调用生产搜索数据访问层，记录导入、重建、索引体积和首屏查询延迟。[ADR-0010](adr/0010-benchmarks.md)

退出条件是增量抓取可安全重复，索引审计无缺失，查询计划使用倒排索引，30,000 篇和 100,000 篇 FTS 基准通过。

### 阶段 4 — Web 核心与移动端

- 迁移主页、详情、profile、stats、about 页面和原有的检索、排序、筛选 URL 参数。
- 增加搜索、标签新增/移除/删除、详情检查和受控错误反馈。
- 实现 SSR 论文卡片、可访问的表单、窄屏筛选抽屉、触屏操作和适配式分页。
- 以桌面、平板、窄手机视口执行 Playwright 页面测试和截图审阅。
- 接入受信任前置认证和签名会话，验收登录、登出、代理信任边界和跨用户隔离。
- 将修改状态的路由改用 POST，并添加 CSRF 校验、输入验证和 HTML 转义。

退出条件是列表、检索、资料和标签流程在桌面与移动视口通过，受信任前置认证通过 AC-007 的适用检查。SVM、速读和可选邮件按后续阶段接入。

### 阶段 5 — TF-IDF 与 SVM 推荐

- 实现确定性 tokenizer、词表、文档频次、IDF、稀疏矩阵与特征工件格式。
- 实现标签和单论文两种线性 SVM 训练，分数排序、词项权重解释和 `svm_c` 参数。
- 按语料代次发布特征工件，增加模型缓存、标签修订失效策略和旧 Python 对照测试。
- 加入热门标签、仅一个正样本、空标签、语料更新和并发请求用例。

退出条件是功能与旧版参考数据达到验收阈值，30,000 篇特征和推荐基准通过。

### 阶段 6 — 持久任务队列与 LLM 速读

- 实现进程内任务领取、租约恢复、退避、幂等键和 worker 指标。
- 实现 `EnablePreviewMode` 模式隔离、浏览器推进、每次请求传递凭据、只读状态端点和所有者隔离。
- 实现 Base URL 精确域名白名单、HTTPS 校验、重定向约束、请求限速与敏感字段日志过滤。
- 实现管理员设置页、ADR-0008 的后端凭据 AES-256-GCM 存储、配置版本与密钥状态显示。
- 按 ADR-0005 实现 PDF 下载白名单、字节与页数上限、文本抽取、按段落节选与原始摘要回退。
- 按 ADR-0006 接入 Schema v1 与主题表 v1，完成 provider 适配、提示词、输出校验、结果缓存、速读详情组件和分类管理。启用参考模型前用公开论文摘要验证真实 `json_schema` 严格请求和本地校验。
- 接入限速、并发上限、用量计数、模型版本追踪、禁用开关和模拟 provider。
- 对失败、超时、无效 JSON、超长论文、重复点击和不同提示词版本执行测试。

退出条件是两种模式的摘要和分类可追溯，界面准确显示文本来源，缺 key、认证失败、限流和未知结果均符合接口契约。

### 阶段 7 — 运营功能与可观测性

- 实现可选邮件推荐任务，沿用标签 SVM 与时间窗口逻辑，提供 dry-run 和邮件模板预览。
- 迁移统计页面、用户邮箱设置和可选缩略图任务。
- 提供日志字段、抓取/索引/模型/LLM 指标、队列积压和健康端点。
- 编写配置、数据目录、备份、恢复、API 配额和故障排查说明。

退出条件是未配置邮件或缩略图 provider 时，核心服务无错误启动。dry-run 无配置时仍可生成本地邮件预览。可见诊断报告不含设置、凭据、邮箱和用户数据，队列与抓取状态可用于排障。

### 阶段 8 — 发布加固与切换

- 完成安全测试、压力测试、升级测试、可访问性检查和全量验收清单。
- 对历史夹具验证 dry-run 和导入。接管已有部署时，先比较旧实例与候选实例的关键流程，再按最终快照执行导入和切换。
- 验证备份恢复演练、索引重建、TF-IDF 重建和 LLM 关闭状态下的核心操作。
- 标记首个可用版本并维护发布、迁移与回滚记录。

退出条件是 P0、P1 和已启用的 P2 全部通过，适用的数据对账与回滚演练通过。[验收标准](ACCEPTANCE_CRITERIA.md) · [开发与发布工作流](WORKFLOW.md)

## 发布依赖与风险处理

| 风险 | 处理方式 |
| --- | --- |
| 旧 SqliteDict 值使用 Python pickle | 用旧版依赖在可信副本上做离线导出，Rust 端只读取校验后的 JSONL |
| SVM Rust 实现偏离 sklearn 排序 | 固定 token/特征/参考分数测试，在阶段 0 完成 crate 或自实现 Spike |
| FTS5 编译选项因部署环境缺失 | 使用固定 SQLite 构建，启动健康检查验证 FTS5，发布包中包含集成测试 |
| arXiv API 间歇失败或限流 | 退避重试、请求间隔、窗口持久化，取消或失败后从待处理窗口首页恢复 |
| SQLite 并发写入形成锁竞争 | 短事务、WAL、busy timeout、有限重试，后台任务限并发 |
| PDF 排版或公式提取质量不足 | 保留抽取状态和来源标记，质量低时清晰退回摘要文本 |
| LLM 成本、速率和输出漂移 | 按需触发、哈希缓存、实例级限额、Schema 校验和提示词版本管理 |
| 预览模式凭据泄露或 SSRF | Base URL 精确域名白名单、HTTPS、请求体脱敏、无 URL 凭据、私网地址阻断和 secret scan 测试 |
| 用户名式旧身份存在冒用风险 | 使用 `(issuer, subject)` 认领旧账号，生产部署通过受信任代理认证，使用强随机会话密钥 |

## 完成定义

一项功能进入完成状态前，代码通过 fmt、clippy、单元与集成测试，数据库变更有升级测试，用户界面完成目标视口验证，日志与错误状态可诊断，文档及配置样例同步。影响用户数据的操作需要测试重复执行、失败回滚和备份恢复路径。完整发布门槛与操作步骤分别维护在验收标准和工作流文档中。

## 上游基线

固定版本的功能、数据布局和迁移对照见独立基线文档。[上游基线](reference/UPSTREAM_BASELINE.md)

- 上游功能说明、Todo 清单和部署方式来自 README。https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/README.md
- 当前 Web 路由、标签、搜索和 SVM 行为来自 serve.py。https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/serve.py
- SqliteDict 数据布局与 pickle 特征工件来自 aslite/db.py。https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/aslite/db.py
- 原始 TF-IDF 参数来自 compute.py。https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/compute.py
- arXiv 更新行为来自 arxiv_daemon.py。https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/arxiv_daemon.py
