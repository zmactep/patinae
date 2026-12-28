//! Camera and view management
//!
//! This module provides the camera system, including:
//! - [`SceneView`]: 25-value view state (PSE format compatible)
//! - [`Camera`]: Interactive camera controller
//! - [`CameraAnimation`]: Smooth transitions between views

use lin_alg::f32::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::f32::consts::PI;

/// Camera projection mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Projection {
    /// Perspective projection with depth foreshortening
    #[default]
    Perspective,
    /// Orthographic projection (no depth foreshortening)
    Orthographic,
}

impl Projection {
    /// Resolve the frame projection from the current orthoscopic setting.
    pub fn from_settings(settings: &patinae_settings::Settings) -> Self {
        if settings.ui.orthoscopic {
            Self::Orthographic
        } else {
            Self::Perspective
        }
    }
}

/// 25-value view state (PSE format compatible)
///
/// Stored as a flat array of 25 floats:
/// - [0..16]: 4x4 rotation matrix (column-major)
/// - `[16..19]`: Position (camera position relative to origin)
/// - `[19..22]`: Origin (center of rotation in model space)
/// - `[22]`: Front clipping plane distance
/// - `[23]`: Back clipping plane distance
/// - `[24]`: Field of view (degrees)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneView {
    /// Rotation matrix (model -> camera), 4x4 stored as column-major
    #[serde(with = "crate::serde_helpers::mat4_serde")]
    pub rotation: Mat4,
    /// Camera position relative to origin (distance along z-axis typically)
    #[serde(with = "crate::serde_helpers::vec3_serde")]
    pub position: Vec3,
    /// Origin (center of rotation in model space)
    #[serde(with = "crate::serde_helpers::vec3_serde")]
    pub origin: Vec3,
    /// Front clipping plane distance
    pub clip_front: f32,
    /// Back clipping plane distance
    pub clip_back: f32,
    /// Field of view (degrees)
    pub fov: f32,
}

impl Default for SceneView {
    fn default() -> Self {
        Self {
            rotation: Mat4::new_identity(),
            position: Vec3::new(0.0, 0.0, 50.0), // Positive z: camera offset from origin in view space
            origin: Vec3::new(0.0, 0.0, 0.0),
            clip_front: 0.1,
            clip_back: 1000.0,
            fov: 14.0, // default FOV
        }
    }
}

impl SceneView {
    /// Create a new default view
    pub fn new() -> Self {
        Self::default()
    }

    /// Convert to PSE-compatible 25-float array
    pub fn to_pymol_array(&self) -> [f32; 25] {
        let mut arr = [0.0f32; 25];

        // Copy rotation matrix (column-major)
        arr[..16].copy_from_slice(&self.rotation.data);

        // Position
        arr[16] = self.position.x;
        arr[17] = self.position.y;
        arr[18] = self.position.z;

        // Origin
        arr[19] = self.origin.x;
        arr[20] = self.origin.y;
        arr[21] = self.origin.z;

        // Clipping and FOV
        arr[22] = self.clip_front;
        arr[23] = self.clip_back;
        arr[24] = self.fov;

        arr
    }

    /// Create from PSE 25-float array
    pub fn from_pymol_array(arr: &[f32; 25]) -> Self {
        // Convert flat [f32; 16] to [[f32; 4]; 4] (column-major)
        let rotation_data: [[f32; 4]; 4] = [
            [arr[0], arr[1], arr[2], arr[3]],
            [arr[4], arr[5], arr[6], arr[7]],
            [arr[8], arr[9], arr[10], arr[11]],
            [arr[12], arr[13], arr[14], arr[15]],
        ];

        Self {
            rotation: Mat4::from(rotation_data),
            position: Vec3::new(arr[16], arr[17], arr[18]),
            origin: Vec3::new(arr[19], arr[20], arr[21]),
            clip_front: arr[22],
            clip_back: arr[23],
            fov: arr[24],
        }
    }

    /// Compute the view matrix
    ///
    /// The view matrix transforms from world space to camera space.
    pub fn view_matrix(&self) -> Mat4 {
        // Create translation to origin
        let translate_to_origin = Mat4::new_translation(-self.origin);

        // Create translation for camera position
        let translate_position = Mat4::new_translation(-self.position);

        // View = position_translate * rotation * origin_translate
        translate_position * self.rotation.clone() * translate_to_origin
    }

    /// Compute the projection matrix
    pub fn projection_matrix(&self, aspect: f32, projection: Projection) -> Mat4 {
        self.projection(aspect, projection, false)
    }

    /// Compute the projection matrix with reversed depth: near → 1, far → 0.
    ///
    /// Clip planes and extent match [`Self::projection_matrix`]. Reversed depth
    /// keeps f32 depth resolution proportional to distance, so a depth buffer
    /// still separates close surfaces when the near plane approaches zero.
    pub fn projection_matrix_reversed_depth(&self, aspect: f32, projection: Projection) -> Mat4 {
        self.projection(aspect, projection, true)
    }

    fn projection(&self, aspect: f32, projection: Projection, reversed_depth: bool) -> Mat4 {
        match projection {
            Projection::Perspective => perspective_matrix(
                self.fov,
                aspect,
                self.clip_front,
                self.clip_back,
                reversed_depth,
            ),
            Projection::Orthographic => {
                // For orthographic, use the z-distance to determine the view size
                let distance = self.position.z.abs();
                let half_height = distance * (self.fov * PI / 360.0).tan();
                let half_width = half_height * aspect;
                orthographic_matrix(
                    -half_width,
                    half_width,
                    -half_height,
                    half_height,
                    self.clip_front,
                    self.clip_back,
                    reversed_depth,
                )
            }
        }
    }

    /// Get the camera position in world space
    pub fn world_position(&self) -> Vec3 {
        // Camera position is origin - rotation^T * position
        if let Some(rot_inv) = self.rotation.inverse() {
            let pos = Vec3::new(
                rot_inv.data[0] * self.position.x
                    + rot_inv.data[4] * self.position.y
                    + rot_inv.data[8] * self.position.z,
                rot_inv.data[1] * self.position.x
                    + rot_inv.data[5] * self.position.y
                    + rot_inv.data[9] * self.position.z,
                rot_inv.data[2] * self.position.x
                    + rot_inv.data[6] * self.position.y
                    + rot_inv.data[10] * self.position.z,
            );
            self.origin - pos
        } else {
            self.origin - self.position
        }
    }
}

/// Animation state for smooth camera transitions
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraAnimation {
    /// Starting view
    pub start: SceneView,
    /// Target view
    pub target: SceneView,
    /// Animation duration in seconds
    pub duration: f32,
    /// Current elapsed time
    pub elapsed: f32,
}

impl CameraAnimation {
    /// Create a new animation
    pub fn new(start: SceneView, target: SceneView, duration: f32) -> Self {
        Self {
            start,
            target,
            duration,
            elapsed: 0.0,
        }
    }

    /// Update the animation, returns true if still animating
    pub fn update(&mut self, dt: f32) -> bool {
        self.elapsed += dt;
        self.elapsed < self.duration
    }

    /// Get the interpolation factor (0.0 to 1.0)
    pub fn progress(&self) -> f32 {
        (self.elapsed / self.duration).clamp(0.0, 1.0)
    }

    /// Get the current interpolated view
    pub fn current_view(&self) -> SceneView {
        let t = smooth_step(self.progress());

        // Interpolate position
        let position = lerp_vec3(&self.start.position, &self.target.position, t);

        // Interpolate origin
        let origin = lerp_vec3(&self.start.origin, &self.target.origin, t);

        // Interpolate rotation using SLERP-like behavior via matrices
        let rotation = slerp_rotation(&self.start.rotation, &self.target.rotation, t);

        // Interpolate scalars
        let clip_front = lerp(self.start.clip_front, self.target.clip_front, t);
        let clip_back = lerp(self.start.clip_back, self.target.clip_back, t);
        let fov = lerp(self.start.fov, self.target.fov, t);

        SceneView {
            rotation,
            position,
            origin,
            clip_front,
            clip_back,
            fov,
        }
    }
}

/// Interactive camera controller
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Camera {
    /// Current view state
    view: SceneView,
    /// Projection mode
    projection: Projection,
    /// Optional animation in progress
    animation: Option<CameraAnimation>,
    /// Physical projection aspect, also stored in existing session files.
    aspect: f32,
    /// Physical size supplied by the receiving host.
    #[serde(skip)]
    host_viewport: Option<(u32, u32)>,
    /// The viewport command overrides framing and capture, never the live projection.
    #[serde(skip)]
    framing_override: Option<(u32, u32)>,
    /// Host without an animation clock applies transitions at submission.
    #[serde(skip)]
    immediate_transitions: bool,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            view: SceneView::default(),
            projection: Projection::Perspective,
            animation: None,
            aspect: 1.0,
            host_viewport: None,
            framing_override: None,
            immediate_transitions: false,
        }
    }
}

impl Camera {
    const FIT_NEAR: f32 = 0.1;
    const MIN_NEAR: f32 = 0.01;

    /// Create a new camera with default settings
    pub fn new() -> Self {
        Self::default()
    }

    /// Select how this host applies camera transitions. Batch hosts have no
    /// presentation clock, so a command following an animated recall needs
    /// to observe the destination view immediately.
    pub fn set_immediate_transitions(&mut self, immediate: bool) {
        self.immediate_transitions = immediate;
        if immediate {
            if let Some(animation) = self.animation.take() {
                self.view = animation.target;
            }
        }
    }

    /// Reapply presentation state supplied by the receiving host when a scene
    /// replaces the camera, including deliveries outside the render loop.
    pub(crate) fn inherit_host_state(&mut self, previous: &Self) {
        self.host_viewport = previous.host_viewport;
        self.framing_override = previous.framing_override;
        if self.host_viewport.is_some() {
            self.aspect = previous.aspect;
        }
        self.set_immediate_transitions(previous.immediate_transitions);
    }

    /// Reset the view and projection while keeping the host's viewport and clock policy.
    pub(crate) fn reset_pose(&mut self) {
        self.view = SceneView::default();
        self.projection = Projection::Perspective;
        self.animation = None;
    }

    /// Get the current view
    pub fn view(&self) -> &SceneView {
        &self.view
    }

    /// Get mutable access to the view
    pub fn view_mut(&mut self) -> &mut SceneView {
        self.animation = None; // Cancel any animation
        &mut self.view
    }

    /// Set the view directly
    pub fn set_view(&mut self, view: SceneView) {
        self.animation = None;
        self.view = view;
    }

    /// Get the projection mode
    pub fn projection(&self) -> Projection {
        self.projection
    }

    /// Set the projection mode
    pub fn set_projection(&mut self, projection: Projection) {
        self.projection = projection;
    }

    /// Toggle between perspective and orthographic
    pub fn toggle_projection(&mut self) {
        self.projection = match self.projection {
            Projection::Perspective => Projection::Orthographic,
            Projection::Orthographic => Projection::Perspective,
        };
    }

    /// Get the aspect ratio
    pub fn aspect(&self) -> f32 {
        self.aspect
    }

    /// Set the projection aspect ratio.
    pub fn set_aspect(&mut self, aspect: f32) {
        self.aspect = aspect;
    }

    /// Bind the live projection to the host's physical pixel dimensions.
    pub fn resize_viewport(&mut self, width: u32, height: u32) {
        let size = (width.max(1), height.max(1));
        self.host_viewport = Some(size);
        self.aspect = viewport_aspect(size);
    }

    /// Return the viewport for fitting and default captures, if known.
    pub fn framing_viewport(&self) -> Option<(u32, u32)> {
        self.framing_override.or(self.host_viewport)
    }

    fn framing_aspect(&self) -> f32 {
        self.framing_viewport().map_or(self.aspect, viewport_aspect)
    }

    pub(crate) fn framing_matrix(&self, projection: Projection) -> Mat4 {
        self.view
            .projection_matrix(self.framing_aspect(), projection)
            * self.view.view_matrix()
    }

    pub(crate) fn set_framing_viewport(&mut self, width: u32, height: u32) -> bool {
        let size = (width.max(1), height.max(1));
        self.framing_override.replace(size) != Some(size)
    }

    /// Get the view matrix
    pub fn view_matrix(&self) -> Mat4 {
        let view = if let Some(anim) = &self.animation {
            anim.current_view()
        } else {
            self.view.clone()
        };
        view.view_matrix()
    }

    /// Get the projection matrix
    pub fn projection_matrix(&self) -> Mat4 {
        self.projection_matrix_for_aspect(self.aspect)
    }

    /// Get the projection matrix for a given aspect ratio (without mutating the camera).
    pub fn projection_matrix_for_aspect(&self, aspect: f32) -> Mat4 {
        let view = if let Some(anim) = &self.animation {
            anim.current_view()
        } else {
            self.view.clone()
        };
        view.projection_matrix(aspect, self.projection)
    }

    /// Rotate the camera by axis-angle
    ///
    /// `axis` should be normalized, `angle` is in radians.
    pub fn rotate(&mut self, axis: Vec3, angle: f32) {
        self.animation = None;
        let rotation = axis_angle_to_matrix(&axis, angle);
        self.view.rotation = rotation * self.view.rotation.clone();
    }

    /// Rotate around the X axis (pitch)
    pub fn rotate_x(&mut self, angle: f32) {
        self.rotate(Vec3::new(1.0, 0.0, 0.0), angle);
    }

    /// Rotate around the Y axis (yaw)
    pub fn rotate_y(&mut self, angle: f32) {
        self.rotate(Vec3::new(0.0, 1.0, 0.0), angle);
    }

    /// Rotate around the Z axis (roll)
    pub fn rotate_z(&mut self, angle: f32) {
        self.rotate(Vec3::new(0.0, 0.0, 1.0), angle);
    }

    /// Translate the camera (pan)
    ///
    /// Translation is applied in camera space.
    pub fn translate(&mut self, delta: Vec3) {
        self.animation = None;
        // Transform delta from camera space to world space using R^T.
        // For orthogonal rotation matrices R^-1 = R^T, so we use the transpose
        // directly instead of calling inverse(). This avoids lin_alg's inverse()
        // which can return None or a scaled result after numerical drift from
        // accumulated rotation multiplications.
        // Column-major layout: R^T * v uses R.data[i*4 + j] for row i, col j.
        let r = &self.view.rotation;
        let world_delta = Vec3::new(
            r.data[0] * delta.x + r.data[1] * delta.y + r.data[2] * delta.z,
            r.data[4] * delta.x + r.data[5] * delta.y + r.data[6] * delta.z,
            r.data[8] * delta.x + r.data[9] * delta.y + r.data[10] * delta.z,
        );
        self.view.origin += world_delta;
    }

    /// Zoom by changing the camera distance
    ///
    /// Positive factor zooms in, negative zooms out.
    /// Clipping planes scale proportionally but stay centered on the new
    /// camera distance, with a minimum half-width to prevent clipping.
    pub fn zoom(&mut self, factor: f32) {
        self.animation = None;
        let old_distance = self.view.position.z;
        let new_distance = (old_distance * (1.0 - factor * 0.1)).max(1.0);

        let (_, half) = self.slab();
        self.view.position.z = new_distance;
        if old_distance > 0.0 {
            self.set_zoom_clip(half * (new_distance / old_distance), Self::MIN_NEAR);
        }
    }

    /// Zoom by changing the field of view
    pub fn zoom_fov(&mut self, delta: f32) {
        self.animation = None;
        self.view.fov = (self.view.fov + delta).clamp(1.0, 179.0);
    }

    /// Compute world-space units per pixel at the origin depth.
    ///
    /// Standard perspective projection: depth * 2*tan(fov/2) / viewport_height.
    pub fn screen_vertex_scale(&self, viewport_height: f32) -> f32 {
        let depth = self.view.position.z;
        let fov_rad = self.view.fov.to_radians();
        depth * 2.0 * (fov_rad / 2.0).tan() / viewport_height
    }

    /// Center the camera on a point
    pub fn center_on(&mut self, point: Vec3) {
        self.animation = None;
        self.view.origin = point;
    }

    /// Reset the camera to default orientation
    pub fn reset_orientation(&mut self) {
        self.animation = None;
        self.view.rotation = Mat4::new_identity();
    }

    /// Reset the camera to view all (requires bounding box).
    /// Resets rotation to identity.
    pub fn reset_view(&mut self, bbox_min: Vec3, bbox_max: Vec3) {
        self.zoom_to(bbox_min, bbox_max, 0.0);
        self.view.rotation = Mat4::new_identity();
    }

    /// Zoom to fit the bounding box while preserving the current rotation.
    ///
    /// `buffer` expands the bounding box by this many angstroms in each direction.
    pub fn zoom_to(&mut self, bbox_min: Vec3, bbox_max: Vec3, buffer: f32) {
        let center = Vec3::new(
            (bbox_min.x + bbox_max.x) * 0.5,
            (bbox_min.y + bbox_max.y) * 0.5,
            (bbox_min.z + bbox_max.z) * 0.5,
        );
        let extent = Vec3::new(
            (bbox_max.x - bbox_min.x) + buffer * 2.0,
            (bbox_max.y - bbox_min.y) + buffer * 2.0,
            (bbox_max.z - bbox_min.z) + buffer * 2.0,
        );
        let radius = (extent.x * extent.x + extent.y * extent.y + extent.z * extent.z).sqrt() * 0.5;
        self.apply_zoom(center, radius);
    }

    /// Zoom to fit a sphere defined by center and radius (used for `complete=1` mode).
    ///
    /// `buffer` is added to the radius.
    pub fn zoom_to_sphere(&mut self, center: Vec3, radius: f32, buffer: f32) {
        self.apply_zoom(center, radius + buffer);
    }

    /// Shared zoom logic: positions camera to frame a sphere of given radius at center.
    fn apply_zoom(&mut self, center: Vec3, radius: f32) {
        self.animation = None;
        self.view.origin = center;

        // The narrower pair of frustum planes must be tangent to the sphere.
        let aspect = self.framing_aspect();
        let half_y = (self.view.fov * PI / 180.0) * 0.5;
        let half_angle = if aspect < 1.0 {
            (aspect * half_y.tan()).atan()
        } else {
            half_y
        };
        let distance = (radius / half_angle.sin()).max(10.0);
        self.view.position = Vec3::new(0.0, 0.0, distance);

        self.set_zoom_clip(radius, Self::FIT_NEAR);
    }

    /// Preserve the fit's minimum depth interval when adding surrounding geometry.
    pub(crate) fn extend_zoom_clip(&mut self, radius: f32) {
        let far = self.view.position.z + radius;
        if far.is_finite() && far > self.view.clip_back {
            self.set_zoom_clip(radius, Self::FIT_NEAR);
        }
    }

    fn set_zoom_clip(&mut self, radius: f32, min_front: f32) {
        let half = radius.max(self.view.position.z * 0.1).max(5.0);
        self.set_slab_bounds(self.view.position.z, half, min_front);
    }

    // A fitted slab may have lost its front half at the near limit. In that
    // case the pivot and back plane still describe its full extent. Otherwise
    // the two planes retain the center of a manually moved slab.
    fn slab(&self) -> (f32, f32) {
        let view = &self.view;
        let half = (view.clip_back - view.clip_front) * 0.5;
        let pivot = view.position.z;
        if (view.clip_front == Self::FIT_NEAR || view.clip_front == Self::MIN_NEAR)
            && pivot >= view.clip_front
            && view.clip_back - pivot > half
        {
            (pivot, view.clip_back - pivot)
        } else {
            (view.clip_front + half, half)
        }
    }

    fn set_slab_bounds(&mut self, center: f32, half: f32, min_front: f32) {
        let view = self.view_mut();
        view.clip_front = (center - half).max(min_front);
        view.clip_back = (center + half).max(view.clip_front.next_up());
    }

    /// Fit both clip planes to world-space points at the current camera pose.
    ///
    /// Returns `None` if no finite depths produce a usable interval. The caller
    /// can apply the view with [`Self::set_view`] after the selection borrow ends.
    pub fn clipped_to_points(
        &self,
        points: impl IntoIterator<Item = Vec3>,
        padding: f32,
    ) -> Option<SceneView> {
        let mut view = self.current_view();
        // Depth is negative view-space Z, before projection.
        let m = view.view_matrix().data;
        let axis = Vec3::new(-m[2], -m[6], -m[10]);
        let mut nearest = f32::INFINITY;
        let mut farthest = f32::NEG_INFINITY;
        for point in points {
            let depth = axis.dot(point) - m[14];
            if depth.is_finite() {
                nearest = nearest.min(depth);
                farthest = farthest.max(depth);
            }
        }
        if !nearest.is_finite() || !padding.is_finite() {
            return None;
        }
        let mut near = nearest - padding;
        let mut far = farthest + padding;
        // Keep a one-angstrom slice even for a single atom or a negative buffer.
        if far - near < 1.0 {
            let center = nearest.midpoint(farthest);
            near = center - 0.5;
            far = center + 0.5;
        }
        near = near.max(Self::MIN_NEAR);
        if !far.is_finite() || far <= near {
            return None;
        }
        view.clip_front = near;
        view.clip_back = far;
        Some(view)
    }

    /// Center a clipping slab of the requested thickness on the rotation pivot.
    pub fn set_slab(&mut self, thickness: f32) {
        self.set_slab_bounds(self.view.position.z, thickness * 0.5, Self::MIN_NEAR);
    }

    pub(crate) fn scale_slab(&mut self, scale: f32) {
        let (center, half) = self.slab();
        self.set_slab_bounds(center, (half * scale).max(2.0), Self::MIN_NEAR);
    }

    /// Shift the two clipping planes by signed distances in view space.
    pub fn adjust_clip(&mut self, front: f32, back: f32) {
        let view = self.view_mut();
        view.clip_front = (view.clip_front + front).max(Self::MIN_NEAR);
        view.clip_back = (view.clip_back + back).max(view.clip_front + 0.01);
    }

    /// Center on a bounding box without changing zoom level or rotation
    pub fn center_to(&mut self, bbox_min: Vec3, bbox_max: Vec3) {
        self.animation = None;

        // Calculate center
        let center = Vec3::new(
            (bbox_min.x + bbox_max.x) * 0.5,
            (bbox_min.y + bbox_max.y) * 0.5,
            (bbox_min.z + bbox_max.z) * 0.5,
        );

        // Only update the origin - preserve rotation and distance
        self.view.origin = center;
    }

    /// Start an animated transition to a target view
    pub fn animate_to(&mut self, target: SceneView, duration: f32) {
        if duration <= 0.0 || self.immediate_transitions {
            self.view = target;
            self.animation = None;
        } else {
            let start = if let Some(anim) = &self.animation {
                anim.current_view()
            } else {
                self.view.clone()
            };
            self.animation = Some(CameraAnimation::new(start, target, duration));
        }
    }

    /// Update the camera (for animations)
    ///
    /// Returns true if the camera state changed (animation in progress).
    pub fn update(&mut self, dt: f32) -> bool {
        if let Some(anim) = &mut self.animation {
            if !anim.update(dt) {
                // Animation complete
                self.view = anim.target.clone();
                self.animation = None;
            }
            true
        } else {
            false
        }
    }

    /// Check if an animation is in progress
    pub fn is_animating(&self) -> bool {
        self.animation.is_some()
    }

    /// Get the camera position in world space
    pub fn world_position(&self) -> Vec3 {
        let view = if let Some(anim) = &self.animation {
            anim.current_view()
        } else {
            self.view.clone()
        };
        view.world_position()
    }

    /// Set the clipping planes
    pub fn set_clip_planes(&mut self, near: f32, far: f32) {
        self.view.clip_front = near;
        self.view.clip_back = far;
    }

    /// Set the field of view (degrees)
    pub fn set_fov(&mut self, fov: f32) {
        self.view.fov = fov.clamp(1.0, 179.0);
    }

    /// Get the field of view (degrees)
    pub fn fov(&self) -> f32 {
        self.view.fov
    }

    /// Get the current view (respecting animation)
    pub fn current_view(&self) -> SceneView {
        if let Some(anim) = &self.animation {
            anim.current_view()
        } else {
            self.view.clone()
        }
    }

    /// Project a 3D world position to 2D screen coordinates.
    ///
    /// `viewport` is `(x, y, width, height)` in caller-defined screen units.
    /// Returns `None` outside the camera's near/far clip interval.
    pub fn project_to_screen(
        &self,
        world_pos: Vec3,
        viewport: (f32, f32, f32, f32),
    ) -> Option<(f32, f32)> {
        project_to_viewport(&self.view_projection_columns(), world_pos, viewport)
    }

    pub(crate) fn view_projection_columns(&self) -> [[f32; 4]; 4] {
        let view = self.current_view();
        (view.projection_matrix(self.aspect, self.projection) * view.view_matrix()).into()
    }
}

/// Projects a world position using the column-major transform submitted for a frame.
pub(crate) fn project_to_viewport(
    view_proj: &[[f32; 4]; 4],
    world_pos: Vec3,
    viewport: (f32, f32, f32, f32),
) -> Option<(f32, f32)> {
    let clip = |row: usize| {
        view_proj[0][row] * world_pos.x
            + view_proj[1][row] * world_pos.y
            + view_proj[2][row] * world_pos.z
            + view_proj[3][row]
    };
    let clip_w = clip(3);
    if !clip_w.is_finite() || clip_w <= 0.0 {
        return None;
    }

    let ndc_x = clip(0) / clip_w;
    let ndc_y = clip(1) / clip_w;
    let ndc_z = clip(2) / clip_w;
    if !ndc_x.is_finite() || !ndc_y.is_finite() || !(0.0..=1.0).contains(&ndc_z) {
        return None;
    }

    let (vp_x, vp_y, vp_w, vp_h) = viewport;
    let screen_x = vp_x + (ndc_x + 1.0) * 0.5 * vp_w;
    let screen_y = vp_y + (1.0 - ndc_y) * 0.5 * vp_h;
    Some((screen_x, screen_y))
}

// ============================================================================
// Helper Functions
// ============================================================================

fn viewport_aspect((width, height): (u32, u32)) -> f32 {
    width as f32 / height as f32
}

/// Create a perspective projection matrix for wgpu (depth range [0, 1])
///
/// Right-handed coordinate system, camera looks down -Z.
/// Maps view-space z in [-far, -near] to NDC z in [0, 1], or to [1, 0] with
/// `reversed_depth`.
fn perspective_matrix(
    fov_degrees: f32,
    aspect: f32,
    near: f32,
    far: f32,
    reversed_depth: bool,
) -> Mat4 {
    let fov_rad = fov_degrees * PI / 180.0;
    let f = 1.0 / (fov_rad * 0.5).tan();

    // wgpu uses [0, 1] depth range (not [-1, 1] like OpenGL)
    // For view.z = -near -> ndc.z = 0 (1 when reversed)
    // For view.z = -far  -> ndc.z = 1 (0 when reversed)
    // Reversed coefficients are direct: `1 - standard` would cancel
    // `1 + far / (near - far)` in f32 when near << far.
    let (a, b) = if reversed_depth {
        (near / (far - near), near * far / (far - near))
    } else {
        (far / (near - far), near * far / (near - far))
    };

    // Column-major: clip.z = a * z + b and clip.w = -z.
    let mut result = Mat4::new_identity();
    result.data[0] = f / aspect;
    result.data[5] = f;
    result.data[10] = a;
    result.data[11] = -1.0;
    result.data[14] = b;
    result.data[15] = 0.0;
    result
}

/// Create an orthographic projection matrix for wgpu (depth range [0, 1])
///
/// Maps view-space to clip-space.
/// Maps view-space z in [-far, -near] to NDC z in [0, 1], or to [1, 0] with
/// `reversed_depth`.
fn orthographic_matrix(
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
    near: f32,
    far: f32,
    reversed_depth: bool,
) -> Mat4 {
    let mut result = Mat4::new_identity();
    result.data[0] = 2.0 / (right - left);
    result.data[5] = 2.0 / (top - bottom);
    result.data[10] = if reversed_depth { 1.0 } else { -1.0 } / (far - near);
    result.data[12] = -(right + left) / (right - left);
    result.data[13] = -(top + bottom) / (top - bottom);
    result.data[14] = if reversed_depth { far } else { -near } / (far - near);
    result
}

/// Create a rotation matrix from axis-angle representation
fn axis_angle_to_matrix(axis: &Vec3, angle: f32) -> Mat4 {
    let c = angle.cos();
    let s = angle.sin();
    let t = 1.0 - c;

    let x = axis.x;
    let y = axis.y;
    let z = axis.z;

    let data: [[f32; 4]; 4] = [
        [t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0.0],
        [t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0.0],
        [t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    Mat4::from(data)
}

/// Linear interpolation for scalars
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Linear interpolation for vectors
fn lerp_vec3(a: &Vec3, b: &Vec3, t: f32) -> Vec3 {
    Vec3::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.z, b.z, t))
}

/// Smooth step interpolation (ease in/out)
fn smooth_step(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Interpolate rotation matrices (simplified SLERP-like behavior)
///
/// This uses a simple linear interpolation of matrix elements followed by
/// orthonormalization. For small rotations this works well; for large
/// rotations consider implementing proper quaternion SLERP.
fn slerp_rotation(a: &Mat4, b: &Mat4, t: f32) -> Mat4 {
    // Linear interpolation of matrix elements
    let data: [[f32; 4]; 4] = [
        [
            lerp(a.data[0], b.data[0], t),
            lerp(a.data[1], b.data[1], t),
            lerp(a.data[2], b.data[2], t),
            lerp(a.data[3], b.data[3], t),
        ],
        [
            lerp(a.data[4], b.data[4], t),
            lerp(a.data[5], b.data[5], t),
            lerp(a.data[6], b.data[6], t),
            lerp(a.data[7], b.data[7], t),
        ],
        [
            lerp(a.data[8], b.data[8], t),
            lerp(a.data[9], b.data[9], t),
            lerp(a.data[10], b.data[10], t),
            lerp(a.data[11], b.data[11], t),
        ],
        [
            lerp(a.data[12], b.data[12], t),
            lerp(a.data[13], b.data[13], t),
            lerp(a.data[14], b.data[14], t),
            lerp(a.data[15], b.data[15], t),
        ],
    ];

    // Orthonormalize the rotation part (Gram-Schmidt)
    let mut result = Mat4::from(data);
    orthonormalize_rotation(&mut result);

    result
}

/// Orthonormalize the rotation part of a matrix using Gram-Schmidt
fn orthonormalize_rotation(m: &mut Mat4) {
    // Extract basis vectors
    let mut x = Vec3::new(m.data[0], m.data[1], m.data[2]);
    let mut y = Vec3::new(m.data[4], m.data[5], m.data[6]);
    // Normalize x
    x = x.to_normalized();

    // y = y - proj(y, x)
    let dot_yx = y.x * x.x + y.y * x.y + y.z * x.z;
    y = Vec3::new(y.x - dot_yx * x.x, y.y - dot_yx * x.y, y.z - dot_yx * x.z);
    y = y.to_normalized();

    // z = x cross y (ensures right-handed)
    let z = Vec3::new(
        x.y * y.z - x.z * y.y,
        x.z * y.x - x.x * y.z,
        x.x * y.y - x.y * y.x,
    );

    // Write back
    m.data[0] = x.x;
    m.data[1] = x.y;
    m.data[2] = x.z;
    m.data[4] = y.x;
    m.data[5] = y.y;
    m.data[6] = y.z;
    m.data[8] = z.x;
    m.data[9] = z.y;
    m.data[10] = z.z;
}

/// Normalize a matrix inverse in place.
///
/// `lin_alg`'s `Mat4::inverse()` can return a scaled result where the
/// homogeneous element `data[15]` is not 1.0.  Dividing every element
/// by `data[15]` restores proper affine-transform semantics.
pub fn normalize_matrix(m: &mut Mat4) {
    let w = m.data[15];
    if w.abs() > 1e-6 && (w - 1.0).abs() > 1e-6 {
        for v in &mut m.data {
            *v /= w;
        }
    }
}

#[test]
fn clip_atoms_keeps_the_near_limit_and_existing_scroll_minimum() {
    let mut camera = Camera::new();
    let view = camera
        .clipped_to_points([Vec3::new(0., 0., 49.75)], 0.)
        .unwrap();
    assert_eq!((view.clip_front, view.clip_back), (Camera::MIN_NEAR, 0.75));

    camera.set_view(camera.clipped_to_points([Vec3::default()], 0.).unwrap());
    camera.scale_slab(0.96);
    assert_eq!(
        (camera.view().clip_front, camera.view().clip_back),
        (48., 52.)
    );
}

#[test]
fn clip_atoms_limits_the_front_plane_and_rejects_unusable_depths() {
    let camera = Camera::new();
    let point = |z| Vec3::new(0., 0., z);
    let view = camera
        .clipped_to_points([point(f32::NAN), point(49.)], 2.)
        .unwrap();
    assert_eq!((view.clip_front, view.clip_back), (Camera::MIN_NEAR, 3.));

    for z in [f32::NAN, f32::INFINITY, 60.] {
        assert!(camera.clipped_to_points([point(z)], 2.).is_none());
    }
}

#[test]
fn automatic_clip_resizing_a_moved_slab_preserves_its_center() {
    let mut camera = Camera::new();
    camera.set_slab(10.);
    camera.adjust_clip(8., 8.);
    camera.scale_slab(0.8);
    let view = camera.view();
    assert_eq!((view.clip_front, view.clip_back), (54., 62.));
}

#[test]
fn automatic_clip_zoom_preserves_depth_proportions_when_near_is_clamped() {
    let mut camera = Camera::new();
    camera.view_mut().position.z = 10.;
    camera.set_clip_planes(0.1, 40.);
    camera.zoom(-1.);
    let view = camera.view();
    assert!((view.clip_back - 44.).abs() < 1e-4, "{view:?}");
    assert!(view.clip_front > 0. && view.clip_front <= 0.1);
}

#[test]
fn framing_fits_buffered_box_corners_in_both_projections() {
    let min = Vec3::new(-7.0, -2.0, 0.0);
    let max = Vec3::new(13.0, 4.0, 4.0);
    let buffer = 1.0;
    let radius = (11.0_f32.powi(2) + 4.0_f32.powi(2) + 3.0_f32.powi(2)).sqrt();
    for projection in [Projection::Perspective, Projection::Orthographic] {
        for (w, h) in [(1600, 900), (800, 800), (900, 1600), (300, 1200)] {
            let mut camera = Camera::new();
            camera.set_projection(projection);
            camera.resize_viewport(w, h);
            camera.view_mut().fov = 60.0;
            camera.zoom_to(min, max, buffer);

            let viewport = (0.0, 0.0, w as f32, h as f32);
            for x in [min.x - buffer, max.x + buffer] {
                for y in [min.y - buffer, max.y + buffer] {
                    for z in [min.z - buffer, max.z + buffer] {
                        let (u, v) = camera
                            .project_to_screen(Vec3::new(x, y, z), viewport)
                            .unwrap();
                        assert!(
                            (0.0..=w as f32).contains(&u),
                            "{projection:?} {w}x{h}: x={u}"
                        );
                        assert!(
                            (0.0..=h as f32).contains(&v),
                            "{projection:?} {w}x{h}: y={v}"
                        );
                    }
                }
            }

            // A sphere tangent to the limiting frustum plane at a 60-degree vertical FOV.
            let aspect = camera.aspect().min(1.0);
            let expected = radius * (1.0 + 3.0 / aspect.powi(2)).sqrt();
            let view = camera.view();
            assert!((view.position.z - expected).abs() < 1e-4);
            assert!((view.clip_front - (expected - radius)).abs() < 1e-4);
            assert!((view.clip_back - (expected + radius)).abs() < 1e-4);
        }
    }
}

#[test]
fn framing_recenters_a_buffered_sphere_without_changing_rotation() {
    let mut camera = Camera::new();
    camera.resize_viewport(500, 1000);
    camera.rotate_y(0.7);
    let rotation = camera.view().rotation.data;
    camera.view_mut().position = Vec3::new(8.0, -5.0, 50.0);
    let center = Vec3::new(3.0, 7.0, 2.0);
    camera.zoom_to_sphere(center, 8.0, 2.0);
    let view = camera.view();
    assert_eq!(view.rotation.data, rotation);
    assert_eq!((view.position.x, view.position.y), (0.0, 0.0));
    let half_angle = (0.5 * (view.fov.to_radians() * 0.5).tan()).atan();
    assert!((view.position.z * half_angle.sin() - 10.0).abs() < 1e-5);
    let (x, y) = camera
        .project_to_screen(center, (0.0, 0.0, 500.0, 1000.0))
        .unwrap();
    assert!((x - 250.0).abs() < 1e-3 && (y - 500.0).abs() < 1e-3);

    camera.zoom_to_sphere(center, 0.01, 0.0);
    assert_eq!(camera.view().position.z, 10.0);
    assert_eq!(
        (camera.view().clip_front, camera.view().clip_back),
        (5.0, 15.0)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scene_view_default() {
        let view = SceneView::default();
        assert_eq!(view.fov, 14.0);
        assert!(view.position.z > 0.0); // Camera distance from origin (positive)
    }

    #[test]
    fn test_scene_view_roundtrip() {
        let view = SceneView {
            rotation: Mat4::from([
                [0.0, 0.0, -1.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]),
            position: Vec3::new(1.0, 2.0, 30.0),
            origin: Vec3::new(10.0, 20.0, 30.0),
            clip_front: 0.5,
            clip_back: 500.0,
            fov: 20.0,
        };

        let arr = view.to_pymol_array();
        assert_eq!(
            arr,
            [
                0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                1.0, 2.0, 30.0, 10.0, 20.0, 30.0, 0.5, 500.0, 20.0
            ]
        );
        let restored = SceneView::from_pymol_array(&arr);
        assert_eq!(restored.rotation.data, view.rotation.data);
        assert_eq!(restored.position, view.position);
        assert_eq!(restored.origin, view.origin);
        assert_eq!(restored.clip_front, view.clip_front);
        assert_eq!(restored.clip_back, view.clip_back);
        assert_eq!(restored.fov, view.fov);
    }

    #[test]
    fn test_camera_rotate() {
        let mut camera = Camera::new();
        camera.rotate_y(PI / 4.0);
        // After rotation, the rotation matrix should not be identity
        assert!((camera.view.rotation.data[0] - 1.0).abs() > 0.001);
    }

    #[test]
    fn test_camera_zoom() {
        let mut camera = Camera::new();
        let initial_z = camera.view.position.z;
        camera.zoom(1.0); // Zoom in
        assert!(camera.view.position.z < initial_z); // Closer to origin (smaller positive z)
    }

    #[test]
    fn test_camera_animation() {
        let mut camera = Camera::new();
        let target = SceneView {
            position: Vec3::new(0.0, 0.0, 100.0),
            ..SceneView::default()
        };

        camera.animate_to(target.clone(), 1.0);
        assert!(camera.is_animating());

        // Update halfway
        camera.update(0.5);
        assert!(camera.is_animating());

        // Update past duration
        camera.update(0.6);
        assert!(!camera.is_animating());
        assert!((camera.view.position.z - target.position.z).abs() < 0.001);
    }

    #[test]
    fn screen_projection_rejects_points_outside_clip_depth() {
        let camera = Camera::new();
        let viewport = (0.0, 0.0, 100.0, 100.0);

        assert!(camera
            .project_to_screen(Vec3::new(0.0, 0.0, 0.0), viewport)
            .is_some());
        assert!(camera
            .project_to_screen(Vec3::new(0.0, 0.0, 49.95), viewport)
            .is_none());
        assert!(camera
            .project_to_screen(Vec3::new(0.0, 0.0, 51.0), viewport)
            .is_none());
        assert!(camera
            .project_to_screen(Vec3::new(0.0, 0.0, -951.0), viewport)
            .is_none());
    }
}
