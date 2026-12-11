# ADR-0009：身份与会话

[English](../../adr/0009-identity.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

Arxide 需要保留旧用户的标签归属，生产账号通过稳定的外部主体认领。首版生产部署采用受信任前置认证，权限由部署映射，AC-007 验证代理信任边界与签名会话。

## 决定

- 定义 `IdentityAdapter` 抽象，输入为请求上下文，输出为 `(issuer, subject, username, email, roles)` 或匿名。
- **生产适配器采用受信任前置认证。** 代理清除客户端提供的身份头，再根据认证结果写入配置的身份头。应用按实际 TCP 对端地址匹配受信任代理 CIDR。只有匹配成功时，登录入口才使用身份头建立 Arxide 会话。其他来源携带的身份头按匿名处理。
- **开发适配器：本地用户名登录**（无密码）。仅在显式启用且非生产环境时可用；生产环境启用该适配器时启动失败。
- 阶段 4 要求同时配置 `TRUSTED_PROXY_CIDRS` 与 `TRUSTED_PROXY_ISSUER` 才启用前置认证。代理身份头默认为 `X-Arxide-Subject`、`X-Arxide-Username` 与 `X-Arxide-Email`，由对应的 `TRUSTED_PROXY_*_HEADER` 配置覆盖。主体为必需项，用户名缺省时取主体。重复或合并后的歧义身份头按匿名处理。开发登录使用独立的固定 issuer。
- 阶段 1 建立 `IdentityAdapter` 抽象，阶段 4 接入受信任前置认证。内置 OIDC 适配器在出现实际部署需求时通过同一接口实现。
- 用户表以稳定的 `user_id` 为主键，`(issuer, subject)` 唯一；前置认证的 `issuer` 为部署配置的固定字符串，`subject` 为代理提供的稳定主体标识。
- 管理员权限由部署配置把主体映射到 `admin` 角色，不在代码中硬编码。
- 登录在同一 SQLite 事务中按 `(issuer, subject)` 复用或建立账号，撤销旧会话并签发新会话。已认领账号的个人资料和标签保留。读取用户会话时按稳定身份和当前部署映射计算角色，配置更新后的重启可撤销此前授予的管理员权限。
- 会话：Cookie 只携带签名后的会话标识，服务端 `sessions` 表保存可撤销会话与到期时间；签名使用部署注入的会话密钥（HMAC-SHA256），支持按密钥 ID 轮换；生产配置没有默认密钥，缺少密钥时启动失败。
- Cookie 属性为 `HttpOnly`、`SameSite=Lax`，生产环境启用 `Secure`。登出撤销 Arxide 会话并清除 Cookie。重新登录时从登录入口建立新会话。
- 匿名访客可浏览公开论文；预览模式按匿名会话 ID 授权与限流；使用实例付费凭据的后端速读需要登录与配额。

## 替代方案

- **直接实现 OIDC**：部署方已选择前置认证，先实现前置认证可更快交付；OIDC 作为同一抽象下的第二个实现保留。
- **继续使用上游用户名即身份**：AC-007 明确禁止，放弃。
- **无状态 JWT 会话**：无法即时撤销，与 `sessions` 表的设计冲突，放弃。

## 后果

- 应用端口仅允许受信任代理直连。生产部署检查代理地址限制、身份头清理和匿名访问路径。
- 阶段 2 由部署管理员通过 `db import --identity-map` 提供归属，匹配后记录旧用户名与目标 `user_id` 的绑定。未映射用户的资料和标签保留在受控的旧库快照与导出包。登录身份始终由受信任适配器确认。[导入与认领规则](../DEVELOPMENT_PLAN.md#旧账号归属)

## 验证

阶段 0 记录方案。阶段 1 建立会话与适配器骨架，阶段 4 完成登录、登出、代理信任边界、CSRF 与跨用户隔离的 HTTP 集成测试，阶段 8 复验部署配置与身份流程。

阶段 1 已交付并验证：

- `IdentityAdapter` 抽象与唯一的 `AnonymousAdapter` 实现；阶段 1 不信任任何身份头，携带身份头的请求仍为匿名。
- `sessions` 表中的可撤销会话（创建、读取、撤销、`last_seen_at`、过期清理）与签名 Cookie：值为 `<session_id>.<key_id>.<signature>`，HMAC-SHA256 常量时间比较。
- `SESSION_SECRET` 密钥环 `kid=<base64url 密钥>[,<kid>=<base64url 密钥>…]`：首项签发新 Cookie，全部项验签，密钥至少 32 字节，格式非法或重复 ID 时启动失败；生产环境缺少密钥时启动失败，开发环境使用进程内临时密钥并告警。
- Cookie 属性 `HttpOnly`、`SameSite=Lax`、`Path=/`、`Max-Age`，生产环境追加 `Secure`。
- 阶段 1 的请求从 Cookie 解析会话。阶段 4 从 Cookie 确认会话后，根据关联用户的稳定身份和当前部署映射恢复角色。
- 测试覆盖：匿名会话往返、篡改与畸形 Cookie、过期与已撤销会话、密钥轮换、Cookie 属性、用户会话的创建/更新/清理、畸形密钥环、生产缺密钥。

## 阶段 4 验收结果

候选提交 `52b5dc3c6f93c241f50deae241005cce152ddb60` 通过阶段 4 退出条件。Windows Rust 1.99.1 与 Ubuntu 24.04.5 Rust 1.100.1 均在干净源码中执行 `cargo fmt --all -- --check`、`cargo build --workspace --locked`、`cargo build --locked -p arxide`、`cargo clippy --workspace --locked --all-targets -- -D warnings` 及 `cargo test --workspace --locked`，分别通过 104 和 105 项测试。两端空库迁移至 schema v4，`db migrate --check` 通过，`index audit` 为 `clean`。Linux 用 `umask 077` 验证数据目录为 `0700`、数据库为 `0600`。

- AC-006 与相应的 AC-003、AC-103、AC-104 检查通过。Playwright 1.65.2 在 Chromium 159 与 WebKit 27.2 分别验证 360×800、390×844、768×1024、1280×800。检查覆盖列表、重音检索、筛选、随机分页及浏览器返回、历史 arXiv ID、详情速读状态、资料、统计与关于。人工审阅四个目标视口的截图。360px 下验证筛选器键盘焦点和开合，以及筛选、分页和标签操作的触控。Chromium 另以浏览器原生 200% 缩放检查七条公共页面路径。各检查均未发现主内容水平溢出。[浏览器结果](../../verification/phase4-browser.json)
- AC-007 阶段 4 适用检查通过。使用两个合成旧账号，经独立 TCP 来源的代理验证客户端身份头清理、可信来源校验、稳定身份认领、邮箱与标签隔离、CSRF 拒绝和登出后旧 Cookie 失效。Chromium 经本地 HTTPS 测试代理另验证生产 Cookie 的 `Secure`、`HttpOnly`、`SameSite=Lax` 及登录轮换。阶段提交的 Gitleaks 扫描无命中，RustSec 审计退出 0，报告既有的可选 PDF 原型依赖 `ttf-parser` 停止维护。[依赖通告](https://rustsec.org/advisories/RUSTSEC-2026-0192)
