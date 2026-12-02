# pci-base — Security And Reliability

`pci-base` is a pure data/vocabulary crate. It contains no `unsafe`, no FFI,
no assembly, no MMIO/config access, no allocator and no global mutable state.
All fixed-capacity collections reject overflow explicitly; the host registry
returns `Full` or `DuplicateHost` instead of growing or replacing entries.

## INTx callback boundary

`PciHostBridge.swizzle_irq` is an optional, capture-free function pointer
provided by the integrating PCI host owner. The base crate does not install,
replace or unregister it. A hook must be read-only and non-blocking, must not
allocate or sleep, and must return either a fully resolved `PciIntxRoute` or
`None`. `None` is a fail-closed answer: callers must not substitute a stale
platform range or another decoder.

Firmware fillers publish `None`. An ACPI host leaves it `None` because INTx is
resolved through `_PRT` as `PciIntxRouteKind::Gsi`. A device-tree host that
requires a controller-local route must receive a hook from the integration
layer; without one, the route lookup fails closed.

The hook is trusted integration code, not an arbitrary userspace callback. Its
only inputs are the immutable host facts and one `PciIntxKey`; it has no
kernel-memory mapping authority of its own.
