# 性能基准

[English](../../benchmarks/README.md)

复测用的 30,000 篇与 100,000 篇语料、校验值、命令、参考环境和统计口径见基准契约。验收使用 2 vCPU、4 GiB RAM 和 SSD 的 Linux 环境。[ADR-0010](../adr/0010-benchmarks.md) · [性能、容量与稳定性门槛](../ACCEPTANCE_CRITERIA.md#性能容量与稳定性门槛)

| 测量范围 | 30,000 篇 | 100,000 篇 | 复测方法 |
| --- | --- | --- | --- |
| 阶段 3 FTS 检索、导入、索引审计与重建 | [报告](../../benchmarks/phase3-fts-30k.json) | [报告](../../benchmarks/phase3-fts-100k.json) | [FTS 基准](../adr/0010-benchmarks.md#阶段-3-fts-基准交付) |
| 阶段 5 TF-IDF 工件构建 | [报告](../../benchmarks/phase5-30k-build.json) | [报告](../../benchmarks/phase5-100k-build.json) | [生产推荐基准](../adr/0010-benchmarks.md#阶段-5-生产推荐基准) |
| 阶段 5 单标签 SVM 拟合与排序 | [报告](../../benchmarks/phase5-30k-train.json) | [报告](../../benchmarks/phase5-100k-train.json) | [生产推荐基准](../adr/0010-benchmarks.md#阶段-5-生产推荐基准) |

阶段 5 另用固定 Python 环境生成 30,000 篇语料的参考排序，对照 13 组推荐的 Spearman 和 Top 20 Jaccard。[排序对照](../../benchmarks/phase5-reference-30k.json) · [TF-IDF 与 SVM 实现](../adr/0004-tfidf-svm.md)

阶段 8 在相同语料上复测 HTTP 查询、分页、详情、AI 请求与数据库并发，并复核生产 TF-IDF 和 SVM 性能。[候选性能与容量](../verification/phase8.md#性能与容量) · [逐项数据](../../verification/phase8.json)
