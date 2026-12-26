# FlakeMint 实施与验证方案

2026-12-26 · 初始版本 0.1.0 · 本地开发阶段

## 1. 交付边界

以 houseme/snowflake-rs 的 snowflake_me 2.4.0 为基线，标签 2.4.0 指向
`a010692411adf494970e211ae418b707fc66c428`。原项目继续维护 2.x。新目录
`../flakemint` 独立构建，包名和导入名均为 `flakemint`。先保存本文，再迁移源码。
新项目保留 MIT 和 Apache-2.0 双许可证、作者和文件头。首轮不注册名称、不建远端、
不打标签、不发布包。先设置 `publish = false` 并移除自动发布步骤。

| 需求 | 选择 | 交付依据 |
| --- | --- | --- |
| 已有系统兼容 | 保留 Snowflake、Builder、SnowflakeId、编解码、可调布局、时钟策略和已有 Cargo 特性 | 老测试套件和位级向量 |
| 多线程高频发号 | 独立的 Nivo 工作句柄，共享一个原子游标，本地持有不相交的序列段 | Loom、并发集合校验、争用基准 |
| 容忍短时过载与小幅回拨 | 显式逻辑时间上限，0 表示不允许领先 | 冻结、跨毫秒、回拨、上限、恢复测试 |
| 保持精简 | 复用 ID、时钟、原子类型和错误；无后台任务、数据库、运行时、全局线程注册或新运行依赖 | Cargo 清单、代码审查、no_std 验证 |

Nivo 是本项目的实验性实现名。分段预留和逻辑时间是通用设计手段，性能收益以实测为准。
默认推荐已有应用继续使用 Snowflake。需要严格按分配次序排序、自定义位宽、阻塞等待或精细回拨策略时也用 Snowflake。

## 2. 在独立目录落地

1. 在旧库执行 `git rev-parse '2.4.0^{}'` 和 `git status --short`。仅从上述提交导出
   Cargo 清单和锁、许可证、Rust 工具链配置、src、tests、benches、examples、fuzz 和适用的 CI。
   排除本地缓存、原仓库 Git 数据、发布凭据及其他无关文件。目标已存在时先核对，禁止覆盖未知内容。
2. 在新库保存 `docs/FLAKEMINT.md`，保持最初方案与旧库一致。使用独立的 Git main 分支。
   替换依赖名、导入、rustdoc、测试、示例、基准和 fuzz 清单。保留来源说明，清掉旧包发布链接和徽章。
   只更新本包的锁文件记录。建立独立的中英文 README、更新日志和基准说明。
3. 先跑兼容套件，再写 Nivo 行为测试、实现与例子。首次开发可通过
   `flakemint = { path = "../flakemint" }` 从相邻业务工程试用，无需依赖未发布的版本。
4. 统一用 Rust 和 Cargo 进行测试。CI 只做校验，不继承原库的发布工作流、凭据或制品上传。
   本地验证清单见第 6 节。测量记录单独写入新库的 docs，注明哪些检查未执行。

## 3. 数据契约与接口

| 字段 | 位号 | 解释 |
| --- | --- | --- |
| 符号 | 63 | 恒为零 |
| 时间 | 62..22 | 从 1640995200000（2022-01-01 UTC）起的 41 位毫秒偏移 |
| 节点 | 21..12 | 0 到 1023，对应经典默认布局的 (data_center_id << 5) OR machine_id |
| 序列 | 11..0 | 0 到 4095，按节点和编码毫秒独立 |

默认 Snowflake 的 compose、decompose 和 id_range_at 可直接处理 Nivo ID。
自定义布局须自行隔离。编号 0 是合法 ID。时间字段溢出永不回绕。
同一 ID 空间内节点由部署方独占，**严禁让两个独立生成器在同一节点和重叠时间区间发号**。
编码中没有算法标志，Snowflake 和 Nivo 同样受此限制。

| 接口 | 语义 |
| --- | --- |
| `Nivo::new(node_id, max_lead_ms)` | 系统时钟或 no_std 全局时钟，两个参数均为 u16。节点超界拒绝构造 |
| `Nivo::with_clock(node_id, max_lead_ms, clock)` | 注入线程安全、返回 Unix 毫秒 i64 的回调，配置在所有句柄间共享 |
| `clone()` | 新工作句柄只共享时钟、节点、上限和原子游标，不复制未发完的区间 |
| `try_next_id(&mut self)` | 返回 Result<Option<SnowflakeId>, Error>。无容量时返回 None，由调用方安排重试 |
| `try_reserve_ids(&mut self, limit)` | 返回拥有区间的迭代器，至多 limit 个且不跨编码毫秒，可短批或空批。0 不读时钟、不改状态 |

每个长期工作线程或异步任务持有一个可变句柄。不要每次请求都新建或 clone。
不提供隐式等待，调用方可在 None/空批时使用自己的限时退避。回调本身可能阻塞。
创建共享状态允许一次堆分配。常规单发和预留只做整数运算、时钟读取和必要的原子操作。
无 std 时需要 alloc 和 64 位原子，时钟由调用方提供。首版不引入通用算法 trait 或多层适配器。

## 4. Nivo 状态机

共享原子保存**下一个可预留位置**，逻辑票号为 `(elapsed_ms << 12) | seq`。
节点固定，在输出时插入。游标从 0 起，终点为排他的 2^53。每份句柄保存未消费区间和下一次预留量。

1. 读取时钟并检查 epoch 和 41 位上限。对任何实际发放的区间，都要求
   `wall_ms <= encoded_ms <= wall_ms + max_lead_ms`，以本次时间样本为准。读取时钟与 CAS 不是一个事务。
   首次时间在 epoch 前返回 BeforeEpoch，字段耗尽返回 OverTimeLimit。
2. 本地有未消费序列时，仍校验当前时间。若编码毫秒早于墙钟则放弃旧段，禁止回收。
   若领先超过上限则返回 ClockDriftExceeded，不发出该段。恢复后重试。
   命中有效段不写共享游标。显式批量先返回本地可用的连续前缀，不能越过未消费段后再倒序返回。
3. 需要新段时读取游标。取 `start = max(cursor, wall_ms << 12)`。
   若上一次已预留时间超过领先上限，返回 ClockDriftExceeded。若上一次仍合法、
   但当前段需要进入超限的下一毫秒，则返回 None 或空批。不能把正好用完的毫秒误报为回拨。
   达到全局终点后不可再预留，其他句柄已拥有的有效尾段仍可消费。
4. 用 `end = start + min(request, 4096 - (start & 4095))`，先截断再加，避免 usize::MAX 引发溢出。
   CAS 成功独占 [start,end)，失败后依据最新游标重新计算。跨线程不发布其他可变数据。
   Loom 走同一个生产算法，分别覆盖强弱 CAS。禁止用越界后撤销的 fetch_add。
5. 单发按需动态分片。首次只取 1 个，同一毫秒内连续耗尽则按 1、2、4、8、16、32、64 递增。
   跨物理毫秒回到小段，避免冷工作线程长期占用容量。显式批量按请求截断，不隐式多拿。
   与固定切分节点位相比，空闲线程没有永久配额。代价是丢弃句柄时最多可能浪费 63 个自动预留 ID。
6. 位拼接为 `(logical_ms << 22) | (node_id << 12) | sequence`。
   返回的迭代器无需借用句柄。被丢弃的预留、被取消的请求都不会回收。连续预留并不保证业务 ID 无间隙。

### 不变量与反例

- 同一共享实例的成功 CAS 在单个原子上有全序，游标严格增加，下一段起点不小于上一段终点。
  固定节点下，票号与 ID 一一对应。句柄只消费各自区间，clone 不复制区间，因此不会重发。
- 一个工作句柄按预留顺序递增。不同句柄可能先返回较大的号，再返回另一段较小的号。
  不以跨线程完成顺序或数据库提交顺序推断因果关系。提前消费未来时间会影响按时间查询的边界。
- 领先上限 L 在冷启动冻结时最多允许 4096 × (L+1) 个预留。上限为 0 时一毫秒只能预留 4096 个。
  领先只提供短时突发余量，不能提高固定格式每秒约 409.6 万个 ID 的持续容量。
- 回拨约束逐次按句柄采样。禁止无限推进逻辑时间。进程重启会失去游标，时钟回拨、
  双主或重叠部署可能导致重复，库不提供跨进程租约、持久化或单调时钟服务。

## 5. 实战接入、迁移和回退

1. 选一组从未与现网重叠的节点。例，数据中心 3、机器 7 对应节点 103。
   先用 L=0 和独立测试表。比较 Nivo 与经典解码结果、符号位、编码/解码、查询上下界。
2. 每个进程只初始化一次，按工作线程 clone。短批按实际数量提交。
   空批让出执行权并在业务截止时间内重试。超界回拨时暂停该节点并检查授时；不要重建生成器清空状态。
3. 观测每秒成功数、空批率、每批实际大小、回拨错误、编码时间减墙钟的分位值、p99/p99.9、
   CPU 和数据库唯一键冲突。初始不启用时间领先。确认下游能处理未来时间后才小范围试 L=1。
4. 灰度可按隔离节点从 1% 到 10% 再到全量。重复、符号位异常、时间超界立即停发。
   同负载尾延迟或 CPU 持续恶化时暂停扩容。回退先停旧工作句柄、等待在途请求清空，再切换新节点。
5. 复用节点前须有独占权，墙钟必须严格大于历史预留的最大编码毫秒。
   业务若依赖重启安全，需外部持久化安全上界并在发号前完成写入或使用新的独占节点；
   单靠最后一条已提交业务记录无法覆盖预留和崩溃窗口。无法证明上界时不要复用该节点。

## 6. 验收矩阵与可执行命令

从新库根目录执行。工具链使用 stable，Loom 按两种 CAS 串行执行。

```sh
cargo +stable fmt --all --check
cargo +stable clippy --locked --all-targets --all-features -- -D warnings
cargo +stable clippy --locked --all-targets --no-default-features -- -D warnings
cargo +stable test --locked
cargo +stable test --locked --all-features
cargo +stable test --locked --no-default-features
cargo +stable test --locked --no-default-features --features serde
cargo +stable test --locked --release
RUSTFLAGS="--cfg loom" cargo +stable test --locked --test loom_test
RUSTFLAGS="--cfg loom" cargo +stable test --locked --test loom_test --features use-strong-cas
RUSTDOCFLAGS="-D warnings" cargo +stable doc --locked --no-deps --all-features
RUSTDOCFLAGS="-D warnings" cargo +stable doc --locked --no-deps --no-default-features
cargo +stable run --locked --example nivo
cargo +stable test --locked --release --test nivo -- --ignored --nocapture
cargo +stable test --locked --release --test stress -- --ignored --exact stress_polls
cargo +stable bench --locked --bench bench -- --test
cargo +stable bench --locked --bench bench -- 'nivo/'
```

| 项目 | 检查与失败条件 |
| --- | --- |
| 兼容性 | 运行迁入的全部原测试，按默认布局比较跨节点拼接、解析和编码。API、ID、默认 epoch 变化即失败 |
| 动态分段 | 大小 0、1、边界、usize::MAX，跨 tick、提前丢弃、clone、旧段过期、短批与空批。出现倒序或重复即失败 |
| 时间 | 冻结时严格与容许领先的精确容量，刚好到阈值及超界回拨、恢复、epoch 前、最后毫秒和最终 i64::MAX |
| 并发 | Loom 枚举竞争、临界点、克隆及剩余段。多线程压测汇总后排序逐个校验，不允许重复、字段串位、单句柄倒序或永久自旋 |
| 性能 | 固定时钟分别测单线程和并发，使用相同 ID 数、时钟回调和构造位置。预热并排除线程创建、验证和排序。真实时钟单列，不混淆容量和 CPU 开销 |

对照实验按 A1/B1/B2/A2 重复，A 为经典，B 为 Nivo。先看两次 A 是否漂移超过 5%，
超过时重测或只报告观察值。固定时钟对照每轮不超过 4096 个 ID，保留未用尾段的余量。
并发测试中超时、错误、零样本或吞吐靠少发 ID 获得的结果均无效。
不把模型测试当作跨机证明，不把局部加速当作生产 SLA。

## 7. 交付与后续

首轮验收产物为本方案、独立 Cargo 项目、源码、双语说明、可执行示例、兼容测试、
Nivo 边界和并发测试、Loom、基准及实测记录。审查差异时重点确认经典路径没有增加 Nivo 判断、
没有自动落入同一节点的两个生成器、没有旧包自动发布配置。首次对外发布前重新检查名称、
代码来源、版本策略、独立 CI 和迁移说明。发布、远端创建和对外性能承诺单独决策。
