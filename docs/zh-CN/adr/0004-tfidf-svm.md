# ADR-0004：TF-IDF 与线性 SVM 实现

[English](../../adr/0004-tfidf-svm.md)

- 状态：已决定（阶段 0）
- 日期：2026-12-10

## 上下文

AC-004 要求 Rust 特征管线与 Python 参考值对齐：词项映射一致，IDF 与非零分量绝对误差 ≤ `1e-5`，行 L2 范数误差 ≤ `1e-5`，至少 10 组查询的 Spearman ≥ `0.90`、Top 20 平均 Jaccard ≥ `0.75`；30,000 篇 TF-IDF 构建 ≤ 60 秒且 RSS ≤ 1.5 GiB，单标签 SVM 训练 ≤ 10 秒。风险表要求在阶段 0 完成 crate 或自实现的技术验证。

## 决定

- **自实现**，不引入机器学习 crate。管线为：预处理 → 分词 → 停用词 → 词与二元词组 → 词表（首次出现顺序 → 字母序 → 文档频次掩码 → `max_features` 截断）→ 平滑 IDF → `1 + ln(tf)` → L2 归一化 → 以 `float32` 存储并训练。
- 语义严格对齐 scikit-learn 1.0.1：
  - 预处理先小写再去除重音；纯 ASCII 直接返回，否则 NFKD 并丢弃规范组合类非零的字符；小写按字符逐个映射（不做希腊词尾 sigma 的上下文规则）。
  - 分词用 `(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b` 的 `findall` 语义，`\b` 为 Unicode 词边界。
  - 停用词在构造 n-gram **之前**过滤，二元词组用单空格连接。
  - `max_features` 存在时先按词项字母序排序再截断，保留项按字母序重新编号。
  - IDF 为 `ln((N + 1) / (df + 1)) + 1`；先次线性 TF，再乘 IDF，最后按行 L2 归一化。
- `max_features` 截断使用**确定性平局规则**：按总词频降序，平局按词项字母序升序。sklearn 使用不稳定的 `argsort`，在平局边界可能选出不同集合。
- SVM 采用与 liblinear solver 1（L2R_L2LOSS_SVC_DUAL）一致的对偶坐标下降：正则化平方 hinge、合成偏置特征（值为 1 且参与正则化）、类别权重 `n / (2 * n_class)`、参数 `C`、带种子的每轮洗牌（MT19937 + Lemire 有界随机，种子取自 `random_state`）、shrinking、停止准则 `PGmax - PGmin <= tol`。目标函数严格凹，解唯一。
- 参考环境固定为 Windows x64 CPython 3.9.13 + `numpy==1.21.4`、`scikit-learn==1.0.1`、`scipy==1.7.3`、`joblib==1.1.0`、`threadpoolctl==3.0.0`，参考输出固定 `random_state=0`（sklearn 默认 `None` 会让 liblinear 种子随机，两次拟合系数差约 `6.5e-6`）。
- 随仓库提交：`tools/reference/make_fixture.py`、`tools/reference/gen_reference.py` 与 `tests/fixtures/tfidf/{corpus.jsonl,tags.json,params.json,english_stop_words.txt,reference.json}`。夹具规模 300 篇，使 `max_features` 不生效，从而可以验证词表完全一致。

## 替代方案

- **linfa-linear 0.9 / smartcore 0.8**：阶段 0 只核对了能力范围，未做基准；两者的目标函数、类别权重与收敛行为都不保证与 sklearn 一致，且 30,000 篇稀疏规模下的速度未知。选择自实现以保证语义可控。
- **按文档顺序的对偶坐标下降**：在 30,000 篇语料上 10,000 次迭代、62 秒仍未收敛；liblinear 式的带种子洗牌 15 次迭代、0.30 秒收敛。因此顺序必须与参考一致。

## 后果

- 当 `max_features` 生效时（30,000 篇语料有 128,866 个候选特征），Rust 与 sklearn 的词表会有平局边界差异：30,000 篇上 20,000 个特征中有 189 个不同。此时逐分量比较不再有意义，AC-004 的 `1e-5` 分量门槛在固定参考语料（夹具）上验证，排序质量在大语料上用 Spearman 与 Top 20 Jaccard 验证。
- 训练顺序依赖 `random_state`，缓存键必须包含 `C`、正样本集合、特征代次与标签修订号（与开发计划一致）。

## 验证

原型 `spikes/src/bin/tfidf_svm_spike.rs`，参考由 `tools/reference/gen_reference.py` 生成。

夹具（300 篇，1,619 个特征，17,006 个非零分量，13 组查询）：

- 词表完全一致（共享 1,619，仅参考 0，仅 Rust 0，索引错位 0）。
- 最大绝对误差：IDF `4.441e-16`，非零分量 `1.665e-16`，行 L2 范数 `6.661e-16`，结构不匹配 0。
- 13 组查询 Spearman 均为 `1.000000`，Top 20 Jaccard 均为 `1.000`，Top 20 顺序在两种平局规则下均一致；权重误差 `2.0e-9` 至 `2.0e-8`。

30,000 篇语料（20,000 个特征，截断生效）：

- TF-IDF 构建 3.07–3.50 秒，进程峰值工作集 451.5 MiB。
- 13 组查询 SVM 训练 0.21–0.31 秒，峰值工作集同上。
- 词表重叠 19,811 / 20,000；IDF 误差 `8.882e-16`，行范数误差 `1.110e-15`。
- Spearman 最小 `0.999265`、平均 `0.999893`；Top 20 Jaccard 最小 `0.818`、平均 `0.964`。

阶段 0 原型通过上述门槛。100,000 篇的生产构建与训练耗时纳入阶段 5 基准。

## 阶段 5 生产工件与缓存

- schema v5 新增 `users.tag_revision` 与 `derived_artifacts.format_version`。标签及关联的实际增删改在同一事务更新修订号，导入和级联删除使用相同的触发器。标签写入独立于语料代次。发布回滚使用 v4 的一致快照，并按工作流对账切换后的用户写入。[备份与回滚](../WORKFLOW.md#10-回滚监控与事件处理)
- v1 工件将默认 TF-IDF 参数绑定到格式版本。文件依次保存魔数、格式版本、语料代次、矩阵维度、稳定递增的论文 ID、词项和 IDF、稀疏行偏移量、列索引、`f32` 分量和前述字节的 SHA-256。读取限制在 512 MiB，校验结构、代次、哈希和行范数。空语料和空词表都可发布，后者保留论文 ID 及空行。
- `arxide features build` 和服务维护共用 `features.lock`。构建从 SQLite 的同一读快照读取代次和按 `paper_id` 排列的输入，作者按 `position` 拼接。工件在 `DATA_DIR/features/` 写成临时文件，校验后改名为带实例 ID、代次和随机标识的不可变文件。短写事务复核代次后更新当前 `(kind, generation)` 指针。清理只处理当前实例的工件名，成功发布后保留活动工件。已取得内存快照的请求可用该代次完成。
- `features build` 输出一行 JSON，包含 `status`、`generation`、`format_version`、`papers`、`terms`、`nonzero` 和 `bytes`。新发布为 `built`，验明工件已有效为 `current`，二者退出 `0`。语料在操作期间推进则报告 `superseded` 并退出 `1`。SQLite、锁和 schema 错误使用维护命令通用退出码。
- 服务启动后立即探测，随后每两秒核对指针和文件元数据，每三十秒对未变化的文件重新执行流式校验。推荐以独立只读快照获取标签、修订号和过滤数据，同时处理最多四个此类请求，同一时间拟合一个模型。最近八次拟合的结果按访问顺序保留，同键并发共享一次拟合。缓存键包含工件格式、代次和文件标识、用户或论文作用域、正样本集合、标签修订号及 `C`。
- 主页按决策分数、`paper_id` 依次降序，同一模型的分数乘 `100` 展示。时间、已收藏和分页条件在同一请求快照中应用。`all` 选择当前用户的全部标签，逗号分隔选项按原始标签名匹配。缺失的选项会提示，可用选项继续参与训练。[生产基准](0010-benchmarks.md#阶段-5-生产推荐基准)

## 阶段 5 验收结果

候选 `a3a5118815a99ed1cb91723aa4ebd5e2339063d0` 通过 AC-004、AC-002 的工件校验项及 AC-103、AC-104 的推荐与词项解释项。固定 Python 夹具的 300 篇论文具有完全相同的 1,619 项词表和非零分量位置。生产实现的最大 IDF、非零分量和行范数绝对误差依次为 `4.441e-16`、`1.486e-8`、`1.604e-8`。13 组 Spearman 和 Top 20 Jaccard 均为 `1.000000`。真实 30,000 篇与 100,000 篇结果已记录。[性能与真实语料对照](0010-benchmarks.md#阶段-5-验收结果)

- 干净源码的 Windows Rust 1.99.1 和 Ubuntu 24.04.5 Rust 1.100.1 均通过 `cargo fmt --all -- --check`、锁定构建、`cargo clippy --workspace --locked --all-targets -- -D warnings` 和 `cargo test --workspace --locked`，分别通过 121 和 122 项测试。验收使用两个 Cargo 编译作业。空库迁移至 schema v5，`db migrate --check` 和 `index audit` 通过，复跑 `features build` 从 `built` 变为 `current`。
- 专项测试覆盖 v4 到 v5 升级、迁移与工件发布失败回滚、导入幂等、标签增删与论文级联清理、同键并发拟合、缓存失效及其容量。构建中推进语料时拒绝发布旧代次，并保留已打开的旧工件供进行中的请求使用。文件损坏、缺失、版本不符和重启后落后代次均验证可重建。
- Playwright 1.65.2 在 Chromium 159 与 WebKit 27.2 分别验证 360×800、390×844、768×1024 和 1280×800。人工审阅筛选、推荐和词项权重截图。浏览器验证标签与单篇推荐、过滤和分页、当前账号范围、词项权重、并发请求及两种运行模式的工件恢复。阶段 4 的身份、标签和 200% 缩放场景通过回归。[浏览器与恢复结果](../../verification/phase5-browser.json)
- 阶段 5 候选的 Gitleaks 扫描无命中，RustSec 审计退出 0。审计仍报告可选 PDF 原型依赖 `ttf-parser` 停止维护。[依赖通告](https://rustsec.org/advisories/RUSTSEC-2026-0192)
