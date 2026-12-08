//! Normalize the raw 0.3.3 and 0.4.0–0.4.2 records before color migration.

use super::{
    invalid, optional_struct_field as field, optional_struct_field_mut as field_mut,
    session_value_mut, PrsError,
};
use rmpv::Value;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Epoch {
    V033,
    V042,
}

pub(super) fn migrate(root: &mut Value) -> Result<Option<Epoch>, PrsError> {
    let (version, _) = super::session_value(root)?;
    if version.is_some_and(|v| v > 2) {
        return Ok(None);
    }
    let session = session_value_mut(root)?;
    let settings = field(session, "settings", 6);
    let epoch = match settings.and_then(Value::as_array).map(Vec::len) {
        Some(12) => Epoch::V033,
        Some(15) => Epoch::V042,
        _ if session.is_map() && field(session, "chain_colors", 0).is_some() => Epoch::V033,
        _ => return Ok(None),
    };
    if epoch == Epoch::V033 {
        let fields = name_record(
            session,
            &[
                "registry",
                "camera",
                "selections",
                "scenes",
                "views",
                "movie",
                "settings",
                "named_colors",
                "element_colors",
                "chain_colors",
                "clear_color",
            ],
            "Session",
        )?;
        let element = take_named(fields, "element_colors")?;
        take_named(fields, "chain_colors")?;
        let colors = take_named(fields, "named_colors")?;
        let bytes = rmp_serde::to_vec_named(&patinae_color::ThemedPalette::dark())?;
        let mut palette =
            rmpv::decode::read_value(&mut &bytes[..]).map_err(|e| invalid(e.to_string()))?;
        *field_mut(&mut palette, "element", 0)
            .ok_or_else(|| invalid("missing element palette"))? = element;
        fields.extend([
            (Value::from("palette"), palette),
            (Value::from("named_palette"), colors),
            (Value::from("clear_color_set"), Value::from(true)),
        ]);
    }
    settings_groups(
        field_mut(session, "settings", 6).ok_or_else(|| invalid("missing Settings"))?,
        epoch,
        false,
    )?;
    let registry = field_mut(session, "registry", 0).ok_or_else(|| invalid("missing registry"))?;
    if epoch == Epoch::V033 {
        name_record(
            registry,
            &[
                "molecules",
                "groups",
                "maps",
                "render_order",
                "object_states",
                "next_id",
                "generation",
            ],
            "ObjectRegistrySnapshot",
        )?;
    }
    for (group, index, overrides_index) in [("molecules", 0, 3), ("maps", 2, 8)] {
        let Some(Value::Array(entries)) = field_mut(registry, group, index) else {
            continue;
        };
        for entry in entries {
            let Value::Array(pair) = entry else {
                return Err(invalid(format!("invalid {group} owner pair")));
            };
            let Some(snapshot) = pair.get_mut(1) else {
                return Err(invalid(format!("invalid {group} owner pair")));
            };
            if let Some(overrides) =
                field_mut(snapshot, "overrides", overrides_index).filter(|v| !v.is_nil())
            {
                settings_groups(overrides, epoch, true)?;
            }
        }
    }
    migrate_scenes(session, epoch)?;
    Ok(Some(epoch))
}

// Name the per-object fields before the color migration visits per_atom_data.
// In 0.4.0 draw_mask_restorable_reps did not yet precede current_state.
fn migrate_scenes(session: &mut Value, epoch: Epoch) -> Result<(), PrsError> {
    let Some(Value::Map(scenes)) =
        field_mut(session, "scenes", 3).and_then(|v| field_mut(v, "scenes", 0))
    else {
        return Ok(());
    };
    for (_, scene) in scenes {
        let Some(Value::Map(objects)) = field_mut(scene, "object_data", 7) else {
            continue;
        };
        for (_, object) in objects {
            let names: &[&str] = match (epoch, object.as_array().map(Vec::len)) {
                (Epoch::V033, _) => &[
                    "enabled",
                    "color",
                    "visible_reps",
                    "current_state",
                    "per_atom_data",
                ],
                (Epoch::V042, Some(6)) => &[
                    "enabled",
                    "color",
                    "visible_reps",
                    "draw_reps",
                    "current_state",
                    "per_atom_data",
                ],
                _ => continue,
            };
            let fields = name_record(object, names, "SceneObjectData")?;
            if epoch == Epoch::V033 {
                if let Some(visible) = super::map_value(fields, "visible_reps").cloned() {
                    fields.push(("draw_reps".into(), visible));
                }
            }
        }
    }
    Ok(())
}

fn take_named(fields: &mut Vec<(Value, Value)>, name: &str) -> Result<Value, PrsError> {
    let i = fields
        .iter()
        .position(|(k, _)| k.as_str() == Some(name))
        .ok_or_else(|| invalid(format!("missing legacy {name}")))?;
    Ok(fields.swap_remove(i).1)
}

fn name_record<'a>(
    value: &'a mut Value,
    names: &[&str],
    label: &str,
) -> Result<&'a mut Vec<(Value, Value)>, PrsError> {
    if let Value::Array(values) = value {
        if values.len() != names.len() {
            return Err(invalid(format!(
                "unsupported {label} field count {}",
                values.len()
            )));
        }
        *value = Value::Map(
            names
                .iter()
                .zip(std::mem::take(values))
                .map(|(name, v)| (Value::from(*name), v))
                .collect(),
        );
    }
    match value {
        Value::Map(fields) => Ok(fields),
        _ => Err(invalid(format!("invalid legacy {label}"))),
    }
}

fn settings_groups(value: &mut Value, epoch: Epoch, overrides: bool) -> Result<(), PrsError> {
    let root = if overrides { "overrides" } else { "settings" };
    let groups = name_record(
        value,
        group_layout(epoch, root).expect("historical settings root"),
        root,
    )?;
    for (key, value) in groups {
        let Some(group) = key.as_str() else { continue };
        let Some(names) = group_layout(epoch, group) else {
            continue;
        };
        let fields = name_record(value, names, group)?;
        if epoch == Epoch::V033 && group == "surface" {
            if let Some((key, _)) = fields
                .iter_mut()
                .find(|(k, _)| k.as_str() == Some("surface_type"))
            {
                *key = "mode".into();
            }
        }
    }
    Ok(())
}

// Known retired settings from named legacy files have an explicit migration policy.
pub(super) fn known_setting(record: &str, key: &str) -> bool {
    let Some(group) = record
        .strip_suffix("Settings")
        .or_else(|| record.strip_suffix("Overrides"))
    else {
        return false;
    };
    let group = group.to_ascii_lowercase();
    [Epoch::V033, Epoch::V042]
        .iter()
        .any(|epoch| group_layout(*epoch, &group).is_some_and(|fields| fields.contains(&key)))
}

fn group_layout(epoch: Epoch, group: &str) -> Option<&'static [&'static str]> {
    Some(match (epoch, group) {
        (Epoch::V033, "settings") => &[
            "shading", "ui", "movie", "behavior", "cartoon", "stick", "sphere", "surface",
            "ribbon", "line", "dot", "mesh",
        ],
        (Epoch::V042, "settings") => &[
            "shading",
            "ui",
            "movie",
            "behavior",
            "ssao",
            "fxaa",
            "cartoon",
            "stick",
            "sphere",
            "surface",
            "ribbon",
            "line",
            "dot",
            "mesh",
            "ellipsoid",
        ],
        (Epoch::V033, "overrides") => &[
            "cartoon", "stick", "sphere", "surface", "ribbon", "line", "dot", "mesh",
        ],
        (Epoch::V042, "overrides") => &[
            "cartoon",
            "stick",
            "sphere",
            "surface",
            "ribbon",
            "line",
            "dot",
            "mesh",
            "ellipsoid",
        ],
        (_, "shading") => &["mode", "common", "classic", "skripkin", "full"],
        (Epoch::V033, "ui") => &[
            "mouse_selection_mode",
            "mouse_wheel_scale",
            "antialias",
            "selection_width",
            "transparent_panels",
            "opaque_background",
            "orthoscopic",
            "bg_rgb",
            "bg_rgb_top",
            "bg_rgb_bottom",
        ],
        (Epoch::V042, "ui") => &[
            "theme",
            "mouse_selection_mode",
            "mouse_wheel_scale",
            "antialias",
            "selection_width",
            "transparent_panels",
            "opaque_background",
            "orthoscopic",
        ],
        (_, "movie") => &["movie_loop", "movie_fps", "movie_auto_interpolate"],
        (_, "behavior") => &[
            "ignore_case",
            "ignore_case_chain",
            "auto_dss",
            "dss_algorithm",
            "bonding_vdw_cutoff",
        ],
        (Epoch::V042, "ssao") => &["enabled", "radius", "intensity", "bias"],
        (Epoch::V042, "fxaa") => &["enabled"],
        (Epoch::V033, "cartoon") => &[
            "sampling",
            "power",
            "power_b",
            "throw",
            "smooth_first",
            "smooth_last",
            "smooth_cycles",
            "smooth_loops",
            "flat_cycles",
            "gap_cutoff",
            "refine",
            "refine_normals",
            "round_helices",
            "color",
            "nucleic_acid_color",
        ],
        (Epoch::V042, "cartoon") => &[
            "sampling",
            "power",
            "power_b",
            "throw",
            "smooth_first",
            "smooth_last",
            "smooth_cycles",
            "smooth_loops",
            "flat_cycles",
            "gap_cutoff",
            "refine",
            "refine_normals",
            "round_helices",
            "color",
            "nucleic_acid_color",
            "transparency",
        ],
        (Epoch::V033, "stick") => &[
            "radius",
            "color",
            "valence_scale",
            "valence",
            "valence_size",
        ],
        (Epoch::V042, "stick") => &[
            "radius",
            "color",
            "valence_scale",
            "valence",
            "transparency",
        ],
        (Epoch::V033, "sphere") => &["scale", "quality", "color"],
        (Epoch::V042, "sphere") => &["scale", "color", "transparency"],
        (Epoch::V033, "surface") => &[
            "surface_type",
            "solvent",
            "quality",
            "color",
            "individual_chains",
            "transparency",
            "transparency_mode",
        ],
        (Epoch::V042, "surface") => &[
            "mode",
            "solvent_radius",
            "quality",
            "color",
            "color_smoothing",
            "color_smoothing_threshold",
            "individual_chains",
            "transparency",
            "transparency_mode",
            "solvent",
        ],
        (_, "ribbon") => &["sampling", "power", "power_b", "throw", "radius", "color"],
        (_, "line") => &["color"],
        (Epoch::V033, "dot") => &["density", "width", "lighting"],
        (Epoch::V042, "dot") => &["color", "density", "width"],
        (Epoch::V033, "mesh") => &["color", "lighting"],
        (Epoch::V042, "mesh") => &[
            "color",
            "quality",
            "solvent",
            "solvent_radius",
            "transparency",
        ],
        (Epoch::V042, "ellipsoid") => &["scale", "probability", "color", "transparency"],
        _ => return None,
    })
}
