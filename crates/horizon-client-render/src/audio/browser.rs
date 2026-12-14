//! The game's existing mixer on a dedicated WASI thread. Waiting for room
//! in the AudioWorklet queue must never stall rendering or hold the mixer.
use super::{Mixer, Result, mix, streaming};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::thread::{Builder, JoinHandle};

type Write = fn(&[f32], &AtomicBool) -> bool;
// Every listener shares one worklet. A zero rate means it is unavailable.
static OUTPUT: OnceLock<(AtomicU32, Write)> = OnceLock::new();

/// The browser executable provides the output rate and a bounded stereo queue.
pub fn set_browser_output(rate: u32, write: Write) {
    OUTPUT
        .set((AtomicU32::new(rate), write))
        .expect("one browser output per game");
}

pub(super) struct Stream {
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    pub(super) fn open(mixer: Arc<Mutex<Mixer>>) -> Result<Self> {
        let (output_rate, write) = OUTPUT.get().ok_or("missing browser audio backend")?;
        let rate = output_rate.load(Ordering::Relaxed);
        if rate == 0 {
            return Err("browser audio output unavailable".into());
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = Builder::new().name("Horizon mixer".into()).spawn(move || {
            let mut stereo = [0.0; 512 * 2];
            let mut jobs = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                {
                    let Ok(mut mixer) = mixer.lock() else { break };
                    mix(&mut mixer, &mut stereo, 2, rate);
                }
                if !write(&stereo, &stop) {
                    break;
                }
                streaming::refill(&mixer, &mut jobs, &stop);
            }
            // A suspended context waits in write. Retiring a stream keeps the
            // worklet available, but a failed output cannot be opened again.
            if !stop.load(Ordering::Relaxed) {
                output_rate.store(0, Ordering::Relaxed);
            }
        })?;
        log::info!("Horizon: audio output AudioWorklet ({rate} Hz, 2 channels, f32)");
        Ok(Self {
            stopped,
            thread: Some(thread),
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl super::Audio {
    pub(super) fn poll_browser_output(&mut self) {
        if self.backend.live
            && OUTPUT
                .get()
                .is_some_and(|(rate, _)| rate.load(Ordering::Relaxed) == 0)
        {
            self._stream = None;
            self.stop_all();
            self.backend.decoder = None;
            self.backend.live = false;
            self.engine.loaded = false;
        }
    }
}
