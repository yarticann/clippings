use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::time::{Duration, Instant};

/// A timestamped, owned frame payload handed from capture to an encoder worker.
/// The payload must own or retain its GPU resource; it must not borrow a DXGI
/// acquired frame whose lifetime ends when the capture callback returns.
#[derive(Debug)]
pub struct FrameEnvelope<T> {
    pub qpc_pts_us: u64,
    pub payload: T,
}

/// A non-blocking, capacity-one mailbox for live capture frames.
/// Publishing replaces an older pending frame so an encoder never accumulates
/// latency behind a FIFO. close() wakes a sleeping consumer during shutdown.
pub struct LatestFrameHandoff<T> {
    slot: Mutex<Option<FrameEnvelope<T>>>,
    ready: Condvar,
    closed: AtomicBool,
    replaced: AtomicU64,
    contended: AtomicU64,
}

impl<T> LatestFrameHandoff<T> {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            replaced: AtomicU64::new(0),
            contended: AtomicU64::new(0),
        }
    }

    /// Never waits for the consumer. If the slot is briefly locked, this frame
    /// is discarded; otherwise it replaces any stale pending frame.
    pub fn publish(&self, frame: FrameEnvelope<T>) -> Result<(), FrameEnvelope<T>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(frame);
        }
        match self.slot.try_lock() {
            Ok(mut slot) => {
                if self.closed.load(Ordering::Acquire) {
                    return Err(frame);
                }
                if slot.replace(frame).is_some() {
                    self.replaced.fetch_add(1, Ordering::Relaxed);
                }
                self.ready.notify_one();
                Ok(())
            }
            Err(TryLockError::WouldBlock) | Err(TryLockError::Poisoned(_)) => {
                self.contended.fetch_add(1, Ordering::Relaxed);
                Err(frame)
            }
        }
    }

    /// Signals shutdown and wakes a consumer blocked in take_timeout().
    /// A pending frame remains available and may be drained before exit.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.ready.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Takes the newest pending frame and releases the mailbox lock before
    /// the caller performs any GPU or encoder work.
    pub fn try_take(&self) -> Option<FrameEnvelope<T>> {
        self.slot.try_lock().ok()?.take()
    }

    /// Sleeps until a frame arrives, shutdown is signalled, or timeout expires.
    /// Returns a pending frame even if close() was called after publication.
    pub fn take_timeout(&self, timeout: Duration) -> Option<FrameEnvelope<T>> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.slot.lock().ok()?;
        loop {
            if let Some(frame) = slot.take() {
                return Some(frame);
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (next, result) = self.ready.wait_timeout(slot, remaining).ok()?;
            slot = next;
            if result.timed_out() && slot.is_none() {
                return None;
            }
        }
    }

    pub fn replaced_count(&self) -> u64 {
        self.replaced.load(Ordering::Relaxed)
    }

    pub fn contended_count(&self) -> u64 {
        self.contended.load(Ordering::Relaxed)
    }
}

impl<T> Default for LatestFrameHandoff<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Fixed-size pool of independently owned frame resources. The producer may
/// reuse a resource only when the pool is its sole owner; an encoder-held Arc
/// therefore prevents reuse while a frame is in flight.
pub struct OwnedFramePool<T> {
    slots: Vec<Arc<T>>,
    next: AtomicUsize,
}

impl<T> OwnedFramePool<T> {
    pub fn new(resources: impl IntoIterator<Item = T>) -> Self {
        Self {
            slots: resources.into_iter().map(Arc::new).collect(),
            next: AtomicUsize::new(0),
        }
    }

    /// Returns a lease to a free resource without waiting or allocating.
    /// Starting at a rotating index avoids permanently favoring slot zero.
    pub fn try_acquire(&self) -> Option<Arc<T>> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed) % len;
        (0..len)
            .map(|offset| &self.slots[(start + offset) % len])
            .find(|resource| Arc::strong_count(resource) == 1)
            .cloned()
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }
}

pub struct FrameHandoffProducer<T> {
    sender: SyncSender<FrameEnvelope<T>>,
    dropped_full: Arc<AtomicU64>,
}

pub struct FrameHandoffConsumer<T> {
    receiver: Receiver<FrameEnvelope<T>>,
    dropped_full: Arc<AtomicU64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameHandoffSendError {
    Full,
    Disconnected,
}

impl<T> FrameHandoffProducer<T> {
    pub fn try_send(&self, frame: FrameEnvelope<T>) -> Result<(), FrameHandoffSendError> {
        match self.sender.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_frame)) => {
                self.dropped_full.fetch_add(1, Ordering::Relaxed);
                Err(FrameHandoffSendError::Full)
            }
            Err(TrySendError::Disconnected(_frame)) => Err(FrameHandoffSendError::Disconnected),
        }
    }

    pub fn dropped_full(&self) -> u64 {
        self.dropped_full.load(Ordering::Relaxed)
    }
}

impl<T> FrameHandoffConsumer<T> {
    pub fn try_recv(&self) -> Result<FrameEnvelope<T>, TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn dropped_full(&self) -> u64 {
        self.dropped_full.load(Ordering::Relaxed)
    }
}

pub fn bounded_frame_handoff<T>(
    capacity: usize,
) -> Result<(FrameHandoffProducer<T>, FrameHandoffConsumer<T>), &'static str> {
    if capacity == 0 {
        return Err("frame handoff capacity must be nonzero");
    }
    let (sender, receiver) = sync_channel(capacity);
    let dropped_full = Arc::new(AtomicU64::new(0));
    Ok((
        FrameHandoffProducer {
            sender,
            dropped_full: Arc::clone(&dropped_full),
        },
        FrameHandoffConsumer {
            receiver,
            dropped_full,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_is_bounded_and_drops_newest_without_blocking() {
        let (producer, consumer) = bounded_frame_handoff(2).unwrap();
        producer
            .try_send(FrameEnvelope {
                qpc_pts_us: 10,
                payload: "a",
            })
            .unwrap();
        producer
            .try_send(FrameEnvelope {
                qpc_pts_us: 20,
                payload: "b",
            })
            .unwrap();
        assert_eq!(
            producer.try_send(FrameEnvelope {
                qpc_pts_us: 30,
                payload: "c"
            }),
            Err(FrameHandoffSendError::Full)
        );
        assert_eq!(producer.dropped_full(), 1);
        assert_eq!(consumer.dropped_full(), 1);
        assert_eq!(consumer.try_recv().unwrap().qpc_pts_us, 10);
        assert_eq!(consumer.try_recv().unwrap().qpc_pts_us, 20);
        assert!(consumer.try_recv().is_err());
    }

    #[test]
    fn latest_handoff_replaces_stale_pending_frames() {
        let handoff = LatestFrameHandoff::new();
        handoff
            .publish(FrameEnvelope {
                qpc_pts_us: 10,
                payload: "old",
            })
            .unwrap();
        handoff
            .publish(FrameEnvelope {
                qpc_pts_us: 20,
                payload: "new",
            })
            .unwrap();
        let newest = handoff.try_take().unwrap();
        assert_eq!(newest.qpc_pts_us, 20);
        assert_eq!(newest.payload, "new");
        assert_eq!(handoff.replaced_count(), 1);
        assert!(handoff.try_take().is_none());
    }

    #[test]
    fn close_wakes_waiter_and_rejects_new_frames() {
        let handoff = Arc::new(LatestFrameHandoff::<u8>::new());
        let waiter = Arc::clone(&handoff);
        let thread = std::thread::spawn(move || waiter.take_timeout(Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(10));
        handoff.close();
        assert!(thread.join().unwrap().is_none());
        assert!(handoff.is_closed());
        assert!(
            handoff
                .publish(FrameEnvelope {
                    qpc_pts_us: 1,
                    payload: 7
                })
                .is_err()
        );
    }

    #[test]
    fn close_still_allows_pending_frame_to_be_drained() {
        let handoff = LatestFrameHandoff::new();
        handoff
            .publish(FrameEnvelope {
                qpc_pts_us: 42,
                payload: "last",
            })
            .unwrap();
        handoff.close();
        assert_eq!(
            handoff.take_timeout(Duration::ZERO).unwrap().payload,
            "last"
        );
        assert!(handoff.take_timeout(Duration::ZERO).is_none());
    }

    #[test]
    fn owned_pool_never_reuses_a_leased_resource() {
        let pool = OwnedFramePool::new([11u8, 22u8]);
        let first = pool.try_acquire().unwrap();
        let second = pool.try_acquire().unwrap();
        assert_ne!(*first, *second);
        assert!(pool.try_acquire().is_none());
        drop(first);
        let reused = pool.try_acquire().unwrap();
        assert!([11, 22].contains(&*reused));
        assert_eq!(pool.capacity(), 2);
    }

    #[test]
    fn owned_pool_rotates_when_resources_are_free() {
        let pool = OwnedFramePool::new([11u8, 22u8, 33u8]);
        let a = pool.try_acquire().unwrap();
        let b = pool.try_acquire().unwrap();
        let c = pool.try_acquire().unwrap();
        assert_ne!(*a, *b);
        assert_ne!(*b, *c);
        assert_ne!(*a, *c);
    }

    #[test]
    fn empty_owned_pool_returns_none() {
        let pool = OwnedFramePool::<u8>::new([]);
        assert!(pool.try_acquire().is_none());
    }

    #[test]
    fn handoff_rejects_zero_capacity() {
        assert!(bounded_frame_handoff::<u8>(0).is_err());
    }

    #[test]
    fn disconnected_consumer_is_reported() {
        let (producer, consumer) = bounded_frame_handoff(1).unwrap();
        drop(consumer);
        assert_eq!(
            producer.try_send(FrameEnvelope {
                qpc_pts_us: 1,
                payload: 7
            }),
            Err(FrameHandoffSendError::Disconnected)
        );
        assert_eq!(producer.dropped_full(), 0);
    }
}
