[English](./README.md) | 简体中文

# 高可用协议的 TLA+ 规约

五个可执行的 TLA+ 模型，覆盖多个无状态 Director 共享一个权威 Store、Cell 会故障、
排空与重启时，保证 fast-relay 正确性的控制面协议。TLC 在有界配置内穷举检查每个
模型，同时检查 23 个变异体：去掉一条协议规则后的同一模型，TLC 必须给出反例拒绝它。

模型描述的是协议本身，不对应 Rust 代码的某个具体提交。

| 模型 | 协议 | 不同状态数 | 抓到的变异体 |
|---|---|---:|---:|
| [`RouteEpochFencing`](./RouteEpochFencing.tla) | placement epoch 与 `409 epoch_stale` 隔离 | 58,304 | 4 |
| [`CellEvacuation`](./CellEvacuation.tla) | 排空、迁移、回滚或接替、deadline、undrain | 204,420 | 6 |
| [`RevokeConvergence`](./RevokeConvergence.tla) | 吊销推送、心跳对账、保留期 | 62,615 | 4 |
| [`AdmissionSelectorCAS`](./AdmissionSelectorCAS.tla) | Cell 准入选择器的 compare-and-set | 71,777 | 4 |
| [`JwksKeyRotation`](./JwksKeyRotation.tla) | 密钥轮换与 Cell 侧 JWKS 跟随器 | 65,780 | 5 |

## 运行

```sh
bash scripts/run-tla-check.sh                  # 5 个模型与 23 个变异体
bash scripts/run-tla-check.sh CellEvacuation   # 单个模型及其变异体
```

需要 Java 11 或更高版本以及 `curl`。首次运行会从 `tlaplus/tlaplus` 的 release 下载
`tla2tools.jar` v1.8.0 到 `$TMPDIR/fast-relay-tla` 并校验 SHA-256，仓库内不提交任何
二进制。整套检查在笔记本上约一分钟。

| 变量 | 含义 |
|---|---|
| `JAVA` | Java 可执行文件，默认取 `PATH` 上的 `java` |
| `TLA_CACHE_DIR` | `tla2tools.jar` 的存放目录 |
| `TLA_WORKERS` | 通过性检查使用的 TLC worker 线程数，默认 `auto` |
| `TLA_LOG_DIR` | 保留每次运行的完整 TLC 输出 |

运行以 `TLA+ check: PASS (28 runs)` 结束；失败时输出 `FAIL` 以及每个失败项的 TLC
输出末尾。`.github/workflows/tla.yml` 在 `spec/tla/`、脚本或 workflow 变更时，用
Temurin JDK 17 运行同一个脚本。

## 模型如何被检查

模型依赖的每条协议规则都是一个布尔常量。

- `<Model>.cfg` 把所有规则设为 `TRUE`。TLC 不得发现不变式违反、性质违反或死锁。
- `<Model>_Buggy_<Rule>.cfg` 恰好把一条规则设为 `FALSE`，并在 `\* EXPECT:` 行写明
  TLC 必须报告被违反的性质。TLC 没有带着反例轨迹报告该性质，脚本就失败。变异体用
  单 worker 检查，所以安全性反例是最短的且每次运行相同；活性反例是一个 lasso，长度
  可能变化。

一个被抓到的变异体说明两件事：这条规则是必需的；这条性质不是碰巧成立的。

性质分三类：

- **invariant（不变式）**：关于状态的谓词；
- **action（动作性质）**：`[][...]_vars`，关于单步的安全性质，用于约束"一步可以做
  什么"；
- **temporal（时序性质）**：活性性质，只在模型 `Fairness` 公式声明的弱公平性下成立。

## RouteEpochFencing

一个 endpoint 及其 Host，由两个在 `/v1/assign` 上竞争的 Director 安置。每个 Director
先读取 placement `(cell, epoch)`，再按读到的值提交；迁移 Host 会铸造 `epoch + 1`。
lease、assignment ticket 与 Cell 的 seat report 都携带签发时的 epoch。Cell 会崩溃重启、
在仍持有 Host seat 时被误判失败、被排空；seat report 会延迟、乱序到达。

边界：2 个 Director，2 个 Cell，1 个 Dialer，1 次崩溃或误判，每个 Cell 至多排空一次
且不排空最后一个，2 条在途 seat report。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `MonotonicEpoch` | action | `route.epoch` 永不下降 |
| `NoSplitBrainAdmission` | invariant | splice 只会被当时权威的 `(cell, epoch)` 接纳，因此同一个 epoch 不会在两个 Cell 上接纳 |
| `EventualFailover` | temporal | epoch `e` 的 placement 一旦不可服务，Host 最终会落座在一个运行中、健康、未排空的 Cell 上，且 epoch 大于 `e` |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `AssignWithoutCAS` | `/v1/assign` 只按它读到的 placement 提交 | `MonotonicEpoch` | 9 个状态 |
| `VerifyIgnoresEpoch` | lease verify 要求当前的 `(cell, epoch)` | `NoSplitBrainAdmission` | 7 个状态 |
| `StaleSeatReportOverwrites` | 针对其他 `(cell, epoch)` 的 seat report 被拒绝 | `MonotonicEpoch` | 9 个状态 |
| `DrainLeavesHostSeated` | 排空中的 Cell 通知 Host 去申请新 placement | `EventualFailover` | lasso |

假设：Director 的 verify 与 Cell 的 splice 登记是同一步，发生在 Store 事务处；被
Store 判定失败的 Cell 失去 placement，回到它需要新的 epoch；seat report 会延迟、乱序
但不丢失；故障次数有限，崩溃的 Cell 会重启。

## CellEvacuation

一个 Cell（Source）的撤离，另有 Target 与 Backup。排空决定先持久化，并由 Store 编号
（1 排空，2 undrain，3 再次排空）。决定以推送或心跳应答的形式到达 Source，顺序任意、
次数任意。Source 应用排空时启动 deadline 计时器，应用 undrain 时取消它。同时 Host
迁移：placement 移动时预留 Target 的槽位，Host 落定时释放 Source 的槽位。Target 在
Host 落定前崩溃或被禁用时，若 Source 健康且已不再排空则回滚到 Source，否则在一个事务
内由 Backup 接替。其他 Host 可能占走槽位，Target 因此容量不足。

边界：3 个 Cell 各 1 个 Host 槽位，每个 Cell 1 条 splice，3 次排空决定，1 次故障
（崩溃、禁用或竞争性安置），1 条在途 seat report。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `NoPostUndrainEviction` | invariant | deadline 只会代表 Source 见过的最新决定关闭 splice；已被 undrain 或被替换的排空，其计时器永不关闭 splice |
| `NoStaleSourceResurrection` | invariant | placement 始终是最新铸造的那个；迟到的 seat report 不会复活旧的 `(cell, epoch)` |
| `ExactCapacityAccounting` | invariant | 每个 Cell 的槽位计数等于引用它的 placement 数，永不为负，永不超过容量 |
| `NoNewAdmissionWhileDraining` | action | Source 排空期间，没有任何一步在其上新开 splice |
| `EventualCellQuiescence` | temporal | 持续排空的 Source 最终没有 splice、没有 seat、没有 placement |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `StaleDecisionReapplied` | Source 忽略比已应用决定更旧的决定 | `NoPostUndrainEviction` | 10 个状态 |
| `UndrainKeepsTimer` | 应用 undrain 会取消 deadline 计时器 | `NoPostUndrainEviction` | 10 个状态 |
| `StaleSeatReportOverwrites` | 针对其他 `(cell, epoch)` 的 seat report 被拒绝 | `NoStaleSourceResurrection` | 5 个状态 |
| `SupersedeLeaksSlot` | 接替 Target 时归还其预留槽位 | `ExactCapacityAccounting` | 5 个状态 |
| `DrainingAdmitsSplice` | 排空中的 Cell 以 `503` 拒绝新 splice | `NoNewAdmissionWhileDraining` | 6 个状态 |
| `DrainWithoutDeadline` | 应用排空会启动 deadline 计时器 | `EventualCellQuiescence` | lasso |

`StaleDecisionReapplied` 就是延迟应答的竞态：排空，undrain，Source 应用了 undrain，
新 splice 建立，旧的排空应答到达并重新启动计时器，计时器关闭了这条新 splice。

假设：只为 Source 建模排空状态；deadline 计时器是一个可取消的令牌，启动后任意时刻
都可能触发，这覆盖了包括零在内的所有宽限期；崩溃与其被发现是同一步；在途的决定随
其目标 Cell 的那次进程实例一起丢失；故障次数有限，且每个故障最终被修复。

## RevokeConvergence

吊销先写入 Store。受理它的 Director 随后同时推送给所有 Cell；每次推送可能送达、
丢失或超时，Director 崩溃会丢掉它的推送。与此独立，Cell 的每次心跳列出其打开的
splice 对应的 lease，应答指出其中带有吊销记录的那些，Cell 以 `4001` 关闭它们。到达
TTL 的 lease 并未被吊销，它的 splice 保持打开。吊销记录在保留期后被回收。Cell 会
不可达、挂起、崩溃与重启。

边界：2 个 Director，2 个 Cell，1 个 lease，2 次 Cell 故障。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `NoFalseEvictionOfUnrevokedSplice` | invariant | 只有被显式吊销的 lease 才会以 `4001` 关闭；lease 正常过期的 splice 永不被驱逐 |
| `HungCellDoesNotBlockHealthyPush` | invariant | 发往健康 Cell 的推送永不排在发往挂起 Cell 的推送之后等待 |
| `RevokedLeaseEventuallyClosed` | temporal | 被吊销 lease 的 splice 在每个 Cell 上都会被关闭；推送没有任何公平性假设，可以全部丢失 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `ExpiryTreatedAsRevoke` | 对账依据吊销记录，而不是"不再 live" | `NoFalseEvictionOfUnrevokedSplice` | 6 个状态 |
| `SequentialFanOut` | 发往不同 Cell 的推送互不等待 | `HungCellDoesNotBlockHealthyPush` | 3 个状态 |
| `NoHeartbeatReconcile` | 应答携带 `revoked_lease_ids` | `RevokedLeaseEventuallyClosed` | lasso |
| `EarlyRetentionGC` | 吊销记录存活超过保留期 | `RevokedLeaseEventuallyClosed` | lasso |

假设：保留期长于存活 Cell 的一次心跳往返，也长于 lease 的 TTL。模型没有时钟，用这个
保证来表示保留期：一条记录只有在其 lease 已过期，且每个未崩溃的 Cell 都完成了一次在
记录写入之后发起的心跳往返后，才会被回收。心跳交换只在其 Cell 故障时丢失；不可达或
挂起的 Cell 最终会恢复应答。

## AdmissionSelectorCAS

选择器为每个 Cell 规定它可以接收哪些 Host：`general`、`existing_only` 或
`migration_only`。它只能通过对 generation 的 compare-and-set 改变，每次变更都记录在
一个 attempt id 下，丢失应答的调用方会重放同一个 attempt。两个 Director 在选择器上
竞争，同时 Host 被安置、重连、被迁移到 migration-only Cell、离开。安置无锁读取选择器，
稍后才提交。

边界：2 个 Director，初始 2 个 general Cell 与 1 个 migration-only Cell，1 个 Host，
总共 3 次选择器变更。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `SingleWinnerPerGeneration` | invariant | generation `g` 到 `g + 1` 至多有一个 attempt 提交 |
| `StickyPreservedAcrossUpdates` | invariant | Host 的分配只在它被安置、被迁移或离开时改变，绝不因 Cell 的准入状态而改变 |
| `NewPlacementOnlyOnGeneral` | invariant | 全新的 Host 只会被提交到当时为 `general` 的 Cell |
| `NoLegacyCellReEnable` | invariant | 首次变更之后被退役为 `existing_only` 的 Cell 永不重新开放 |
| `EveryAttemptDecided` | temporal | 每个 attempt 都会得到应答 |
| `ContendedGenerationAdvances` | temporal | 存在可接受 attempt 竞争的 generation 终将被越过 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `NoGenerationCheck` | 变更只在它读到的 generation 上提交 | `SingleWinnerPerGeneration` | 5 个状态 |
| `LegacyReenabled` | 首次变更之后，`existing_only` 的 Cell 保持不变 | `NoLegacyCellReEnable` | 5 个状态 |
| `StalePlacementCommit` | 安置只在其 Cell 仍为 `general` 时提交 | `NewPlacementOnlyOnGeneral` | 5 个状态 |
| `StickyOnlyOnGeneral` | 无论 Cell 处于何种状态，sticky Host 都保有它 | `StickyPreservedAcrossUpdates` | 5 个状态 |

假设：一次提议只改变它读到的成员关系中的一个 Cell；每个 attempt 的应答至多丢失一次；
运维方始终保留至少一个 `general` Cell。

## JwksKeyRotation

Director 用一把密钥签名，并分两步轮换：先把新签名密钥与旧密钥一同发布，再停止发布
旧密钥。JWKS 端点可能返回 `503`。Cell 在首次成功抓取前是 `Unloaded`，之后是
`Loaded`。`Unloaded` 在短延迟后重试。`Loaded` 在抓取失败后进入长冷却，并继续使用
缓存的密钥，但仅限其年龄小于 `MaxStale` 期间。Cell 在后台刷新，并在令牌携带缓存无法
判定的 kid 时抓取一次。

时间是离散的。校验器只读取与 `now` 的差值，所以模型把 `fetched_at` 与 `failed_at`
存成年龄，把重试时刻存成倒计时。令牌即其 kid，`Accepts(c, k)` 是判定结果；不变式在
每个可达状态、对每个 kid（包括任何 Director 都未发布过的 kid）成立。校验器自身的记账
与事实真相分开保存：这次进程实例真正被下发过什么，以及是多久之前。

边界：2 个 Cell，3 把密钥，短重试 1，刷新间隔 2，冷却 3，`MaxStale` 4 个 tick，
1 次中断，1 次冷启动；Cell 启动时端点可能尚未就绪。

| 性质 | 类别 | 陈述 |
|---|---|---|
| `TypeOK` | invariant | 所有变量保持在其类型内 |
| `ColdBootFailsClosed` | invariant | 这次进程实例首次成功抓取之前，不接受任何令牌 |
| `UnloadedNeverEntersLongCooldown` | invariant | 在首次成功抓取之前，下一次尝试的间隔永不超过短重试 |
| `BoundedStaleWindow` | invariant | 真实抓取时间早于 `MaxStale` 的密钥，不用于接受任何令牌 |
| `UnknownKidFailsClosed` | invariant | 只接受最近一次下发给该 Cell 的密钥集中的 kid |
| `EventualKeyPickup` | temporal | 端点持续可用后，每个 Cell 最终恰好持有已发布的密钥集 |

| 变异体 | 去掉的规则 | 违反 | 轨迹 |
|---|---|---|---:|
| `ColdStartKeepsKeys` | 重启后的 Cell 不信任它此前持有的任何东西 | `ColdBootFailsClosed` | 3 个状态 |
| `UnloadedLongCooldown` | `Unloaded` 时抓取失败绝不启动长冷却 | `UnloadedNeverEntersLongCooldown` | 2 个状态 |
| `FailedFetchRenewsAge` | 抓取失败不刷新缓存密钥集的年龄 | `BoundedStaleWindow` | 9 个状态 |
| `FetchMergesKeys` | 抓取到的密钥集替换缓存 | `UnknownKidFailsClosed` | 6 个状态 |
| `NoPeriodicRefresh` | Cell 无需等待令牌就会刷新 | `EventualKeyPickup` | lasso |

假设：中断与冷启动次数有限；`Unloaded` Cell 的指数退避用其上界（短重试）表示。

## 局限

- 检查对上述边界是穷举的，对边界之外不作任何断言。
- 模型的可信度取决于它的抽象，各节已逐一列出。
- 活性只在各模型声明的公平性下成立；没有任何模型假设推送会送达。
- Rust 代码与这些模型的一致性没有被机械地检查。

## 修改模型

每个通过性配置都保留 `TypeOK`。新增规则时，为它加一个常量和一个带 `\* EXPECT:` 行的
`_Buggy_` 配置。放大边界时留意运行时间：活性检查是耗时的主要部分。
