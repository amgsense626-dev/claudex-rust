# CodeNess 改进推进计划

> 版本：v1.1（2026-12-05，评审修订版）  
> 目标：用主控代理 + A1~A9 分工，在 8~16 周内把当前单体结构、错误处理、全局状态、
> 测试体系与工程卫生问题系统性改好；每阶段都可独立交付、可独立回滚、随时可停。  
> v1.1 修订要点（评审意见 8.5/10）：新增 A9 功能兼容性审计与主控代理；
> PARK 删除前加功能对照审计；`unwrap` 改分类管理而非机械归零；
> MCP 同步化设专项压测门禁；工期修正为 8~16 周；新增功能完整性/稳定性/性能三类最终验收。

---

## 1. 背景与现状（基线数据）

| 指标 | 当前值 | 出处 |
|---|---|---|
| Rust 总行数 | 937,810 行（565 文件） | `rust/` 371 文件 + `tests/` 179 文件 |
| `rust/` 代码行数 | 830,509 行，单 package / 单 bin | [Cargo.toml](../Cargo.toml) |
| 最大单文件 | `rust/mcp/legacy.rs` 45,274 行、`rust/tty.rs` 41,239 行 | 单文件 1,595 个 `fn` |
| lib 暴露模块 | 12 个（共 170 个 `mod` 挂在 main.rs） | [rust/lib.rs](../rust/lib.rs) |
| `crate::` 交叉引用 | 7,410 处 | 全仓耦合，无模块边界 |
| `#[allow(dead_code)]` | 4,584 处 / 262 文件（PARK 代码） | `cargo check` 告警清理记录 |
| 生产代码 `unwrap`/`expect`/`panic!` | 约 342 / 407 / 56 处（启发式统计） | 含 `.lock().unwrap()` 约 98 处 |
| `env::set_var/remove_var` | 583 处 / 45 文件 | 进程 env 作配置传递 |
| `async fn` / `.await` | 仅 32 / 91 处，但 tokio 已入依赖 | blocking 与 async 双模型混杂 |
| `#[path]` 测试挂载 | `rust/` 26 处 + `tests/` 47 处 | 同源文件重复编译成几十个测试 crate |
| `cargo check --bin` 耗时 | 约 2 分钟，3 个 warning | 与 CI `-D warnings` 门禁冲突 |

已知循环依赖（[rust/lib.rs](../rust/lib.rs) 自述）：`tools ↔ permissions` 未破；
`session` 被其阻塞；`api ↔ config` 已通过 `provider_types` 修复，可作模板。

已有审计积压：[audit-backlog-2026-12-04.md](audit-backlog-2026-12-04.md)
（多数项未勾选，且复核发现至少 2 项已过时，需逐条重新审计后关闭）。

---

## 2. 总体原则

1. **同步核心，async 只在边缘。** 不做全面 async 化（收益场景——上千并发长连接——
   本项目不存在；成本场景——`Send` 约束、锁跨 await、800k 行迁移——全部存在）。
   前提：MCP 同步化的并发/取消/超时/背压需求必须先专项分析（§6 第 3 阶段），
   不许为“消除 async”而牺牲响应能力。
2. **运行时限定。** 已有 tokio 代码不重写，关进专属 IO 线程，只对外暴露同步 API。
3. **默认删除 PARK（先审计，后删除）。** 无生产调用方且无明确接线计划的代码，删；
   靠 git 历史找回。不再新增 item 级 `#[allow(dead_code)]` 作为常态手段。
   注意：Rust 侧无调用方 ≠ 原版无此功能——删除前必须过功能对照审计（§7 第 0 步）。
4. **配置单向流动。** env 只在启动瞬间读取一次 → `AppConfig` → 全程传结构体。
   禁止任何地方再写进程 env、改 cwd。
5. **错误类型化（分类处置，不机械归零）。** 每 crate 自己的 `thiserror` 错误枚举；
   `anyhow` 只许出现在 bin 的入口边界（`fn main`）。生产代码的 panic 面按三类处置：
   ①外部输入/IO/锁中毒导致的可恢复失败——必须消灭，改为类型化错误返回；
   ②编译期可保证的固定正则、静态数据等——允许保留 `expect`，但须使
   用 `LazyLock` 只编译一次并写明不变量注释、登记备案；
   ③明确内部不变量——允许 `expect` 并写明不变量，备案可查。
   验收看“未分类 `unwrap/expect` 为零”，而非总数为零（§9）。
6. **先拆边界，再搬测试。** workspace 拆分是关键路径，其余工作按文件分区并行，
   同一巨型文件同一时刻只归一个代理所有。
7. **每阶段可交付、可独立回滚。** 每周有明确验收数字；任何阶段停下，仓库都必须
   能编译通过、测试全绿、CI 不红。每阶段收尾打检查点（如 `checkpoint/stage-N`
   分支或 tag），阶段内改动以单个可 revert 的提交序列合入，保证出问题可整段回退，
   不把多个阶段的改动混在一个提交里。
8. **功能等价优先于代码指标。** 编译/clippy/行数只证明工程卫生，不证明功能没退化。
   每阶段须过 A9 的功能矩阵回归（§6.4）才算完成；功能矩阵有未关闭回归项时，
   该阶段不得进入下一阶段。

---

## 3. 目标架构

```
┌──────────────────────── codeness (bin，只做组装) ───────────────────────┐
│  main: 读 env/参数 → 构造 AppContext → 跑主循环 → anyhow 兜底退出       │
├────────────────────────────────────────────────────────────────────────┤
│  同步核心 (blocking + 线程，全部平台无关，可在 Linux 编译测试)          │
│  crates/codeness-core     类型 / 配置 / 路径 / 破循环的共享类型          │
│  crates/codeness-api      reqwest blocking 客户端 / providers / auth    │
│  crates/codeness-tools    工具定义与执行器 / permissions 纯函数校验     │
│  crates/codeness-session  会话生命周期 / jsonl 持久化 / compact         │
│  crates/codeness-tui      crossterm 渲染与输入                          │
├────────────────────────────────────────────────────────────────────────┤
│  隔离层                                                                 │
│  crates/codeness-mcp      专属 IO 线程独占 tokio runtime，               │
│                          对外仅暴露同步 channel API（屏蔽 async）         │
│  crates/codeness-platform Win32 FFI：pty / clipboard / DPAPI / 进程，   │
│                          以 trait 对外暴露，cfg(windows) 隔离           │
└────────────────────────────────────────────────────────────────────────┘
```

- 产品仍是 Windows-only，但核心 crate 必须能在 Linux 上 `cargo check` + 跑测试，
  换取快速 CI；平台差异全部收敛在 `codeness-platform`。
- 单一产物不变：workspace 多 crate、最终仍只发布一个 `codeness.exe`。

---

## 4. 五项关键决策（已定，不再反复讨论）

| # | 决策 | 内容 | 否决的备选 |
|---|---|---|---|
| D1 | 同步核心 + 边缘隔离 | tokio 只存在于 `codeness-mcp` 内部；核心层禁止出现 `async fn`、`.await`、tokio 类型；同步化前先完成 MCP 需求分析（并发连接数、取消语义、超时、背压），分析不过不施工 | 全面 async 化（4~6 周纯成本）；立刻删 tokio 重写传输层（风险集中） |
| D2 | 配置注入 | `AppContext { config, paths, shutdown }` 构造函数注入；删除 `set_var` 全局写、删除 `OnceLock` 配置缓存 | 继续用 env 作传递通道 |
| D3 | 错误分层（分类处置） | crate 级 `thiserror` 枚举 + `#[from]` 链；anyhow 仅 bin 边界；锁用 parking_lot 或 poison 时返回错误；`expect` 仅允许 ②③ 类场景（固定正则/静态数据/明示不变量）且须备案注释 | 全仓 anyhow + `bail!` 字符串；为归零而机械替换所有 `unwrap` |
| D4 | PARK 默认删（审计后） | 先过功能对照审计（§7 第 0 步）确认原版状态，再判定：无调用方 + 无路线图 = 删；有路线图 = crate 级 `feature` 门禁；禁止新增 item 级 allow（存量只减不增，CI 计数守门） | 继续贴 allow 观望；仅凭 Rust 无调用方直接删 |
| D5 | 文件大小门禁 | 单文件 >3,000 行不得新增代码；超限文件改动 PR 必须先拆分或附拆分计划 | 巨型文件继续增生 |

---

## 5. 代理组织：主控 + A1~A9 与文件所有权

> 评审修订：不以“代理越多越快”为前提。设一名**主控代理**（不写功能代码）负责
> 架构决策、任务拆分、代码审查与集成验收；A9 为独立验收方，不参与被验改动的实现，
> 避免“自己改、自己验”。A9 不必全程在线，按功能模块分批执行主场回归。

同一文件同一时刻仅一个所有者；跨界改动走“提案 → 所有者 review → 合入”。

| 代理 | 职责 | 主要所有权 | 依赖 |
|---|---|---|---|
| A1 架构 | workspace 拆分（关键路径） | `Cargo.toml`、[rust/lib.rs](../rust/lib.rs)、[rust/main.rs](../rust/main.rs) 的 mod 声明、各新 crate 骨架 | 无（最先启动） |
| A2 清理 | PARK 删留执行、死代码清理 | [rust/tools/mod.rs](../rust/tools/mod.rs) 的 PARK 工具、bridge_ui/ccr_client 等未接线模块 | 删留拍板（见 §7） |
| A3 错误 | 类型化错误、可恢复类 unwrap/锁 panic 清零（②③类 expect 备案） | [rust/api.rs](../rust/api.rs)、[rust/session.rs](../rust/session.rs)、[rust/auth.rs](../rust/auth.rs) | 与 A2 分文件并行 |
| A4 状态 | AppContext 注入、删除 env 全局写 | [rust/config.rs](../rust/config.rs)、[rust/bootstrap.rs](../rust/bootstrap.rs)、`env_guard` 相关 | A1 的 core crate 骨架 |
| A5 安全 | backlog 逐条复核 + 高危修复 | [rust/permissions.rs](../rust/permissions.rs)、[rust/tools/path_validation.rs](../rust/tools/path_validation.rs)、auth/token 路径 | 无，可立即并行 |
| A6 测试 | `#[path]` 迁移、消灭 serial group | [tests/](../tests/) 全部、[.config/nextest.toml](../.config/nextest.toml) | A1 拆出 lib 之后 |
| A7 工程 | CI 去重、工具链锁定、依赖去重、仓库卫生 | [.github/workflows/](../.github/workflows/)、[deny.toml](../deny.toml)、根目录脚本与日志、`.gitignore` | 无，可立即并行 |
| A8 拆分 | 巨型文件拆分、文档对齐 | [rust/tty.rs](../rust/tty.rs)、[rust/commands.rs](../rust/commands.rs)、[rust/plugins.rs](../rust/plugins.rs)、[ARCHITECTURE.md](../ARCHITECTURE.md) | 与 A1/A2 分段错峰 |
| A9 功能审计（独立验收） | 功能等价矩阵维护与逐模块回归、MCP 压测、性能/稳定性基线对比；对每阶段改动出具放行/拦截结论 | 功能矩阵与验收报告（只读被验代码，不改实现） | 第 0 阶段建基线后分批介入 |
| 主控代理 | 任务拆分与排期、跨代理仲裁、删留§7拍板主持、每阶段集成验收与回滚决策 | 本计划文档、阶段检查点 | 常驻协调，不own具体文件 |

---

## 6. 分阶段计划

### 第 0 阶段：基线冻结（1~2 天）

- [ ] 提交或暂存当前工作树 34 条未提交变更，确立干净基线 commit。
- [ ] 为各代理建隔离 worktree，登记文件所有权表（§5）；主控代理就位。
- [ ] 记录基线指标（本文件 §9 的“当前值”列），后续每周复测。
- [ ] A9：建立功能等价矩阵初版（§6.4），在基线版本上实测一遍填好“原版/基线版”列；
  记录性能基线（启动耗时、首次响应耗时、内存占用、工具调用延迟、大 session 处理耗时），
  固定测试环境与工作负载，后续同口径对比，并据此定性能回归阈值（写入矩阵）。
- [ ] A7：增加 `rust-toolchain.toml` 锁定版本；本阶段内完成。
- 完成标准：`cargo check --bin codeness` 0 warning（先修现有 3 个），
  `cargo clippy --all-targets -- -D warnings` 通过；功能矩阵与性能基线均已建账。

### 第 1 阶段：速赢与止血（第 1~2 周）

- A7：CI 五份复制粘贴的“清 env”脚本抽成单个 composite action；
  [.github/workflows/benchmarks.yml](../.github/workflows/benchmarks.yml) 的占位回归检查
  要么接上 [scripts/check_regression.py](../scripts/check_regression.py)，要么删除该 step（禁止假门禁）；
  依赖去重（base64 双版本、getrandom 三版本、chrono/time 二选一），
  [deny.toml](../deny.toml) 的 `multiple-versions` 改为 `deny`。
- A7：仓库卫生——[.gitignore](../.gitignore) 补 `.claude-home/`、`.codeness-home/`；
  已跟踪运行时数据（80+30 文件）从仓库移除；根目录一次性脚本归档到 `scripts/archive/`；
  [LICENSE](../LICENSE) 换标准 SPDX 文本。
- A5：[audit-backlog-2026-12-04.md](audit-backlog-2026-12-04.md) 逐条复核，
  每条标注“仍存在 / 已修复（commit）/ 不成立”，高危项（token 过期余量、SSE 帧上限、
  permissions 重定根等）当周修复。
- A2：输出 PARK 全清单（按文件、行数、是否有路线图分三档），执行第一批“无争议删除”。
- 完成标准：CI 全绿且无假门禁；backlog 每条有明确状态；`allow(dead_code)` 计数开始下降。

### 第 2 阶段：解耦地基（第 2~7 周，与第 1 阶段尾部交叠）

- A1：抽 `codeness-core`，迁入 `PlanModeState`、`ToolCall` 等循环类型，破除
  `tools ↔ permissions` 循环（参照已完成的 `provider_types` 模式）。
- A4：落 `AppContext`，[rust/config.rs](../rust/config.rs) 改为纯函数读 env →
  `Settings`；全仓生产 `set_var` 清零（启动瞬间的那一次集中到 bootstrap 并加注释说明）。
- A3：`codeness-api` 错误枚举落地；[rust/api.rs](../rust/api.rs)、[rust/session.rs](../rust/session.rs)
  按 §2 原则 5 分类处置：外部输入/IO/锁中毒类 `unwrap/expect/lock().unwrap()` 清零改错误返回；
  固定正则类改 `LazyLock` 只编译一次并备案“不变量”注释；不追求字面归零（D3）。
- A2：PARK 第二批删除（有争议项按 §7 流程在每周拍板会上处理）。
- 完成标准：核心三 crate 可在 Linux `cargo check`；生产代码 `set_var` 为 0；
  `allow(dead_code)` 降至 1,000 以下。

### 第 3 阶段：搬家与隔离（第 5~12 周）

- A1+A8：逐个剥离 `codeness-api`、`codeness-tools`、`codeness-session`、`codeness-tui`；
  拆分 [rust/tty.rs](../rust/tty.rs)、[rust/commands.rs](../rust/commands.rs)、[rust/plugins.rs](../rust/plugins.rs)
  至单文件 <3,000 行；bin 的 [rust/main.rs](../rust/main.rs) 只剩组装与分发。
- A1+A9：`codeness-mcp` 隔离改造前先做需求分析并留档：预期同时连接的 MCP server 数、
  每连接消息速率、取消语义（取消时 in-flight 请求如何处置）、超时策略、背压策略
  （队列满时丢弃/阻塞/报错）、关机时资源释放顺序。分析结论决定 channel 容量与超时参数。
- A1：按上条参数实施隔离改造——tokio runtime 收进专属线程，公共 API 改同步
  （请求入队、结果出队），核心层删除全部 `.await` 与 tokio 类型引用。
- A9：MCP 同步化专项压测（不通过不验收，见 §6.4）：多 server 同时连接、长时间运行、
  请求超时、取消请求、server 异常退出、消息堆积、IO 线程阻塞、关机资源释放、
  与基线版同负载下的延迟/吞吐对比。
- A6：随每个 crate 拆出，把对应 `#[path]` 测试迁为 lib 集成测试；
  随：env/cwd 注入完成，serial group 逐组消除（以 `cargo test` 并行全绿为准，
  不接受“加回名单”）。
- A5：平台层（pty/clipboard/DPAPI）收敛进 `codeness-platform`，核心层删除直接 Win32 调用。
- 完成标准：`cargo check`（Linux）通过核心 crate；`#[path]` 挂载 <10 处；
  [.config/nextest.toml](../.config/nextest.toml) 无 serial group 或仅剩子进程隔离类。

### 第 4 阶段：收尾与验收（第 12~16 周）

- 全量测试与 clippy pedantic 门禁转阻塞且全绿（含 `--tests` 目标）。
- 覆盖率以“存活代码”为分母重算，阈值 ≥70% 且分母不含已删除 PARK。
- 文档对齐：重写 [ARCHITECTURE.md](../ARCHITECTURE.md) 与 [parity-matrix.md](parity-matrix.md)
  到实际结构；[audit-backlog-2026-12-04.md](audit-backlog-2026-12-04.md) 全部关闭并归档。
- A9 出具最终放行结论：功能矩阵核心项全过、稳定性与性能无超阈值回归（§6.4、§9）。
- 按 §9 指标表做最终验收，发布 v0.3.0。

### 6.4 功能等价性、稳定性与性能验收（A9 横贯各阶段，v1.1 新增）

> 背景：v1.0 只验收编译、clippy、行数，证明不了功能没退化。本节是每阶段放行的前置门禁。

**功能等价矩阵**（第 0 阶段建账，每阶段末由 A9 实测更新；“验收”以真实运行流程为准，
不只测函数——用真实 CLI 命令、真实 session 文件、伪造端点/mock provider 走通全程）：

| 功能域 | 基线版 | 重构版 | 验收方式 |
|---|---|---|---|
| CLI 命令与参数 | 待测 | 待测 | `--help`/子命令/退出码与输出格式比对 |
| Provider（Anthropic/OpenAI 兼容等） | 待测 | 待测 | mock 端点下请求形状、流式、重试、错误路径比对 |
| Session（创建/恢复/compact/rewind） | 待测 | 待测 | 真实 session 文件全流程 + 中断恢复 |
| 工具调用（内置工具全集） | 待测 | 待测 | 每工具至少一条成功 + 一条失败路径 |
| 权限系统（allow/ask/deny、plan mode） | 待测 | 待测 | 规则命中矩阵 + 交互确认流程 |
| 配置管理（加载/合并/优先级/legacy 兼容） | 待测 | 待测 | 配置文件矩阵 + env 覆盖等价性 |
| MCP（stdio/http/sse、工具名冲突、重连） | 待测 | 待测 | §6 第 3 阶段专项压测清单全过 |
| TUI（渲染/输入/中断/恢复） | 待测 | 待测 | PTY 验收套件 + 人工冒烟关键路径 |

**稳定性门禁**：长时间运行（MCP 长连接/长 session）、异常恢复（server 异常退出、
网络断开、工具子进程被杀）、无已知高危崩溃（panic 率对基线不上升）。

**性能门禁**：第 0 阶段基线口径（启动耗时、首次响应耗时、内存占用、工具调用延迟、
大 session 处理耗时）逐项对比，回归超阈值（阈值第 0 阶段定并写进矩阵）即拦截该阶段合入。

**放行规则**：A9 任一核心行未过 ⇒ 主控暂停该阶段后续合入，问题归因后修复复测；
不允许以“重构分支临时退化”为由带入下一阶段。

---

## 7. PARK 删留决策流程

0. **功能对照审计（删除前置，v1.1 新增）**：A2+A9 先对每个 PARK 项核对原版 TS 侧状态——
   原版是否真实存在该功能、在原版中是否被 feature gate 关闭、原版用户可见行为为何。
   Rust 无调用方只说明“未接线”，不说明“可删除”；审计结论写入清单的“原版状态”列，
   无此列的条目不许进入删除批。
1. A2 每周一输出待决清单：文件、行数、原 TS 出处、最近接线尝试、删除影响。
2. 判定规则（满足任一即删）：
   - 无生产调用方，且无已排期路线图；
   - 所依赖的 feature gate 在原版中同样关闭（如 KAIROS 系列）而本项目无开启计划；
   - 与另一模块功能重复。
3. 判定为“保留”的，须同时给出：接线负责人（代理编号）、承诺合入周次、所属 `feature` 名；
   逾期未接线自动转删除。
4. 每周决策会只处理有争议项；无争议删除由 A2 直接执行并附行数变化。

---

## 8. 时间预测

> v1.1 修正（评审意见）：v1.0 的 6~9 周为理想条件估算，对 830k 行单 package、
> 7,410 处交叉引用、73 处 `#[path]` 挂载偏乐观。分项重估：止血 1~2 周、
> 核心解耦 3~6 周、workspace 拆分 3~6 周、测试与功能回归 2~4 周、
> 全面稳定化 2~4 周；部分并行交叠后取规划区间 **8~16 周**。

| 情景 | 工期 | 前提 |
|---|---|---|
| 乐观 | 6~8 周 | PARK 大胆删、只做第 0~2 阶段 + MCP 隔离，workspace 不全拆，功能矩阵无翻车 |
| **现实（本计划规划区间）** | **8~16 周** | 五阶段完整走完，含 A9 功能/性能/稳定性验收与返工缓冲 |
| 悲观 | 5~8 个月 | 要求所有 PARK 功能接线、或改走全面 async、或每个巨型文件细拆到极致 |

关键路径：A1 拆分速度 × 决策速度。代理加倍买不回串行拆分的时间。

---

## 9. 验收指标

> 指标优先级（v1.1）：前三组（功能完整性 / 稳定性 / 性能）为最终放行门禁，
> 权重高于代码卫生指标。卫生指标未达标可顺延，功能/稳定性/性能未达标不可放行。

| 指标 | 当前 | 第 2 阶段末 | 最终验收 |
|---|---|---|---|
| **功能完整性**（§6.4 功能矩阵核心行） | 未建账 | 核心行逐行实测有结论 | 核心行全部通过，无未关闭回归 |
| **稳定性**（长运行/异常恢复/MCP 压测/panic 率） | 未测 | MCP 压测清单通过 | 全清单通过，panic 率不高于基线 |
| **性能**（启动/首响应/内存/工具延迟/大 session） | 未测（第 0 阶段建基线） | 同口径复测 | 无超阈值回归（阈值第 0 阶段定） |
| `#[allow(dead_code)]`（PARK） | 4,584 | <1,000 | <200 |
| 生产代码 `unwrap/expect/panic!` | 约 800 处 | 可恢复类清零 | 未分类为零；②③类 `expect` 备案在册（不追求字面归零） |
| 生产代码 `set_var` | 数百处（含测试外） | 0 | 0（启动瞬间 1 处除外） |
| lib 暴露模块 | 12 | core+api+tools | 150+（核心全在 lib） |
| `#[path]` 挂载 | 73 处 | <30 | <10 |
| serial 测试组 | 5 组 + 四处手工名单 | 逐组消除中 | 0 |
| 最大单文件行数 | 45,274 | <20,000 | <3,000 |
| `cargo check --bin` warning | 3 | 0 | 0 |
| backlog 未关闭项 | 全部 | 高危清零 | 全部关闭归档 |

复测命令（口径与基线一致，防“数字游戏”）：

```powershell
# 计数类指标用 Select-String 全仓扫描 rust/（排除 target/.claude）
cargo check --bin codeness
cargo clippy --all-targets -- -D warnings
cargo test --locked            # 并行全绿，无 --skip 名单
```

---

## 10. 风险与对策

| 风险 | 对策 |
|---|---|
| 巨型文件多代理冲突 | 文件所有权制（§5）；同文件串行排班；每阶段设 file freeze 窗口 |
| 编译/测试反馈慢（bin check 约 2 分钟） | crate 拆分后增量编译自然变快；核心 crate 加 Linux 快速通道 |
| 删 PARK 误删在研功能 | §7 流程 + 删除 PR 必须附“调用方搜索证据”（grep 结果贴 PR） |
| 决策人缺席导致全员等待 | 决策规则默认删（§7.2），保留须主动举证，沉默即删 |
| 改造中途功能回归（隐性退化） | A9 功能矩阵每阶段全量回归（§6.4），核心行未过不进下一阶段；MCP 隔离改造保留旧通道至新通道压测通过 |
| 阶段翻车需回退 | 每阶段检查点可整段 revert（§2 原则 7）；禁止跨阶段混提，问题阶段不污染后续 |
| 为指标归零制造复杂度 | `unwrap` 按三类处置（§2 原则 5）；第 2 阶段末验收只查“可恢复类清零 + 备案齐全” |
| 范围蔓延（顺手重写） | 非清单内重构一律开新 issue 排队，不在本计划内夹带 |

---

## 11. 执行约定

- 每周五复测 §9 指标并更新本文件“当前值”列，同步勾选阶段 checklist；
  A9 的功能/稳定性/性能结论与数字同表更新，结论为“拦截”时主控须当周给出归因与排期。
- 阶段切换须经主控集成验收（编译 + 测试 + A9 放行）并打检查点后才开始下一阶段。
- 任何新增 `#[allow(dead_code)]`、`set_var`、>3,000 行文件改动，PR 描述须引用本文件对应决策编号（D1~D5）说明例外理由。
- 本计划与实现冲突时，以代码现状为准并修订本文件（不允许文档与代码各说各话——基线教训：[ARCHITECTURE.md](../ARCHITECTURE.md) 曾声称“无 lib target”与事实相反）。
