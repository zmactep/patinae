//! Sphere color pipeline — atom-impostor billboard + ray-sphere FS.
//!
//! Bind groups:
//! - 0: `FrameUniforms` (`RenderContext`)
//! - 1: shadow placeholder (`RenderContext`)
//! - 2: [`SceneStoreLayout`] — scene-wide LUTs + `obj` dynamic-uniform
//! - 3: [`SphereParamsLayout`] — per-rep alpha multiplier
//!
//! Opaque spheres write directly to the frame colour/depth targets; spheres
//! with alpha overrides route through WBOIT.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use crate::context::RenderContext;
use crate::pipelines::build_draw_pair;
use crate::representations::sphere::SphereInstance;
use crate::scene_store::SceneStoreLayout;
use crate::shader_source::SPHERE_WGSL;

/// Mirror of `SphereParams` in `shaders/representations/sphere.wgsl`. 16 B.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct SphereParams {
    pub alpha_mul: f32,
    pub _pad0: f32,
    pub _pad1: f32,
    pub _pad2: f32,
}

impl SphereParams {
    pub const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

impl Default for SphereParams {
    fn default() -> Self {
        Self {
            alpha_mul: 1.0,
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
        }
    }
}

/// Group-3 BGL for the sphere render pipeline. Just a uniform block.
pub struct SphereParamsLayout {
    pub bind_group_layout: wgpu::BindGroupLayout,
}

impl SphereParamsLayout {
    pub fn new(device: &wgpu::Device) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.sphere.params_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(SphereParams::SIZE),
                },
                count: None,
            }],
        });
        Self { bind_group_layout }
    }
}

pub struct SpherePipeline {
    /// WBOIT pipeline — used when the rep contains any per-atom α < 1.
    /// Writes (accum, reveal); depth is read-only against the prepass.
    pub pipeline: wgpu::RenderPipeline,
    /// Opaque fast-path — single host-format target, writes depth.
    /// Selected when every per-atom alpha is fully opaque.
    pub pipeline_opaque: wgpu::RenderPipeline,
}

impl SpherePipeline {
    pub fn new(
        ctx: &RenderContext,
        scene_layout: &SceneStoreLayout,
        sphere_layout: &SphereParamsLayout,
    ) -> Self {
        let pair = build_draw_pair(
            ctx,
            "patinae.sphere",
            SPHERE_WGSL,
            &[
                &ctx.frame.bind_group_layout,
                &ctx.lighting.bind_group_layout,
                &scene_layout.bind_group_layout,
                &sphere_layout.bind_group_layout,
            ],
            SphereInstance::vertex_layout(),
            wgpu::PrimitiveTopology::TriangleList,
        );
        Self {
            pipeline: pair.translucent,
            pipeline_opaque: pair.opaque,
        }
    }
}

#[test]
#[ignore = "requires a GPU for sphere intersections and hit testing"]
fn intersecting_spheres_keep_a_stable_visible_boundary() {
    use crate::capture::capture_rgba;
    use crate::{
        ObjectId, RenderAtomColors, RenderInput, RenderObjectInput, RenderState, SceneLod,
        IDENTITY_TRANSFORM,
    };
    use patinae_mol::{Atom, CoordSet, DirtyFlags, Element, ObjectMolecule, RepMask};
    use patinae_settings::{ResolvedSettings, Settings};

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: crate::required_device_limits(&adapter.limits()).unwrap(),
        ..Default::default()
    }))
    .unwrap();
    const SIZE: u32 = 256;
    let mut state = RenderState::new(
        device.into(),
        queue.into(),
        wgpu::TextureFormat::Rgba8Unorm,
        (SIZE, SIZE),
    );
    state.set_fxaa(false);
    let mut mol = ObjectMolecule::new("intersection");
    for name in ["left", "right"] {
        let mut atom = Atom::new(name, Element::Carbon);
        atom.repr.visible_reps = RepMask::SPHERES;
        mol.add_atom(atom);
    }
    let coords = CoordSet::from_coords(vec![-0.7, 0.0, 0.0, 0.7, 0.0, 0.0]);
    let colors = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]];
    let objects = [RenderObjectInput {
        object_id: ObjectId(1),
        molecule: &mol,
        coord_set: &coords,
        transform: IDENTITY_TRANSFORM,
        instances: None,
        visible_reps: RepMask::SPHERES,
        draw_reps: RepMask::SPHERES,
        object_settings: None,
        colors: RenderAtomColors::Separate {
            base: &colors,
            reps: &[],
        },
        atom_markers: &[],
        recent_atom_markers: None,
        marker_updates: &[],
        has_markers: false,
        lod: SceneLod::Auto,
        dirty: DirtyFlags::ALL,
    }];
    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let input = RenderInput {
        objects: &objects,
        maps: &[],
        strokes: &[],
        settings: &settings,
        lod: SceneLod::Auto,
    };

    // Equal spheres at equal z meet on the vertical midline. Inside their
    // overlapping disks, every pixel on a given side has the same front atom.
    for (perspective, distance, near, far) in [
        (true, 1700.0, 1635.0, 1765.0),
        (false, 1700.0, 1635.0, 1765.0),
        (true, 165.0, 0.01, 2000.0),
    ] {
        let frame = crate::FrameUniforms::default()
            .with_test_camera(distance, 3.0, perspective, (near, far))
            .with_flat_lighting();
        let rgba = capture_rgba(&mut state, SIZE, SIZE, &frame, &input).unwrap();
        for y in 96..160 {
            for x in 116..140 {
                let px = ((y * SIZE + x) * 4) as usize;
                let side = usize::from(x >= SIZE / 2);
                assert!(
                    rgba[px + side] > rgba[px + 1 - side],
                    "color at ({x}, {y}), distance={distance}, near={near}, perspective={perspective}"
                );
            }
        }
        for x in [122, 134] {
            let hit = state.pick(x, SIZE / 2).unwrap();
            assert_eq!(hit.atom_id, u32::from(x >= SIZE / 2));
        }
    }
}
