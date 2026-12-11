# 阶段 6 独立验收

[English](../../verification/phase6.md)

候选提交 `c36503b66c3f15574aadd8394c13aaec44e613cb`，schema v6，2026-12-11 UTC。子代理实施，主代理冻结候选、审核和验收。速读使用 prompt v1、Schema v1 和主题表 v1，适配器 ID 为 `openai_chat_completions`。[机器可读报告](../../verification/phase6.json)

| 验收项 | 实测 |
| --- | --- |
| Windows x64 与参考 Linux x64 | 干净源码各通过 fmt、锁定构建、Clippy、workspace 测试、迁移及 FTS 审计。分别通过 134 和 135 项，Linux 另覆盖真实进程取消。 |
| v5 到 v6 升级 | 用阶段 5 二进制建库，导入 10 篇合成旧论文并预置 AI 骨架行。保留旧迁移校验值、论文、FTS、标签、配置密文、任务和主题修订，外键与完整性检查通过。 |
| 队列与公开 HTTP | 进程内 provider、PDF 和 DNS 替身覆盖缺 key、无效认证、429、5xx、超时、无效输出、额度、重复操作、主动取消及跨用户隔离。租约过期后，旧尝试受到派发及结果写入检查保护。 |
| 两种模式与凭据 | Chromium 与 WebKit 各测四个视口。覆盖管理员与普通用户权限、CSRF、前端推进行为、空 key、刷新清除凭据、真实输入校验、浏览器响应夹具中的认证终止与限流等待，以及同库后端→预览→后端重启。字段级 nonce 独立，密文跨模式保留。金丝雀扫描涵盖响应、HTML、浏览器存储、应用日志及 SQLite。 |
| 依赖和敏感值 | Gitleaks 无发现，RustSec 0 个已知漏洞。`RUSTSEC-2026-0192` 标记生产 PDF 依赖链中的 `ttf-parser` 0.25.1 已停止维护。 |

完整命令、平台日志、20 张截图及校验值归档于 `%LOCALAPPDATA%/Arxide/verification/phase6-c36503b/`。浏览器的限流与成功展示使用响应夹具，服务端请求、恢复和状态语义由真实 HTTP 路由与进程内替身测试覆盖。

阶段 6 的实现通过独立合并验收。阶段结束时，真实参考模型的严格 Schema 验证与当时要求的人工质量评审均为待验。[后续实测](ac005-live-prompt-v2.md) · [现行 AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-速读与分类)
