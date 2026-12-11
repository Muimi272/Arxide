# 阶段验收

[English](../../verification/README.md)

报告按交付阶段记录候选、测试范围与结果。发布候选的完整功能门槛和发布决定分别记录在验收标准和发布记录中。[验收标准](../ACCEPTANCE_CRITERIA.md) · [发布记录](../RELEASE_RECORD.md)

| 阶段 | 验证范围 | 报告 |
| --- | --- | --- |
| 4 | 论文浏览、搜索、分页、个人标签、身份与响应式布局 | [浏览器结果](../../verification/phase4-browser.json) · [验收说明](../adr/0009-identity.md#阶段-4-验收结果) |
| 5 | 标签推荐、单篇推荐、词项权重与推荐工件恢复 | [浏览器结果](../../verification/phase5-browser.json) · [验收说明](../adr/0004-tfidf-svm.md#阶段-5-验收结果) |
| 6 | 持久任务、速读与分类、PDF 回退、两种 AI 模式与凭据隔离 | [验收说明](phase6.md) · [JSON](../../verification/phase6.json) |
| 7 | 邮件、PDF 缩略图、管理员诊断与 v6 至 v7 升级 | [验收说明](phase7.md) · [JSON](../../verification/phase7.json) |
| 8 | 原生候选包、SBOM、浏览器回归、性能与容量、迁移与回滚 | [验收说明](phase8.md) · [JSON](../../verification/phase8.json) |
| 8 后续 | AC-005 指定模型严格 Schema 验证、英文提示词 v2 与 18 篇质量抽检 | [验证结果](ac005-live-prompt-v2.md) · [JSON](../../verification/ac005-live-prompt-v2.json) |

报告中的候选提交、版本、命令和校验值用于复核。阶段 6 至 8 的验收说明也记录了原始日志、截图和归档的位置。阶段 3 和阶段 5 的生产性能结果可从基准索引查阅。[性能基准](../benchmarks/README.md)
