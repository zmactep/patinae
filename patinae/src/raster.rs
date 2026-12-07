//! Scene preparation shared by native viewport and windowless raster captures.
use std::path::Path;

use patinae_color::{NamedPalette, ThemedPalette};
use patinae_render::{RenderInput, RenderState, SceneLod};
use patinae_scene::bridge::{
    configure_frame_effects, frame_uniforms_from_camera, visit_render_scene_deferred,
    ResolvedSceneMarkers, ResolvedSceneStrokes,
};
use patinae_scene::{Camera, ObjectRegistry, ViewerError};
use patinae_settings::{ResolvedSettings, Settings};

#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_png(
    state: &mut RenderState,
    path: &Path,
    width: u32,
    height: u32,
    camera: &Camera,
    registry: &mut ObjectRegistry,
    settings: &Settings,
    named: &NamedPalette,
    themed: &ThemedPalette,
    clear_color: [f32; 3],
) -> Result<(), ViewerError> {
    // Build per-atom colours + render objects via the same bridges the
    // live frame uses, so the captured PNG matches the on-screen scene
    // (modulo resolution).
    // Capture path doesn't have access to a `Session`; render with no
    // markers (selection / hover overlays are interactive UI affordances
    // and don't belong in offscreen captures).
    let markers = ResolvedSceneMarkers::default();
    let mut object_inputs = Vec::new();
    let mut map_inputs = Vec::new();
    visit_render_scene_deferred(
        registry,
        settings,
        named,
        themed,
        &markers,
        &mut |_name, obj| object_inputs.push(obj),
        &mut |_name, map| map_inputs.push(map),
    );
    let mut resolved_strokes = ResolvedSceneStrokes::default();
    resolved_strokes.rebuild(registry, settings, named);
    let stroke_inputs = resolved_strokes.render_inputs();

    let frame = frame_uniforms_from_camera(camera, settings, (width, height), clear_color);

    let resolved = ResolvedSettings::resolve(settings, None);
    let lod = object_inputs
        .first()
        .map(|o| o.lod)
        .unwrap_or(SceneLod::Auto);
    let input = RenderInput {
        objects: &object_inputs,
        maps: &map_inputs,
        strokes: &stroke_inputs,
        settings: &resolved,
        lod,
    };

    configure_frame_effects(state, settings, named);
    state.set_clear_color(clear_color, settings.ui.opaque_background);

    patinae_render::capture::capture_png(state, path, width, height, &frame, &input)
        .map_err(|e| ViewerError::capture_error(e.to_string()))?;
    drop(object_inputs);
    registry.clear_all_dirty_objects();

    Ok(())
}
