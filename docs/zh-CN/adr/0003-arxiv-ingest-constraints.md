# ADR-0003：arXiv API 采集约束

[English](../../adr/0003-arxiv-ingest-constraints.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求使用 HTTPS Atom API、按 `lastUpdatedDate` 降序读取、单连接且请求间隔至少 3 秒、遵循 `Retry-After`、用幂等 upsert 去重，并支持显式时间范围的历史回填。阶段 0 需要用真实请求验证分页与窗口行为。

## 决定

- 只使用 `https://export.arxiv.org/api/query`，单连接。最小间隔取 `ARXIV_MIN_INTERVAL_MS` 和 3000 毫秒两者中的较大值，默认 3000 毫秒。
- `Fetch` 锁覆盖增量与回填整轮。需要出站时，首个请求在获取锁满一个最小间隔后发送，后续请求按实际发送时刻节流。这个等待可取消，也覆盖前一持锁进程刚退出的交接情况。没有待处理范围的空跑直接完成。
- 生产抓取客户端设置 `redirect::Policy::none()` 和 `reqwest::retry::never()`，由抓取层统一节流及重试。每次尝试沿用原型的 120 秒总超时，覆盖连接到响应体读取结束。超时按传输错误退避，3xx 以 `arxiv_request_failed` 结束本轮。
- **禁止深层分页**：`start >= 10000` 在本阶段稳定返回 HTTP 500。增量抓取与历史回填都必须使用显式时间窗口，窗口内分页的 `start` 上限设为 9000。
- 窗口查询使用 `(cat:... OR cat:...) AND lastUpdatedDate:[YYYYMMDDHHMM TO YYYYMMDDHHMM]`，对查询参数做 URL 编码，并指定 `sortBy=lastUpdatedDate&sortOrder=descending`。生产每页 1,000 条，原型构造数据集保留可配置页长，上限 2,000 条。
- `arxide fetch` 以 `arxiv:cat:` 加逗号连接的规范化分类集合作为增量水位键。增量状态为 `running`、`idle`、`failed` 或 `cancelled`。首次范围为截至当前 UTC 整分钟的近 7 天，后续补齐至本轮固定上界。保存未完成窗口的实际边界，下一次从该窗口首页重读。`--from` 与 `--to` 同时提供时回填左闭右开的 UTC 整分钟范围，与增量水位隔离。[窗口与状态契约](../DEVELOPMENT_PLAN.md#增量窗口与历史回填)
- 相邻窗口回读上一分钟，回填边界以 `from` 为下限。本地按 Atom `updated` 过滤，分页沿用上游原始条目数。`itemsPerPage` 对应请求的 `max_results`。同窗扫描发现重复的规范 arXiv ID 时报告分页矛盾。合法首页报告超过 10,000 条时按整分钟二分逻辑窗口，从较早子窗的首页开始。增量在每个实际分页处理的子窗完成时单独提交水位，之后处理较晚子窗。回读或重跑时按 arXiv ID 比较 `(version, updated)`。[窗口缩分与分页校验](../DEVELOPMENT_PLAN.md#窗口缩分与分页校验)
- 单页在首次请求后最多重试三次。429 按 `Retry-After` 的秒数或 HTTP 日期计算等待时间，未来的日期向上取整到秒，过去的日期按零秒计算，缺省或无法解析时等待 30 秒。等待超过 300 秒时结束本轮，退出 `1`，报告 `retry_after_too_long` 及等待秒数。5xx 与传输错误按 5、15、45 秒退避。限流等待、退避与网络 I/O 响应 Ctrl+C 或 Unix `SIGTERM`，SQLite 已开始的短事务执行完毕后退出 `130`。[取消契约](../DEVELOPMENT_PLAN.md#抓取取消与恢复)
- 一轮抓取结束时输出一个版本化 JSON 报告。窗口超限、XML 或条目错误、分页矛盾等运行失败报告 `failed`，退出 `1`。时钟落后于已保存的待处理上界时按 `clock_before_pending_window` 结束本轮，保留窗口边界。[抓取 CLI 报告与退出码](../DEVELOPMENT_PLAN.md#抓取-cli-报告与退出码)
- Atom 日期按 RFC3339 解析并转换为 UTC。ID 从 `/abs/` 之后完整路径解析并剥离版本后缀，支持四位、五位与含斜杠的历史 ID。摘要页与 PDF 链接均使用规范 HTTPS 地址和 `v<version>` 后缀，与阶段 2 导入一致。单条论文数据校验在过滤和页面写入前完成。[Atom 条目校验](../DEVELOPMENT_PLAN.md#atom-条目校验)
- 阶段 3 将原型验证过的 quick-xml 0.42 加入根包，按事件解析 Atom。实体引用（`Event::GeneralRef`）按五个预定义实体与数字字符引用解析。HTTPS 请求复用 ADR-0001 的异步 reqwest 0.13 客户端决策。[运行时与 HTTP 依赖](0001-runtime-web-stack.md)

## 替代方案

- **按 `start` 无限分页**：实测不可用，放弃。
- **改用 `submittedDate` 窗口**：`lastUpdatedDate` 窗口同样可用且更贴近增量语义，采用 `lastUpdatedDate`。
- **DOM 解析（roxmltree）**：可行但内存占用更高，放弃。

## 后果

- 回填速度受窗口数量限制：六个分类合计约每周 3,000–5,000 篇。
- 逻辑跨度为一分钟的窗口仍超限时，报告出错的实际查询范围，保留已完成的增量水位和待处理边界。

## 验证

原型 `spikes/src/bin/dataset_build.rs`：

- 探测：`start=10000&max_results=2000`、`start=10000&max_results=100`、`start=20000&max_results=100` 三次均返回 HTTP 500；`lastUpdatedDate` 与 `submittedDate` 范围查询均返回 200。
- 30,000 篇语料：9 个窗口、18 次请求，sha256 `dbce16a3581adcfbbeae70db28453467dbae513b175446db1840748815ac5ced`。
- 100,000 篇语料：31 个窗口、65 次请求，sha256 `0134544164eca499bd934167bdfffb3a1ab4d2eb64861265c2d1cd229166bb1b`。
- 语料记录含规范 ID、版本、标题、摘要、作者顺序、分类、主分类、UTC 时间与规范 `abs`/`pdf` 链接；标题与摘要折叠空白。

阶段 3 用模拟 transport 与测试时钟验证分页、429、`Retry-After`、取消和待处理窗口恢复。真实连通性检查遵循 arXiv 请求间隔。

补充探测均使用 `max_results=1000`。查询两篇已知论文并请求 `start=1` 时，响应为 `totalResults=2`、`startIndex=1`、`itemsPerPage=1000` 和 1 个 `entry`。无匹配的历史分钟窗口在 `start=0` 时返回 `totalResults=0`、`startIndex=0`、`itemsPerPage=1000` 和 0 个 `entry`。[arXiv API 手册](https://info.arxiv.org/help/api/user-manual.html)
