# ADR-0008：后端 provider 凭据的加密存储

[English](../../adr/0008-aead-credential-storage.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划要求 `llm_provider_settings` 的 Base URL 与 API key 使用标准 AEAD 库加密，每次写入生成新的 nonce，密文保存加密密钥版本，关联数据绑定实例 ID 与字段名，主密钥由部署系统经 SQLite 之外的渠道注入，审计只记录设置变更和密钥版本；具体库与密文格式在阶段 0 的 ADR 中确定。

## 决定

- 库：RustCrypto `aes-gcm` 0.11（AES-256-GCM）。
- 主密钥由部署密钥系统通过 `LLM_MASTER_KEY` 注入。接受 64 个十六进制字符或解码后恰为 32 字节的标准 Base64。输入格式无效时停用后端 AI 配置，核心服务继续运行。主密钥仅由部署密钥系统保存。
- Base URL 与 API key 独立加密。每个字段每次加密都从操作系统 CSPRNG 生成新的 96 位 nonce。
- 关联数据（AAD）：`arxide|{instance_id}|{field_name}|{key_version}`，UTF-8 编码。`field_name` 取 `base_url` 或 `api_key`。`instance_id` 取 `instance_settings.instance_id`，即迁移时生成的 32 位十六进制随机值。
- 密文布局：`key_version`（u16 大端）‖ `nonce`（12 字节）‖ `密文 ‖ GCM 标签`。表中另存 `key_version` 列用于审计与轮换。
- 轮换：写入使用当前主密钥版本；读取按行内记录的版本取密钥。缺失对应版本或解密失败时报告 `llm_config_error`，不创建任务，核心功能继续可用。
- 审计事件仅记录配置版本、密钥版本、变更时间与操作者。

阶段 6 用 `LLM_MASTER_KEY_VERSION` 选择当前 u16 版本，默认 `1`。`LLM_MASTER_KEY_HISTORY` 由逗号分隔的 `版本=密钥` 组成，密钥编码与 `LLM_MASTER_KEY` 一致。保存新配置写入当前版本，为两个字段分别生成 nonce。管理员在 `/settings/llm` 检查生效版本和凭据状态。更新设置后，等待重试的旧配置任务会进入 `config_changed`。

## 替代方案

- **chacha20poly1305**：同样合规，且不依赖 AES 硬件指令；选择 AES-GCM 是因为它在 x86/ARM 服务器上有硬件加速且部署面最广。
- **aws-lc-rs 的 AEAD**：已在依赖树中（经 reqwest 的 rustls），但会为一项功能再引入一层 FFI 接口，不必要。

## 后果

- 备份与恢复必须同时恢复对应版本的主密钥；仅恢复数据库密文无法解密（工作流第 7 节已要求主密钥单独恢复）。
- 字段级 AAD 使跨实例或跨字段搬运密文必然解密失败，属于预期行为。

## 验证

阶段 0 记录方案。阶段 6 实现默认后端模式的凭据存储，测试往返加解密、字段交换、实例 ID 不匹配、错误主密钥、篡改密文、两字段及重复保存时的 nonce 独立性、缺失密钥版本返回 `llm_config_error`，并扫描日志与审计事件中的明文和密文副本。预览请求凭据由请求临时持有，适用 AC-008 的预览隔离检查。
