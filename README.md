# Arxide

Arxide 是一个以 Rust 重写 arXiv Sanity Lite 的论文发现与推荐项目。目标能力包括 arXiv 论文更新、FTS5 倒排检索、用户标签、TF-IDF + 线性 SVM 推荐、移动端界面，以及可选的 LLM 速读与主题分类。

详细阶段拆解、默认架构和技术选择见 [开发计划](docs/DEVELOPMENT_PLAN.md)。可量化的功能与发布门槛见 [验收标准](docs/ACCEPTANCE_CRITERIA.md)。日常开发、数据迁移、预览模式检查与发布切换步骤见 [工作流](docs/WORKFLOW.md)。

## 当前状态

阶段 1 建立 Rust 服务、SQLite 和签名会话基础。阶段 2 提供旧库导入与对账。阶段 3 提供 arXiv 增量抓取、历史回填和 FTS5 索引维护。

阶段 4 提供论文浏览、搜索、统计、移动端表单、个人标签及邮箱设置。

阶段 5 提供按标签和单篇论文的推荐、词项权重解释、TF-IDF 工件维护和生产基准。

- 技术决策与实测结果：[docs/adr/](docs/adr/README.md)
- 上游功能基线：[docs/reference/UPSTREAM_BASELINE.md](docs/reference/UPSTREAM_BASELINE.md)
- 阶段 0 原型：`spikes/`（不进入生产二进制）
- 配置样例：[.env.example](.env.example)
- 正确性夹具：`tests/fixtures/tfidf/`（论文、标签、参考输出）与 `tests/fixtures/ai/`（Schema v1、主题表 v1）

阶段 0 原型命令（release 构建）：

```powershell
cargo run --release -p arxide-spikes --bin dataset_build -- --out <corpus.jsonl> --count 30000 --page-size 2000 --window-days 7
cargo run --release -p arxide-spikes --bin fts5_spike -- --input <corpus.jsonl> --db <spike.db> --report <report.json>
cargo run --release -p arxide-spikes --bin tfidf_svm_spike -- --input <corpus.jsonl> --tags tests/fixtures/tfidf/tags.json --params tests/fixtures/tfidf/params.json --stop-words tests/fixtures/tfidf/english_stop_words.txt --reference tests/fixtures/tfidf/reference.json --report <report.json>
cargo run --release -p arxide-spikes --bin llm_schema_spike
cargo run --release -p arxide-spikes --bin pdf_spike --features pdf
```

TF-IDF 与 SVM 参考输出由 `tools/reference/gen_reference.py` 在固定参考环境（CPython 3.9.13 + numpy 1.21.4 + scikit-learn 1.0.1 + scipy 1.7.3 + joblib 1.1.0 + threadpoolctl 3.0.0）生成，重复生成结果逐字节一致。

## 初始化与采集

```sh
cargo run --locked -- db migrate
cargo run --locked -- fetch
cargo run --locked -- fetch --from 2026-11-01T00:00:00Z --to 2026-11-08T00:00:00Z
cargo run --locked -- index audit
cargo run --locked -- features build
cargo run --locked -- serve
```

增量抓取按分类集合保存水位，失败后从待处理窗口首页恢复。指定 `--from` 和 `--to` 时只处理给定范围。索引审计发现差异时，可在维护窗口运行 `arxide index rebuild`，或用 `--paper <无版本 arXiv ID>` 修复指定论文。抓取与索引命令的报告和退出码见[开发计划](docs/DEVELOPMENT_PLAN.md#抓取-cli-报告与退出码)。

`features build` 可在导入后预建推荐工件。`serve` 启动后检查工件，并在缺失、损坏或语料更新时自动重建。构建期间仍可浏览和搜索论文。[构建状态](docs/adr/0004-tfidf-svm.md#阶段-5-生产工件与缓存) · [生产基准命令](docs/adr/0010-benchmarks.md#阶段-5-生产推荐基准)

## 网页和登录

启动服务后访问 `/` 浏览论文，在 `/profile` 登录并管理邮箱与标签。开发环境可用 `ENABLE_DEV_LOGIN=true` 启用本地测试账号，关闭后先前的开发会话按匿名处理。

登录后在筛选面板选择 **Saved tags**，输入单个标签、逗号分隔的多个标签或 `all`。打开任意论文的 **Similar papers** 可用这一篇作为正样本。调整 **SVM C** 可改变正则化强度，列表中的 **SVM term weights** 显示模型权重，论文详情显示单篇的 TF-IDF 和 IDF。

生产环境同时配置 `TRUSTED_PROXY_CIDRS` 与 `TRUSTED_PROXY_ISSUER`。限制应用端口仅供指定代理访问，由代理先剥离 `X-Arxide-Subject`、`X-Arxide-Username` 和 `X-Arxide-Email`，再按认证结果写入配置的头。主体使用稳定标识，用户名和邮箱可省略。应用在登录入口按实际 TCP 对端校验代理，管理员名单使用同一主体标识。 [配置样例](.env.example) · [身份设计](docs/adr/0009-identity.md)

## LLM 运行模式（阶段 6）

`EnablePreviewMode` 默认为 `false`。

- `false` 时，管理员在后端设置页配置 Base URL 与 API key。后端加密保存到 SQLite，后台 worker 轮询队列并使用已保存的配置。浏览器可以查询任务状态，预览推进端点返回 HTTP 404。
- `true` 时，前端在页面内存中收集 Base URL 与 API key，并在每次推进 AI 任务的轮询 POST 中发送。后端只在当前请求中临时使用，不持久化或记录凭据。
- 预览模式缺少 key 时跳过速读，论文浏览、用户标签、FTS 搜索与 TF-IDF + SVM 推荐照常可用。key 被 provider 判定为无效时，本次推进直接返回 `invalid_api_key`，浏览器停止自动轮询。

公开部署的 Preview 模式还需设置 provider 域名白名单，完整行为与验收步骤见上述文档。

## 上游项目

本项目以 [karpathy/arxiv-sanity-lite](https://github.com/karpathy/arxiv-sanity-lite) 为功能参考，并计划保留其 MIT 许可证要求。
