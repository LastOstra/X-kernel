规则 ID	等级	检查点	合格标准	问题判定	错误示例
DD-001	MUST	检查审计范围内 docs/design.md 正文所使用的语言。	审计范围内的正文全部使用英文，或者命中明确豁免	审计范围内存在非英文正文且不满足任何豁免；指定 crate 全量审计时，未修改的既有中文正文同样报告问题	例如：指定 crate 全量审计时，docs/design.md 的“模块职责”一节仍使用中文，且该文件不属于本地化豁免范围。
DD-002	MUST	检查目标 crate 的 docs/design.md 是否存在以及是否包含正文。	全量审计的目标 crate 存在非空的 docs/design.md；新增 crate 的 diff 同时新增该文件	目标 crate 缺少 docs/design.md、文件为空，或新增 crate 的 diff 没有提供该文件	例如：审计 crate foo 时，foo/docs/design.md 不存在；或新增 crate 的 diff 未同时新增该文件。
DD-003	MUST	检查 docs/design.md 引用的文件路径、模块路径、类型和成员。	所有引用均能解析到当前 crate 中的真实实体	引用无法解析，或仍指向已经删除、改名、移动的实体	例如：文档引用 `crate::cache::Entry`，但代码中该类型已改名为 `CacheEntry`。
DD-004	MUST	检查 docs/design.md 描述的 crate 根模块、公开模块和公开重导出。	文档中的模块名称、层级和导出关系与代码声明一致	文档包含不存在的模块、错误的层级关系或已经失效的导出关系	例如：文档写明 crate 根公开导出 `cache` 模块，但代码中的 `cache` 已被删除或不再公开。
DD-005	MUST	检查 docs/design.md 描述的 crate 依赖、依赖方向和 feature。	依赖名称、方向以及文档明确列出的 feature 与 Cargo 配置一致	文档记录了不存在、方向错误或 feature 不一致的依赖关系	例如：文档写明本 crate 依赖 `kirq` 的 `worker` feature，但 Cargo.toml 中不存在该依赖或 feature。
DD-006	MUST	检查 docs/design.md 记录的 Rust 状态类型和状态名称。	文档中的状态类型和 variant 均能在代码中找到	文档包含不存在、已删除或已经改名的状态	例如：文档仍记录 `State::Ready`，但当前 enum 已将该 variant 改名为 `State::Active`。
DD-007	MUST	检查 docs/design.md 记录的状态转换起点、终点和触发操作。	转换两端的状态存在，触发操作对应当前函数或事件	转换引用不存在的状态、函数或事件	例如：文档写 `Init` 通过 `start()` 转为 `Ready`，但当前代码中没有 `Ready` 状态或 `start()` 触发路径。
DD-008	MUST	检查 docs/design.md 列出的字段、variant、supertrait 和关联类型。	文档列出的名称和类型与当前声明一致	文档仍描述已删除、改名或改型的成员	例如：文档列出结构体字段 `owner`，但当前声明已删除该字段或改变其类型。
DD-009	MUST	检查 docs/design.md 记录的错误类型、失败结果和重试结果。	错误名称和结果类别均能在当前声明中找到	文档包含不存在、已删除或已改名的错误和结果类别	例如：文档写操作返回 `Error::Busy`，但当前返回类型中不存在该 variant。
DD-010	MUST	检查 docs/design.md 范围清单或目录树中的源码路径。	清单中的文件和目录均存在于当前 crate	清单包含不存在、已经移动或不属于当前 crate 的路径	例如：目录树仍列出 `src/legacy.rs`，但该文件已经移动或删除。
DD-011	SHOULD	检查 docs/design.md 对 crate 用途、职责范围和不负责边界的说明。	读者能够区分该 crate 的职责与相邻 crate 的职责	没有说明 crate 用途或职责边界，导致归属无法判断	例如：文档只写“提供通用能力”，没有说明本 crate 与相邻 crate 各自负责什么。
DD-012	SHOULD	检查 docs/design.md 对直接交互方及交互方向的说明。	主要外部参与者及交互方向能够与当前依赖和公开接口对应	遗漏主要外部交互方，或把不存在的交互方写入当前设计	例如：代码通过 provider 调用 `kirq`，但文档既未列出该交互方，也未说明谁调用谁。
DD-013	SHOULD	检查 diff 涉及的 crate 根模块或公开模块在 docs/design.md 中的覆盖情况。	每个受影响模块在文档中得到新增、删除或更新，且使用当前模块名称	代码发生所列模块变化，但文档没有覆盖受影响职责或关系	例如：diff 将公开模块 `net` 改名为 `network`，但文档仍使用旧模块名且未更新其职责关系。
DD-014	SHOULD	检查 docs/design.md 对跨 crate 公开接口的角色和交互关系说明。	审计识别出的跨 crate 接口均能对应到文档中的角色和交互关系	代码中存在跨 crate 接口，但文档没有对应说明，或说明遗漏交互一方	例如：代码公开 `DeviceProvider` trait，但文档未说明其提供方、使用方或调用方向。
DD-015	SHOULD	检查 docs/design.md 对核心运行时交互或数据流的说明。	流程步骤使用当前代码实体，并能说明主要组件之间的先后或数据传递关系	没有核心运行时流程，或流程引用已失效的组件和入口	例如：crate 的核心路径是 `register → dispatch → complete`，但文档只列组件名称，没有描述这条交互流程。
DD-016	SHOULD	检查 docs/design.md 对代码中状态模型的状态含义和主要转换的说明。	审计识别出的状态类型、状态含义及主要转换在文档中有对应说明	代码中存在明确状态模型，但文档没有状态说明或没有任何转换说明	例如：代码以 `enum State` 和 match 分支实现 `Idle → Running → Stopped`，文档却没有说明这些状态或转换。
DD-017	SHOULD	检查 docs/design.md 对共享可变状态、同步原语及其保护对象的说明。	审计识别出的同步原语和受保护对象能够对应到文档说明	代码中存在明确的共享状态和同步原语，但文档没有对应并发说明	例如：`Mutex<Registry>` 保护共享注册表，但文档没有说明该锁保护哪个对象。
DD-018	SHOULD	检查 docs/design.md 对公开入口或 callback 执行上下文约束的说明。	每个已识别的受限入口及其约束都能在文档中找到	代码中存在明确上下文限制，但文档没有记录对应入口和限制	例如：公开 callback 只能在中断上下文调用，但文档未记录该入口的上下文限制。
DD-019	SHOULD	检查 docs/design.md 对资源构造、使用和清理路径的说明。	已识别资源的创建、使用和清理路径均能对应到文档说明	代码中存在成对的获取与清理路径，但文档没有说明该资源生命周期	例如：资源通过 `register()` 获取并由 `unregister()` 或 `Drop` 释放，但文档只描述了创建路径。
DD-020	SHOULD	检查 docs/design.md 对未支持或未实现能力的限制说明。	已知未实现或不支持的能力与当前代码位置相符	代码明确暴露未支持能力但文档未说明，或文档仍声称该能力已经实现	例如：公开入口仍返回 `Error::NotSupported`，但文档未说明限制，或反而声称该能力已实现。
DD-021	MAY	检查 docs/design.md 对重要设计取舍、选择理由和替代方案的记录。	记录的理由与当前采用的设计一致	重要取舍只有结论而没有理由时，可作为改进建议报告	例如：实现选择自旋锁而未记录选择理由或被放弃的替代方案，可作为改进建议。