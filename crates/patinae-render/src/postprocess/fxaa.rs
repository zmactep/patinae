//! FXAA postprocess pass.
//!
//! Reads `FrameTargets::color_scratch_view` (populated by every prior
//! render pass when FXAA is enabled), filters the premultiplied scene,
//! and composites it onto the requested output background.

use crate::context::RenderContext;
use crate::shader_source;

pub struct FxaaPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl FxaaPass {
    pub fn new(ctx: &RenderContext) -> Self {
        let device = &ctx.device;

        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.fxaa.bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.fxaa.pl"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("patinae.fxaa.wgsl"),
            source: wgpu::ShaderSource::Wgsl(shader_source::FXAA_WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("patinae.fxaa.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: ctx.color_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        Self { pipeline, layout }
    }

    pub fn make_bind_group(
        &self,
        device: &wgpu::Device,
        src_color_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patinae.fxaa.bg"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(src_color_view),
            }],
        })
    }

    pub fn record<'a>(
        &'a self,
        target: &wgpu::TextureView,
        encoder: &'a mut wgpu::CommandEncoder,
        bg: &'a wgpu::BindGroup,
        background: wgpu::Color,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'a>>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("patinae.fxaa.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(background),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[test]
#[ignore = "requires a real GPU"]
fn gpu_fxaa_preserves_aligned_edges_and_smooths_stair_steps() {
    use wgpu::util::DeviceExt;

    const EDGE_Y: u32 = 8;
    // The line meets the pixel grid at integer x on every step, so its
    // height at the pixel midpoint gives the exact covered area of that pixel.
    fn edge_area(along: u32, across: u32, period: u32) -> f32 {
        (EDGE_Y as f32 + (along as f32 + 0.5) / period as f32 - across as f32).clamp(0.0, 1.0)
    }

    const SIZE: u32 = 64;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let ctx = RenderContext::new(device.into(), queue.into(), format);
    let pass = FxaaPass::new(&ctx);
    let descriptor = wgpu::TextureDescriptor {
        label: Some("FXAA edge fixture"),
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let output = ctx.device.create_texture(&wgpu::TextureDescriptor {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ..descriptor
    });
    let view = output.create_view(&Default::default());
    let render = |input: &image::RgbaImage| {
        let source = ctx.device.create_texture_with_data(
            &ctx.queue,
            &descriptor,
            wgpu::util::TextureDataOrder::LayerMajor,
            input.as_raw(),
        );
        let bindings = pass.make_bind_group(&ctx.device, &source.create_view(&Default::default()));
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        pass.record(
            &view,
            &mut encoder,
            &bindings,
            wgpu::Color::TRANSPARENT,
            None,
        );
        ctx.queue.submit([encoder.finish()]);
        let bytes = crate::capture::read_texture_rgba(
            &ctx.device,
            &ctx.queue,
            &output,
            SIZE,
            SIZE,
            "FXAA edge readback",
        )
        .unwrap();
        image::RgbaImage::from_raw(SIZE, SIZE, bytes).unwrap()
    };

    // A diagonal halfway between adjacent pixel centers cuts off a triangle
    // of area 1/8. All four premultiplied components must get the same weight.
    let foreground = [96u8, 32, 120, 160];
    let diagonal = image::RgbaImage::from_fn(SIZE, SIZE, |x, y| {
        image::Rgba(if x >= y { foreground } else { [0; 4] })
    });
    let result = render(&diagonal);
    for y in 2..SIZE - 2 {
        for (x, eighths) in [(y - 2, 0), (y - 1, 1), (y, 7), (y + 1, 8)] {
            let expected = foreground.map(|v| v / 8 * eighths);
            for (actual, expected) in result.get_pixel(x, y).0.into_iter().zip(expected) {
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "45-degree edge ({x}, {y}): {actual} vs {expected}"
                );
            }
        }
    }

    for coverage in [false, true] {
        let pixel = |filled: bool| {
            let value = if filled { 255 } else { 0 };
            if coverage {
                image::Rgba([0, 0, 0, value])
            } else {
                image::Rgba([value, value, value, 255])
            }
        };
        let channel = if coverage { 3 } else { 0 };
        // Include a line on the framebuffer boundary as well as an interior line.
        let aligned = image::RgbaImage::from_fn(SIZE, SIZE, |_, y| {
            pixel(y == 0 || y == 5 || (32..48).contains(&y))
        });
        let result = render(&aligned);
        for (x, y, actual) in result.enumerate_pixels() {
            let expected = aligned.get_pixel(x, y)[channel];
            assert!(
                actual[channel].abs_diff(expected) <= 1,
                "aligned edge ({x}, {y}), coverage={coverage}: {} vs {expected}",
                actual[channel]
            );
        }

        // Rotate and reflect the same geometry to exercise both search axes and directions.
        for period in [2, 4, 8] {
            for transpose in [false, true] {
                for reverse in [false, true] {
                    let coords = |x, y| {
                        let (along, across) = if transpose { (y, x) } else { (x, y) };
                        let along = if reverse { SIZE - 1 - along } else { along };
                        (along, across)
                    };
                    for invert in [false, true] {
                        let input = image::RgbaImage::from_fn(SIZE, SIZE, |x, y| {
                            let (along, across) = coords(x, y);
                            pixel((edge_area(along, across, period) > 0.5) ^ invert)
                        });
                        let mut errors = vec![0.0; (SIZE / period) as usize];
                        for (x, y, actual) in render(&input).enumerate_pixels() {
                            let (along, across) = coords(x, y);
                            if across.abs_diff(EDGE_Y + along / period) <= 1 {
                                let area = edge_area(along, across, period);
                                let expected = 255.0 * if invert { 1.0 - area } else { area };
                                errors[(along / period) as usize] +=
                                    (f32::from(actual[channel]) - expected).abs();
                            }
                        }
                        // Score a three-pixel band per step. At the two frame boundaries
                        // the search can see only part of the span.
                        for (step, error) in errors.iter().enumerate() {
                            let mae = error / (3 * period) as f32;
                            let limit = if step == 0 || step + 1 == errors.len() {
                                15.0
                            } else {
                                2.0
                            };
                            assert!(mae < limit,
                                "period={period}, step={step}, transpose={transpose}, reverse={reverse}, invert={invert}, coverage={coverage}: MAE {mae}");
                        }
                    }
                }
            }
        }
    }
}
