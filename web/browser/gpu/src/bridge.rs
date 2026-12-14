//! Each Rust handle owns one entry in the rendering worker's JS object table.
//! Descriptors use wgpu's WebGPU-compatible serde names. High-frequency commands
//! and upload bytes bypass JSON and cross the WebAssembly import boundary directly.
use serde::Serialize;
use serde_json::Value;
use std::{cell::RefCell, collections::BTreeMap};
use wgpu::custom::{BoxSubmittedWorkDoneCallback, BufferMapCallback};

#[link(wasm_import_module = "horizon_gpu")]
unsafe extern "C" {
    fn invoke(target: u32, msg: *const u8, len: usize) -> u32;
    fn release(id: u32);
    fn info(output: *mut u8, capacity: usize) -> usize;
    fn pending() -> bool;
    fn event(output: *mut u8, capacity: usize) -> usize;
    fn read_error(scope: u32, output: *mut u8, capacity: usize) -> usize;
    fn compilation_info(shader: u32, output: *mut u8, capacity: usize) -> usize;
    fn wait_for_queue(submission: u32);
    fn write_buffer(buffer: u32, offset: f64, data: *const u8, len: usize);
    fn write_texture(msg: *const u8, size: usize, data: *const u8, len: usize);
    fn map_buffer(buffer: u32, mode: u32, offset: f64, size: usize) -> u32;
    fn work_done() -> u32;
    fn completed() -> i32;
    fn get_range(buffer: u32, offset: f64) -> u32;
    fn read_range(range: u32, bytes: *mut u8, size: usize);
    fn write_range(range: u32, bytes: *const u8, size: usize);
    fn submit(ids: *const u32, count: usize) -> u32;
    fn present();
    fn bind_group(pass: u32, index: u32, group: u32, offsets: *const u32, count: usize);
    fn pipeline(pass: u32, pipeline: u32);
    fn vertex(pass: u32, slot: u32, buffer: u32, offset: f64, size: f64);
    fn index(pass: u32, buffer: u32, wide: bool, offset: f64, size: f64);
    fn draw(pass: u32, count: u32, instances: u32, first: u32, first_instance: u32);
    fn draw_indexed(
        pass: u32,
        count: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    );
    fn indirect(pass: u32, buffer: u32, offset: f64, count: u32, indexed: bool);
    fn scissor(pass: u32, x: u32, y: u32, width: u32, height: u32);
    fn viewport(pass: u32, x: f32, y: f32, width: f32, height: f32, near: f32, far: f32);
    fn end(pass: u32);
    fn copy_pixels(
        encoder: u32,
        src: u32,
        offset: f64,
        stride: f64,
        rows: f64,
        dst: u32,
        mip: u32,
        x: u32,
        y: u32,
        z: u32,
        width: u32,
        height: u32,
        layers: u32,
    );
    fn copy(encoder: u32, src: u32, from: f64, dest: u32, to: f64, size: f64);
}

#[derive(Debug)]
pub(super) struct Handle(pub u32);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: wgpu owns the handle until its last clone is dropped.
            unsafe { release(self.0) };
        }
    }
}

// Serialize tuples and typed descriptors directly. Building a JSON tree for
// every texture animation would allocate once per field on the shared heap.
pub(super) fn call(target: u32, args: impl Serialize) -> Handle {
    let bytes = serde_json::to_vec(&args).unwrap();
    // SAFETY: invoke reads the message synchronously, without retaining its address.
    Handle(unsafe { invoke(target, bytes.as_ptr(), bytes.len()) })
}

// The response helpers use JSPI for error scopes and shader diagnostics. The Rust
// future is ready once the Wasm stack resumes, including for pollster callers.
fn response(write: impl FnOnce(*mut u8, usize) -> usize) -> String {
    // Two error scopes normally return zero bytes every frame. JSPI suspends
    // this worker without re-entering Rust, so one scratch buffer suffices.
    thread_local! {
        static OUTPUT: RefCell<Vec<u8>> = RefCell::new(vec![0; 64 * 1024]);
    }
    OUTPUT.with_borrow_mut(|bytes| {
        let n = write(bytes.as_mut_ptr(), bytes.len());
        String::from_utf8_lossy(&bytes[..n]).into_owned()
    })
}

pub(super) fn capabilities() -> Value {
    // SAFETY: the worker copies up to len bytes and returns the number written.
    let data = response(|ptr, len| unsafe { info(ptr, len) });
    serde_json::from_str(&data).expect("invalid GPU capabilities")
}

pub(super) fn next_event() -> Option<String> {
    // SAFETY: no callback re-enters Wasm and event respects the length.
    unsafe { pending().then(|| response(|ptr, len| event(ptr, len))) }
}

pub(super) fn error_scope(scope: &Handle) -> String {
    // SAFETY: both the promise handle and the output allocation live across suspension.
    response(|ptr, len| unsafe { read_error(scope.0, ptr, len) })
}

pub(super) fn diagnostics(shader: u32) -> String {
    // SAFETY: the output allocation lives across suspension.
    response(|ptr, len| unsafe { compilation_info(shader, ptr, len) })
}

pub(super) fn upload_buffer(buffer: u32, offset: u64, data: &[u8]) {
    // SAFETY: writeBuffer copies data before returning.
    unsafe { write_buffer(buffer, offset as f64, data.as_ptr(), data.len()) }
}

pub(super) fn upload_texture(args: impl Serialize, data: &[u8]) {
    let msg = serde_json::to_vec(&args).unwrap();
    // SAFETY: the worker decodes the message and copies the data in this call.
    unsafe { write_texture(msg.as_ptr(), msg.len(), data.as_ptr(), data.len()) }
}

pub(super) fn send(ids: &[u32]) -> u64 {
    // SAFETY: the worker reads the slice while all command buffers are live.
    unsafe { submit(ids.as_ptr(), ids.len()) as u64 }
}

pub(super) fn display() {
    // SAFETY: no memory is shared with the host by this call.
    unsafe { present() }
}

// Staging buffers are remapped after each submission. Blocking on every
// mapAsync would serialize the renderer with the GPU even on ordinary frames.
// The JS worker queues completed IDs. Only Rust calls back into the game.
thread_local! {
    static CALLBACKS: RefCell<BTreeMap<u32, BufferMapCallback>> = const {RefCell::new(BTreeMap::new())};
}

fn register(id: u32, callback: BufferMapCallback) {
    CALLBACKS.with_borrow_mut(|callbacks| callbacks.insert(id, callback));
}

pub(super) fn wait(submission: Option<u64>) {
    // SAFETY: submit returns a u32 index. Zero waits for the whole queue.
    unsafe { wait_for_queue(submission.unwrap_or_default() as u32) };
}

pub(super) fn poll() {
    loop {
        // SAFETY: zero ends the list, negative IDs indicate failed maps.
        let id = unsafe { completed() };
        if id == 0 {
            break;
        }
        let callback = CALLBACKS
            .with_borrow_mut(|callbacks| callbacks.remove(&id.unsigned_abs()))
            .unwrap();
        callback((id > 0).then_some(()).ok_or(wgpu::BufferAsyncError));
    }
}

pub(super) fn on_done(callback: BoxSubmittedWorkDoneCallback) {
    // SAFETY: a new opaque callback ID is returned synchronously.
    let id = unsafe { work_done() };
    register(id, Box::new(move |_| callback()));
}

impl Handle {
    pub fn map(
        &self,
        mode: wgpu::MapMode,
        range: std::ops::Range<u64>,
        callback: BufferMapCallback,
    ) {
        let mode = match mode {
            wgpu::MapMode::Read => 1,
            wgpu::MapMode::Write => 2,
        };
        // SAFETY: only scalar values cross this call.
        let id = unsafe {
            map_buffer(
                self.0,
                mode,
                range.start as f64,
                (range.end - range.start) as usize,
            )
        };
        register(id, callback);
    }

    pub fn range(&self, offset: u64) -> Handle {
        // SAFETY: the result is an opaque ID, not a pointer into GPU memory.
        Handle(unsafe { get_range(self.0, offset as f64) })
    }

    pub fn read(&self, bytes: &mut [u8]) {
        // SAFETY: read_range writes at most bytes.len() bytes.
        unsafe { read_range(self.0, bytes.as_mut_ptr(), bytes.len()) }
    }

    pub fn write(&self, bytes: &[u8]) {
        // SAFETY: the worker copies the entire range synchronously.
        unsafe { write_range(self.0, bytes.as_ptr(), bytes.len()) }
    }

    pub fn bind(&self, index: u32, group: u32, offsets: &[u32]) {
        // SAFETY: the worker copies the offsets before returning.
        unsafe { bind_group(self.0, index, group, offsets.as_ptr(), offsets.len()) }
    }

    // The remaining imports pass only numeric arguments, never pointers.
    pub fn set_pipeline(&self, id: u32) {
        unsafe { pipeline(self.0, id) }
    }
    pub fn vertex(&self, slot: u32, id: u32, offset: u64, size: Option<wgpu::BufferSize>) {
        unsafe {
            vertex(
                self.0,
                slot,
                id,
                offset as f64,
                size.map_or(0., |s| s.get() as f64),
            )
        }
    }
    pub fn index(
        &self,
        id: u32,
        fmt: wgpu::IndexFormat,
        offset: u64,
        size: Option<wgpu::BufferSize>,
    ) {
        unsafe {
            index(
                self.0,
                id,
                fmt == wgpu::IndexFormat::Uint32,
                offset as f64,
                size.map_or(0., |s| s.get() as f64),
            )
        }
    }
    pub fn draw(&self, vertices: std::ops::Range<u32>, instances: std::ops::Range<u32>) {
        unsafe {
            draw(
                self.0,
                vertices.end - vertices.start,
                instances.end - instances.start,
                vertices.start,
                instances.start,
            )
        }
    }
    pub fn indexed(
        &self,
        indices: std::ops::Range<u32>,
        base: i32,
        instances: std::ops::Range<u32>,
    ) {
        unsafe {
            draw_indexed(
                self.0,
                indices.end - indices.start,
                instances.end - instances.start,
                indices.start,
                base,
                instances.start,
            )
        }
    }
    pub fn indirect(&self, buffer: u32, offset: u64, count: u32, indexed: bool) {
        unsafe { indirect(self.0, buffer, offset as f64, count, indexed) }
    }
    pub fn scissor(&self, x: u32, y: u32, w: u32, h: u32) {
        unsafe { scissor(self.0, x, y, w, h) }
    }
    pub fn viewport(&self, x: f32, y: f32, w: f32, h: f32, near: f32, far: f32) {
        unsafe { viewport(self.0, x, y, w, h, near, far) }
    }
    pub fn end(&self) {
        unsafe { end(self.0) }
    }
    pub fn copy_pixels(
        &self,
        src: u32,
        layout: wgpu::TexelCopyBufferLayout,
        dst: super::TextureCopy,
        size: wgpu::Extent3d,
    ) {
        // SAFETY: scalar arguments only. Negative strides mean unspecified.
        unsafe {
            copy_pixels(
                self.0,
                src,
                layout.offset as f64,
                layout.bytes_per_row.map_or(-1.0, f64::from),
                layout.rows_per_image.map_or(-1.0, f64::from),
                dst.texture.id,
                dst.mip_level,
                dst.origin.x,
                dst.origin.y,
                dst.origin.z,
                size.width,
                size.height,
                size.depth_or_array_layers,
            )
        }
    }
    pub fn copy(&self, src: u32, start: u64, dest: u32, to: u64, size: Option<u64>) {
        unsafe {
            copy(
                self.0,
                src,
                start as f64,
                dest,
                to as f64,
                size.map_or(-1., |s| s as f64),
            )
        }
    }
}
