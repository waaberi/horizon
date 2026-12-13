//! The game's existing mixer on a dedicated WASI thread. Waiting for room
//! in the AudioWorklet queue must never stall rendering or hold the mixer.
use super::{Mixer, Result, mix};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{Builder, JoinHandle};

type Write = fn(&[f32], &AtomicBool) -> bool;
static OUTPUT: OnceLock<(u32, Write)> = OnceLock::new();

/// The browser executable provides the output rate and a bounded stereo queue.
pub fn set_browser_output(rate: u32, write: Write) {
    OUTPUT
        .set((rate, write))
        .expect("one browser output per game");
}

pub(super) struct Stream {
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    pub(super) fn open(mixer: Arc<Mutex<Mixer>>) -> Result<Self> {
        let &(rate, write) = OUTPUT.get().ok_or("missing browser audio backend")?;
        if rate == 0 {
            return Err("browser audio output unavailable".into());
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = Builder::new().name("Horizon mixer".into()).spawn(move || {
            let mut stereo = [0.0; 512 * 2];
            while !stop.load(Ordering::Relaxed) {
                {
                    let Ok(mut mixer) = mixer.lock() else { break };
                    mix(&mut mixer, &mut stereo, 2, rate);
                }
                if !write(&stereo, &stop) {
                    break;
                }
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
