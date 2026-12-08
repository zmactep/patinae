//! UI / interface settings (global-only).

use crate::define_settings_group;
use crate::enums::MouseSelectionMode;

define_settings_group! {
    /// User interface and interaction settings.
    group_global UiSettings {
        theme: crate::enums::ThemeMode = crate::enums::ThemeMode::System,
            name = "theme",
            hints = crate::enums::ThemeMode,
            side_effects = [ColorRebuild, SceneInvalidate];
        mouse_selection_mode: MouseSelectionMode = MouseSelectionMode::Residues,
            name = "mouse_selection_mode",
            hints = MouseSelectionMode,
            side_effects = [OrthoDirty];
        mouse_wheel_scale: f32 = 0.5,
            name = "mouse_wheel_scale",
            min = 0.01, max = 10.0;
        // Old PRS files and plugin snapshots expect an integer in this slot.
        #[doc(hidden)]
        #[serde(default, rename = "antialias", with = "legacy_antialias")]
        reserved_antialias: () = ();
        // Outline thickness (in pixels) of the screen-space selection / hover
        // highlight. Was historically the dot-indicator radius before the
        // GPU-id highlight pass replaced it.
        selection_width: f32 = 1.0,
            name = "selection_width",
            min = 0.5, max = 20.0,
            side_effects = [SceneInvalidate];
        transparent_panels: bool = false,
            name = "transparent_panels",
            side_effects = [OrthoDirty];
        opaque_background: bool = false,
            name = "opaque_background",
            side_effects = [SceneInvalidate];
        orthoscopic: bool = false,
            name = "orthoscopic",
            side_effects = [SceneInvalidate];
    }
}

mod legacy_antialias {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(_: &(), serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i32(1)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
        i32::deserialize(deserializer).map(drop)
    }
}

#[test]
fn legacy_antialias_is_ignored_in_named_and_positional_ui_settings() {
    let defaults = serde_json::to_value(UiSettings::default()).unwrap();
    let mut named = defaults.clone();
    named["antialias"] = 4.into();
    named["selection_width"] = 3.5.into();
    let positional = serde_json::json!([
        defaults["theme"],
        defaults["mouse_selection_mode"],
        0.5,
        4,
        3.5,
        false,
        false,
        true
    ]);
    for old in [named, positional] {
        let settings: UiSettings = serde_json::from_value(old).unwrap();
        assert_eq!(settings.selection_width, 3.5);
        assert_eq!(serde_json::to_value(&settings).unwrap()["antialias"], 1);
    }
    assert!(crate::registry::lookup_by_name("antialias").is_none());
}
