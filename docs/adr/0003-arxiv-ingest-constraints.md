# ADR-0003：arXiv API 采集约束

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求使用 HTTPS Atom API、按 `lastUpdatedDate` 降序读取、单连接且请求间隔至少 3 秒、遵循 `Retry-After`、用幂等 upsert 去重，并支持显式时间范围的历史回填。阶段 0 需要用真实请求验证分页与窗口行为。

## 决定

- 只使用 `https://export.arxiv.org/api/query`，单连接，默认最小间隔 3000 ms。
- **禁止深层分页**：`start >= 10000` 在本阶段稳定返回 HTTP 500。增量抓取与历史回填都必须使用显式时间窗口，窗口内分页的 `start` 上限设为 9000。
- 窗口查询形式：`search_query=(cat:...+OR+cat:...)+AND+lastUpdatedDate:[YYYYMMDDHHMM+TO+YYYYMMDDHHMM]`，`sortBy=lastUpdatedDate&sortOrder=descending`，`max_results` 不超过 2000。
- 相邻窗口保留一分钟重叠，重复条目由幂等 upsert 去重；同一 arXiv ID 保留更高版本，版本相同时保留 `updated` 更晚者。
- 429 遵循 `Retry-After`（缺省 30 秒，上限 300 秒）；5xx 与传输错误按 5/15/45 秒有界退避，最多三次后失败。
- 日期解析为 UTC；ID 从 `/abs/` 之后完整路径解析并剥离版本后缀，支持四位、五位与含斜杠的历史 ID。
- Atom 解析使用 quick-xml 流式读取，实体引用（`Event::GeneralRef`）单独解析为五个预定义实体与数字字符引用。

## 替代方案

- **按 `start` 无限分页**：实测不可用，放弃。
- **改用 `submittedDate` 窗口**：`lastUpdatedDate` 窗口同样可用且更贴近增量语义，采用 `lastUpdatedDate`。
- **DOM 解析（roxmltree）**：可行但内存占用更高，放弃。

## 后果

- 回填速度受窗口数量限制：六个分类合计约每周 3,000–5,000 篇。
- 窗口过大时可能触达 `start` 上限，需要按 `opensearch:totalResults` 预警并缩小窗口。
- 阶段 3 的抓取器必须把"窗口 + 窗口内分页 + 边界重叠"作为一等结构，并持久化未完成窗口。

## 验证

原型 `spikes/src/bin/dataset_build.rs`：

- 探测：`start=10000&max_results=2000`、`start=10000&max_results=100`、`start=20000&max_results=100` 三次均返回 HTTP 500；`lastUpdatedDate` 与 `submittedDate` 范围查询均返回 200。
- 30,000 篇语料：9 个窗口、18 次请求，sha256 `dbce16a3581adcfbbeae70db28453467dbae513b175446db1840748815ac5ced`。
- 100,000 篇语料：31 个窗口、65 次请求，sha256 `0134544164eca499bd934167bdfffb3a1ab4d2eb64861265c2d1cd229166bb1b`。
- 语料记录含规范 ID、版本、标题、摘要、作者顺序、分类、主分类、UTC 时间与规范 `abs`/`pdf` 链接；标题与摘要折叠空白。

尚未验证：429 与 `Retry-After` 的真实响应（阶段 3 用模拟与真实限流复验）。
