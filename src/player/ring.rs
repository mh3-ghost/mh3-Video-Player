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
    capacity: u64,
}

impl Ring {
    pub fn new(capacity: usize) -> Self {
        // Round up to a power of two so index wrapping is a mask, not a modulo.
        let cap = capacity.next_power_of_two().max(1024) as u64;
        let data = (0..cap)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            data,
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            capacity: cap,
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

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Producer side: append `samples`, dropping the oldest data when the
    /// buffer is full so a fast decoder cannot make playback drift backwards.
    pub fn push(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let mut head = self.head.load(Ordering::Relaxed);
        let incoming = samples.len() as u64;

        // Make room by discarding from the front. The consumer may be moving
        // `tail` concurrently, so re-read it and retry until the discard
        // succeeds or the buffer already has space.
        loop {
            let tail = self.tail.load(Ordering::Acquire);
            let used = head.saturating_sub(tail);
            if used + incoming <= self.capacity {
                break;
            }
            let need = used + incoming - self.capacity;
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
    pub fn pop_into(&self, out: &mut [f32]) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let mut tail = self.tail.load(Ordering::Relaxed);
        let available = (head.saturating_sub(tail) as usize).min(out.len());

        for (i, slot) in out.iter_mut().take(available).enumerate() {
            let idx = self.mask(tail + i as u64);
            *slot = f32::from_bits(self.data[idx].load(Ordering::Relaxed));
        }
        for slot in out.iter_mut().skip(available) {
            *slot = 0.0;
        }

        tail += available as u64;
        self.tail.store(tail, Ordering::Release);
        available
    }

    /// Drop everything buffered (used on seek / open).
    pub fn clear(&self) {
        let head = self.head.load(Ordering::Acquire);
        self.tail.store(head, Ordering::Release);
    }
}