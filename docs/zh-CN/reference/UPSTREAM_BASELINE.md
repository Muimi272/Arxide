# 上游基线（arxiv-sanity-lite）

[English](../../reference/UPSTREAM_BASELINE.md)

本文件固化阶段 0 的上游功能基线，供迁移、对照测试和验收引用。基线来源是 `karpathy/arxiv-sanity-lite` 的固定提交，不随上游后续变更更新。

## 1. 基线标识

| 项 | 值 |
| --- | --- |
| 仓库 | `https://github.com/karpathy/arxiv-sanity-lite` |
| 提交 | `d7a303b410b0246fbd19087e37f1885f7ca8a9dc`（克隆时为上游 HEAD） |
| 许可证 | MIT（`LICENSE`，1084 字节） |
| 采集方式 | `git clone` 后 `git checkout d7a303b4`，只读使用，不纳入本仓库 |

基线文件指纹（SHA-256 前 16 位，字节数）：

| 文件 | SHA-256 前缀 | 字节 |
| --- | --- | --- |
| `serve.py` | `a3622b1c6e0fb8f5` | 17243 |
| `aslite/db.py` | `5ae69c786ecdeaa5` | 5031 |
| `aslite/arxiv.py` | `b2b862a2f24a4408` | 2723 |
| `compute.py` | `caf01c8fc5e73c7a` | 2511 |
| `arxiv_daemon.py` | `6359dc717fd77593` | 4232 |
| `send_emails.py` | `77380676ac5ba778` | 10191 |
| `thumb_daemon.py` | `03ed0ec69736f654` | 3960 |
| `templates/index.html` | `c703eac90dff5735` | 4594 |
| `templates/profile.html` | `30b370b32a54dc4d` | 2340 |
| `templates/stats.html` | `8d128f0fd5edab97` | 996 |
| `templates/about.html` | `efbacc76fd5dfd8b` | 1175 |
| `templates/inspect.html` | `b218196233ee99c3` | 524 |
| `templates/base.html` | `046a9abd908833f4` | 1288 |
| `static/paper_list.js` | `97724d4c36d46fa6` | 3649 |
| `static/paper_detail.js` | `dd1c94abbd00be8c` | 506 |
| `static/word_list.js` | `649aec7dfc55a8a6` | 850 |
| `static/style.css` | `c95080666e359993` | 5606 |
| `requirements.txt` | `d3c0c1f0addcd388` | 88 |
| `README.md` | `02b1086e1222a84d` | 2337 |
| `Makefile` | `565e0669cdb49b94` | 222 |

## 2. 上游功能清单

README 自述能力：定时轮询 arXiv API、论文打标签、基于 TF-IDF 摘要特征按标签做 SVM 推荐、搜索/排序/筛选 Web 界面、每日推荐邮件。README 记录的生产规模约 30,000 篇论文，运行在 1 GB 内存的 Linode 实例上。

README 的 Todo（Arxide 已全部纳入范围）：

1. 用媒体查询让站点适配移动端。
2. `metas` 改为真正的 SQLite 表，而不是 SqliteDict。
3. 为搜索建立倒排索引。

## 3. HTTP 路由与查询参数

`serve.py` 的全部路由：

| 路由 | 方法 | 行为 |
| --- | --- | --- |
| `/` | GET | 列表、排序、筛选、分页 |
| `/inspect` | GET | `pid` 参数，论文详情与 TF-IDF 词项权重 |
| `/profile` | GET | 登录状态、邮箱设置 |
| `/stats` | GET | 论文总数、最早/最新时间、1/6/12/24/48/72/96 小时计数 |
| `/about` | GET | 项目说明 |
| `/add/<pid>/<tag>` | GET | 把论文加入标签（`all`、`null` 为受保护标签名） |
| `/sub/<pid>/<tag>` | GET | 从标签移除论文；标签为空时删除该标签 |
| `/del/<tag>` | GET | 删除整个标签 |
| `/login` | POST | 表单字段 `username`，无密码登录 |
| `/logout` | GET | 清除会话 |
| `/register_email` | POST | 表单字段 `email`，允许空值表示不订阅 |

主页查询参数（Arxide 必须保持的 URL 语义）：

| 参数 | 默认 | 语义 |
| --- | --- | --- |
| `rank` | `time` | `search`、`tags`、`pid`、`time`、`random`；其他值在上游抛错 |
| `q` | 空 | 非空时强制 `rank=search` |
| `tags` | 空 | 逗号分隔标签，或 `all` 表示当前用户全部标签 |
| `pid` | 空 | `rank=pid` 时作为唯一正样本 |
| `time_filter` | 空 | 天数；按 `metas._time` 过滤 `(now - _time) < days*86400` |
| `skip_have` | `no` | `yes` 时排除该用户任意标签中已收藏的论文 |
| `svm_c` | 空 | 解析失败时回落到 `0.01` |
| `page_number` | `1` | 解析失败或小于 1 时回落到 `1` |

每页固定 25 篇（`RET_NUM`）。上游的标签增删改用 GET 且无 CSRF，Arxide 改为 POST + CSRF（见 AC-007）。

## 4. 排序、筛选与推荐行为

- **时间排序**：按 `metas._time` 降序，分数是天数差。
- **随机排序**：`random.shuffle` 全部 pid，无种子，页间不可复现。
- **子串搜索**（Arxide 用 FTS5 取代）：查询按空格切分并小写化；作者命中每个查询词 +10，标题 +20，摘要按出现次数计分且每次最多计 3；分数大于 0 才入选，按分数降序。
- **SVM 推荐**：`LinearSVC(class_weight='balanced', verbose=False, max_iter=10000, tol=1e-6, C=C)`；正样本为选中标签的论文并集或指定单篇，其余为负样本；按 `decision_function` 降序，展示分数乘 100；解释面板取权重最高的 40 个与最低的 20 个词项。正样本为空时返回空结果。
- **筛选顺序**：先排序，再应用 `time_filter`，再应用 `skip_have`，最后分页。
- **标签列表**：每个标签显示论文数，非空时追加虚拟标签 `all`。

## 5. 页面与前端

- `templates/base.html` 设置 `viewport` 元标签，导航为 `/`、`/profile`（登录后显示 `profile`，否则 `login`）、`/stats`、`/about`；页面状态通过内联脚本 `var user = ...` 暴露。
- 页面依赖第三方 CDN 脚本：`react@16`、`react-dom@16`、`babel-standalone@6`（均来自 unpkg）。Arxide 的预览模式不得加载第三方脚本（见 AC-008）。
- 论文卡片字段：分数、标题（链接到 `arxiv.org/abs/<pid>`）、作者、日期、原始分类、用户标签、缩略图、摘要、`similar`（`/?rank=pid&pid=`）与 `inspect`（`/inspect?pid=`）链接。
- `word_list.js` 渲染词项权重列表；`inspect.html` 展示单篇论文的非零 TF-IDF 分量与 idf。
- `static/style.css` 只有一条媒体查询（`max-width: 720px` 调整外边距），没有移动端布局；存在固定宽度字段（`#tags_field` 100px、`#pid_field` 60px、`#time_filter_field` 20px、`#svm_c_field` 30px）。

## 6. 旧版 SQLite 与工件布局

`aslite/db.py` 使用 SqliteDict，数据库放在 `data/` 目录：

| 文件 | 表 | 键 | 值编码 |
| --- | --- | --- | --- |
| `data/papers.db` | `papers` | 无版本 arXiv ID | `zlib.compress(pickle.dumps(entry))` |
| `data/papers.db` | `metas` | 无版本 arXiv ID | `pickle.dumps({'_time': int})` |
| `data/dict.db` | `tags` | 用户名 | `zlib.compress(pickle.dumps({tag: set(pid, ...)}))` |
| `data/dict.db` | `last_active` | 用户名 | `pickle.dumps(int(unix 秒))` |
| `data/dict.db` | `email` | 用户名 | `pickle.dumps(str)` |
| `data/features.p` | — | — | `pickle.dump({'pids', 'x', 'vocab', 'idf'})` |

`papers` 条目来自 feedparser，Arxide 迁移时需要的字段：`_id`（无版本 ID）、`_idv`（带版本 ID）、`_version`、`_time`（`time.mktime(updated_parsed)`，本地时区）、`_time_str`、`title`、`summary`、`authors[].name`、`tags[].term`、`id`（`/abs/` 链接）、`link`（PDF 链接）、`updated`、`published`。

`features.p` 明确排除在导出范围之外，TF-IDF 特征从新库重建。

## 7. arXiv 抓取行为

- 查询串：`cat:cs.CV+OR+cat:cs.LG+OR+cat:cs.CL+OR+cat:cs.AI+OR+cat:cs.NE+OR+cat:cs.RO`。
- 请求：`http://export.arxiv.org/api/query?search_query=...&sortBy=lastUpdatedDate&start=<k>&max_results=100`（上游用 HTTP，Arxide 用 HTTPS）。
- 批处理：每批必须正好 100 条，否则重试；批次间隔 `1 + uniform(0,3)` 秒，批内 `0.5` 秒。
- 重试：异常后 `2 + uniform(0,4)` 秒，最多重试 1000 次。
- 落库：新论文直接写入；已有论文仅当新 `_time` 更大时覆盖；`metas` 同步写入 `_time`。
- 提前结束：连续 `break_after`（默认 3）批没有新论文，或首批就没有新论文。
- 退出码：有新增或更新返回 0，否则返回 1（`Makefile` 据此决定是否重算特征）。

## 8. TF-IDF 参数（`compute.py`）

`TfidfVectorizer(input='content', encoding='utf-8', decode_error='replace', strip_accents='unicode', lowercase=True, analyzer='word', stop_words='english', token_pattern=r'(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b', ngram_range=(1, 2), max_features=20000, norm='l2', use_idf=True, smooth_idf=True, sublinear_tf=True, max_df=0.1, min_df=5)`。

语料文本为 `title + ' ' + summary + ' ' + ' '.join(author names)`。特征矩阵在保存前转为 `float32`。

## 9. 邮件与缩略图

`send_emails.py`：

- 参数：`-n/--num-recommendations`（默认 20）、`-t/--time-delta`（默认 3 天）、`-d/--dry-run`（`1` 时不发信）、`-u/--user`、`-m/--min-papers`（默认 1）。
- 用户来自 `tags` 表的键；没有邮箱或已标记论文数不足阈值的用户跳过。
- 每个标签单独训练一个 `LinearSVC(C=0.01, class_weight='balanced', max_iter=10000, tol=1e-6)`，排除该用户任意标签中已有的论文，按 `time_delta` 过滤。
- 多标签结果按论文取最大分数合并，降序取前 `num_recommendations`。
- 发送走 SendGrid（读取当前目录的 `sendgrid_api_key.txt`），发件人 `admin@arxiv-sanity-lite.com`，主题为 `<Mon DD> Arxiv Sanity Lite recommendations`，正文为固定 HTML 模板，摘要截断到 500 字符。
- dry-run 只跳过发送调用；若存在 `recco/` 目录则把 HTML 写入 `recco/<user>.html`。

`thumb_daemon.py`：处理最近 5000 篇论文，下载 `link.replace('abs','pdf')` 到 `tmp/paper.pdf`，用 ImageMagick `convert` 取前 8 页缩略图、`montage` 纵向拼接，输出 `static/thumb/<pid>.jpg`；下载失败或 20 秒内未渲染完则跳过。

## 10. 依赖锁定

`requirements.txt`：`feedparser==6.0.8`、`Flask==2.0.2`、`numpy==1.21.4`、`scikit-learn==1.0.1`、`sqlitedict==1.7.0`（`sendgrid`、`requests` 未列入）。

阶段 0 的参考环境固定为 Windows x64 CPython 3.9.13 + `numpy==1.21.4`、`scikit-learn==1.0.1`、`scipy==1.7.3`、`joblib==1.1.0`、`threadpoolctl==3.0.0`（见 [ADR-0004](../adr/0004-tfidf-svm.md)）。

## 11. 数据样本

- 论文与标签样本：`tests/fixtures/tfidf/corpus.jsonl`（300 篇，取自 30,000 篇基准语料每第 100 篇）、`tests/fixtures/tfidf/tags.json`（13 组查询）、`tests/fixtures/tfidf/reference.json`（参考输出）。
- 阶段 2 在临时目录用本地合成数据生成旧格式 `papers.db` 与 `dict.db`，再交给只读导出器生成 JSONL。合成输入、生成器、合成导出包及预期对账结果随仓库维护。Rust 集成测试直接使用导出包和校验清单。[阶段 2 开发计划](../DEVELOPMENT_PLAN.md#阶段-2--数据导入与兼容迁移)
