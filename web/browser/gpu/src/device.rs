use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone)]
pub(super) struct Device {
    features: g::Features,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    scopes: AtomicU32,
    lost: Mutex<Option<BoxDeviceLostCallback>>,
    error: Mutex<Option<Arc<dyn g::UncapturedErrorHandler>>>,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGPU device")
            .field("features", &self.features)
            .finish_non_exhaustive()
    }
}

impl Device {
    pub fn new(features: g::Features) -> Self {
        Self {
            features,
            state: Arc::default(),
        }
    }

    // Normal frames submit work without an explicit Device::poll.
    pub(super) fn deliver_callbacks(&self) {
        bridge::poll();
        while let Some(message) = bridge::next_event() {
            if let Some(reason) = message.strip_prefix("lost:") {
                let callback = self.state.lost.lock().unwrap().take();
                if let Some(callback) = callback {
                    callback(g::DeviceLostReason::Unknown, reason.to_owned());
                }
            } else {
                let handler = self.state.error.lock().unwrap().clone();
                if let Some(handler) = handler {
                    handler(web_error(message));
                }
            }
        }
    }
}

fn web_error(message: String) -> g::Error {
    let (kind, detail) = message.split_once(':').unwrap_or(("validation", &message));
    let description = detail.to_owned();
    let source = "WebGPU".into();
    match kind {
        "out-of-memory" => g::Error::OutOfMemory { source },
        "internal" => g::Error::Internal {
            source,
            description,
        },
        _ => g::Error::Validation {
            source,
            description,
        },
    }
}

impl DeviceInterface for Device {
    fn features(&self) -> g::Features {
        self.features
    }
    fn limits(&self) -> g::Limits {
        capabilities().limits.clone()
    }
    fn adapter_info(&self) -> g::AdapterInfo {
        capabilities().info.clone()
    }

    fn create_shader_module(
        &self,
        d: g::ShaderModuleDescriptor<'_>,
        _: g::ShaderRuntimeChecks,
    ) -> DispatchShaderModule {
        let code = match d.source {
            g::ShaderSource::Wgsl(code) => code,
            g::ShaderSource::Naga(module) => {
                use naga::{back::wgsl, valid};
                let info = valid::Validator::new(
                    valid::ValidationFlags::all(),
                    valid::Capabilities::all(),
                )
                .validate(&module)
                .expect("invalid Naga shader");
                wgsl::write_string(&module, &info, wgsl::WriterFlags::empty())
                    .expect("WGSL translation")
                    .into()
            }
            _ => unreachable!("WebGPU requires WGSL or Naga IR"),
        };
        DispatchShaderModule::custom(call(
            0,
            json!(["createShaderModule",{"label":d.label,"code":code}]),
        ))
    }

    unsafe fn create_shader_module_passthrough(
        &self,
        _: &g::ShaderModuleDescriptorPassthrough<'_>,
    ) -> DispatchShaderModule {
        unreachable!("WebGPU has no shader passthrough")
    }

    fn create_bind_group_layout(
        &self,
        d: &g::BindGroupLayoutDescriptor<'_>,
    ) -> DispatchBindGroupLayout {
        let entries: Vec<_> = d.entries.iter().map(pipeline::layout_entry).collect();
        DispatchBindGroupLayout::custom(call(
            0,
            json!(["createBindGroupLayout",{"label":d.label,"entries":entries}]),
        ))
    }

    fn create_bind_group(&self, d: &g::BindGroupDescriptor<'_>) -> DispatchBindGroup {
        let entries: Vec<_> = d.entries.iter().map(pipeline::binding).collect();
        DispatchBindGroup::custom(call(
            0,
            json!(["createBindGroup",{
                "label":d.label,"layout":resource!(d.layout),"entries":entries
            }]),
        ))
    }

    fn create_pipeline_layout(
        &self,
        d: &g::PipelineLayoutDescriptor<'_>,
    ) -> DispatchPipelineLayout {
        assert_eq!(d.immediate_size, 0);
        let layouts: Vec<_> = d
            .bind_group_layouts
            .iter()
            .map(|layout| layout.map(|l| resource!(l)))
            .collect();
        DispatchPipelineLayout::custom(call(
            0,
            json!(["createPipelineLayout",{"label":d.label,"bindGroupLayouts":layouts}]),
        ))
    }
    fn create_render_pipeline(
        &self,
        d: &g::RenderPipelineDescriptor<'_>,
    ) -> DispatchRenderPipeline {
        DispatchRenderPipeline::custom(call(0, ("createRenderPipeline", pipeline::render(d))))
    }
    fn create_compute_pipeline(
        &self,
        d: &g::ComputePipelineDescriptor<'_>,
    ) -> DispatchComputePipeline {
        DispatchComputePipeline::custom(call(0, ("createComputePipeline", pipeline::compute(d))))
    }
    fn create_mesh_pipeline(&self, _: &g::MeshPipelineDescriptor<'_>) -> DispatchRenderPipeline {
        unreachable!("WebGPU has no mesh shaders")
    }
    unsafe fn create_pipeline_cache(
        &self,
        _: &g::PipelineCacheDescriptor<'_>,
    ) -> DispatchPipelineCache {
        unreachable!("WebGPU manages its own pipeline cache")
    }

    fn create_buffer(&self, d: &g::BufferDescriptor<'_>) -> DispatchBuffer {
        DispatchBuffer::custom(call(
            0,
            json!(["createBuffer",{
                "label":d.label,"size":d.size,"usage":d.usage.bits(),"mappedAtCreation":d.mapped_at_creation
            }]),
        ))
    }

    fn create_texture(&self, d: &g::TextureDescriptor<'_>) -> DispatchTexture {
        DispatchTexture::custom(call(
            0,
            json!(["createTexture",{
                "label":d.label,"size":d.size,"usage":d.usage.bits(),"dimension":d.dimension,
                "format":d.format,"sampleCount":d.sample_count,"mipLevelCount":d.mip_level_count,
                "viewFormats":d.view_formats
            }]),
        ))
    }
    fn create_external_texture(
        &self,
        _: &g::ExternalTextureDescriptor<'_>,
        _: &[&g::TextureView],
    ) -> DispatchExternalTexture {
        unreachable!("WebGPU video texture import was not requested")
    }
    fn create_blas(
        &self,
        _: &g::CreateBlasDescriptor<'_>,
        _: g::BlasGeometrySizeDescriptors,
    ) -> (Option<u64>, DispatchBlas) {
        unreachable!("WebGPU has no ray tracing")
    }
    fn create_tlas(&self, _: &g::CreateTlasDescriptor<'_>) -> DispatchTlas {
        unreachable!("WebGPU has no ray tracing")
    }
    fn create_sampler(&self, d: &g::SamplerDescriptor<'_>) -> DispatchSampler {
        DispatchSampler::custom(call(
            0,
            json!(["createSampler",{
                "label":d.label, "addressModeU":d.address_mode_u, "addressModeV":d.address_mode_v,
                "addressModeW":d.address_mode_w, "minFilter":d.min_filter, "magFilter":d.mag_filter,
                "mipmapFilter":d.mipmap_filter, "lodMinClamp":d.lod_min_clamp, "lodMaxClamp":d.lod_max_clamp,
                "maxAnisotropy":d.anisotropy_clamp, "compare":d.compare
            }]),
        ))
    }
    fn create_query_set(&self, d: &g::QuerySetDescriptor<'_>) -> DispatchQuerySet {
        let kind = match d.ty {
            g::QueryType::Occlusion => "occlusion",
            g::QueryType::Timestamp => "timestamp",
            _ => unreachable!("WebGPU has no pipeline statistics"),
        };
        DispatchQuerySet::custom(call(
            0,
            json!(["createQuerySet",{"label":d.label,"type":kind,"count":d.count}]),
        ))
    }

    fn create_command_encoder(
        &self,
        d: &g::CommandEncoderDescriptor<'_>,
    ) -> DispatchCommandEncoder {
        DispatchCommandEncoder::custom(call(0, ("createCommandEncoder", Label { label: d.label })))
    }
    fn create_render_bundle_encoder(
        &self,
        d: &g::RenderBundleEncoderDescriptor<'_>,
    ) -> DispatchRenderBundleEncoder {
        let handle = call(
            0,
            json!(["createRenderBundleEncoder",{
                "label":d.label,"colorFormats":d.color_formats,"sampleCount":d.sample_count,
                "depthStencilFormat":d.depth_stencil.map(|ds|ds.format),
                "depthReadOnly":d.depth_stencil.map(|ds|ds.depth_read_only),
                "stencilReadOnly":d.depth_stencil.map(|ds|ds.stencil_read_only)
            }]),
        );
        DispatchRenderBundleEncoder::custom(commands::Bundle(handle))
    }

    fn set_device_lost_callback(&self, f: BoxDeviceLostCallback) {
        *self.state.lost.lock().unwrap() = Some(f);
    }
    fn on_uncaptured_error(&self, f: Arc<dyn g::UncapturedErrorHandler>) {
        *self.state.error.lock().unwrap() = Some(f);
    }
    fn push_error_scope(&self, filter: g::ErrorFilter) -> u32 {
        let kind = match filter {
            g::ErrorFilter::OutOfMemory => "out-of-memory",
            g::ErrorFilter::Validation => "validation",
            g::ErrorFilter::Internal => "internal",
        };
        call(0, ("pushErrorScope", kind));
        self.state.scopes.fetch_add(1, Ordering::Relaxed)
    }
    fn pop_error_scope(&self, index: u32) -> Pin<Box<dyn PopErrorScopeFuture>> {
        assert_eq!(self.state.scopes.fetch_sub(1, Ordering::Relaxed), index + 1);
        // wgpu pops immediately, even for a dropped future. Only reading
        // the result needs to suspend the worker.
        let scope = call(0, ["popErrorScope"]);
        Box::pin(async move {
            let message = bridge::error_scope(&scope);
            (!message.is_empty()).then(|| web_error(message))
        })
    }
    unsafe fn start_graphics_debugger_capture(&self) {}
    unsafe fn stop_graphics_debugger_capture(&self) {}
    fn poll(&self, mode: g::wgt::PollType<u64>) -> Result<g::PollStatus, g::PollError> {
        let status = match mode {
            g::wgt::PollType::Poll => g::PollStatus::Poll,
            g::wgt::PollType::Wait {
                submission_index, ..
            } => {
                bridge::wait(submission_index);
                if submission_index.is_some() {
                    g::PollStatus::WaitSucceeded
                } else {
                    g::PollStatus::QueueEmpty
                }
            }
        };
        self.deliver_callbacks();
        Ok(status)
    }
    fn get_internal_counters(&self) -> g::InternalCounters {
        g::InternalCounters::default()
    }
    fn generate_allocator_report(&self) -> Option<g::AllocatorReport> {
        None
    }
    fn destroy(&self) {
        call(0, ["destroy"]);
    }
}
