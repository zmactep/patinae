//! SMAA 1x High pipelines and the lookup textures shared by a GPU device.
use crate::{
    context::RenderContext,
    frame::{SmaaTargets, SMAA_EDGE_FORMAT, SMAA_WEIGHT_FORMAT},
    GpuMemoryUsage,
};
use std::sync::{Arc, Weak};
use wgpu::util::DeviceExt;

// iryoku/smaa 71c806a8. AreaTex1x contains the first 80 rows of AreaTexDX9
// (zero subpixel offset) with the DDS extent and byte count updated. Its L8A8 bytes map
// directly to RG8. SearchTex is the original packed R8 table.
const DDS_HEADER: usize = 128;
const AREA_WIDTH: u32 = 160;
const AREA_HEIGHT: u32 = 80;
const SEARCH_WIDTH: u32 = 64;
const SEARCH_HEIGHT: u32 = 16;
const AREA_DDS: &[u8; DDS_HEADER + AREA_WIDTH as usize * AREA_HEIGHT as usize * 2] =
    include_bytes!("../../assets/smaa/AreaTex1x.dds");
const SEARCH_DDS: &[u8; DDS_HEADER + SEARCH_WIDTH as usize * SEARCH_HEIGHT as usize] =
    include_bytes!("../../assets/smaa/SearchTex.dds");
const AREA: &[u8] = AREA_DDS.split_at(DDS_HEADER).1;
const SEARCH: &[u8] = SEARCH_DDS.split_at(DDS_HEADER).1;

pub(crate) struct SmaaBindings {
    edges: wgpu::BindGroup,
    weights: wgpu::BindGroup,
    blend: wgpu::BindGroup,
}
struct Tables {
    device: wgpu::Device,
    area: wgpu::TextureView,
    search: wgpu::TextureView,
}

impl Tables {
    fn shared(ctx: &RenderContext) -> Arc<Self> {
        fn acquire(cache: &mut Vec<Weak<Tables>>, ctx: &RenderContext) -> Arc<Tables> {
            cache.retain(|entry| entry.strong_count() > 0);
            if let Some(tables) = cache
                .iter()
                .filter_map(Weak::upgrade)
                .find(|tables| tables.device == *ctx.device)
            {
                return tables;
            }
            let upload = |label, width, height, format, data: &[u8]| {
                ctx.device
                    .create_texture_with_data(
                        &ctx.queue,
                        &wgpu::TextureDescriptor {
                            label: Some(label),
                            size: wgpu::Extent3d {
                                width,
                                height,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        data,
                    )
                    .create_view(&Default::default())
            };
            let tables = Arc::new(Tables {
                device: (*ctx.device).clone(),
                area: upload(
                    "SMAA AreaTex",
                    AREA_WIDTH,
                    AREA_HEIGHT,
                    wgpu::TextureFormat::Rg8Unorm,
                    AREA,
                ),
                search: upload(
                    "SMAA SearchTex",
                    SEARCH_WIDTH,
                    SEARCH_HEIGHT,
                    wgpu::TextureFormat::R8Unorm,
                    SEARCH,
                ),
            });
            cache.push(Arc::downgrade(&tables));
            tables
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            static CACHE: std::sync::Mutex<Vec<Weak<Tables>>> = std::sync::Mutex::new(Vec::new());
            acquire(&mut CACHE.lock().unwrap(), ctx)
        }
        #[cfg(target_arch = "wasm32")]
        {
            thread_local! { static CACHE: std::cell::RefCell<Vec<Weak<Tables>>> = const { std::cell::RefCell::new(Vec::new()) }; }
            CACHE.with_borrow_mut(|cache| acquire(cache, ctx))
        }
    }
}

pub(crate) struct SmaaPass {
    edges: wgpu::RenderPipeline,
    weights: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    tables: Arc<Tables>,
}

impl SmaaPass {
    pub(super) fn new(ctx: &RenderContext) -> Self {
        let device = &ctx.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("SMAA 1x High"),
            source: wgpu::ShaderSource::Wgsl(crate::shader_source::SMAA_WGSL.into()),
        });
        let format_constants = [("SRGB_INPUT", f64::from(ctx.color_format.is_srgb()))];
        let pipeline = |entry, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: if entry != "calculate_weights" {
                            &format_constants
                        } else {
                            &[]
                        },
                        ..Default::default()
                    },
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            edges: pipeline("detect", SMAA_EDGE_FORMAT),
            weights: pipeline("calculate_weights", SMAA_WEIGHT_FORMAT),
            blend: pipeline("neighborhood", ctx.color_format),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("SMAA linear clamp"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            tables: Tables::shared(ctx),
        }
    }

    pub(super) const TABLE_USAGE: GpuMemoryUsage = {
        let bytes = (AREA.len() + SEARCH.len()) as u64;
        GpuMemoryUsage::new(bytes, bytes, bytes, 2)
    };
    pub(super) fn make_bindings(
        &self,
        device: &wgpu::Device,
        targets: &SmaaTargets,
        source: &wgpu::TextureView,
    ) -> SmaaBindings {
        let texture = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let sampler = wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::Sampler(&self.sampler),
        };
        let group = |pipeline: &wgpu::RenderPipeline, entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("SMAA inputs"),
                layout: &pipeline.get_bind_group_layout(0),
                entries,
            })
        };
        SmaaBindings {
            edges: group(&self.edges, &[texture(0, source)]),
            weights: group(
                &self.weights,
                &[
                    sampler.clone(),
                    texture(2, &targets.edges),
                    texture(3, &self.tables.area),
                    texture(4, &self.tables.search),
                ],
            ),
            blend: group(
                &self.blend,
                &[texture(0, source), sampler, texture(5, &targets.weights)],
            ),
        }
    }
    pub(super) fn record(
        &self,
        targets: &SmaaTargets,
        output: &wgpu::TextureView,
        encoder: &mut wgpu::CommandEncoder,
        bindings: &SmaaBindings,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        let mut draw = |label,
                        pipeline: &wgpu::RenderPipeline,
                        target,
                        group: &wgpu::BindGroup,
                        timestamp_writes| {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                timestamp_writes,
                ..Default::default()
            });
            rp.set_pipeline(pipeline);
            rp.set_bind_group(0, group, &[]);
            rp.draw(0..3, 0..1);
        };
        let begin = timestamps
            .clone()
            .map(|ts| wgpu::RenderPassTimestampWrites {
                end_of_pass_write_index: None,
                ..ts
            });
        let end = timestamps.map(|ts| wgpu::RenderPassTimestampWrites {
            beginning_of_pass_write_index: None,
            ..ts
        });
        draw(
            "SMAA edges",
            &self.edges,
            &targets.edges,
            &bindings.edges,
            begin,
        );
        draw(
            "SMAA weights",
            &self.weights,
            &targets.weights,
            &bindings.weights,
            None,
        );
        draw(
            "SMAA neighborhood",
            &self.blend,
            output,
            &bindings.blend,
            end,
        );
    }
}

#[test]
fn lookup_dds_headers_match_uploaded_texels() {
    for (dds, width, height, bits) in [
        (AREA_DDS.as_slice(), AREA_WIDTH, AREA_HEIGHT, 16),
        (SEARCH_DDS.as_slice(), SEARCH_WIDTH, SEARCH_HEIGHT, 8),
    ] {
        let word = |offset: usize| u32::from_le_bytes(dds[offset..offset + 4].try_into().unwrap());
        assert_eq!(&dds[..4], b"DDS ");
        assert_eq!((word(16), word(12), word(88)), (width, height, bits));
        assert_ne!(word(8) & 0x80000, 0, "expected DDSD_LINEARSIZE");
        assert_eq!(word(20) as usize, dds.len() - DDS_HEADER);
    }
}

#[test]
#[ignore = "requires a real GPU"]
fn gpu_smaa_smooths_color_and_coverage_without_blurring_straight_lines() {
    const SIZE: u32 = 64;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let device = Arc::new(device);
    let queue = Arc::new(queue);
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ] {
        let ctx = RenderContext::new(device.clone(), queue.clone(), format);
        check_smaa_resolve(&ctx, SIZE);
    }
}

#[cfg(test)]
fn check_smaa_resolve(ctx: &RenderContext, size: u32) {
    let format = ctx.color_format;
    let pass = SmaaPass::new(ctx);
    assert!(Arc::ptr_eq(&pass.tables, &Tables::shared(ctx)));
    let mut frame =
        crate::frame::FrameTargets::new_with_picking(&ctx.device, size, size, false, format);
    frame.prepare_raster_aa(&ctx.device, crate::RasterAntialias::Smaa);
    let targets = frame.smaa.as_ref().unwrap();
    let desc = wgpu::TextureDescriptor {
        label: Some("SMAA edge fixture"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    // Read raw storage bytes through UNORM, including when the render view is sRGB.
    let output = ctx.device.create_texture(&wgpu::TextureDescriptor {
        format: wgpu::TextureFormat::Rgba8Unorm,
        view_formats: &[format],
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        ..desc
    });
    let view = output.create_view(&wgpu::TextureViewDescriptor {
        format: Some(format),
        ..Default::default()
    });
    let render = |input: &image::RgbaImage| {
        let source = ctx.device.create_texture_with_data(
            &ctx.queue,
            &desc,
            wgpu::util::TextureDataOrder::LayerMajor,
            input.as_raw(),
        );
        let bindings = pass.make_bindings(
            &ctx.device,
            targets,
            &source.create_view(&Default::default()),
        );
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        pass.record(targets, &view, &mut encoder, &bindings, None);
        ctx.queue.submit([encoder.finish()]);
        let bytes = crate::capture::read_texture_rgba(
            &ctx.device,
            &ctx.queue,
            &output,
            size,
            size,
            "SMAA edge readback",
        )
        .unwrap();
        image::RgbaImage::from_raw(size, size, bytes).unwrap()
    };
    let mut red = None;
    for coverage in [false, true] {
        let input = image::RgbaImage::from_fn(size, size, |x, y| {
            let on = y == 5 || y > 18 + x / 3;
            let intensity = if on { 255 } else { 0 };
            image::Rgba(if coverage {
                [0, 0, 0, intensity]
            } else {
                [intensity, 0, 0, 255]
            })
        });
        let result = render(&input);
        if coverage {
            let white = render(&image::RgbaImage::from_fn(size, size, |x, y| {
                let c = 255 - input.get_pixel(x, y)[3];
                image::Rgba([c, c, c, 255])
            }));
            let red: &image::RgbaImage = red.as_ref().unwrap();
            for ((alpha, color), opaque) in result.pixels().zip(red.pixels()).zip(white.pixels()) {
                let coverage = f32::from(alpha[3]) / 255.0;
                let encode = |linear: f32| -> u8 {
                    let display = if linear <= 0.003_130_8 {
                        12.92 * linear
                    } else {
                        1.055 * linear.powf(1.0 / 2.4) - 0.055
                    };
                    (255.0 * display).round() as u8
                };
                // The alpha-only edge and red edge have identical SMAA weights.
                // Allow for the independent quantization of coverage to eight bits.
                assert!(
                    opaque[0].abs_diff(encode(1.0 - coverage)) <= 6,
                    "white background: {opaque:?}, coverage {coverage}"
                );
                assert!(
                    color[0].abs_diff(encode(coverage)) <= 6,
                    "red edge: {color:?}, coverage {coverage}"
                );
                assert_eq!(opaque[0], opaque[1]);
                assert_eq!(opaque[1], opaque[2]);
                assert_eq!(opaque[3], 255);
            }
        } else {
            red = Some(result.clone());
        }
        let mut intermediate = 0;
        for (x, y, pixel) in result.enumerate_pixels() {
            if y < 15 {
                assert_eq!(pixel, input.get_pixel(x, y), "aligned line ({x},{y})");
            }
            if coverage {
                assert_eq!(&pixel.0[..3], &[0; 3]);
            } else {
                assert_eq!(pixel[3], 255);
            }
            if (1..255).contains(&pixel[if coverage { 3 } else { 0 }]) {
                assert!(y.abs_diff(19 + x / 3) <= 1);
                intermediate += 1;
            }
        }
        assert!(
            intermediate > size / 2,
            "stair steps must receive fractional coverage"
        );
    }

    let material = image::RgbaImage::from_pixel(size, size, image::Rgba([64, 32, 0, 128]));
    assert_eq!(render(&material), material);
    let material_edge = image::RgbaImage::from_fn(size, size, |x, y| {
        image::Rgba(if y > 18 + x / 3 {
            [128, 0, 0, 128]
        } else {
            [0, 128, 0, 128]
        })
    });
    let edge = render(&material_edge);
    let decode = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let mut mixed = 0;
    for pixel in edge.pixels() {
        assert_eq!(pixel[3], 128);
        if pixel[0] > 0 && pixel[1] > 0 {
            mixed += 1;
            // Each tap has equal linear intensity, even as the hue changes.
            let (scale, energy) = if format.is_srgb() {
                (255.0, decode(128.0 / 255.0))
            } else {
                (128.0, 1.0)
            };
            let sum = decode(f32::from(pixel[0]) / scale) + decode(f32::from(pixel[1]) / scale);
            assert!(
                (sum - energy).abs() < 0.015,
                "colored material edge: {pixel:?}"
            );
        }
    }
    assert!(mixed > size / 2);
}
