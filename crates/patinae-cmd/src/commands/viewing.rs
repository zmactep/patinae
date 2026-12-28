//! Viewing commands: zoom, center, orient, reset, clip, move, turn, origin, view

use std::f32::consts::PI;

use lin_alg::f32::{Mat4, Vec3};
use patinae_algos::svd3;
use patinae_scene::Object;

use super::selecting::{self, selection_state, SelectionState};
use crate::args::{ArgValue, ParsedCommand};
use crate::command::{ArgHint, Command, CommandContext, CommandRegistry, ViewerLike};
use crate::command_help;
use crate::error::{CmdError, CmdResult};
use crate::helpers::{
    collect_selection_coords, coord_extent, resolve_object_names, selection_extent, ResolvedNames,
};

/// Apply an axis-angle rotation to the camera's rotation matrix.
fn apply_camera_rotation(
    camera: &mut patinae_scene::Camera,
    angle_deg: f32,
    ax: f32,
    ay: f32,
    az: f32,
) {
    let angle_rad = angle_deg * PI / 180.0;
    let len = (ax * ax + ay * ay + az * az).sqrt();
    if len < 1e-10 {
        return;
    }
    let axis = Vec3::new(ax / len, ay / len, az / len);
    camera.rotate(axis, angle_rad);
}

/// Register viewing commands
pub fn register(registry: &mut CommandRegistry) {
    registry.register(ZoomCommand);
    registry.register(CenterCommand);
    registry.register(OrientCommand);
    registry.register(ResetCommand);
    registry.register(ClipCommand);
    registry.register(GetViewCommand);
    registry.register(SetViewCommand);
    registry.register(MoveCommand);
    registry.register(TurnCommand);
    registry.register(OriginCommand);
    registry.register(ViewCommand);
    registry.register(ViewportCommand);
    registry.register(FullScreenCommand);
}

// ============================================================================
// zoom command
// ============================================================================

struct ZoomCommand;

impl Command for ZoomCommand {
    fn name(&self) -> &str {
        "zoom"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Selection]
    }

    command_help! {
        CMD "zoom"
        DESCRIPTION [
            "scales and translates the camera to cover the indicated selection.",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "selection to zoom to", "all" },
            { "buffer", "float", "extra space around selection in Angstroms", "0" },
            { "state", "integer", "state to zoom to", "0 = current" },
            { "complete", "0/1", "if 1, always do a complete zoom", "0" },
            { "animate", "float", "animation time in seconds", "0" },
        ]
        EXAMPLES [
            "zoom",
            "zoom chain A",
            "zoom organic, buffer=5",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let selection = args.str_arg_or(0, "selection", "all");
        let buffer = args.float_arg_or(1, "buffer", 0.0) as f32;
        let _state = args.int_arg_or(2, "state", 0);
        let complete = args.int_arg_or(3, "complete", 0) != 0;
        let _animate = args.float_arg_or(4, "animate", 0.0);

        match resolve_object_names(ctx.viewer.objects(), selection) {
            ResolvedNames::All => {
                ctx.viewer.zoom_all(buffer);
                if !ctx.quiet {
                    ctx.print(" Zoomed to all objects");
                }
                return Ok(());
            }
            ResolvedNames::Matched(names) => {
                ctx.viewer.zoom_on(&names[0], buffer);
                if !ctx.quiet {
                    ctx.print(&format!(" Zoomed to \"{}\"", names[0]));
                }
                return Ok(());
            }
            ResolvedNames::Unresolved => {}
        }

        let selected = selecting::query(ctx.viewer, selection, None)?;
        let (min, max) = coord_extent(selected.world_coords(false))
            .ok_or_else(|| CmdError::selection(format!("No atoms matching '{selection}'")))?;
        if complete {
            let center = (min + max) * 0.5;
            let radius_sq = selected
                .world_coords(false)
                .map(|coord| (coord - center).magnitude_squared())
                .fold(0.0, f32::max);
            ctx.viewer.zoom_to_sphere(center, radius_sq.sqrt(), buffer);
        } else {
            ctx.viewer.zoom_to(min, max, buffer);
        }
        if !ctx.quiet {
            ctx.print(&format!(" Zoomed to \"{}\"", selection));
        }
        Ok(())
    }
}

// ============================================================================
// center command
// ============================================================================

struct CenterCommand;

impl Command for CenterCommand {
    fn name(&self) -> &str {
        "center"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Selection]
    }

    command_help! {
        CMD "center"
        DESCRIPTION [
            "translates the camera origin to the center of the selection.",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "selection to center on", "all" },
            { "state", "integer", "state to center on", "0" },
            { "origin", "0/1", "also set origin", "1" },
            { "animate", "float", "animation time in seconds", "0" },
        ]
        EXAMPLES [
            "center",
            "center chain A",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let selection = args.str_arg_or(0, "selection", "all");

        match resolve_object_names(ctx.viewer.objects(), selection) {
            ResolvedNames::All => {
                ctx.viewer.center_all();
                if !ctx.quiet {
                    ctx.print(" Centered on all objects");
                }
                return Ok(());
            }
            ResolvedNames::Matched(names) => {
                ctx.viewer.center_on(&names[0]);
                if !ctx.quiet {
                    ctx.print(&format!(" Centered on \"{}\"", names[0]));
                }
                return Ok(());
            }
            ResolvedNames::Unresolved => {}
        }

        // Try as selection expression (resi 28, chain A, name CA, etc.)
        if let Some((min, max)) = selection_extent(ctx.viewer, selection)? {
            ctx.viewer.camera_mut().center_to(min, max);
            ctx.viewer.request_redraw();
            if !ctx.quiet {
                ctx.print(&format!(" Centered on \"{}\"", selection));
            }
            return Ok(());
        }

        Err(CmdError::selection(format!(
            "No atoms matching '{}'",
            selection
        )))
    }
}

// ============================================================================
// orient command
// ============================================================================

struct OrientCommand;

impl Command for OrientCommand {
    fn name(&self) -> &str {
        "orient"
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Selection]
    }

    command_help! {
        CMD "orient"
        DESCRIPTION [
            "aligns the principal axes of the selection with the camera.",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "selection to orient", "all" },
            { "state", "integer", "state to orient", "0" },
            { "animate", "float", "animation time in seconds", "0" },
        ]
        EXAMPLES [
            "orient",
            "orient polymer",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let selection = args.str_arg_or(0, "selection", "all");

        // 1. Collect coordinates from the selection
        let coords = collect_selection_coords(ctx.viewer, selection)?;
        if coords.is_empty() {
            return Err(CmdError::selection(format!(
                "No atoms matching '{}'",
                selection
            )));
        }

        // 2. Compute centroid and bounds from the same resolved coordinates.
        let n = coords.len() as f32;
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        let mut cz = 0.0f32;
        let mut min = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut max = Vec3::new(f32::MIN, f32::MIN, f32::MIN);
        for c in &coords {
            cx += c.x;
            cy += c.y;
            cz += c.z;
            min.x = min.x.min(c.x);
            min.y = min.y.min(c.y);
            min.z = min.z.min(c.z);
            max.x = max.x.max(c.x);
            max.y = max.y.max(c.y);
            max.z = max.z.max(c.z);
        }
        cx /= n;
        cy /= n;
        cz /= n;

        // 3. Build moment of inertia tensor (3×3 symmetric matrix)
        //    Moment of inertia tensor:
        //    d[i][i] = Σ(|r|² - r_i²)
        //    d[i][j] = -Σ(r_i * r_j)   for i ≠ j
        let mut inertia = [[0.0f32; 3]; 3];
        for c in &coords {
            let dx = c.x - cx;
            let dy = c.y - cy;
            let dz = c.z - cz;
            let r2 = dx * dx + dy * dy + dz * dz;

            inertia[0][0] += r2 - dx * dx;
            inertia[0][1] += -dx * dy;
            inertia[0][2] += -dx * dz;
            inertia[1][0] += -dy * dx;
            inertia[1][1] += r2 - dy * dy;
            inertia[1][2] += -dy * dz;
            inertia[2][0] += -dz * dx;
            inertia[2][1] += -dz * dy;
            inertia[2][2] += r2 - dz * dz;
        }

        // 4. Eigendecompose via SVD (for symmetric PSD, SVD = eigendecomposition)
        //    svd3 takes column-major [[f32; 3]; 3] — symmetric matrix is its own transpose
        let svd = svd3(&inertia);

        // svd.u columns are eigenvectors, svd.s are eigenvalues (sorted descending)
        // svd.u[col][row] in column-major layout

        // 5. Build rotation matrix from eigenvectors
        let mut rot_cols = [
            [svd.u[0][0], svd.u[0][1], svd.u[0][2]], // column 0 (largest eigenvalue)
            [svd.u[1][0], svd.u[1][1], svd.u[1][2]], // column 1
            [svd.u[2][0], svd.u[2][1], svd.u[2][2]], // column 2 (smallest eigenvalue)
        ];

        // Normalize columns
        for col in &mut rot_cols {
            let len = (col[0] * col[0] + col[1] * col[1] + col[2] * col[2]).sqrt();
            if len > 1e-10 {
                col[0] /= len;
                col[1] /= len;
                col[2] /= len;
            }
        }

        // Ensure right-handedness: cross(col0, col1) should align with col2
        let cross = [
            rot_cols[0][1] * rot_cols[1][2] - rot_cols[0][2] * rot_cols[1][1],
            rot_cols[0][2] * rot_cols[1][0] - rot_cols[0][0] * rot_cols[1][2],
            rot_cols[0][0] * rot_cols[1][1] - rot_cols[0][1] * rot_cols[1][0],
        ];
        let dot = cross[0] * rot_cols[2][0] + cross[1] * rot_cols[2][1] + cross[2] * rot_cols[2][2];
        if dot < 0.0 {
            rot_cols[2][0] = -rot_cols[2][0];
            rot_cols[2][1] = -rot_cols[2][1];
            rot_cols[2][2] = -rot_cols[2][2];
        }

        // 6. Build Mat4 from column-major rotation
        //    Mat4 stores column-major: data[col*4 + row]
        let mut rotation = Mat4::new_identity();
        rotation.data[0] = rot_cols[0][0];
        rotation.data[1] = rot_cols[0][1];
        rotation.data[2] = rot_cols[0][2];
        rotation.data[4] = rot_cols[1][0];
        rotation.data[5] = rot_cols[1][1];
        rotation.data[6] = rot_cols[1][2];
        rotation.data[8] = rot_cols[2][0];
        rotation.data[9] = rot_cols[2][1];
        rotation.data[10] = rot_cols[2][2];

        // 7. Reorder axes: smallest eigenvalue → X, largest → Z
        //    SVD returns s[0] >= s[1] >= s[2], so column 0 has the largest
        //    eigenvalue and column 2 the smallest. We need to swap columns
        //    0 ↔ 2 so the most spread axis maps to Z.
        //    A 90° rotation around Y swaps X ↔ Z.
        let old_rotation = ctx.viewer.camera().view().rotation.clone();
        ctx.viewer.camera_mut().view_mut().rotation = rotation;
        apply_camera_rotation(ctx.viewer.camera_mut(), 90.0, 0.0, 1.0, 0.0);

        // 8. Choose orientation closest to previous view (minimize perturbation)
        let new_rotation = ctx.viewer.camera().view().rotation.clone();

        // Compare each axis direction with old rotation
        let x_dot = old_rotation.data[0] * new_rotation.data[0]
            + old_rotation.data[4] * new_rotation.data[4]
            + old_rotation.data[8] * new_rotation.data[8];
        let y_dot = old_rotation.data[1] * new_rotation.data[1]
            + old_rotation.data[5] * new_rotation.data[5]
            + old_rotation.data[9] * new_rotation.data[9];
        let z_dot = old_rotation.data[2] * new_rotation.data[2]
            + old_rotation.data[6] * new_rotation.data[6]
            + old_rotation.data[10] * new_rotation.data[10];

        // If two axes flip, do a 180° rotation around the third to correct
        if x_dot > 0.0 && y_dot < 0.0 && z_dot < 0.0 {
            apply_camera_rotation(ctx.viewer.camera_mut(), 180.0, 1.0, 0.0, 0.0);
        } else if x_dot < 0.0 && y_dot > 0.0 && z_dot < 0.0 {
            apply_camera_rotation(ctx.viewer.camera_mut(), 180.0, 0.0, 1.0, 0.0);
        } else if x_dot < 0.0 && y_dot < 0.0 && z_dot > 0.0 {
            apply_camera_rotation(ctx.viewer.camera_mut(), 180.0, 0.0, 0.0, 1.0);
        }

        // 9. Fit the bounds already accumulated before changing the camera.
        ctx.viewer.zoom_to(min, max, 0.0);

        if !ctx.quiet {
            ctx.print(&format!(" Oriented to \"{}\"", selection));
        }

        Ok(())
    }
}

// ============================================================================
// reset command
// ============================================================================

struct ResetCommand;

impl Command for ResetCommand {
    fn name(&self) -> &str {
        "reset"
    }

    command_help! {
        CMD "reset"
        DESCRIPTION [
            "resets the camera to the default view.",
        ]
        REQUIRED []
        OPTIONAL [
            { "object", "string", "object to reset", "all" },
        ]
        EXAMPLES [
            "reset",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        _args: &ParsedCommand,
    ) -> CmdResult {
        ctx.viewer.reset_view();

        if !ctx.quiet {
            ctx.print(" Reset view");
        }

        Ok(())
    }
}

// ============================================================================
// clip command
// ============================================================================

struct ClipCommand;

fn clip_atoms(viewer: &mut dyn ViewerLike, args: &ParsedCommand, distance: f32) -> CmdResult {
    let selection = match args.arg(2, "selection") {
        None | Some(ArgValue::None) => "all",
        Some(ArgValue::String(text)) if text.trim().is_empty() => "all",
        Some(ArgValue::String(text)) => text.as_str(),
        _ => {
            return Err(CmdError::invalid_arg(
                "selection",
                "expected an atom selection",
            ))
        }
    };
    let state = selection_state(args, 3)?;
    let selected = selecting::query(viewer, selection, state.query_index())?;
    let points = selected.world_coords(matches!(state, SelectionState::All));
    let view = viewer
        .camera()
        .clipped_to_points(points, distance)
        .ok_or_else(|| {
            CmdError::selection(format!("No usable clipping interval for '{selection}'"))
        })?;
    viewer.camera_mut().set_view(view);
    Ok(())
}

impl Command for ClipCommand {
    fn name(&self) -> &str {
        "clip"
    }

    command_help! {
        CMD "clip"
        DESCRIPTION [
            "alters the near and far clipping planes.",
        ]
        REQUIRED [
            { "mode", "string", "clipping mode" } => [
                "near: adjust near clipping plane",
                "far: adjust far clipping plane",
                "move: move both planes",
                "slab: set thickness around the rotation center",
                "atoms: pad the depth range of selected atom centers on both sides",
            ],
            { "distance", "float", "distance in angstroms (per-side padding for atoms)" },
        ]
        OPTIONAL [
            { "selection", "string", "reference atoms for atoms mode", "all" },
            { "state", "integer", "atoms mode: 0 = all states, -1 = displayed, positive = one-based state", "0" },
        ]
        EXAMPLES [
            "clip near, -5",
            "clip far, 10",
            "clip slab, 20",
            "clip atoms, 5, organic",
            "clip atoms, 2, chain A, state=-1",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[
            ArgHint::Keywords(&["near", "far", "move", "slab", "atoms"]),
            ArgHint::None,
            ArgHint::Selection,
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let mode = args
            .str_arg(0, "mode")
            .ok_or_else(|| CmdError::missing_argument("mode".to_string()))?;
        let distance = args
            .float_arg(1, "distance")
            .ok_or_else(|| CmdError::missing_argument("distance".to_string()))?
            as f32;

        if !distance.is_finite() {
            return Err(CmdError::invalid_arg(
                "distance",
                "expected a finite distance",
            ));
        }
        match mode.to_ascii_lowercase().as_str() {
            "near" => ctx.viewer.camera_mut().adjust_clip(distance, 0.),
            "far" => ctx.viewer.camera_mut().adjust_clip(0., distance),
            "move" => ctx.viewer.camera_mut().adjust_clip(distance, distance),
            "atoms" => clip_atoms(ctx.viewer, args, distance)?,
            "slab" if distance > 0. => ctx.viewer.camera_mut().set_slab(distance),
            "slab" => {
                return Err(CmdError::invalid_arg(
                    "distance",
                    "slab thickness must be positive",
                ))
            }
            _ => {
                return Err(CmdError::invalid_arg(
                    "mode",
                    format!("unknown clip mode: {mode}"),
                ))
            }
        }
        ctx.viewer.set_viewport_image(None);

        if !ctx.quiet {
            let view = ctx.viewer.camera().view();
            ctx.print(&format!(
                " Clip: near={:.1}, far={:.1}",
                view.clip_front, view.clip_back
            ));
        }

        Ok(())
    }
}

// ============================================================================
// get_view command
// ============================================================================

struct GetViewCommand;

impl Command for GetViewCommand {
    fn name(&self) -> &str {
        "get_view"
    }

    command_help! {
        CMD "get_view"
        DESCRIPTION [
            "returns the current view matrix as a tuple of 18 values.",
        ]
        REQUIRED []
        OPTIONAL [
            { "output", "0/1/2", "output mode", "0" },
        ]
        EXAMPLES [
            "get_view",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        _args: &ParsedCommand,
    ) -> CmdResult {
        let view = ctx.viewer.camera().current_view();

        // Format view as set_view command output.
        let mut output = String::from("### cut below here and paste into the command line ###\n");
        output.push_str("set_view (\\\n");

        // Rotation matrix (4x4, but we output 3x3 part for cross-compatibility)
        let r = &view.rotation;
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6},\\\n",
            r.data[0], r.data[1], r.data[2]
        ));
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6},\\\n",
            r.data[4], r.data[5], r.data[6]
        ));
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6},\\\n",
            r.data[8], r.data[9], r.data[10]
        ));

        // Camera position
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6},\\\n",
            view.position.x, view.position.y, view.position.z
        ));

        // Origin
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6},\\\n",
            view.origin.x, view.origin.y, view.origin.z
        ));

        // Clip planes and FOV
        output.push_str(&format!(
            "  {:12.6}, {:12.6}, {:12.6} )\n",
            view.clip_front, view.clip_back, view.fov
        ));

        output.push_str("### cut above here and paste into the command line ###");

        ctx.print(&output);

        Ok(())
    }
}

// ============================================================================
// set_view command
// ============================================================================

struct SetViewCommand;

impl Command for SetViewCommand {
    fn name(&self) -> &str {
        "set_view"
    }

    command_help! {
        CMD "set_view"
        DESCRIPTION [
            "sets the camera view matrix from a tuple of 18 values.",
        ]
        REQUIRED [
            { "view", "tuple of 18 floats", "the view matrix" },
        ]
        OPTIONAL []
        EXAMPLES [
            "set_view (\\",
            "  1.0, 0.0, 0.0,\\",
            "  0.0, 1.0, 0.0,\\",
            "  0.0, 0.0, 1.0,\\",
            "  0.0, 0.0, -50.0,\\",
            "  0.0, 0.0, 0.0,\\",
            "  10.0, 100.0, 0.0)",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        // Parse the view values
        // Accept a tuple as the argument.
        let arg0 = args
            .get_arg(0)
            .ok_or_else(|| CmdError::missing_argument("view".to_string()))?;

        let values: Vec<f32> = match arg0 {
            crate::args::ArgValue::List(items) => items
                .iter()
                .filter_map(|v| v.as_float().map(|f| f as f32))
                .collect(),
            crate::args::ArgValue::String(s) => {
                // Try to parse as comma-separated values
                let s = s.trim_matches(|c| c == '(' || c == ')');
                s.split(',')
                    .filter_map(|v| v.trim().parse::<f32>().ok())
                    .collect()
            }
            _ => return Err(CmdError::invalid_arg("view", "expected tuple of 18 values")),
        };

        if values.len() < 18 {
            return Err(CmdError::invalid_arg(
                "view",
                format!("expected 18 values, got {}", values.len()),
            ));
        }

        let view = ctx.viewer.camera_mut().view_mut();

        // Set rotation matrix (3x3 -> 4x4)
        // PSE format uses row-major 3x3, we use column-major 4x4
        let mut rotation_data = [[0.0f32; 4]; 4];
        rotation_data[0] = [values[0], values[1], values[2], 0.0];
        rotation_data[1] = [values[3], values[4], values[5], 0.0];
        rotation_data[2] = [values[6], values[7], values[8], 0.0];
        rotation_data[3] = [0.0, 0.0, 0.0, 1.0];
        view.rotation = Mat4::from(rotation_data);

        // Set camera position
        view.position = Vec3::new(values[9], values[10], values[11]);

        // Set origin
        view.origin = Vec3::new(values[12], values[13], values[14]);

        // Set clip planes and FOV
        view.clip_front = values[15];
        view.clip_back = values[16];
        view.fov = values[17];

        ctx.viewer.request_redraw();

        if !ctx.quiet {
            ctx.print(" View set");
        }

        Ok(())
    }
}

// ============================================================================
// move command
// ============================================================================

struct MoveCommand;

impl Command for MoveCommand {
    fn name(&self) -> &str {
        "move"
    }

    command_help! {
        CMD "move"
        DESCRIPTION [
            "translates the camera about one of the three primary axes.",
        ]
        REQUIRED [
            { "axis", "x/y/z", "axis along which to translate" },
            { "distance", "float", "distance to move in Angstroms" },
        ]
        OPTIONAL []
        NOTES("NOTES") [
            "Positive x moves right, positive y moves up, positive z moves",
            "toward the viewer.",
        ]
        EXAMPLES [
            "move x, 3",
            "move y, -1",
            "move z, 10",
        ]
        SEE ALSO [
            "turn, rotate, translate, zoom, center, clip",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Keywords(&["x", "y", "z"]), ArgHint::None]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let axis = args
            .str_arg(0, "axis")
            .ok_or_else(|| CmdError::missing_argument("axis".to_string()))?;
        let distance = args
            .float_arg(1, "distance")
            .ok_or_else(|| CmdError::missing_argument("distance".to_string()))?
            as f32;

        // Create translation vector based on axis
        let delta = match axis.to_lowercase().as_str() {
            "x" => Vec3::new(distance, 0.0, 0.0),
            "y" => Vec3::new(0.0, distance, 0.0),
            "z" => Vec3::new(0.0, 0.0, distance),
            _ => {
                return Err(CmdError::invalid_arg(
                    "axis",
                    format!("unknown axis '{}'. Use x, y, or z.", axis),
                ));
            }
        };

        // Apply translation to camera
        ctx.viewer.camera_mut().translate(delta);
        ctx.viewer.request_redraw();

        if !ctx.quiet {
            ctx.print(&format!(" Moved {} by {:.3}", axis, distance));
        }

        Ok(())
    }
}

// ============================================================================
// turn command
// ============================================================================

struct TurnCommand;

impl Command for TurnCommand {
    fn name(&self) -> &str {
        "turn"
    }

    command_help! {
        CMD "turn"
        DESCRIPTION [
            "rotates the camera about one of the three primary axes,",
            "centered at the origin.",
        ]
        REQUIRED [
            { "axis", "x/y/z", "axis about which to rotate" },
            { "angle", "float", "degrees of rotation" },
        ]
        OPTIONAL []
        NOTES("NOTES") [
            "Rotations follow the right-hand rule. For example, a positive",
            "rotation about the y-axis will rotate the view to the right.",
        ]
        EXAMPLES [
            "turn x, 90",
            "turn y, 45",
            "turn z, -30",
        ]
        SEE ALSO [
            "move, rotate, translate, zoom, center, clip",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Keywords(&["x", "y", "z"]), ArgHint::None]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let axis = args
            .str_arg(0, "axis")
            .ok_or_else(|| CmdError::missing_argument("axis".to_string()))?;
        let angle_deg =
            args.float_arg(1, "angle")
                .ok_or_else(|| CmdError::missing_argument("angle".to_string()))? as f32;

        // Convert to radians
        let angle_rad = angle_deg * PI / 180.0;

        // Apply rotation based on axis
        match axis.to_lowercase().as_str() {
            "x" => ctx.viewer.camera_mut().rotate_x(angle_rad),
            "y" => ctx.viewer.camera_mut().rotate_y(angle_rad),
            "z" => ctx.viewer.camera_mut().rotate_z(angle_rad),
            _ => {
                return Err(CmdError::invalid_arg(
                    "axis",
                    format!("unknown axis '{}'. Use x, y, or z.", axis),
                ));
            }
        };

        ctx.viewer.request_redraw();

        if !ctx.quiet {
            ctx.print(&format!(" Turned {} by {:.1} degrees", axis, angle_deg));
        }

        Ok(())
    }
}

// ============================================================================
// origin command
// ============================================================================

struct OriginCommand;

impl Command for OriginCommand {
    fn name(&self) -> &str {
        "origin"
    }

    command_help! {
        CMD "origin"
        DESCRIPTION [
            "sets the center of rotation about a selection or position.",
            "If an object name is specified, it can be used to set the center of",
            "rotation for the object (for use in animation and editing).",
        ]
        REQUIRED []
        OPTIONAL [
            { "selection", "string", "selection-expression or name-list", "(all)" },
            { "object", "string", "object name", "none" },
            { "position", "[x, y, z]", "explicit position coordinates", "none" },
            { "state", "integer", "state to use for coordinates", "0" },
        ]
        EXAMPLES [
            "origin chain A",
            "origin position=[1.0, 2.0, 3.0]",
            "origin resi 100",
        ]
        SEE ALSO [
            "zoom, orient, center, reset",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Selection]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        // Check for explicit position first
        if let Some(position_arg) = args.get_named("position") {
            let position = parse_position_from_arg(position_arg)?;
            ctx.viewer.camera_mut().view_mut().origin = position;
            ctx.viewer.request_redraw();

            if !ctx.quiet {
                ctx.print(&format!(
                    " Origin set to [{:.3}, {:.3}, {:.3}]",
                    position.x, position.y, position.z
                ));
            }
            return Ok(());
        }

        let selection = args.str_arg_or(0, "selection", "all");

        match resolve_object_names(ctx.viewer.objects(), selection) {
            ResolvedNames::All => {
                if let Some((min, max)) = ctx.viewer.objects().extent() {
                    let center = Vec3::new(
                        (min.x + max.x) * 0.5,
                        (min.y + max.y) * 0.5,
                        (min.z + max.z) * 0.5,
                    );
                    ctx.viewer.camera_mut().view_mut().origin = center;
                    ctx.viewer.request_redraw();
                    if !ctx.quiet {
                        ctx.print(&format!(
                            " Origin set to [{:.3}, {:.3}, {:.3}]",
                            center.x, center.y, center.z
                        ));
                    }
                } else if !ctx.quiet {
                    ctx.print(" No objects to set origin from");
                }
                return Ok(());
            }
            ResolvedNames::Matched(names) => {
                let name = &names[0];
                if let Some(mol) = ctx.viewer.objects().get_molecule(name) {
                    if let Some((min, max)) = mol.extent() {
                        let center = Vec3::new(
                            (min.x + max.x) * 0.5,
                            (min.y + max.y) * 0.5,
                            (min.z + max.z) * 0.5,
                        );
                        ctx.viewer.camera_mut().view_mut().origin = center;
                        ctx.viewer.request_redraw();
                        if !ctx.quiet {
                            ctx.print(&format!(
                                " Origin set to \"{}\" at [{:.3}, {:.3}, {:.3}]",
                                name, center.x, center.y, center.z
                            ));
                        }
                        return Ok(());
                    }
                }
            }
            ResolvedNames::Unresolved => {}
        }

        // Try as selection expression (resi 28, chain A, name CA, etc.)
        if let Some((min, max)) = selection_extent(ctx.viewer, selection)? {
            let center = Vec3::new(
                (min.x + max.x) * 0.5,
                (min.y + max.y) * 0.5,
                (min.z + max.z) * 0.5,
            );
            ctx.viewer.camera_mut().view_mut().origin = center;
            ctx.viewer.request_redraw();
            if !ctx.quiet {
                ctx.print(&format!(
                    " Origin set to \"{}\" at [{:.3}, {:.3}, {:.3}]",
                    selection, center.x, center.y, center.z
                ));
            }
            return Ok(());
        }

        Err(CmdError::selection(format!(
            "No atoms matching '{}'",
            selection
        )))
    }
}

/// Parse a position vector from an argument value
fn parse_position_from_arg(arg: &crate::args::ArgValue) -> Result<Vec3, CmdError> {
    use crate::args::ArgValue;

    match arg {
        ArgValue::List(items) if items.len() >= 3 => {
            let x = items
                .first()
                .and_then(|v| v.as_float())
                .ok_or_else(|| CmdError::invalid_arg("position", "invalid x coordinate"))?
                as f32;
            let y = items
                .get(1)
                .and_then(|v| v.as_float())
                .ok_or_else(|| CmdError::invalid_arg("position", "invalid y coordinate"))?
                as f32;
            let z = items
                .get(2)
                .and_then(|v| v.as_float())
                .ok_or_else(|| CmdError::invalid_arg("position", "invalid z coordinate"))?
                as f32;
            Ok(Vec3::new(x, y, z))
        }
        ArgValue::String(s) => {
            // Try to parse "[x, y, z]" format
            let s = s.trim().trim_matches(|c| c == '[' || c == ']');
            let parts: Vec<&str> = s.split(',').collect();
            if parts.len() >= 3 {
                let x = parts[0]
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CmdError::invalid_arg("position", "invalid x coordinate"))?;
                let y = parts[1]
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CmdError::invalid_arg("position", "invalid y coordinate"))?;
                let z = parts[2]
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CmdError::invalid_arg("position", "invalid z coordinate"))?;
                Ok(Vec3::new(x, y, z))
            } else {
                Err(CmdError::invalid_arg(
                    "position",
                    "expected [x, y, z] format",
                ))
            }
        }
        _ => Err(CmdError::invalid_arg(
            "position",
            "expected [x, y, z] format",
        )),
    }
}

// ============================================================================
// view command
// ============================================================================

struct ViewCommand;

impl Command for ViewCommand {
    fn name(&self) -> &str {
        "view"
    }

    command_help! {
        CMD "view"
        DESCRIPTION [
            "saves and restores named camera views.",
            "",
            "Unlike \"scene\", \"view\" only stores camera state (rotation, position,",
            "origin, clipping planes, FOV) without colors, representations, or",
            "frame state.",
        ]
        REQUIRED [
            { "key", "string", "view name, or * for all views" },
        ]
        OPTIONAL [
            { "action", "string", "store, recall, or clear", "recall" },
            { "animate", "float", "animation duration in seconds", "0" },
        ]
        NOTES("NOTES") [
            "Views F1 through F12 are automatically bound to function keys",
            "provided that \"set_key\" has not been used to redefine the",
            "behavior of the respective key, and that a \"scene\" has not been",
            "defined for that key.",
        ]
        EXAMPLES [
            "view F1, store          # Store current view as \"F1\"",
            "view F1                 # Recall view \"F1\"",
            "view F1, recall, 1.0    # Recall with 1 second animation",
            "view F1, clear          # Delete view \"F1\"",
            "view *, clear           # Delete all views",
        ]
        SEE ALSO [
            "scene, get_view, set_view",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[
            ArgHint::None,
            ArgHint::Keywords(&["store", "recall", "clear"]),
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let key = args.str_arg_or(0, "key", "");
        let action = args.str_arg_or(1, "action", "recall");
        let animate = args.float_arg_or(2, "animate", 0.0) as f32;

        // Handle wildcard key for listing/clearing
        if key == "*" {
            match action.to_lowercase().as_str() {
                "clear" => {
                    ctx.viewer.view_clear();
                    if !ctx.quiet {
                        ctx.print(" All views cleared.");
                    }
                }
                _ => {
                    // List all views
                    let views = ctx.viewer.view_list();
                    if views.is_empty() {
                        ctx.print(" No views stored.");
                    } else {
                        ctx.print(&format!(" Stored views: {}", views.join(", ")));
                    }
                }
            }
            return Ok(());
        }

        match action.to_lowercase().as_str() {
            "store" => {
                if key.is_empty() {
                    return Err(CmdError::missing_argument("key".to_string()));
                }
                ctx.viewer.view_store(key);
                if !ctx.quiet {
                    ctx.print(&format!(" View \"{}\" stored.", key));
                }
            }

            "recall" | "" => {
                if key.is_empty() {
                    return Err(CmdError::missing_argument("key".to_string()));
                }
                ctx.viewer
                    .view_recall(key, animate)
                    .map_err(|e| CmdError::invalid_arg("key", e))?;
                if !ctx.quiet {
                    ctx.print(&format!(" View \"{}\" recalled.", key));
                }
            }

            "clear" | "delete" => {
                if key.is_empty() {
                    ctx.viewer.view_clear();
                    if !ctx.quiet {
                        ctx.print(" All views cleared.");
                    }
                } else if ctx.viewer.view_delete(key) {
                    if !ctx.quiet {
                        ctx.print(&format!(" View \"{}\" deleted.", key));
                    }
                } else {
                    return Err(CmdError::invalid_arg(
                        "key",
                        format!("View '{}' not found.", key),
                    ));
                }
            }

            _ => {
                return Err(CmdError::invalid_arg(
                    "action",
                    format!("unknown action '{}'. Use store, recall, or clear.", action),
                ));
            }
        }

        Ok(())
    }
}

// ============================================================================
// viewport command
// ============================================================================

struct ViewportCommand;

impl Command for ViewportCommand {
    fn name(&self) -> &str {
        "viewport"
    }

    command_help! {
        CMD "viewport"
        DESCRIPTION [
            "sets the frame size for camera fitting and image or movie export.",
        ]
        REQUIRED []
        OPTIONAL [
            { "width", "integer", "width in pixels", "current" },
            { "height", "integer", "height in pixels", "current" },
        ]
        NOTES("NOTES") [
            "Set the size before orient or zoom. This does not resize the window",
            "or change saved camera views. A single axis preserves the aspect ratio.",
            "",
            "If no arguments are given, the current viewport size is displayed.",
        ]
        EXAMPLES [
            "viewport                # Show current size",
            "viewport 800, 600       # Set to 800x600",
            "viewport 1920, 1080     # Set to 1920x1080",
        ]
        SEE ALSO [
            "full_screen, get_view, set_view",
        ]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let (width, height) = args.pixel_dimensions(0)?;
        if width.is_some() || height.is_some() {
            let (w, h) =
                patinae_scene::resolve_pixel_dimensions(ctx.viewer.viewport_size(), width, height)
                    .map_err(CmdError::execution)?;
            ctx.viewer.viewport_set_size(w, h);
            if ctx.quiet {
                return Ok(());
            }
        }
        let (w, h) = ctx.viewer.viewport_size();
        if w > 0 && h > 0 {
            ctx.print(&format!(" Viewport: {w} x {h}"));
        } else {
            ctx.print(" Viewport size not available.");
        }
        Ok(())
    }
}

#[cfg(test)]
fn framing_session() -> patinae_scene::Session {
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule};
    use patinae_scene::{MoleculeObject, Session};

    let mut mol = ObjectMolecule::new("mol");
    let points = [
        Vec3::new(-10., 0., 0.),
        Vec3::new(10., 0., 0.),
        Vec3::new(0., 2., 0.),
        Vec3::new(0., -2., 0.),
    ];
    for _ in points {
        mol.add_atom(Atom::new("CA", Element::Carbon));
    }
    mol.add_coord_set(CoordSet::from_vec3(&points));
    let mut session = Session::new();
    session.registry.add(MoleculeObject::new(mol));
    session
}

#[test]
fn viewport_frames_orient_and_zoom_without_a_renderer() {
    let mut session = framing_session();
    let mut executor = crate::CommandExecutor::new();
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (1280, 720),
        needs_redraw: &mut false,
    };
    for command in [
        "reset",
        "orient mol",
        "zoom",
        "zoom mol",
        "zoom name CA",
        "zoom name CA, complete=1",
    ] {
        executor.do_(&mut viewer, "viewport 1280,720").unwrap();
        executor.do_(&mut viewer, command).unwrap();
        let wide = viewer.camera().view().position.z;
        executor.do_(&mut viewer, "viewport 1080,1920").unwrap();
        viewer.session.viewport_image = Some(patinae_scene::ViewportImage {
            data: vec![255; 4],
            width: 1,
            height: 1,
        });
        *viewer.needs_redraw = false;
        executor.do_(&mut viewer, command).unwrap();
        assert!(viewer.get_viewport_image().is_none(), "{command}");
        assert!(*viewer.needs_redraw, "{command}");
        assert!(viewer.camera().view().position.z > wide * 1.7, "{command}");
        assert_eq!(viewer.viewport_size(), (1080, 1920));
    }
}

#[test]
fn clip_atoms_fits_selected_depths_in_the_current_view() {
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut framing_session(),
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    let mut executor = crate::CommandExecutor::new();
    executor
        .do_(
            &mut viewer,
            "set_view (0,0,1, 0,1,0, -1,0,0, 3,4,50, 2,1,0, 5,10,30)",
        )
        .unwrap();
    let mut expected = viewer.camera().current_view();
    // Depth is 50 - (x - 2). Both selected centers lie outside the old slab.
    expected.clip_front = 42. - 3.;
    expected.clip_back = 52. + 3.;
    viewer.session.viewport_image = Some(patinae_scene::ViewportImage {
        data: vec![255; 4],
        width: 1,
        height: 1,
    });
    *viewer.needs_redraw = false;
    for _ in 0..2 {
        executor
            .do_(&mut viewer, "clip atoms, 3, index 1+2")
            .unwrap();
        assert_eq!(
            viewer.camera().current_view().to_pymol_array(),
            expected.to_pymol_array()
        );
        assert!(viewer.get_viewport_image().is_none());
        assert!(*viewer.needs_redraw);
    }
}

#[test]
fn clip_atoms_resolves_copies_and_states_without_changing_the_frame() {
    use patinae_mol::{
        Atom, CoordSet, Element, InstanceGroup, InstanceTable, ObjectInstance, ObjectMolecule,
        IDENTITY_INSTANCE,
    };
    use patinae_scene::MoleculeObject;

    let mut session = framing_session();
    let mol = session.registry.get_molecule_mut("mol").unwrap();
    mol.molecule_mut()
        .add_coord_set(CoordSet::from_vec3(&[Vec3::new(0., 0., -8.); 4]));
    assert!(mol.set_display_state(1));
    let mut fixed = ObjectMolecule::new("fixed");
    fixed.add_atom(Atom::new("N", Element::Nitrogen));
    fixed.add_coord_set(CoordSet::from_vec3(&[Vec3::default()]));
    let mut fixed = MoleculeObject::new(fixed);
    fixed.state_mut().transform.data[14] = 2.;
    fixed.state_mut().instances = Some(InstanceTable {
        groups: vec![InstanceGroup::default()],
        copies: [20., 3.]
            .map(|z| {
                let mut transform = IDENTITY_INSTANCE;
                transform[3][2] = z;
                ObjectInstance {
                    group: 0,
                    transform,
                }
            })
            .into(),
    });
    session.registry.add(fixed);
    // State 3 exists in the scene. The shorter trajectory keeps its last state.
    let mut longer = ObjectMolecule::new("longer");
    longer.add_atom(Atom::new("C", Element::Carbon));
    for z in [0., 1., 2.] {
        longer.add_coord_set(CoordSet::from_vec3(&[Vec3::new(0., 0., z)]));
    }
    session.registry.add(MoleculeObject::new(longer));
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    let mut executor = crate::CommandExecutor::new();
    executor
        .do_(&mut viewer, "select saved, model fixed and instance 2")
        .unwrap();
    for (command, near, far) in [
        ("clip atoms, 1", 27., 59.),
        ("clip atoms, 1, mol and z < 0, 0", 49., 59.),
        ("clip atoms, 1, mol, -1", 57., 59.),
        ("clip atoms, 1, mol and z = 0, 1", 49., 51.),
        ("clip atoms, 1, (mol or longer) and present, 3", 47., 59.),
        (
            "clip atoms, distance=1, selection=saved or mol, state=2",
            44.,
            59.,
        ),
        ("clip atoms, 0, saved", 44.5, 45.5),
        ("clip atoms, -2, mol", 52., 56.),
        ("clip atoms, -10, mol", 53.5, 54.5),
    ] {
        executor
            .do_(&mut viewer, command)
            .unwrap_or_else(|e| panic!("{command}: {e}"));
        let view = viewer.camera().view();
        assert_eq!((view.clip_front, view.clip_back), (near, far), "{command}");
        assert_eq!(
            viewer
                .objects()
                .get_molecule("mol")
                .unwrap()
                .display_state(),
            1
        );
    }

    // A deleted display state has no coordinates. An explicit state still
    // follows the query's fallback for a shorter trajectory.
    executor.do_(&mut viewer, "delete_states mol, 2").unwrap();
    assert!(executor.do_(&mut viewer, "clip atoms, 1, mol, -1").is_err());
    executor.do_(&mut viewer, "clip atoms, 1, mol, 2").unwrap();
    let view = viewer.camera().view();
    assert_eq!((view.clip_front, view.clip_back), (49., 51.));
}

#[test]
fn clip_atoms_only_commits_a_valid_fit_at_the_displayed_pose() {
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut framing_session(),
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    let mut target = viewer.camera().current_view();
    target.position.z = 10.;
    viewer.camera_mut().animate_to(target, 1.);
    assert!(viewer.camera_mut().update(0.5));
    let before = viewer.camera().current_view();
    let mut executor = crate::CommandExecutor::new();
    for command in [
        "clip atoms, 1, none",
        "clip atoms, 1, missing_object",
        "clip atoms, 1, all, 2",
        "clip atoms, 1, state=-2",
        "clip atoms, 1, state=1.5",
        "clip atoms, nan",
    ] {
        assert!(executor.do_(&mut viewer, command).is_err(), "{command}");
        assert!(viewer.camera().is_animating());
        assert_eq!(
            viewer.camera().current_view().to_pymol_array(),
            before.to_pymol_array()
        );
        assert!(!*viewer.needs_redraw);
    }
    executor.do_(&mut viewer, "clip atoms, 2").unwrap();
    assert!(!viewer.camera().is_animating());
    let view = viewer.camera().view();
    assert_eq!(view.position, before.position);
    assert_eq!((view.clip_front, view.clip_back), (28., 32.));
}

#[test]
fn automatic_clip_slab_centers_on_the_zoom_target_after_near_clamping() {
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut framing_session(),
        render_context: None,
        default_size: (800, 600),
        needs_redraw: &mut false,
    };
    let mut executor = crate::CommandExecutor::new();
    executor.do_(&mut viewer, "zoom index 1").unwrap();
    let view = viewer.camera().view();
    let pivot = view.position.z;
    assert!(view.clip_back > 2. * pivot, "{view:?}");
    for (command, shift) in [("clip slab, 8", 0.), ("clip move, 2", 2.)] {
        executor.do_(&mut viewer, command).unwrap();
        let view = viewer.camera().view();
        assert_eq!(view.clip_front, pivot + shift - 4.);
        assert_eq!(view.clip_back, pivot + shift + 4.);
    }
}

#[test]
fn automatic_clip_includes_neighbors_without_reframing_the_selection() {
    use patinae_mol::{Atom, CoordSet, Element, ObjectMolecule, RepMask};
    use patinae_scene::{MoleculeObject, SessionAdapter};

    let mut executor = crate::CommandExecutor::new();
    for command in [
        "zoom name CA",
        "zoom name CA, complete=1",
        "zoom mol",
        "orient name CA",
    ] {
        let mut viewer = SessionAdapter {
            session: &mut framing_session(),
            render_context: None,
            default_size: (800, 600),
            needs_redraw: &mut false,
        };
        executor.do_(&mut viewer, command).unwrap();
        let expected = viewer.camera().current_view();
        let r = &expected.rotation.data;
        let along_view = Vec3::new(r[2], r[6], r[10]) * 24.;
        let across_view = Vec3::new(r[0], r[4], r[8]) * 32.;
        let points = [along_view, -along_view, across_view, -across_view];
        let mut neighbor = ObjectMolecule::new("neighbor");
        for _ in points {
            let mut atom = Atom::new("C", Element::Carbon);
            atom.repr.visible_reps = RepMask::SPHERES;
            neighbor.add_atom(atom);
        }
        neighbor.add_coord_set(CoordSet::from_vec3(&points));
        viewer
            .objects_mut()
            .add(MoleculeObject::from_raw_with_name(neighbor, "neighbor"));
        *viewer.camera_mut() = patinae_scene::Camera::new();

        executor.do_(&mut viewer, command).unwrap();
        let view = viewer.camera().view();
        assert_eq!(view.origin, expected.origin, "{command}");
        assert_eq!(view.position, expected.position, "{command}");
        assert_eq!(view.rotation.data, expected.rotation.data, "{command}");
        let reach = 24. + Element::Carbon.vdw_radius();
        assert!(
            view.clip_front <= view.position.z - reach + 1e-4,
            "{command}: {view:?}"
        );
        assert!(
            view.clip_back >= view.position.z + reach - 1e-4,
            "{command}: {view:?}"
        );
        let planes = (view.clip_front, view.clip_back);
        executor.do_(&mut viewer, "turn y, 90").unwrap();
        let view = viewer.camera().view();
        assert_eq!((view.clip_front, view.clip_back), planes);
        let reach = 32. + Element::Carbon.vdw_radius();
        assert!(view.clip_front <= view.position.z - reach + 1e-4);
        assert!(view.clip_back >= view.position.z + reach - 1e-4);
    }
}

#[test]
fn complete_zoom_uses_world_coordinates_for_center_and_radius() {
    let mut session = framing_session();
    let mut executor = crate::CommandExecutor::new();
    let mut viewer = patinae_scene::SessionAdapter {
        session: &mut session,
        render_context: None,
        default_size: (1280, 720),
        needs_redraw: &mut false,
    };
    executor
        .do_(&mut viewer, "zoom name CA, complete=1")
        .unwrap();
    let before = viewer.camera().current_view();
    viewer
        .objects_mut()
        .get_molecule_mut("mol")
        .unwrap()
        .state_mut()
        .set_transform(Mat4::new_translation(Vec3::new(100., 0., 0.)));
    executor
        .do_(&mut viewer, "zoom name CA, complete=1")
        .unwrap();
    let after = viewer.camera().view();
    assert_eq!(after.origin.x, before.origin.x + 100.);
    assert_eq!(after.position.z, before.position.z);
}

// ============================================================================
// full_screen command
// ============================================================================

struct FullScreenCommand;

impl Command for FullScreenCommand {
    fn name(&self) -> &str {
        "full_screen"
    }

    fn aliases(&self) -> &[&str] {
        &["fullscreen"]
    }

    command_help! {
        CMD "full_screen"
        DESCRIPTION [
            "enables or disables full screen mode.",
        ]
        REQUIRED []
        OPTIONAL [
            { "toggle", "string", "on, off, or toggle", "toggle" } => [
                "\"on\" or \"1\" enables fullscreen",
                "\"off\" or \"0\" disables fullscreen",
                "\"toggle\" or \"-1\" toggles the current state",
            ],
        ]
        NOTES("NOTES") [
            "This does not work correctly on all platforms. If you encounter",
            "trouble, try using the maximize button on the viewer window",
            "instead.",
        ]
        EXAMPLES [
            "full_screen             # Toggle fullscreen",
            "full_screen on          # Enable fullscreen",
            "full_screen off         # Disable fullscreen",
        ]
        SEE ALSO [
            "viewport",
        ]
    }

    fn arg_hints(&self) -> &[ArgHint] {
        &[ArgHint::Keywords(&["on", "off", "toggle"])]
    }

    fn execute<'v, 'r>(
        &self,
        ctx: &mut CommandContext<'v, 'r, dyn ViewerLike + 'v>,
        args: &ParsedCommand,
    ) -> CmdResult {
        let toggle = args.str_arg(0, "toggle");

        match toggle {
            None | Some("toggle") | Some("-1") => {
                // Toggle
                ctx.viewer.toggle_fullscreen();
                let state = if ctx.viewer.is_fullscreen() {
                    "on"
                } else {
                    "off"
                };
                if !ctx.quiet {
                    ctx.print(&format!(" Fullscreen {}.", state));
                }
            }
            Some("on") | Some("1") | Some("true") | Some("yes") => {
                ctx.viewer.set_fullscreen(true);
                if !ctx.quiet {
                    ctx.print(" Fullscreen on.");
                }
            }
            Some("off") | Some("0") | Some("false") | Some("no") => {
                ctx.viewer.set_fullscreen(false);
                if !ctx.quiet {
                    ctx.print(" Fullscreen off.");
                }
            }
            Some(other) => {
                return Err(CmdError::invalid_arg(
                    "toggle",
                    format!("unknown value '{}'. Use on, off, or toggle.", other),
                ));
            }
        }

        Ok(())
    }
}
