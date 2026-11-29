# Boot-chain `of` consumption → interface map

Status: historical gate record, completed. Baseline at approval was
`feat/of-retire-final @ 5eb178e19`; all mapped consumers are now migrated and
the legacy parser has been deleted.

Legend:

- **existing** — reuse an already-reviewed fdtree/fwnode capability;
- **new** — interface candidate requiring approval and implementation first;
- **delete** — no replacement; remove after consumers move.

## 1. khal (first sub-batch)

| of call site | Target |
| --- | --- |
| `legacy init_device_tree_ptr` (`firmware/init.rs:15`) | **new** `rs-fdtree::boot::init_from_ptr`; fdtree owns the global `LinuxFdt` and boot pointer |
| `legacy fdt` (`init.rs:17`, `devices.rs:97`, `state.rs:31`) | **new** `rs-fdtree::boot::fdt()`; no khal-owned DT type |
| `legacy dtb_total_size` (`firmware/mod.rs:50`) | **existing** `LinuxFdt::total_size` after boot `fdt()` |
| `legacy chosen_stdout_path` (`init.rs:22`) | **existing** `Chosen::stdout_path` (keeps legacy `linux,stdout-path` fallback) |
| `legacy chosen_bootargs` (`init.rs:27,58`, `state.rs:18`) | **existing** `Chosen::bootargs` |
| `legacy chosen_log_level` (`state.rs:26`) | **existing** `Chosen::x_kernel_log_level` |
| `legacy read_memory_regions` / `read_named_reserved_memory_regions` (`memory_source/dt.rs:27,38`) | **existing** `LinuxFdt::memory_regions` / `reserved_memory_nodes`; fixed-capacity collection stays khal |
| `legacy generic_pci_host_info` / `generic_pci_non_prefetchable_mem_range` / `generic_pci_legacy_interrupt` (`devices.rs:113,142,165,187`) | **new/move** `PciHostInfo`/`PciRangeInfo` to khal/PCI; `interrupt-map` uses **existing** MapTuple + NodeIndex; PCI policy stays PCI |
| `pub use legacy {InterruptInfo, InterruptTrigger, InterruptControllerKind, PciHostCam, PciHostInfo, PciRangeInfo}` (`devices.rs:30`) | **new/move** types to khal/PCI; **delete** of re-export |

## 2. kcpu / kcpu_id_map (second sub-batch)

| of call site | Target |
| --- | --- |
| `legacy LinuxFdt` (`kcpu/src/riscv/hwprobe.rs`, `kcpu_id_map/cpu_id.rs`, arch/*) | **existing** `rs_fdtree::LinuxFdt` |
| `legacy FdtNode` (`kcpu/src/riscv/{cpuinfo,hwprobe}.rs`) | **existing** `rs_fdtree::FdtNode` |
| `legacy enabled_cpu_nodes` (`kcpu_id_map/cpu_id.rs:246`, arch/*; `hwprobe.rs:172`) | **existing** `FdtNode::is_available` + `CpuNode::from_node`; no new parser |
| `legacy cpu_node_reg` (`cpu_id.rs:247`, `hwprobe.rs:173`) | **existing** `CpuNode::hardware_id` |
| `legacy fdt()` (`kcpu_id_map/arch/{aarch64,riscv64,loongarch64}.rs`) | **new** `rs-fdtree::boot::fdt()`; early `init_boot_cpu_id_map` uses **existing** `LinuxFdt::from_ptr` |
| `legacy parent_property_u64`/local `property_u64` (`hwprobe.rs:375`) | **existing** `FdtNode` property/read helpers; no of |

## 3. boot/kernel-boot and kruntime (third sub-batch)

| of call site | Target |
| --- | --- |
| `legacy read_memory_regions_from_ptr` (`boot/*/mmu.rs`) | **existing** `LinuxFdt::from_ptr(ptr).memory_regions()` |
| `legacy dtb_total_size_from_ptr` (`boot/*/mmu.rs`) | **existing** `LinuxFdt::from_ptr(ptr).total_size()` |
| `legacy pmu_irq_or` in `core/kruntime/ut-tests/tests_workqueue/irq_work.rs:281,303` | **new** `khal::pmu::irq()` backed by the platform PMU plan; the guest test must not use a hard-coded `kbuild_config::PMU_IRQ` unless the PMU provider explicitly has no plan. If no platform IRQ accessor is approved, the test-only fallback must be documented and scoped; production code must not read `of` |

`kruntime` is **not a zombie dependency**: `src` has zero references, but the
guest test above still uses `legacy pmu_irq_or`. It moves to the boot/kruntime
sub-batch only after `khal::pmu::irq()` (or approved equivalent) lands.

## 4. Hard boot prerequisites / ordering

```text
1. rs-fdtree::boot::{init_from_ptr, fdt}          [new, approval]
2. khal::pmu::irq() or approved PMU IRQ accessor  [new, approval]
3. khal sub-batch
4. kcpu/kcpu_id_map sub-batch
5. boot/kernel-boot/kruntime sub-batch
```

Each sub-batch: four-architecture build + QEMU boot smoke on all architectures;
failure stops the batch and reports, no stacking commits. Update
`docs/fdt-layer/of-retire-a1.md` status columns in the same sub-batch.

## 5. Explicit non-goals

- No mask/rid/msi-map policy in fdtree.
- No khal `fdt()` escape hatch or DT type above fwnode.
- No driver-local CPU/chosen parser.


## Final State

All mapped consumers migrated; the `of` crate and workspace dependency are
deleted. The PMU PPI-shaped Kconfig fallback is preserved in
`kplat-aarch64::firmware::PmuIrqPlan`; LoongArch `syscon-poweroff` is local
platform policy over `FwNode`.
