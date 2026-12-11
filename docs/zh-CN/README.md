# Arxide 文档

[English](../README.md)

## 使用与运维

| 任务 | 文档 |
| --- | --- |
| 从源码启动、采集论文和使用网页 | [快速开始](../../README.zh-CN.md#快速开始) · [使用网页](../../README.zh-CN.md#使用网页) |
| 配置监听地址、数据目录和生产登录 | [部署配置](OPERATIONS.md#部署配置) · [完整配置样例](../../.env.example) |
| 启用 AI 速读、推荐邮件和 PDF 缩略图 | [AI 运行模式](OPERATIONS.md#ai-运行模式) · [邮件与缩略图](OPERATIONS.md#可选服务配置) |
| 导入旧数据、备份和恢复 SQLite | [数据、迁移与恢复](OPERATIONS.md#数据迁移与恢复) · [导入和快照步骤](WORKFLOW.md#7-sqlite-migration-与数据导入) |
| 构建、校验和启动候选包 | [候选构建与验证](OPERATIONS.md#候选构建与验证) · [使用候选包](OPERATIONS.md#使用候选包) |
| 处理服务异常、切换配置或回滚 | [诊断与故障排查](OPERATIONS.md#诊断日志与故障排查) · [部署与模式切换](WORKFLOW.md#9-部署与模式切换) · [回滚](WORKFLOW.md#10-回滚监控与事件处理) |

## 开发与验收

| 任务 | 文档 |
| --- | --- |
| 本地验证、提交和审查 | [开发与发布工作流](WORKFLOW.md) |
| 查阅模块职责、CLI 与 API 契约 | [开发计划](DEVELOPMENT_PLAN.md) |
| 查询架构决策、旧版数据布局和迁移依据 | [架构决策记录](adr/README.md) · [上游基线](reference/UPSTREAM_BASELINE.md) |
| 查询语料版本、性能测试命令和原始结果 | [性能基准](benchmarks/README.md) |
| 查阅功能门槛、浏览器回归和独立验收证据 | [验收标准](ACCEPTANCE_CRITERIA.md) · [阶段验收](verification/README.md) |
| 复核当前候选或登记下一次发布、迁移和回滚 | [发布记录与模板](RELEASE_RECORD.md) |
