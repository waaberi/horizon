//! Incremental decoding on the browser's mixer thread, between writes to the audio queue.
use super::{
    Channel, ChannelId, DecodeLimits, Mixer, PcmSamples, ResourceSource, State, StreamPcm,
    StreamState, Vorbis,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// Two PCM windows for a non-looping stream. The first arrives on the
/// decoder worker. The browser mixer fills the next between writes, without
/// holding its lock or doing file I/O.
pub(super) struct Track {
    reader: Vorbis,
    pcm: StreamPcm,
    target: usize,
}

impl Track {
    pub(super) fn open(
        source: &ResourceSource,
        path: &str,
        mut pcm: StreamPcm,
        cancelled: impl Fn() -> bool,
    ) -> Option<(PcmSamples, StreamState)> {
        let mut reader = Vorbis::open(source, path, DecodeLimits::STREAM, &cancelled)?;
        let rate = reader.pcm.rate;
        let channels = reader.pcm.source_channels.min(2);
        // A quarter second ahead, plus a final whole Vorbis block. Bound the
        // allocation even if a pack advertises an impossible sample rate.
        let target = (rate as usize).div_ceil(4).clamp(2048, 65536) * channels;
        let window = target + 8192 * channels;
        pcm.grow(2 * window, 2 * window, &cancelled)?;
        pcm.record_len(2 * window);
        reader.pcm.samples.try_reserve_exact(window).ok()?;
        let mut spare = Vec::new();
        spare.try_reserve_exact(window).ok()?;
        let mut track = Box::new(Self {
            reader,
            pcm,
            target,
        });
        let more = track.fill(usize::MAX, &cancelled)?;
        if track.reader.pcm.samples.is_empty() {
            return None;
        }
        let front = std::mem::replace(&mut track.reader.pcm.samples, spare);
        Some(((Arc::new(front), rate, channels as u16), track.state(more)))
    }

    fn fill(&mut self, packets: usize, cancelled: &impl Fn() -> bool) -> Option<bool> {
        for _ in 0..packets {
            if self.reader.pcm.samples.len() >= self.target {
                break;
            }
            if !self.reader.read_packet(None, cancelled)? {
                return Some(false);
            }
        }
        Some(true)
    }

    fn state(self: Box<Self>, more: bool) -> StreamState {
        if more {
            StreamState::Streaming(self)
        } else {
            let mut pcm = self.pcm;
            pcm.trim(pcm.capacity / 2);
            StreamState::Loaded { _pcm: pcm }
        }
    }

    fn take(channel: &mut Channel) -> Option<Box<Self>> {
        if channel.state != State::Playing {
            return None;
        }
        let StreamState::Streaming(track) = channel.stream.as_ref()? else {
            return None;
        };
        let (samples, _, channels) = channel.samples.as_ref()?;
        let used = (channel.position as usize).checked_mul(usize::from(*channels))?;
        // Refill in small bursts. Carry over the current frame so the
        // existing interpolator can continue at exactly the same phase.
        if used < track.target / 10 && samples.len() >= track.target {
            return None;
        }
        let tail = samples.get(used..)?;
        let StreamState::Streaming(mut track) = channel.stream.take()? else {
            unreachable!()
        };
        let pcm = &mut track.reader.pcm;
        pcm.samples.clear();
        pcm.samples.extend_from_slice(tail);
        pcm.limit -= used; // The duration and PCM limits apply to the whole track.
        Some(track)
    }
}

pub(super) fn refill(
    mixer: &Mutex<Mixer>,
    jobs: &mut Vec<(ChannelId, Box<Track>)>,
    stopped: &AtomicBool,
) {
    if let Ok(mut mixer) = mixer.lock() {
        jobs.extend(
            mixer
                .channels
                .iter_mut()
                .filter_map(|(&id, c)| Some((id, Track::take(c)?))),
        );
    }
    for (id, mut track) in jobs.drain(..) {
        // Do not let a run of corrupt or unrelated packets block other sounds.
        // An incomplete window gets another turn on the next output write.
        let more = track.fill(64, &|| stopped.load(Ordering::Relaxed));
        // A stop, a reload or a splitscreen player leaving can retire the
        // channel while decoding. Channel ids are never reused.
        if let Ok(mut mixer) = mixer.lock()
            && let Some(c) = mixer.channels.get_mut(&id)
            && matches!(c.state, State::Playing | State::Paused)
            && let Some((samples, _, _)) = &mut c.samples
        {
            if let Some(more) = more {
                std::mem::swap(Arc::make_mut(samples), &mut track.reader.pcm.samples);
                c.position = c.position.fract();
                c.stream = Some(track.state(more));
            } else {
                c.state = State::Stopped;
                c.samples = None;
            }
        }
    }
}
