//! Fast approximate anti-aliasing (global-only).
//!
//! A single full-screen pass smooths edges detected in scene color or alpha coverage.

use crate::define_settings_group;

define_settings_group! {
    /// Fast approximate anti-aliasing.
    group_global FxaaSettings {
        enabled: bool = true,
            name = "fxaa_enabled",
            side_effects = [SceneInvalidate];
    }
}
