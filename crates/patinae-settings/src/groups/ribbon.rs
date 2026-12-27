//! Ribbon representation settings (object-overridable).

use super::cartoon::{AUTO_SAMPLING, DEFAULT_POWER, DEFAULT_POWER_B, DEFAULT_THROW};
use crate::define_settings_group;
use crate::ColorValue;

define_settings_group! {
    /// Ribbon representation parameters.
    group RibbonSettings / RibbonOverrides {
        sampling: i32 = AUTO_SAMPLING,
            name = "ribbon_sampling",
            side_effects = [RepresentationRebuild];
        power: f32 = DEFAULT_POWER,
            name = "ribbon_power",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        power_b: f32 = DEFAULT_POWER_B,
            name = "ribbon_power_b",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        throw: f32 = DEFAULT_THROW,
            name = "ribbon_throw",
            min = 0.0, max = 10.0,
            side_effects = [RepresentationRebuild];
        radius: f32 = 0.0,
            name = "ribbon_radius",
            min = 0.0, max = 5.0,
            side_effects = [RepresentationRebuild];
        transparency: f32 = 0.0,
            name = "ribbon_transparency",
            min = 0.0, max = 1.0,
            side_effects = [SurfaceTransparency];
        @global {
            color: ColorValue = ColorValue::INHERIT,
                name = "ribbon_color",
                side_effects = [ColorRebuild];
        }
    }
}
