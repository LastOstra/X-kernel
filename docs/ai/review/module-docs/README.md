# 模块文档标准与审查检查点

这里是 X-Kernel **模块文档四轨道归属模型**的唯一权威位置，也是文档审查检查点的维护位置，
供显式 `docreview` 和 `docreview crate=xxx` 使用。普通代码 review/re-review 不启动文档审计。

生成文档的模板与流程见 `docs/ai/skills/module-docs/`；该 skill **不重复定义**节名与判据，
一律指向本文件。`docs/code-guidelines/CG-051-crate-requirements-doc.md` 只是可发现性入口与
缺失门禁，判断标准以本文件为准。

## 一、四条轨道的归属

一份文档只有一个问题，一个断言只有一个家，其余位置引用。

| 轨道 | 只回答 | 单条记录 ID | owner / 批准 | 更新触发 |
| --- | --- | --- | --- | --- |
| `docs/requirements.md` | 服务对外**承诺什么**，怎样算兑现 | `IR-nn` / `AR-nn` / `SR-nn` | 需求提出方写；模块负责人 + 架构师批准 | 对外保证变化（**必须最先改**） |
| `docs/design.md` | **谁**兑现、怎么排列、**为什么这样选** | `D-nn` | 架构师写与批 | 机制、分解、选型变化；决策反转写新 `D-nn` 并标 `superseded by` |
| `docs/security.md` | 承诺在**敌意与失效**下怎么守住、哪里守不住 | `A-nn` 资产 / `B-nn` 边界 / `I-nn` 不变量 / `T-nn` 威胁 / `F-nn` 失效模式 | 代码 owner 写；独立安全评审人签 | 新增公开 API、新增 unsafe 站点、改 `Send`/`Sync` impl、新增外部输入边界 |
| rustdoc（`src/**`） | 单个 API **怎么用** | 无 ID | API owner 写，随代码评审 | 签名或契约变化 |

### 引用方向只能单向

`design` 与 `security` 指向 `requirements` 的条目 ID；`requirements` 不指向任何人。
`security` 的威胁记录指向 `design`/rustdoc 里的不变量 `I-nn`，不复述不变量内容。
反向引用（需求依赖设计措辞）意味着需求被实现反向定义，一律按缺陷报告。

### 一条断言一个家

同一契约在多处出现时，只保留权威位置，别处引用。判定法：若两处都可能独立被改动，
就必须删掉其一。常见误放：

| 断言 | 家 | 不得出现 |
| --- | --- | --- |
| 为什么需要这个服务 | requirements | design 的开头或"背景"节 |
| 服务刻意不保证什么（对外契约） | requirements 的 Non-Goals | design 的 Limitations 重述一遍 |
| 为什么这套实现给不出该保证 | design 的 Limitations / `D-nn` | requirements |
| 调用方必须遵守的前置条件（对外公布） | rustdoc 的 `# Safety` | security 的威胁记录正文重述 |
| 该前置条件由谁维持、验证证据、风险接受 | security 的 `I-nn` / `T-nn` | rustdoc |
| 组件、锁名、状态标签、算法步骤 | design | requirements 的条目陈述与判据 |

### 接受即冻结

状态进入 `approved` 的需求条目、`accepted` 的设计决策、`Mitigated`/`Accepted` 的威胁记录，
不得原地改写；变更走新条目并标注取代关系。ID 一旦赋值永不更改或复用。
否则文档永远正确，审查无从反对。

## 二、分级（四条轨道共用）

由三个可测信号计算，**不用代码行数**：

| 档 | 条件 | 要求 |
| --- | --- | --- |
| S | 无 `unsafe`、锁/原子站点 < 20、被依赖 < 10 crate | requirements 到 AR 层即可；design 需 `Positioning`+`Architecture`；security 可缺 |
| M | 默认 | 三条 Markdown 轨道全节齐备；rustdoc 的 `# Safety` 强制 |
| L | crate 目录是多 crate 子系统（`Cargo.toml` 声明 `members`） | M 全部 + 生成式 `docs/requirements-traceability.md` + security 的完整验证映射 |

`security.md` 的存在条件独立于分级：凡有 `unsafe`、或接受固件/设备/用户态输入的 crate，
至少 M 档；纯算法 crate 可只保留失效处理一节。

## 三、canonical 节名与记录字段

节名一律英文，不适用的小节**删除**而非留空标题（标注"must state"的除外）。

### `docs/requirements.md`

`Status` → `Purpose and Boundary` → `Concepts` → `Interest Requirements` → `Analysis Requirements`
→ `Specified Requirements` → `Preconditions and Limitations` → `Non-Goals` → `Performance Targets`
→ `Revision History`。L 级另加 `docs/requirements-traceability.md`。

条目属性：`ID`、`Name`、`Statement`、`Source`、`Category`(function/performance/reliability/safety/
compatibility)、`Priority`(essential/conditional/optional)、`Status`(draft/approved/implemented/verified)、
`Acceptance`（IR/AR 填下级 ID，SR 填判据）。SR 另带 `Verification` 字段，取
`test|inspection|analysis` 之一（可并列，如 `test|inspection`），说明该判据由什么证实。
`Statement` 句式：`[While <状态>,] [when/if <触发>,] the <服务> shall <可观测响应>`，
一条一个 `shall`、原子。`AR` 另带 `Analysis` 记录定了什么、否了什么；`SR` 另带
`Commonly misread as`。

关键字分工：条目正文用 `shall`（29148 约定，明确"避免 must"）；全大写 `MUST/SHOULD/MAY`
只用于 CG 规则等级与检查点等级；`should`/`may` 不得作为条目措辞。

**字母与华为 IPD 不同义。** 本标准的 `IR / AR / SR` 是仓库内部定义（兴趣 / 分析 / 规格），
与华为 CodeArts Req 的四级 `RR 原始需求 / IR 初始需求 / SR 系统需求 / AR 分配需求`
不是同一套语义：华为的 AR 指分配到模块的需求，恰好对应本标准里"某个 crate 的 SR"。
对照关系：本标准的 IR ≈ 29148 的干系人需求（StRS），AR ≈ 分层之间的分析活动（29148 不设
独立工件，§5.3.1 允许这种递归），SR ≈ 软件元素需求（SRS §9.6）。引用本标准时不得把两套字母
混用；跨团队沟通需求层级时优先写全称。

### `docs/design.md`

`Positioning` → `Scope` → `Architecture` → `Execution Context and Calling Constraints` →
`State Machines` → `Critical Flows` → `Concurrency Model` → `Resource Lifecycle` →
`Design Decisions` → `Limitations` → `Revision History`。
（节名对应 IEEE 1016 的设计视角与 arc42 的视图划分；`Critical Flows` 必须含启动/停止与
错误异常两类场景。）

决策记录字段：

```text
### D-nn <短名词短语标题>
- Status: proposed | accepted | superseded by D-mm（附日期）
- Date: YYYY-MM-DD（最后一次影响决策的变更）
- Context: 张力所在，**必须点名它服务的 SR-nn / AR-nn**
- Decision: 主动语态，写选中的机制
- Alternatives considered: 每个被否选项配 Bad because（并写它原本的 Good because）
- Consequences: 正/负/中性，含被牺牲的质量属性
- Confirmation: 怎么确认实现仍符合本决策（测试名、断言或评审项）
```

硬规则：一张图配至少三句散文与图例；不粘贴签名与结构体定义（链到 rustdoc）；
任何关于锁、状态、drop 路径的断言必须能在代码里 grep 到；`Revision History` 记
last-reviewed 日期与 owner。

### `docs/security.md`

`Document Control` → `Scope and Trust Boundaries` → `Protected Assets` → `Attack Surface Inventory`
→ `Unsafe Inventory` → `Threat Register` → `Failure Mode and Effects Analysis` → `Failure Handling`
→ `Privacy and Limits` → `Verification Map and Sign-off`。

信任边界**按控制权变化命名**，不按目录命名（例：调用方↔crate API、固件/引导元数据、
硬件/设备、FFI/arch hooks、导出给其他 crate 的 unsafe）。每个公开 `unsafe fn`、
`unsafe impl Send/Sync`、外部供给指针都跨某条命名边界，且必须出现在攻击面清单里。

威胁记录字段：`ID`、`Threat event`（施动者开头，贴 STRIDE 标签 S/T/R/I/D/E 或 `REL`）、
`Asset/Boundary`、`Threat source`、`Trigger`、`Impact`、`Likelihood`（内部不变量类可写
`n/a (enforced by invariant I-nn)`）、`Mitigation`、`Residual`、`Verification`（测试名或
`review-only: 谁, 何时, 理由`）、`Status`(`Mitigated|Needs investigation|Open|Accepted with rationale|Not applicable`)、
`Acceptance`（残余风险 + 接受角色 + 复评日期）。

FMEA 与威胁分表，共享资产 ID：**绝不把恶意威胁并进失效行**。FMEA 行含
`Item/Function`、`Failure mode`、`Local/Next-level/Final effect`、`Severity`、`Cause`、
`Occurrence`、`Detection`、`Handling`、`Verification`。

### rustdoc

条目文档只允许这些 `#` 节名（RFC 1574 的闭集，core/std 实测）：
`Examples`、`Safety`、`Panics`、`Errors`、`Aborts`、`Notes`、`Performance`、
`Platform-specific behavior`。module 文档另允许叙事性 `#`/`##` 小节。

- 摘要行：一句、句号结尾、第三人称现在时。
- `# Safety`：所有 `unsafe fn` / `unsafe trait` 必须有（任意可见性），且以标准句式开头
  （`Behavior is undefined if any of the following conditions are violated:` /
  `When calling this method, you have to ensure that…` / `Calling this … is undefined behavior`）。
- `// SAFETY:`：注释，用于**兑现**（本块为何成立），与 `# Safety` 的**契约**分工不同。
- `# Panics` / `# Errors`：可能 panic / 返回 `Err` 就要写精确条件；有状态 API 写明 panic 后状态。
- 不变量在类型层锚定，方法层引用锚点。
- 线程安全：共享类型要么有 `## Thread Safety`，要么在 `unsafe impl Send/Sync` 上写条件与理由。
- 性能声明一律 hedge 为 `In the current implementation, …`。
- 不进 rustdoc：UB 模型讲义、教程、架构叙述、决策讨论、发布历史（用 `#[doc]`/属性表达），
  以及 `# Undefined Behavior` 节（core/std 已不使用，UB 说明并入 `# Safety`）。

## 四、检查点表

| 文件 | 前缀 | 条数 | 作用对象 |
| --- | --- | --- | --- |
| `requirements-doc-checks.tsv` | `QR-*` | 18 | `docs/requirements.md` |
| `design-doc-checks.tsv` | `DD-*` | 27 | `docs/design.md` |
| `security-doc-checks.tsv` | `SD-*` | 27 | `docs/security.md` |
| `rustdoc-checks.tsv` | `RD-*` | 32 | `src/**` 的条目文档 |

表头固定六列：规则 ID、等级、检查点、合格标准、问题判定、错误示例（制表符分隔）。
等级为 MUST、SHOULD 或 MAY，每个字段必须非空。规则 ID 保持 `QR-*`、`DD-*`、`SD-*`、`RD-*`
的稳定含义。

`check.xlsx` 是人工维护源，含 `requirements`、`design`、`security`、`rustdoc` 四张工作表；
同名的四份 TSV 是程序读取的导出物。在仓库根目录运行：

```sh
python3 docs/ai/review/module-docs/export_checkpoints.py
python3 docs/ai/review/module-docs/export_checkpoints.py --check
```

修改工作簿后一起提交导出的 TSV。x-review 从本次审查固定的 PR HEAD（本地审计则为指定
revision）快照读取四份 TSV，不从目标分支或未提交工作区读取。文件缺失、格式错误或空表会
阻止审查，不回退到内置规则；部署新版工具前，应先让被审查分支包含这些文件。规则变化会使
对应旧缓存失效。

**x-review 只应注入 `rule-executors.tsv` 中标为 `ai` 的条目**；`script` 条目由本目录的
`check_docs.py` 判定并把结果作为事实提供给审查，`clippy` / `rustdoc` 条目由编译器承担，
三者都不进模型输入，避免同一问题被重复报告。新增 ID、改变适用对象或改变判定方式需要同步
修改 `rule-executors.tsv` 与（如适用）x-review 执行器；描述、示例、等级可随本仓库规则提交
更新，无需重新编译 x-review。

审查执行协议和工具调度由 x-review 维护。本目录不是生成模块文档的 skill；生成文档仍使用
`docs/ai/skills/module-docs/`。

## 五、执行分工与工具

**能脚本判的一律不写进 AI 审查。** 104 条判据逐条登记在 `rule-executors.tsv`（四列：规则 ID、
执行方、承载、判定性质），执行方取值：

| 执行方 | 含义 | 条数 |
| --- | --- | --- |
| `script` | `check_docs.py` 判定的确定性规则（节名、ID、字段与取值词表、引用可解析、清单比对、语言、含糊词） | 55 |
| `ai` | 只有模型能判的语义规则（判据是否可观测、理由是否成立、是否重复、是否诚实） | 36 |
| `clippy` / `rustdoc` | 由编译器与 Clippy 承担，**不在文档轨道重复实现** | 13（8 + 5） |

`check_docs.py --audit-coverage` 是自检门禁：每条判据必须恰好登记一次执行方；标 `script`
但没有实现、或已实现却标成别的执行方，都直接失败。这防止分工表与脚本漂移。

**diff 模式只审被改动的那份文档**：提交里改了 `requirements.md` 就只出 QR 轨道的结果，
同 crate 的 `design.md`/`security.md` 的旧节名不参与阻塞。理由是本仓审查原则
（`docs/ai/review/README.md` 维护原则 5：发现型规则只评论 diff 可评论的行），也避免
"碰一条轨道就被要求四条一起迁移"。rustdoc 轨道在 diff 模式不跑——那条轨道由
`missing_docs`、`missing_safety_doc` 与 `rustdoc::*` 承担。

```sh
python3 docs/ai/review/module-docs/check_docs.py --staged           # 仅本次提交的 crate
python3 docs/ai/review/module-docs/check_docs.py --lane QR --crate task/kworkng
python3 docs/ai/review/module-docs/check_docs.py --diff-base origin/main
python3 docs/ai/review/module-docs/check_docs.py --crate task/kworkng/crates/kworkerpool_ng
python3 docs/ai/review/module-docs/check_docs.py --all --summary    # 全仓基线，恒返回 0
make check_docs                                                     # 导出一致性 + 分工自检 + staged
```

分级由脚本按 `Cargo.toml` 与源码计算（`--grade` 可打印各 crate 档位）。
`--diff-base` / `--staged` 只检改动涉及的 crate，并额外启用 diff 型判据（DD-013、SD-008）。

**存量与增量的边界**：全仓基线目前是 199 个 crate、6257 条发现，绝大多数是旧文档的节名与
缺记录问题。因此 CI 只在 **PR 触达的 crate** 上阻塞（`Jenkinsfile` 的 Doc Check 阶段按 PR 与
目标分支的 merge base 运行 `--diff-base`），分支构建只打印 `--all --summary` 基线，不失败。
pre-commit 在暂存区含 `docs/{requirements,design,security}.md` 时运行 `make check_docs`，
可用 `SKIP_DOCS=1` 单步绕过。

rustdoc 轨道的规则优先交给工具：`missing_safety_doc` 已 `deny` 且
`check-private-items = true`（`Cargo.toml:92`、`clippy.toml:8`），`missing_docs` 与
`rustdoc::*` 应同样由 workspace lint 承担而不是模型审查；启用存量清理前，这些条目在
`rule-executors.tsv` 里标为 `clippy` / `rustdoc`，不注入模型。

## 六、依据

节名与字段不是自造的，取自公开与官方文本，逐条出处与原文摘录保存在
`task/kworkng/docs/share/12-…15-调研-*.md`（需求 29148/830/MIL-498/EARS/Zephyr；设计
IEEE 1016/42010/arc42/C4/ADR/Google·AWS；安全 NIST 800-30/SSDF/SDL·TMT/OWASP/21434/IEC 60812
与 Linux·Chromium·ANSSI·Tock·seL4 的 unsafe 案例实践；rustdoc RFC 1574/API Guidelines 与
core/std 实测计数）。
