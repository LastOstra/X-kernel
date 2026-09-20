规则 ID	等级	检查点	合格标准	问题判定	错误示例
RD-001	MUST	检查审计范围内 crate、模块和公开 API rustdoc 所使用的语言。	审计范围内的 rustdoc 全部使用英文，或者命中明确豁免	审计范围内存在非英文 rustdoc 且不满足任何豁免；指定 crate 全量审计时，未修改的既有中文 rustdoc 同样报告问题	例如：指定 crate 全量审计时，公开函数 rustdoc 写成“创建新的映射”，且该文档不属于本地化豁免范围。
RD-002	MUST	检查每个 Cargo target 的 crate 级 rustdoc。	源码根存在绑定到 crate 的 //! 或 #![doc]	完全没有 crate 级文档或文档为空	例如：`lib.rs` 包含 crate 实现，但文件根没有 `//!` 或 `#![doc]` 文档。
RD-003	MUST	检查从 crate 外可达模块的 rustdoc。	模块声明或模块文件开头存在绑定到该模块的文档	公开模块没有绑定文档或文档为空	例如：存在 `pub mod cache;`，但对应模块声明或 `cache.rs` 开头没有模块级文档。
RD-004	MUST	检查从 crate 外可达条目及公开 trait 关联项的 rustdoc。	每个公开条目及公开 trait 关联函数、关联类型和关联常量都有直接绑定的非空文档	任一公开条目或公开 trait 关联项没有绑定文档或文档为空	例如：`pub fn map(...)` 或公开 trait 的关联类型没有直接绑定的 `///` 文档。
RD-005	MUST	检查公开 struct、union 字段和 enum variant 的 rustdoc。	每个公开字段和 variant 都有直接绑定的非空文档	公开字段或 variant 没有绑定文档或文档为空	例如：`pub struct Entry { pub id: u64 }` 中公开字段 `id` 没有文档。
RD-006	MUST	检查公开 API 声明变化后 rustdoc 中保留的旧名称和旧类型事实。	rustdoc 不再引用已失效的名称或完整类型路径	rustdoc 仍引用已删除、改名或改型的声明元素	例如：参数已从 `timeout_ms` 改为 `timeout_ns`，rustdoc 仍说明 `timeout_ms` 的单位和行为。
RD-007	MUST	检查公开 unsafe fn 和 unsafe trait 的 Safety 小节。	直接绑定 rustdoc 中存在非空的 # Safety 小节	Safety 小节缺失或为空	例如：公开 `unsafe fn from_raw(...)` 只有概述，没有 `# Safety` 小节。
RD-008	MUST	检查 Safety 小节记录的调用者或实现者前提。	小节列出能够约束参数、指针、别名、生命周期、并发或状态的具体条件	小节只写“调用者保证安全”等空泛内容	例如：`# Safety` 只写“调用者必须保证安全”，没有说明指针对齐、有效范围或别名约束。
RD-009	MUST	检查未声明 ignore 的 Rust 文档代码块的编译或测试结果。	普通示例通过 doctest，no_run 示例能够编译，compile_fail 示例按预期失败	示例无法编译、测试结果错误或代码块属性与实际结果不符	例如：普通 Rust 示例调用已删除的函数，导致 doctest 编译失败。
RD-010	MUST	检查 rustdoc 文档内链接的解析结果。	编译器没有 broken_intra_doc_links 诊断	链接无法解析、目标歧义或解析失败	例如：文档使用 [`Mapping`]，但当前作用域中没有唯一可解析的 `Mapping`。
RD-011	MUST	检查公开 rustdoc 链接到的私有目标。	编译器没有 private_intra_doc_links 诊断	公开文档链接到私有 item，正常公开文档中链接会失效	例如：公开函数文档链接 [`private::State`]，该目标只在 `document-private-items` 模式下可见。
RD-012	MUST	检查 rustdoc 代码块属性、Rust 代码块、HTML 标签和反引号的语法诊断。	没有 invalid_codeblock_attributes、invalid_rust_codeblocks、invalid_html_tags 或 unescaped_backticks 诊断	出现任一对应 rustdoc 诊断	例如：代码块写成 ```rust,unknown，或文档包含未闭合的 `<div>`，触发对应 rustdoc 诊断。
RD-013	MUST	检查公开重导出目标的解析结果和最终导出项的 rustdoc。	目标唯一解析，最终导出项具有非空文档	目标无法解析，或最终导出项没有文档	例如：`pub use old::Device` 的目标已不存在，或最终导出的 `Device` 没有文档。
RD-014	SHOULD	检查 crate 级 rustdoc 对用途、主要能力和首选公开入口的说明。	概述能够回答 crate 用于什么以及从哪里开始使用	只有 crate 名称或泛泛描述，没有用途和入口说明	例如：crate 文档只有“kfoo crate”，没有说明用途、主要能力或从哪个公开入口开始使用。
RD-015	SHOULD	检查 crate 级 rustdoc 中的主要使用示例或等价示例链接。	示例能够展示 crate 的典型用途	没有示例，也没有链接到适用示例	例如：crate 文档介绍了主要能力，但既没有示例，也没有链接到可用示例。
RD-016	SHOULD	检查模块 rustdoc 的职责概述及主要公开类型说明。	模块说明提供高层概览，公开类型文档不只要求读者返回模块说明	模块没有职责概述，或类型文档仅写“参见模块文档”而不能独立理解	例如：模块文档只写“Cache module”，而公开类型文档只写“参见模块文档”，无法独立理解类型用途。
RD-017	SHOULD	检查公开条目 rustdoc 首段的摘要内容。	首段能够作为搜索结果和模块概览中的独立摘要	首段为空、只重复名称，或不能说明条目用途	例如：`map` 的首段只写“Map.”，只是重复名称，没有说明该函数做什么。
RD-018	SHOULD	检查直接返回 Result 的公开函数和方法的 Errors 小节。	直接绑定 rustdoc 中存在非空的 # Errors 小节	Errors 小节缺失或为空	例如：公开函数返回 `Result<T, Error>`，但直接绑定的 rustdoc 中没有 `# Errors` 小节。
RD-019	SHOULD	检查 Errors 小节记录的错误类型和主要错误条件。	列出的错误类型和 variant 能够在当前公开返回类型中找到	Errors 小节只有“可能返回错误”，或列出不存在的错误类型和 variant	例如：Errors 小节只写“失败时返回错误”，或列出当前返回类型中不存在的 `Error::Busy`。
RD-020	SHOULD	检查直接包含 panic、assert、unwrap、expect、todo 或 unimplemented 的公开函数的 Panics 小节。	直接绑定 rustdoc 中存在非空的 # Panics 小节	Panics 小节缺失或为空	例如：公开函数包含 `assert!(len > 0)`，但 rustdoc 中没有 `# Panics` 小节。
RD-021	SHOULD	检查 Panics 小节记录的直接 panic 条件。	所述条件能够对应到函数中的直接 panic、assert、unwrap 或 expect 路径	只有“可能 panic”的笼统说明，或所述直接条件在当前函数中不存在	例如：Panics 小节只写“可能 panic”，没有说明 `len == 0` 会触发函数中的断言。
RD-022	SHOULD	检查非平凡公开 API 的示例或共享示例链接。	示例展示该 API 的典型用途或关键约束	复杂公开 API 没有示例，也没有可访问的共享示例	例如：一个需要多步配置的公开 builder 没有示例，也没有链接到共享示例。
RD-023	SHOULD	检查不能运行的示例所使用的代码块属性。	代码块属性准确表达不能运行或预期编译失败的原因	可以编译验证的示例被标记为 ignore，导致完全跳过检查	例如：示例能够编译但不能实际运行，却被标记为 `ignore` 而不是 `no_run`。
RD-024	SHOULD	检查 rustdoc 中 URL 的链接形式。	没有 bare_urls 诊断	出现裸 URL，渲染后不是可点击链接	例如：文档直接写 `https://example.com/spec`，未使用 Markdown 链接或自动链接。
RD-025	SHOULD	检查 rustdoc 中 Rust 类型的表示形式和文档内链接。	泛型类型保留参数形式，相关类型链接能够解析	文档使用已失效的简称、丢失关键泛型参数，或相关类型无法定位	例如：文档只写 `Option` 而遗漏关键泛型参数，并将相关公开类型写成无法解析的普通文本。
RD-026	SHOULD	检查公开宏 rustdoc 的调用语法、参数说明和示例。	宏文档能够展示合法调用并说明主要输入	宏只有名称说明，没有调用形式或示例	例如：公开宏文档只有“创建映射”，没有展示调用形式、参数含义或可检查示例。
RD-027	SHOULD	检查直接触发不可恢复终止的公开 API 的 Aborts 小节。	直接绑定 rustdoc 中存在非空的 # Aborts 小节并说明直接条件	存在直接不可恢复终止路径但没有 Aborts 说明	例如：公开函数直接调用 `abort()`，但 rustdoc 中没有 `# Aborts` 小节说明触发条件。
RD-028	MAY	检查示例所展示的 API 使用意图。	示例体现典型场景、结果或与其他 API 的组合	示例只重复函数签名能够直接看出的调用方式时，可作为改进建议报告	例如：示例只有一行 `foo();`，没有体现使用场景、结果或与其他 API 的组合，可作为改进建议。