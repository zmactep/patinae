//! Screen-space antialiasing shared by the raster viewport and PNG capture.

use crate::{define_settings_group, impl_setting_enum};
use serde::{Deserialize, Deserializer, Serialize};

/// Screen-space antialiasing method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(i32)]
pub enum RasterAntialias {
    Off,
    Fxaa,
    #[default]
    Smaa,
}

impl_setting_enum! {
    RasterAntialias { Off = 0 => "off", Fxaa = 1 => "fxaa", Smaa = 2 => "smaa" }
    default: Smaa
}

impl RasterAntialias {
    pub fn enabled(self) -> bool {
        self != Self::Off
    }

    pub fn from_fxaa_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Fxaa
        } else {
            Self::Off
        }
    }
}

pub(crate) const LEGACY_FXAA: crate::registry::LegacyBoolAlias = crate::registry::LegacyBoolAlias {
    name: "fxaa_enabled",
    canonical: RASTER_ANTIALIAS,
    values: [RasterAntialias::Off as i32, RasterAntialias::Fxaa as i32],
};
const RASTER_ANTIALIAS: &str = "raster_antialias";

fn read_mode<'de, D: Deserializer<'de>>(reader: D) -> Result<RasterAntialias, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Legacy(bool),
        Mode(RasterAntialias),
    }
    Ok(match Stored::deserialize(reader)? {
        Stored::Legacy(on) => RasterAntialias::from_fxaa_enabled(on),
        Stored::Mode(mode) => mode,
    })
}

define_settings_group! {
    /// Raster postprocessing settings. The reader name selects the frozen positional PRS schema.
    #[serde(rename(deserialize = "FxaaSettings"))]
    group_global RasterSettings {
        #[serde(alias = "enabled", deserialize_with = "read_mode")]
        antialias: RasterAntialias = RasterAntialias::default(),
            name = RASTER_ANTIALIAS, min = 0.0, max = 2.0, hints = RasterAntialias,
            side_effects = [SceneInvalidate];
    }
}
