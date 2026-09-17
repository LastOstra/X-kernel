// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Connected Unix stream channel state.
//!
//! Each endpoint owns the producer/consumer halves of its own ring buffers,
//! and the two endpoints of a connection share byte-marked control planes: the
//! plane a peer writes into and the plane the local endpoint reads from are
//! the same `Arc<StreamControlPlane>`, so the writer can enqueue ancillary
//! batches and the reader can deliver them at the right byte.

use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use kerrno::LinuxError;
use kpoll::{IoEvents, PollContext, PollRegisterError, PollSet};
use kspin::SpinNoPreempt;
use ringbuf::{
    HeapCons, HeapProd, HeapRb,
    traits::{Observer, Split},
};

use crate::AncillaryData;

pub(super) const STREAM_BUF_BYTES: usize = 64 * 1024;
pub(super) const STREAM_WRITABLE_MAX_OCCUPIED_BYTES: usize = STREAM_BUF_BYTES / 4;

pub(super) fn is_stream_writable(occupied_bytes: usize) -> bool {
    occupied_bytes <= STREAM_WRITABLE_MAX_OCCUPIED_BYTES
}

fn new_ring_pair() -> (HeapProd<u8>, HeapCons<u8>) {
    let rb = HeapRb::new(STREAM_BUF_BYTES);
    rb.split()
}

/// Ancillary data attached to one stream byte range.
///
/// A send that carries control messages marks a batch with `first_byte`: the
/// 1-based index of the first byte it writes in this direction's written-byte
/// stream. The receiver delivers the batch when the `recv` that consumes that
/// byte completes, and stops reading at the batch boundary so each `recvmsg`
/// consumes at most one batch. This mirrors Linux's `unix_stream_read_generic`
/// `scm_fp_dup` delivery point at the first byte of the send that carried the
/// control data.
///
/// Each [`AncillaryData`] is an `Arc` sharing the peer's open file
/// description, so a `MSG_PEEK` delivery only clones the handle references
/// (`scm_fp_dup`) without reopening the files.
struct CmsgBatch {
    first_byte: usize,
    ancillary: Vec<AncillaryData>,
}

/// State shared by the two endpoints of one stream direction.
///
/// Both byte totals and the batch list live under a single `SpinNoPreempt`
/// guard. `written_total` is updated only by the producer, `consumed_total`
/// only by the consumer, and the two totals are compared only through the
/// batch positions, so the single producer/consumer ownership of the ring is
/// preserved while the peer endpoints stay `Sync`.
pub(super) struct StreamControlPlane {
    state: SpinNoPreempt<BatchState>,
}

struct BatchState {
    /// Byte-marked batches in ascending `first_byte` order.
    batches: Vec<CmsgBatch>,
    /// Total bytes published by the producer in this direction.
    written_total: usize,
    /// Total bytes consumed by the reader in this direction.
    consumed_total: usize,
}

impl StreamControlPlane {
    pub(super) fn new() -> Self {
        Self {
            state: SpinNoPreempt::new(BatchState {
                batches: Vec::new(),
                written_total: 0,
                consumed_total: 0,
            }),
        }
    }

    /// Returns the total bytes published so far in this direction.
    pub(super) fn written_total(&self) -> usize {
        self.state.lock().written_total
    }

    /// Records a control batch that must be delivered when the byte at
    /// `first_byte` (1-based) is consumed.
    ///
    /// The producer registers the batch before publishing the bytes it is
    /// attached to, so a concurrently reading consumer that observes the
    /// published bytes always sees the boundary and cannot over-read.
    pub(super) fn enqueue_batch(&self, first_byte: usize, ancillary: Vec<AncillaryData>) {
        let mut state = self.state.lock();
        debug_assert!(
            state
                .batches
                .last()
                .is_none_or(|last| last.first_byte < first_byte),
            "batches must stay in ascending first_byte order"
        );
        state.batches.push(CmsgBatch {
            first_byte,
            ancillary,
        });
    }

    /// Removes the batch registered for `first_byte`, used to roll back a
    /// registration when the send publishes no byte for it.
    pub(super) fn remove_batch(&self, first_byte: usize) {
        let mut state = self.state.lock();
        if let Some(index) = state
            .batches
            .iter()
            .position(|batch| batch.first_byte == first_byte)
        {
            state.batches.remove(index);
        }
    }

    /// Records `count` newly published bytes.
    pub(super) fn note_written(&self, count: usize) {
        self.state.lock().written_total += count;
    }

    /// Returns the consumer's next-read window.
    ///
    /// The first element is the cumulative consumed byte count before the
    /// read. The second is the maximum number of occupied bytes the read may
    /// consume: it stops at, and includes, the first byte of the next pending
    /// batch so a `recvmsg` consumes at most one batch.
    pub(super) fn recv_window(&self, occupied: usize) -> (usize, usize) {
        let state = self.state.lock();
        let consumed_before = state.consumed_total;
        let read_limit = match state
            .batches
            .iter()
            .find(|batch| batch.first_byte > consumed_before)
        {
            Some(batch) => occupied.min(batch.first_byte - consumed_before),
            None => occupied,
        };
        (consumed_before, read_limit)
    }

    /// Records `count` newly consumed bytes.
    pub(super) fn note_consumed(&self, count: usize) {
        self.state.lock().consumed_total += count;
    }

    /// Delivers or discards the batch whose first byte lies at or before
    /// `consumed_after`.
    ///
    /// With `peek`, the control data is duplicated into `dst` (when provided)
    /// and the batch is kept for the later consuming `recv`. Otherwise the
    /// batch is retired: delivered into `dst` when provided, dropped when the
    /// caller consumed the first byte without a control buffer. Dropping
    /// prevents a later `recvmsg` from inheriting stale control data.
    pub(super) fn reach_batch(
        &self,
        consumed_after: usize,
        peek: bool,
        dst: Option<&mut Vec<AncillaryData>>,
    ) {
        let mut state = self.state.lock();
        let Some(index) = state
            .batches
            .iter()
            .position(|batch| batch.first_byte <= consumed_after)
        else {
            return;
        };
        if peek {
            if let Some(dst) = dst {
                dst.extend(state.batches[index].ancillary.iter().cloned());
            }
            return;
        }
        let batch = state.batches.remove(index);
        if let Some(dst) = dst {
            dst.extend(batch.ancillary);
        }
    }
}

#[derive(Default)]
pub(super) struct StreamPollSets {
    pub(super) readable: PollSet,
    pub(super) writable: PollSet,
    state: PollSet,
}

impl StreamPollSets {
    pub(super) fn register(
        &self,
        context: &mut PollContext<'_>,
        events: IoEvents,
    ) -> Result<(), PollRegisterError> {
        let has_read_events =
            events.intersects(IoEvents::IN | IoEvents::RDNORM | IoEvents::RDBAND | IoEvents::RDHUP);
        let has_write_events =
            events.intersects(IoEvents::OUT | IoEvents::WRNORM | IoEvents::WRBAND);
        if has_read_events {
            context.register(&self.readable)?;
        }
        if has_write_events {
            context.register(&self.writable)?;
        }
        if !has_read_events && !has_write_events && events.intersects(IoEvents::ERR | IoEvents::HUP)
        {
            context.register(&self.state)?;
        }
        Ok(())
    }

    pub(super) fn wake_state_change(&self) {
        self.readable.wake();
        self.writable.wake();
        self.state.wake();
    }
}

#[derive(Default)]
pub(super) struct StreamEndpoint {
    pub(super) polls: StreamPollSets,
    /// Orders data publication, shutdown, and EOF observation for this
    /// endpoint's transmit direction.
    pub(super) tx_order: SpinNoPreempt<()>,
    pub(super) rx_closed: AtomicBool,
    pub(super) tx_closed: AtomicBool,
    pub(super) socket_error: AtomicI32,
}

pub(super) fn new_duplex_channel(
    client_endpoint: Arc<StreamEndpoint>,
    server_endpoint: Arc<StreamEndpoint>,
    pid: u32,
) -> (Channel, Channel) {
    let (client_tx, server_rx) = new_ring_pair();
    let (server_tx, client_rx) = new_ring_pair();
    let client_to_server = Arc::new(StreamControlPlane::new());
    let server_to_client = Arc::new(StreamControlPlane::new());
    (
        Channel {
            tx: client_tx,
            rx: client_rx,
            tx_control: client_to_server.clone(),
            rx_control: server_to_client.clone(),
            endpoint: client_endpoint.clone(),
            peer_endpoint: server_endpoint.clone(),
            peer_pid: pid,
        },
        Channel {
            tx: server_tx,
            rx: server_rx,
            tx_control: server_to_client.clone(),
            rx_control: client_to_server.clone(),
            endpoint: server_endpoint,
            peer_endpoint: client_endpoint,
            peer_pid: pid,
        },
    )
}

pub(super) struct Channel {
    /// The ring half this endpoint writes into; the peer reads it.
    pub(super) tx: HeapProd<u8>,
    /// The ring half this endpoint reads from; the peer writes it.
    pub(super) rx: HeapCons<u8>,
    /// The control plane of the direction this endpoint writes into.
    pub(super) tx_control: Arc<StreamControlPlane>,
    /// The control plane of the direction this endpoint reads from.
    pub(super) rx_control: Arc<StreamControlPlane>,
    pub(super) endpoint: Arc<StreamEndpoint>,
    pub(super) peer_endpoint: Arc<StreamEndpoint>,
    pub(super) peer_pid: u32,
}

impl Channel {
    /// Returns the number of bytes currently buffered for the reader.
    pub(super) fn rx_occupied_len(&self) -> usize {
        self.rx.occupied_len()
    }

    /// Returns the number of bytes currently buffered for the writer.
    pub(super) fn tx_occupied_len(&self) -> usize {
        self.tx.occupied_len()
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let (is_rx_changed, has_unread_input) = {
            let _tx_order = self.peer_endpoint.tx_order.lock();
            (
                !self.endpoint.rx_closed.swap(true, Ordering::AcqRel),
                self.rx_occupied_len() > 0,
            )
        };
        let is_tx_changed = {
            let _tx_order = self.endpoint.tx_order.lock();
            !self.endpoint.tx_closed.swap(true, Ordering::AcqRel)
        };
        if has_unread_input {
            self.peer_endpoint
                .socket_error
                .store(LinuxError::ECONNRESET.into_raw(), Ordering::Release);
        }
        if is_rx_changed || is_tx_changed || has_unread_input {
            self.endpoint.polls.wake_state_change();
            self.peer_endpoint.polls.wake_state_change();
        }
    }
}
