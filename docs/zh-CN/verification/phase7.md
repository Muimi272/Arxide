# 阶段 7 独立验收

[English](../../verification/phase7.md)

候选提交 `031f2f0d52638cdaaab1aa7f72513bd808bc9750`，schema v7，2026-12-11 UTC。子代理实施，主代理裁决 SMTP 重发和 PDF 边界，并从冻结的源码包复验。[机器可读报告](../../verification/phase7.json)

| 验收项 | 实测 |
| --- | --- |
| Windows x64 与参考 Linux x64 | fmt、锁定构建、Clippy、workspace 测试、空库迁移和 FTS 审计均通过，分别通过 143 和 145 项测试。Linux 另验证了 renderer 的执行位和抓取进程取消。 |
| v6 到 v7 升级 | 用阶段 6 二进制写入 72 篇论文及两个映射用户，再用候选升级。旧 migration 的校验值和样本业务数据保留，SQLite 完整性及外键检查通过。 |
| AC-201 邮件 | 无 SMTP 配置时 dry-run 本地生成两份各 20 篇的预览，默认取最近三个完整 UTC 日。排除已有标签的论文及不合格收件人，库状态不变。入队两条，重复入队零条。通过定向重试、已发送保护、旧 `smtp_rejected` 转为 `unknown`、假 sender 租约恢复与最终 `250` 确认测试。 |
| AC-202 缩略图 | 用 Poppler 24.02.0 实际渲染 `1706.03762v1`，得到 248×320、30,162 字节的 PNG。坏缓存返回 404，论文文本可读，清理后可重新排队。真实子进程替身确认固定参数和继承环境清理。另复验 0、1、40、41 页、坏文档、渲染失败与超时、租约回收和跨 LLM 模式的公开图片读取。 |
| 可观测性与可选配置 | SMTP 和 renderer 配置不全时 readiness 与四个核心页面正常。管理员诊断包含 FTS、推荐、AI、邮件与缩略图状态。匿名与普通账号得到相同 404。合成 SMTP 凭据、邮箱和路径未出现在诊断响应中，应用日志也未发现合成凭据。 |
| AC-006 浏览器 | Chromium 与 WebKit 各验证 360、390、768 和 1280 px 视口。覆盖邮箱字段、焦点、缩略图状态和 CSRF。原生 Chromium 200% 下有效宽度从 1280 变为 640，详情、资料和统计页无水平溢出。 |
| AC-007 扫描 | Gitleaks 扫描阶段 7 的三个提交，零发现。RustSec 零已知漏洞，PDF 依赖链上的 `ttf-parser` 0.25.1 有停止维护提示 `RUSTSEC-2026-0192`。 |

阶段 7 通过合并验收。SMTP 使用本地预览、合成响应和 fake sender。归档 `%LOCALAPPDATA%/Arxide/verification/phase7-031f2f0/` 保留冻结源码、验收脚本、日志、报告、9 张截图以及 `evidence.sha256`。
