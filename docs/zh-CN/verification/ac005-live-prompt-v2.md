# AC-005 真实模型验证与质量抽检

[English](../../verification/ac005-live-prompt-v2.md)

2026-12-11 UTC，在提交 `e42d4b05addab2b76bcb591b0f37f66f7cfdf1f5` 上使用 `https://mdkj.lol/v1` 的 `gpt-6.2-sol` 验证英文提示词 v2、`paper_summary` Schema v1 和主题表 v1。使用 20 次请求，其中 18 次生成速读、2 次验证 Schema 约束。每次独立发送，应用侧自动重试为零。[请求与逐篇结果](../../verification/ac005-live-prompt-v2.json) · [接口契约](../adr/0006-llm-provider-schema.md)

## 严格 Schema 验证

18 篇论文均使用固定版本的公开标题和摘要。测试调用 Arxide 的 `input::prepare`、`HttpProvider` 和 `provider::interpret`，核对发出的 `response_format.type` 为 `json_schema`、`strict` 为 `true`、七个必填字段和主题枚举符合契约。18 个响应均为 HTTP 200，返回模型字段为 `gpt-6.2-sol`，`finish_reason` 为 `stop`，且通过应用本地校验。

另用两次请求发送同一段要求返回 `arxide_prompt_only` 的提示。在 `strict: true` 且字段只允许枚举值 `arxide_schema_only` 时，接口返回 `arxide_schema_only`。省去 `response_format` 后，接口返回 `arxide_prompt_only`。两次均为 HTTP 200。

## 质量抽检

从 `arxide-rc-eval-v1` 的忠实度样本中，按评审 ID 对六个主分类各取前三篇。阶段 8 的 30,000 篇源语料及固定样本清单与实测报告的 SHA-256 一致，逐篇核对了论文版本及标题摘要的校验值。两个子代理先独立读取原始摘要和主题定义，16 篇的标签集合一致，其余两篇在发起模型请求前依据摘要复核。忠实度评分逐篇对照实际输入的标题与摘要。

| 项目 | 抽检结果 |
| --- | --- |
| 事实忠实度 | 13 篇 5 分，5 篇 4 分。关键数字、比较基线和适用范围有原文支持，4 分样本的措辞或遗漏见逐篇记录 |
| 英文正文和关键词 | 16/18 篇通过语言检查。`2611.14171v1` 的简述句末多出三个西里尔字母，`2612.10774v1` 多出一个阿拉伯字母 |
| 缺省标记 | 8 个字段使用完整值 `Not stated in the source`。18 篇均未出现旧中文缺省词或把新标记嵌进句子 |
| 主题分类 | 6/18 篇的标签集合与代理参考完全一致。按固定 25 个主题 ID 计算 macro-F1 为 0.419，零支持 ID 记 0。仅对本次有参考标签的 17 个 ID 计算时为 0.617 |

本批样本覆盖 17 个参考主题，按全表计分时最高可得 0.680。

分类分歧包括多智能体优化论文 `2612.02477v1` 被标为 `unclassified`，以及跨语言模型迁移可解释性工具的 `2611.12675v1` 只得到优化与泛化标签。图像生成、医用影像分割、语言模型循环层等样本的结果与参考标注逐篇可查。[标签与评分](../../verification/ac005-live-prompt-v2.json)

## 发布状态与复核

指定模型在英文提示词 v2 源码上的严格 Schema 冒烟通过。18/18 篇达到事实忠实度 4–5 分，满足现行 AC-005 的 90% 门槛。逐篇语言结果和分类分歧作为抽检证据登记。JSON 的 `human_quality_gate` 记录了实测当时的验收要求。[现行 AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-速读与分类) · [发布记录](../RELEASE_RECORD.md)

机器可读报告保留输入哈希、请求与响应哈希、主题预测、代理参考、逐篇评语和原始证据校验值。本地原始摘要、通过校验的输出、独立参考标注、调用流水与复测脚本归档于 `%LOCALAPPDATA%/Arxide/verification/ac005-live-prompt-v2-20261211/`。[机器可读报告](../../verification/ac005-live-prompt-v2.json)
