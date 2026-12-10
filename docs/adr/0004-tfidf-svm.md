# ADR-0004：TF-IDF 与线性 SVM 实现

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

全部门槛通过。尚未验证：100,000 篇规模的构建与训练耗时（阶段 5 基准）。
