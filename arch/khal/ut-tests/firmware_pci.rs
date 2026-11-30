// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

extern crate alloc;

use alloc::{boxed::Box, vec, vec::Vec};

use unittest::{assert_eq, def_test};

use super::*;

const FDT_MAGIC: u32 = 0xd00dfeed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_END: u32 = 9;

struct TestDtbBuilder {
    structs: Vec<u8>,
    strings: Vec<u8>,
    memreserve: Vec<(u64, u64)>,
}

impl TestDtbBuilder {
    fn new() -> Self {
        Self {
            structs: Vec::new(),
            strings: Vec::new(),
            memreserve: Vec::new(),
        }
    }

    fn push_be32(buf: &mut Vec<u8>, value: u32) {
        buf.extend_from_slice(&value.to_be_bytes());
    }

    fn push_be64(buf: &mut Vec<u8>, value: u64) {
        buf.extend_from_slice(&value.to_be_bytes());
    }

    fn align(buf: &mut Vec<u8>) {
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    }

    fn begin_node(&mut self, name: &str) {
        Self::push_be32(&mut self.structs, FDT_BEGIN_NODE);
        self.structs.extend_from_slice(name.as_bytes());
        self.structs.push(0);
        Self::align(&mut self.structs);
    }

    fn end_node(&mut self) {
        Self::push_be32(&mut self.structs, FDT_END_NODE);
    }

    fn string_offset(&mut self, name: &str) -> u32 {
        let target = name.as_bytes();
        let mut offset = 0usize;
        while offset < self.strings.len() {
            let tail = &self.strings[offset..];
            let Some(end) = tail.iter().position(|&byte| byte == 0) else {
                break;
            };
            if &tail[..end] == target {
                return offset as u32;
            }
            offset += end + 1;
        }

        let offset = self.strings.len() as u32;
        self.strings.extend_from_slice(target);
        self.strings.push(0);
        offset
    }

    fn prop(&mut self, name: &str, value: &[u8]) {
        let name_off = self.string_offset(name);
        Self::push_be32(&mut self.structs, FDT_PROP);
        Self::push_be32(&mut self.structs, value.len() as u32);
        Self::push_be32(&mut self.structs, name_off);
        self.structs.extend_from_slice(value);
        Self::align(&mut self.structs);
    }

    fn prop_empty(&mut self, name: &str) {
        self.prop(name, &[]);
    }

    fn prop_str(&mut self, name: &str, value: &str) {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        self.prop(name, &bytes);
    }

    fn prop_u32(&mut self, name: &str, value: u32) {
        self.prop(name, &value.to_be_bytes());
    }

    fn prop_u32s(&mut self, name: &str, values: &[u32]) {
        let mut bytes = Vec::with_capacity(values.len() * 4);
        for value in values {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        self.prop(name, &bytes);
    }

    fn prop_reg64(&mut self, name: &str, values: &[(u64, u64)]) {
        let mut bytes = Vec::with_capacity(values.len() * 16);
        for &(addr, size) in values {
            bytes.extend_from_slice(&((addr >> 32) as u32).to_be_bytes());
            bytes.extend_from_slice(&(addr as u32).to_be_bytes());
            bytes.extend_from_slice(&((size >> 32) as u32).to_be_bytes());
            bytes.extend_from_slice(&(size as u32).to_be_bytes());
        }
        self.prop(name, &bytes);
    }

    fn add_memreserve(&mut self, address: u64, size: u64) {
        self.memreserve.push((address, size));
    }

    fn finish(mut self) -> Vec<u8> {
        Self::push_be32(&mut self.structs, FDT_END);

        let header_size = 10 * 4;
        let mem_rsvmap_size = (self.memreserve.len() + 1) * 16;
        let off_mem_rsvmap = header_size as u32;
        let off_dt_struct = (header_size + mem_rsvmap_size) as u32;
        let off_dt_strings = off_dt_struct + self.structs.len() as u32;
        let totalsize = off_dt_strings + self.strings.len() as u32;

        let mut dtb = Vec::new();
        Self::push_be32(&mut dtb, FDT_MAGIC);
        Self::push_be32(&mut dtb, totalsize);
        Self::push_be32(&mut dtb, off_dt_struct);
        Self::push_be32(&mut dtb, off_dt_strings);
        Self::push_be32(&mut dtb, off_mem_rsvmap);
        Self::push_be32(&mut dtb, 17);
        Self::push_be32(&mut dtb, 16);
        Self::push_be32(&mut dtb, 0);
        Self::push_be32(&mut dtb, self.strings.len() as u32);
        Self::push_be32(&mut dtb, self.structs.len() as u32);
        for (address, size) in self.memreserve {
            Self::push_be64(&mut dtb, address);
            Self::push_be64(&mut dtb, size);
        }
        Self::push_be64(&mut dtb, 0);
        Self::push_be64(&mut dtb, 0);
        dtb.extend_from_slice(&self.structs);
        dtb.extend_from_slice(&self.strings);
        dtb
    }
}

fn build_test_dtb() -> Vec<u8> {
    let mut builder = TestDtbBuilder::new();
    builder.add_memreserve(0x8100_0000, 0x2000);

    builder.begin_node("");
    builder.prop_u32("#address-cells", 2);
    builder.prop_u32("#size-cells", 2);
    builder.prop_str("model", "test-board");

    builder.begin_node("cpus");
    builder.prop_u32("#address-cells", 2);
    builder.prop_u32("#size-cells", 0);

    builder.begin_node("cpu@0");
    builder.prop_str("device_type", "cpu");
    builder.prop_u32s("reg", &[0, 0]);
    builder.end_node();

    builder.begin_node("cpu@1");
    builder.prop_str("device_type", "cpu");
    builder.prop_u32s("reg", &[0, 1]);
    builder.prop_str("status", "disabled");
    builder.end_node();
    builder.end_node();

    builder.begin_node("memory@80000000");
    builder.prop_str("device_type", "memory");
    builder.prop_reg64("reg", &[(0x8000_0000, 0x4000_0000)]);
    builder.end_node();

    builder.begin_node("intc");
    builder.prop_u32("phandle", 1);
    builder.prop_str("compatible", "arm,gic-400");
    builder.prop_empty("interrupt-controller");
    builder.prop_u32("#interrupt-cells", 3);
    builder.end_node();

    builder.begin_node("plic@c000000");
    builder.prop_u32("phandle", 2);
    builder.prop_str("compatible", "sifive,plic-1.0.0");
    builder.prop_empty("interrupt-controller");
    builder.prop_u32("#interrupt-cells", 1);
    builder.end_node();

    builder.begin_node("uart@1000");
    builder.prop_u32("interrupt-parent", 1);
    builder.prop_u32s("interrupts", &[0, 5, 4]);
    builder.end_node();

    builder.begin_node("virtio@2000");
    builder.prop_u32s("interrupts-extended", &[2, 9]);
    builder.end_node();

    builder.begin_node("pci@30000000");
    builder.prop_str("compatible", "pci-host-ecam-generic");
    builder.prop_u32("#address-cells", 3);
    builder.prop_u32("#size-cells", 2);
    builder.prop_u32("#interrupt-cells", 1);
    builder.prop_reg64("reg", &[(0x3000_0000, 0x0100_0000)]);
    builder.prop_u32s("bus-range", &[0, 0xff]);
    builder.prop_u32s(
        "ranges",
        &[
            0x4200_0000,
            0,
            0,
            0,
            0x8000_0000,
            0,
            0x1000_0000,
            0x0200_0000,
            0,
            0,
            0,
            0x9000_0000,
            0,
            0x0800_0000,
        ],
    );
    builder.prop_u32s("interrupt-map-mask", &[0x0000_f800, 0, 0, 0x7]);
    builder.prop_u32s("interrupt-map", &[0x0000_0800, 0, 0, 1, 1, 0, 9, 4]);
    builder.end_node();

    builder.begin_node("reserved-memory");
    builder.prop_u32("#address-cells", 2);
    builder.prop_u32("#size-cells", 2);
    builder.prop("ranges", &[]);

    builder.begin_node("region@81001000");
    builder.prop_str("compatible", "shared-dma-pool");
    builder.prop_reg64("reg", &[(0x8100_1000, 0x3000), (0x8200_0000, 0x1000)]);
    builder.end_node();

    builder.begin_node("empty@0");
    builder.prop_reg64("reg", &[(0x8300_0000, 0)]);
    builder.end_node();
    builder.end_node();

    builder.end_node();
    builder.finish()
}

fn test_dtb_bytes() -> &'static [u8] {
    build_test_dtb().leak()
}

#[expect(
    clippy::allow_attributes,
    reason = "CG-024-lint-exceptions: Dylint lint is unknown to ordinary Clippy"
)]
#[allow(
    unknown_lints,
    std_box_in_kernel_tests,
    reason = "CG-049-no-std-box-in-kernel-tests: portable firmware fixture returns static FDT \
              node borrows and needs a leaked stable FDT owner; it cannot depend on the kernel \
              allocator"
)]
fn test_fdt() -> &'static LinuxFdt<'static> {
    // SAFETY: The leaked DTB bytes live for the rest of the test process
    // and form a valid flattened device tree blob.
    let fdt = unsafe { LinuxFdt::from_ptr(test_dtb_bytes().as_ptr()) }.unwrap();
    Box::leak(Box::new(fdt))
}

#[expect(
    clippy::allow_attributes,
    reason = "CG-024-lint-exceptions: Dylint lint is unknown to ordinary Clippy"
)]
#[allow(
    unknown_lints,
    std_box_in_kernel_tests,
    reason = "CG-049-no-std-box-in-kernel-tests: portable firmware fixture returns static FDT \
              node borrows and needs a leaked stable FDT owner; it cannot depend on the kernel \
              allocator"
)]
fn pci_interrupt_test_fdt(
    parent_address_cells: u32,
    child_interrupt_cells: u32,
    map: &[u32],
) -> &'static LinuxFdt<'static> {
    let mut builder = TestDtbBuilder::new();
    builder.begin_node("");
    builder.prop_u32("#address-cells", 2);
    builder.prop_u32("#size-cells", 2);
    builder.begin_node("intc");
    builder.prop_u32("phandle", 1);
    builder.prop_str("compatible", "arm,gic-v3");
    builder.prop_empty("interrupt-controller");
    builder.prop_u32("#address-cells", parent_address_cells);
    builder.prop_u32("#interrupt-cells", 3);
    builder.end_node();
    builder.begin_node("pci");
    builder.prop_str("compatible", "pci-host-ecam-generic");
    builder.prop_u32("#address-cells", 3);
    builder.prop_u32("#size-cells", 2);
    builder.prop_u32("#interrupt-cells", child_interrupt_cells);
    builder.prop_u32s(
        "interrupt-map-mask",
        &vec![u32::MAX; 3 + child_interrupt_cells as usize],
    );
    builder.prop_u32s("interrupt-map", map);
    builder.end_node();
    builder.end_node();
    let bytes = builder.finish().leak();
    // SAFETY: The builder emits a complete DTB and its leaked allocation
    // remains readable throughout the test run.
    let fdt = unsafe { LinuxFdt::from_ptr(bytes.as_ptr()) }.unwrap();
    Box::leak(Box::new(fdt))
}

#[def_test]
fn pci_host_helpers_cover_ecam_ranges_and_legacy_irq_map() {
    let fdt = test_fdt();
    let host = host_info(fdt).expect("host info");
    assert_eq!(host.cam, PciHostCam::Ecam);
    assert_eq!(host.source, PciHostSource::DeviceTree);
    assert_eq!(host.config.base, 0x3000_0000);
    assert_eq!(host.config.size, 0x0100_0000);
    assert_eq!(host.bus.start, 0);
    assert_eq!(host.bus.end, 0xff);
    let expected_host = FwNodeId::new(
        fdt.find_compatible("pci-host-ecam-generic")
            .expect("pci host node")
            .offset(),
    );
    assert_eq!(host.host_id, Some(expected_host));

    assert_eq!(
        non_prefetchable_mem_range(fdt),
        Some(PciWindow {
            cpu_base: 0x9000_0000,
            size: 0x0800_0000,
            prefetchable: false,
        })
    );

    let spec = legacy_interrupt(fdt, 0, 1, 0, 1).expect("legacy INTx binding");
    assert_eq!(spec.cells(), &[0, 9, 4]);
    assert_eq!(
        spec.controller,
        FwNodeId::new(fdt.find_compatible("arm,gic-400").unwrap().offset())
    );
}

#[def_test]
fn pci_interrupt_map_accepts_gic_parent_address_cells_and_skips_other_routes() {
    let fdt = pci_interrupt_test_fdt(
        2,
        1,
        &[
            0, 0, 0, 1, 1, 0, 0, 0, 3, 4, 0x800, 0, 0, 2, 1, 0, 0, 0, 5, 4,
        ],
    );
    let spec = legacy_interrupt(fdt, 0, 1, 0, 2).expect("legacy INTx binding");
    assert_eq!(spec.cells(), &[0, 5, 4]);
    assert_eq!(
        spec.controller,
        FwNodeId::new(fdt.find_compatible("arm,gic-v3").unwrap().offset())
    );
    assert_eq!(legacy_interrupt(fdt, 0, 1, 0, 1), None);
}

#[def_test]
fn pci_interrupt_map_rejects_unsupported_child_interrupt_cells() {
    for child_interrupt_cells in [0, 2, 14] {
        let fdt = pci_interrupt_test_fdt(0, child_interrupt_cells, &[]);
        assert_eq!(legacy_interrupt(fdt, 0, 0, 0, 1), None);
    }
}

#[def_test]
fn pci_interrupt_map_checks_parent_capacity_boundary() {
    let mut map = vec![0, 0, 0, 1, 1];
    map.extend_from_slice(&[0; 13]);
    map.extend_from_slice(&[0, 3, 4]);
    let fdt = pci_interrupt_test_fdt(13, 1, &map);
    let spec = legacy_interrupt(fdt, 0, 0, 0, 1).expect("capacity-bound route");
    assert_eq!(spec.cells(), &[0, 3, 4]);

    let mut oversized = vec![0, 0, 0, 1, 1];
    oversized.extend_from_slice(&[0; 14]);
    oversized.extend_from_slice(&[0, 3, 4]);
    let fdt = pci_interrupt_test_fdt(14, 1, &oversized);
    assert_eq!(legacy_interrupt(fdt, 0, 0, 0, 1), None);
}
