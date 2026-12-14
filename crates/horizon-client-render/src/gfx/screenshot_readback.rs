//! Background screenshots return mutable pixels to the owning thread after mapping.
use super::screenshot::{HdrScreenshot, PendingScreenshot};
use super::{Result, ScreenshotRequest, hdr10_to_rgb16, padded_row};
use std::sync::mpsc::{self, Receiver, TryRecvError};

impl ScreenshotRequest {
    pub(super) fn readback_size(&self, config: &wgpu::SurfaceConfiguration) -> [u32; 2] {
        if self.size.is_some() {
            [config.width.min(config.height); 2]
        } else {
            [config.width, config.height]
        }
    }
}

/// Average the mapped centre square directly into the world icon. Each cell
/// takes the same integer bounds as the crop of the original frame. In a
/// window smaller than the icon, repeat the nearest available source pixel.
fn world_icon(data: &[u8], side: u32, [width, height]: [u32; 2]) -> Vec<[u8; 4]> {
    let stride = padded_row(side) as usize;
    let mut out = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        let y0 = y * side / height;
        let y1 = ((y + 1) * side / height).max(y0 + 1);
        for x in 0..width {
            let x0 = x * side / width;
            let x1 = ((x + 1) * side / width).max(x0 + 1);
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for row in y0..y1 {
                let start = row as usize * stride;
                let cells = &data[start + 4 * x0 as usize..start + 4 * x1 as usize];
                for &[pr, pg, pb, _] in cells.as_chunks::<4>().0 {
                    r += u32::from(pr);
                    g += u32::from(pg);
                    b += u32::from(pb);
                }
            }
            let count = (x1 - x0) * (y1 - y0);
            out.push([(r / count) as u8, (g / count) as u8, (b / count) as u8, 255]);
        }
    }
    out
}

pub(super) struct Reader {
    pub device: wgpu::Device,
    pub size: [u32; 2],
    pub format: wgpu::TextureFormat,
}
impl Reader {
    fn map(&self, buffer: &wgpu::Buffer) -> Result<()> {
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = sender.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        receiver
            .recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn mapped_pixels(&self, buffer: &wgpu::Buffer, icon: Option<[u32; 2]>) -> Result<Vec<[u8; 4]>> {
        let [width, height] = self.size;
        let pixels = {
            let data = buffer.get_mapped_range(..).map_err(|e| e.to_string())?;
            if let Some(size) = icon {
                world_icon(&data, width, size)
            } else {
                let mut pixels = Vec::with_capacity((width * height) as usize);
                for row in data.chunks_exact(padded_row(width) as usize) {
                    pixels.extend_from_slice(row[..width as usize * 4].as_chunks::<4>().0);
                }
                pixels
            }
        };
        buffer.unmap();
        Ok(pixels)
    }

    pub(super) fn read_screenshot(
        &self,
        request: &ScreenshotRequest,
        buffer: &wgpu::Buffer,
        hdr_buffer: Option<&wgpu::Buffer>,
    ) -> Result<PendingScreenshot> {
        self.map(buffer)?;
        self.finish_screenshot(request, buffer, hdr_buffer)
    }

    fn finish_screenshot(
        &self,
        request: &ScreenshotRequest,
        buffer: &wgpu::Buffer,
        hdr_buffer: Option<&wgpu::Buffer>,
    ) -> Result<PendingScreenshot> {
        let [width, height] = request.size.unwrap_or(self.size);
        let mut pixels = self.mapped_pixels(buffer, request.size)?;
        let bgra = self.format.remove_srgb_suffix() == wgpu::TextureFormat::Bgra8Unorm;
        for px in &mut pixels {
            if bgra {
                px.swap(0, 2);
            }
            px[3] = 255;
        }
        let hdr = hdr_buffer.and_then(|buffer| {
            match self
                .map(buffer)
                .and_then(|()| self.mapped_pixels(buffer, None))
            {
                Ok(pixels) => Some(HdrScreenshot {
                    size: self.size,
                    pixels: hdr10_to_rgb16(&pixels),
                }),
                Err(e) => {
                    log::warn!("Horizon renderer: HDR screenshot readback: {e}");
                    None
                }
            }
        });
        Ok(PendingScreenshot {
            path: request.path.clone(),
            background: request.background,
            no_replace: false,
            image: mod_api::ScreenshotImage::new(width, height, pixels.into_flattened()),
            hdr,
        })
    }
}

type Outcome = std::result::Result<PendingScreenshot, String>;

#[derive(Default)]
pub(super) struct Readbacks(
    Vec<Receiver<Outcome>>,
    #[cfg(test)] Vec<std::thread::JoinHandle<()>>,
);
impl Readbacks {
    /// No readback is running or waiting to be polled.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn start(
        &mut self,
        reader: Reader,
        request: ScreenshotRequest,
        buffer: wgpu::Buffer,
        hdr: Option<wgpu::Buffer>,
    ) -> Result<()> {
        let (sender, receiver) = mpsc::channel();
        if reader.device.adapter_info().backend == wgpu::Backend::BrowserWebGpu {
            // The WebGPU device belongs to the rendering worker. Its normal
            // submit/poll loop delivers this callback once the copy is ready.
            buffer
                .clone()
                .map_async(wgpu::MapMode::Read, .., move |result| {
                    let outcome = result.map_err(|e| e.to_string()).and_then(|()| {
                        reader
                            .finish_screenshot(&request, &buffer, hdr.as_ref())
                            .map_err(|e| e.to_string())
                    });
                    let _ = sender.send(outcome);
                });
            self.0.push(receiver);
            return Ok(());
        }
        let worker = std::thread::Builder::new()
            .name("Screenshot readback".into())
            .spawn(move || {
                let result = reader
                    .read_screenshot(&request, &buffer, hdr.as_ref())
                    .map_err(|e| e.to_string());
                let _ = sender.send(result);
            })?;
        #[cfg(test)]
        self.1.push(worker);
        #[cfg(not(test))]
        drop(worker);
        self.0.push(receiver);
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Outcome> {
        let outcome = match self.0.first()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("screenshot readback worker stopped".into()),
        };
        self.0.remove(0);
        Some(outcome)
    }
}

#[cfg(test)]
impl Drop for Readbacks {
    fn drop(&mut self) {
        self.0.clear();
        let mut panic = None;
        for worker in self.1.drain(..) {
            if let Err(error) = worker.join() {
                panic.get_or_insert(error);
            }
        }
        if !std::thread::panicking()
            && let Some(error) = panic
        {
            std::panic::resume_unwind(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_window_smaller_than_the_icon_repeats_pixels() {
        let mut row = [0; 256];
        row[..4].copy_from_slice(&[10, 20, 30, 255]);
        assert_eq!(world_icon(&row, 1, [2, 2]), [[10, 20, 30, 255]; 4]);
    }

    #[test]
    #[ignore = "daily"]
    fn a_background_save_writes_the_png_off_the_render_thread() {
        let _gpu = crate::gfx::test_gpu::lock();
        let instance = crate::gfx::test_gpu::instance();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            return;
        };
        let Ok((device, queue)) = pollster::block_on(adapter.request_device(&Default::default()))
        else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("horizon-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        let [w, h] = [3u32, 2];
        // A frame of blue-first pixels, each row padded as `copy_frame` reads them back.
        let row = padded_row(w) as usize;
        let mut bytes = vec![0u8; row * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                bytes[y * row + x * 4..][..4].copy_from_slice(&[10 * x as u8, 20, 200, 0]);
            }
        }
        let source = wgpu::util::DeviceExt::create_buffer_init(
            &device,
            &wgpu::util::BufferInitDescriptor {
                label: None,
                contents: &bytes,
                usage: wgpu::BufferUsages::COPY_SRC,
            },
        );
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes.len() as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&source, 0, &buffer, 0, bytes.len() as u64);
        queue.submit([encoder.finish()]);
        let request = ScreenshotRequest {
            path: path.clone(),
            size: None,
            scaled: false,
            background: true,
        };
        let mut readbacks = Readbacks::default();
        readbacks
            .start(
                Reader {
                    device,
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    size: [w, h],
                },
                request,
                buffer,
                None,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let pending = loop {
            if let Some(result) = readbacks.poll() {
                break result.unwrap();
            }
            assert!(std::time::Instant::now() < deadline, "never read back");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(
            !path.exists(),
            "the owning-thread hook must run before any file is written"
        );
        let save = pending.save_background(None);
        let (saved_path, result) = loop {
            if let Some(outcome) = save.try_complete() {
                break outcome;
            }
            assert!(std::time::Instant::now() < deadline, "never written");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(saved_path, path);
        assert_eq!(result.map(|saved| saved.size), Ok([w, h]));
        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        // Red first, opaque: the last pixel of the first row was [20, 20, 200] blue-first.
        assert_eq!(&out[8..12], &[200, 20, 20, 255]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
