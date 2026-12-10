# Arxide

Arxide 是一个以 Rust 重写 arXiv Sanity Lite 的论文发现与推荐项目。目标能力包括 arXiv 论文更新、FTS5 倒排检索、用户标签、TF-IDF + 线性 SVM 推荐、移动端界面，以及可选的 LLM 速读与主题分类。

详细阶段拆解、默认架构和技术选择见 [开发计划](docs/DEVELOPMENT_PLAN.md)。可量化的功能与发布门槛见 [验收标准](docs/ACCEPTANCE_CRITERIA.md)。日常开发、数据迁移、预览模式检查与发布切换步骤见 [工作流](docs/WORKFLOW.md)。

## 当前状态

阶段 0（范围与技术验证）已完成，阶段 1 起进入骨架实现。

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

## LLM 运行模式

`EnablePreviewMode` 默认为 `false`。

- `false` 时，管理员在后端设置页配置 Base URL 与 API key。后端加密保存到 SQLite，后台 worker 轮询队列并使用已保存的配置。浏览器可以查询任务状态，预览推进端点返回 HTTP 404。
- `true` 时，前端在页面内存中收集 Base URL 与 API key，并在每次推进 AI 任务的轮询 POST 中发送。后端只在当前请求中临时使用，不持久化或记录凭据。
- 预览模式缺少 key 时跳过速读，论文浏览、用户标签、FTS 搜索与 TF-IDF + SVM 推荐照常可用。key 被 provider 判定为无效时，本次推进直接返回 `invalid_api_key`，浏览器停止自动轮询。

公开部署的 Preview 模式还需设置 provider 域名白名单，完整行为与验收步骤见上述文档。

## 上游项目

本项目以 [karpathy/arxiv-sanity-lite](https://github.com/karpathy/arxiv-sanity-lite) 为功能参考，并计划保留其 MIT 许可证要求。
