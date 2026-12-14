//! WebGPU encoders. Keep hot draw and binding calls out of descriptor serialization.
use super::*;

fn buffer_copy(b: g::TexelCopyBufferInfo<'_>) -> BufferLayout {
    buffer_layout(Some(resource!(b.buffer)), b.layout)
}

fn load<T>(op: g::LoadOp<T>, default: T) -> (&'static str, Option<T>) {
    match op {
        g::LoadOp::Load => ("load", None),
        g::LoadOp::Clear(clear) => ("clear", Some(clear)),
        g::LoadOp::DontCare(_) => ("clear", Some(default)),
    }
}

fn color(attachment: &Option<g::RenderPassColorAttachment<'_>>) -> Value {
    let Some(a) = attachment else {
        return Value::Null;
    };
    let (op, clear) = load(a.ops.load, g::Color::TRANSPARENT);
    json!({
        "view":resource!(a.view), "depthSlice":a.depth_slice,
        "resolveTarget":a.resolve_target.map(|t|resource!(t)),
        "loadOp":op,"storeOp":a.ops.store, "clearValue":clear
    })
}

fn depth(a: &g::RenderPassDepthStencilAttachment<'_>) -> Value {
    let mut descriptor = json!({
        "view":resource!(a.view), "depthReadOnly":a.depth_ops.is_none(),
        "stencilReadOnly":a.stencil_ops.is_none()
    });
    if let Some(ops) = a.depth_ops {
        let (op, clear) = load(ops.load, 1.);
        descriptor["depthLoadOp"] = json!(op);
        descriptor["depthClearValue"] = json!(clear);
        descriptor["depthStoreOp"] = json!(ops.store);
    }
    if let Some(ops) = a.stencil_ops {
        let (op, clear) = load(ops.load, 0);
        descriptor["stencilLoadOp"] = json!(op);
        descriptor["stencilClearValue"] = json!(clear);
        descriptor["stencilStoreOp"] = json!(ops.store);
    }
    descriptor
}

impl CommandEncoderInterface for Handle {
    fn copy_buffer_to_buffer(
        &self,
        src: &DispatchBuffer,
        start: u64,
        dst: &DispatchBuffer,
        offset: u64,
        size: Option<u64>,
    ) {
        self.copy(id!(src), start, id!(dst), offset, size);
    }
    fn copy_buffer_to_texture(
        &self,
        src: g::TexelCopyBufferInfo<'_>,
        dst: g::TexelCopyTextureInfo<'_>,
        size: g::Extent3d,
    ) {
        // Animated sprites copy a row-padded staging buffer for each mip.
        // Keep the common case on the same scalar path as buffer copies.
        if dst.aspect == g::TextureAspect::All {
            self.copy_pixels(id!(src.buffer), src.layout, texture_copy(dst), size);
            return;
        }
        call(
            self.0,
            (
                "copyBufferToTexture",
                buffer_copy(src),
                texture_copy(dst),
                size,
            ),
        );
    }
    fn copy_texture_to_buffer(
        &self,
        src: g::TexelCopyTextureInfo<'_>,
        dst: g::TexelCopyBufferInfo<'_>,
        size: g::Extent3d,
    ) {
        call(
            self.0,
            (
                "copyTextureToBuffer",
                texture_copy(src),
                buffer_copy(dst),
                size,
            ),
        );
    }
    fn copy_texture_to_texture(
        &self,
        src: g::TexelCopyTextureInfo<'_>,
        dst: g::TexelCopyTextureInfo<'_>,
        size: g::Extent3d,
    ) {
        call(
            self.0,
            (
                "copyTextureToTexture",
                texture_copy(src),
                texture_copy(dst),
                size,
            ),
        );
    }
    fn begin_compute_pass(&self, d: &g::ComputePassDescriptor<'_>) -> DispatchComputePass {
        assert!(d.timestamp_writes.is_none());
        DispatchComputePass::custom(Pass(call(
            self.0,
            ("beginComputePass", Label { label: d.label }),
        )))
    }
    fn begin_render_pass(&self, d: &g::RenderPassDescriptor<'_>) -> DispatchRenderPass {
        assert!(d.timestamp_writes.is_none());
        let colors: Vec<_> = d.color_attachments.iter().map(color).collect();
        DispatchRenderPass::custom(Pass(call(
            self.0,
            json!(["beginRenderPass",{
                "label":d.label, "colorAttachments":colors,
                "depthStencilAttachment":d.depth_stencil_attachment.as_ref().map(depth),
                "occlusionQuerySet":d.occlusion_query_set.map(|s|resource!(s))
            }]),
        )))
    }
    fn finish(&mut self) -> DispatchCommandBuffer {
        DispatchCommandBuffer::custom(call(self.0, ["finish"]))
    }
    fn clear_texture(&self, _: &DispatchTexture, _: &g::ImageSubresourceRange) {
        unreachable!("WebGPU has no clearTexture")
    }
    fn clear_buffer(&self, buffer: &DispatchBuffer, offset: u64, size: Option<u64>) {
        let buffer = resource!(buffer);
        if let Some(size) = size {
            call(self.0, ("clearBuffer", buffer, offset, size));
        } else {
            call(self.0, ("clearBuffer", buffer, offset));
        }
    }
    fn insert_debug_marker(&self, label: &str) {
        call(self.0, ("insertDebugMarker", label));
    }
    fn push_debug_group(&self, label: &str) {
        call(self.0, ("pushDebugGroup", label));
    }
    fn pop_debug_group(&self) {
        call(self.0, ["popDebugGroup"]);
    }
    fn write_timestamp(&self, _: &DispatchQuerySet, _: u32) {
        unreachable!("TIMESTAMP_QUERY_INSIDE_ENCODERS is disabled")
    }
    fn resolve_query_set(
        &self,
        set: &DispatchQuerySet,
        first: u32,
        count: u32,
        dest: &DispatchBuffer,
        offset: u64,
    ) {
        call(
            self.0,
            (
                "resolveQuerySet",
                resource!(set),
                first,
                count,
                resource!(dest),
                offset,
            ),
        );
    }
    fn mark_acceleration_structures_built<'a>(
        &self,
        _: &mut dyn Iterator<Item = &'a g::Blas>,
        _: &mut dyn Iterator<Item = &'a g::Tlas>,
    ) {
        unreachable!("WebGPU has no ray tracing")
    }
    fn build_acceleration_structures<'a>(
        &self,
        _: &mut dyn Iterator<Item = &'a g::BlasBuildEntry<'a>>,
        _: &mut dyn Iterator<Item = &'a g::Tlas>,
    ) {
        unreachable!("WebGPU has no ray tracing")
    }
    // Resource transitions are implicit in WebGPU.
    fn transition_resources<'a>(
        &mut self,
        _: &mut dyn Iterator<Item = g::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = g::TextureTransition<&'a DispatchTexture>>,
    ) {
    }
}

#[derive(Debug)]
struct Pass(Handle);
impl Drop for Pass {
    fn drop(&mut self) {
        self.0.end();
    }
}
#[derive(Debug)]
pub(super) struct Bundle(pub Handle);

macro_rules! pass_state {
    ($pipeline:ty) => {
        fn set_pipeline(&mut self, pipeline: &$pipeline) {
            self.0.set_pipeline(id!(pipeline));
        }
        fn set_bind_group(
            &mut self,
            index: u32,
            group: Option<&DispatchBindGroup>,
            offsets: &[u32],
        ) {
            self.0.bind(index, group.map_or(0, |g| id!(g)), offsets);
        }
        fn set_immediates(&mut self, _: u32, _: &[u8]) {
            unreachable!("IMMEDIATES are disabled")
        }
    };
}
macro_rules! pass_diagnostics {
    () => {
        fn insert_debug_marker(&mut self, label: &str) {
            self.0.insert_debug_marker(label);
        }
        fn push_debug_group(&mut self, label: &str) {
            self.0.push_debug_group(label);
        }
        fn pop_debug_group(&mut self) {
            self.0.pop_debug_group();
        }
        fn write_timestamp(&mut self, _: &DispatchQuerySet, _: u32) {
            unreachable!("TIMESTAMP_QUERY_INSIDE_PASSES is disabled")
        }
        fn begin_pipeline_statistics_query(&mut self, _: &DispatchQuerySet, _: u32) {
            unreachable!("WebGPU has no pipeline statistics")
        }
        fn end_pipeline_statistics_query(&mut self) {
            unreachable!("WebGPU has no pipeline statistics")
        }
    };
}
macro_rules! render_commands {
    () => {
        pass_state!(DispatchRenderPipeline);
        fn set_index_buffer(
            &mut self,
            buffer: &DispatchBuffer,
            fmt: g::IndexFormat,
            offset: u64,
            size: Option<g::BufferSize>,
        ) {
            self.0.index(id!(buffer), fmt, offset, size);
        }
        fn set_vertex_buffer(
            &mut self,
            slot: u32,
            buffer: Option<&DispatchBuffer>,
            offset: u64,
            size: Option<g::BufferSize>,
        ) {
            self.0
                .vertex(slot, buffer.map_or(0, |b| id!(b)), offset, size);
        }
        fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
            self.0.draw(vertices, instances);
        }
        fn draw_indexed(&mut self, indices: Range<u32>, base: i32, instances: Range<u32>) {
            self.0.indexed(indices, base, instances);
        }
        fn draw_indirect(&mut self, buffer: &DispatchBuffer, offset: u64) {
            self.0.indirect(id!(buffer), offset, 1, false);
        }
        fn draw_indexed_indirect(&mut self, buffer: &DispatchBuffer, offset: u64) {
            self.0.indirect(id!(buffer), offset, 1, true);
        }
    };
}

impl RenderBundleEncoderInterface for Bundle {
    render_commands!();
    fn finish(self, d: &g::RenderBundleDescriptor<'_>) -> DispatchRenderBundle {
        let Bundle(Handle(id)) = &self;
        DispatchRenderBundle::custom(call(*id, ("finish", Label { label: d.label })))
    }
    fn finish_boxed(self: Box<Self>, d: &g::RenderBundleDescriptor<'_>) -> DispatchRenderBundle {
        (*self).finish(d)
    }
}

impl ComputePassInterface for Pass {
    pass_state!(DispatchComputePipeline);
    pass_diagnostics!();
    fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        call(self.0.0, ("dispatchWorkgroups", x, y, z));
    }
    fn dispatch_workgroups_indirect(&mut self, buffer: &DispatchBuffer, offset: u64) {
        call(
            self.0.0,
            ("dispatchWorkgroupsIndirect", resource!(buffer), offset),
        );
    }
    fn transition_resources<'a>(
        &mut self,
        _: &mut dyn Iterator<Item = g::BufferTransition<&'a DispatchBuffer>>,
        _: &mut dyn Iterator<Item = g::TextureTransition<&'a DispatchTextureView>>,
    ) {
    }
}

impl RenderPassInterface for Pass {
    render_commands!();
    pass_diagnostics!();
    fn set_blend_constant(&mut self, color: g::Color) {
        call(self.0.0, ("setBlendConstant", color));
    }
    fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.0.scissor(x, y, w, h);
    }
    fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, near: f32, far: f32) {
        self.0.viewport(x, y, w, h, near, far);
    }
    fn set_stencil_reference(&mut self, reference: u32) {
        call(self.0.0, ("setStencilReference", reference));
    }
    fn begin_occlusion_query(&mut self, index: u32) {
        call(self.0.0, ("beginOcclusionQuery", index));
    }
    fn end_occlusion_query(&mut self) {
        call(self.0.0, ["endOcclusionQuery"]);
    }
    fn execute_bundles(&mut self, bundles: &mut dyn Iterator<Item = &DispatchRenderBundle>) {
        let list: Vec<_> = bundles.map(|b| resource!(b)).collect();
        call(self.0.0, ("executeBundles", list));
    }

    fn multi_draw_indirect(&mut self, buffer: &DispatchBuffer, offset: u64, count: u32) {
        self.0.indirect(id!(buffer), offset, count, false);
    }
    fn multi_draw_indexed_indirect(&mut self, buffer: &DispatchBuffer, offset: u64, count: u32) {
        self.0.indirect(id!(buffer), offset, count, true);
    }
    fn draw_mesh_tasks(&mut self, _: u32, _: u32, _: u32) {
        unreachable!("WebGPU has no mesh shaders")
    }
    fn draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: u64) {
        unreachable!("WebGPU has no mesh shaders")
    }
    fn multi_draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: u64, _: u32) {
        unreachable!("WebGPU has no mesh shaders")
    }
    fn multi_draw_indirect_count(
        &mut self,
        _: &DispatchBuffer,
        _: u64,
        _: &DispatchBuffer,
        _: u64,
        _: u32,
    ) {
        unreachable!("WebGPU has no indirect count")
    }
    fn multi_draw_indexed_indirect_count(
        &mut self,
        _: &DispatchBuffer,
        _: u64,
        _: &DispatchBuffer,
        _: u64,
        _: u32,
    ) {
        unreachable!("WebGPU has no indirect count")
    }
    fn multi_draw_mesh_tasks_indirect_count(
        &mut self,
        _: &DispatchBuffer,
        _: u64,
        _: &DispatchBuffer,
        _: u64,
        _: u32,
    ) {
        unreachable!("WebGPU has no mesh shaders")
    }
}
