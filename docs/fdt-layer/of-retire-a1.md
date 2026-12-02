# OF-RETIRE A-1 dependency accounting

This note records the direct `of` Cargo dependencies at the MapTuple/dice
batch head. The authoritative query is a source-tree search, not
`cargo tree -i of` under default features/targets:

```text
$ git grep -l '^of = \|of\.workspace' 6803ee26c -- '**/Cargo.toml'
arch/kcpu/Cargo.toml
arch/kcpu_id_map/Cargo.toml
arch/khal/Cargo.toml
boot/kernel-boot/Cargo.toml
core/kruntime/Cargo.toml
platforms/kplat-aarch64/Cargo.toml
platforms/kplat-loongarch64/Cargo.toml
platforms/kplat-riscv64/Cargo.toml
```

Count at the MapTuple/dice head: **8**. After the khal sub-batch the remaining direct dependents were **7**; after
kcpu/kcpu_id_map they were **5**; after boot/kruntime they were **3**. The
kplat sub-batch migrated all three and the `of` crate/direct dependency count is
now **0**. The directory is deleted.

`PciHostInfo` moved to `khal::firmware::pci` with `host_id: Option<FwNodeId>`
(DT `Some`, ACPI `None`). This completes the B1 host-id prerequisite; MapTuple
is already in this PR.

## Batch ownership

| Direct dependent | Batch | Evidence / condition |
| --- | --- | --- |
| `arch/khal` | boot: khal sub-batch (first) | **migrated**; boot global, Chosen, memory views, PCI host/INTx moved; `of` Cargo line removed |
| `arch/kcpu` | boot: kcpu/kcpu_id_map sub-batch | **migrated**: riscv FdtNode/LinuxFdt and CPU-node accessors now use rs-fdtree; of dependency removed |
| `arch/kcpu_id_map` | boot: kcpu/kcpu_id_map sub-batch | **migrated**: early from_ptr bootstrap preserved before boot::fdt; runtime path uses boot global; of dependency removed |
| `boot/kernel-boot` | boot: boot/kruntime sub-batch | **migrated**: from_ptr memory/total-size views; rs_fdtree boot feature only (no alloc); of dependency removed |
| `core/kruntime` | boot: boot/kruntime sub-batch | **migrated**: ut uses `khal::pmu::irq()`; no PMU plan logs `SKIP: no PMU plan` and returns, no `PMU_IRQ` fallback; of dependency removed |
| `platforms/kplat-aarch64` | kplat | **migrated**: PSCI/memory/PMU plan use rs-fdtree/PmuIrqPlan; of removed |
| `platforms/kplat-riscv64` | kplat | **migrated**: boot tree + /cpus lookup; SBI timer/PLIC boundaries unchanged |
| `platforms/kplat-loongarch64` | kplat | **migrated**: syscon policy is platform-local over FwNode; docs T-01 retained |

## Boot prerequisite

Before the boot batch starts, produce the one-page
"boot consumption → interface mapping" table covering CPU enumeration,
enabled/present data, chosen reads, and the global handle shape. The boot
order is hardened to:

```text
khal -> kcpu/kcpu_id_map -> boot/kernel-boot/kruntime
```

No boot implementation starts until the mapping table is approved.
