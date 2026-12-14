//! Render Horizon's actual HUD program with a synthetic 1x1 atlas. The test
//! checks the canvas independently of the GPU buffer readback below.
use pollster::block_on;
use wgpu::{self as g, util::DeviceExt};

fn main() {
    let instance = horizon_webgpu::instance();
    // SAFETY: The browser owns one transferred canvas throughout the fixture.
    let surface = unsafe {
        instance
            .create_surface_unsafe(g::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(g::rwh::WebDisplayHandle::new().into()),
                raw_window_handle: g::rwh::WebWindowHandle::new(1).into(),
            })
            .unwrap()
    };
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    println!(
        "gpu={} layers={}",
        adapter.get_info().name,
        adapter.limits().max_texture_array_layers
    );
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    // A frame pops both scopes before reading either result. An invalid
    // buffer must still reach the validation scope when read second.
    let memory = device.push_error_scope(g::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(g::ErrorFilter::Validation);
    drop(device.create_buffer(&g::BufferDescriptor {
        label: None,
        size: 16,
        usage: g::BufferUsages::MAP_READ | g::BufferUsages::VERTEX,
        mapped_at_creation: false,
    }));
    let validation = validation.pop();
    let memory = memory.pop();
    assert!(block_on(memory).is_none());
    assert!(matches!(
        block_on(validation),
        Some(g::Error::Validation { .. })
    ));

    let mut config = surface.get_default_config(&adapter, 64, 64).unwrap();
    config.usage |= g::TextureUsages::COPY_SRC | g::TextureUsages::COPY_DST;
    surface.configure(&device, &config);
    let g::CurrentSurfaceTexture::Success(frame) = surface.get_current_texture() else {
        panic!()
    };
    let surface_view = frame.texture.create_view(&Default::default());

    let scope = device.push_error_scope(g::ErrorFilter::Validation);
    let shader = device.create_shader_module(g::ShaderModuleDescriptor {
        label: Some("smoke"),
        source: g::ShaderSource::Wgsl(
            include_str!("../../crates/horizon-client-render/src/hud.wgsl").into(),
        ),
    });
    let diagnostics = block_on(shader.get_compilation_info());
    assert!(diagnostics.messages.is_empty(), "{diagnostics:?}");
    let tex = device.create_texture(&g::TextureDescriptor {
        label: Some("sample array"),
        size: g::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 2,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: g::TextureDimension::D2,
        format: g::TextureFormat::Rgba8Unorm,
        usage: g::TextureUsages::COPY_DST | g::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &[0; 8],
        g::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        tex.size(),
    );
    let view = tex.create_view(&g::TextureViewDescriptor {
        dimension: Some(g::TextureViewDimension::D2),
        base_array_layer: 1,
        array_layer_count: Some(1),
        ..Default::default()
    });
    let sampler = device.create_sampler(&Default::default());
    let uniform = device.create_buffer(&g::BufferDescriptor {
        label: None,
        size: 512,
        usage: g::BufferUsages::UNIFORM | g::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&uniform, 256, bytemuck::cast_slice(&[64f32, 64.]));
    let depth = device.create_texture(&g::TextureDescriptor {
        label: Some("depth"),
        size: frame.texture.size(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: g::TextureDimension::D2,
        format: g::TextureFormat::Depth32Float,
        usage: g::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth_view = depth.create_view(&Default::default());
    // HUD binds the atlas, two glint textures and two samplers. Reuse our
    // single test texture for the glint bindings, which this draw never reads.
    let bindings = [0, 1, 2, 3, 4, 6].map(|binding| g::BindGroupLayoutEntry {
        binding,
        visibility: g::ShaderStages::VERTEX_FRAGMENT,
        count: None,
        ty: match binding {
            0 => g::BindingType::Buffer {
                ty: g::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: g::BufferSize::new(64),
            },
            2 | 4 => g::BindingType::Sampler(g::SamplerBindingType::Filtering),
            _ => g::BindingType::Texture {
                sample_type: g::TextureSampleType::Float { filterable: true },
                view_dimension: g::TextureViewDimension::D2,
                multisampled: false,
            },
        },
    });
    let layout = device.create_bind_group_layout(&g::BindGroupLayoutDescriptor {
        label: None,
        entries: &bindings,
    });
    let group = device.create_bind_group(&g::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &bindings.map(|b| g::BindGroupEntry {
            binding: b.binding,
            resource: match b.binding {
                0 => g::BindingResource::Buffer(g::BufferBinding {
                    buffer: &uniform,
                    offset: 0,
                    size: g::BufferSize::new(64),
                }),
                2 | 4 => g::BindingResource::Sampler(&sampler),
                _ => g::BindingResource::TextureView(&view),
            },
        }),
    });
    let pipeline_layout = device.create_pipeline_layout(&g::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&g::RenderPipelineDescriptor{
        label:Some("smoke pipeline"),layout:Some(&pipeline_layout), multiview_mask:None,cache:None,
        vertex:g::VertexState {
            module:&shader,entry_point:Some("vs_main"),compilation_options:Default::default(),
            buffers:&[Some(g::VertexBufferLayout{
                array_stride:44, step_mode:g::VertexStepMode::Vertex, attributes:&g::vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x4,3=>Float32,4=>Float32x2],
            })]
        },
        primitive:Default::default(),multisample:Default::default(),
        depth_stencil:Some(g::DepthStencilState {
            format:g::TextureFormat::Depth32Float,depth_write_enabled:Some(true),depth_compare:Some(g::CompareFunction::Less),
            stencil:Default::default(),bias:Default::default()
        }),
        fragment:Some(g::FragmentState{
            module:&shader,entry_point:Some("fs_main"),compilation_options:Default::default(),
            targets:&[Some(g::ColorTargetState{format:config.format,blend:Some(g::BlendState::ALPHA_BLENDING),write_mask:g::ColorWrites::ALL})]
        }),
    });
    let vertex = |x: f32, y: f32| [x, y, 0.5, 0.5, 1., 0.5, 1., 1., 0., 0., 0.];
    let vertices = device.create_buffer_init(&g::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(&[vertex(0., 0.), vertex(128., 0.), vertex(0., 128.)]),
        usage: g::BufferUsages::VERTEX,
    });
    let indices = device.create_buffer_init(&g::util::BufferInitDescriptor {
        label: None,
        contents: bytemuck::cast_slice(&[0u16, 1, 2, 0]),
        usage: g::BufferUsages::INDEX,
    });
    let read = device.create_buffer(&g::BufferDescriptor {
        label: None,
        size: 256 * 64,
        usage: g::BufferUsages::MAP_READ | g::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    // As in gfx/upload.rs, return a staging buffer to the pool only when
    // WebGPU has finished consuming that submission and the remap succeeded.
    let staging = device.create_buffer_init(&g::util::BufferInitDescriptor {
        label: Some("staging"),
        contents: bytemuck::cast_slice(&[
            1f32.to_bits(),
            1f32.to_bits(),
            u32::from_le_bytes([16, 64, 240, 255]),
        ]),
        usage: g::BufferUsages::MAP_WRITE | g::BufferUsages::COPY_SRC,
    });
    encoder.copy_buffer_to_buffer(&staging, 0, &uniform, 264, 8);
    // The HUD samples layer one. Its pixel follows the uniforms in staging.
    let mut target = tex.as_image_copy();
    target.origin.z = 1;
    encoder.copy_buffer_to_texture(
        g::TexelCopyBufferInfo {
            buffer: &staging,
            layout: g::TexelCopyBufferLayout {
                offset: 8,
                ..Default::default()
            },
        },
        target,
        g::Extent3d::default(),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    encoder.map_buffer_on_submit(&staging, g::MapMode::Write, .., move |r| {
        tx.send(r).unwrap()
    });
    {
        let mut pass = encoder.begin_render_pass(&g::RenderPassDescriptor {
            label: Some("smoke render"),
            color_attachments: &[Some(g::RenderPassColorAttachment {
                view: &surface_view,
                depth_slice: None,
                resolve_target: None,
                ops: g::Operations {
                    load: g::LoadOp::Clear(g::Color::BLACK),
                    store: g::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(g::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(g::Operations {
                    load: g::LoadOp::Clear(1f32),
                    store: g::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[256]);
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), g::IndexFormat::Uint16);
        pass.set_scissor_rect(16, 16, 40, 40);
        pass.set_viewport(0., 0., 64., 64., 0., 1.);
        pass.draw_indexed(0..3, 0, 0..1);
    }
    encoder.copy_texture_to_buffer(
        frame.texture.as_image_copy(),
        g::TexelCopyBufferInfo {
            buffer: &read,
            layout: g::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        frame.texture.size(),
    );
    queue.submit([encoder.finish()]);
    let (done, submitted) = std::sync::mpsc::channel();
    queue.on_submitted_work_done(move || done.send(()).unwrap());
    // Neither registration should block waiting for a new browser task.
    assert!(rx.try_recv().is_err() && submitted.try_recv().is_err());
    queue.present(frame);
    // Start another frame before the worker can repaint. The page must
    // still see the completed HUD, including the black pixel at the origin.
    let g::CurrentSurfaceTexture::Success(next) = surface.get_current_texture() else {
        panic!()
    };
    queue.write_texture(
        next.texture.as_image_copy(),
        &[255; 4],
        g::TexelCopyBufferLayout::default(),
        g::Extent3d::default(),
    );
    if let Some(e) = block_on(scope.pop()) {
        panic!("webgpu validation: {e:?}");
    }
    read.slice(..).map_async(g::MapMode::Read, |r| r.unwrap());
    device.poll(g::PollType::wait_indefinitely()).unwrap();
    rx.try_recv().unwrap().unwrap();
    submitted.try_recv().unwrap();
    staging
        .slice(..)
        .get_mapped_range_mut()
        .unwrap()
        .slice(..)
        .copy_from_slice(&[0; 12]);
    staging.unmap();
    let data = read.slice(..).get_mapped_range().unwrap();
    let pixel = if config.format == g::TextureFormat::Bgra8Unorm {
        [240, 32, 16, 255]
    } else {
        [16, 32, 240, 255]
    };
    let mut colored = 0;
    for y in 0..64 {
        for x in 0..64 {
            let i = 4 * (y * 64 + x);
            if (16..56).contains(&x) && (16..56).contains(&y) {
                assert_eq!(data[i..i + 4], pixel);
                colored += 1;
            } else {
                assert_eq!(data[i..i + 4], [0, 0, 0, 255]);
            }
        }
    }
    // wgpu accepts simultaneous immutable views of the same pixel.
    let first = 4 * (16 * 64 + 16);
    assert_eq!(read.get_mapped_range(first..first + 4).unwrap()[..], pixel);
    drop(data);
    read.unmap();
    assert!(read.get_mapped_range(..).is_err());
    assert_eq!(colored, 1600);
}
