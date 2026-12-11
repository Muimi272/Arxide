# ADR-0011：可选邮件 provider

[English](../../adr/0011-mail-provider.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

开发计划把邮件推荐列为可选运营能力（P2，AC-201），要求管理员可 dry-run 生成预览、用户必须有有效邮箱和达到最少已标记论文数、发送失败可单独重试且不重复发送、日志不写入完整邮箱或 provider 密钥。上游使用 SendGrid。部署方选择通用 SMTP。

## 决定

- provider 为 `lettre` Tokio/rustls SMTP，支持 mandatory STARTTLS 与认证，凭据来自配置层（`MAIL_SMTP_HOST`、`MAIL_SMTP_PORT`、`MAIL_SMTP_USERNAME`、`MAIL_SMTP_PASSWORD`、`MAIL_FROM`）。连接及传输各有有限超时，限制并发为一个。未配置或 `MAIL_ENABLED=false` 时，邮件发送队列停止领取且核心运行不受影响。
- 推荐逻辑沿用上游结构：读取同代 TF-IDF 工件并使用生产标签拟合缓存。每个用户非空标签独立训练 SVM（`C=0.01`、类别平衡），先过滤 `[from,to)` 时间窗，再排除该用户任意标签中已有的论文。多标签按论文取最高分，以评分和 `paper_id` 降序稳定排序后取前 20。用户至少有一篇不同已标记论文，邮箱须符合账户已有校验。
- `arxide mail digest --dry-run [--from UTC --to UTC]` 可没有 SMTP 配置，使用只读数据库生成序号对应的 Askama HTML 预览。缺省时间窗锚定 UTC 日期，取最近三个完整自然日，不连接外网、写任务或输出收件人。
- 发送任务以 `(user_id, 窗口起点, 窗口终点)` 为唯一键。事务内写入 `sending`、attempt 与租约，事务外检查租约再连接 SMTP。构造邮件、连接、TLS 或认证阶段的确定失败归为 `failed`，允许管理员或 cron 用 `--retry <job_id>` 指定重试。最终 SMTP `250` 响应确认 `sent`。`lettre::send` 的错误不提供拒绝阶段，因此传输拒绝、超时、断线和非预期响应归为 `unknown`。租约回收也将旧发送标为未知，旧尝试不能更新结果。`sent` 和 `unknown` 拒绝定向重试。
- 日志与指标只记录任务状态、错误类别与脱敏标识，不写完整邮箱地址、provider 密钥或邮件正文。

## 替代方案

- **SendGrid HTTP API**：与上游一致但绑定单一厂商，部署方已选择通用 SMTP。
- **不实现邮件**：计划把邮件列为可选能力，但工作流与 CLI 契约已包含 `arxide mail digest --dry-run`，因此保留实现。

## 后果

- SMTP 凭据成为新的部署密钥项，需要与主密钥同等管理。
- 邮件发送属于阶段 7 的交付内容，阶段 0 只固定接口与配置形状。

## 验证

阶段 0 未做原型。阶段 7 用 dry-run 与 fake sender 验证，不连接生产发送服务。
