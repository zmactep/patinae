//! SessionAdapter — bridges Session to the ViewerLike trait
//!
//! [`SessionAdapter`] borrows a [`Session`] and an optional [`RenderContext`]
//! and implements [`ViewerLike`], allowing the command system to operate on
//! pure scene state with optional GPU support.

use std::path::Path;

use patinae_color::NamedPalette;
use patinae_settings::Settings;

use crate::camera::Camera;
use crate::movie::Movie;
use crate::object::ObjectRegistry;
use crate::render_target::CaptureRenderer;
use crate::scene::SceneManager;
use crate::selection::SelectionManager;
use crate::session::Session;
use crate::view::ViewManager;
use crate::viewer_trait::{ViewerLike, ViewportImage};

/// Adapter that wraps a [`Session`] to implement [`ViewerLike`] for command execution.
///
/// Borrows a mutable reference to a `Session` (scene state) plus an optional
/// `RenderContext` (GPU resources) and a `needs_redraw` flag.
pub struct SessionAdapter<'a> {
    /// The scene state
    pub session: &'a mut Session,
    /// Headless render target (None if no GPU host is attached / not yet
    /// initialized). Capture commands and the (few) commands that need
    /// raw GPU handles consult this trait object instead of a concrete
    /// renderer type.
    pub render_context: Option<&'a mut (dyn CaptureRenderer + 'a)>,
    /// Physical pixels for sessions without a bound host viewport.
    pub default_size: (u32, u32),
    /// Redraw flag — set to true when a re-render is needed
    pub needs_redraw: &'a mut bool,
}

impl<'a> ViewerLike for SessionAdapter<'a> {
    // =========================================================================
    // Required Accessors
    // =========================================================================

    fn objects(&self) -> &ObjectRegistry {
        &self.session.registry
    }
    fn objects_mut(&mut self) -> &mut ObjectRegistry {
        self.session.record_untracked_access();
        &mut self.session.registry
    }
    fn camera(&self) -> &Camera {
        &self.session.camera
    }
    fn camera_mut(&mut self) -> &mut Camera {
        self.session.record_untracked_access();
        &mut self.session.camera
    }
    fn settings(&self) -> &Settings {
        &self.session.settings
    }
    fn settings_mut(&mut self) -> &mut Settings {
        self.session.record_untracked_access();
        &mut self.session.settings
    }
    fn movie(&self) -> &Movie {
        &self.session.movie
    }
    fn movie_mut(&mut self) -> &mut Movie {
        self.session.record_untracked_access();
        &mut self.session.movie
    }
    fn scenes(&self) -> &SceneManager {
        &self.session.scenes
    }
    fn scenes_mut(&mut self) -> &mut SceneManager {
        self.session.record_untracked_access();
        &mut self.session.scenes
    }
    fn views(&self) -> &ViewManager {
        &self.session.views
    }
    fn views_mut(&mut self) -> &mut ViewManager {
        self.session.record_untracked_access();
        &mut self.session.views
    }
    fn selections(&self) -> &SelectionManager {
        &self.session.selections
    }
    fn selections_mut(&mut self) -> &mut SelectionManager {
        self.session.record_untracked_access();
        &mut self.session.selections
    }
    fn named_palette(&self) -> &NamedPalette {
        &self.session.named_palette
    }
    fn named_palette_mut(&mut self) -> &mut NamedPalette {
        self.session.record_untracked_access();
        &mut self.session.named_palette
    }
    fn clear_color(&self) -> [f32; 3] {
        self.session.clear_color
    }
    fn set_clear_color(&mut self, color: [f32; 3]) {
        if self.session.clear_color != color || !self.session.clear_color_set {
            self.session.record_mutation();
        }
        self.session.clear_color = color;
        self.session.clear_color_set = true;
    }

    fn reset_background_color(&mut self) {
        let color = self.session.palette.viewport_bg.to_array();
        if self.session.clear_color != color || self.session.clear_color_set {
            self.session.record_mutation();
        }
        self.session.clear_color = color;
        self.session.clear_color_set = false;
        self.request_redraw();
    }

    fn color_atoms(
        &mut self,
        object: &str,
        selected: &patinae_select::SelectionResult,
        color: patinae_mol::ColorValue,
    ) -> usize {
        let changed = self
            .session
            .registry
            .get_molecule_mut(object)
            .map_or(0, |molecule| molecule.color_selection(selected, color));
        if changed != 0 {
            self.session.record_mutation();
        }
        changed
    }

    fn set_named_color(&mut self, name: &str, color: patinae_color::Color) -> u32 {
        self.session.set_named_color(name, color)
    }
    fn viewport_image_ref(&self) -> Option<&ViewportImage> {
        self.session.viewport_image.as_ref()
    }
    fn set_viewport_image_internal(&mut self, image: Option<ViewportImage>) {
        self.session.record_untracked_access();
        self.session.viewport_image = image;
        if let Some(render_context) = self.render_context.as_deref_mut() {
            render_context.clear_viewport_gpu_image();
        }
    }

    fn request_redraw(&mut self) {
        *self.needs_redraw = true;
    }

    fn session(&self) -> &Session {
        self.session
    }
    fn session_mut(&mut self) -> &mut Session {
        self.session.record_untracked_access();
        self.session
    }

    fn replace_session(&mut self, session: Session) {
        self.session.replace_contents(session);
        *self.needs_redraw = true;
    }

    // =========================================================================
    // GPU-specific overrides
    // =========================================================================

    fn capture_png(
        &mut self,
        path: &Path,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<(), String> {
        let (w, h) = crate::resolve_pixel_dimensions(self.viewport_size(), width, height)?;
        let target = self
            .render_context
            .as_deref_mut()
            .ok_or_else(|| "No render context available".to_string())?;
        target
            .capture_png(
                path,
                w,
                h,
                &mut self.session.camera,
                &mut self.session.registry,
                &self.session.settings,
                &self.session.named_palette,
                &self.session.palette,
                self.session.clear_color,
            )
            .map_err(|e| e.to_string())
    }

    fn set_viewport_gpu_image_from_wgpu_buffer(
        &mut self,
        buffer: &wgpu::Buffer,
        buffer_size: u64,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let target = self
            .render_context
            .as_deref_mut()
            .ok_or_else(|| "No render context available".to_string())?;
        target
            .set_viewport_gpu_image_from_buffer(buffer, buffer_size, width, height)
            .map_err(|e| e.to_string())?;
        self.session.viewport_image = None;
        self.session.record_mutation();
        *self.needs_redraw = true;
        Ok(())
    }

    fn save_viewport_gpu_image(&mut self, path: &Path) -> Result<Option<(u32, u32)>, String> {
        let Some(target) = self.render_context.as_deref_mut() else {
            return Ok(None);
        };
        target
            .save_viewport_gpu_image(path)
            .map_err(|e| e.to_string())
    }

    fn clear_viewport_gpu_image(&mut self) {
        if let Some(render_context) = self.render_context.as_deref_mut() {
            render_context.clear_viewport_gpu_image();
            self.session.record_untracked_access();
        }
    }

    #[cfg(feature = "render-bridge")]
    fn export_displayed_geometry(
        &mut self,
        options: &patinae_render::GeometryExportOptions,
    ) -> Result<patinae_render::DisplayedGeometry, String> {
        let target = self
            .render_context
            .as_deref_mut()
            .ok_or_else(|| "No render context available".to_string())?;
        target
            .export_displayed_geometry(
                &mut self.session.camera,
                &mut self.session.registry,
                &self.session.settings,
                &self.session.named_palette,
                &self.session.palette,
                self.session.clear_color,
                options,
            )
            .map_err(|e| e.to_string())
    }

    #[cfg(feature = "render-bridge")]
    fn for_each_trace_geometry_chunk(
        &mut self,
        options: &patinae_render::GeometryExportOptions,
        visitor: &mut dyn FnMut(patinae_render::TraceGeometryChunk) -> Result<(), String>,
    ) -> Result<(), String> {
        let target = self
            .render_context
            .as_deref_mut()
            .ok_or_else(|| "No render context available".to_string())?;
        target
            .for_each_trace_geometry_chunk(
                &mut self.session.camera,
                &mut self.session.registry,
                &self.session.settings,
                &self.session.named_palette,
                &self.session.palette,
                self.session.clear_color,
                options,
                visitor,
            )
            .map_err(|e| e.to_string())
    }

    #[cfg(feature = "render-bridge")]
    fn visit_render_artifacts(
        &mut self,
        visitor: &mut dyn FnMut(patinae_render::RenderArtifactSnapshot<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let viewport = self.viewport_size();
        let Some(render_context) = &mut self.render_context else {
            return Err("render artifact snapshot requires an active renderer".to_string());
        };

        let frame = crate::bridge::frame_uniforms_from_camera(
            &self.session.camera,
            &self.session.settings,
            viewport,
            self.session.clear_color,
        );
        render_context
            .visit_render_artifacts(
                &frame,
                &mut self.session.registry,
                &self.session.settings,
                &self.session.named_palette,
                &self.session.palette,
                visitor,
            )
            .map_err(|e| e.to_string())
    }

    fn prepare_gpu_runtime(&mut self) -> Result<(), String> {
        self.render_context
            .as_deref_mut()
            .ok_or_else(|| "No render context available".to_string())?
            .ensure_gpu(&self.session.settings)
            .map_err(|error| error.to_string())
    }

    fn gpu_device(&self) -> Option<&wgpu::Device> {
        self.render_context
            .as_deref()
            .and_then(CaptureRenderer::gpu_handles)
            .map(|(device, _)| device)
    }

    fn gpu_queue(&self) -> Option<&wgpu::Queue> {
        self.render_context
            .as_deref()
            .and_then(CaptureRenderer::gpu_handles)
            .map(|(_, queue)| queue)
    }

    fn prepare_render(&mut self) {
        // Per-frame rep prep happens on the host side (patinae's
        // `state.sync()` already rebuilds dirty reps every frame). Commands
        // that explicitly want a pre-upload (rare) can request a redraw via
        // `request_redraw` and the host's next frame picks it up.
    }

    fn capture_frame_png(
        &mut self,
        frame: usize,
        path: &Path,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<(), String> {
        self.session.record_untracked_access();
        self.session.movie.goto_frame(frame);
        self.session.sync_movie_frame();
        self.capture_png(path, width, height)
    }

    // =========================================================================
    // Per-impl methods (borrow checker constraints)
    // =========================================================================

    fn view_recall(&mut self, key: &str, animate: f32) -> Result<(), String> {
        self.session
            .views
            .recall(key, &mut self.session.camera, animate)
            .map_err(|e| e.to_string())?;
        self.session.record_untracked_access();
        *self.needs_redraw = true;
        Ok(())
    }

    fn viewport_size(&self) -> (u32, u32) {
        self.session
            .camera
            .framing_viewport()
            .unwrap_or(self.default_size)
    }

    fn viewport_set_size(&mut self, width: u32, height: u32) {
        if self.session.camera.set_framing_viewport(width, height) {
            self.session.record_mutation();
            self.request_redraw();
        }
    }
}

#[test]
fn framing_default_size_does_not_replace_an_unbound_projection() {
    let mut session = Session::new();
    let mut saved = Session::new();
    saved.camera.set_aspect(2.0);
    let mut viewer = SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (300, 600),
        needs_redraw: &mut false,
    };
    viewer.replace_session(saved);
    assert_eq!(viewer.viewport_size(), (300, 600));
    viewer.camera_mut().rotate_y(0.25);
    assert_eq!(viewer.camera().aspect(), 2.0);
}

#[test]
fn framing_uses_the_same_viewport_for_queries_and_capture() {
    use crate::ViewerError;
    use patinae_color::ThemedPalette;

    #[derive(Default)]
    struct Target(Vec<(u32, u32)>);

    impl CaptureRenderer for Target {
        fn capture_png(
            &mut self,
            _: &Path,
            width: u32,
            height: u32,
            _: &mut Camera,
            _: &mut ObjectRegistry,
            _: &Settings,
            _: &NamedPalette,
            _: &ThemedPalette,
            _: [f32; 3],
        ) -> Result<(), ViewerError> {
            self.0.push((width, height));
            Ok(())
        }

        #[cfg(feature = "render-bridge")]
        fn visit_render_artifacts(
            &mut self,
            frame: &patinae_render::FrameUniforms,
            _: &mut ObjectRegistry,
            _: &Settings,
            _: &NamedPalette,
            _: &ThemedPalette,
            _: &mut dyn FnMut(patinae_render::RenderArtifactSnapshot<'_>) -> Result<(), String>,
        ) -> Result<(), ViewerError> {
            assert_eq!(frame.viewport[..2], [320.0, 640.0]);
            assert!((frame.proj[1][1] / frame.proj[0][0] - 0.5).abs() < 1e-6);
            Ok(())
        }
    }

    let mut session = Session::new();
    session.camera.resize_viewport(800, 600);
    let mut target = Target::default();
    let mut viewer = SessionAdapter {
        session: &mut session,
        render_context: Some(&mut target),
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    viewer.viewport_set_size(320, 640);
    let original = viewer.camera().view().to_pymol_array();
    let path = Path::new("unused.png");
    viewer.capture_png(path, Some(720), Some(480)).unwrap();
    viewer.capture_png(path, None, Some(400)).unwrap();
    assert_eq!(viewer.camera().view().to_pymol_array(), original);
    #[cfg(feature = "render-bridge")]
    viewer
        .visit_render_artifacts(&mut |_| unreachable!())
        .unwrap();
    viewer.capture_png(path, None, None).unwrap();
    assert_eq!(viewer.viewport_size(), (320, 640));
    assert_eq!(target.0, [(720, 480), (200, 400), (320, 640)]);
}

#[test]
fn framing_viewport_survives_resize_and_replacement_without_a_renderer() {
    let mut session = Session::new();
    session.camera.resize_viewport(800, 600);
    let saved = serde_json::to_vec(&session.camera).unwrap();
    {
        let mut viewer = SessionAdapter {
            session: &mut session,
            render_context: None,
            default_size: (800, 600),
            needs_redraw: &mut false,
        };
        assert_eq!(viewer.viewport_size(), (800, 600));
        viewer.viewport_set_size(300, 600);
        assert_eq!(viewer.viewport_size(), (300, 600));
        assert_eq!(serde_json::to_vec(viewer.camera()).unwrap(), saved);
    }

    session.camera.resize_viewport(1200, 600);
    let mut viewer = SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (1, 1),
        needs_redraw: &mut false,
    };
    let mut replacement = Session::new();
    replacement.camera = serde_json::from_slice(&saved).unwrap();
    viewer.replace_session(replacement);
    assert_eq!(viewer.viewport_size(), (300, 600));
    assert_eq!(viewer.camera().aspect(), 2.0);
    viewer
        .camera_mut()
        .zoom_to_sphere(Default::default(), 10.0, 0.0);
    let portrait = viewer.camera().view().position.z;
    viewer.viewport_set_size(1200, 600);
    viewer.camera_mut().resize_viewport(300, 600);
    assert_eq!(viewer.viewport_size(), (1200, 600));
    assert_eq!(viewer.camera().view().position.z, portrait);
    viewer
        .camera_mut()
        .zoom_to_sphere(Default::default(), 10.0, 0.0);
    assert!(portrait > 1.9 * viewer.camera().view().position.z);
}

#[cfg(test)]
fn multi_state_molecule() -> patinae_mol::ObjectMolecule {
    use lin_alg::f32::Vec3;
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};

    let mut mol = ObjectMolecule::new("mol");
    mol.add_atom(Atom::new("C", Element::Carbon));
    for state in 0..3 {
        mol.add_coord_set(CoordSet::from_vec3(&[Vec3::new(state as f32, 0.0, 0.0)]));
    }
    mol
}

#[test]
fn capture_frame_png_syncs_scene_state_and_camera_before_capture() {
    use crate::{MoleculeObject, Object, SceneStoreMask};

    struct Capture(Vec<(usize, bool, f32)>);

    impl CaptureRenderer for Capture {
        fn capture_png(
            &mut self,
            _: &Path,
            _: u32,
            _: u32,
            camera: &mut Camera,
            registry: &mut ObjectRegistry,
            _: &Settings,
            _: &NamedPalette,
            _: &patinae_color::ThemedPalette,
            _: [f32; 3],
        ) -> Result<(), crate::ViewerError> {
            let mol = registry.get_molecule("mol").unwrap();
            self.0.push((
                mol.display_state(),
                mol.is_enabled(),
                camera.current_view().origin.x,
            ));
            Ok(())
        }
    }

    let mut renderer = Capture(Vec::new());
    let mut adapter = SessionAdapter {
        session: &mut Session::new(),
        render_context: Some(&mut renderer),
        default_size: (64, 64),
        needs_redraw: &mut false,
    };
    adapter
        .objects_mut()
        .add(MoleculeObject::new(multi_state_molecule()));
    adapter.movie_set_from_spec(vec![1, 2, 3]);
    adapter.settings_mut().movie.movie_loop = false;
    adapter.movie_store_view(0);
    adapter.camera_mut().view_mut().origin.x = 8.;
    adapter.movie_store_view(2);
    adapter.scene_store("show", SceneStoreMask::ACTIVE.bits());
    adapter.movie_store_scene(1, "show").unwrap();
    adapter.objects_mut().enable("mol", false).unwrap();
    for frame in 0..3 {
        adapter
            .capture_frame_png(frame, Path::new("unused.png"), None, None)
            .unwrap();
    }
    assert_eq!(renderer.0, [(0, false, 0.), (1, true, 4.), (2, true, 8.)]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::MoleculeObject;
    use crate::viewer_trait::ViewerLike;
    use lin_alg::f32::Vec3;
    use patinae_settings::groups::RecentPickLimit;

    #[test]
    fn command_revision_tracks_adapter_writes_and_survives_replacement() {
        let mut session = Session::new();
        let mut redraw = false;
        let mut adapter = SessionAdapter {
            session: &mut session,
            render_context: None,
            default_size: (1, 1),
            needs_redraw: &mut redraw,
        };
        let before = adapter.session().mutation_revision();
        let _ = (
            adapter.objects(),
            adapter.camera(),
            adapter.settings(),
            adapter.movie(),
            adapter.scenes(),
            adapter.views(),
            adapter.selections(),
            adapter.named_palette(),
        );
        adapter.request_redraw();
        assert_eq!(adapter.session().mutation_revision(), before);
        assert!(adapter.scene_recall("missing", false, 0.0).is_err());
        assert!(adapter.view_recall("missing", 0.0).is_err());
        assert_eq!(adapter.session().mutation_revision(), before);
        adapter.camera_mut().view_mut().origin.x = 3.0;
        let camera_revision = adapter.session().mutation_revision();
        assert_ne!(camera_revision, before);
        adapter.settings_mut().behavior.auto_dss = false;
        assert_ne!(adapter.session().mutation_revision(), camera_revision);
        let settings_revision = adapter.session().mutation_revision();
        adapter.replace_session(Session::new());
        assert_ne!(adapter.session().mutation_revision(), settings_revision);
        let saved = serde_json::to_value(adapter.session()).unwrap();
        assert!(saved.get("mutation_revision").is_none());
    }

    #[test]
    fn replace_session_invalidates_generation_tokens_on_collision() {
        let mut session = Session::new();
        session
            .registry
            .add(MoleculeObject::with_name(multi_state_molecule(), "mol"));
        session
            .recent_atoms
            .insert("stale", RecentPickLimit::Unlimited);
        let old_registry_generation = session.registry.generation();
        let old_selection_generation = session.selections.generation();
        let old_recent_generation = session.recent_atoms.generation();
        let old_recent_incarnation = session.recent_atoms.incarnation();
        let mut replacement = Session::new();
        replacement
            .registry
            .add(MoleculeObject::with_name(multi_state_molecule(), "mol"));
        let path = crate::canonical_atom_path_for_hit(
            &crate::PickHit {
                instance: None,
                object_name: "mol".to_string(),
                object_type: crate::ObjectType::Molecule,
                atom_index: Some(patinae_mol::AtomIndex(0)),
                position: Vec3::new(0.0, 0.0, 0.0),
                distance: 0.0,
            },
            replacement.registry.get_molecule("mol").unwrap().molecule(),
        )
        .unwrap();
        replacement
            .recent_atoms
            .insert(path.clone(), RecentPickLimit::Unlimited);
        let mut needs_redraw = false;

        {
            let mut adapter = SessionAdapter {
                session: &mut session,
                render_context: None,
                default_size: (64, 64),
                needs_redraw: &mut needs_redraw,
            };
            adapter.replace_session(replacement);
        }

        assert_ne!(session.registry.generation(), old_registry_generation);
        assert_ne!(session.selections.generation(), old_selection_generation);
        assert_ne!(session.recent_atoms.generation(), old_recent_generation);
        assert_ne!(
            session.recent_atoms.incarnation(),
            old_recent_incarnation,
            "replacement must invalidate row identity even when restored IDs collide"
        );
        assert_eq!(session.recent_atoms.paths().collect::<Vec<_>>(), [path]);
        assert!(needs_redraw);
    }
}
