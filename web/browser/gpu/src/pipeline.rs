//! Translate pipeline and binding descriptors at creation, outside the draw loop.
use super::*;

pub(super) fn layout_entry(entry: &g::BindGroupLayoutEntry) -> Value {
    assert!(entry.count.is_none(), "WebGPU has no binding arrays");
    let mut out = json!({"binding":entry.binding, "visibility":entry.visibility.bits()});
    match entry.ty {
        g::BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size,
        } => {
            let kind = match ty {
                g::BufferBindingType::Uniform => "uniform",
                g::BufferBindingType::Storage { read_only: true } => "read-only-storage",
                g::BufferBindingType::Storage { read_only: false } => "storage",
            };
            out["buffer"] = json!({"type":kind, "hasDynamicOffset":has_dynamic_offset, "minBindingSize":min_binding_size});
        }
        g::BindingType::Sampler(kind) => out["sampler"] = json!({"type":kind}),
        g::BindingType::Texture {
            sample_type,
            view_dimension,
            multisampled,
        } => {
            let kind = match sample_type {
                g::TextureSampleType::Float { filterable: true } => "float",
                g::TextureSampleType::Float { filterable: false } => "unfilterable-float",
                g::TextureSampleType::Depth => "depth",
                g::TextureSampleType::Sint => "sint",
                g::TextureSampleType::Uint => "uint",
            };
            out["texture"] = json!({"sampleType":kind, "viewDimension":view_dimension, "multisampled":multisampled});
        }
        g::BindingType::StorageTexture {
            access,
            format,
            view_dimension,
        } => {
            out["storageTexture"] =
                json!({"access":access, "format":format, "viewDimension":view_dimension});
        }
        _ => unreachable!("unsupported WebGPU binding {:?}", entry.ty),
    }
    out
}

pub(super) fn binding(entry: &g::BindGroupEntry<'_>) -> Value {
    let resource = match &entry.resource {
        g::BindingResource::Buffer(b) => json!({
            "buffer":resource!(b.buffer), "offset":b.offset, "size":b.size
        }),
        g::BindingResource::Sampler(s) => json!(resource!(s)),
        g::BindingResource::TextureView(t) => json!(resource!(t)),
        _ => unreachable!("unsupported WebGPU binding"),
    };
    json!({"binding":entry.binding, "resource":resource})
}

fn layout(layout: Option<&g::PipelineLayout>) -> Value {
    layout.map_or_else(|| json!("auto"), |l| json!(resource!(l)))
}

fn stage(
    module: &g::ShaderModule,
    entry: Option<&str>,
    options: &g::PipelineCompilationOptions<'_>,
) -> Value {
    let mut stage = json!({"module":resource!(module), "entryPoint":entry});
    if !options.constants.is_empty() {
        stage["constants"] = options
            .constants
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
    }
    stage
}

pub(super) fn compute(d: &g::ComputePipelineDescriptor<'_>) -> Value {
    json!({
        "label":d.label, "layout":layout(d.layout),
        "compute":stage(d.module, d.entry_point, &d.compilation_options)
    })
}

pub(super) fn render(d: &g::RenderPipelineDescriptor<'_>) -> Value {
    let mut vertex = stage(
        d.vertex.module,
        d.vertex.entry_point,
        &d.vertex.compilation_options,
    );
    vertex["buffers"] = d.vertex.buffers.iter().map(|b| match b {
        Some(b) => json!({"arrayStride":b.array_stride, "stepMode":b.step_mode, "attributes":b.attributes}),
        None => Value::Null,
    }).collect();

    let fragment = d.fragment.as_ref().map(|f| {
        let mut frag = stage(f.module, f.entry_point, &f.compilation_options);
        frag["targets"] = f
            .targets
            .iter()
            .map(|t| match t {
                Some(t) => {
                    json!({"format":t.format, "blend":t.blend, "writeMask":t.write_mask.bits()})
                }
                None => Value::Null,
            })
            .collect();
        frag
    });

    let depth = d.depth_stencil.as_ref().map(|ds| json!({
        "format":ds.format, "depthWriteEnabled":ds.depth_write_enabled, "depthCompare":ds.depth_compare,
        "stencilFront":ds.stencil.front, "stencilBack":ds.stencil.back,
        "stencilReadMask":ds.stencil.read_mask, "stencilWriteMask":ds.stencil.write_mask,
        "depthBias":ds.bias.constant, "depthBiasSlopeScale":ds.bias.slope_scale,
        "depthBiasClamp":ds.bias.clamp
    }));
    let ms = &d.multisample;
    json!({
        "label":d.label, "layout":layout(d.layout),
        "vertex":vertex, "fragment":fragment,
        "primitive":d.primitive, "depthStencil":depth,
        "multisample":{"count":ms.count, "mask":ms.mask as u32, "alphaToCoverageEnabled":ms.alpha_to_coverage_enabled}
    })
}
