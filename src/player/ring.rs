//! Lock-free single-producer / single-consumer ring buffer of `f32`.
//!
//! The audio callback must never block: taking a `Mutex` there means the decode
//! thread can stall the sound card (a glitch, or a dropout) just by holding the
//! lock while pushing. One producer (the decode thread) and one consumer (the
//! cpal callback) is exactly the SPSC case, so plain atomics on the two indices
//! are enough.
//!
//! The samples themselves are stored as `AtomicU32` (the bit pattern of the
//! `f32`) because the buffer drops old data when full: the producer may
//! overwrite a slot the consumer is reading at that moment, and only an atomic
//! store keeps that race well-defined.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub struct Ring {
    data: Box<[AtomicU32]>,
    /// Monotonic write position.
    head: AtomicU64,
    /// Monotonic read position.
    tail: AtomicU64,
    /// Physical power-of-two storage length, used for masking.
    capacity: u64,
    /// Maximum number of readable samples, rounded down to a whole frame.
    max_len: u64,
    /// Number of interleaved samples per frame.
    alignment: u64,
}

impl Ring {
    #[cfg(test)]
    pub fn new(capacity: usize) -> Self {
        Self::new_aligned(capacity, 1)
    }

    pub(crate) fn new_aligned(capacity: usize, alignment: usize) -> Self {
        // Round up to a power of two so index wrapping is a mask, not a modulo.
        let cap = capacity.next_power_of_two().max(1024) as u64;
        let alignment = alignment.max(1) as u64;
        let max_len = cap - cap % alignment;
        let data = (0..cap)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            data,
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            capacity: cap,
            max_len,
            alignment,
        }
    }

    #[inline]
    fn mask(&self, i: u64) -> usize {
        (i & (self.capacity - 1)) as usize
    }

    /// Samples currently readable by the consumer.
    #[inline]
    pub fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        head.saturating_sub(tail) as usize
    }

    /// Producer side: append `samples`, dropping the oldest data when the
    /// buffer is full so a fast decoder cannot make playback drift backwards.
    pub fn push(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        // A block larger than the whole buffer can never fit; keep its tail so
        // the write below can never overrun the region reserved for it.
        let samples = &samples[..samples.len() - samples.len() % self.alignment as usize];
        if samples.is_empty() {
            return;
        }
        let samples = if samples.len() as u64 > self.max_len {
            &samples[samples.len() - self.max_len as usize..]
        } else {
            samples
        };
        let mut head = self.head.load(Ordering::Relaxed);
        let incoming = samples.len() as u64;

        // Make room by discarding from the front. The consumer may be moving
        // `tail` concurrently, so re-read it and retry until the discard
        // succeeds or the buffer already has space.
        loop {
            let tail = self.tail.load(Ordering::Acquire);
            let used = head.saturating_sub(tail);
            if used + incoming <= self.max_len {
                break;
            }
            let need = used + incoming - self.max_len;
            if self
                .tail
                .compare_exchange(tail, tail + need, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }

        for &s in samples {
            let idx = self.mask(head);
            self.data[idx].store(s.to_bits(), Ordering::Relaxed);
            head += 1;
        }
        // Publish everything written in one release store.
        self.head.store(head, Ordering::Release);
    }

    /// Consumer side: pull at most `out.len()` samples, zero-filling the rest
    /// so an underrun is silence instead of stale audio.
    ///
    /// `tail` has more than one possible writer (the producer discards the
    /// oldest samples when it is full, and `clear` runs on a third thread), so
    /// the consumer publishes its absolute consumed endpoint with a monotonic
    /// update, preserving any farther discard without skipping unread data.
    pub fn pop_into(&self, out: &mut [f32]) -> usize {
        self.pop_into_before_publish(out, || {})
    }

    #[inline]
    fn pop_into_before_publish(&self, out: &mut [f32], before_publish: impl FnOnce()) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        let available = (head.saturating_sub(tail) as usize).min(out.len());
        let available = available - available % self.alignment as usize;

        for (i, slot) in out.iter_mut().take(available).enumerate() {
            let idx = self.mask(tail + i as u64);
            *slot = f32::from_bits(self.data[idx].load(Ordering::Relaxed));
        }
        for slot in out.iter_mut().skip(available) {
            *slot = 0.0;
        }

        // The no-op production hook lets tests force races at publication.
        before_publish();
        self.tail
            .fetch_max(tail + available as u64, Ordering::AcqRel);
        available
    }

    /// Drop everything buffered (used on seek / open). Safe to call from
    /// another thread: it only ever moves `tail` forward, to the current head.
    pub fn clear(&self) {
        let head = self.head.load(Ordering::Acquire);
        self.tail.fetch_max(head, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_preserves_order_and_zero_fills_underrun() {
        let ring = Ring::new(1024);
        ring.push(&[]);
        ring.push(&[1.0, 2.0, 3.0]);

        assert_eq!(ring.pop_into(&mut []), 0);
        assert_eq!(ring.len(), 3);

        let mut first = [0.0; 2];
        assert_eq!(ring.pop_into(&mut first), 2);
        assert_eq!(first, [1.0, 2.0]);
        assert_eq!(ring.len(), 1);

        let mut rest = [9.0; 3];
        assert_eq!(ring.pop_into(&mut rest), 1);
        assert_eq!(rest, [3.0, 0.0, 0.0]);
        assert_eq!(ring.pop_into(&mut rest), 0);
        assert_eq!(rest, [0.0; 3]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn samples_remain_ordered_across_storage_wraparound() {
        let ring = Ring::new(1024);
        let first: Vec<_> = (0..768).map(|i| i as f32).collect();
        ring.push(&first);
        let mut consumed = vec![0.0; 512];
        assert_eq!(ring.pop_into(&mut consumed), 512);
        assert_eq!(consumed, first[..512]);

        let next: Vec<_> = (768..1536).map(|i| i as f32).collect();
        ring.push(&next);
        assert_eq!(ring.len(), 1024);

        let mut out = vec![9.0; 1028];
        assert_eq!(ring.pop_into(&mut out), 1024);
        let expected: Vec<_> = (512..1536).map(|i| i as f32).collect();
        assert_eq!(out[..1024], expected);
        assert_eq!(out[1024..], [0.0; 4]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn oversized_push_retains_latest_capacity_samples() {
        let ring = Ring::new(1024);
        let samples: Vec<_> = (0..1041).map(|i| i as f32).collect();
        ring.push(&samples);
        assert_eq!(ring.len(), 1024);

        let mut out = vec![0.0; 1024];
        assert_eq!(ring.pop_into(&mut out), 1024);
        assert_eq!(out, samples[17..]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn aligned_ring_keeps_channel_frames_intact_when_discarding() {
        let ring = Ring::new_aligned(1024, 6);
        let samples: Vec<_> = (0..1038).map(|i| i as f32).collect();
        ring.push(&samples);
        assert_eq!(ring.len() % 6, 0);
        let mut out = vec![0.0; ring.len()];
        assert_eq!(ring.pop_into(&mut out), 1020);
        assert_eq!(out, samples[18..1038]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn pop_publishes_absolute_endpoint_after_concurrent_discard() {
        // Cover discards before, at, and beyond the endpoint already copied.
        for discarded in [256, 512, 768] {
            let ring = Ring::new(1024);
            let initial: Vec<_> = (0..1024).map(|i| i as f32).collect();
            ring.push(&initial);

            let mut out = vec![0.0; 512];
            let pushed: Vec<_> = (1024..1024 + discarded).map(|i| i as f32).collect();
            assert_eq!(
                ring.pop_into_before_publish(&mut out, || ring.push(&pushed)),
                512
            );
            assert_eq!(out, initial[..512]);

            let endpoint = discarded.max(512);
            assert_eq!(ring.tail.load(Ordering::Acquire), endpoint as u64);
            let expected: Vec<_> = (endpoint..1024 + discarded).map(|i| i as f32).collect();
            assert_eq!(ring.len(), expected.len());
            let mut remaining = vec![0.0; expected.len()];
            assert_eq!(ring.pop_into(&mut remaining), expected.len());
            assert_eq!(remaining, expected);
            assert_eq!(ring.len(), 0);
        }
    }

    #[test]
    fn pop_does_not_rewind_concurrent_clear() {
        let ring = Ring::new(1024);
        ring.push(&[1.0, 2.0, 3.0, 4.0]);

        let mut out = [0.0; 2];
        assert_eq!(ring.pop_into_before_publish(&mut out, || ring.clear()), 2);
        assert_eq!(out, [1.0, 2.0]);
        assert_eq!(ring.tail.load(Ordering::Acquire), 4);
        assert_eq!(ring.len(), 0);
        assert_eq!(ring.pop_into(&mut out), 0);
        assert_eq!(out, [0.0; 2]);
    }

    #[test]
    fn pop_preserves_samples_pushed_after_concurrent_clear() {
        let ring = Ring::new(1024);
        ring.push(&[1.0, 2.0, 3.0, 4.0]);

        let mut out = [0.0; 2];
        assert_eq!(
            ring.pop_into_before_publish(&mut out, || {
                ring.clear();
                ring.push(&[5.0, 6.0]);
            }),
            2
        );
        assert_eq!(out, [1.0, 2.0]);
        assert_eq!(ring.tail.load(Ordering::Acquire), 4);
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.pop_into(&mut out), 2);
        assert_eq!(out, [5.0, 6.0]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn clear_discards_all_buffered_samples_and_allows_reuse() {
        let ring = Ring::new(1024);
        ring.push(&[1.0; 1024]);
        ring.clear();
        ring.clear();
        assert_eq!(ring.tail.load(Ordering::Acquire), 1024);
        assert_eq!(ring.len(), 0);

        let mut out = [9.0; 3];
        assert_eq!(ring.pop_into(&mut out), 0);
        assert_eq!(out, [0.0; 3]);

        ring.push(&[2.0, 3.0]);
        assert_eq!(ring.pop_into(&mut out), 2);
        assert_eq!(out, [2.0, 3.0, 0.0]);
        assert_eq!(ring.len(), 0);
    }
}
