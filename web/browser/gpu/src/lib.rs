//! Horizon's wgpu backend for a WASI worker with an OffscreenCanvas.
//!
//! A browser worker creates the WebGPU device before entering Wasm. Its handles
//! stay in that worker. Only numeric IDs and CPU-owned bytes cross the boundary.
//! This lets Horizon keep its usual Rust render loop and WGSL pipelines.

use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fmt,
    ops::Range,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};
use wgpu::{self as g, custom::*};

mod bridge;
use bridge::{Handle, call};

macro_rules! id {
    ($v:expr) => {
        $v.as_custom::<Handle>().expect("foreign WebGPU handle").0
    };
}

/// A handle the worker replaces with its WebGPU object before the call.
#[derive(Serialize)]
struct Resource {
    #[serde(rename = "$")]
    id: u32,
}

macro_rules! resource {
    ($v:expr) => {
        Resource { id: id!($v) }
    };
}

#[derive(Serialize)]
struct Label<'a> {
    label: Option<&'a str>,
}

mod commands;
mod device;
mod pipeline;

/// Return a wgpu instance backed by the WebGPU device acquired in gpu/index.js.
pub fn instance() -> g::Instance {
    g::Instance::from_custom(Host)
}

/// Limits of the device the worker acquired before starting the game.
pub fn limits() -> &'static g::Limits {
    &capabilities().limits
}

#[derive(Debug)]
struct Host;

struct Capabilities {
    info: g::AdapterInfo,
    limits: g::Limits,
    features: g::Features,
    format: g::TextureFormat,
}

fn capabilities() -> &'static Capabilities {
    static CAPS: OnceLock<Capabilities> = OnceLock::new();
    CAPS.get_or_init(|| {
        let mut data = bridge::capabilities();
        let device = if data["fallback"] == true {
            g::DeviceType::Cpu
        } else {
            g::DeviceType::Other
        };
        let mut info = g::AdapterInfo::new(device, g::Backend::BrowserWebGpu);
        info.name = data["name"].as_str().unwrap_or("WebGPU").to_owned();
        info.driver = "WebGPU".to_owned();
        let mut features = g::Features::empty();
        for feature in data["features"].as_array().unwrap() {
            features |= match feature.as_str().unwrap() {
                "indirect-first-instance" => g::Features::INDIRECT_FIRST_INSTANCE,
                "float32-filterable" => g::Features::FLOAT32_FILTERABLE,
                "rg11b10ufloat-renderable" => g::Features::RG11B10UFLOAT_RENDERABLE,
                "depth32float-stencil8" => g::Features::DEPTH32FLOAT_STENCIL8,
                "bgra8unorm-storage" => g::Features::BGRA8UNORM_STORAGE,
                _ => continue,
            };
        }
        Capabilities {
            info,
            features,
            limits: serde_json::from_value(data["limits"].take()).unwrap(),
            format: serde_json::from_value(data["format"].take()).unwrap(),
        }
    })
}

impl InstanceInterface for Host {
    fn new(_: g::InstanceDescriptor) -> Self {
        Host
    }
    unsafe fn create_surface(
        &self,
        _: g::SurfaceTargetUnsafe,
    ) -> Result<DispatchSurface, g::CreateSurfaceError> {
        Ok(DispatchSurface::custom(Host))
    }
    fn request_adapter(
        &self,
        _: &g::RequestAdapterOptions<'_, '_>,
    ) -> Pin<Box<dyn RequestAdapterFuture>> {
        Box::pin(std::future::ready(Ok(DispatchAdapter::custom(Host))))
    }
    fn poll_all_devices(&self, wait: bool) -> bool {
        if wait {
            bridge::wait(None);
        }
        bridge::poll();
        wait
    }
    fn wgsl_language_features(&self) -> g::WgslLanguageFeatures {
        g::WgslLanguageFeatures::empty()
    }
    fn enumerate_adapters(&self, _: g::Backends) -> Pin<Box<dyn EnumerateAdapterFuture>> {
        Box::pin(std::future::ready(vec![DispatchAdapter::custom(Host)]))
    }
}

impl AdapterInterface for Host {
    fn request_device(&self, spec: &g::DeviceDescriptor<'_>) -> Pin<Box<dyn RequestDeviceFuture>> {
        let device = device::Device::new(spec.required_features);
        Box::pin(std::future::ready(Ok((
            DispatchDevice::custom(device.clone()),
            DispatchQueue::custom(device),
        ))))
    }
    fn is_surface_supported(&self, _: &DispatchSurface) -> bool {
        true
    }
    fn features(&self) -> g::Features {
        capabilities().features
    }
    fn limits(&self) -> g::Limits {
        capabilities().limits.clone()
    }
    fn downlevel_capabilities(&self) -> g::DownlevelCapabilities {
        g::DownlevelCapabilities::default()
    }
    fn get_info(&self) -> g::AdapterInfo {
        capabilities().info.clone()
    }
    fn get_texture_format_features(&self, format: g::TextureFormat) -> g::TextureFormatFeatures {
        format.guaranteed_format_features(capabilities().features)
    }
    fn get_presentation_timestamp(&self) -> g::PresentationTimestamp {
        g::PresentationTimestamp::INVALID_TIMESTAMP
    }
    fn cooperative_matrix_properties(&self) -> Vec<g::CooperativeMatrixProperties> {
        vec![]
    }
}

impl SurfaceInterface for Host {
    fn get_capabilities(&self, _: &DispatchAdapter) -> g::SurfaceCapabilities {
        let format = capabilities().format;
        g::SurfaceCapabilities {
            formats: vec![format],
            format_capabilities: vec![g::SurfaceFormatCapabilities {
                format,
                color_spaces: g::SurfaceColorSpaces::SRGB,
            }],
            present_modes: vec![g::PresentMode::Fifo],
            alpha_modes: vec![g::CompositeAlphaMode::Opaque],
            usages: g::TextureUsages::RENDER_ATTACHMENT
                | g::TextureUsages::COPY_SRC
                | g::TextureUsages::COPY_DST,
        }
    }

    fn configure(&self, _: &DispatchDevice, config: &g::SurfaceConfiguration) {
        call(
            0,
            json!(["configure", {
                "format":config.format, "usage":config.usage.bits(), "width":config.width,
                "height":config.height, "viewFormats":config.view_formats,
            }]),
        );
    }

    fn get_current_texture(
        &self,
    ) -> (
        Option<DispatchTexture>,
        g::SurfaceStatus,
        DispatchSurfaceOutputDetail,
    ) {
        bridge::poll();
        let output = call(0, ["getCurrentTexture"]);
        (
            Some(DispatchTexture::custom(output)),
            g::SurfaceStatus::Good,
            DispatchSurfaceOutputDetail::custom(Host),
        )
    }
}

impl SurfaceOutputDetailInterface for Host {
    fn texture_discard(&self) {}
    fn texture_release(&self) {}
}

impl QueueInterface for device::Device {
    fn write_buffer(&self, buffer: &DispatchBuffer, offset: u64, data: &[u8]) {
        bridge::upload_buffer(id!(buffer), offset, data);
    }
    fn create_staging_buffer(&self, size: g::BufferSize) -> Option<DispatchQueueWriteBuffer> {
        Some(DispatchQueueWriteBuffer::custom(Staging(vec![
            0;
            size.get()
                as usize
        ])))
    }
    fn validate_write_buffer(&self, _: &DispatchBuffer, _: u64, _: g::BufferSize) -> Option<()> {
        // The browser validates the range on write.
        Some(())
    }
    fn write_staging_buffer(
        &self,
        buffer: &DispatchBuffer,
        offset: u64,
        staging: &DispatchQueueWriteBuffer,
    ) {
        self.write_buffer(buffer, offset, &staging.as_custom::<Staging>().unwrap().0);
    }
    fn write_texture(
        &self,
        texture: g::TexelCopyTextureInfo<'_>,
        data: &[u8],
        layout: g::TexelCopyBufferLayout,
        size: g::Extent3d,
    ) {
        bridge::upload_texture(
            (texture_copy(texture), buffer_layout(None, layout), size),
            data,
        );
    }
    fn submit(&self, buffers: &mut dyn Iterator<Item = DispatchCommandBuffer>) -> u64 {
        let buffers: Vec<_> = buffers.collect();
        let ids: Vec<_> = buffers.iter().map(|buffer| id!(buffer)).collect();
        let submission = bridge::send(&ids);
        self.deliver_callbacks();
        submission
    }
    fn get_timestamp_period(&self) -> f32 {
        1.0
    }
    fn on_submitted_work_done(&self, callback: BoxSubmittedWorkDoneCallback) {
        bridge::on_done(callback);
    }
    fn compact_blas(&self, _: &DispatchBlas) -> (Option<u64>, DispatchBlas) {
        unreachable!("WebGPU has no ray tracing")
    }
    fn present(&self, _: &DispatchSurfaceOutputDetail) {
        bridge::display();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextureCopy {
    texture: Resource,
    origin: g::Origin3d,
    aspect: g::TextureAspect,
    mip_level: u32,
}

fn texture_copy(t: g::TexelCopyTextureInfo<'_>) -> TextureCopy {
    TextureCopy {
        texture: resource!(t.texture),
        origin: t.origin,
        aspect: t.aspect,
        mip_level: t.mip_level,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BufferLayout {
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer: Option<Resource>,
    offset: u64,
    bytes_per_row: Option<u32>,
    rows_per_image: Option<u32>,
}

fn buffer_layout(buffer: Option<Resource>, b: g::TexelCopyBufferLayout) -> BufferLayout {
    BufferLayout {
        buffer,
        offset: b.offset,
        bytes_per_row: b.bytes_per_row,
        rows_per_image: b.rows_per_image,
    }
}

#[derive(Debug)]
struct Staging(Vec<u8>);
impl QueueWriteBufferInterface for Staging {
    fn len(&self) -> usize {
        self.0.len()
    }
    unsafe fn write_slice(&mut self) -> g::WriteOnly<'_, [u8]> {
        g::WriteOnly::from_mut(&mut self.0)
    }
}

impl BufferInterface for Handle {
    fn map_async(&self, mode: g::MapMode, range: Range<u64>, callback: BufferMapCallback) {
        self.map(mode, range, callback);
    }

    fn get_mapped_range(
        &self,
        range: Range<u64>,
    ) -> Result<DispatchBufferMappedRange, g::MapRangeError> {
        let len = (range.end - range.start) as usize;
        Ok(DispatchBufferMappedRange::custom(Mapping {
            handle: self.range(range.start),
            bytes: OnceLock::new(),
            len,
            written: false,
        }))
    }

    fn unmap(&self) {
        call(self.0, ["unmap"]);
    }
    fn destroy(&self) {
        call(self.0, ["destroy"]);
    }
}

// WebGPU maps GPU buffers into an ArrayBuffer. Rust needs a view in Wasm
// linear memory. Read lazily and flush only writable maps before unmap.
#[derive(Debug)]
struct Mapping {
    handle: Handle,
    bytes: OnceLock<Vec<u8>>,
    len: usize,
    written: bool,
}

impl BufferMappedRangeInterface for Mapping {
    fn len(&self) -> usize {
        self.len
    }
    unsafe fn read_slice(&self) -> &[u8] {
        self.bytes.get_or_init(|| {
            let mut bytes = vec![0; self.len];
            self.handle.read(&mut bytes);
            bytes
        })
    }
    unsafe fn write_slice(&mut self) -> g::WriteOnly<'_, [u8]> {
        self.written = true;
        self.bytes.get_or_init(|| vec![0; self.len]);
        g::WriteOnly::from_mut(self.bytes.get_mut().unwrap())
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        if self.written {
            self.handle.write(self.bytes.get().unwrap());
        }
    }
}

impl TextureInterface for Handle {
    fn create_view(&self, d: &g::TextureViewDescriptor<'_>) -> DispatchTextureView {
        DispatchTextureView::custom(call(
            self.0,
            json!(["createView", {
                "label":d.label, "format":d.format, "dimension":d.dimension,
                "usage":d.usage.map(|u|u.bits()), "aspect":d.aspect,
                "baseMipLevel":d.base_mip_level, "mipLevelCount":d.mip_level_count,
                "baseArrayLayer":d.base_array_layer, "arrayLayerCount":d.array_layer_count
            }]),
        ))
    }
    fn destroy(&self) {
        call(self.0, ["destroy"]);
    }
}

impl QuerySetInterface for Handle {
    fn destroy(&self) {
        call(self.0, ["destroy"]);
    }
}

impl ShaderModuleInterface for Handle {
    fn get_compilation_info(&self) -> Pin<Box<dyn ShaderCompilationInfoFuture>> {
        let diagnostics: Vec<(String, String)> =
            serde_json::from_str(&bridge::diagnostics(self.0)).unwrap();
        let messages = diagnostics
            .into_iter()
            .map(|(kind, message)| g::CompilationMessage {
                message,
                message_type: match kind.as_str() {
                    "error" => g::CompilationMessageType::Error,
                    "warning" => g::CompilationMessageType::Warning,
                    _ => g::CompilationMessageType::Info,
                },
                location: None,
            })
            .collect();
        Box::pin(std::future::ready(g::CompilationInfo { messages }))
    }
}

impl RenderPipelineInterface for Handle {
    fn get_bind_group_layout(&self, index: u32) -> DispatchBindGroupLayout {
        DispatchBindGroupLayout::custom(call(self.0, ("getBindGroupLayout", index)))
    }
}
impl ComputePipelineInterface for Handle {
    fn get_bind_group_layout(&self, index: u32) -> DispatchBindGroupLayout {
        RenderPipelineInterface::get_bind_group_layout(self, index)
    }
}
impl BindGroupLayoutInterface for Handle {}
impl BindGroupInterface for Handle {}
impl TextureViewInterface for Handle {}
impl SamplerInterface for Handle {}
impl PipelineLayoutInterface for Handle {}
impl CommandBufferInterface for Handle {}
impl RenderBundleInterface for Handle {}
