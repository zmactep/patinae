//! `FrameUniforms` builder from the host's `Session`. Mirrors the camera
//! / clip / light / fog math the live render path needs.

use lin_alg::f32::{Mat3, Mat4};
use patinae_color::{resolve_literal_color, NamedPalette};
use patinae_render::frame::{DepthRange, MAIN_DEPTH};
use patinae_render::{FrameUniforms, RenderState};
use patinae_settings::{Settings, ShadingMode};

use crate::camera::{Camera, Projection, SceneView};
use crate::session::Session;

const PROJECTION_INVERSE_EPSILON: f32 = 1.0e-8;

/// Column-major transforms for a single view and output size.
#[derive(Debug)]
pub struct CameraMatrices {
    pub view: [[f32; 4]; 4],
    pub proj: [[f32; 4]; 4],
    pub view_proj: [[f32; 4]; 4],
    pub view_inv: [[f32; 4]; 4],
    pub proj_inv: [[f32; 4]; 4],
}

impl CameraMatrices {
    /// Build matching forward and inverse transforms for the target depth range.
    pub fn from_view(
        scene_view: &SceneView,
        (width, height): (u32, u32),
        projection: Projection,
        depth: DepthRange,
    ) -> Self {
        let aspect = width.max(1) as f32 / height.max(1) as f32;
        let view = scene_view.view_matrix();
        let proj = match depth {
            DepthRange::Standard => scene_view.projection_matrix(aspect, projection),
            DepthRange::Reversed => scene_view.projection_matrix_reversed_depth(aspect, projection),
        };
        Self {
            view: (&view).into(),
            proj: (&proj).into(),
            view_inv: view_inverse_cols(&view),
            // Mat4::inverse does not preserve the perspective matrix's projective w row.
            proj_inv: projection_inverse_cols(&proj, projection)
                .unwrap_or_else(|| FrameUniforms::default().proj_inv),
            view_proj: (proj * view).into(),
        }
    }
}

fn view_inverse_cols(view: &Mat4) -> [[f32; 4]; 4] {
    // Mat4::inverse can report a singular matrix for exact quarter turns.
    // Invert the affine block explicitly: a rounded set_view rotation may
    // no longer be orthonormal, and its inverse also transforms the pan.
    let (x, y, z, t) = view.to_cols();
    let linear = Mat3::from_cols(x.xyz(), y.xyz(), z.xyz());
    let inverse = linear.inverse().unwrap_or_else(Mat3::new_identity);
    let (x, y, z) = inverse.to_cols();
    let eye = inverse * -t.xyz();
    [
        [x.x, x.y, x.z, 0.],
        [y.x, y.y, y.z, 0.],
        [z.x, z.y, z.z, 0.],
        [eye.x, eye.y, eye.z, 1.],
    ]
}

/// Apply the scene's lighting and screen-space effects to viewport and capture frames.
pub fn configure_frame_effects(state: &mut RenderState, settings: &Settings, named: &NamedPalette) {
    let common = &settings.shading.common;
    let ink = resolve_literal_color(common.silhouette_color, named, [0.0, 0.0, 0.0, 1.0]);
    state.set_silhouette(common.silhouettes, common.silhouette_width, ink);

    let full = &settings.shading.full;
    state.set_shadows(
        settings.shading.mode == ShadingMode::Full,
        full.shadow_map_size.max(64) as u32,
        full.shadow_bias,
        full.shadow_intensity,
        full.shadow_pcf.max(1) as u32,
    );

    let ssao = &settings.ssao;
    if settings.shading.mode == ShadingMode::Skripkin {
        let skripkin = &settings.shading.skripkin;
        state.set_ssao(false, ssao.radius, ssao.intensity, ssao.bias);
        state.set_skripkin_ao(
            true,
            skripkin.directions.max(1) as u32,
            skripkin.map_size.max(32) as u32,
            skripkin.bias,
            skripkin.intensity,
        );
    } else {
        state.set_skripkin_ao(false, 1, 32, 0.0, 0.0);
        state.set_ssao(ssao.enabled, ssao.radius, ssao.intensity, ssao.bias);
    }
    state.set_raster_antialias(settings.raster.antialias);
}

/// Build `patinae_render::FrameUniforms` from the host's `Session`.
/// `clear_color` is used as the fog tint when depth-cue / fog are on.
pub fn frame_uniforms_from_session(
    session: &Session,
    viewport_size: (u32, u32),
    clear_color: [f32; 3],
) -> FrameUniforms {
    frame_uniforms_from_camera(
        &session.camera,
        &session.settings,
        viewport_size,
        clear_color,
    )
}

/// Fog parameters for the current view and column-major projection.
/// Each renderer controls whether it enables the effect.
pub fn fog_parameters(
    view: &SceneView,
    projection: &[[f32; 4]; 4],
    settings: &Settings,
) -> [f32; 4] {
    let common = &settings.shading.common;
    let distance = view.position.z;
    // At the pivot z = -distance. Its clip-space w is distance for perspective
    // and 1 for orthographic, independent of the depth range and clip slab.
    let clip_w = projection[3][3] - distance * projection[2][3];
    let half_height = clip_w / projection[1][1];
    if common.fog > 0.0
        && common.fog_start < 1.0
        && distance > 0.0
        && half_height.is_finite()
        && half_height > 0.0
    {
        [
            distance,
            half_height,
            common.fog.min(1.0),
            common.fog_start.max(0.0),
        ]
    } else {
        FrameUniforms::default().fog
    }
}

/// Build `patinae_render::FrameUniforms` from an explicit camera + settings pair.
/// This is used by capture paths that render a different target size without
/// mutating the public camera projection state.
pub fn frame_uniforms_from_camera(
    camera: &Camera,
    settings: &Settings,
    viewport_size: (u32, u32),
    clear_color: [f32; 3],
) -> FrameUniforms {
    let scene_view = camera.current_view();
    let matrices = CameraMatrices::from_view(
        &scene_view,
        viewport_size,
        Projection::from_settings(settings),
        MAIN_DEPTH,
    );
    let mut u = FrameUniforms {
        view: matrices.view,
        proj: matrices.proj,
        view_proj: matrices.view_proj,
        view_inv: matrices.view_inv,
        proj_inv: matrices.proj_inv,
        ..FrameUniforms::default()
    };
    u.set_viewport(viewport_size.0, viewport_size.1);

    // Lights live in view space and stay attached to the camera.
    // Direction vectors point _toward_ the light; the lighting shader
    // negates to get the from-fragment-to-light direction. We just
    // normalise the host-supplied vectors here.
    let classic = &settings.shading.classic;
    upload_light_directions(
        &mut u,
        [
            classic.light,
            classic.light2,
            classic.light3,
            classic.light4,
            classic.light5,
            classic.light6,
            classic.light7,
            classic.light8,
            classic.light9,
        ],
    );
    apply_shading_settings(settings, &mut u);

    u.clip[0] = scene_view.clip_front;
    u.clip[1] = scene_view.clip_back;
    u.clip[2] = patinae_render::frame::PICKING_SCALE;
    // The rotation pivot follows the subject across zooms. Moving either
    // clipping plane must not change the blend of surviving layers.
    u.set_scene_max_depth(scene_view.position.z.abs());

    if settings.shading.common.depth_cue {
        u.fog = fog_parameters(&scene_view, &u.proj, settings);
        u.fog_color = [clear_color[0], clear_color[1], clear_color[2], 0.0];
    }

    u
}

fn upload_light_directions(u: &mut FrameUniforms, lights: [[f32; 3]; 9]) {
    for (i, dir) in lights.iter().enumerate() {
        let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2])
            .sqrt()
            .max(1e-6);
        u.light_dirs[i] = [dir[0] / len, dir[1] / len, dir[2] / len, 0.0];
    }
}

fn apply_shading_settings(settings: &Settings, u: &mut FrameUniforms) {
    match settings.shading.mode {
        ShadingMode::Classic | ShadingMode::Full => {
            let classic = &settings.shading.classic;
            u.light_intensity = [
                classic.ambient,
                classic.direct,
                classic.reflect,
                classic.specular,
            ];
            u.light_spec = [
                classic.shininess,
                classic.spec_direct,
                classic.spec_direct_power,
                0.0,
            ];
            u.light_counts = [
                classic.light_count as f32,
                classic.spec_count as f32,
                0.0,
                0.0,
            ];
        }
        ShadingMode::Skripkin => {
            let skripkin = &settings.shading.skripkin;
            u.light_intensity = [skripkin.ambient, 0.0, 0.0, 0.0];
            u.light_spec = [
                skripkin.shininess,
                skripkin.specular,
                skripkin.shininess,
                0.0,
            ];
            u.light_counts = [1.0, 0.0, 0.0, 0.0];
        }
    }
}

fn projection_inverse_cols(projection: &Mat4, kind: Projection) -> Option<[[f32; 4]; 4]> {
    let d = projection.data;
    match kind {
        Projection::Perspective => {
            let scale_x = d[0];
            let scale_y = d[5];
            let depth_scale = d[10];
            let depth_offset = d[14];
            if scale_x.abs() <= PROJECTION_INVERSE_EPSILON
                || scale_y.abs() <= PROJECTION_INVERSE_EPSILON
                || depth_offset.abs() <= PROJECTION_INVERSE_EPSILON
            {
                return None;
            }
            Some([
                [scale_x.recip(), 0.0, 0.0, 0.0],
                [0.0, scale_y.recip(), 0.0, 0.0],
                [0.0, 0.0, 0.0, depth_offset.recip()],
                [0.0, 0.0, -1.0, depth_scale / depth_offset],
            ])
        }
        Projection::Orthographic => {
            let scale_x = d[0];
            let scale_y = d[5];
            let scale_z = d[10];
            if scale_x.abs() <= PROJECTION_INVERSE_EPSILON
                || scale_y.abs() <= PROJECTION_INVERSE_EPSILON
                || scale_z.abs() <= PROJECTION_INVERSE_EPSILON
            {
                return None;
            }
            Some([
                [scale_x.recip(), 0.0, 0.0, 0.0],
                [0.0, scale_y.recip(), 0.0, 0.0],
                [0.0, 0.0, scale_z.recip(), 0.0],
                [-d[12] / scale_x, -d[13] / scale_y, -d[14] / scale_z, 1.0],
            ])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unproject_center_depth(proj_inv: [[f32; 4]; 4], depth: f32) -> [f32; 3] {
        let homogeneous = [
            proj_inv[2][0] * depth + proj_inv[3][0],
            proj_inv[2][1] * depth + proj_inv[3][1],
            proj_inv[2][2] * depth + proj_inv[3][2],
            proj_inv[2][3] * depth + proj_inv[3][3],
        ];
        assert!(
            homogeneous[3].abs() > 1.0e-6,
            "projection inverse produced a point at infinity: {homogeneous:?}"
        );
        [
            homogeneous[0] / homogeneous[3],
            homogeneous[1] / homogeneous[3],
            homogeneous[2] / homogeneous[3],
        ]
    }

    #[test]
    fn skripkin_mode_writes_ambient_ao_lighting_uniforms() {
        let mut settings = Settings::default();
        settings.shading.mode = ShadingMode::Skripkin;
        settings.shading.skripkin.ambient = 0.31;
        settings.shading.skripkin.specular = 0.42;
        settings.shading.skripkin.shininess = 73.0;

        let mut uniforms = FrameUniforms::default();
        apply_shading_settings(&settings, &mut uniforms);

        assert_eq!(uniforms.light_intensity, [0.31, 0.0, 0.0, 0.0]);
        assert_eq!(uniforms.light_spec, [73.0, 0.42, 73.0, 0.0]);
        assert_eq!(uniforms.light_counts, [1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn skripkin_defaults_are_material_color_plus_ao() {
        let mut settings = Settings::default();
        settings.shading.mode = ShadingMode::Skripkin;

        let mut uniforms = FrameUniforms::default();
        apply_shading_settings(&settings, &mut uniforms);

        assert_eq!(uniforms.light_intensity, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(uniforms.light_spec, [55.0, 0.0, 55.0, 0.0]);
        assert_eq!(uniforms.light_counts, [1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn orthoscopic_setting_selects_orthographic_projection() {
        let camera = Camera::new();
        let mut settings = Settings::default();
        let perspective = frame_uniforms_from_camera(&camera, &settings, (512, 512), [0.0; 3]);

        settings.ui.orthoscopic = true;
        let ortho = frame_uniforms_from_camera(&camera, &settings, (512, 512), [0.0; 3]);
        let expected = CameraMatrices::from_view(
            &camera.current_view(),
            (512, 512),
            Projection::Orthographic,
            MAIN_DEPTH,
        );

        assert_ne!(perspective.proj, ortho.proj);
        assert_eq!(ortho.proj, expected.proj);
    }

    #[test]
    fn projection_inverse_reconstructs_perspective_and_orthographic_clip_planes() {
        let camera = Camera::new();
        let view = camera.current_view();

        for orthoscopic in [false, true] {
            let mut settings = Settings::default();
            settings.ui.orthoscopic = orthoscopic;
            let uniforms = frame_uniforms_from_camera(&camera, &settings, (512, 512), [0.0; 3]);

            let near = unproject_center_depth(uniforms.proj_inv, MAIN_DEPTH.near());
            let far = unproject_center_depth(uniforms.proj_inv, MAIN_DEPTH.far());

            assert!(near[0].abs() < 1.0e-5);
            assert!(near[1].abs() < 1.0e-5);
            assert!((near[2] + view.clip_front).abs() < 1.0e-3);
            assert!((far[2] + view.clip_back).abs() < view.clip_back * 1.0e-3);
        }
    }
}

#[cfg(test)]
fn center_depth(uniforms: &FrameUniforms, view_z: f32) -> f32 {
    let p = uniforms.proj;
    let z = p[2][2] * view_z + p[3][2];
    let w = p[2][3] * view_z + p[3][3];
    z / w
}

#[test]
fn frame_inverts_exact_quarter_turns_and_rounded_views_with_translation() {
    use lin_alg::f32::Vec3;

    let mut camera = Camera::new();
    for scale in [1.0, 0.99997] {
        let view = camera.view_mut();
        view.rotation = Mat4::from([
            [1., 0., 0., 0.],
            [0., 0., scale, 0.],
            [0., -scale, 0., 0.],
            [0., 0., 0., 1.],
        ]);
        view.position = Vec3::new(1.75, -1.25, 145.);
        view.origin = Vec3::new(10., 10., 6.);
        let frame = frame_uniforms_from_camera(&camera, &Settings::default(), (400, 600), [0.; 3]);
        let product = Mat4::from(frame.view) * Mat4::from(frame.view_inv);
        for (actual, expected) in product.data.into_iter().zip(Mat4::new_identity().data) {
            assert!(
                (actual - expected).abs() < 2e-5,
                "view * inverse: {product:?}"
            );
        }
    }
}

#[test]
fn main_frame_depth_separates_close_surfaces_with_tiny_near_plane() {
    // 3J3Q-like slab after widening with the wheel: the near plane clamps
    // to 0.01 while the far plane lies beyond the far capsid wall.
    let mut camera = Camera::new();
    let view = camera.view_mut();
    view.clip_front = 0.01;
    view.clip_back = 1400.0;
    for orthoscopic in [false, true] {
        let mut settings = Settings::default();
        settings.ui.orthoscopic = orthoscopic;
        let uniforms = frame_uniforms_from_camera(&camera, &settings, (512, 512), [0.0; 3]);
        assert_eq!(
            uniforms.depth_range,
            [MAIN_DEPTH.near(), MAIN_DEPTH.far(), 0.0, 0.0]
        );
        assert!((center_depth(&uniforms, -0.01) - MAIN_DEPTH.near()).abs() < 1.0e-5);
        assert!((center_depth(&uniforms, -1400.0) - MAIN_DEPTH.far()).abs() < 1.0e-5);

        // Sphere intersections at 165 A must resolve 0.002 A in depth.
        let mut previous = center_depth(&uniforms, -165.0);
        for step in 1..=10 {
            let depth = center_depth(&uniforms, -165.0 - 0.002 * step as f32);
            assert!(
                depth < previous,
                "orthoscopic={orthoscopic}: depth did not decrease at step {step}"
            );
            previous = depth;
        }
    }
}

#[test]
fn automatic_clip_keeps_transparency_weights_independent_of_clip_and_fog() {
    let mut camera = Camera::new();
    let mut settings = Settings::default();
    for ortho in [false, true] {
        settings.ui.orthoscopic = ortho;
        let scale = |camera: &Camera, settings: &Settings| {
            frame_uniforms_from_camera(camera, settings, (640, 480), [0.; 3]).clip[3]
        };
        camera.view_mut().position.z = 10.;
        settings.shading.common.depth_cue = false;
        camera.set_clip_planes(4., 16.);
        let initial = scale(&camera, &settings);
        camera.set_clip_planes(0.1, 312.);
        assert_eq!(scale(&camera, &settings), initial);
        settings.shading.common.depth_cue = true;
        assert_eq!(scale(&camera, &settings), initial);
        camera.view_mut().position.z *= 2.;
        assert_eq!(scale(&camera, &settings), 2. * initial);
    }
}

#[test]
fn fog_tracks_the_view_without_following_clip_planes() {
    let mut camera = Camera::new();
    let mut settings = Settings::default();
    settings.shading.common.fog = 0.7;
    camera.view_mut().position.z = 50.0;
    camera.set_fov(60.0);
    for ortho in [false, true] {
        settings.ui.orthoscopic = ortho;
        camera.set_clip_planes(35., 65.);
        let narrow = frame_uniforms_from_camera(&camera, &settings, (640, 480), [1.; 3]);
        camera.set_clip_planes(5., 95.);
        let wide = frame_uniforms_from_camera(&camera, &settings, (640, 480), [1.; 3]);
        assert_ne!(narrow.clip, wide.clip);
        assert_eq!(narrow.fog, wide.fog);
        let view = camera.current_view();
        let standard = view.projection_matrix(4. / 3., Projection::from_settings(&settings));
        settings.shading.common.depth_cue = false;
        assert_eq!(fog_parameters(&view, &standard.into(), &settings), wide.fog);
        settings.shading.common.depth_cue = true;
        let [pivot, half_height, amount, start] = wide.fog;
        assert_eq!(pivot, 50.);
        assert!((half_height - 50. / 3_f32.sqrt()).abs() < 1e-5);
        assert_eq!((amount, start), (0.7, settings.shading.common.fog_start));
        assert_eq!(wide.fog_color, [1., 1., 1., 0.]);
    }
}

#[test]
fn fog_disabled_does_not_leave_a_second_depth_cue() {
    let camera = Camera::new();
    let mut settings = Settings::default();
    for (enabled, amount, start) in [(false, 1., 0.), (true, 0., 0.), (true, 1., 1.)] {
        settings.shading.common.depth_cue = enabled;
        settings.shading.common.fog = amount;
        settings.shading.common.fog_start = start;
        let frame = frame_uniforms_from_camera(&camera, &settings, (640, 480), [1.; 3]);
        assert_eq!(frame.fog[2], 0.);
        assert_eq!(frame.light_spec[3], 0.);
    }
}
