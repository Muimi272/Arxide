# ADR-0006：LLM provider、结构化输出与主题表

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求版本化 JSON Schema，包含 `tl_dr`、`research_question`、`method`、`key_findings`、`limitations`、`keywords` 与 `labels`；缺少证据的字段允许明确标注"原文未提及"；`labels` 采用版本化主题表中的 ID，允许多标签和保留的 `unclassified`；默认适配 OpenAI-compatible Chat Completions，支持结构化输出的模型使用 Schema 约束，其余模型用 JSON 提示并接受同一校验；只保存经过结构、长度与主题表校验的内容；论文正文作为数据交给模型，模型调用无工具权限。AC-005 要求数据库保留输入哈希、文本来源、服务端定义的非敏感 provider 适配器 ID、模型、prompt 版本、schema 版本和生成时间，且不得用 Base URL、host 或 key 的散列值充当 provider ID。

## 决定

- **参考 provider 为 OpenAI**。适配器 ID 是服务端常量 `openai_chat_completions`，只表示接口协议，不含 Base URL、主机或 key 的任何派生值。具体模型在阶段 6 启用实际部署前固定，并记录在发布报告。
- **Schema v1**：`tests/fixtures/ai/summary_schema_v1.json`，`schema_version = 1`，`schema_id = paper_summary`。七个字段全部 required，根对象与所有子对象 `additionalProperties: false`，只使用结构化输出严格模式支持的键（`type`、`properties`、`required`、`additionalProperties`、`items`、`enum`、`description`）。长度限制不写进 Schema，由本地校验器执行。缺证据时字符串字段取字面量 `原文未提及`；`keywords` 取单元素数组 `["原文未提及"]`；`labels` 使用保留 ID `unclassified`，不得把标记文本当作标签。
- **主题表 v1**：`tests/fixtures/ai/topic_table_v1.json`，`topic_table_version = 1`，25 个条目（24 个主题 + 保留 `unclassified`），字段为 `id`、`display_name`、`categories`、`description`，覆盖六个采集分类的主要方向。
- **请求形状**：`POST {base_url}/chat/completions`，`Authorization: Bearer <key>`，正文包含 `model`、`messages`（系统提示 + 承载论文文本的用户消息）与 `response_format: {"type": "json_schema", "json_schema": {"name": ..., "strict": true, "schema": <Schema v1>}}`，`temperature = 0`，不携带工具定义。论文正文只作为数据出现在用户消息中。
- **本地校验**（保存前必须通过）：JSON 可解析、必填字段齐全、无未知字段、类型正确、必填字段非空且非纯空白、`labels` 全部属于主题表 v1、长度上限（`tl_dr` ≤ 400 字符；`research_question`、`method`、`key_findings`、`limitations` 各 ≤ 1200 字符；`keywords` ≤ 12 项且每项 ≤ 40 字符；`labels` ≤ 8 项）。校验失败使用固定错误码，不写入成功结果。
- **不支持结构化输出的模型**：改用 JSON 提示并走同一套校验器，不降低校验强度。
- **结果元数据**：论文版本、输入来源与哈希、provider 适配器 ID、模型、prompt 版本、schema 版本、主题表版本与生成时间一起保存；人工修订单独存放。

## 替代方案

- **厂商 SDK**：引入锁定与额外依赖，且预览模式需要按请求切换 Base URL，放弃。
- **仅 JSON 模式（无 Schema）**：结构保证更弱，放弃作为默认路径。
- **把长度限制写进 Schema**：严格模式不支持 `maxLength` 等键，写入会导致请求被拒绝，改为本地校验。

## 后果

- Schema、提示词或主题表任何改动都必须提升对应版本号，并使既有结果继续标注其原版本。
- AC-005 的人工盲审（≥100 篇）与主题分类 macro-F1（≥200 篇带人工标签）属于发布门槛，需要在阶段 6/8 用真实模型完成，阶段 0 不具备条件。

## 验证

阶段 0 以进程内 mock 为必做项：用最终候选 Schema 验证 `response_format` 请求结构、合法输出与非法输出的本地校验。按部署方决定，真实模型冒烟在具备测试凭据时补做；当前状态为"mock 已通过，真实模型兼容性待验证"，阶段 6 启用实际部署模型前补验。具体 mock 场景与结果见 [ADR-0007](0007-preview-credentials.md)。
