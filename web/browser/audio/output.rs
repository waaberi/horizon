//! Worker-side, synchronous output of interleaved stereo samples.
use std::sync::atomic::{AtomicBool, Ordering};

#[link(wasm_import_module = "horizon_audio")]
unsafe extern "C" {
    fn audio_rate() -> u32;
    fn audio_write(ptr: *const f32, count: usize) -> i32;
}

pub fn sample_rate() -> u32 {
    // SAFETY: This import takes no pointers and returns the AudioContext's rate.
    unsafe { audio_rate() }
}

pub fn write(samples: &[f32], stop: &AtomicBool) -> bool {
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: The import copies at most this slice into the audio worklet's
        // buffer before returning. It never holds a pointer across calls.
        match unsafe { audio_write(samples.as_ptr(), samples.len()) } {
            1 => return true,
            0 => continue, // Context suspended or buffer full. Check for shutdown.
            _ => return false,
        }
    }
    false
}
