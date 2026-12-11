# ADR-0007：预览模式凭据处理

[English](../../adr/0007-preview-credentials.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划规定：预览模式下前端在页面内存中收集 Base URL 与 API key，并在每次推进 AI 任务的轮询 POST 中发送；后端只在当前请求中临时使用，不持久化或记录凭据；缺少 key 时跳过速读；key 被 provider 判定为无效时本次推进直接返回 `invalid_api_key`，浏览器停止自动轮询；公开部署的 Preview 模式必须设置 provider 域名白名单。AC-008 要求预览模式不加载第三方脚本，响应、日志、指标与结果中都不出现 API key 与 Base URL。

## 决定

- **凭据是请求作用域**：校验后只用于构造本次 provider 请求，请求结束即丢弃。不写入 SQLite、日志、指标、错误信息或响应体。
- **校验顺序**：先校验 API key，再校验 Base URL。
  - API key 缺失、`null`、空串或纯空白：返回固定码 `llm_skipped_no_key`，**不发起任何 provider 调用**。
  - API key 含 HTTP 头非法字符（空白、控制字符、非 ASCII）：返回 `invalid_api_key`，不发起调用。
  - Base URL 必须是 HTTPS、主机精确匹配 `PREVIEW_ALLOWED_HOSTS`、不得含 userinfo、查询串、片段或 IP 字面量，否则返回 `invalid_base_url`，不发起调用。
- **固定错误码与重试语义**：
  | 场景 | 错误码 | 可重试 |
  | --- | --- | --- |
  | 缺少 key | `llm_skipped_no_key` | 否 |
  | key 含非法字符、provider 返回 401/403 | `invalid_api_key` | 否（浏览器停止轮询） |
  | Base URL 不合规 | `invalid_base_url` | 否 |
  | provider 返回 429 | `rate_limited`（携带 `Retry-After`） | 有剩余尝试且等待至多 300 秒 |
  | provider 返回 5xx | `provider_error` | 否 |
  | provider 超时 | `provider_timeout` | 否 |
  | 输出不是合法 JSON | `invalid_output_malformed_json` | 否 |
  | 输出违反 Schema | `invalid_output_schema` | 否 |
  | 输出超长 | `invalid_output_length` | 否 |
  | 输出使用未知主题 ID | `invalid_output_label` | 否 |
  | 输出回显凭据 | `invalid_output_credential_echo` | 否（持久化前拒绝） |
- **回显防护**：在模型名、原始响应、解析后的 JSON 和校验后的文本字段中检查本次 API key、Base URL、规范化 URL 和主机。命中时拒绝保存和返回模型结果。
- **对外响应**：只包含状态、固定错误码、`retryable`、`retry_after` 与固定公开文案，不含 provider 原始报文。
- **阶段 6 指标**：尝试结束日志记录固定模式、适配器 ID、状态提交结果和错误代码。每分钟只读采集当前模式的队列状态计数和实例 UTC 日调用数。
- **阶段 6 网络与授权**：DNS 解析后校验全部地址为公网地址、连接到已校验地址并按原始主机校验 TLS。禁用重定向和出站自动重发。已登录用户和匿名会话均需使用签名会话及 CSRF token，实例与所有者有独立的 UTC 日调用上限。`LLM_REQUEST_TIMEOUT_MS` 限制整个预览推进。provider 已派发后超时返回 `provider_timeout`。HTTP 请求先到截止时间时返回 `request_timeout`，浏览器先读取任务状态。

## 替代方案

- **把预览凭据存进会话或数据库**：违反"只在当前请求中使用"，放弃。
- **在日志中记录 key 的散列**：文档要求日志与 provider ID 都不得包含 key 的派生值，放弃。
- **允许 HTTP 或 IP 主机**：破坏 TLS 与 SSRF 防护，放弃。

## 后果

- 公开预览部署必须配置 `PREVIEW_ALLOWED_HOSTS`；留空时预览模型入口不可用，其余功能不受影响。
- 预览模式无法使用后端已保存的实例凭据，两者严格分离。

## 验证

原型 `spikes/src/bin/llm_schema_spike.rs`（进程内 mock，无网络），报告输出到 `C:\Users\lenovo\AppData\Local\Temp\arxide-phase0\llm\llm-report.json`：

- Schema 夹具：`schema_version = 1`、`schema_id = paper_summary`；发送前剥离 Arxide 元数据与 `$schema`，严格模式违规项 0；`labels` 枚举与主题表 v1 完全一致；保留主题恰为 `unclassified`。
- 请求形状：`POST {base_url}/chat/completions`、`Authorization: Bearer <key>`、`response_format.type = json_schema`、`strict = true`、无 `tools`、`temperature = 0`。
- 11 个场景全部符合预期：`valid_output` 成功；`malformed_json`、`unknown_label`、`empty_required_field`、`unknown_field`、`http_401`、`http_403`、`http_429`（`retry_after = 7`）、`http_500`、`timeout`、`credential_echo` 分别得到对应错误码，仅 429 可重试。
- 12 个凭据分支全部符合预期：三种缺 key 形态与两种非法 key 形态、五种非法 Base URL 形态均 **0 次 provider 调用**；合法凭据正常发起 1 次调用。
- 回显场景：模型输出包含金丝雀 key 与 Base URL，被 `invalid_output_credential_echo` 拒绝，未生成持久化记录。
- 金丝雀扫描：扫描日志记录、错误字符串、持久化记录、HTTP 响应体、指标标签五类共 92 个字符串，泄漏 0。

尚未验证：真实 provider 的 401/429/超时行为（阶段 6 补验）、DNS 与地址校验（阶段 6 实现）。
