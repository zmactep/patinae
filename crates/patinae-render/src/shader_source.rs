//! Shader source loading + lightweight `{{INCLUDE_*}}` preprocessor.
//!
//! Each `.wgsl` file lives in `src/shaders/...` and is embedded with
//! `include_str!`. Representation/postprocess shaders that need the shared
//! includes mark themselves with these directives (one per line, must appear
//! before any other code):
//!
//! ```text
//! // {{INCLUDE_FRAME}}
//! // {{INCLUDE_FOG}}
//! // {{INCLUDE_WBOIT}}
//! // {{INCLUDE_LIGHTING}}
//! // {{INCLUDE_SCENE}}
//! // {{INCLUDE_PICKING}}
//! ```
//!
//! `expand` substitutes the directive line with the corresponding source.
//!
//! `INCLUDE_LIGHTING` and `INCLUDE_FOG` both read `frame` from `INCLUDE_FRAME`.

const FRAME_WGSL: &str = include_str!("shaders/common/frame.wgsl");
/// View-space fog blending without global uniforms or binding requirements.
pub const FOG_CURVE_WGSL: &str = include_str!("shaders/common/fog_curve.wgsl");
const FOG_WGSL: &str = include_str!("shaders/common/fog.wgsl");
const SPHERE_IMPOSTOR_WGSL: &str = include_str!("shaders/common/sphere.wgsl");
const SPHERE_GEOMETRY_WGSL: &str = include_str!("shaders/common/sphere_geometry.wgsl");
const CAPSULE_WGSL: &str = include_str!("shaders/common/capsule.wgsl");
const LINE_CLIP_WGSL: &str = include_str!("shaders/common/line_clip.wgsl");
const LINE_NATIVE_COMMON_WGSL: &str = include_str!("shaders/common/line_native.wgsl");
const LINE_QUAD_WGSL: &str = include_str!("shaders/common/line_quad.wgsl");
const WBOIT_WGSL: &str = include_str!("shaders/common/wboit.wgsl");
const LIGHTING_WGSL: &str = include_str!("shaders/common/lighting.wgsl");
const SCENE_WGSL: &str = include_str!("shaders/common/scene.wgsl");
const PICKING_WGSL: &str = include_str!("shaders/picking/common.wgsl");
const STD_VERTEX_WGSL: &str = include_str!("shaders/common/std_vertex.wgsl");
const OCTAHEDRAL_WGSL: &str = include_str!("shaders/common/octahedral.wgsl");
const CULL_COMMON_WGSL: &str = include_str!("shaders/compute/cull_common.wgsl");

pub const SPHERE_WGSL: &str = include_str!("shaders/representations/sphere.wgsl");
pub const SPHERE_PICKING_WGSL: &str = include_str!("shaders/picking/sphere.wgsl");
pub const STICK_WGSL: &str = include_str!("shaders/representations/stick.wgsl");
pub const STICK_PICKING_WGSL: &str = include_str!("shaders/picking/stick.wgsl");
pub const LINE_NATIVE_WGSL: &str = include_str!("shaders/representations/line_native.wgsl");
pub const LINE_THIN_PICKING_WGSL: &str = include_str!("shaders/picking/line_thin.wgsl");
pub const LINE_NATIVE_PICKING_WGSL: &str = include_str!("shaders/picking/line_native.wgsl");
pub const LINE_WGSL: &str = include_str!("shaders/representations/line.wgsl");
pub const LINE_PICKING_WGSL: &str = include_str!("shaders/picking/line.wgsl");
pub const DOT_WGSL: &str = include_str!("shaders/representations/dot.wgsl");
pub const DOT_PICKING_WGSL: &str = include_str!("shaders/picking/dot.wgsl");
pub const MESH_WGSL: &str = include_str!("shaders/representations/mesh.wgsl");
pub const MAP_WGSL: &str = include_str!("shaders/representations/map.wgsl");
pub const STROKE_WGSL: &str = include_str!("shaders/representations/stroke.wgsl");
pub const STD_VERTEX_PICKING_WGSL: &str = include_str!("shaders/picking/std_vertex.wgsl");
pub const CARTOON_WGSL: &str = include_str!("shaders/representations/cartoon.wgsl");
pub const SURFACE_WGSL: &str = include_str!("shaders/representations/surface.wgsl");
pub const ELLIPSOID_WGSL: &str = include_str!("shaders/representations/ellipsoid.wgsl");
pub const ELLIPSOID_PICKING_WGSL: &str = include_str!("shaders/picking/ellipsoid.wgsl");
pub const WBOIT_COMPOSITE_WGSL: &str = include_str!("shaders/postprocess/wboit_composite.wgsl");
pub const SILHOUETTE_WGSL: &str = include_str!("shaders/postprocess/silhouette.wgsl");

// Run-aware extrusion kernel. Reads `ExtrudePoint[]` + `RunDescriptor[]`
// produced by `tessellation`, branches on `RunDescriptor.car_type`, emits
// `StdVertex` triangles per the per-CartoonType emission rules.
pub const TRIANGLE_EXPAND_WGSL: &str = include_str!("shaders/compute/triangle_expand.wgsl");
pub const CARTOON_EXTRUDE_WGSL: &str = include_str!("shaders/compute/cartoon_extrude.wgsl");

pub const BUILD_SPHERE_WGSL: &str = include_str!("shaders/compute/build_sphere.wgsl");
pub const SPHERE_LOD_COUNT_WGSL: &str = include_str!("shaders/compute/sphere_lod_count.wgsl");
pub const BUILD_STICK_WGSL: &str = include_str!("shaders/compute/build_stick.wgsl");
pub const STICK_LOD_COUNT_WGSL: &str = include_str!("shaders/compute/stick_lod_count.wgsl");
pub const BUILD_LINE_WGSL: &str = include_str!("shaders/compute/build_line.wgsl");
pub const BUILD_DOT_WGSL: &str = include_str!("shaders/compute/build_dot.wgsl");
pub const BUILD_ELLIPSOID_WGSL: &str = include_str!("shaders/compute/build_ellipsoid.wgsl");

pub const SURFACE_DENSITY_WGSL: &str = include_str!("shaders/compute/surface_density.wgsl");
pub const SURFACE_VDW_SDF_WGSL: &str = include_str!("shaders/compute/surface_vdw_sdf.wgsl");
pub const SURFACE_SES_MORPH_WGSL: &str = include_str!("shaders/compute/surface_ses_morph.wgsl");
pub(crate) const SURFACE_INDEX_WGSL: &str = include_str!("shaders/compute/surface_index.wgsl");
pub(crate) const SURFACE_INDEX_PREPARE_WGSL: &str =
    include_str!("shaders/compute/surface_index_prepare.wgsl");
pub(crate) const SURFACE_INDEX_REBASE_WGSL: &str =
    include_str!("shaders/compute/surface_index_rebase.wgsl");
pub(crate) const CARTOON_OCCLUSION_WGSL: &str =
    include_str!("shaders/compute/cartoon_occlusion.wgsl");
pub const SURFACE_MC_WGSL: &str = include_str!("shaders/compute/surface_mc.wgsl");
pub const RAY_BUFFER_TO_TEXTURE_WGSL: &str =
    include_str!("shaders/compute/ray_buffer_to_texture.wgsl");
pub const SSAO_WGSL: &str = include_str!("shaders/compute/ssao.wgsl");
pub const SSAO_BLUR_WGSL: &str = include_str!("shaders/compute/ssao_blur.wgsl");
pub const SSAO_COMPOSE_WGSL: &str = include_str!("shaders/postprocess/ssao_compose.wgsl");
pub const SMAA_WGSL: &str = include_str!("shaders/postprocess/smaa.wgsl");
pub const FXAA_WGSL: &str = include_str!("shaders/postprocess/fxaa.wgsl");
pub const MARKING_MASK_WGSL: &str = include_str!("shaders/postprocess/marking.wgsl");
pub const MARKING_COMPOSITE_WGSL: &str = include_str!("shaders/postprocess/marking_composite.wgsl");
pub const SELECTION_DOTS_WGSL: &str = include_str!("shaders/postprocess/selection_dots.wgsl");
pub const CULL_INSTANCES_WGSL: &str = include_str!("shaders/compute/cull_instances.wgsl");
pub const CULL_STICK_WGSL: &str = include_str!("shaders/compute/cull_stick.wgsl");
pub const CULL_LINE_WGSL: &str = include_str!("shaders/compute/cull_line.wgsl");
pub const CULL_DOT_WGSL: &str = include_str!("shaders/compute/cull_dot.wgsl");
pub const CULL_ELLIPSOID_WGSL: &str = include_str!("shaders/compute/cull_ellipsoid.wgsl");

/// Expand `{{INCLUDE_*}}` directives. Unknown directives pass through
/// unchanged so future additions don't silently break.
pub fn expand(src: &str) -> String {
    let cap = src.len()
        + FRAME_WGSL.len()
        + FOG_CURVE_WGSL.len()
        + FOG_WGSL.len()
        + WBOIT_WGSL.len()
        + LIGHTING_WGSL.len()
        + SCENE_WGSL.len();
    let mut out = String::with_capacity(cap);
    for line in src.lines() {
        let trimmed = line.trim();
        match trimmed {
            "// {{INCLUDE_FRAME}}" => {
                out.push_str(FRAME_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_FOG}}" => {
                out.push_str(FOG_CURVE_WGSL);
                out.push_str(FOG_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_SPHERE_IMPOSTOR}}" => {
                out.push_str(SPHERE_GEOMETRY_WGSL);
                out.push_str(SPHERE_IMPOSTOR_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_SPHERE_GEOMETRY}}" => {
                out.push_str(SPHERE_GEOMETRY_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_CAPSULE}}" => {
                out.push_str(CAPSULE_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_LINE_NATIVE}}" => {
                out.push_str(LINE_CLIP_WGSL);
                out.push_str(LINE_NATIVE_COMMON_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_LINE_QUAD}}" => {
                use crate::representations::line::{
                    LINE_PICK_MIN_HALF_WIDTH_PX, LINE_PICK_MIN_TEXEL_RADIUS,
                    LINE_VERTICES_PER_INSTANCE, LINE_VISUAL_MIN_HALF_WIDTH_PX,
                };
                use std::fmt::Write;
                writeln!(
                    out,
                    "const LINE_VERTS_PER_INSTANCE: u32 = {LINE_VERTICES_PER_INSTANCE}u;"
                )
                .expect("writing to String cannot fail");
                writeln!(
                    out,
                    "const LINE_PICK_MIN_HALF_WIDTH_PX: f32 = {LINE_PICK_MIN_HALF_WIDTH_PX:?};"
                )
                .expect("writing to String cannot fail");
                writeln!(
                    out,
                    "const LINE_VISUAL_MIN_HALF_WIDTH_PX: f32 = {LINE_VISUAL_MIN_HALF_WIDTH_PX:?};"
                )
                .expect("writing to String cannot fail");
                writeln!(
                    out,
                    "const LINE_PICK_MIN_TEXEL_RADIUS: f32 = {LINE_PICK_MIN_TEXEL_RADIUS:?};"
                )
                .expect("writing to String cannot fail");
                out.push_str(LINE_CLIP_WGSL);
                out.push_str(LINE_QUAD_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_WBOIT}}" => {
                out.push_str(WBOIT_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_LIGHTING}}" => {
                out.push_str(LIGHTING_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_SCENE}}" => {
                out.push_str(SCENE_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_PICKING_SCENE}}" => {
                out.push_str(&SCENE_WGSL.replace("@group(2)", "@group(3)"));
                out.push('\n');
            }
            "// {{INCLUDE_DOT_PICKING_SCENE}}" => {
                out.push_str(&SCENE_WGSL.replace("@group(2)", "@group(1)"));
                out.push('\n');
            }
            "// {{INCLUDE_PICKING}}" => {
                out.push_str(PICKING_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_STD_VERTEX}}" => {
                out.push_str(STD_VERTEX_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_OCTAHEDRAL}}" => {
                out.push_str(OCTAHEDRAL_WGSL);
                out.push('\n');
            }
            "// {{INCLUDE_CULL_COMMON}}" => {
                out.push_str(CULL_COMMON_WGSL);
                out.push('\n');
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_shader_contract_matches_host_topology_and_instance_layout() {
        use crate::representations::line::{LineInstance, LINE_VERTICES_PER_INSTANCE};
        for source in [
            LINE_WGSL,
            LINE_PICKING_WGSL,
            LINE_NATIVE_WGSL,
            LINE_NATIVE_PICKING_WGSL,
        ] {
            let module = naga::front::wgsl::parse_str(&expand(source)).unwrap();
            if source == LINE_WGSL || source == LINE_PICKING_WGSL {
                let constant = module
                    .constants
                    .iter()
                    .find(|(_, c)| c.name.as_deref() == Some("LINE_VERTS_PER_INSTANCE"))
                    .unwrap()
                    .1;
                let naga::Expression::Literal(naga::Literal::U32(vertices)) =
                    module.global_expressions[constant.init]
                else {
                    panic!("literal topology required")
                };
                assert_eq!(vertices, LINE_VERTICES_PER_INSTANCE);
            }
            let instance = module
                .types
                .iter()
                .find(|(_, t)| t.name.as_deref() == Some("LineInstance"))
                .unwrap()
                .1;
            let naga::TypeInner::Struct { members, span } = &instance.inner else {
                panic!("instance struct required")
            };
            assert_eq!(u64::from(*span), LineInstance::SIZE);
            for (member, attribute) in members.iter().zip(LineInstance::vertex_layout().attributes)
            {
                assert_eq!(u64::from(member.offset), attribute.offset);
                assert!(
                    matches!(member.binding, Some(naga::Binding::Location { location, .. }) if location == attribute.shader_location)
                );
            }
            assert_eq!(
                members.len(),
                LineInstance::vertex_layout().attributes.len()
            );
        }
    }

    #[test]
    fn expanded_wgsl_modules_parse_and_validate() {
        let modules = [
            ("patinae.sphere", SPHERE_WGSL),
            ("patinae.sphere_picking", SPHERE_PICKING_WGSL),
            ("patinae.sphere_lod_count", SPHERE_LOD_COUNT_WGSL),
            ("patinae.stick", STICK_WGSL),
            ("patinae.stick_picking", STICK_PICKING_WGSL),
            ("patinae.line", LINE_WGSL),
            ("patinae.line_picking", LINE_PICKING_WGSL),
            ("patinae.line_thin_picking", LINE_THIN_PICKING_WGSL),
            ("patinae.line_native", LINE_NATIVE_WGSL),
            ("patinae.line_native_picking", LINE_NATIVE_PICKING_WGSL),
            ("patinae.dot", DOT_WGSL),
            ("patinae.dot_picking", DOT_PICKING_WGSL),
            ("patinae.mesh", MESH_WGSL),
            ("patinae.map", MAP_WGSL),
            ("patinae.stroke", STROKE_WGSL),
            ("patinae.std_vertex_picking", STD_VERTEX_PICKING_WGSL),
            ("patinae.cartoon", CARTOON_WGSL),
            ("patinae.surface", SURFACE_WGSL),
            ("patinae.ellipsoid", ELLIPSOID_WGSL),
            ("patinae.ellipsoid_picking", ELLIPSOID_PICKING_WGSL),
            ("patinae.wboit_composite", WBOIT_COMPOSITE_WGSL),
            ("patinae.silhouette", SILHOUETTE_WGSL),
            ("patinae.cartoon_extrude", CARTOON_EXTRUDE_WGSL),
            ("patinae.triangle_expand", TRIANGLE_EXPAND_WGSL),
            ("patinae.build_sphere", BUILD_SPHERE_WGSL),
            ("patinae.build_stick", BUILD_STICK_WGSL),
            ("patinae.stick_lod_count", STICK_LOD_COUNT_WGSL),
            ("patinae.build_line", BUILD_LINE_WGSL),
            ("patinae.build_dot", BUILD_DOT_WGSL),
            ("patinae.build_ellipsoid", BUILD_ELLIPSOID_WGSL),
            ("patinae.surface_density", SURFACE_DENSITY_WGSL),
            ("patinae.surface_vdw_sdf", SURFACE_VDW_SDF_WGSL),
            ("patinae.surface_ses_morph", SURFACE_SES_MORPH_WGSL),
            ("patinae.surface_index", SURFACE_INDEX_WGSL),
            ("patinae.surface_index_prepare", SURFACE_INDEX_PREPARE_WGSL),
            ("patinae.surface_index_rebase", SURFACE_INDEX_REBASE_WGSL),
            ("patinae.cartoon_occlusion", CARTOON_OCCLUSION_WGSL),
            ("patinae.surface_mc", SURFACE_MC_WGSL),
            ("patinae.ray_buffer_to_texture", RAY_BUFFER_TO_TEXTURE_WGSL),
            ("patinae.ssao", SSAO_WGSL),
            ("patinae.ssao_blur", SSAO_BLUR_WGSL),
            ("patinae.ssao_compose", SSAO_COMPOSE_WGSL),
            ("patinae.fxaa", FXAA_WGSL),
            ("patinae.smaa", SMAA_WGSL),
            ("patinae.marking_mask", MARKING_MASK_WGSL),
            ("patinae.marking_composite", MARKING_COMPOSITE_WGSL),
            ("patinae.selection_dots", SELECTION_DOTS_WGSL),
            ("patinae.cull_instances", CULL_INSTANCES_WGSL),
            ("patinae.cull_stick", CULL_STICK_WGSL),
            ("patinae.cull_line", CULL_LINE_WGSL),
            ("patinae.cull_dot", CULL_DOT_WGSL),
            ("patinae.cull_ellipsoid", CULL_ELLIPSOID_WGSL),
        ];

        let mut failures = Vec::new();

        for (label, source) in modules {
            let expanded = expand(source);
            assert!(
                !expanded.contains("textureSampleCompare("),
                "{label}: use textureSampleCompareLevel in shared shaders; \
                 Chrome/Dawn rejects textureSampleCompare from non-uniform fragment control flow"
            );
            let module = match naga::front::wgsl::parse_str(&expanded) {
                Ok(module) => module,
                Err(err) => {
                    failures.push(format!(
                        "{label}: WGSL parse failed\n{}",
                        err.emit_to_string_with_path(&expanded, label)
                    ));
                    continue;
                }
            };

            for (_, ty) in module.types.iter() {
                if ty.name.as_deref() != Some("AtomGpu") {
                    continue;
                }
                let naga::TypeInner::Struct { ref members, span } = ty.inner else {
                    panic!("{label}: AtomGpu must be a struct");
                };
                assert_eq!(
                    span as usize,
                    std::mem::size_of::<crate::scene_store::AtomGpu>(),
                    "{label}: atom stride"
                );
                let expected = [
                    (
                        "vdw",
                        std::mem::offset_of!(crate::scene_store::AtomGpu, vdw),
                    ),
                    (
                        "repr_flags",
                        std::mem::offset_of!(crate::scene_store::AtomGpu, repr_flags),
                    ),
                    (
                        "alpha_pack_a",
                        std::mem::offset_of!(crate::scene_store::AtomGpu, alpha_pack_a),
                    ),
                    (
                        "alpha_pack_b",
                        std::mem::offset_of!(crate::scene_store::AtomGpu, alpha_pack_b),
                    ),
                ];
                assert_eq!(members.len(), expected.len(), "{label}: atom fields");
                for (member, (name, offset)) in members.iter().zip(expected) {
                    assert_eq!(member.name.as_deref(), Some(name), "{label}: atom field");
                    assert_eq!(member.offset as usize, offset, "{label}: {name} offset");
                }
            }

            let mut validator = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            );
            if let Err(err) = validator.validate(&module) {
                failures.push(format!("{label}: WGSL validation failed\n{err:#?}"));
            }
        }

        assert!(
            failures.is_empty(),
            "invalid expanded WGSL modules:\n{}",
            failures.join("\n\n")
        );
    }
}
