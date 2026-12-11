//! Compute kernels for cluster bounds, hierarchical depth and visible cartoon clusters.

use crate::context::RenderContext;
use crate::shader_source;
use std::num::NonZeroU64;

pub(crate) struct CartoonOcclusionCompute {
    pub(crate) build_aabbs: wgpu::ComputePipeline,
    pub(crate) hiz_from_depth: wgpu::ComputePipeline,
    pub(crate) hiz_downsample: wgpu::ComputePipeline,
    pub(crate) hiz_classify: wgpu::ComputePipeline,
    pub(crate) classify_bgl: wgpu::BindGroupLayout,
    pub(crate) hiz_scan_pages: wgpu::ComputePipeline,
    pub(crate) hiz_compact: wgpu::ComputePipeline,
}

impl CartoonOcclusionCompute {
    pub(crate) fn new(ctx: &RenderContext) -> Self {
        let device = &ctx.device;
        let expanded = shader_source::expand(shader_source::CARTOON_OCCLUSION_WGSL);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("patinae.cartoon.occlusion.shader"),
            source: wgpu::ShaderSource::Wgsl(expanded.into()),
        });

        // The pyramid and classification read only main-camera depth.
        let constants = [(
            "DEPTH_REVERSED",
            if crate::frame::MAIN_DEPTH == crate::frame::DepthRange::Reversed {
                1.0
            } else {
                0.0
            },
        )];
        let compute = |entry: &str, layout: Option<&wgpu::PipelineLayout>| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout,
                module: &module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &constants,
                    ..Default::default()
                },
                cache: None,
            })
        };
        let build_aabbs = compute("build_cluster_aabbs", None);
        let hiz_from_depth = compute("hiz_from_depth", None);
        let hiz_downsample = compute("hiz_downsample", None);

        let classify_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.cartoon.occlusion.classify_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(16),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let classify_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.cartoon.occlusion.classify_pl"),
            bind_group_layouts: &[Some(&ctx.frame.bind_group_layout), Some(&classify_bgl)],
            immediate_size: 0,
        });
        let hiz_classify = compute("hiz_classify", Some(&classify_pl));

        let hiz_scan_pages = compute("hiz_scan_pages", None);
        let hiz_compact = compute("hiz_compact", None);

        Self {
            build_aabbs,
            hiz_from_depth,
            hiz_downsample,
            hiz_classify,
            classify_bgl,
            hiz_scan_pages,
            hiz_compact,
        }
    }
}
