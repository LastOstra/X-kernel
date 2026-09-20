# X-Kernel TEE 跨架构可信根兼容设计

## 引言

可信执行环境（TEE）的核心价值在于为敏感计算提供硬件级隔离保护，而这一保护的可信程度最终取决于信任链的起点——硬件可信根。然而，不同处理器架构提供的可信根机制差异显著：ARM 生态依赖 DICE 证书链或 VirtCCA 固件接口，x86 生态则通过虚拟化安全扩展如 Hygon CSV 暴露密封密钥。X-Kernel 作为面向多架构的 Rust 操作系统内核，其 TEE 子系统必须在保持上层安全语义统一的前提下，适配这些异构的硬件信任锚。本文档阐述 X-Kernel TEE 如何通过分层抽象实现跨架构可信根兼容，以及信任链从硬件根到应用层的完整构建过程。

## 硬件可信根的异构性

在 AArch64 平台上，当固件遵循 OpenDICE 规范时，可信根以 DICE（Device Identifier Composition Engine）handover 数据的形式存在于固件预留的内存区域中。该区域的物理地址和大小通过设备树的 reserved-memory 节点描述，内核启动时由 OF 驱动解析并映射为虚拟地址。handover 数据采用 CBOR 编码，包含两个核心分量：CDI_Attest 用于身份认证链的延伸，CDI_Seal 用于数据密封。X-Kernel 的 DICE 实现使用国密 SM2 算法生成 COSE 格式证书，每一级引导阶段将代码度量值、配置描述、授权哈希等输入通过 KDF 派生为下一阶段的 CDI，从而形成可逐级验证的证书链。

同样在 AArch64 平台上，当运行于鲲鹏等支持 VirtCCA 的环境中时，可信根通过 TSI 固件的 SMC 调用获取。内核向安全世界发起 SMC_TSI_HUK_DERIVE_KEY 请求，传入算法标识和用户参数，固件返回 32 字节的 image key。该 image key 由硬件安全模块基于芯片唯一密钥派生，具有不可提取性，仅能通过固件接口间接使用，因此即使攻击者获得内核的控制权，也无法直接读取原始密钥材料。

在 x86_64 平台上，当运行于海光 Hygon CSV 虚拟化环境中时，可信根通过 KVM hypercall 获取。TEE 内核构造包含随机 user_data 和 mnonce 的认证请求，计算其 SM3 哈希后发起 KVM_HC_VM_ATTESTATION hypercall。Hypervisor 返回的 attestation report 中包含 32 字节的 sealing key，该密钥由 CSV 硬件基于平台根密钥和虚拟机度量值派生，确保同一 VM 镜像在不同宿主机上获得不同的 sealing key，从而实现 VM 级别的绑定保护。

## 架构适配层的设计

面对上述三种截然不同的硬件接口，X-Kernel 采用编译期 feature flag 配合架构子模块的方式实现适配。每个可信根路径被封装为独立的 Rust 模块，位于 tee_kernel crate 的 arch 目录下，各自实现统一的 get_huk_key 函数签名。该函数接收一个可变字节切片作为输出缓冲区，负责从硬件可信根派生出固定长度的 HUK（Hardware Unique Key）并写入其中。上层代码通过统一入口函数 tee_otp_get_hw_unique_key 调用，该函数使用 cfg_if! 宏在编译期选择对应平台的实现，并将输出缓冲区先填充为固定模式值作为哨兵，随后调用平台特定的实现覆盖之，确保即使某个平台实现遗漏了部分字节的写入，调用者也能通过哨兵值检测到异常。

架构适配层的关键设计决策是将所有硬件差异收敛到 HUK 派生这一步。无论底层是 DICE 的 CDI_Seal、VirtCCA 的 image key 还是 CSV 的 sealing key，各模块均通过 HKDF-HMAC-SM3 进行最终派生，使用不同的 salt 字符串确保域分离，派生结果统一为 32 字节的 HUK 材料，对上层完全透明。在编译约束方面，X-Kernel 通过 compile_error! 宏强制保证同一构建中不会同时启用 dice_huk_key 和 virtcca_huk_key 两个 feature，因为二者面向同一架构的不同安全机制，混用会导致信任语义混乱。feature 的选择由上层 Kconfig 配置驱动，最终映射为 Cargo feature 传递给 TEE crate 的编译过程。

## 从 HUK 到完整信任链

HUK 作为内核 TEE 子系统的统一信任锚，向上支撑两类安全能力：密钥派生和身份验证，前者保护运行时的密钥材料，后者保护加载时的代码完整性，二者互补构成完整的信任链。

在密钥派生方面，TEE 内核通过 huk_subkey_derive 函数从 HUK 派生用途特定的子密钥。派生过程使用 HMAC-SM3，以 HUK 为密钥、以用途标识符和常量数据的拼接为消息，生成与 HUK 等长的子密钥。不同的用途标识符对应不同的安全域：RPMB 密钥用于安全存储的完整性保护，SSK 用于会话密钥协商，DIE_ID 用于设备唯一标识，TA Enc 用于可信应用的数据加密。这种基于用途的域分离确保即使某一子密钥泄露，也不会危及其他安全域，从而将 HUK 这一单一信任锚的安全边界扩展到整个 TEE 运行时。

在身份验证方面，可信应用 TA 的加载采用独立于硬件可信根的 PKIX 证书链验证机制。TA 以 ELF 格式分发，其镜像中包含 .ta_signature 段，由 TA 开发者使用私钥签名。X-Kernel 在编译时将根 CA 证书嵌入内核镜像，加载 TA 时调用 PKIX 路径验证器校验签名链的完整性和时效性，验证失败的 TA 将被拒绝加载。这种设计将 TA 的信任锚定在软件供应链的 CA 体系上，与硬件可信根形成互补：硬件根保护运行时密钥材料，CA 根保护代码完整性，二者分别对应运行态和加载态的安全需求，缺一不可。

## 数据流全景与可扩展性

从全局视角看，X-Kernel TEE 的信任链数据流可概括为五个阶段。第一阶段，硬件或固件产生原始可信根材料——DICE handover 存储于固件预留内存，VirtCCA image key 由 SMC 实时返回，CSV sealing key 嵌入 attestation report。第二阶段，平台适配模块读取原始材料并进行格式解析和边界校验，确保数据长度和布局符合预期。第三阶段，通过 HKDF-HMAC-SM3 将异构的原始材料归一化为统一格式的 HUK。第四阶段，从 HUK 派生用途特定的子密钥，或结合编译时嵌入的 CA 证书构建 TA 身份验证链。第五阶段，TEE 核心服务——安全存储、加密操作、TA 生命周期管理、TIPC 通信——在统一密钥模型上运行，对底层硬件差异完全无感知。整个信任链全程使用国密算法族：哈希使用 SM3，非对称签名使用 SM2，密钥派生使用基于 HMAC-SM3 的 HKDF，对称加密使用 SM4 的 XTS 模式，通过 tee_crypto crate 提供纯 Rust 实现，避免外部 C 密码库的运行时依赖，降低了 TEE 内核的攻击面。

这种分层设计使得 X-Kernel 能够在不修改上层 TEE 逻辑的前提下，通过添加新的 arch 子模块和对应的 feature flag 来支持未来的可信根机制，例如 Intel TDX 或 AMD SEV-SNP。新平台只需实现 get_huk_key 接口并注册相应的 Kconfig 选项，即可被现有信任链框架接纳，所有上层密钥派生和身份验证逻辑无需任何改动。