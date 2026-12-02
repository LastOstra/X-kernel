// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use driver_os_api::{IrqHandler, IrqHandlerToken, IrqOp, IrqResource, ResError};
use unittest::{assert, assert_eq, def_test};
use virtio_drivers::StaticHal;

use super::*;
use crate::mock_virtio::{MockHal, MockTransport};
use crate::ops_shell::OpsShell;

const VIRTIO_BLK_F_RO: u64 = 1 << 5;

type BlkOps = OpsShell<MockTransport, MockHal, StaticHal<MockHal>, 16>;

/// Polled-mode constructions never register an interrupt; the provider is
/// still a required shell input.
struct NoopIrq;
// SAFETY: stateless provider; nothing is retained or shared.
unsafe impl Send for NoopIrq {}
// SAFETY: stateless provider; no interior state to race on.
unsafe impl Sync for NoopIrq {}
impl IrqOp for NoopIrq {
    fn request_irq(
        &self,
        _irq: IrqResource,
        _handler: Arc<dyn IrqHandler>,
    ) -> Result<IrqHandlerToken, ResError> {
        Err(ResError::Unsupported)
    }
    fn release_irq(&self, _irq: IrqResource, _token: IrqHandlerToken) {}
    fn set_irq_enabled(&self, _irq: IrqResource, _enabled: bool) {}
}
static NOOP_IRQ: NoopIrq = NoopIrq;

fn polled_ops(transport: MockTransport) -> BlkOps {
    BlkOps::new(transport, None, StaticHal::default(), &NOOP_IRQ)
}

#[def_test]
fn test_virtio_blk_init_failure_handling() {
    let transport = MockTransport::new();
    let dev = VirtIoBlkDev::try_new(polled_ops(transport));

    if let Ok(d) = dev {
        assert!(d.name().starts_with("vd"));
        assert!(d.name().len() >= 3);
        assert_eq!(d.device_kind(), DeviceKind::Block);
        assert_eq!(d.block_size(), 512);
    } else {
        assert!(dev.is_err());
    }

    let mut transport = MockTransport::new();
    transport.features = 1 << 1; // SIZE_MAX.
    transport.config_space.lock()[8..12]
        .copy_from_slice(&((SECTOR_SIZE - 1) as u32).to_le_bytes());
    assert!(matches!(
        VirtIoBlkDev::try_new(polled_ops(transport)),
        Err(DriverError::Unsupported)
    ));
}

#[def_test]
fn test_vd_name_base26() {
    assert_eq!(vd_name(0), "a");
    assert_eq!(vd_name(1), "b");
    assert_eq!(vd_name(25), "z");
    assert_eq!(vd_name(26), "aa");
    assert_eq!(vd_name(27), "ab");
    assert_eq!(vd_name(51), "az");
    assert_eq!(vd_name(52), "ba");
    assert_eq!(vd_name(701), "zz");
}

#[def_test]
fn test_virtio_blk_concurrency_traits() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<VirtIoBlkDev<BlkOps>>();
}

#[def_test]
fn test_read_only_feature_is_reported_and_rejects_writes() {
    let mut transport = MockTransport::new();
    transport.features = VIRTIO_BLK_F_RO;
    let dev = VirtIoBlkDev::try_new(polled_ops(transport))
        .expect("initialize read-only virtio block device");

    assert!(dev.is_inherently_read_only());
    assert_eq!(
        block::Gendisk::alloc_mq(
            alloc::string::String::from("ro-test"),
            0,
            0,
            1,
            Arc::new(dev)
        )
        .unwrap()
        .part0()
        .write_block(0, &[0; SECTOR_SIZE])
        .unwrap_err(),
        DriverError::ReadOnly
    );
}
