//! Viewer abstraction trait
//!
//! This module defines the `ViewerLike` trait that abstracts the viewer interface,
//! allowing commands to work with different viewer implementations (e.g., `Viewer`,
//! GUI adapters).
//!
//! The trait uses accessor methods (`movie()`, `scenes()`, `selections()`, etc.)
//! to provide default implementations for ~50 methods, so implementors only need
//! to provide the accessors plus a few GPU/window-specific overrides.

use std::path::Path;

use lin_alg::f32::Vec3;
use patinae_color::NamedPalette;
use patinae_select::SelectionResult;
use patinae_settings::Settings;
use serde::{Deserialize, Serialize};

use crate::camera::{Camera, Projection};
use crate::error::SceneResult;
use crate::movie::{LoopMode, Movie};
use crate::object::{MeasurementResolveOptions, Object, ObjectRegistry};
use crate::scene::{SceneManager, SceneStoreMask};
use crate::selection::SelectionManager;
use crate::session::Session;
use crate::view::ViewManager;

/// Image for display as a viewport overlay
///
/// Used by the `ray` command to show raytraced output, but any source
/// (plugins, computed images, etc.) can provide an image for display.
/// The overlay persists until camera or scene changes occur.
#[derive(Clone, Serialize, Deserialize)]
pub struct ViewportImage {
    /// RGBA image data, row-major, top-to-bottom
    pub data: Vec<u8>,
    /// Image width in pixels
    pub width: u32,
    /// Image height in pixels
    pub height: u32,
}

/// Trait for types that can serve as a viewer backend for command execution
///
/// This trait abstracts the viewer interface, allowing commands to work with
/// different viewer implementations (e.g., `Viewer`, GUI adapters).
///
/// # Required methods
///
/// Implementors must provide accessor methods for the core state managers
/// and a few GPU/window-specific operations. Most command-facing methods
/// have default implementations that use these accessors.
pub trait ViewerLike {
    // =========================================================================
    // Required Accessors — Core State
    // =========================================================================

    /// Get a reference to the object registry
    fn objects(&self) -> &ObjectRegistry;

    /// Get a mutable reference to the object registry
    fn objects_mut(&mut self) -> &mut ObjectRegistry;

    /// Get a reference to the camera
    fn camera(&self) -> &Camera;

    /// Get a mutable reference to the camera
    fn camera_mut(&mut self) -> &mut Camera;

    /// Get a reference to the global settings
    fn settings(&self) -> &Settings;

    /// Get a mutable reference to the global settings
    fn settings_mut(&mut self) -> &mut Settings;

    /// Request a redraw
    fn request_redraw(&mut self);

    /// Get a reference to the full session
    ///
    /// In dynamic plugin commands, this reads the supplied snapshot without
    /// requesting replacement of the host session. Request `FULL_SESSION` to
    /// include objects and selections in that snapshot.
    fn session(&self) -> &Session;

    /// Get a mutable reference to the full session
    ///
    /// In dynamic plugin commands requesting `FULL_SESSION`, mutable access
    /// requests host session replacement on success, even if no value changes.
    /// The same rule applies to mutable accessors for session sub-managers.
    fn session_mut(&mut self) -> &mut Session;

    /// Reconcile durable recent atom paths against current scene state.
    fn reconcile_recent_atoms(&mut self) {
        self.session_mut().reconcile_recent_atoms();
    }

    /// Inserts an object through the shared session mutation seam.
    fn insert_object(&mut self, object: Box<dyn Object>) {
        self.session_mut().insert_object(object);
    }

    /// Inserts objects sequentially and reconciles recent paths once.
    fn insert_objects(&mut self, objects: Vec<Box<dyn Object>>) {
        self.session_mut().insert_objects(objects);
    }

    /// Rename an object through the shared session mutation seam.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry rejects the rename.
    fn rename_object(&mut self, old_name: &str, new_name: &str) -> SceneResult<()> {
        self.session_mut().rename_object(old_name, new_name)
    }

    /// Remove an object through the shared session mutation seam.
    fn remove_object(&mut self, name: &str) -> bool {
        self.session_mut().remove_object(name)
    }

    /// Remove molecule atoms through the shared session mutation seam.
    ///
    /// # Errors
    ///
    /// Returns an error when `source_name` is not a molecule object.
    fn remove_molecule_atoms(
        &mut self,
        source_name: &str,
        indices: &[patinae_mol::AtomIndex],
    ) -> SceneResult<usize> {
        self.session_mut()
            .remove_molecule_atoms(source_name, indices)
    }

    /// Clear all objects through the shared session mutation seam.
    fn clear_objects(&mut self) {
        self.session_mut().clear_objects();
    }

    /// Apply immediate recent-atom effects for one changed global setting.
    fn reconcile_recent_atom_setting(&mut self, setting_name: &str) {
        self.session_mut()
            .reconcile_recent_atom_setting(setting_name);
    }

    /// Replace the entire session (for loading .pse/.prs files)
    ///
    /// Implementors should mark all objects as dirty so representations rebuild.
    fn replace_session(&mut self, session: Session);

    // =========================================================================
    // Required Accessors — Sub-managers
    // =========================================================================

    /// Get a reference to the movie player
    fn movie(&self) -> &Movie;

    /// Get a mutable reference to the movie player
    fn movie_mut(&mut self) -> &mut Movie;

    /// Get a reference to the scene manager
    fn scenes(&self) -> &SceneManager;

    /// Get a mutable reference to the scene manager
    fn scenes_mut(&mut self) -> &mut SceneManager;

    /// Get a reference to the view manager
    fn views(&self) -> &ViewManager;

    /// Get a mutable reference to the view manager
    fn views_mut(&mut self) -> &mut ViewManager;

    /// Get a reference to the selection manager
    fn selections(&self) -> &SelectionManager;

    /// Get a mutable reference to the selection manager
    fn selections_mut(&mut self) -> &mut SelectionManager;

    /// Get a reference to the named colors table
    fn named_palette(&self) -> &NamedPalette;
    /// Get a mutable reference to the named colors table
    fn named_palette_mut(&mut self) -> &mut NamedPalette;

    // =========================================================================
    // Required Accessors — Simple State
    // =========================================================================

    /// Get the clear (background) color
    fn clear_color(&self) -> [f32; 3];

    /// Set the clear (background) color
    fn set_clear_color(&mut self, color: [f32; 3]);

    /// Get a reference to the stored viewport image overlay, if any
    fn viewport_image_ref(&self) -> Option<&ViewportImage>;

    /// Set or clear the stored viewport image overlay
    fn set_viewport_image_internal(&mut self, image: Option<ViewportImage>);

    // =========================================================================
    // Camera / View — Default Implementations
    // =========================================================================

    /// Fit world-space bounds and include nearby displayed geometry in the clip interval.
    fn zoom_to(&mut self, min: Vec3, max: Vec3, buffer: f32) {
        self.camera_mut().zoom_to(min, max, buffer);
        finish_zoom(self);
    }

    /// Fit a world-space sphere and include nearby displayed geometry in the clip interval.
    fn zoom_to_sphere(&mut self, center: Vec3, radius: f32, buffer: f32) {
        self.camera_mut().zoom_to_sphere(center, radius, buffer);
        finish_zoom(self);
    }

    /// Zoom to fit all objects while preserving rotation
    fn zoom_all(&mut self, buffer: f32) {
        let options = MeasurementResolveOptions::from_settings(&self.settings().measurement);
        if let Some((min, max)) = self.objects().extent_with_options(options) {
            self.zoom_to(min, max, buffer);
        }
    }

    /// Zoom to fit a specific object while preserving rotation
    ///
    /// For groups, uses the combined extent of all children.
    fn zoom_on(&mut self, name: &str, buffer: f32) {
        let options = MeasurementResolveOptions::from_settings(&self.settings().measurement);
        let extent = if self.objects().get_group(name).is_some() {
            self.objects().group_extent_with_options(name, options)
        } else {
            self.objects().object_extent_with_options(name, options)
        };
        if let Some((min, max)) = extent {
            self.zoom_to(min, max, buffer);
        }
    }

    /// Center on all objects without changing zoom or rotation
    fn center_all(&mut self) {
        let options = MeasurementResolveOptions::from_settings(&self.settings().measurement);
        if let Some((min, max)) = self.objects().extent_with_options(options) {
            self.camera_mut().center_to(min, max);
            self.set_viewport_image_internal(None);
            self.request_redraw();
        }
    }

    /// Center on a specific object without changing zoom or rotation
    ///
    /// For groups, uses the combined extent of all children.
    fn center_on(&mut self, name: &str) {
        let options = MeasurementResolveOptions::from_settings(&self.settings().measurement);
        let extent = if self.objects().get_group(name).is_some() {
            self.objects().group_extent_with_options(name, options)
        } else {
            self.objects().object_extent_with_options(name, options)
        };
        if let Some((min, max)) = extent {
            self.camera_mut().center_to(min, max);
            self.set_viewport_image_internal(None);
            self.request_redraw();
        }
    }

    /// Reset the camera to default view
    fn reset_view(&mut self) {
        self.camera_mut().reset_pose();
        let options = MeasurementResolveOptions::from_settings(&self.settings().measurement);
        if let Some((min, max)) = self.objects().extent_with_options(options) {
            self.zoom_to(min, max, 0.0);
        } else {
            self.set_viewport_image_internal(None);
        }
    }

    // =========================================================================
    // Color — Default Implementations
    // =========================================================================

    /// Get a color index by name
    fn color_index(&self, name: &str) -> Option<u32> {
        self.named_palette().get_by_name(name).map(|(idx, _)| idx)
    }

    /// Color source atoms, returning the number whose stored colors changed.
    fn color_atoms(
        &mut self,
        object: &str,
        selected: &SelectionResult,
        color: patinae_mol::ColorValue,
    ) -> usize {
        self.objects_mut()
            .get_molecule_mut(object)
            .map_or(0, |molecule| molecule.color_selection(selected, color))
    }

    /// Register or update a named color, returning its palette index.
    fn set_named_color(&mut self, name: &str, color: patinae_color::Color) -> u32 {
        self.session_mut().set_named_color(name, color)
    }

    /// Set the background color
    fn set_background_color(&mut self, r: f32, g: f32, b: f32) {
        self.set_clear_color([r, g, b]);
        self.request_redraw();
    }

    /// Reset the background color to the current theme.
    fn reset_background_color(&mut self) {
        let color = self.session().palette.viewport_bg.to_array();
        {
            let session = self.session_mut();
            session.clear_color = color;
            session.clear_color_set = false;
        }
        self.request_redraw();
    }

    // =========================================================================
    // Named Selections — Default Implementations
    // =========================================================================

    /// Get a named selection expression by name
    fn get_selection(&self, name: &str) -> Option<&str> {
        self.selections().get_expression(name)
    }

    /// Freeze a named selection against the current scene; an empty result
    /// removes the name.
    fn define_selection(&mut self, name: &str, selection: &str) {
        match self.session_mut().store_selection(name, selection, None) {
            Ok(_) => self.request_redraw(),
            Err(error) => log::warn!("Cannot define selection '{name}': {error}"),
        }
    }

    /// Remove a named selection, returns true if it existed
    fn remove_selection(&mut self, name: &str) -> bool {
        let removed = self.selections_mut().remove(name);
        if removed {
            self.request_redraw();
        }
        removed
    }

    /// Rename a named selection, returns true if it existed and was renamed
    fn rename_selection(&mut self, old_name: &str, new_name: &str) -> bool {
        let renamed = self.selections_mut().rename(old_name, new_name);
        if renamed {
            self.request_redraw();
        }
        renamed
    }

    /// Get all named selection names
    fn selection_names(&self) -> Vec<String> {
        self.selections().names()
    }

    /// Set the visibility of a named selection's indicators
    fn set_selection_visible(&mut self, name: &str, visible: bool) {
        self.selections_mut().set_visible(name, visible);
        self.request_redraw();
    }

    /// Check if a named selection's indicators are visible
    fn is_selection_visible(&self, name: &str) -> bool {
        self.selections().is_visible(name)
    }

    /// Set the indicated selection (shows pink indicators in the 3D view)
    fn indicate_selection(&mut self, selection: &str) {
        self.define_selection("indicate", selection);
    }

    /// Clear the indicated selection (hides all selection indicators)
    fn clear_indication(&mut self) {
        self.selections_mut().clear_indication();
        self.request_redraw();
    }

    /// Get the currently indicated selection expression
    fn indicated_selection(&self) -> Option<&str> {
        self.selections().indicated_selection()
    }

    // =========================================================================
    // Screenshot Capture — Optional Overrides
    // =========================================================================

    /// Capture a PNG screenshot (optional - not all viewers support this)
    fn capture_png(
        &mut self,
        _path: &Path,
        _width: Option<u32>,
        _height: Option<u32>,
    ) -> Result<(), String> {
        Err("Screenshot capture not supported by this viewer".to_string())
    }

    /// Display a command-scoped GPU RGBA8 buffer as the viewport image.
    fn set_viewport_gpu_image_from_buffer(
        &mut self,
        _buffer: crate::GpuHandle,
        _width: u32,
        _height: u32,
    ) -> Result<(), String> {
        Err("GPU viewport images are not supported by this viewer".to_string())
    }

    /// Display a native GPU RGBA8 buffer as the viewport image.
    fn set_viewport_gpu_image_from_wgpu_buffer(
        &mut self,
        _buffer: &wgpu::Buffer,
        _buffer_size: u64,
        _width: u32,
        _height: u32,
    ) -> Result<(), String> {
        Err("GPU viewport images are not supported by this viewer".to_string())
    }

    /// Save the current GPU viewport image as PNG, if one exists.
    fn save_viewport_gpu_image(&mut self, _path: &Path) -> Result<Option<(u32, u32)>, String> {
        Ok(None)
    }

    /// Clear any transient GPU viewport image.
    fn clear_viewport_gpu_image(&mut self) {}

    /// Export the current displayed scene as renderer-neutral geometry.
    #[cfg(feature = "render-bridge")]
    fn export_displayed_geometry(
        &mut self,
        _options: &patinae_render::GeometryExportOptions,
    ) -> Result<patinae_render::DisplayedGeometry, String> {
        Err("Displayed geometry export not supported by this viewer".to_string())
    }

    /// Visit displayed geometry in one or more renderer-neutral chunks.
    #[cfg(feature = "render-bridge")]
    fn for_each_displayed_geometry_chunk(
        &mut self,
        options: &patinae_render::GeometryExportOptions,
        visitor: &mut dyn FnMut(patinae_render::DisplayedGeometry) -> Result<(), String>,
    ) -> Result<(), String> {
        visitor(self.export_displayed_geometry(options)?)
    }

    /// Visit compact trace geometry in one or more runtime chunks.
    #[cfg(feature = "render-bridge")]
    fn for_each_trace_geometry_chunk(
        &mut self,
        options: &patinae_render::GeometryExportOptions,
        visitor: &mut dyn FnMut(patinae_render::TraceGeometryChunk) -> Result<(), String>,
    ) -> Result<(), String> {
        self.for_each_displayed_geometry_chunk(options, &mut |displayed| {
            visitor(patinae_render::TraceGeometryChunk::from_displayed(
                &displayed,
            ))
        })
    }

    /// Visit renderer-owned GPU artifacts for the currently displayed scene.
    #[cfg(feature = "render-bridge")]
    fn visit_render_artifacts(
        &mut self,
        _visitor: &mut dyn FnMut(patinae_render::RenderArtifactSnapshot<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        Err("render artifact snapshot was not supplied by the host".to_string())
    }

    /// Open a command-scoped renderer artifact snapshot.
    fn open_render_artifact_snapshot(
        &mut self,
    ) -> Result<crate::RenderArtifactSnapshotDescriptor, String> {
        Err("render artifact snapshot runtime is not available".to_string())
    }

    /// Close a command-scoped renderer artifact snapshot.
    fn close_render_artifact_snapshot(&mut self, _snapshot_id: u64) -> Result<(), String> {
        Err("render artifact snapshot runtime is not available".to_string())
    }

    /// Query GPU device limits for command-scoped plugin compute work.
    fn gpu_device_limits_for_plugins(&mut self) -> Result<crate::GpuDeviceLimits, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a host-owned GPU buffer.
    fn gpu_create_buffer(
        &mut self,
        _descriptor: crate::GpuBufferDescriptor,
        _initial_data: Option<Vec<u8>>,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a host-owned GPU texture.
    fn gpu_create_texture(
        &mut self,
        _descriptor: crate::GpuTextureDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a host-owned GPU texture view.
    fn gpu_create_texture_view(
        &mut self,
        _descriptor: crate::GpuTextureViewDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a host-owned GPU sampler.
    fn gpu_create_sampler(
        &mut self,
        _descriptor: crate::GpuSamplerDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Write bytes into a host-owned GPU buffer.
    fn gpu_write_buffer(
        &mut self,
        _buffer: crate::GpuHandle,
        _offset: u64,
        _data: Vec<u8>,
    ) -> Result<(), String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Copy bytes between host-owned GPU buffers.
    fn gpu_copy_buffer_to_buffer(
        &mut self,
        _source: crate::GpuHandle,
        _source_offset: u64,
        _destination: crate::GpuHandle,
        _destination_offset: u64,
        _size: u64,
    ) -> Result<(), String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Read bytes from a host-owned GPU buffer.
    fn gpu_read_buffer(
        &mut self,
        _buffer: crate::GpuHandle,
        _offset: u64,
        _size: u64,
    ) -> Result<Vec<u8>, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a WGSL shader module.
    fn gpu_create_shader_module(
        &mut self,
        _descriptor: crate::GpuShaderModuleDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a bind-group layout.
    fn gpu_create_bind_group_layout(
        &mut self,
        _descriptor: crate::GpuBindGroupLayoutDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a pipeline layout.
    fn gpu_create_pipeline_layout(
        &mut self,
        _descriptor: crate::GpuPipelineLayoutDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a compute pipeline.
    fn gpu_create_compute_pipeline(
        &mut self,
        _descriptor: crate::GpuComputePipelineDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a render pipeline.
    fn gpu_create_render_pipeline(
        &mut self,
        _descriptor: crate::GpuRenderPipelineDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create or lease a cached WGSL shader module.
    fn gpu_create_cached_shader_module(
        &mut self,
        _descriptor: crate::GpuShaderModuleDescriptor,
    ) -> Result<crate::GpuCachedHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create or lease a cached bind-group layout.
    fn gpu_create_cached_bind_group_layout(
        &mut self,
        _descriptor: crate::GpuBindGroupLayoutDescriptor,
    ) -> Result<crate::GpuCachedHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create or lease a cached pipeline layout.
    fn gpu_create_cached_pipeline_layout(
        &mut self,
        _descriptor: crate::GpuPipelineLayoutDescriptor,
    ) -> Result<crate::GpuCachedHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create or lease a cached compute pipeline.
    fn gpu_create_cached_compute_pipeline(
        &mut self,
        _descriptor: crate::GpuComputePipelineDescriptor,
    ) -> Result<crate::GpuCachedHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create or lease a cached render pipeline.
    fn gpu_create_cached_render_pipeline(
        &mut self,
        _descriptor: crate::GpuRenderPipelineDescriptor,
    ) -> Result<crate::GpuCachedHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Query persistent GPU cache counters for the active plugin.
    fn gpu_cache_stats(&mut self) -> Result<crate::GpuCacheStats, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Drop persistent cached GPU resources for the active plugin.
    fn gpu_drop_plugin_cache(&mut self) -> Result<(), String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Create a bind group.
    fn gpu_create_bind_group(
        &mut self,
        _descriptor: crate::GpuBindGroupDescriptor,
    ) -> Result<crate::GpuHandle, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Dispatch a compute pipeline.
    fn gpu_dispatch_compute(
        &mut self,
        _pipeline: crate::GpuHandle,
        _bind_groups: Vec<crate::GpuHandle>,
        _workgroups: [u32; 3],
    ) -> Result<(), String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Submit one ordered GPU command batch.
    fn gpu_submit_batch(
        &mut self,
        _batch: crate::GpuSubmitBatch,
    ) -> Result<crate::GpuBatchResult, String> {
        Err("GPU command runtime is not available".to_string())
    }

    /// Drop command-scoped GPU handles before command end.
    fn gpu_drop_handles(&mut self, _handles: Vec<crate::GpuHandle>) -> Result<(), String> {
        Err("GPU command runtime is not available".to_string())
    }

    // =========================================================================
    // GPU Access — Optional Overrides
    // =========================================================================

    /// Make the device and queue available for command-scoped GPU work.
    ///
    /// # Errors
    /// Returns an error when the viewer cannot provide a GPU runtime.
    fn prepare_gpu_runtime(&mut self) -> Result<(), String> {
        self.gpu_device()
            .zip(self.gpu_queue())
            .map(|_| ())
            .ok_or_else(|| "GPU command runtime is not available".to_string())
    }

    /// Get the wgpu device (if available)
    fn gpu_device(&self) -> Option<&wgpu::Device> {
        None
    }

    /// Get the wgpu queue (if available)
    fn gpu_queue(&self) -> Option<&wgpu::Queue> {
        None
    }

    /// Ensure all representations are built and up-to-date
    fn prepare_render(&mut self) {}

    // =========================================================================
    // Viewport Image Overlay — Default Implementations
    // =========================================================================

    /// Store an image for display as a viewport overlay
    fn set_viewport_image(&mut self, image: Option<ViewportImage>) {
        self.set_viewport_image_internal(image);
        self.request_redraw();
    }

    /// Get the stored viewport image overlay, if any
    fn get_viewport_image(&self) -> Option<&ViewportImage> {
        self.viewport_image_ref()
    }

    /// Clear the viewport image overlay
    fn clear_viewport_image(&mut self) {
        self.set_viewport_image_internal(None);
    }

    // =========================================================================
    // Scene Management
    // =========================================================================

    /// Store the current view as a named scene
    fn scene_store(&mut self, key: &str, storemask: u32) {
        self.scene_store_with_message(
            key,
            SceneStoreMask::from_bits_truncate(storemask),
            String::new(),
        );
    }

    /// Capture the requested parts of the session and a message for explicit recall.
    fn scene_store_with_message(&mut self, key: &str, mask: SceneStoreMask, message: String) {
        let session = self.session_mut();
        session.scenes.store_with_message(
            key,
            mask,
            &session.camera,
            &session.registry,
            session.movie.current_frame(),
            message,
        );
        self.request_redraw();
    }

    /// Recall a named scene
    fn scene_recall(&mut self, key: &str, animate: bool, duration: f32) -> Result<(), String> {
        self.scene_recall_masked(key, SceneStoreMask::ALL, animate, duration)
    }

    /// Restore only the requested parts of a named scene.
    ///
    /// # Errors
    /// Returns an error before requesting session write access if the scene is missing.
    fn scene_recall_masked(
        &mut self,
        key: &str,
        mask: SceneStoreMask,
        animate: bool,
        duration: f32,
    ) -> Result<(), String> {
        self.scenes().require(key).map_err(|e| e.to_string())?;
        let session = self.session_mut();
        let frame = session
            .scenes
            .recall_masked(
                key,
                &mut session.camera,
                &mut session.registry,
                mask,
                animate,
                duration,
            )
            .map_err(|e| e.to_string())?;
        if let Some(frame) = frame {
            // A full movie sync would replay the frame's scene, camera and state
            // overrides, undoing the recalled snapshot and its exclusions.
            session.movie.goto_frame(frame);
            session.apply_movie_object_transforms();
        }
        self.request_redraw();
        Ok(())
    }

    /// Delete a named scene
    fn scene_delete(&mut self, key: &str) -> bool {
        self.scenes_mut().delete(key).is_some()
    }

    /// Get list of all scene names
    fn scene_list(&self) -> Vec<String> {
        self.scenes().list().to_vec()
    }

    /// Rename a scene
    fn scene_rename(&mut self, old_key: &str, new_key: &str) -> Result<(), String> {
        self.scenes_mut()
            .rename(old_key, new_key)
            .map_err(|e| e.to_string())
    }

    /// Clear all scenes
    fn scene_clear(&mut self) {
        self.scenes_mut().clear();
    }

    // =========================================================================
    // Movie Control — Default Implementations
    // =========================================================================

    /// Start movie playback
    fn movie_play(&mut self) {
        let loop_setting = self.settings().movie.movie_loop;
        let fps = self.settings().movie.movie_fps;
        self.movie_mut().set_loop_mode(if loop_setting {
            LoopMode::Loop
        } else {
            LoopMode::Once
        });
        self.movie_mut().set_fps(fps);
        self.movie_mut().play();
        self.request_redraw();
    }

    /// Stop movie and reset to first frame
    fn movie_stop(&mut self) {
        self.movie_mut().stop();
        self.sync_movie_to_objects();
        self.request_redraw();
    }

    /// Pause movie playback
    fn movie_pause(&mut self) {
        self.movie_mut().pause();
        self.request_redraw();
    }

    /// Toggle play/pause
    fn movie_toggle(&mut self) {
        self.movie_mut().toggle();
        self.request_redraw();
    }

    /// Go to a specific frame (0-indexed)
    fn movie_goto(&mut self, frame: usize) {
        self.movie_mut().goto_frame(frame);
        self.sync_movie_to_objects();
        self.request_redraw();
    }

    /// Advance to next frame
    fn movie_next(&mut self) {
        self.movie_mut().next_frame();
        self.sync_movie_to_objects();
        self.request_redraw();
    }

    /// Go to previous frame
    fn movie_prev(&mut self) {
        self.movie_mut().prev_frame();
        self.sync_movie_to_objects();
        self.request_redraw();
    }

    /// Update `Movie::n_object_states` from the current max across all objects.
    /// Call after loading/deleting objects.
    fn update_movie_state_count(&mut self) {
        self.session_mut().refresh_movie_state_count();
    }

    /// Sync the movie's current frame to all objects' display states and camera.
    fn sync_movie_to_objects(&mut self) {
        self.session_mut().sync_movie_frame();
    }

    /// Set frames per second
    fn movie_set_fps(&mut self, fps: f32) {
        self.movie_mut().set_fps(fps);
    }

    /// Get total number of frames (effective: movie frames or max object states)
    fn movie_frame_count(&self) -> usize {
        self.movie().effective_frame_count()
    }

    /// Get current frame index (0-indexed)
    fn movie_current_frame(&self) -> usize {
        self.movie().current_frame()
    }

    /// Check if movie is currently playing
    fn movie_is_playing(&self) -> bool {
        self.movie().is_playing()
    }

    /// Set loop mode: 0 = once, 1 = loop, 2 = swing
    fn movie_set_loop_mode(&mut self, mode: u8) {
        let loop_mode = match mode {
            1 => LoopMode::Loop,
            2 => LoopMode::Swing,
            _ => LoopMode::Once,
        };
        self.movie_mut().set_loop_mode(loop_mode);
    }

    /// Set number of movie frames
    fn movie_set_frame_count(&mut self, count: usize) {
        self.movie_mut().set_frame_count(count);
    }

    /// Set movie frames from a specification (state index per frame)
    fn movie_set_from_spec(&mut self, states: Vec<usize>) {
        self.movie_mut().set_from_spec(states);
    }

    /// Append movie frames from a specification
    fn movie_append_from_spec(&mut self, states: Vec<usize>) {
        self.movie_mut().append_from_spec(states);
    }

    /// Store a camera keyframe at the given frame (0-indexed)
    fn movie_store_view(&mut self, frame: usize) {
        let view = self.camera().current_view();
        self.movie_mut().store_camera_keyframe(frame, view);
        finish_camera_keyframe(self);
    }

    /// Store a named scene at a zero-based movie frame.
    ///
    /// # Errors
    /// Returns an error before changing the movie if the scene is missing.
    fn movie_store_scene(&mut self, frame: usize, scene_name: &str) -> SceneResult<()> {
        let scene = self.scenes().require(scene_name)?;
        let has_view = scene.storemask.contains(SceneStoreMask::VIEW);
        let view = has_view.then(|| scene.view.clone());
        self.movie_mut()
            .store_scene_keyframe(frame, scene_name, view);
        if has_view {
            finish_camera_keyframe(self);
        } else {
            self.request_redraw();
        }
        Ok(())
    }

    /// Store an object keyframe at the given frame
    fn movie_store_object(&mut self, frame: usize, object: &str, state: Option<usize>) {
        // Capture the object's current TTT transform matrix
        let transform = self
            .objects()
            .get_molecule(object)
            .map(|mol| mol.state().transform.clone());
        self.movie_mut()
            .store_object_keyframe(frame, object, state, transform);
        // Auto-interpolate object transforms between keyframes
        let loop_movie = self.settings().movie.movie_loop;
        if self.settings().movie.movie_auto_interpolate {
            self.movie_mut().interpolate_object_keyframes(loop_movie);
        }
        self.request_redraw();
    }

    /// Clear camera and scene keys at one frame or throughout the movie.
    fn movie_clear_view(&mut self, frame: Option<usize>) {
        self.movie_mut().clear_camera_keyframes(frame);
        self.request_redraw();
    }

    /// Trigger keyframe interpolation
    fn movie_interpolate(&mut self) {
        let loop_movie = self.settings().movie.movie_loop;
        self.movie_mut().interpolate_keyframes(loop_movie);
        self.request_redraw();
    }

    /// Render a specific frame to PNG (for mpng)
    fn capture_frame_png(
        &mut self,
        _frame: usize,
        _path: &Path,
        _width: Option<u32>,
        _height: Option<u32>,
    ) -> Result<(), String> {
        Err("Not supported".into())
    }

    // =========================================================================
    // Rock Animation — Default Implementations
    // =========================================================================

    /// Toggle rock mode (Y-axis oscillation)
    fn rock_toggle(&mut self) {
        let current = self.movie().is_rock_enabled();
        self.movie_mut().set_rock(!current);
        self.request_redraw();
    }

    /// Set rock mode explicitly
    fn rock_set(&mut self, enabled: bool) {
        self.movie_mut().set_rock(enabled);
        self.request_redraw();
    }

    /// Check if rock is enabled
    fn rock_is_enabled(&self) -> bool {
        self.movie().is_rock_enabled()
    }

    // =========================================================================
    // Named View Storage — Default Implementations
    //
    // view_store uses camera().current_view() then views_mut() — no conflict.
    // view_recall MUST be per-impl (needs &views + &mut camera simultaneously).
    // =========================================================================

    /// Store the current camera view under a name
    fn view_store(&mut self, key: &str) {
        let view = self.camera().current_view();
        self.views_mut().store_view(key, view);
    }

    /// Recall a named view (MUST be per-impl due to borrow conflict)
    fn view_recall(&mut self, _key: &str, _animate: f32) -> Result<(), String>;

    /// Delete a named view
    fn view_delete(&mut self, key: &str) -> bool {
        self.views_mut().delete(key).is_some()
    }

    /// Get list of all stored view names
    fn view_list(&self) -> Vec<String> {
        self.views().list().to_vec()
    }

    /// Clear all stored views
    fn view_clear(&mut self) {
        self.views_mut().clear();
    }

    // =========================================================================
    // Viewport / Window Size — Optional Overrides
    // =========================================================================

    /// Get the current viewport size (width, height)
    fn viewport_size(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Request a viewport resize
    fn viewport_set_size(&mut self, _width: u32, _height: u32) {
        // Default: no-op
    }

    // =========================================================================
    // Fullscreen Mode — Optional Overrides
    // =========================================================================

    /// Check if fullscreen mode is active
    fn is_fullscreen(&self) -> bool {
        false
    }

    /// Set fullscreen mode
    fn set_fullscreen(&mut self, _enabled: bool) {
        // Default: no-op
    }

    /// Toggle fullscreen mode
    fn toggle_fullscreen(&mut self) {
        // Default: no-op
    }
}

fn finish_camera_keyframe(viewer: &mut (impl ViewerLike + ?Sized)) {
    if viewer.settings().movie.movie_auto_interpolate {
        viewer.movie_interpolate();
    } else {
        viewer.request_redraw();
    }
}

fn finish_zoom(viewer: &mut (impl ViewerLike + ?Sized)) {
    let camera = viewer.camera();
    let settings = viewer.settings();
    let radius = viewer.objects().visible_molecule_radius(
        camera.view().origin,
        camera.framing_matrix(Projection::from_settings(settings)),
        settings,
    );
    viewer.camera_mut().extend_zoom_clip(radius);
    viewer.set_viewport_image(None);
}

#[cfg(test)]
fn clip_spheres(name: &str, points: &[Vec3]) -> crate::MoleculeObject {
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule, RepMask};

    let mut mol = ObjectMolecule::new(name);
    for _ in points {
        let mut atom = Atom::new("C", Element::Carbon);
        atom.repr.visible_reps = RepMask::SPHERES;
        mol.add_atom(atom);
    }
    mol.add_coord_set(CoordSet::from_vec3(points));
    crate::MoleculeObject::from_raw_with_name(mol, name)
}

#[test]
fn automatic_clip_covers_scaled_spheres_on_zoom_all_and_reset() {
    use patinae_mol::Element;

    let end = Vec3::new(0., 0., 12.);
    let mut object = clip_spheres("ends", &[-end, end]);
    for atom in object.molecule_mut().atoms_mut() {
        atom.repr.sphere_scale = Some(2.);
    }
    object.get_or_create_overrides().sphere.scale = Some(1.5);
    let mut viewer = crate::SessionAdapter {
        session: &mut Session::new(),
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    viewer.objects_mut().add(object);
    let mut reference = Camera::new();
    reference.zoom_to(-end, end, 0.);
    let distance = reference.view().position.z;
    let reach = end.z + Element::Carbon.vdw_radius() * 2. * 1.5;
    for reset in [false, true] {
        viewer.camera_mut().set_clip_planes(1., 2.);
        if reset {
            viewer.reset_view();
        } else {
            viewer.zoom_all(0.);
        }
        let view = viewer.camera().view();
        assert_eq!(view.position.z, distance);
        assert!(view.clip_front <= distance - reach, "{view:?}");
        assert!(view.clip_back >= distance + reach, "{view:?}");
    }
}

#[test]
fn automatic_clip_follows_whole_bonds_only_within_the_displayed_group() {
    use patinae_mol::{
        AtomIndex, BondOrder, InstanceGroup, InstanceTable, ObjectInstance, RepMask,
        IDENTITY_INSTANCE,
    };

    for rep in [RepMask::STICKS, RepMask::LINES] {
        let mut source = clip_spheres(
            "source",
            &[
                Vec3::new(0., 0., 5.),
                Vec3::new(0., 0., 7.),
                Vec3::new(0., 0., 30.),
            ],
        );
        let mol = source.molecule_mut();
        for atom in mol.atoms_mut() {
            atom.repr.visible_reps = RepMask::NONE;
        }
        mol.atoms_slice_mut()[0].repr.visible_reps = rep;
        mol.add_bond(AtomIndex(0), AtomIndex(1), BondOrder::Single)
            .unwrap();
        mol.add_bond(AtomIndex(1), AtomIndex(2), BondOrder::Single)
            .unwrap();
        source.set_visible_reps(rep);
        let mut viewer = crate::SessionAdapter {
            session: &mut Session::new(),
            render_context: None,
            default_size: (800, 600),
            needs_redraw: &mut false,
        };
        viewer.objects_mut().add(source);
        for (indices, visible) in [
            (None, true),
            (Some(vec![0, 1]), true),
            (Some(vec![1, 2]), false),
        ] {
            let source = viewer.objects_mut().get_molecule_mut("source").unwrap();
            source.state_mut().instances = indices.map(|indices| InstanceTable {
                groups: vec![InstanceGroup { indices }],
                copies: vec![ObjectInstance {
                    group: 0,
                    transform: IDENTITY_INSTANCE,
                }],
            });
            viewer.zoom_to_sphere(Vec3::default(), 0., 0.);
            let view = viewer.camera().view();
            if !visible {
                assert_eq!(view.clip_front, 5.);
            } else {
                let thickness = if rep == RepMask::STICKS {
                    viewer.settings().stick.radius
                } else {
                    0.
                };
                assert!(view.clip_front <= 3. - thickness, "{rep:?} {view:?}");
                assert!(
                    view.clip_back >= 17. + thickness && view.clip_back < 25.,
                    "{rep:?} {view:?}"
                );
            }
        }
    }
}

#[test]
fn automatic_clip_uses_displayed_subset_and_rejects_side_copies() {
    use lin_alg::f32::Mat4;
    use patinae_mol::{
        CoordSet, InstanceGroup, InstanceTable, ObjectInstance, RepMask, IDENTITY_INSTANCE,
    };

    let mut session = Session::new();
    session
        .registry
        .add(clip_spheres("target", &[Vec3::default()]));
    let far = Vec3::new(0., 0., -500.);
    let mut source = clip_spheres("source", &[far; 3]);
    source
        .molecule_mut()
        .add_coord_set(CoordSet::from_vec3(&[Vec3::new(2., 0., 0.), far, far]));
    assert!(source.set_display_state(1));
    source.molecule_mut().atoms_slice_mut()[1].repr.visible_reps = RepMask::NONE;
    source
        .state_mut()
        .set_transform(Mat4::new_translation(Vec3::new(-2., 0., -8.)));
    let mut on_axis = IDENTITY_INSTANCE;
    on_axis[3][2] = -12.;
    let mut side = on_axis;
    side[3][0] = 1000.;
    source.state_mut().instances = Some(InstanceTable {
        groups: vec![InstanceGroup {
            indices: vec![0, 1],
        }],
        copies: [on_axis, side]
            .map(|transform| ObjectInstance {
                group: 0,
                transform,
            })
            .into(),
    });
    session.registry.add(source);
    let mut viewer = crate::SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    viewer.zoom_on("target", 0.);
    let view = viewer.camera().view();
    assert!(
        (view.position.z + 20. ..view.position.z + 24.).contains(&view.clip_back),
        "{view:?}"
    );
    assert_eq!(view.clip_front, 0.1);
    viewer
        .objects_mut()
        .get_molecule_mut("source")
        .unwrap()
        .set_draw_reps(RepMask::NONE);
    viewer.zoom_on("target", 0.);
    let mut expected = Camera::new();
    expected.zoom_to(Vec3::default(), Vec3::default(), 0.);
    assert_eq!(
        viewer.camera().view().to_pymol_array(),
        expected.view().to_pymol_array()
    );
}

#[test]
fn automatic_clip_tests_only_sides_and_eye_at_the_framing_aspect() {
    let mut session = Session::new();
    session.camera.resize_viewport(800, 400);
    session.camera.set_framing_viewport(400, 800);
    session
        .registry
        .add(clip_spheres("target", &[Vec3::default()]));
    session
        .registry
        .add(clip_spheres("side", &[Vec3::new(5., 0., -25.)]));
    let mut disabled = clip_spheres("disabled", &[Vec3::new(0., 0., -500.)]);
    disabled.disable();
    session.registry.add(disabled);
    session.registry.add(clip_spheres(
        "behind",
        &[Vec3::new(-50., -50., 30.), Vec3::new(50., 50., 30.)],
    ));
    let mut viewer = crate::SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (800, 400),
        needs_redraw: &mut false,
    };
    viewer.zoom_on("target", 0.);
    let reference = viewer.camera().current_view();
    assert_eq!(reference.clip_back, 15.);
    viewer
        .objects_mut()
        .add(clip_spheres("edge", &[Vec3::new(3., 0., -25.)]));
    viewer.zoom_on("target", 0.);
    assert!(viewer.camera().view().clip_back > 35.);
    viewer.settings_mut().ui.orthoscopic = true;
    viewer
        .objects_mut()
        .get_molecule_mut("behind")
        .unwrap()
        .disable();
    viewer.zoom_on("target", 0.);
    assert_eq!(viewer.camera().view().clip_back, reference.clip_back);
}
