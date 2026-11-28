#![cfg_attr(not(feature = "std"), no_std)]

use ringbuf::{
    traits::Split,
    HeapRb,
};

// Re-export the traits so the app doesn't need to depend on `ringbuf` directly
pub use ringbuf::traits::{Consumer, Producer};

pub const RING_CAPACITY: usize = 2048;

/// Creates the lock-free ring buffer and splits it.
pub fn create_audio_ring() -> (ringbuf::HeapProd<f32>, ringbuf::HeapCons<f32>) {
    let rb = HeapRb::<f32>::new(RING_CAPACITY);
    rb.split()
}