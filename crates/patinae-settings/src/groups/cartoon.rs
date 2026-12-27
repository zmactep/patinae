//! Cartoon representation settings (object-overridable).

use crate::define_settings_group;
use crate::ColorValue;

// Both backbone representations start with the same curve and choose sampling by LOD.
pub(crate) const AUTO_SAMPLING: i32 = -1;
pub(crate) const DEFAULT_POWER: f32 = 2.0;
pub(crate) const DEFAULT_POWER_B: f32 = 0.52;
pub(crate) const DEFAULT_THROW: f32 = 1.35;

define_settings_group! {
    /// Cartoon representation parameters.
    group CartoonSettings / CartoonOverrides {
        sampling: i32 = AUTO_SAMPLING,
            name = "cartoon_sampling",
            side_effects = [RepresentationRebuild];
        power: f32 = DEFAULT_POWER,
            name = "cartoon_power",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        power_b: f32 = DEFAULT_POWER_B,
            name = "cartoon_power_b",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        throw: f32 = DEFAULT_THROW,
            name = "cartoon_throw",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        smooth_first: i32 = 1,
            name = "cartoon_smooth_first",
            side_effects = [RepresentationRebuild];
        smooth_last: i32 = 1,
            name = "cartoon_smooth_last",
            side_effects = [RepresentationRebuild];
        smooth_cycles: i32 = 2,
            name = "cartoon_smooth_cycles",
            side_effects = [RepresentationRebuild];
        smooth_loops: bool = false,
            name = "cartoon_smooth_loops",
            side_effects = [RepresentationRebuild];
        nucleic_ladder: bool = true,
            name = "cartoon_nucleic_ladder",
            side_effects = [RepresentationRebuild];
        flat_cycles: i32 = 4,
            name = "cartoon_flat_cycles",
            side_effects = [RepresentationRebuild];
        gap_cutoff: i32 = 10,
            name = "cartoon_gap_cutoff",
            side_effects = [RepresentationRebuild];
        refine: i32 = 5,
            name = "cartoon_refine",
            side_effects = [RepresentationRebuild];
        refine_normals: i32 = -1,
            name = "cartoon_refine_normals",
            side_effects = [RepresentationRebuild];
        round_helices: bool = true,
            name = "cartoon_round_helices",
            side_effects = [RepresentationRebuild];
        transparency: f32 = 0.0,
            name = "cartoon_transparency",
            min = 0.0, max = 1.0,
            side_effects = [SurfaceTransparency];
        // Cross-section dimensions. `0.0` = "auto" — fall back to the LOD-picked
        // default so users who don't touch these still get the same look.
        // Non-zero overrides the default and drives GPU extrusion directly.
        oval_width: f32 = 0.0,
            name = "cartoon_oval_width",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        oval_length: f32 = 0.0,
            name = "cartoon_oval_length",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        rect_width: f32 = 0.0,
            name = "cartoon_rect_width",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        rect_length: f32 = 0.0,
            name = "cartoon_rect_length",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        loop_radius: f32 = 0.0,
            name = "cartoon_loop_radius",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        arrow_tip_scale: f32 = 0.0,
            name = "cartoon_arrow_tip_scale",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        @global {
            color: ColorValue = ColorValue::INHERIT,
                name = "cartoon_color",
                side_effects = [ColorRebuild];
            nucleic_acid_color: ColorValue = ColorValue::INHERIT,
                name = "cartoon_nucleic_acid_color",
                side_effects = [ColorRebuild];
        }
    }
}
